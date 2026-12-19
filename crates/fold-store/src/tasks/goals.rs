use std::collections::BTreeMap;

use fold_core::tasks::goals::{CheckedDraft, CriterionDraft, GoalDraft, MilestoneDraft, ProofKind};
use fold_core::{GoalId, MilestoneId, Timestamp};
use sqlx::SqliteConnection;

use crate::columns::{count, time};
use crate::counters;
use crate::error::StoreError;
use crate::store::WriteTx;

mod delegation;
mod history;
mod obligations;
mod review;
pub use delegation::{
    DelegationRecord, DelegationState, Grant, Revocation, delegation, grant, revoke,
};
pub use history::{HistoryKind, HistoryPlan, HistoryRow, HistoryTransfer, history};
pub use obligations::{
    ObligationCause, ObligationRow, Responsible, obligations, open_obligation, record_wakes, woken,
};
pub use review::{
    GoalCommand, GoalReview, active_version, decide, receipt, record_receipt, submit,
};

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct GoalSummary {
    pub goal: GoalId,
    pub version: u32,
    pub owner: String,
    pub outcome: String,
    pub created_by: String,
    pub created_at: Timestamp,
    pub review: GoalReview,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct GoalVersion {
    pub summary: GoalSummary,
    pub draft: GoalDraft,
    pub milestone_ids: BTreeMap<String, MilestoneId>,
    /// The digest, grant and withdrawal of the terms in `draft.delegation`; `None` exactly when the draft proposes none.
    pub delegation: Option<DelegationState>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct GoalPage {
    pub goals: Vec<GoalSummary>,
    pub next: Option<GoalId>,
}

/// The validated command. Only the first version allocates a goal number.
pub struct NewVersion<'a> {
    pub goal: Option<GoalId>,
    pub version: u32,
    pub actor: &'a str,
    pub now: Timestamp,
    pub request_key: &'a str,
    pub draft: CheckedDraft<'a>,
}

fn goal_id(number: i64) -> Result<GoalId, StoreError> {
    GoalId::try_from_db(number).ok_or(StoreError::Corrupt("goals.number"))
}

fn milestone_id(number: i64) -> Result<MilestoneId, StoreError> {
    MilestoneId::try_from_db(number).ok_or(StoreError::Corrupt("milestones.number"))
}

fn version_number(version: i64) -> Result<u32, StoreError> {
    count(version, "goal_versions.version")
}

pub async fn latest_version(
    conn: &mut SqliteConnection,
    goal: GoalId,
) -> Result<Option<u32>, StoreError> {
    let number = goal.to_db();
    sqlx::query_scalar!(
        "SELECT v.version FROM goals g JOIN goal_versions v ON v.goal_id = g.id
         WHERE g.number = ? ORDER BY v.version DESC LIMIT 1",
        number
    )
    .fetch_optional(conn)
    .await?
    .map(version_number)
    .transpose()
}

/// A milestone omitted from the latest draft still names the last version that included it.
pub async fn milestone_goal(
    conn: &mut SqliteConnection,
    id: MilestoneId,
) -> Result<Option<(GoalId, u32)>, StoreError> {
    let number = id.to_db();
    sqlx::query!(
        "SELECT g.number, v.version FROM milestones m
         JOIN goals g ON g.id = m.goal_id
         JOIN milestone_versions v ON v.goal_id = m.goal_id AND v.key = m.key
         WHERE m.number = ? ORDER BY v.version DESC LIMIT 1",
        number
    )
    .fetch_optional(conn)
    .await?
    .map(|row| Ok((goal_id(row.number)?, version_number(row.version)?)))
    .transpose()
}

/// Which goals a page of [`list`] holds. A goal can match two filters: an active version still runs while a newer version waits for a decision.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum GoalFilter {
    #[default]
    All,
    /// A person approved a version, whatever happened since: the goals that make a project goal-led.
    Approved,
    /// The active version is not achieved and the goal is not cancelled.
    Active,
    /// The latest version was submitted, no person decided it yet and the goal is not cancelled.
    Awaiting,
    /// The active version has an achievement record.
    Achieved,
}

