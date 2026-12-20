use std::collections::BTreeMap;

use fold_core::container::{FlowOriginFact, FlowTestState, flow_test_state};
use fold_core::object::ObjectHash;
use fold_core::{HumanName, RevisionId, TaskId, Timestamp};
use sqlx::SqliteConnection;

use super::recompute::{load_facts, revision};
use crate::columns::{count, time};
use crate::error::StoreError;
use crate::store::WriteTx;

/// The reservation fixes the copy's name and tree. It cannot certify work until placement succeeds and the caller registers an origin.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct CopyCapture {
    id: i64,
    pub revision: RevisionId,
    pub number: u32,
    pub tree: ObjectHash,
}

/// Call under the copy lock before deleting folders or markers. A pre-existing name consumes its suffix without creating proof.
pub async fn remember_copies(
    tx: &mut WriteTx,
    observed: &BTreeMap<RevisionId, u32>,
) -> Result<(), StoreError> {
    for (&revision, &last) in observed {
        let number = revision.to_db();
        let last = i64::from(last);
        sqlx::query!(
            "INSERT INTO main_copy_counters (revision_number, last_number) VALUES (?, ?)
             ON CONFLICT (revision_number) DO UPDATE SET last_number = excluded.last_number
             WHERE last_number < excluded.last_number",
            number,
            last
        )
        .execute(tx.conn())
        .await?;
    }
    Ok(())
}

/// Reserve in a short write before materialising files. The order of captures is the order of these writes, not the order of registrations or the daemon's clock.
pub async fn reserve_copy(
    tx: &mut WriteTx,
    agent: i64,
    observed: &BTreeMap<RevisionId, u32>,
    now: Timestamp,
) -> Result<Option<CopyCapture>, StoreError> {
    remember_copies(tx, observed).await?;
    let Some(head) = sqlx::query!(
        r#"SELECT r.id, r.number, r.tree_hash, (SELECT MAX(id) FROM completions) AS "boundary?: i64"
           FROM refs JOIN revisions r ON r.id = refs.revision_id WHERE refs.name = 'main'"#
    )
    .fetch_optional(tx.conn())
    .await?
    else {
        return Ok(None);
    };
    let suffix = sqlx::query_scalar!(
        r#"INSERT INTO main_copy_counters (revision_number, last_number) VALUES (?, 1)
           ON CONFLICT (revision_number) DO UPDATE SET last_number = last_number + 1
           WHERE last_number < 4294967295
           RETURNING last_number AS "number!: i64""#,
        head.number
    )
    .fetch_optional(tx.conn())
    .await?
    .ok_or(StoreError::Invalid(
        "no copy number remains for this revision",
    ))?;
    let now = now.as_millis();
    let id = sqlx::query!(
        "INSERT INTO flow_test_captures (revision_id, completion_id, captured_at, copy_number, agent_id)
         VALUES (?, ?, ?, ?, ?)",
        head.id,
        head.boundary,
        now,
        suffix,
        agent
    )
    .execute(tx.conn())
    .await?
    .last_insert_rowid();
    Ok(Some(CopyCapture {
        id,
        revision: revision(head.number)?,
        number: count(suffix, "main_copy_counters.last_number")?,
        tree: head
            .tree_hash
            .parse()
            .map_err(|_| StoreError::Corrupt("revisions.tree_hash"))?,
    }))
}

/// Publish only after the fixed tree is in place. A failed placement or interrupted reservation has no public reference.
pub async fn register_copy(
    tx: &mut WriteTx,
    capture: &CopyCapture,
    origin: &str,
) -> Result<(), StoreError> {
    issue(tx, capture.id, origin).await
}

