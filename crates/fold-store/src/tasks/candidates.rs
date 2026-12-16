use std::collections::BTreeMap;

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
    pub decision: Option<PlanDecision>,
    pub latest_version: u32,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PlanDecision {
    pub action: String,
    pub actor: String,
    pub at: Timestamp,
    pub reason: Option<String>,
    /// Original command order, including numbers of tasks subsequently deleted.
    pub tasks: Vec<(String, TaskId)>,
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
    action: Option<String>,
    actor: Option<String>,
    decided_at: Option<i64>,
    reason: Option<String>,
    tasks: Option<String>,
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
                      d.action AS "action?: String", d.actor AS "actor?: String",
                      d.created_at AS "decided_at?: i64", d.reason AS "reason?: String",
                      CASE WHEN d.action IN ('approve_and_publish', 'terminal_consent') THEN (
                          SELECT json_group_array(json_array(t.key, ? || t.task_number))
                          FROM (SELECT key, task_number FROM plan_candidate_tasks
                                WHERE name = c.name AND version = c.version ORDER BY position) t
                      ) END AS "tasks?: String",
                      (SELECT MAX(version) FROM plan_candidates WHERE name = c.name) AS "latest_version!: i64"
               FROM plan_candidates c
               LEFT JOIN goals g ON g.id = c.goal_id
               LEFT JOIN milestones m ON m.goal_id = c.goal_id AND m.key = c.milestone_key
               LEFT JOIN plan_decisions d ON d.name = c.name AND d.version = c.version "# + $tail,
            TaskId::PREFIX $(, $arg)*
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
        }),
        _ => return Err(StoreError::Corrupt("plan_decisions")),
    };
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
        decision,
        latest_version: count(row.latest_version, "plan_candidates.version")?,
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

/// Ownership survives a new goal version or a later plan for the same milestone.
pub async fn owners(conn: &mut SqliteConnection) -> Result<Vec<(TaskId, MilestoneId)>, StoreError> {
    sqlx::query!(
        r#"SELECT t.task_number, d.milestone_number AS "milestone!: i64"
           FROM plan_decisions d JOIN plan_candidate_tasks t ON t.name = d.name AND t.version = d.version
           WHERE d.milestone_number IS NOT NULL"#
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

/// Only the tasks on a sealed milestone receipt belong to it, not their prerequisites.
pub(super) async fn board_owners(
    conn: &mut SqliteConnection,
) -> Result<BTreeMap<TaskId, TaskOwner>, StoreError> {
    let rows = sqlx::query!(
        r#"SELECT p.task_number, g.number AS "goal!: i64", c.goal_version AS "goal_version!: i64",
                  d.milestone_number AS "milestone!: i64"
           FROM plan_decisions d
           JOIN plan_candidates c ON c.name = d.name AND c.version = d.version
           JOIN goals g ON g.id = c.goal_id
           JOIN plan_candidate_tasks p ON p.name = d.name AND p.version = d.version
           JOIN tasks t ON t.number = p.task_number
           WHERE d.milestone_number IS NOT NULL AND t.archived_at IS NULL"#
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
    sqlx::query!(
        "INSERT INTO plan_candidates
             (name, version, summary, author, created_at, source_draft, goal_id, goal_version,
              milestone_key, expected_plan_revision, command, review_all, request_key, thread, supplied_thread)
         VALUES (?1, ?2, ?3, ?4, ?5, ?6, (SELECT id FROM goals WHERE number = ?7), ?8,
                 (SELECT m.key FROM milestones m JOIN goals g ON g.id = m.goal_id WHERE g.number = ?7 AND m.number = ?9),
                 ?10, ?11, ?12, ?13, ?14, ?15)",
        candidate.name, version, candidate.summary, candidate.author, created_at,
        candidate.source_draft, goal, goal_version, milestone, revision, candidate.command,
        candidate.review_all, candidate.request_key, thread, candidate.supplied_thread
    )
    .execute(tx.conn())
    .await?;
    Ok(())
}

/// The caller creates tasks in this same write. Inserting the decision last seals
/// the complete mapping and, for milestone publications, advances its revision.
pub async fn decide(
    tx: &mut WriteTx,
    candidate: &PlanCandidate,
    decision: &PlanDecision,
) -> Result<(), StoreError> {
    let version = i64::from(candidate.version);
    for (position, (key, task)) in (1_i64..).zip(&decision.tasks) {
        let number = task.to_db();
        sqlx::query!(
            "INSERT INTO plan_candidate_tasks (name, version, position, key, task_number) VALUES (?, ?, ?, ?, ?)",
            candidate.name, version, position, key, number
        )
        .execute(tx.conn())
        .await?;
    }
    let scope = candidate
        .scope
        .filter(|_| decision.action != "request_changes");
    let milestone = scope.map(|s| s.milestone.to_db());
    let revision = scope.map(|s| i64::from(s.expected_plan_revision));
    let at = decision.at.as_millis();
    sqlx::query!(
        "INSERT INTO plan_decisions (name, version, action, actor, created_at, reason, milestone_number, expected_plan_revision)
         VALUES (?, ?, ?, ?, ?, ?, ?, ?)",
        candidate.name, version, decision.action, decision.actor, at, decision.reason, milestone, revision
    )
    .execute(tx.conn())
    .await?;
    Ok(())
}
