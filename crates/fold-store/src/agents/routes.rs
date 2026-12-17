use std::collections::HashMap;

use fold_core::Timestamp;
use fold_core::accounts::AccountName;
use fold_core::roles::is_command_word;
use sqlx::SqliteExecutor;

use super::{SessionEnd, WorkerProcessRow, record_previous_session, refresh_session};
use crate::columns::{optional_time, time};
use crate::error::StoreError;
use crate::store::WriteTx;

/// The binding used to launch Claude Code, not a claim about the identity or model the provider accepted.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Route {
    pub account: AccountName,
    pub account_added_at: Option<Timestamp>,
    pub native: bool,
    /// A named native login's opaque host ID. A new login can reuse a name but not this ID.
    pub native_key: Option<String>,
    pub model: Option<String>,
    pub advisor: Option<String>,
    pub session_id: String,
    pub started_at: Timestamp,
    pub pid: Option<i64>,
}

/// Move a pending start to a fresh session without consuming its outstanding turn or changing the assignment.
pub async fn change_session(
    tx: &mut WriteTx,
    worker: i64,
    session: &str,
    now: Timestamp,
) -> Result<(), StoreError> {
    // Owed work uses the pending start as its cutoff. Advancing it here would skip work committed during launch.
    let started_at = sqlx::query_scalar!(
        "SELECT started_at FROM worker_processes
         WHERE id = ?1 AND state = 'starting' AND pid IS NULL AND session_id <> ?2
           AND NOT EXISTS (SELECT 1 FROM worker_previous_sessions WHERE session_id = ?2)",
        worker,
        session
    )
    .fetch_optional(tx.conn())
    .await?
    .ok_or(StoreError::Invalid("worker account session change"))?;
    let started_at = time(started_at, "worker_processes.started_at")?;
    record_previous_session(tx, worker, SessionEnd::AccountChanged, now).await?;
    refresh_session(tx, worker, session, started_at).await
}

/// Record the binding in the same transaction that sets the worker PID, before it leaves `starting`.
pub async fn record(tx: &mut WriteTx, worker: i64, route: &Route) -> Result<(), StoreError> {
    if route.native != route.native_key.is_some() {
        return Err(StoreError::Invalid("worker_session_routes.native_key"));
    }
    if [&route.model, &route.advisor]
        .into_iter()
        .flatten()
        .any(|model| !is_command_word(model))
    {
        return Err(StoreError::Invalid("worker route model or advisor"));
    }
    let account = route.account.as_str();
    let added_at = route.account_added_at.map(Timestamp::as_millis);
    let started_at = route.started_at.as_millis();
    sqlx::query!(
        "INSERT INTO worker_session_routes
             (worker_process_id, session_id, started_at, pid, account, account_added_at, native_key, model, advisor)
         VALUES (?, ?, ?, ?, ?, ?, ?, ?, ?)",
        worker,
        route.session_id,
        started_at,
        route.pid,
        account,
        added_at,
        route.native_key,
        route.model,
        route.advisor
    )
    .execute(tx.conn())
    .await?;
    Ok(())
}

struct RawRoute {
    account: String,
    account_added_at: Option<i64>,
    native_key: Option<String>,
    model: Option<String>,
    advisor: Option<String>,
    session_id: String,
    started_at: i64,
    pid: Option<i64>,
}

impl RawRoute {
    fn decode(self) -> Result<Route, StoreError> {
        Ok(Route {
            account: AccountName::parse(&self.account)
                .map_err(|_| StoreError::Corrupt("worker_session_routes.account"))?,
            account_added_at: optional_time(
                self.account_added_at,
                "worker_session_routes.account_added_at",
            )?,
            native: self.native_key.is_some(),
            native_key: self.native_key,
            model: self.model,
            advisor: self.advisor,
            session_id: self.session_id,
            started_at: time(self.started_at, "worker_session_routes.started_at")?,
            pid: self.pid,
        })
    }
}

macro_rules! select_routes {
    ($tail:literal $(, $arg:expr)* $(,)?) => {
        sqlx::query_as!(
            RawRoute,
            "SELECT account, account_added_at, native_key, model, advisor, session_id, started_at, pid
             FROM worker_session_routes " + $tail
            $(, $arg)*
        )
    };
}

/// Resumes of one session can share a timestamp. The insertion order identifies the last launch.
pub async fn latest(
    executor: impl SqliteExecutor<'_>,
    worker: i64,
    session: &str,
) -> Result<Option<Route>, StoreError> {
    select_routes!(
        "WHERE worker_process_id = ? AND session_id = ? ORDER BY id DESC LIMIT 1",
        worker,
        session
    )
    .fetch_optional(executor)
    .await?
    .map(RawRoute::decode)
    .transpose()
}

/// The launch that met a login or quota limit, even if a replacement has started. Legacy waits without a proven launch return `None`.
pub async fn waiting(
    executor: impl SqliteExecutor<'_>,
    worker: i64,
) -> Result<Option<Route>, StoreError> {
    select_routes!(
        "WHERE id = (SELECT wait_route_id FROM worker_processes WHERE id = ?1)
           AND worker_process_id = ?1",
        worker
    )
    .fetch_optional(executor)
    .await?
    .map(RawRoute::decode)
    .transpose()
}

fn by_session(rows: Vec<RawRoute>) -> Result<HashMap<String, Route>, StoreError> {
    let mut routes = HashMap::with_capacity(rows.len());
    for row in rows {
        let route = row.decode()?;
        routes.insert(route.session_id.clone(), route);
    }
    Ok(routes)
}

/// The latest launch of each session, including sessions the worker has left.
pub async fn all(executor: impl SqliteExecutor<'_>) -> Result<HashMap<String, Route>, StoreError> {
    let rows = select_routes!(
        "WHERE id IN (SELECT max(id) FROM worker_session_routes GROUP BY worker_process_id, session_id)"
    )
    .fetch_all(executor)
    .await?;
    by_session(rows)
}

/// Like [`all`], restricted to the workers in a listing, including their previous sessions.
pub async fn for_workers(
    executor: impl SqliteExecutor<'_>,
    workers: &[WorkerProcessRow],
) -> Result<HashMap<String, Route>, StoreError> {
    if workers.is_empty() {
        return Ok(HashMap::new());
    }
    let ids = serde_json::Value::Array(workers.iter().map(|worker| worker.id.into()).collect())
        .to_string();
    let rows = select_routes!(
        "WHERE id IN (SELECT max(id) FROM worker_session_routes
                      WHERE worker_process_id IN (SELECT value FROM json_each(?))
                      GROUP BY worker_process_id, session_id)",
        ids
    )
    .fetch_all(executor)
    .await?;
    by_session(rows)
}
