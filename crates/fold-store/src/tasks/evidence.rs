pub use fold_core::tasks::evidence::WorkRow;
use fold_core::{
    CheckRunId, GoalId, MilestoneId, RequestId, RevisionId, TaskId, TaskStatus, Timestamp,
};
use sqlx::SqliteConnection;

use super::flow_tests;
use crate::columns::{count, time};
use crate::{StoreError, WriteTx};

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct EvidenceRow {
    pub version: u32,
    pub key: String,
    pub number: u32,
    pub actor: String,
    pub created_at: Timestamp,
    pub passed: bool,
    pub revision: RevisionId,
    pub check: Option<CheckRunId>,
    pub task: Option<TaskId>,
    pub origin: Option<String>,
    pub note: String,
    pub scope: String,
    pub request_key: String,
    pub regression: Option<RequestId>,
    pub invalidates: Option<u32>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct OutcomeRow {
    pub revision: RevisionId,
    pub created_at: Timestamp,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SourceRow {
    pub passed: bool,
    pub revision: RevisionId,
    pub task: TaskId,
    /// Compare only within the same source kind; never expose this as a public id.
    pub order: i64,
    /// The completion high-water mark at capture, not at verdict time.
    pub boundary: Option<i64>,
}

fn revision(number: i64) -> Result<RevisionId, StoreError> {
    RevisionId::try_from_db(number).ok_or(StoreError::Corrupt("revisions.number"))
}

fn task_id(number: i64) -> Result<TaskId, StoreError> {
    TaskId::try_from_db(number).ok_or(StoreError::Corrupt("tasks.number"))
}

fn goal_id(number: i64) -> Result<GoalId, StoreError> {
    GoalId::try_from_db(number).ok_or(StoreError::Corrupt("goals.number"))
}

pub async fn head(conn: &mut SqliteConnection) -> Result<RevisionId, StoreError> {
    let number = sqlx::query_scalar!(
        "SELECT r.number FROM refs f JOIN revisions r ON r.id = f.revision_id WHERE f.name = 'main'"
    )
    .fetch_one(conn)
    .await?;
    revision(number)
}

/// The immutable publication mapping drives this read, even after task deletion.
/// A reopened task has no current completion; wall times need not be distinct.
/// UNION visits each prerequisite once per milestone, including standalone
/// tasks. A task directly owned by that milestone keeps its plan revision.
pub async fn work(
    conn: &mut SqliteConnection,
    goal: GoalId,
    version: u32,
) -> Result<Vec<WorkRow>, StoreError> {
    let goal = goal.to_db();
    let version = i64::from(version);
    sqlx::query!(
        r#"WITH RECURSIVE owned(milestone, task_number, plan_revision) AS (
               SELECT d.milestone_number, m.task_number, d.expected_plan_revision + 1
               FROM goals g JOIN plan_candidates c ON c.goal_id = g.id
               JOIN plan_decisions d ON d.name = c.name AND d.version = c.version
               JOIN plan_candidate_tasks m ON m.name = d.name AND m.version = d.version
               WHERE g.number = ? AND c.goal_version = ? AND d.milestone_number IS NOT NULL
           ), relevant(milestone, task_number) AS (
               SELECT milestone, task_number FROM owned
               UNION
               SELECT x.milestone, n.number FROM relevant x JOIN tasks t ON t.number = x.task_number
               JOIN dependencies d ON d.task_id = t.id JOIN tasks n ON n.id = d.needs_task_id
           )
           SELECT x.milestone AS "milestone!: i64", x.task_number AS "task_number!: i64",
                  COALESCE(m.plan_revision, 0) AS "plan_revision!: i64",
                  (t.archived_at IS NULL AND t.status = 'done' AND a.id IS NOT NULL
                   AND (a.integration_id IS NULL OR r.id IS NOT NULL)) AS "complete!: bool",
                  a.id AS "completion?: i64", r.number AS "revision?: i64",
                  CASE WHEN t.archived_at IS NULL THEN t.status END AS "status?: String"
           FROM relevant x LEFT JOIN owned m ON m.milestone = x.milestone AND m.task_number = x.task_number
           LEFT JOIN tasks t ON t.number = x.task_number
           LEFT JOIN completions a ON a.id = (SELECT MAX(id) FROM completions WHERE task_id = t.id)
             AND NOT EXISTS (SELECT 1 FROM task_reopens WHERE completion_id = a.id)
           LEFT JOIN integrations i ON i.id = a.integration_id AND i.result = 'succeeded'
           LEFT JOIN revisions r ON r.id = i.revision_id AND r.integration_id = i.id
           ORDER BY x.task_number, x.milestone"#,
        goal,
        version
    )
    .fetch_all(conn)
    .await?
    .into_iter()
    .map(|row| {
        Ok(WorkRow {
            milestone: MilestoneId::try_from_db(row.milestone)
                .ok_or(StoreError::Corrupt("milestones.number"))?,
            task: task_id(row.task_number)?,
            owned: row.plan_revision != 0,
            complete: row.complete,
            completion: row.completion,
            revision: row.revision.map(revision).transpose()?,
            plan_revision: count(row.plan_revision, "plan_decisions.expected_plan_revision")?,
            status: row
                .status
                .map(|status| {
                    status
                        .parse::<TaskStatus>()
                        .map_err(|_| StoreError::Corrupt("tasks.status"))
                })
                .transpose()?,
        })
    })
    .collect()
}

/// A replacement draft or return does not displace the active approval.
pub async fn affected(
    conn: &mut SqliteConnection,
    tasks: &[TaskId],
) -> Result<Vec<(GoalId, u32)>, StoreError> {
    if tasks.is_empty() {
        return Ok(Vec::new());
    }
    let numbers = serde_json::to_string(&tasks.iter().map(|task| task.to_db()).collect::<Vec<_>>())
        .map_err(|_| StoreError::Invalid("goal task numbers"))?;
    sqlx::query!(
        r#"WITH RECURSIVE impacted(number) AS (
               SELECT value FROM json_each(?) WHERE EXISTS (SELECT 1 FROM plan_candidate_tasks)
               UNION
               SELECT t.number FROM impacted x JOIN tasks n ON n.number = x.number
               JOIN dependencies d ON d.needs_task_id = n.id JOIN tasks t ON t.id = d.task_id
           )
           SELECT DISTINCT g.number, c.goal_version AS "version!: i64"
           FROM plan_candidate_tasks m JOIN plan_candidates c ON c.name = m.name AND c.version = m.version
           JOIN goals g ON g.id = c.goal_id
           WHERE m.task_number IN (SELECT number FROM impacted)
             AND c.goal_version = (SELECT MAX(version) FROM goal_decisions WHERE goal_id = g.id AND action = 'approve')
           ORDER BY g.number"#,
        numbers
    )
    .fetch_all(conn)
    .await?
    .into_iter()
    .map(|row| Ok((goal_id(row.number)?, count(row.version, "plan_candidates.goal_version")?)))
    .collect()
}

