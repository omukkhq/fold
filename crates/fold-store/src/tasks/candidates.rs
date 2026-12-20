use std::collections::BTreeMap;

use fold_core::tasks::PlanRef;
use fold_core::tasks::amendments::{CandidateKind, Exposure, Failure, Operation, RetrySubject};
use fold_core::{GoalId, MessageId, MilestoneId, TaskId, Timestamp};
use sqlx::SqliteConnection;

use crate::columns::{count, time};
use crate::{StoreError, WriteTx};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct MilestoneScope {
    pub goal: GoalId,
    pub goal_version: u32,
    pub milestone: MilestoneId,
    pub expected_plan_revision: u32,
}

/// The scope of the publication that created a task, independent of later approvals.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub struct TaskOwner {
    pub goal: GoalId,
    pub goal_version: u32,
    pub milestone: MilestoneId,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PlanCandidate {
    pub name: String,
    pub version: u32,
    pub summary: String,
    pub author: String,
    pub created_at: Timestamp,
    pub source_draft: Option<String>,
    pub scope: Option<MilestoneScope>,
    pub command: String,
    pub review_all: bool,
    pub request_key: String,
    pub thread: Option<MessageId>,
    /// An automatically created thread is not part of the caller's request.
    pub supplied_thread: bool,
    pub kind: CandidateKind,
    /// Why the revision changes the milestone's work; required for an amendment and an adoption.
    pub reason: Option<String>,
    /// The criteria of the goal version the revision serves, in key order.
    pub criteria: Vec<String>,
    pub operations: Vec<Operation>,
    /// What the revision brings in, sealed with it: the declared providers, payers, spending and external resources, and the provider of each model its tasks name.
    pub exposure: Exposure,
    pub decision: Option<PlanDecision>,
    pub latest_version: u32,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PlanDecision {
    pub action: String,
    pub actor: String,
    pub at: Timestamp,
    pub reason: Option<String>,
    /// Original command order, including numbers of tasks subsequently deleted. An adoption maps each adopted task at the position of its operation.
    pub tasks: Vec<(String, TaskId)>,
    /// The digest of the granted terms a delegated decision publishes under.
    pub delegation_digest: Option<String>,
}

struct RawCandidate {
    name: String,
    version: i64,
    summary: String,
    author: String,
    created_at: i64,
    source_draft: Option<String>,
    goal: Option<i64>,
    goal_version: Option<i64>,
    milestone: Option<i64>,
    expected_plan_revision: Option<i64>,
    command: String,
    review_all: bool,
    request_key: String,
    thread: Option<i64>,
    supplied_thread: bool,
    kind: String,
    candidate_reason: Option<String>,
    criteria: String,
    operations: String,
    exposure: String,
    spend: Option<i64>,
    action: Option<String>,
    actor: Option<String>,
    decided_at: Option<i64>,
    reason: Option<String>,
    tasks: Option<String>,
    delegation_digest: Option<String>,
    latest_version: i64,
}

// Aggregate the ordered mapping inside the same read. Joining each task to the
// result would copy the whole frozen command once per task and break pagination.
macro_rules! select_candidates {
    ($tail:literal $(, $arg:expr)* $(,)?) => {
        sqlx::query_as!(
            RawCandidate,
            r#"SELECT c.name, c.version, c.summary, c.author, c.created_at, c.source_draft,
                      g.number AS "goal?: i64", c.goal_version, m.number AS "milestone?: i64",
                      c.expected_plan_revision, c.command, c.review_all AS "review_all!: bool",
                      c.request_key, c.thread, c.supplied_thread AS "supplied_thread!: bool",
                      c.kind, c.reason AS candidate_reason,
                      (SELECT json_group_array(criterion_key) FROM (
                          SELECT criterion_key FROM plan_candidate_criteria
                          WHERE name = c.name AND version = c.version ORDER BY criterion_key
                      )) AS "criteria!: String",
                      (SELECT json_group_array(json_array(op, task_number, needs_number, new_key,
                                                          criterion_key, evidence_number, flow_task_number))
                       FROM (SELECT * FROM plan_operations WHERE name = c.name AND version = c.version ORDER BY position)
                      ) AS "operations!: String",
                      (SELECT json_group_array(json_array(kind, value)) FROM (
                          SELECT kind, value FROM plan_candidate_exposure
                          WHERE name = c.name AND version = c.version ORDER BY kind, value
                      )) AS "exposure!: String",
                      (SELECT spend_micro_usd FROM plan_candidate_spend
                       WHERE name = c.name AND version = c.version) AS "spend?: i64",
                      d.action AS "action?: String", d.actor AS "actor?: String",
                      d.created_at AS "decided_at?: i64", d.reason AS "reason?: String",
                      d.delegation_digest AS "delegation_digest?: String",
                      CASE WHEN d.action IN ('approve_and_publish', 'terminal_consent', 'delegated') THEN (
                          SELECT json_group_array(json_array(COALESCE(t.key, ? || t.task_number), ? || t.task_number))
                          FROM (SELECT key, task_number, position FROM plan_candidate_tasks
                                WHERE name = c.name AND version = c.version
                                UNION ALL
                                SELECT NULL, task_number, position FROM milestone_adoptions
                                WHERE name = c.name AND version = c.version
                                UNION ALL
                                SELECT NULL, task_number, position FROM milestone_task_moves
                                WHERE name = c.name AND version = c.version
                                ORDER BY position) t
                      ) END AS "tasks?: String",
                      (SELECT MAX(version) FROM plan_candidates WHERE name = c.name) AS "latest_version!: i64"
               FROM plan_candidates c
               LEFT JOIN goals g ON g.id = c.goal_id
               LEFT JOIN milestones m ON m.goal_id = c.goal_id AND m.key = c.milestone_key
               LEFT JOIN plan_decisions d ON d.name = c.name AND d.version = c.version "# + $tail,
            TaskId::PREFIX, TaskId::PREFIX $(, $arg)*
        )
    };
}

fn milestone_id(number: i64) -> Result<MilestoneId, StoreError> {
    MilestoneId::try_from_db(number).ok_or(StoreError::Corrupt("milestones.number"))
}

fn candidate(row: RawCandidate) -> Result<PlanCandidate, StoreError> {
    let scope = match (
        row.goal,
        row.goal_version,
        row.milestone,
        row.expected_plan_revision,
    ) {
        (None, None, None, None) => None,
        (Some(goal), Some(version), Some(milestone), Some(revision)) => Some(MilestoneScope {
            goal: GoalId::try_from_db(goal).ok_or(StoreError::Corrupt("goals.number"))?,
            goal_version: count(version, "plan_candidates.goal_version")?,
            milestone: milestone_id(milestone)?,
            expected_plan_revision: count(revision, "plan_candidates.expected_plan_revision")?,
        }),
        _ => return Err(StoreError::Corrupt("plan_candidates.scope")),
    };
    let decision = match (row.action, row.actor, row.decided_at) {
        (None, None, None) => None,
        (Some(action), Some(actor), Some(at)) => Some(PlanDecision {
            action,
            actor,
            at: time(at, "plan_decisions.created_at")?,
            reason: row.reason,
            tasks: match row.tasks {
                Some(json) => serde_json::from_str(&json)
                    .map_err(|_| StoreError::Corrupt("plan_candidate_tasks"))?,
                None => Vec::new(),
            },
            delegation_digest: row.delegation_digest,
        }),
        _ => return Err(StoreError::Corrupt("plan_decisions")),
    };
    let criteria = serde_json::from_str(&row.criteria)
        .map_err(|_| StoreError::Corrupt("plan_candidate_criteria"))?;
    Ok(PlanCandidate {
        name: row.name,
        version: count(row.version, "plan_candidates.version")?,
        summary: row.summary,
        author: row.author,
        created_at: time(row.created_at, "plan_candidates.created_at")?,
        source_draft: row.source_draft,
        scope,
        command: row.command,
        review_all: row.review_all,
        request_key: row.request_key,
        supplied_thread: row.supplied_thread,
        thread: row
            .thread
            .map(|number| {
                MessageId::try_from_db(number).ok_or(StoreError::Corrupt("plan_candidates.thread"))
            })
            .transpose()?,
        kind: CandidateKind::parse(&row.kind).ok_or(StoreError::Corrupt("plan_candidates.kind"))?,
        reason: row.candidate_reason,
        criteria,
        operations: read_operations(&row.operations)?,
        exposure: read_exposure(&row.exposure, row.spend)?,
        decision,
        latest_version: count(row.latest_version, "plan_candidates.version")?,
    })
}

fn read_exposure(json: &str, spend: Option<i64>) -> Result<Exposure, StoreError> {
    let corrupt = || StoreError::Corrupt("plan_candidate_exposure");
    let rows: Vec<(String, String)> = serde_json::from_str(json).map_err(|_| corrupt())?;
    let mut exposure = Exposure {
        spend_micro_usd: spend
            .map(|spend| {
                u64::try_from(spend).map_err(|_| StoreError::Corrupt("plan_candidate_spend"))
            })
            .transpose()?,
        ..Exposure::default()
    };
    for (kind, value) in rows {
        let set = match kind.as_str() {
            "provider" => &mut exposure.providers,
            "payer" => &mut exposure.payers,
            "external_resource" => &mut exposure.external_resources,
            _ => return Err(corrupt()),
        };
        set.insert(value);
    }
    Ok(exposure)
}

/// One `plan_operations` row as the candidate read aggregates it.
type OperationRow = (
    String,
    Option<i64>,
    Option<i64>,
    Option<String>,
    Option<String>,
    Option<i64>,
    Option<i64>,
);

/// A split is stored as one row per new child; consecutive rows of one source make one operation again.
fn read_operations(json: &str) -> Result<Vec<Operation>, StoreError> {
    let corrupt = || StoreError::Corrupt("plan_operations");
    let task = |number: Option<i64>| number.and_then(TaskId::try_from_db).ok_or_else(corrupt);
    let rows: Vec<OperationRow> = serde_json::from_str(json).map_err(|_| corrupt())?;
    let mut operations: Vec<Operation> = Vec::with_capacity(rows.len());
    for (op, subject, needs, new_key, criterion, evidence, flow) in rows {
        let operation = match op.as_str() {
            "split" => {
                let source = task(subject)?;
                let child = new_key.ok_or_else(corrupt)?;
                if let Some(Operation::Split { task, into }) = operations.last_mut()
                    && *task == source
                {
                    into.push(child);
                    continue;
                }
                Operation::Split {
                    task: source,
                    into: vec![child],
                }
            }
            "order" => Operation::Order {
                task: task(subject)?,
                after: task(needs)?,
            },
            "add_prerequisite" => Operation::AddPrerequisite {
                task: task(subject)?,
                needs: match (needs, new_key) {
                    (Some(number), None) => PlanRef::Existing(task(Some(number))?),
                    (None, Some(key)) => PlanRef::Key(key),
                    _ => return Err(corrupt()),
                },
            },
            "retry" => Operation::Retry {
                failure: match (criterion, evidence, flow) {
                    (Some(key), Some(number), None) => Failure::Criterion {
                        key,
                        evidence: count(number, "plan_operations.evidence_number")?,
                    },
                    (None, None, Some(feature)) => Failure::Flow {
                        feature: task(Some(feature))?,
                    },
                    _ => return Err(corrupt()),
                },
                task: new_key.ok_or_else(corrupt)?,
            },
            "adopt" => Operation::Adopt {
                task: task(subject)?,
            },
            _ => return Err(corrupt()),
        };
        operations.push(operation);
    }
    Ok(operations)
}

/// The columns of one stored row: op, task, needs, new key, criterion, evidence and flow feature.
type OperationColumns<'a> = (
    &'static str,
    Option<i64>,
    Option<i64>,
    Option<&'a str>,
    Option<&'a str>,
    Option<i64>,
    Option<i64>,
);

