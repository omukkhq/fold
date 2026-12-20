use std::collections::BTreeSet;
use std::sync::atomic::Ordering;

use fold_core::accounts::{LoginState, login_refused};
use fold_core::events::types;
use fold_core::turn_waits::WaitReason;
use fold_core::{AgentName, EventActor, NewEvent, WorkerState};
use fold_store::StoreError;
use fold_store::agents::{self, WorkerProcessRow};
use serde_json::json;

use super::own_work::OwnWork;
use super::{Running, Supervisor, lock};
use crate::services::agents::AgentError;
use crate::services::agents::accounts::lifecycle::{self, LoginKey};
use crate::services::agents::workers::code_of;
use crate::services::events::EventBuffer;

/// What applying the host's login states changed in one project.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct LoginsApplied {
    /// Agents whose process fold ended because their login is disabled; each waits for a login without a process.
    pub parked: Vec<AgentName>,
    /// Agents that waited for a login without a process and run again.
    pub resumed: Vec<AgentName>,
}

/// The named login a live process runs on, `None` for the own login of its harness.
pub(super) fn login_of(run: &Running) -> Option<LoginKey> {
    let stamp = run.account.as_ref()?;
    let provider = run.runtime.provider_of(run.model.as_deref())?;
    Some(LoginKey::new(run.runtime, provider, &stamp.name))
}

impl Supervisor {
    /// The state that keeps `row` from binding `login` now, `None` when it may. A drain lets only the session that last ran on the login go on; a lifecycle file that cannot be read keeps every named login from new calls.
    pub(super) async fn login_refusal(
        &self,
        row: &WorkerProcessRow,
        login: &LoginKey,
    ) -> Option<LoginState> {
        let dir = self.accounts_dir()?;
        let bound_before =
            match agents::routes::latest(self.inner.store.read(), row.id, &row.session_id).await {
                Ok(route) => route.is_some_and(|route| {
                    route.runtime == login.runtime && route.account == login.name
                }),
                Err(_) => false,
            };
        let key = login.clone();
        match tokio::task::spawn_blocking(move || lifecycle::gate(&dir, &key, bound_before)).await {
            Ok(Ok(Ok(()))) => None,
            Ok(Ok(Err(state))) => Some(state),
            _ => Some(LoginState::Disabled),
        }
    }

    /// The refusal of a new agent's start on the login its project selects for `runtime` and `model`, when the host drains or disabled that login: a new agent's session never ran on it, so its launch would only wait for the login and hold a place under the worker limits. `None` when the start may bind the login. A lifecycle file that cannot be read refuses as a disable does. `step` makes the hint for whoever starts.
    pub(in crate::services::agents::workers) async fn new_binding_refusal(
        &self,
        config: &fold_core::ProjectConfig,
        runtime: fold_core::config::Runtime,
        model: Option<&str>,
        step: impl FnOnce(&str) -> String,
    ) -> Option<fold_core::FoldError> {
        let dir = self.accounts_dir()?;
        let provider = runtime.provider_of(model)?;
        let name = config.account_for(provider)?.clone();
        let key = LoginKey::new(runtime, provider, &name);
        let state =
            match tokio::task::spawn_blocking(move || lifecycle::gate(&dir, &key, false)).await {
                Ok(Ok(Ok(()))) => return None,
                Ok(Ok(Err(state))) => state,
                _ => LoginState::Disabled,
            };
        Some(login_refused(
            state,
            provider,
            &name,
            &step(&lifecycle::enable_step(&name)),
        ))
    }

    /// Leaves `row` idle without a process in a login wait that names `login`, as the launch that `state` refused. It waits there, visible in Agents and Needs you, until the login may be bound again or the project selects another one; fold never runs it on another login meanwhile. Returns whether the row was still there to park.
    pub(super) async fn park_for_login(
        &self,
        row: &WorkerProcessRow,
        login: &LoginKey,
        state: LoginState,
    ) -> Result<bool, AgentError> {
        let now = self.inner.clock.now();
        let code = login_refused(state, &login.provider, &login.name, "")
            .code()
            .to_owned();
        let mut buffer = EventBuffer::new();
        let parked = self
            .inner
            .store
            .write(async |tx| {
                let Some(current) = agents::find_worker_process(tx.conn(), &row.agent)
                    .await?
                    .filter(|current| {
                        current.id == row.id
                            && matches!(
                                current.state,
                                WorkerState::Starting | WorkerState::Idle | WorkerState::Working
                            )
                    })
                else {
                    return Ok::<_, AgentError>(false);
                };
                if current.state != WorkerState::Idle {
                    agents::set_worker_state(tx, current.id, WorkerState::Idle, now).await?;
                }
                let new =
                    agents::record_login_hold(tx, current.id, &code, &login.name, now).await?;
                if new == Some(true) {
                    // A full lease from the start of the wait, as a wait that a turn met gets.
                    let renewal =
                        fold_store::tasks::claims::renew_of_agent(tx, current.agent_id, now)
                            .await?;
                    crate::services::tasks::append_renewed::<AgentError>(
                        tx,
                        &mut buffer,
                        &renewal,
                        now,
                    )
                    .await?;
                    let event =
                        NewEvent::new(types::WORKER_WAITING, EventActor::fold())?.data(json!({
                            "agent": row.agent.as_str(),
                            "reason": WaitReason::Login.as_str(),
                            "limit": null,
                            "login_state": state.as_str(),
                        }))?;
                    buffer.append(tx, &event, now).await?;
                }
                Ok(true)
            })
            .await?;
        self.inner.bus.publish(buffer);
        if parked {
            tracing::info!(agent = %row.agent, account = %login.name, state = state.as_str(), "a worker waits for a login that fold may not use");
        }
        Ok(parked)
    }