/// Human starts issue a reference in the capture transaction. No copy or filesystem access is involved.
pub async fn start_human(
    tx: &mut WriteTx,
    task: TaskId,
    human: &HumanName,
    origin: &str,
    now: Timestamp,
) -> Result<Option<RevisionId>, StoreError> {
    let number = task.to_db();
    let human = human.as_str();
    let now = now.as_millis();
    let Some(head) = sqlx::query!(
        r#"SELECT r.id, r.number, (SELECT MAX(id) FROM completions) AS "boundary?: i64"
           FROM refs JOIN revisions r ON r.id = refs.revision_id WHERE refs.name = 'main'"#
    )
    .fetch_optional(tx.conn())
    .await?
    else {
        return Ok(None);
    };
    let result = sqlx::query!(
        "INSERT INTO flow_test_captures (revision_id, completion_id, captured_at, task_id, human)
         SELECT ?2, ?3, ?4, id, ?5 FROM tasks WHERE number = ?1",
        number,
        head.id,
        head.boundary,
        now,
        human
    )
    .execute(tx.conn())
    .await?;
    if result.rows_affected() != 1 {
        return Err(StoreError::Invalid("the task does not exist"));
    }
    issue(tx, result.last_insert_rowid(), origin).await?;
    Ok(Some(revision(head.number)?))
}

async fn issue(tx: &mut WriteTx, capture: i64, origin: &str) -> Result<(), StoreError> {
    sqlx::query!(
        "INSERT INTO flow_test_origins (origin, capture_id) VALUES (?, ?)",
        origin,
        capture
    )
    .execute(tx.conn())
    .await?;
    Ok(())
}

/// Who records a flow test: a human by name, or an agent by its row id.
#[derive(Debug, Clone, Copy)]
pub enum Recorder<'a> {
    Human(&'a HumanName),
    Agent(i64),
}