fn operation_rows(operation: &Operation) -> Result<Vec<OperationColumns<'_>>, StoreError> {
    Ok(match operation {
        Operation::Split { task, into } => {
            if into.is_empty() {
                return Err(StoreError::Invalid("a split names at least one child"));
            }
            into.iter()
                .map(|child| {
                    (
                        "split",
                        Some(task.to_db()),
                        None,
                        Some(child.as_str()),
                        None,
                        None,
                        None,
                    )
                })
                .collect()
        }
        Operation::Order { task, after } => {
            vec![(
                "order",
                Some(task.to_db()),
                Some(after.to_db()),
                None,
                None,
                None,
                None,
            )]
        }
        Operation::AddPrerequisite { task, needs } => {
            let (number, key) = match needs {
                PlanRef::Existing(id) => (Some(id.to_db()), None),
                PlanRef::Key(key) => (None, Some(key.as_str())),
            };
            vec![(
                "add_prerequisite",
                Some(task.to_db()),
                number,
                key,
                None,
                None,
                None,
            )]
        }
        Operation::Retry { failure, task } => {
            let (criterion, evidence, flow) = match failure {
                Failure::Criterion { key, evidence } => {
                    (Some(key.as_str()), Some(i64::from(*evidence)), None)
                }
                Failure::Flow { feature } => (None, None, Some(feature.to_db())),
            };
            vec![(
                "retry",
                None,
                None,
                Some(task.as_str()),
                criterion,
                evidence,
                flow,
            )]
        }
        Operation::Adopt { task } => {
            vec![("adopt", Some(task.to_db()), None, None, None, None, None)]
        }
    })
}