/// Resolve the same facts the insert trigger checks. The revision is the final
/// tested tree even when this task integrated earlier in a batch.
pub async fn check_source(
    conn: &mut SqliteConnection,
    run: CheckRunId,
    task: TaskId,
) -> Result<Option<SourceRow>, StoreError> {
    let order = run.to_db();
    let number = task.to_db();
    sqlx::query_scalar!(
        r#"SELECT s.revision_number AS "revision!: i64" FROM goal_check_sources s
           JOIN tasks t ON t.id = s.task_id WHERE s.check_number = ? AND t.number = ?"#,
        order,
        number
    )
    .fetch_optional(conn)
    .await?
    .map(|value| {
        Ok(SourceRow {
            passed: true,
            revision: revision(value)?,
            task,
            order,
            boundary: None,
        })
    })
    .transpose()
}

pub async fn flow_source(
    conn: &mut SqliteConnection,
    task: TaskId,
    origin: &str,
) -> Result<Option<SourceRow>, StoreError> {
    Ok(flow_tests::current(conn, task, origin)
        .await?
        .map(|(fact, passed)| SourceRow {
            passed,
            revision: fact.revision,
            task,
            order: fact.order,
            boundary: fact.completion,
        }))
}

/// Unlike `flow_source`, the original capture order survives a newer verdict.
pub async fn source_order(
    conn: &mut SqliteConnection,
    row: &EvidenceRow,
) -> Result<Option<i64>, StoreError> {
    if let (Some(task), Some(origin)) = (row.task, &row.origin) {
        let number = task.to_db();
        return Ok(sqlx::query_scalar!(
            "SELECT o.capture_id FROM flow_test_origins o JOIN flow_tests f ON f.origin = o.origin
             JOIN tasks t ON t.id = f.task_id WHERE o.origin = ? AND t.number = ?",
            origin,
            number
        )
        .fetch_optional(conn)
        .await?);
    }
    Ok(row.check.map(CheckRunId::to_db))
}

