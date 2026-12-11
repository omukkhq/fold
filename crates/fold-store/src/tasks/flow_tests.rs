use fold_core::{HumanName, TaskId, Timestamp};
use sqlx::SqliteConnection;

use crate::columns::time;
use crate::error::StoreError;
use crate::store::WriteTx;

/// Who records a flow test: a human by name, or an agent by its row id.
#[derive(Debug, Clone, Copy)]
pub enum Recorder<'a> {
    Human(&'a HumanName),
    Agent(i64),
}

/// One stored flow test of a feature parent.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FlowTestRow {
    pub passed: bool,
    pub evidence: String,
    /// The agent's name, or `None` for a human.
    pub agent: Option<String>,
    pub human: Option<String>,
    pub created_at: Timestamp,
}

/// Records one flow test of the feature parent `task`. This is the only writer of `flow_tests`; the table refuses `UPDATE` and `DELETE`, `flow_tests_feature_task` refuses a task that is not a feature parent, and blank evidence breaks `flow_tests_evidence_present`. A task that does not exist inserts nothing and fails with `StoreError::Invalid`. The caller runs recompute in the same transaction, because a pass can complete the parent.
pub async fn insert(
    tx: &mut WriteTx,
    task: TaskId,
    passed: bool,
    evidence: &str,
    by: Recorder<'_>,
    now: Timestamp,
) -> Result<(), StoreError> {
    let number = task.to_db();
    let (agent, human) = match by {
        Recorder::Human(name) => (None, Some(name.as_str())),
        Recorder::Agent(id) => (Some(id), None),
    };
    let now = now.as_millis();
    let result = sqlx::query!(
        "INSERT INTO flow_tests (task_id, passed, evidence, recorded_by_agent_id, recorded_by_human, created_at)
         SELECT id, ?2, ?3, ?4, ?5, ?6 FROM tasks WHERE number = ?1",
        number,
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

/// The flow tests of `task`, newest first by row id.
pub async fn list(
    conn: &mut SqliteConnection,
    task: TaskId,
) -> Result<Vec<FlowTestRow>, StoreError> {
    let number = task.to_db();
    let rows = sqlx::query!(
        r#"SELECT f.passed AS "passed!: bool", f.evidence, a.name AS "agent?: String",
                  f.recorded_by_human AS "human?: String", f.created_at
           FROM flow_tests f
           JOIN tasks t ON t.id = f.task_id
           LEFT JOIN agents a ON a.id = f.recorded_by_agent_id
           WHERE t.number = ?1
           ORDER BY f.id DESC"#,
        number
    )
    .fetch_all(&mut *conn)
    .await?;
    rows.into_iter()
        .map(|row| {
            Ok(FlowTestRow {
                passed: row.passed,
                evidence: row.evidence,
                agent: row.agent,
                human: row.human,
                created_at: time(row.created_at, "flow_tests.created_at")?,
            })
        })
        .collect()
}