pub async fn get(
    conn: &mut SqliteConnection,
    name: &str,
    version: Option<u32>,
) -> Result<Option<PlanCandidate>, StoreError> {
    let version = version.map(i64::from);
    select_candidates!(
        "WHERE c.name = ? AND c.version = COALESCE(?, (SELECT MAX(version) FROM plan_candidates WHERE name = c.name))",
        name, version
    )
    .fetch_optional(conn)
    .await?
    .map(candidate)
    .transpose()
}

/// The exact command for this request, not the latest version of its name.
pub async fn receipt(
    conn: &mut SqliteConnection,
    author: &str,
    request_key: &str,
) -> Result<Option<PlanCandidate>, StoreError> {
    select_candidates!(
        "WHERE c.author = ? AND c.request_key = ?",
        author,
        request_key
    )
    .fetch_optional(conn)
    .await?
    .map(candidate)
    .transpose()
}

/// Latest versions only. A superseded version is no longer awaiting a decision.
pub async fn list(
    conn: &mut SqliteConnection,
    pending_only: bool,
    after: Option<&str>,
    limit: u32,
) -> Result<Vec<PlanCandidate>, StoreError> {
    let after = after.unwrap_or_default();
    let limit = i64::from(limit);
    select_candidates!(
        "WHERE c.name > ? AND (NOT ? OR d.action IS NULL)
           AND c.version = (SELECT MAX(version) FROM plan_candidates WHERE name = c.name)
         ORDER BY c.name LIMIT ?",
        after,
        pending_only,
        limit
    )
    .fetch_all(conn)
    .await?
    .into_iter()
    .map(candidate)
    .collect()
}