impl GoalFilter {
    fn as_str(self) -> &'static str {
        match self {
            Self::All => "all",
            Self::Approved => "approved",
            Self::Active => "active",
            Self::Awaiting => "awaiting",
            Self::Achieved => "achieved",
        }
    }
}

/// One latest version per goal that `filter` keeps, in public number order. The cursor excludes the last goal on the preceding page.
pub async fn list(
    conn: &mut SqliteConnection,
    after: Option<GoalId>,
    limit: u32,
    filter: GoalFilter,
) -> Result<GoalPage, StoreError> {
    let after = after.map_or(0, GoalId::to_db);
    let fetch = i64::from(limit) + 1;
    let filter = filter.as_str();
    let rows = sqlx::query!(
        r#"WITH listed AS (
               SELECT g.id, g.number, g.owner, v.version, v.outcome, v.created_by, v.created_at,
                      (SELECT MAX(version) FROM goal_decisions WHERE goal_id = g.id AND action = 'approve') AS active,
                      (SELECT c.action FROM goal_controls c WHERE c.goal_id = g.id ORDER BY c.id DESC LIMIT 1) AS control,
                      s.submitted_by, s.created_at AS submitted_at,
                      d.action, d.decided_by, d.created_at AS decided_at, d.reason
               FROM goals g JOIN goal_versions v ON v.goal_id = g.id
                   AND v.version = (SELECT MAX(version) FROM goal_versions WHERE goal_id = g.id)
               LEFT JOIN goal_submissions s ON s.goal_id = g.id AND s.version = v.version
               LEFT JOIN goal_decisions d ON d.goal_id = g.id AND d.version = v.version
               WHERE g.number > ?1
           )
           SELECT l.number AS "number!: i64", l.owner AS "owner!: String", l.version AS "version!: i64",
                  l.outcome AS "outcome!: String", l.created_by AS "created_by!: String", l.created_at AS "created_at!: i64",
                  l.active AS "active?: i64",
                  l.submitted_by AS "submitted_by?: String", l.submitted_at AS "submitted_at?: i64",
                  l.action AS "action?: String", l.decided_by AS "decided_by?: String", l.decided_at AS "decided_at?: i64",
                  l.reason AS "reason?: String"
           FROM listed l
           WHERE CASE ?3
               WHEN 'approved' THEN l.active IS NOT NULL
               WHEN 'active' THEN l.active IS NOT NULL AND l.control IS NOT 'cancel'
                   AND NOT EXISTS (SELECT 1 FROM goal_outcomes o WHERE o.goal_id = l.id AND o.version = l.active)
               WHEN 'awaiting' THEN l.submitted_at IS NOT NULL AND l.action IS NULL AND l.control IS NOT 'cancel'
               WHEN 'achieved' THEN EXISTS (SELECT 1 FROM goal_outcomes o WHERE o.goal_id = l.id AND o.version = l.active)
               ELSE 1
           END
           ORDER BY l.number LIMIT ?2"#,
        after,
        fetch,
        filter
    )
    .fetch_all(conn)
    .await?;
    let more = rows.len() > limit as usize;
    let goals = rows
        .into_iter()
        .take(limit as usize)
        .map(|row| {
            Ok(GoalSummary {
                goal: goal_id(row.number)?,
                version: version_number(row.version)?,
                owner: row.owner,
                outcome: row.outcome,
                created_by: row.created_by,
                created_at: time(row.created_at, "goal_versions.created_at")?,
                review: GoalReview::from_columns(
                    row.active,
                    row.submitted_by,
                    row.submitted_at,
                    row.action,
                    row.decided_by,
                    row.decided_at,
                    row.reason,
                )?,
            })
        })
        .collect::<Result<Vec<_>, StoreError>>()?;
    let next = goals.last().filter(|_| more).map(|row| row.goal);
    Ok(GoalPage { goals, next })
}

/// A goal version that waits for a person's approval: the latest version of its goal, submitted, with no decision, of a goal that is not cancelled, since a cancellation refuses every decision.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct AwaitingApproval {
    pub goal: GoalId,
    pub version: u32,
    pub outcome: String,
    pub submitted_by: String,
    pub submitted_at: Timestamp,
    /// The approved version an approval would replace.
    pub active_version: Option<u32>,
}