/// Compare a capture or check's start order against the last reported
/// regression, even after an intervening invalidation or correction.
pub async fn newer_than_regression(
    conn: &mut SqliteConnection,
    goal: GoalId,
    version: u32,
    key: &str,
    source_order: i64,
) -> Result<bool, StoreError> {
    let goal = goal.to_db();
    let version = i64::from(version);
    let cutoff = sqlx::query_scalar!(
        r#"SELECT e.source_cutoff AS "cutoff!: i64" FROM criterion_evidence e JOIN goals g ON g.id = e.goal_id
           WHERE g.number = ? AND e.version = ? AND e.criterion_key = ? AND e.regression IS NOT NULL
           ORDER BY e.number DESC LIMIT 1"#,
        goal,
        version,
        key
    )
    .fetch_optional(conn)
    .await?;
    Ok(cutoff.is_none_or(|order| source_order > order))
}

struct RawEvidence {
    goal: i64,
    version: i64,
    criterion_key: String,
    number: i64,
    actor: String,
    created_at: i64,
    passed: bool,
    revision_number: i64,
    check_number: Option<i64>,
    task: Option<i64>,
    origin: Option<String>,
    note: String,
    scope: String,
    request_key: String,
    regression: Option<i64>,
    invalidates: Option<i64>,
}

macro_rules! select_evidence {
    ($tail:literal $(, $arg:expr)* $(,)?) => {
        sqlx::query_as!(
            RawEvidence,
            r#"SELECT g.number AS goal, e.version, e.criterion_key, e.number, e.actor, e.created_at,
                      e.passed AS "passed!: bool", e.revision_number, e.check_number,
                      t.number AS "task?: i64", e.origin, e.note, e.scope, e.request_key, e.regression, e.invalidates
               FROM criterion_evidence e JOIN goals g ON g.id = e.goal_id
               LEFT JOIN tasks t ON t.id = e.task_id "# + $tail $(, $arg)*
        )
    };
}

fn evidence(row: RawEvidence) -> Result<EvidenceRow, StoreError> {
    Ok(EvidenceRow {
        version: count(row.version, "criterion_evidence.version")?,
        key: row.criterion_key,
        number: count(row.number, "criterion_evidence.number")?,
        actor: row.actor,
        created_at: time(row.created_at, "criterion_evidence.created_at")?,
        passed: row.passed,
        revision: revision(row.revision_number)?,
        check: row
            .check_number
            .map(|number| {
                CheckRunId::try_from_db(number).ok_or(StoreError::Corrupt("check_runs.number"))
            })
            .transpose()?,
        task: row.task.map(task_id).transpose()?,
        origin: row.origin,
        note: row.note,
        scope: row.scope,
        request_key: row.request_key,
        regression: row
            .regression
            .map(|number| {
                RequestId::try_from_db(number).ok_or(StoreError::Corrupt("requests.number"))
            })
            .transpose()?,
        invalidates: row
            .invalidates
            .map(|number| count(number, "criterion_evidence.invalidates"))
            .transpose()?,
    })
}