/// A new candidate can supersede an undecided version, but cannot hide a prior publication.
pub async fn milestone_plans(
    conn: &mut SqliteConnection,
    milestone: MilestoneId,
) -> Result<Vec<PlanCandidate>, StoreError> {
    let number = milestone.to_db();
    select_candidates!(
        "WHERE m.number = ? AND (d.milestone_number IS NOT NULL
            OR c.version = (SELECT MAX(version) FROM plan_candidates WHERE name = c.name))
         ORDER BY c.name, c.version",
        number
    )
    .fetch_all(conn)
    .await?
    .into_iter()
    .map(candidate)
    .collect()
}

/// The published revisions of a milestone in revision order, each with the candidate that made it.
pub async fn milestone_revisions(
    conn: &mut SqliteConnection,
    milestone: MilestoneId,
) -> Result<Vec<PlanCandidate>, StoreError> {
    let number = milestone.to_db();
    select_candidates!(
        "WHERE EXISTS (SELECT 1 FROM plan_decisions x
                       WHERE x.name = c.name AND x.version = c.version AND x.milestone_number = ?)
         ORDER BY d.expected_plan_revision",
        number
    )
    .fetch_all(conn)
    .await?
    .into_iter()
    .map(candidate)
    .collect()
}

pub async fn pending_draft(conn: &mut SqliteConnection, draft: &str) -> Result<bool, StoreError> {
    Ok(sqlx::query_scalar!(
        r#"SELECT EXISTS(
               SELECT 1 FROM plan_candidates c
               LEFT JOIN plan_decisions d ON d.name = c.name AND d.version = c.version
               WHERE c.source_draft = ? AND d.action IS NULL
                 AND c.version = (SELECT MAX(version) FROM plan_candidates WHERE name = c.name)
           ) AS "pending!: bool""#,
        draft
    )
    .fetch_one(conn)
    .await?)
}

pub async fn revision(
    conn: &mut SqliteConnection,
    milestone: MilestoneId,
) -> Result<u32, StoreError> {
    let number = milestone.to_db();
    let revision = sqlx::query_scalar!(
        r#"SELECT COALESCE(MAX(expected_plan_revision) + 1, 0) AS "revision!: i64"
           FROM plan_decisions WHERE milestone_number = ?"#,
        number
    )
    .fetch_one(conn)
    .await?;
    count(revision, "plan_decisions.expected_plan_revision")
}

/// The current owner of each task: ownership survives a new goal version or a later plan for the same milestone, and a cancellation releases it.
pub async fn owners(conn: &mut SqliteConnection) -> Result<Vec<(TaskId, MilestoneId)>, StoreError> {
    sqlx::query!(
        r#"SELECT task_number AS "task_number!: i64", milestone_number AS "milestone!: i64"
           FROM milestone_task_owners"#
    )
    .fetch_all(conn)
    .await?
    .into_iter()
    .map(|row| {
        let task = TaskId::try_from_db(row.task_number)
            .ok_or(StoreError::Corrupt("plan_candidate_tasks.task_number"))?;
        Ok((task, milestone_id(row.milestone)?))
    })
    .collect()
}

