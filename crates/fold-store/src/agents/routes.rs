use std::collections::HashMap;

use fold_core::accounts::AccountName;
use fold_core::config::Runtime;
use fold_core::effort::Effort;
use fold_core::{AgentName, Timestamp};
use sqlx::SqliteExecutor;

use super::{SessionEnd, WorkerProcessRow, record_previous_session, refresh_session};
use crate::columns::{optional_time, time};
use crate::error::StoreError;
use crate::store::WriteTx;

/// The launch binding, not a claim about the identity or model the provider accepted.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Route {
    pub runtime: Runtime,
    pub account: AccountName,
    pub account_added_at: Option<Timestamp>,
    pub native: bool,
    /// A named native login's opaque host ID. A new login can reuse a name but not this ID.
    pub native_key: Option<String>,
    pub model: Option<String>,
    /// The launch turned Claude Code's advisor tool off, which overrides any advisor the runtime's own settings name, so its turns made no advisor call.
    pub advisor_disabled: bool,
    /// The effort the launch passed; `None` passed none, so the runtime's own default applied.
    pub effort: Option<Effort>,
    /// The row id of the experiment arm the launch ran in, never shown outside the daemon.
    pub experiment_arm: Option<i64>,
    /// The blake3 of the prompt file the launch wrote, as 64 hex digits.
    pub prompt_fingerprint: Option<String>,
    pub session_id: String,
    pub started_at: Timestamp,
    pub pid: Option<i64>,
}

fn valid_model(runtime: Runtime, model: Option<&str>) -> bool {
    model.map_or(runtime == Runtime::Claude, |name| {
        runtime.admits_model(name)
    })
}

/// Pin the role selection when creating the assignment or explicitly moving it
/// to new settings. Ordinary resumes and changes of account keep this choice.
pub async fn plan(
    tx: &mut WriteTx,
    worker: i64,
    runtime: Runtime,
    model: Option<&str>,
) -> Result<(), StoreError> {
    if !valid_model(runtime, model) {
        return Err(StoreError::Invalid("worker_processes.planned_model"));
    }
    let runtime = runtime.as_str();
    let result = sqlx::query!(
        "UPDATE worker_processes
         SET planned_runtime = ?, planned_model = ?, planned_api = NULL, planned_base_url = NULL
         WHERE id = ?",
        runtime,
        model,
        worker
    )
    .execute(tx.conn())
    .await?;
    if result.rows_affected() != 1 {
        return Err(StoreError::Invalid("worker assignment"));
    }
    Ok(())
}

/// The wire API and base URL omp reported the first time the assignment ran, `None` before that.
pub async fn destination(
    executor: impl SqliteExecutor<'_>,
    worker: i64,
) -> Result<Option<(String, String)>, StoreError> {
    let row = sqlx::query!(
        "SELECT planned_api, planned_base_url FROM worker_processes WHERE id = ?",
        worker
    )
    .fetch_optional(executor)
    .await?;
    Ok(row.and_then(|row| Some((row.planned_api?, row.planned_base_url?))))
}

/// Keep the destination of the assignment's first omp launch, and report whether `api` and `base_url` are that destination. A later launch that reports another one must not run.
pub async fn pin_destination(
    tx: &mut WriteTx,
    worker: i64,
    api: &str,
    base_url: &str,
) -> Result<bool, StoreError> {
    sqlx::query!(
        "UPDATE worker_processes SET planned_api = ?, planned_base_url = ?
         WHERE id = ? AND planned_runtime = 'omp' AND planned_api IS NULL",
        api,
        base_url,
        worker
    )
    .execute(tx.conn())
    .await?;
    Ok(destination(tx.conn(), worker).await? == Some((api.to_owned(), base_url.to_owned())))
}

/// Record that an omp process of the assignment opened and registered `session`, the assignment's current session: a later start of that session resumes it.
pub async fn registered(tx: &mut WriteTx, worker: i64, session: &str) -> Result<(), StoreError> {
    sqlx::query!(
        "UPDATE worker_processes SET omp_registered_session = ?
         WHERE id = ? AND session_id = ? AND planned_runtime = 'omp'",
        session,
        worker,
        session
    )
    .execute(tx.conn())
    .await?;
    Ok(())
}

