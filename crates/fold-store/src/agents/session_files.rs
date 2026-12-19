use fold_core::accounts::AccountName;
use fold_core::config::Runtime;
use fold_core::roles::Role;
use fold_core::{AgentName, Timestamp, WorkerState};
use sqlx::SqliteExecutor;

use crate::columns::{optional_time, time};
use crate::error::StoreError;
use crate::store::WriteTx;

/// One session of a worker row, once for each runtime, account and login key it ran with. A named native Claude Code login or an omp login has a key and keeps its files in fold's accounts folder; Claude Code's own login and an account token have none and keep them in the person's own Claude Code folder.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SessionFilesRow {
    pub worker_process_id: i64,
    pub agent: AgentName,
    pub role: Role,
    pub session_id: String,
    pub runtime: Runtime,
    pub account: AccountName,
    pub key: Option<String>,
    /// The session is the row's current one, which a start resumes.
    pub current: bool,
    pub state: WorkerState,
    pub stopped_at: Option<Timestamp>,
    pub parked: bool,
    pub waiting: bool,
    /// A run of garbage collection recorded the files of the current session as removed.
    pub removed: bool,
    /// When the row left the session for another one: the start of the next session's first launch. `None` for the current session.
    pub left_at: Option<Timestamp>,
}

impl SessionFilesRow {
    /// When the agent last used the session: when the row left it, or for the current session when the row's process stopped. `None` while the current session runs or starts.
    pub fn last_used(&self) -> Option<Timestamp> {
        if self.current {
            (!self.state.is_running())
                .then_some(self.stopped_at)
                .flatten()
        } else {
            self.left_at
        }
    }
}

/// Every session of every worker row, once for each runtime, account and login key it ran with, by agent name and then by launch.
pub async fn session_files(
    executor: impl SqliteExecutor<'_>,
) -> Result<Vec<SessionFilesRow>, StoreError> {
    let rows = sqlx::query!(
        r#"SELECT p.id AS "worker!: i64", g.name AS "agent!: String", p.role AS "role!: String",
                  r.session_id AS "session!: String", r.runtime AS "runtime!: String",
                  r.account AS "account!: String", r.native_key AS "key?: String",
                  r.session_id = p.session_id AS "current!: bool",
                  p.state AS "state!: String", p.stopped_at AS "stopped_at?: i64",
                  p.parked_at IS NOT NULL AS "parked!: bool",
                  p.wait_reason IS NOT NULL AS "waiting!: bool",
                  p.removed_session IS r.session_id AS "removed!: bool",
                  (SELECT min(n.started_at) FROM worker_session_routes n
                   WHERE n.worker_process_id = r.worker_process_id
                     AND n.session_id <> r.session_id AND n.id > r.id) AS "left_at?: i64"
           FROM worker_session_routes r
           JOIN worker_processes p ON p.id = r.worker_process_id
           JOIN agents g ON g.id = p.agent_id
           WHERE r.id = (SELECT max(m.id) FROM worker_session_routes m
                         WHERE m.worker_process_id = r.worker_process_id
                           AND m.session_id = r.session_id AND m.runtime = r.runtime
                           AND m.account = r.account AND m.native_key IS r.native_key)
           ORDER BY g.name, r.id"#
    )
    .fetch_all(executor)
    .await?;
    rows.into_iter()
        .map(|row| {
            Ok(SessionFilesRow {
                worker_process_id: row.worker,
                agent: AgentName::parse(&row.agent)
                    .map_err(|_| StoreError::Corrupt("agents.name"))?,
                role: Role::parse(&row.role).ok_or(StoreError::Corrupt("worker_processes.role"))?,
                session_id: row.session,
                runtime: row
                    .runtime
                    .parse()
                    .map_err(|_| StoreError::Corrupt("worker_session_routes.runtime"))?,
                account: AccountName::parse(&row.account)
                    .map_err(|_| StoreError::Corrupt("worker_session_routes.account"))?,
                key: row.key,
                current: row.current,
                state: WorkerState::parse(&row.state)
                    .ok_or(StoreError::Corrupt("worker_processes.state"))?,
                stopped_at: optional_time(row.stopped_at, "worker_processes.stopped_at")?,
                parked: row.parked,
                waiting: row.waiting,
                removed: row.removed,
                left_at: row
                    .left_at
                    .map(|at| time(at, "worker_session_routes.started_at"))
                    .transpose()?,
            })
        })
        .collect()
}

/// The session of the worker row `id` whose files garbage collection removed, if any. A start resumes the row's session only when it is another one.
pub async fn removed_session(
    executor: impl SqliteExecutor<'_>,
    id: i64,
) -> Result<Option<String>, StoreError> {
    Ok(sqlx::query_scalar!(
        "SELECT removed_session FROM worker_processes WHERE id = ?",
        id
    )
    .fetch_optional(executor)
    .await?
    .flatten())
}

/// Records that the files of `session` go, when it is still the current session of the row `id`, which ended at `stopped_at` and neither waits nor is parked. Returns whether it recorded it.
pub async fn mark_session_removed(
    tx: &mut WriteTx,
    id: i64,
    session: &str,
    stopped_at: Timestamp,
) -> Result<bool, StoreError> {
    let stopped_at = stopped_at.as_millis();
    let marked = sqlx::query!(
        "UPDATE worker_processes SET removed_session = ?2
         WHERE id = ?1 AND session_id = ?2 AND state IN ('stopped', 'failed') AND stopped_at = ?3
           AND parked_at IS NULL AND wait_reason IS NULL",
        id,
        session,
        stopped_at
    )
    .execute(tx.conn())
    .await?;
    Ok(marked.rows_affected() == 1)
}