/// Whether the task's current owner is a milestone of a goal that has an approved version that is not yet achieved.
pub async fn owned_by_active_goal(
    conn: &mut SqliteConnection,
    task: TaskId,
) -> Result<bool, StoreError> {
    let number = task.to_db();
    Ok(sqlx::query_scalar!(
        r#"SELECT EXISTS(
               SELECT 1 FROM milestone_task_owners p
               JOIN (SELECT goal_id, MAX(version) AS version FROM goal_decisions WHERE action = 'approve' GROUP BY goal_id) a
                 ON a.goal_id = p.goal_id
               WHERE p.task_number = ?
                 AND NOT EXISTS (SELECT 1 FROM goal_outcomes o WHERE o.goal_id = a.goal_id AND o.version = a.version)
           ) AS "owned!: bool""#,
        number
    )
    .fetch_one(conn)
    .await?)
}

/// The goal and active version whose published milestone work holds `task`, while that version is not achieved: the goal [`owned_by_active_goal`] finds.
pub async fn active_goal_of(
    conn: &mut SqliteConnection,
    task: TaskId,
) -> Result<Option<(GoalId, u32)>, StoreError> {
    let number = task.to_db();
    let row = sqlx::query!(
        r#"SELECT g.number AS "goal!: i64", a.version AS "version!: i64"
           FROM milestone_task_owners p
           JOIN (SELECT goal_id, MAX(version) AS version FROM goal_decisions WHERE action = 'approve' GROUP BY goal_id) a
             ON a.goal_id = p.goal_id
           JOIN goals g ON g.id = a.goal_id
           WHERE p.task_number = ?
             AND NOT EXISTS (SELECT 1 FROM goal_outcomes o WHERE o.goal_id = a.goal_id AND o.version = a.version)
           LIMIT 1"#,
        number
    )
    .fetch_optional(conn)
    .await?;
    row.map(|row| {
        Ok((
            GoalId::try_from_db(row.goal).ok_or(StoreError::Corrupt("goals.number"))?,
            count(row.version, "goal_decisions.version")?,
        ))
    })
    .transpose()
}

/// The goals and active versions a milestone of which currently owns, by any ownership record, an open task of the area named `area`, in goal order: [`active_goal_of`] for each task that carries the area's label and is neither Done nor archived.
pub async fn active_goals_of_area(
    conn: &mut SqliteConnection,
    area: &str,
) -> Result<Vec<(GoalId, u32)>, StoreError> {
    let rows = sqlx::query!(
        r#"SELECT DISTINCT g.number AS "goal!: i64", a.version AS "version!: i64"
           FROM areas ar
           JOIN task_labels tl ON tl.label_id = ar.label_id
           JOIN tasks t ON t.id = tl.task_id AND t.status <> 'done' AND t.archived_at IS NULL
           JOIN milestone_task_owners p ON p.task_number = t.number
           JOIN (SELECT goal_id, MAX(version) AS version FROM goal_decisions WHERE action = 'approve' GROUP BY goal_id) a
             ON a.goal_id = p.goal_id
           JOIN goals g ON g.id = a.goal_id
           WHERE ar.name = ?
             AND NOT EXISTS (SELECT 1 FROM goal_outcomes o WHERE o.goal_id = a.goal_id AND o.version = a.version)
           ORDER BY g.number"#,
        area
    )
    .fetch_all(conn)
    .await?;
    rows.into_iter()
        .map(|row| {
            Ok((
                GoalId::try_from_db(row.goal).ok_or(StoreError::Corrupt("goals.number"))?,
                count(row.version, "goal_decisions.version")?,
            ))
        })
        .collect()
}