/// Every goal version that waits for a person's approval, oldest submission first, in one read.
pub async fn awaiting_approval(
    conn: &mut SqliteConnection,
) -> Result<Vec<AwaitingApproval>, StoreError> {
    let rows = sqlx::query!(
        r#"SELECT g.number AS "number!: i64", v.version AS "version!: i64", v.outcome AS "outcome!: String",
                  s.submitted_by AS "submitted_by!: String", s.created_at AS "submitted_at!: i64",
                  (SELECT MAX(version) FROM goal_decisions WHERE goal_id = g.id AND action = 'approve') AS "active?: i64"
           FROM goals g JOIN goal_versions v ON v.goal_id = g.id
               AND v.version = (SELECT MAX(version) FROM goal_versions WHERE goal_id = g.id)
           JOIN goal_submissions s ON s.goal_id = g.id AND s.version = v.version
           WHERE NOT EXISTS (SELECT 1 FROM goal_decisions d WHERE d.goal_id = g.id AND d.version = v.version)
             AND (SELECT c.action FROM goal_controls c WHERE c.goal_id = g.id ORDER BY c.id DESC LIMIT 1) IS NOT 'cancel'
           ORDER BY s.created_at, g.number"#
    )
    .fetch_all(conn)
    .await?;
    rows.into_iter()
        .map(|row| {
            Ok(AwaitingApproval {
                goal: goal_id(row.number)?,
                version: version_number(row.version)?,
                outcome: row.outcome,
                submitted_by: row.submitted_by,
                submitted_at: time(row.submitted_at, "goal_submissions.created_at")?,
                active_version: row.active.map(version_number).transpose()?,
            })
        })
        .collect()
}

/// The first read fixes the version for every child read. The sealed rows cannot change underneath a reader.
pub async fn get(
    conn: &mut SqliteConnection,
    goal: GoalId,
    version: Option<u32>,
) -> Result<Option<GoalVersion>, StoreError> {
    let number = goal.to_db();
    let requested = version.map(i64::from);
    let Some(row) = sqlx::query!(
        r#"SELECT v.goal_id, g.owner, v.version, v.outcome, v.rationale, v.created_by, v.created_at,
                  (SELECT MAX(version) FROM goal_decisions WHERE goal_id = g.id AND action = 'approve') AS "active?: i64",
                  s.submitted_by AS "submitted_by?", s.created_at AS "submitted_at?",
                  d.action AS "action?", d.decided_by AS "decided_by?", d.created_at AS "decided_at?", d.reason
           FROM goals g JOIN goal_versions v ON v.goal_id = g.id
           LEFT JOIN goal_submissions s ON s.goal_id = g.id AND s.version = v.version
           LEFT JOIN goal_decisions d ON d.goal_id = g.id AND d.version = v.version
           WHERE g.number = ? AND v.version = COALESCE(?, (SELECT MAX(version) FROM goal_versions WHERE goal_id = g.id))"#,
        number,
        requested
    )
    .fetch_optional(&mut *conn)
    .await? else {
        return Ok(None);
    };
    let id = row.goal_id;
    let version = row.version;
    let summary = GoalSummary {
        goal,
        version: version_number(version)?,
        owner: row.owner,
        outcome: row.outcome.clone(),
        created_by: row.created_by,
        created_at: time(row.created_at, "goal_versions.created_at")?,
        review: GoalReview::from_columns(
            row.active,
            row.submitted_by,
            row.submitted_at,
            row.action,
            row.decided_by,
            row.decided_at,
            row.reason,
        )?,
    };
    let mut constraints = Vec::new();
    let mut exclusions = Vec::new();
    for entry in sqlx::query!(
        "SELECT section, text FROM goal_boundaries WHERE goal_id = ? AND version = ? ORDER BY section, position",
        id,
        version
    )
    .fetch_all(&mut *conn)
    .await?
    {
        match entry.section.as_str() {
            "constraint" => constraints.push(entry.text),
            "exclusion" => exclusions.push(entry.text),
            _ => return Err(StoreError::Corrupt("goal_boundaries.section")),
        }
    }
    let criteria = sqlx::query!(
        r#"SELECT key, required AS "required: bool", proof, expect, target FROM goal_criteria
           WHERE goal_id = ? AND version = ? ORDER BY position"#,
        id,
        version
    )
    .fetch_all(&mut *conn)
    .await?
    .into_iter()
    .map(|item| {
        Ok(CriterionDraft {
            key: item.key,
            required: item.required,
            proof: ProofKind::parse(&item.proof)
                .ok_or(StoreError::Corrupt("goal_criteria.proof"))?,
            expect: item.expect,
            target: item.target,
        })
    })
    .collect::<Result<_, StoreError>>()?;
    let mut milestone_ids = BTreeMap::new();
    let ordered = sqlx::query!(
        "SELECT m.number, v.key, v.outcome FROM milestone_versions v
         JOIN milestones m ON m.goal_id = v.goal_id AND m.key = v.key
         WHERE v.goal_id = ? AND v.version = ? ORDER BY v.position",
        id,
        version
    )
    .fetch_all(&mut *conn)
    .await?;
    let mut milestones = Vec::with_capacity(ordered.len());
    for item in ordered {
        milestone_ids.insert(item.key.clone(), milestone_id(item.number)?);
        milestones.push(MilestoneDraft {
            key: item.key,
            outcome: item.outcome,
            criteria: Vec::new(),
            needs: Vec::new(),
        });
    }
    if !milestones.is_empty() {
        read_links(&mut *conn, id, version, &mut milestones).await?;
    }
    let (delegation, state) = match delegation::read_terms(&mut *conn, id, version).await? {
        Some((terms, digest)) => (
            Some(terms),
            Some(delegation::read_state(conn, id, version, digest).await?),
        ),
        None => (None, None),
    };
    Ok(Some(GoalVersion {
        summary,
        draft: GoalDraft {
            outcome: row.outcome,
            rationale: row.rationale,
            constraints,
            exclusions,
            criteria,
            milestones,
            delegation,
        },
        milestone_ids,
        delegation: state,
    }))
}