/// Restrict MCP access before the first launch and until the old session has
/// actually ended, even if an explicit handoff has changed the assignment plan.
pub async fn is_omp(
    executor: impl SqliteExecutor<'_>,
    agent: &AgentName,
) -> Result<bool, StoreError> {
    let name = agent.as_str();
    Ok(sqlx::query_scalar!(
        r#"SELECT EXISTS (
               SELECT 1 FROM agents g JOIN worker_processes w ON w.agent_id = g.id
               WHERE g.name = ? AND (w.planned_runtime = 'omp' OR (
                   SELECT runtime FROM worker_session_routes
                   WHERE worker_process_id = w.id AND session_id = w.session_id
                   ORDER BY id DESC LIMIT 1
               ) = 'omp')
           ) AS "omp!: bool""#,
        name
    )
    .fetch_one(executor)
    .await?)
}

/// [`is_omp`] for a reviewer: an omp reviewer's session takes only the review tools of its assignment, and fold never forwards a message body to it, where an omp task worker works as a Claude Code worker does.
pub async fn is_omp_reviewer(
    conn: &mut sqlx::SqliteConnection,
    agent: &AgentName,
) -> Result<bool, StoreError> {
    Ok(is_omp(&mut *conn, agent).await?
        && super::find_worker_process(conn, agent)
            .await?
            .is_none_or(|row| row.role == fold_core::Role::Reviewer))
}

/// Move a pending start to a fresh session without consuming its outstanding turn or changing the assignment, because its runtime or account changed.
pub async fn change_session(
    tx: &mut WriteTx,
    worker: i64,
    session: &str,
    now: Timestamp,
) -> Result<(), StoreError> {
    change_session_for(tx, worker, session, SessionEnd::AccountChanged, now).await
}

/// [`change_session`] that records `end` as the reason the old session ended, such as [`SessionEnd::Lost`] for a session whose files are gone.
pub async fn change_session_for(
    tx: &mut WriteTx,
    worker: i64,
    session: &str,
    end: SessionEnd,
    now: Timestamp,
) -> Result<(), StoreError> {
    // Owed work uses the pending start as its cutoff. Advancing it here would skip work committed during launch.
    let started_at = sqlx::query_scalar!(
        "SELECT started_at FROM worker_processes
         WHERE id = ?1 AND state = 'starting' AND pid IS NULL AND session_id <> ?2
           AND NOT EXISTS (SELECT 1 FROM worker_previous_sessions WHERE session_id = ?2)
           AND NOT EXISTS (SELECT 1 FROM worker_session_routes WHERE session_id = ?2)",
        worker,
        session
    )
    .fetch_optional(tx.conn())
    .await?
    .ok_or(StoreError::Invalid("worker account session change"))?;
    let started_at = time(started_at, "worker_processes.started_at")?;
    record_previous_session(tx, worker, end, now).await?;
    refresh_session(tx, worker, session, started_at).await
}

/// Record the binding in the same transaction that sets the worker PID, before it leaves `starting`.
pub async fn record(tx: &mut WriteTx, worker: i64, route: &Route) -> Result<(), StoreError> {
    if route.native != route.native_key.is_some()
        || (route.runtime == Runtime::Omp && !route.native)
    {
        return Err(StoreError::Invalid("worker_session_routes.native_key"));
    }
    if !valid_model(route.runtime, route.model.as_deref()) {
        return Err(StoreError::Invalid("worker route model"));
    }
    if route.advisor_disabled && route.runtime != Runtime::Claude {
        return Err(StoreError::Invalid(
            "worker_session_routes.advisor_disabled",
        ));
    }
    if route
        .effort
        .is_some_and(|effort| !effort.accepted(route.runtime))
    {
        return Err(StoreError::Invalid("worker_session_routes.effort"));
    }
    let effort = route.effort.map(Effort::as_str);
    let runtime = route.runtime.as_str();
    let account = route.account.as_str();
    let added_at = route.account_added_at.map(Timestamp::as_millis);
    let started_at = route.started_at.as_millis();
    sqlx::query!(
        "INSERT INTO worker_session_routes
             (worker_process_id, session_id, started_at, pid, runtime, account, account_added_at, native_key, model,
              advisor_disabled, effort, experiment_arm_id, prompt_fingerprint)
         VALUES (?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?)",
        worker,
        route.session_id,
        started_at,
        route.pid,
        runtime,
        account,
        added_at,
        route.native_key,
        route.model,
        route.advisor_disabled,
        effort,
        route.experiment_arm,
        route.prompt_fingerprint
    )
    .execute(tx.conn())
    .await?;
    Ok(())
}