/// Only the tasks a milestone currently owns belong to it, not their prerequisites; a task moved to another milestone shows there.
pub(super) async fn board_owners(
    conn: &mut SqliteConnection,
) -> Result<BTreeMap<TaskId, TaskOwner>, StoreError> {
    let rows = sqlx::query!(
        r#"SELECT p.task_number AS "task_number!: i64", g.number AS "goal!: i64",
                  p.goal_version AS "goal_version!: i64", p.milestone_number AS "milestone!: i64"
           FROM milestone_task_owners p
           JOIN goals g ON g.id = p.goal_id
           JOIN tasks t ON t.number = p.task_number
           WHERE t.archived_at IS NULL"#
    )
    .fetch_all(conn)
    .await?;
    let mut owners = BTreeMap::new();
    for row in rows {
        let task = TaskId::try_from_db(row.task_number)
            .ok_or(StoreError::Corrupt("plan_candidate_tasks.task_number"))?;
        let owner = TaskOwner {
            goal: GoalId::try_from_db(row.goal).ok_or(StoreError::Corrupt("goals.number"))?,
            goal_version: count(row.goal_version, "plan_candidates.goal_version")?,
            milestone: milestone_id(row.milestone)?,
        };
        owners.insert(task, owner);
    }
    Ok(owners)
}

/// Only an approval replaces the active graph, not a new draft or a return.
pub async fn prerequisites(
    conn: &mut SqliteConnection,
) -> Result<Vec<(MilestoneId, MilestoneId)>, StoreError> {
    sqlx::query!(
        r#"WITH active AS (
             SELECT goal_id, MAX(version) AS version FROM goal_decisions WHERE action = 'approve' GROUP BY goal_id
         )
         SELECT m.number AS "milestone!: i64", p.number AS "prerequisite!: i64" FROM active a
         JOIN milestone_needs n ON n.goal_id = a.goal_id AND n.version = a.version
         JOIN milestones m ON m.goal_id = n.goal_id AND m.key = n.milestone_key
         JOIN milestones p ON p.goal_id = n.goal_id AND p.key = n.needs_key"#
    )
    .fetch_all(conn)
    .await?
    .into_iter()
    .map(|row| Ok((milestone_id(row.milestone)?, milestone_id(row.prerequisite)?)))
    .collect()
}

pub async fn insert(tx: &mut WriteTx, candidate: &PlanCandidate) -> Result<(), StoreError> {
    let version = i64::from(candidate.version);
    let created_at = candidate.created_at.as_millis();
    let goal = candidate.scope.map(|s| s.goal.to_db());
    let goal_version = candidate.scope.map(|s| i64::from(s.goal_version));
    let milestone = candidate.scope.map(|s| s.milestone.to_db());
    let revision = candidate.scope.map(|s| i64::from(s.expected_plan_revision));
    let thread = candidate.thread.map(MessageId::to_db);
    let mut position = 0_i64;
    for operation in &candidate.operations {
        for (op, task, needs, new_key, criterion, evidence, flow) in operation_rows(operation)? {
            position += 1;
            sqlx::query!(
                "INSERT INTO plan_operations
                     (name, version, position, op, task_number, needs_number, new_key, criterion_key, evidence_number, flow_task_number)
                 VALUES (?, ?, ?, ?, ?, ?, ?, ?, ?, ?)",
                candidate.name, version, position, op, task, needs, new_key, criterion, evidence, flow
            )
            .execute(tx.conn())
            .await?;
        }
    }
    for criterion in &candidate.criteria {
        sqlx::query!(
            "INSERT INTO plan_candidate_criteria (name, version, criterion_key) VALUES (?, ?, ?)",
            candidate.name,
            version,
            criterion
        )
        .execute(tx.conn())
        .await?;
    }
    let exposure = &candidate.exposure;
    for (kind, values) in [
        ("provider", &exposure.providers),
        ("payer", &exposure.payers),
        ("external_resource", &exposure.external_resources),
    ] {
        for value in values {
            sqlx::query!(
                "INSERT INTO plan_candidate_exposure (name, version, kind, value) VALUES (?, ?, ?, ?)",
                candidate.name,
                version,
                kind,
                value
            )
            .execute(tx.conn())
            .await?;
        }
    }
    if let Some(spend) = exposure.spend_micro_usd {
        let spend =
            i64::try_from(spend).map_err(|_| StoreError::Invalid("spending out of range"))?;
        sqlx::query!(
            "INSERT INTO plan_candidate_spend (name, version, spend_micro_usd) VALUES (?, ?, ?)",
            candidate.name,
            version,
            spend
        )
        .execute(tx.conn())
        .await?;
    }
    let kind = candidate.kind.as_str();
    sqlx::query!(
        "INSERT INTO plan_candidates
             (name, version, summary, author, created_at, source_draft, goal_id, goal_version,
              milestone_key, expected_plan_revision, command, review_all, request_key, thread, supplied_thread,
              kind, reason)
         VALUES (?1, ?2, ?3, ?4, ?5, ?6, (SELECT id FROM goals WHERE number = ?7), ?8,
                 (SELECT m.key FROM milestones m JOIN goals g ON g.id = m.goal_id WHERE g.number = ?7 AND m.number = ?9),
                 ?10, ?11, ?12, ?13, ?14, ?15, ?16, ?17)",
        candidate.name, version, candidate.summary, candidate.author, created_at,
        candidate.source_draft, goal, goal_version, milestone, revision, candidate.command,
        candidate.review_all, candidate.request_key, thread, candidate.supplied_thread,
        kind, candidate.reason
    )
    .execute(tx.conn())
    .await?;
    Ok(())
}

