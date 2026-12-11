use fold_core::policy::UserWords;
use fold_core::tasks::reopen::ReopenReason;
use fold_core::{HumanName, TaskId, Timestamp};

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