async fn read_links(
    conn: &mut SqliteConnection,
    id: i64,
    version: i64,
    milestones: &mut [MilestoneDraft],
) -> Result<(), StoreError> {
    for link in sqlx::query!(
        r#"SELECT m.position, l.target AS "target!: String", l.prerequisite AS "prerequisite!: bool"
           FROM (
               SELECT milestone_key, position, criterion_key AS target, 0 AS prerequisite
               FROM milestone_criteria WHERE goal_id = ?1 AND version = ?2
               UNION ALL
               SELECT milestone_key, position, needs_key, 1
               FROM milestone_needs WHERE goal_id = ?1 AND version = ?2
           ) l JOIN milestone_versions m ON m.goal_id = ?1 AND m.version = ?2 AND m.key = l.milestone_key
           ORDER BY l.position"#,
        id,
        version
    )
    .fetch_all(conn)
    .await?
    {
        let index: usize = count(link.position - 1, "milestone_versions.position")?;
        let milestone = milestones
            .get_mut(index)
            .ok_or(StoreError::Corrupt("milestone_versions.position"))?;
        if link.prerequisite {
            milestone.needs.push(link.target);
        } else {
            milestone.criteria.push(link.target);
        }
    }
    Ok(())
}

fn string_list(entries: &[String]) -> Result<String, StoreError> {
    serde_json::to_string(entries).map_err(|_| StoreError::Invalid("goal draft list"))
}

