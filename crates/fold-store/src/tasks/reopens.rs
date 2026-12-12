use fold_core::policy::UserWords;
use fold_core::tasks::reopen::ReopenReason;
use fold_core::{AgentName, HumanName, TaskId, Timestamp};
use sqlx::SqliteExecutor;

use crate::columns::time;
use crate::error::StoreError;
use crate::store::WriteTx;

/// Who reopens a task: a human by name, or an agent by its row id with the user's words that told it to.
#[derive(Debug, Clone, Copy)]
pub enum Reopener<'a> {
    Human(&'a HumanName),
    Agent { id: i64, words: &'a UserWords },
}

/// Records that the newest completion of `task` is reversed, so the task is open again. This is the only writer of `task_reopens`; the table refuses `UPDATE` and `DELETE`, `task_reopens_code_reason` refuses a reopen of a task that is not a human task without its `reason`, `task_reopens_reason_whole` refuses a reason of one or two parts, and the unique `task_reopens.completion_id` refuses a completion that is already reversed. A task that does not exist or has no completion inserts nothing and fails with `StoreError::Invalid`. The caller runs recompute in the same transaction so the task leaves Done.
pub async fn insert(
    tx: &mut WriteTx,
    task: TaskId,
    by: Reopener<'_>,
    reason: Option<&ReopenReason>,
    now: Timestamp,
) -> Result<(), StoreError> {
    let number = task.to_db();
    let (agent, human, words) = match by {
        Reopener::Human(name) => (None, Some(name.as_str()), None),
        Reopener::Agent { id, words } => (Some(id), None, Some(words.as_str())),
    };
    let (defect, how_found, evidence) = match reason {
        Some(reason) => (
            Some(reason.defect.as_str()),
            Some(reason.how_found.as_str()),
            Some(reason.evidence.as_str()),
        ),
        None => (None, None, None),
    };
    let now = now.as_millis();
    let result = sqlx::query!(
        "INSERT INTO task_reopens (task_id, completion_id, reopened_by_agent_id, reopened_by_human, user_words, defect, how_found, evidence, created_at)
         SELECT t.id, c.id, ?2, ?3, ?4, ?5, ?6, ?7, ?8
         FROM tasks t JOIN completions c ON c.task_id = t.id
         WHERE t.number = ?1
         ORDER BY c.id DESC
         LIMIT 1",
        number,
        agent,
        human,
        words,
        defect,
        how_found,
        evidence,
        now
    )
    .execute(tx.conn())
    .await?;
    if result.rows_affected() == 1 {
        Ok(())
    } else {
        Err(StoreError::Invalid(
            "the task does not exist or has no completion",
        ))
    }
}

/// Who made a stored reopen.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ReopenActor {
    Agent(AgentName),
    Human(HumanName),
}

impl ReopenActor {
    /// The agent's name, or `human:<name>`.
    pub fn label(&self) -> String {
        match self {
            ReopenActor::Agent(name) => name.to_string(),
            ReopenActor::Human(name) => format!("human:{name}"),
        }
    }
}

/// A stored reopen of a task. `completion_id` is a row id and stays inside the daemon. The three reason parts are all present for the reopen of a code task and all absent for the reopen of a human task.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TaskReopen {
    pub completion_id: i64,
    pub by: ReopenActor,
    pub created_at: Timestamp,
    pub defect: Option<String>,
    pub how_found: Option<String>,
    pub evidence: Option<String>,
}

struct RawReopen {
    completion_id: i64,
    agent: Option<String>,
    human: Option<String>,
    created_at: i64,
    defect: Option<String>,
    how_found: Option<String>,
    evidence: Option<String>,
}

impl RawReopen {
    fn into_row(self) -> Result<TaskReopen, StoreError> {
        let by = match (self.agent, self.human) {
            (Some(agent), None) => ReopenActor::Agent(
                AgentName::parse(&agent).map_err(|_| StoreError::Corrupt("agents.name"))?,
            ),
            (None, Some(human)) => ReopenActor::Human(
                HumanName::parse(&human)
                    .map_err(|_| StoreError::Corrupt("task_reopens.reopened_by_human"))?,
            ),
            _ => return Err(StoreError::Corrupt("task_reopens.actor")),
        };
        Ok(TaskReopen {
            completion_id: self.completion_id,
            by,
            created_at: time(self.created_at, "task_reopens.created_at")?,
            defect: self.defect,
            how_found: self.how_found,
            evidence: self.evidence,
        })
    }
}

/// The reopens of `task`, newest first by time, then by row for the same time. A task without a reopen, and a task that does not exist, give an empty list.
pub async fn list_for_task(
    executor: impl SqliteExecutor<'_>,
    task: TaskId,
) -> Result<Vec<TaskReopen>, StoreError> {
    let number = task.to_db();
    sqlx::query_as!(
        RawReopen,
        r#"SELECT r.completion_id, a.name AS agent, r.reopened_by_human AS human, r.created_at,
                  r.defect, r.how_found, r.evidence
           FROM task_reopens r
           JOIN tasks t ON t.id = r.task_id
           LEFT JOIN agents a ON a.id = r.reopened_by_agent_id
           WHERE t.number = ?1
           ORDER BY r.created_at DESC, r.id DESC"#,
        number
    )
    .fetch_all(executor)
    .await?
    .into_iter()
    .map(RawReopen::into_row)
    .collect()
}