/// The caller creates tasks in this same write. Inserting the decision last seals
/// the complete mapping and, for milestone publications, advances its revision.
/// An adoption maps the existing tasks it adopts as adoption records, which leave
/// the receipt of the plan that created each task as it is.
pub async fn decide(
    tx: &mut WriteTx,
    candidate: &PlanCandidate,
    decision: &PlanDecision,
) -> Result<(), StoreError> {
    let version = i64::from(candidate.version);
    for (position, (key, task)) in (1_i64..).zip(&decision.tasks) {
        let number = task.to_db();
        if candidate.kind == CandidateKind::Adoption {
            // A task's first owner is an adoption record; a task that already had an owner, whose goal a cancellation released, moves.
            sqlx::query!(
                "INSERT INTO milestone_adoptions (name, version, position, task_number)
                 SELECT ?1, ?2, ?3, ?4
                 WHERE NOT EXISTS (SELECT 1 FROM milestone_task_records WHERE task_number = ?4)",
                candidate.name,
                version,
                position,
                number
            )
            .execute(tx.conn())
            .await?;
            sqlx::query!(
                "INSERT INTO milestone_task_moves (task_number, kind, name, version, position)
                 SELECT ?4, 'adoption', ?1, ?2, ?3
                 WHERE NOT EXISTS (SELECT 1 FROM milestone_adoptions WHERE name = ?1 AND version = ?2 AND position = ?3)",
                candidate.name, version, position, number
            )
            .execute(tx.conn())
            .await?;
        } else {
            sqlx::query!(
                "INSERT INTO plan_candidate_tasks (name, version, position, key, task_number) VALUES (?, ?, ?, ?, ?)",
                candidate.name, version, position, key, number
            )
            .execute(tx.conn())
            .await?;
        }
    }
    let scope = candidate
        .scope
        .filter(|_| decision.action != "request_changes");
    let milestone = scope.map(|s| s.milestone.to_db());
    let revision = scope.map(|s| i64::from(s.expected_plan_revision));
    let at = decision.at.as_millis();
    sqlx::query!(
        "INSERT INTO plan_decisions (name, version, action, actor, created_at, reason, milestone_number, expected_plan_revision, delegation_digest)
         VALUES (?, ?, ?, ?, ?, ?, ?, ?, ?)",
        candidate.name, version, decision.action, decision.actor, at, decision.reason, milestone, revision,
        decision.delegation_digest
    )
    .execute(tx.conn())
    .await?;
    Ok(())
}

/// The delegated revisions of one goal version, adoptions left out since the revision limit does not bound them, and, for each failure subject, the retries they published.
pub async fn delegation_usage(
    conn: &mut SqliteConnection,
    goal: GoalId,
    version: u32,
) -> Result<(u32, Vec<(RetrySubject, u32)>), StoreError> {
    let number = goal.to_db();
    let version = i64::from(version);
    let revisions = sqlx::query_scalar!(
        r#"SELECT COUNT(*) AS "count!: i64" FROM plan_decisions d
           JOIN plan_candidates c ON c.name = d.name AND c.version = d.version
           JOIN goals g ON g.id = c.goal_id
           WHERE d.action = 'delegated' AND c.kind <> 'adoption' AND g.number = ? AND c.goal_version = ?"#,
        number,
        version
    )
    .fetch_one(&mut *conn)
    .await?;
    let retries = sqlx::query!(
        r#"SELECT o.criterion_key, o.flow_task_number, COUNT(*) AS "count!: i64" FROM plan_operations o
           JOIN plan_decisions d ON d.name = o.name AND d.version = o.version
           JOIN plan_candidates c ON c.name = o.name AND c.version = o.version
           JOIN goals g ON g.id = c.goal_id
           WHERE o.op = 'retry' AND d.action = 'delegated' AND g.number = ? AND c.goal_version = ?
           GROUP BY o.criterion_key, o.flow_task_number
           ORDER BY o.criterion_key, o.flow_task_number"#,
        number,
        version
    )
    .fetch_all(conn)
    .await?
    .into_iter()
    .map(|row| {
        let subject = match (row.criterion_key, row.flow_task_number) {
            (Some(key), None) => RetrySubject::Criterion(key),
            (None, Some(feature)) => RetrySubject::Flow(
                TaskId::try_from_db(feature)
                    .ok_or(StoreError::Corrupt("plan_operations.flow_task_number"))?,
            ),
            _ => return Err(StoreError::Corrupt("plan_operations")),
        };
        Ok((subject, count(row.count, "plan_operations")?))
    })
    .collect::<Result<_, StoreError>>()?;
    Ok((count(revisions, "plan_decisions")?, retries))
}