pub async fn insert(tx: &mut WriteTx, new: NewVersion<'_>) -> Result<GoalVersion, StoreError> {
    let now = new.now.as_millis();
    let (goal, id, owner) = match new.goal {
        Some(goal) => {
            let number = goal.to_db();
            let row = sqlx::query!("SELECT id, owner FROM goals WHERE number = ?", number)
                .fetch_optional(tx.conn())
                .await?
                .ok_or(StoreError::Invalid("the goal does not exist"))?;
            (goal, row.id, row.owner)
        }
        None => {
            let number = i64::from(counters::allocate(tx, GoalId::KIND).await?);
            let id = sqlx::query_scalar!(
                r#"INSERT INTO goals (number, owner, created_at) VALUES (?, ?, ?) RETURNING id AS "id!: i64""#,
                number,
                new.actor,
                now
            )
            .fetch_one(tx.conn())
            .await?;
            (goal_id(number)?, id, new.actor.to_owned())
        }
    };
    let version = i64::from(new.version);
    let draft = new.draft.draft();
    for (section, entries) in [
        ("constraint", &draft.constraints),
        ("exclusion", &draft.exclusions),
    ] {
        if !entries.is_empty() {
            let list = string_list(entries)?;
            sqlx::query!(
                "INSERT INTO goal_boundaries (goal_id, version, section, position, text)
                 SELECT ?, ?, ?, key + 1, value FROM json_each(?)",
                id,
                version,
                section,
                list
            )
            .execute(tx.conn())
            .await?;
        }
    }
    for (position, item) in (1_i64..).zip(&draft.criteria) {
        let proof = item.proof.as_str();
        sqlx::query!(
            "INSERT INTO goal_criteria (goal_id, version, key, position, required, proof, expect, target)
             VALUES (?, ?, ?, ?, ?, ?, ?, ?)",
            id,
            version,
            item.key,
            position,
            item.required,
            proof,
            item.expect,
            item.target
        )
        .execute(tx.conn())
        .await?;
    }
    let mut milestone_ids = BTreeMap::new();
    for (position, item) in (1_i64..).zip(&draft.milestones) {
        let existing = if new.goal.is_some() {
            sqlx::query_scalar!(
                "SELECT number FROM milestones WHERE goal_id = ? AND key = ?",
                id,
                item.key
            )
            .fetch_optional(tx.conn())
            .await?
        } else {
            None
        };
        let number = match existing {
            Some(number) => number,
            None => {
                let number = i64::from(counters::allocate(tx, MilestoneId::KIND).await?);
                sqlx::query!(
                    "INSERT INTO milestones (number, goal_id, key, created_at) VALUES (?, ?, ?, ?)",
                    number,
                    id,
                    item.key,
                    now
                )
                .execute(tx.conn())
                .await?;
                number
            }
        };
        milestone_ids.insert(item.key.clone(), milestone_id(number)?);
        sqlx::query!(
            "INSERT INTO milestone_versions (goal_id, version, key, position, outcome) VALUES (?, ?, ?, ?, ?)",
            id,
            version,
            item.key,
            position,
            item.outcome
        )
        .execute(tx.conn())
        .await?;
    }
    // Each prerequisite has no outgoing edges yet, so the acyclicity trigger never needs
    // to walk a previously inserted subgraph for each of its dependents.
    for item in new.draft.dependents_first() {
        if !item.criteria.is_empty() {
            let list = string_list(&item.criteria)?;
            sqlx::query!(
                "INSERT INTO milestone_criteria (goal_id, version, milestone_key, position, criterion_key)
                 SELECT ?, ?, ?, key + 1, value FROM json_each(?)",
                id,
                version,
                item.key,
                list
            )
            .execute(tx.conn())
            .await?;
        }
        if !item.needs.is_empty() {
            let list = string_list(&item.needs)?;
            sqlx::query!(
                "INSERT INTO milestone_needs (goal_id, version, milestone_key, position, needs_key)
                 SELECT ?, ?, ?, key + 1, value FROM json_each(?)",
                id,
                version,
                item.key,
                list
            )
            .execute(tx.conn())
            .await?;
        }
    }
    if let Some(terms) = &draft.delegation {
        delegation::insert_terms(tx, id, goal, new.version, terms).await?;
    }
    sqlx::query!(
        "INSERT INTO goal_versions (goal_id, version, outcome, rationale, created_by, created_at, request_key)
         VALUES (?, ?, ?, ?, ?, ?, ?)",
        id,
        version,
        draft.outcome,
        draft.rationale,
        new.actor,
        now,
        new.request_key
    )
    .execute(tx.conn())
    .await?;
    Ok(GoalVersion {
        summary: GoalSummary {
            goal,
            version: new.version,
            owner,
            outcome: draft.outcome.clone(),
            created_by: new.actor.to_owned(),
            created_at: new.now,
            review: GoalReview {
                active_version: if new.goal.is_some() {
                    active_version(tx.conn(), goal).await?
                } else {
                    None
                },
                ..GoalReview::default()
            },
        },
        draft: draft.clone(),
        milestone_ids,
        delegation: draft.delegation.as_ref().map(|terms| DelegationState {
            digest: terms.digest(goal, new.version),
            grant: None,
            revocation: None,
        }),
    })
}
