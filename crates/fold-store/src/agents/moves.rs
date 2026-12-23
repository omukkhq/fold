use fold_core::Timestamp;
use fold_core::config::Runtime;
use sqlx::SqliteExecutor;

use crate::columns::{optional_time, time};
use crate::error::StoreError;
use crate::store::WriteTx;

/// A person's confirmed move of a worker to its role's runtime and model. A pending move waits for the worker's next safe boundary in `session_id`; an applied one remembers the runtime and model the worker left until a turn on the new ones ends.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RuntimeMove {
    pub session_id: String,
    pub from_runtime: Runtime,
    pub from_model: Option<String>,
    pub runtime: Runtime,
    pub model: Option<String>,
    pub requested_at: Timestamp,
    /// The worker's turn count when fold asked a lead or the supervised main for its hand-off note for this move.
    pub asked_turns: Option<u64>,
    pub applied_at: Option<Timestamp>,
}

impl RuntimeMove {
    pub fn is_pending(&self) -> bool {
        self.applied_at.is_none()
    }

    /// Whether the move leaves one runtime for another, not only one model for another.
    pub fn changes_runtime(&self) -> bool {
        self.from_runtime != self.runtime
    }
}

fn runtime(text: &str, column: &'static str) -> Result<Runtime, StoreError> {
    Runtime::parse(text).ok_or(StoreError::Corrupt(column))
}

fn asked(turns: Option<i64>) -> Result<Option<u64>, StoreError> {
    turns
        .map(|turns| {
            u64::try_from(turns)
                .map_err(|_| StoreError::Corrupt("worker_runtime_moves.asked_turns"))
        })
        .transpose()
}

/// The move of the worker process `worker`, pending or applied, if it has one.
pub async fn find(
    executor: impl SqliteExecutor<'_>,
    worker: i64,
) -> Result<Option<RuntimeMove>, StoreError> {
    let row = sqlx::query!(
        "SELECT session_id, from_runtime, from_model, runtime, model, requested_at, asked_turns, applied_at
         FROM worker_runtime_moves WHERE worker_process_id = ?",
        worker
    )
    .fetch_optional(executor)
    .await?;
    row.map(|row| {
        Ok(RuntimeMove {
            session_id: row.session_id,
            from_runtime: runtime(&row.from_runtime, "worker_runtime_moves.from_runtime")?,
            from_model: row.from_model,
            runtime: runtime(&row.runtime, "worker_runtime_moves.runtime")?,
            model: row.model,
            requested_at: time(row.requested_at, "worker_runtime_moves.requested_at")?,
            asked_turns: asked(row.asked_turns)?,
            applied_at: optional_time(row.applied_at, "worker_runtime_moves.applied_at")?,
        })
    })
    .transpose()
}

/// Every worker's move, pending or applied, by worker process id.
pub async fn all(executor: impl SqliteExecutor<'_>) -> Result<Vec<(i64, RuntimeMove)>, StoreError> {
    let rows = sqlx::query!(
        r#"SELECT worker_process_id AS "worker!: i64", session_id, from_runtime, from_model, runtime, model,
                  requested_at, asked_turns, applied_at
           FROM worker_runtime_moves ORDER BY worker_process_id"#
    )
    .fetch_all(executor)
    .await?;
    rows.into_iter()
        .map(|row| {
            Ok((
                row.worker,
                RuntimeMove {
                    session_id: row.session_id,
                    from_runtime: runtime(&row.from_runtime, "worker_runtime_moves.from_runtime")?,
                    from_model: row.from_model,
                    runtime: runtime(&row.runtime, "worker_runtime_moves.runtime")?,
                    model: row.model,
                    requested_at: time(row.requested_at, "worker_runtime_moves.requested_at")?,
                    asked_turns: asked(row.asked_turns)?,
                    applied_at: optional_time(row.applied_at, "worker_runtime_moves.applied_at")?,
                },
            ))
        })
        .collect()
}

/// Records the person's move of `worker` from the runtime and model it runs on now to `runtime` and `model`, for the next safe boundary of `session`. It replaces any earlier move of the worker.
pub async fn request(
    tx: &mut WriteTx,
    worker: i64,
    session: &str,
    runtime: Runtime,
    model: Option<&str>,
    now: Timestamp,
) -> Result<(), StoreError> {
    let runtime = runtime.as_str();
    let now = now.as_millis();
    let result = sqlx::query!(
        "INSERT INTO worker_runtime_moves
             (worker_process_id, session_id, from_runtime, from_model, runtime, model, requested_at, applied_at)
         SELECT id, ?2, planned_runtime, planned_model, ?3, ?4, ?5, NULL
         FROM worker_processes WHERE id = ?1
         ON CONFLICT (worker_process_id) DO UPDATE SET
             session_id = excluded.session_id, from_runtime = excluded.from_runtime,
             from_model = excluded.from_model, runtime = excluded.runtime, model = excluded.model,
             requested_at = excluded.requested_at, asked_turns = NULL, applied_at = NULL",
        worker,
        session,
        runtime,
        model,
        now
    )
    .execute(tx.conn())
    .await?;
    if result.rows_affected() != 1 {
        return Err(StoreError::Invalid("worker runtime move"));
    }
    Ok(())
}

/// Moves `worker` to `runtime` and `model` with [`super::routes::plan`] and records the move as applied, with the runtime and model it leaves. Call it in the transaction that gives the worker its new start.
pub async fn apply(
    tx: &mut WriteTx,
    worker: i64,
    runtime: Runtime,
    model: Option<&str>,
    now: Timestamp,
) -> Result<(), StoreError> {
    let text = runtime.as_str();
    let millis = now.as_millis();
    sqlx::query!(
        "INSERT INTO worker_runtime_moves
             (worker_process_id, session_id, from_runtime, from_model, runtime, model, requested_at, applied_at)
         SELECT id, session_id, planned_runtime, planned_model, ?2, ?3, ?4, ?4
         FROM worker_processes WHERE id = ?1
         ON CONFLICT (worker_process_id) DO UPDATE SET
             session_id = excluded.session_id, from_runtime = excluded.from_runtime,
             from_model = excluded.from_model, runtime = excluded.runtime, model = excluded.model,
             applied_at = excluded.applied_at",
        worker,
        text,
        model,
        millis
    )
    .execute(tx.conn())
    .await?;
    super::routes::plan(tx, worker, runtime, model).await
}

/// Records that fold asked the lead or supervised main `worker`, after its `turns`-th turn, for the hand-off note of its pending move in `session`. Returns whether this call asked: a move that was asked already, applied or replaced keeps what it has.
pub async fn ask(
    tx: &mut WriteTx,
    worker: i64,
    session: &str,
    turns: u64,
) -> Result<bool, StoreError> {
    let turns = i64::try_from(turns).unwrap_or(i64::MAX);
    let result = sqlx::query!(
        "UPDATE worker_runtime_moves SET asked_turns = ?3
         WHERE worker_process_id = ?1 AND session_id = ?2 AND asked_turns IS NULL AND applied_at IS NULL",
        worker,
        session,
        turns
    )
    .execute(tx.conn())
    .await?;
    Ok(result.rows_affected() == 1)
}

/// Forgets the move of `worker`: a turn on the new runtime ended, the session it was confirmed for ended, or the person's settings changed since.
pub async fn forget(tx: &mut WriteTx, worker: i64) -> Result<(), StoreError> {
    sqlx::query!(
        "DELETE FROM worker_runtime_moves WHERE worker_process_id = ?",
        worker
    )
    .execute(tx.conn())
    .await?;
    Ok(())
}