    /// Ends each live process whose login the host disabled and parks its row (see [`Supervisor::park_for_login`]), cancelling a turn in flight; then runs again each parked row whose project's login may be bound now.
    pub(in crate::services::agents::workers) async fn apply_logins(
        &self,
    ) -> Result<LoginsApplied, AgentError> {
        let mut applied = LoginsApplied::default();
        let Some(dir) = self.accounts_dir() else {
            return Ok(applied);
        };
        let statuses = tokio::task::spawn_blocking(move || lifecycle::statuses(&dir))
            .await
            .map_err(|_| StoreError::Corrupt("the read of the logins stopped"))?;
        let disabled: Vec<(AgentName, Running, LoginKey)> = lock(&self.inner.running)
            .iter()
            .filter(|(_, run)| !run.detached.load(Ordering::SeqCst))
            .filter_map(|(agent, run)| {
                let key = login_of(run)?;
                // A lifecycle file that cannot be read keeps every named login from new calls.
                let usable = matches!(
                    statuses.as_ref().map(|found| found.state(&key)),
                    Ok(LoginState::Active | LoginState::Draining)
                );
                (!usable).then(|| (agent.clone(), run.clone(), key))
            })
            .collect();
        for (agent, run, key) in disabled {
            let Some(row) = self.find_row(&agent).await? else {
                continue;
            };
            run.detached.store(true, Ordering::SeqCst);
            self.terminate(&run, row.state == WorkerState::Working)
                .await;
            self.until_exit_done(&agent).await;
            if self
                .park_for_login(&row, &key, LoginState::Disabled)
                .await?
            {
                applied.parked.push(agent);
            }
        }
        applied.resumed = self.resume_login_waits().await?;
        Ok(applied)
    }

    /// The agents whose live process runs on `login`, in name order.
    pub(in crate::services::agents::workers) fn agents_on(
        &self,
        login: &LoginKey,
    ) -> Vec<AgentName> {
        let mut agents: Vec<AgentName> = lock(&self.inner.running)
            .iter()
            .filter(|(_, run)| {
                !run.detached.load(Ordering::SeqCst) && login_of(run).as_ref() == Some(login)
            })
            .map(|(agent, _)| agent.clone())
            .collect();
        agents.sort();
        agents
    }

    /// The `claude` program the workers run, which the paid check of a login runs too.
    pub(in crate::services::agents::workers) fn claude_program(&self) -> std::path::PathBuf {
        lock(&self.inner.launcher).claude.clone()
    }

    async fn find_row(&self, agent: &AgentName) -> Result<Option<WorkerProcessRow>, AgentError> {
        let mut conn = self
            .inner
            .store
            .read()
            .acquire()
            .await
            .map_err(StoreError::from)?;
        Ok(agents::find_worker_process(&mut conn, agent).await?)
    }

    /// Runs again, in its own session, each idle or working row without a process whose turn waits for a login, once the login its project selects may be bound: after an enable, a new sign-in or the choice of another login. A paused project leaves them to the resume.
    pub(in crate::services::agents::workers) async fn resume_login_waits(
        &self,
    ) -> Result<Vec<AgentName>, AgentError> {
        if self.is_paused().await? {
            return Ok(Vec::new());
        }
        let mut conn = self
            .inner
            .store
            .read()
            .acquire()
            .await
            .map_err(StoreError::from)?;
        let rows = agents::list_worker_processes(&mut conn).await?;
        drop(conn);
        let mut resumed = Vec::new();
        for row in rows {
            if self.is_running(&row.agent)
                || !matches!(row.state, WorkerState::Idle | WorkerState::Working)
                || row
                    .wait
                    .as_ref()
                    .is_none_or(|wait| wait.reason != WaitReason::Login)
            {
                continue;
            }
            let runtime = row.planned_runtime;
            let Ok(current) = self
                .current_account(runtime, row.planned_model.as_deref())
                .await
            else {
                continue;
            };
            if let (Some(stamp), Some(provider)) =
                (&current, runtime.provider_of(row.planned_model.as_deref()))
                && self
                    .login_refusal(&row, &LoginKey::new(runtime, provider, &stamp.name))
                    .await
                    .is_some()
            {
                continue;
            }
            let turn = self
                .with_catch_up(
                    &row,
                    Some(super::waits::retry_turn(runtime, WaitReason::Login).to_owned()),
                    &BTreeSet::new(),
                )
                .await;
            match self.relaunch(&row, turn, None, &OwnWork::default()).await {
                Ok(()) => resumed.push(row.agent),
                Err(error) => {
                    tracing::warn!(agent = %row.agent, code = code_of(&error), "could not run a worker again after its login came back");
                }
            }
        }
        Ok(resumed)
    }
}