/// The spending the delegated revisions of one goal version declared together, in micro-dollars.
pub async fn delegated_spend(
    conn: &mut SqliteConnection,
    goal: GoalId,
    version: u32,
) -> Result<u64, StoreError> {
    let number = goal.to_db();
    let version = i64::from(version);
    let spend = sqlx::query_scalar!(
        r#"SELECT COALESCE(SUM(s.spend_micro_usd), 0) AS "spend!: i64" FROM plan_decisions d
           JOIN plan_candidates c ON c.name = d.name AND c.version = d.version
           JOIN plan_candidate_spend s ON s.name = d.name AND s.version = d.version
           JOIN goals g ON g.id = c.goal_id
           WHERE d.action = 'delegated' AND g.number = ? AND c.goal_version = ?"#,
        number,
        version
    )
    .fetch_one(conn)
    .await?;
    u64::try_from(spend).map_err(|_| StoreError::Corrupt("plan_candidate_spend"))
}

/// What the store says about a task an amendment names, beside its task row, labels and edges.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SubjectRow {
    /// The milestone that owns the task now, by its latest ownership record; none once a cancellation released it.
    pub owner: Option<MilestoneId>,
    /// An unreleased implementation claim, stale or not: its holder may still be working.
    pub live_claim: bool,
    pub ever_had_workspace: bool,
    /// A plain checklist step not yet ticked; a linked child is not a step.
    pub plain_unticked_steps: bool,
    /// The nearest parent-linked ancestor that is a feature parent.
    pub parent_feature: Option<TaskId>,
}

/// `None` when the task does not exist.
pub async fn subject(
    conn: &mut SqliteConnection,
    task: TaskId,
) -> Result<Option<SubjectRow>, StoreError> {
    let number = task.to_db();
    let Some(row) = sqlx::query!(
        r#"SELECT
               (SELECT o.milestone_number FROM milestone_task_owners o
                WHERE o.task_number = t.number) AS "owner?: i64",
               EXISTS (SELECT 1 FROM claims c
                       WHERE c.task_id = t.id AND c.kind = 'implementation' AND c.released_at IS NULL) AS "live_claim!: bool",
               EXISTS (SELECT 1 FROM workspaces w WHERE w.task_id = t.id AND w.kind = 'task') AS "workspace!: bool",
               EXISTS (SELECT 1 FROM checklist_items i JOIN checklists c ON c.id = i.checklist_id
                       WHERE c.task_id = t.id AND i.text IS NOT NULL AND i.done_at IS NULL) AS "steps!: bool"
           FROM tasks t WHERE t.number = ?"#,
        number
    )
    .fetch_optional(&mut *conn)
    .await?
    else {
        return Ok(None);
    };
    let parent_feature = sqlx::query_scalar!(
        r#"WITH RECURSIVE up (id, depth) AS (
               SELECT c.task_id, 1 FROM checklist_items i JOIN checklists c ON c.id = i.checklist_id
               WHERE i.linked_task_id = (SELECT id FROM tasks WHERE number = ?1)
               UNION
               SELECT c.task_id, up.depth + 1 FROM up
               JOIN checklist_items i ON i.linked_task_id = up.id
               JOIN checklists c ON c.id = i.checklist_id
               WHERE up.depth < 1000
           )
           SELECT t.number AS "number!: i64" FROM up JOIN tasks t ON t.id = up.id
           WHERE t.feature = 1 ORDER BY up.depth, t.number LIMIT 1"#,
        number
    )
    .fetch_optional(conn)
    .await?
    .map(|number| TaskId::try_from_db(number).ok_or(StoreError::Corrupt("tasks.number")))
    .transpose()?;
    Ok(Some(SubjectRow {
        owner: row.owner.map(milestone_id).transpose()?,
        live_claim: row.live_claim,
        ever_had_workspace: row.workspace,
        plain_unticked_steps: row.steps,
        parent_feature,
    }))
}