pub async fn history(
    conn: &mut SqliteConnection,
    goal: GoalId,
    version: u32,
) -> Result<Vec<EvidenceRow>, StoreError> {
    let goal = goal.to_db();
    let version = i64::from(version);
    select_evidence!(
        "WHERE g.number = ? AND e.version = ? ORDER BY e.id",
        goal,
        version
    )
    .fetch_all(conn)
    .await?
    .into_iter()
    .map(evidence)
    .collect()
}

pub async fn receipt(
    conn: &mut SqliteConnection,
    actor: &str,
    request_key: &str,
) -> Result<Option<(GoalId, EvidenceRow)>, StoreError> {
    select_evidence!(
        "WHERE e.actor = ? AND e.request_key = ?",
        actor,
        request_key
    )
    .fetch_optional(conn)
    .await?
    .map(|row| Ok((goal_id(row.goal)?, evidence(row)?)))
    .transpose()
}

pub async fn insert(tx: &mut WriteTx, goal: GoalId, row: &EvidenceRow) -> Result<(), StoreError> {
    let goal = goal.to_db();
    let version = i64::from(row.version);
    let number = i64::from(row.number);
    let created_at = row.created_at.as_millis();
    let revision = row.revision.to_db();
    let check = row.check.map(CheckRunId::to_db);
    let task = row.task.map(TaskId::to_db);
    let regression = row.regression.map(RequestId::to_db);
    let invalidates = row.invalidates.map(i64::from);
    let result = sqlx::query!(
        "INSERT INTO criterion_evidence (goal_id, version, criterion_key, number, actor, created_at, passed,
              revision_number, check_number, task_id, origin, note, scope, request_key, regression, invalidates, source_cutoff)
         SELECT g.id, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, t.id, ?11, ?12, ?13, ?14, ?15, ?16,
                CASE WHEN ?15 IS NOT NULL THEN (SELECT source_cutoff FROM goal_regression_boundaries
                     WHERE goal_id = g.id AND version = ?2 AND key = ?3) END
         FROM goals g LEFT JOIN tasks t ON t.number = ?10
         WHERE g.number = ?1 AND (?10 IS NULL OR t.id IS NOT NULL)",
        goal, version, row.key, number, row.actor, created_at, row.passed, revision,
        check, task, row.origin, row.note, row.scope, row.request_key, regression, invalidates
    )
    .execute(tx.conn())
    .await?;
    if result.rows_affected() != 1 {
        return Err(StoreError::Invalid(
            "the goal or evidence task does not exist",
        ));
    }
    Ok(())
}

pub async fn outcome(
    conn: &mut SqliteConnection,
    goal: GoalId,
    version: u32,
) -> Result<Option<OutcomeRow>, StoreError> {
    let goal = goal.to_db();
    let version = i64::from(version);
    sqlx::query!(
        "SELECT o.revision_number, o.created_at FROM goal_outcomes o JOIN goals g ON g.id = o.goal_id
         WHERE g.number = ? AND o.version = ?",
        goal,
        version
    )
    .fetch_optional(conn)
    .await?
    .map(|row| {
        Ok(OutcomeRow {
            revision: revision(row.revision_number)?,
            created_at: time(row.created_at, "goal_outcomes.created_at")?,
        })
    })
    .transpose()
}