struct RawRoute {
    worker_process_id: i64,
    runtime: String,
    account: String,
    account_added_at: Option<i64>,
    native_key: Option<String>,
    model: Option<String>,
    advisor_disabled: bool,
    effort: Option<String>,
    experiment_arm_id: Option<i64>,
    prompt_fingerprint: Option<String>,
    session_id: String,
    started_at: i64,
    pid: Option<i64>,
}

impl RawRoute {
    fn decode(self) -> Result<Route, StoreError> {
        Ok(Route {
            runtime: self
                .runtime
                .parse()
                .map_err(|_| StoreError::Corrupt("worker_session_routes.runtime"))?,
            account: AccountName::parse(&self.account)
                .map_err(|_| StoreError::Corrupt("worker_session_routes.account"))?,
            account_added_at: optional_time(
                self.account_added_at,
                "worker_session_routes.account_added_at",
            )?,
            native: self.native_key.is_some(),
            native_key: self.native_key,
            model: self.model,
            advisor_disabled: self.advisor_disabled,
            effort: self
                .effort
                .map(|text| {
                    Effort::parse(&text).ok_or(StoreError::Corrupt("worker_session_routes.effort"))
                })
                .transpose()?,
            experiment_arm: self.experiment_arm_id,
            prompt_fingerprint: self.prompt_fingerprint,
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
            "SELECT worker_process_id, runtime, account, account_added_at, native_key, model,
                    advisor_disabled AS \"advisor_disabled: bool\", effort, experiment_arm_id,
                    prompt_fingerprint, session_id, started_at, pid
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

/// Login and quota waits follow the failed launch, never its replacement. A
/// network wait has no provider refusal; use the last launch of the current session. A stop such as a spend limit follows the newest launch that started by its turn's end, so a later switch of account leaves it on the login that met it.
pub async fn waiting_for_workers(
    executor: impl SqliteExecutor<'_>,
    workers: &[WorkerProcessRow],
) -> Result<HashMap<i64, Route>, StoreError> {
    let ids: Vec<_> = workers
        .iter()
        .filter(|worker| worker.wait.is_some() || worker.stop.is_some())
        .map(|worker| worker.id.into())
        .collect();
    if ids.is_empty() {
        return Ok(HashMap::new());
    }
    let ids = serde_json::Value::Array(ids).to_string();
    let rows = select_routes!(
        "WHERE id IN (
             SELECT CASE
                 WHEN w.wait_reason IS NULL THEN coalesce(
                     (SELECT max(r.id) FROM worker_session_routes r
                      WHERE r.worker_process_id = w.id AND r.started_at <= w.last_error_at),
                     (SELECT max(r.id) FROM worker_session_routes r
                      WHERE r.worker_process_id = w.id AND r.session_id = w.session_id))
                 WHEN w.wait_reason = 'network' THEN (
                     SELECT max(r.id) FROM worker_session_routes r
                     WHERE r.worker_process_id = w.id AND r.session_id = w.session_id)
                 ELSE w.wait_route_id END
             FROM worker_processes w WHERE w.id IN (SELECT value FROM json_each(?))
         )",
        ids
    )
    .fetch_all(executor)
    .await?;
    let mut routes = HashMap::with_capacity(rows.len());
    for row in rows {
        routes.insert(row.worker_process_id, row.decode()?);
    }
    Ok(routes)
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