impl<'a> Recorder<'a> {
    fn columns(self) -> (Option<i64>, Option<&'a str>) {
        match self {
            Self::Human(name) => (None, Some(name.as_str())),
            Self::Agent(id) => (Some(id), None),
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ResolvedOrigin {
    pub fact: FlowOriginFact,
    /// A retry must match the verdict and the exact evidence the recorder already submitted.
    pub report: Option<(bool, String)>,
}

/// An agent must name the exact copy, even after its files expire. A human start names no copy and binds to one task and person.
pub async fn resolve(
    conn: &mut SqliteConnection,
    task: TaskId,
    by: Recorder<'_>,
    copy: Option<&str>,
    origin: &str,
) -> Result<Option<ResolvedOrigin>, StoreError> {
    let number = task.to_db();
    let (agent, human) = by.columns();
    let Some(row) = sqlx::query!(
        r#"SELECT c.id, r.number, c.completion_id, f.passed AS "passed?: bool", f.evidence AS "evidence?: String"
           FROM flow_test_origins o
           JOIN flow_test_captures c ON c.id = o.capture_id
           JOIN revisions r ON r.id = c.revision_id
           JOIN tasks t ON t.number = ?1
           LEFT JOIN flow_tests f ON f.origin = o.origin AND f.task_id = t.id
           WHERE o.origin = ?2 AND c.agent_id IS ?3 AND c.human IS ?4
             AND (c.task_id IS NULL OR c.task_id = t.id)
             AND ('r' || r.number || '-' || c.copy_number) IS ?5"#,
        number,
        origin,
        agent,
        human,
        copy
    )
    .fetch_optional(conn)
    .await? else {
        return Ok(None);
    };
    Ok(Some(ResolvedOrigin {
        fact: FlowOriginFact {
            order: row.id,
            revision: revision(row.number)?,
            completion: row.completion_id,
        },
        report: row.passed.zip(row.evidence),
    }))
}

/// The caller checks the resolved origin against current child facts and runs recompute in the same write.
pub async fn insert(
    tx: &mut WriteTx,
    task: TaskId,
    origin: &str,
    passed: bool,
    evidence: &str,
    by: Recorder<'_>,
    now: Timestamp,
) -> Result<(), StoreError> {
    let number = task.to_db();
    let (agent, human) = by.columns();
    let now = now.as_millis();
    let result = sqlx::query!(
        "INSERT INTO flow_tests (task_id, origin, passed, evidence, recorded_by_agent_id, recorded_by_human, created_at)
         SELECT id, ?2, ?3, ?4, ?5, ?6, ?7 FROM tasks WHERE number = ?1",
        number,
        origin,
        passed,
        evidence,
        agent,
        human,
        now
    )
    .execute(tx.conn())
    .await?;
    if result.rows_affected() == 1 {
        Ok(())
    } else {
        Err(StoreError::Invalid("the task does not exist"))
    }
}

/// One stored flow test of a feature parent. A historical result keeps its original evidence and recorder even without an origin.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FlowTestRow {
    pub passed: bool,
    pub evidence: String,
    pub agent: Option<String>,
    pub human: Option<String>,
    pub created_at: Timestamp,
    pub origin: Option<String>,
    pub revision: Option<RevisionId>,
    pub current: bool,
}

/// Newest first. `state` is the decision from the same read transaction as this history.
pub async fn list(
    conn: &mut SqliteConnection,
    task: TaskId,
    state: Option<FlowTestState>,
) -> Result<Vec<FlowTestRow>, StoreError> {
    let number = task.to_db();
    let rows = sqlx::query!(
        r#"SELECT f.passed AS "passed!: bool", f.evidence, a.name AS "agent?: String",
                  f.recorded_by_human AS "human?: String", f.created_at, f.origin,
                  r.number AS "revision?: i64"
           FROM flow_tests f
           JOIN tasks t ON t.id = f.task_id
           LEFT JOIN agents a ON a.id = f.recorded_by_agent_id
           LEFT JOIN flow_test_origins o ON o.origin = f.origin
           LEFT JOIN flow_test_captures c ON c.id = o.capture_id
           LEFT JOIN revisions r ON r.id = c.revision_id
           WHERE t.number = ?1
           ORDER BY f.id DESC"#,
        number
    )
    .fetch_all(conn)
    .await?;
    let current = matches!(state, Some(FlowTestState::Failed | FlowTestState::Passed));
    rows.into_iter()
        .enumerate()
        .map(|(index, row)| {
            Ok(FlowTestRow {
                passed: row.passed,
                evidence: row.evidence,
                agent: row.agent,
                human: row.human,
                created_at: time(row.created_at, "flow_tests.created_at")?,
                origin: row.origin,
                revision: row.revision.map(revision).transpose()?,
                current: index == 0 && current,
            })
        })
        .collect()
}

/// The capture and verdict for an applicable result. A superseded or stale association stays in history but cannot certify a criterion.
pub async fn current(
    conn: &mut SqliteConnection,
    task: TaskId,
    origin: &str,
) -> Result<Option<(FlowOriginFact, bool)>, StoreError> {
    let Some(loaded) = load_facts(conn, &[task]).await?.pop() else {
        return Ok(None);
    };
    let Some(fact) = loaded
        .container
        .newest_flow_test
        .and_then(|test| test.origin)
    else {
        return Ok(None);
    };
    let passed = match flow_test_state(&loaded.container) {
        Some(FlowTestState::Passed) => true,
        Some(FlowTestState::Failed) => false,
        _ => return Ok(None),
    };
    let order = sqlx::query_scalar!(
        "SELECT capture_id FROM flow_test_origins WHERE origin = ?",
        origin
    )
    .fetch_optional(conn)
    .await?;
    Ok((order == Some(fact.order)).then_some((fact, passed)))
}

pub async fn notice_sent(
    conn: &mut SqliteConnection,
    task: TaskId,
    since: Option<i64>,
) -> Result<bool, StoreError> {
    let number = task.to_db();
    Ok(sqlx::query_scalar!(
        r#"SELECT EXISTS (
               SELECT 1 FROM flow_test_notices n JOIN tasks t ON t.id = n.task_id
               WHERE t.number = ? AND n.completion_id IS ?
           ) AS "sent!: bool""#,
        number,
        since
    )
    .fetch_one(conn)
    .await?)
}

/// In the same transaction as the notice to main, so a failed send leaves the work discoverable.
pub async fn mark_notice_sent(
    tx: &mut WriteTx,
    task: TaskId,
    since: Option<i64>,
) -> Result<(), StoreError> {
    let number = task.to_db();
    sqlx::query!(
        "INSERT INTO flow_test_notices (task_id, completion_id) VALUES ((SELECT id FROM tasks WHERE number = ?), ?)",
        number,
        since
    )
    .execute(tx.conn())
    .await?;
    Ok(())
}