/// The originally cited evidence numbers, not the latest links.
pub async fn achievement_proof(
    conn: &mut SqliteConnection,
    goal: GoalId,
    version: u32,
) -> Result<Vec<(String, u32)>, StoreError> {
    let goal = goal.to_db();
    let version = i64::from(version);
    sqlx::query!(
        "SELECT p.criterion_key, p.evidence_number FROM goal_outcome_proof p
         JOIN goals g ON g.id = p.goal_id JOIN goal_criteria c
           ON c.goal_id = p.goal_id AND c.version = p.version AND c.key = p.criterion_key
         WHERE g.number = ? AND p.version = ? ORDER BY c.position",
        goal,
        version
    )
    .fetch_all(conn)
    .await?
    .into_iter()
    .map(|row| {
        Ok((
            row.criterion_key,
            count(row.evidence_number, "goal_outcome_proof.evidence_number")?,
        ))
    })
    .collect()
}

pub async fn achieve(
    tx: &mut WriteTx,
    goal: GoalId,
    version: u32,
    revision: RevisionId,
    proof: &[(String, u32)],
    now: Timestamp,
) -> Result<(), StoreError> {
    let goal = goal.to_db();
    let version = i64::from(version);
    let revision = revision.to_db();
    let now = now.as_millis();
    let proof = serde_json::to_string(proof).map_err(|_| StoreError::Invalid("goal proof"))?;
    sqlx::query!(
        "INSERT INTO goal_outcome_proof (goal_id, version, criterion_key, evidence_number)
         SELECT g.id, ?2, json_extract(p.value, '$[0]'), json_extract(p.value, '$[1]')
         FROM goals g CROSS JOIN json_each(?3) p WHERE g.number = ?1",
        goal,
        version,
        proof
    )
    .execute(tx.conn())
    .await?;
    sqlx::query!(
        "INSERT INTO goal_outcomes (goal_id, version, revision_number, created_at)
         VALUES ((SELECT id FROM goals WHERE number = ?), ?, ?, ?)",
        goal,
        version,
        revision,
        now
    )
    .execute(tx.conn())
    .await?;
    Ok(())
}

/// A proof obligation is announced once per criterion scope. The caller
/// records the actual notice in the same transaction.
pub async fn notify(
    tx: &mut WriteTx,
    goal: GoalId,
    version: u32,
    key: &str,
    scope: &str,
    now: Timestamp,
) -> Result<bool, StoreError> {
    let goal = goal.to_db();
    let version = i64::from(version);
    let now = now.as_millis();
    let result = sqlx::query!(
        "INSERT INTO goal_verification_notices (goal_id, version, criterion_key, scope, created_at)
         VALUES ((SELECT id FROM goals WHERE number = ?), ?, ?, ?, ?)
         ON CONFLICT (goal_id, version, criterion_key, scope) DO NOTHING",
        goal,
        version,
        key,
        scope,
        now
    )
    .execute(tx.conn())
    .await?;
    Ok(result.rows_affected() == 1)
}

/// Only the first verification of this milestone scope emits an event.
pub async fn verified(
    tx: &mut WriteTx,
    goal: GoalId,
    version: u32,
    milestone: MilestoneId,
    scope: &str,
    now: Timestamp,
) -> Result<bool, StoreError> {
    let goal = goal.to_db();
    let version = i64::from(version);
    let milestone = milestone.to_db();
    let now = now.as_millis();
    let result = sqlx::query!(
        "INSERT INTO milestone_verifications (goal_id, version, milestone_key, scope, created_at)
         VALUES ((SELECT id FROM goals WHERE number = ?1), ?2,
                 (SELECT m.key FROM milestones m JOIN goals g ON g.id = m.goal_id WHERE g.number = ?1 AND m.number = ?3), ?4, ?5)
         ON CONFLICT (goal_id, version, milestone_key, scope) DO NOTHING",
        goal,
        version,
        milestone,
        scope,
        now
    )
    .execute(tx.conn())
    .await?;
    Ok(result.rows_affected() == 1)
}
