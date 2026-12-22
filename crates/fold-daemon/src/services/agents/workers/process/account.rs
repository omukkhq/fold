use std::collections::BTreeSet;
use std::sync::atomic::Ordering;
use std::sync::{Arc, Mutex};

use crate::services::agents::AgentService;
use crate::services::agents::workers::limits::REWRITE;
use fold_core::accounts::AccountStamp;
use fold_core::config::Runtime;
use fold_core::events::types;
use fold_core::{Actor, AgentName, FoldError, NewEvent, Role, WorkerState, codes, policy};
use fold_store::StoreError;
use fold_store::agents::{self, ProcessEnd};
use serde_json::json;

use super::stop::stopped_event;
use super::{HeldTurn, Process, Supervisor, lock, stdin_sink};
use crate::push::{Receipt, StdinSink};
use crate::services::agents::workers::code_of;
use crate::services::agents::{AgentError, accounts};
use crate::services::events::EventBuffer;
use crate::services::projects::load_config;
use crate::services::tasks::notify_ended_requester_in_tx;

pub(super) struct MoveTo {
    pub(super) session: String,
    pub(super) runtime: Runtime,
    pub(super) model: Option<String>,
}

pub(super) fn moved() -> AgentError {
    FoldError::new(
        codes::WORKER_BUSY,
        "the assignment, selection or safe restart boundary changed",
    )
    .with_hint("refresh Agents, wait until the worker is idle, stopped or failed, and confirm the current destination")
    .into()
}

impl AgentService {
    pub(crate) async fn apply_role_settings(
        &self,
        actor: &Actor,
        agent: &AgentName,
        expected_session: &str,
        expected_runtime: &str,
        expected_model: Option<&str>,
        expected_account: &str,
    ) -> Result<(), AgentError> {
        policy::can_set_account(&self.starter(actor).await?).map_err(FoldError::from)?;
        let supervisor = self.supervisor()?;
        let row = self.get_worker(agent).await?;
        let config = load_config(supervisor.paths()).await?;
        let settings = config.role(row.role);
        // A stopped or failed assignment takes the settings for its next start and stays as it is until a person resumes it, as does an idle one that fold keeps without a process outside a pause. A pause ends every process, and the resume would start a lead on the new runtime without its hand-off note.
        let at_rest = matches!(row.state, WorkerState::Stopped | WorkerState::Failed)
            || (row.state == WorkerState::Idle
                && !supervisor.is_running(agent)
                && !supervisor.is_paused().await?);
        if row.session_id != expected_session
            || !matches!(row.state, WorkerState::Idle | WorkerState::Working) && !at_rest
            || row.requested_model.is_some()
            || settings.runtime.as_str() != expected_runtime
            || settings.model.as_deref() != expected_model
            || (row.role == Role::Main && !config.main.supervised)
        {
            return Err(moved());
        }
        let provider = settings
            .runtime
            .provider_of(settings.model.as_deref())
            .ok_or_else(moved)?;
        if config
            .account_for(provider)
            .map_or(fold_core::accounts::DEFAULT_ACCOUNT, |name| name.as_str())
            != expected_account
        {
            return Err(moved());
        }
        let current = supervisor
            .resolve_account(&config, settings.runtime, settings.model.as_deref())
            .await?;
        if settings.runtime == Runtime::Claude
            && current.is_none()
            && !supervisor.claude_login().await
        {
            return Err(accounts::default_not_found().into());
        }
        if settings.runtime == Runtime::Omp {
            supervisor.seat_ready(&row).await?;
            supervisor
                .omp_binding(&config, settings.model.as_deref())
                .await?;
        }
        let _guard = REWRITE.lock().await;
        // A pause holds processes, and a stopped or failed assignment has none to hold.
        if load_config(supervisor.paths()).await? != config
            || (!at_rest && supervisor.is_paused().await?)
        {
            return Err(moved());
        }
        let targets = settings.model.as_deref();
        if settings.runtime == row.planned_runtime && targets == row.planned_model.as_deref() {
            return Ok(());
        }
        // A task or area pin outranks the role model. It must not be silently discarded by the handoff.
        let area = match &row.area {
            Some(name) => agents::find_area(self.store.read(), name).await?,
            None => None,
        };
        let task = super::launch::task_model(self.store.read(), &row).await?;
        let effective = fold_core::roles::resolve_model(
            row.role,
            None,
            task.as_deref(),
            area.as_ref().map(|a| &a.profile),
            &settings,
        );
        if effective != targets.or_else(|| fold_core::roles::default_model(row.role)) {
            return Err(FoldError::new(
                codes::INVALID_REQUEST,
                "a task or area already selects a different model",
            )
            .with_hint("change the task or area model before continuing")
            .into());
        }
        if row.role == Role::TaskWorker {
            for id in &row.tasks {
                if let Some(workspace) =
                    fold_store::workspaces::live_task_workspace(self.store.read(), *id).await?
                {
                    if !workspace
                        .worker
                        .as_ref()
                        .is_some_and(|owner| owner.as_str() == agent.as_str())
                    {
                        return Err(moved());
                    }
                    let service = self.reviews.as_ref().ok_or_else(moved)?.workspace_service();
                    service
                        .take_auto_checkpoint(
                            &Actor::System,
                            workspace.id,
                            fold_core::checkpoint_policy::AutoReason::Quiet,
                        )
                        .await
                        .map_err(|_| {
                            FoldError::new(
                                codes::WORKER_BUSY,
                                "the worker's files could not be checkpointed",
                            )
                            .with_hint("check the workspace before continuing")
                        })?;
                }
            }
        }
        if at_rest {
            return self
                .plan_at_rest(actor, &row, settings.runtime, settings.model)
                .await;
        }
        // A working worker moves once its turn ends, and a lead or the supervised main that changes runtime once it wrote its hand-off note for the new runtime's first turn.
        if row.state == WorkerState::Working
            || (row.role.is_long_lived() && settings.runtime != row.planned_runtime)
        {
            return supervisor
                .request_move(&row, settings.runtime, settings.model.as_deref())
                .await;
        }
        let destination = MoveTo {
            session: expected_session.to_owned(),
            runtime: settings.runtime,
            model: settings.model,
        };
        supervisor
            .switch_account(agent, None, Some(&destination))
            .await
    }

    /// Pins the role settings to a stopped or failed assignment that is still the row the person confirmed, with the event in the same transaction. Its next start launches them; a change of runtime or login starts a new session there.
    async fn plan_at_rest(
        &self,
        actor: &Actor,
        row: &agents::WorkerProcessRow,
        runtime: Runtime,
        model: Option<String>,
    ) -> Result<(), AgentError> {
        let event =
            NewEvent::new(types::WORKER_ROUTE_PLANNED, actor.event_actor())?.data(json!({
                "agent": row.agent.as_str(), "role": row.role.as_str(),
                "old": { "runtime": row.planned_runtime, "model": row.planned_model },
                "new": { "runtime": runtime, "model": model },
            }))?;
        let now = self.clock.now();
        let mut buffer = EventBuffer::new();
        let planned = self
            .store
            .write(async |tx| {
                let Some(current) = agents::find_worker_process(tx.conn(), &row.agent).await?
                else {
                    return Ok::<_, AgentError>(false);
                };
                // An idle row without a process that a wake started meanwhile has another pid and start; a pause makes it no longer at rest.
                if current.id != row.id
                    || current.session_id != row.session_id
                    || current.state != row.state
                    || current.pid != row.pid
                    || current.started_at != row.started_at
                    || current.planned_runtime != row.planned_runtime
                    || current.planned_model != row.planned_model
                    || (current.state == WorkerState::Idle
                        && agents::pause_state(tx.conn()).await?.is_paused())
                {
                    return Ok(false);
                }
                agents::moves::apply(tx, current.id, runtime, model.as_deref(), now).await?;
                buffer.append(tx, &event, now).await?;
                Ok(true)
            })
            .await?;
        if !planned {
            return Err(moved());
        }
        self.bus.publish(buffer);
        Ok(())
    }
}

impl Supervisor {
    /// The login of `runtime` in the account the project names now for the provider of `model`, `None` for the harness's own login. An account that cannot be read, that the host lacks or that has no login of `runtime` gives `Err`, and then no worker changes its account: a start would fail, while the running process can go on.
    pub(super) async fn current_account(
        &self,
        runtime: Runtime,
        model: Option<&str>,
    ) -> Result<Option<AccountStamp>, ()> {
        let config = load_config(&self.inner.paths).await.map_err(|_| ())?;
        self.resolve_account(&config, runtime, model)
            .await
            .map_err(|_| ())
    }

    /// [`Supervisor::current_account`] for a provider already known.
    pub(super) async fn current_for(
        &self,
        runtime: Runtime,
        provider: &str,
    ) -> Result<Option<AccountStamp>, ()> {
        let config = load_config(&self.inner.paths).await.map_err(|_| ())?;
        self.account_of(&config, runtime, provider)
            .await
            .map_err(|_| ())
    }

    /// [`Supervisor::current_account`] under `config`, with the refusal.
    pub(in crate::services::agents::workers) async fn resolve_account(
        &self,
        config: &fold_core::ProjectConfig,
        runtime: Runtime,
        model: Option<&str>,
    ) -> Result<Option<AccountStamp>, FoldError> {
        let provider = runtime.provider_of(model).ok_or_else(|| {
            FoldError::new(
                codes::INVALID_CONFIG,
                "an omp role names no provider/id model",
            )
            .with_hint("choose a model that omp lists in Settings → Agents")
        })?;
        self.account_of(config, runtime, provider).await
    }

    async fn account_of(
        &self,
        config: &fold_core::ProjectConfig,
        runtime: Runtime,
        provider: &str,
    ) -> Result<Option<AccountStamp>, FoldError> {
        let Some(name) = config.account_for(provider).cloned() else {
            return Ok(None);
        };
        let dir = lock(&self.inner.launcher)
            .accounts
            .clone()
            .ok_or_else(|| accounts::not_found(&name))?;
        let provider = provider.to_owned();
        tokio::task::spawn_blocking(move || {
            // Each harness uses its own login of the account; the stamp of that login alone tells a later switch whether it changed. A Claude Code role reads the omp index only to name a refusal.
            let stamp = match runtime {
                Runtime::Claude => match accounts::stamp(&dir, &name)? {
                    Some(stamp) => Some(stamp),
                    None if accounts::parts(&dir, &provider, &name)?.omp => {
                        return Err(accounts::runtime_mismatch(runtime, &provider, &name));
                    }
                    None => return Err(accounts::not_found(&name)),
                },
                Runtime::Omp => accounts::named_omp(&dir, &provider, &name)?.stamp,
            };
            // A disabled login is no binding at all, never the harness's own login in its place: its workers hold their turns.
            let key = accounts::lifecycle::LoginKey::new(runtime, &provider, &name);
            if let Err(state) = accounts::lifecycle::gate(&dir, &key, true)? {
                return Err(fold_core::accounts::login_refused(
                    state,
                    &provider,
                    &name,
                    &accounts::lifecycle::enable_step(&name),
                ));
            }
            Ok(stamp)
        })
        .await
        .map_err(|_| FoldError::new(codes::INTERNAL_ERROR, "the account lookup stopped"))?
    }

    /// Lets each running worker whose process started with another account than the project's continue with the project's account: an idle one at once, a working one when its turn ends.
    pub(in crate::services::agents::workers) fn switch_accounts(&self) {
        for agent in self.running_agents() {
            self.switch_soon(&agent);
        }
    }

    pub(super) fn retry_switch_turns(&self) -> bool {
        let turns = lock(&self.inner.switch_turns);
        for agent in turns.keys() {
            self.switch_soon(agent);
        }
        !turns.is_empty()
    }

    /// [`Supervisor::switch_account`] on a task of its own, because a switch waits for the reader of the worker's output to see the process exit.
    pub(super) fn switch_soon(&self, agent: &AgentName) {
        self.switch_task(agent, None);
    }

    /// [`Supervisor::switch_soon`] for an idle process that runs with the project's account already and whose turn waits for a working login: the own login of its harness, Claude Code's or omp's, changed since the `login`th process started, and the process starts again in its session so it reads the new one.
    pub(super) fn restart_soon(&self, agent: &AgentName, login: u64) {
        self.switch_task(agent, Some(login));
    }

    fn switch_task(&self, agent: &AgentName, relogin: Option<u64>) {
        let supervisor = self.clone();
        let agent = agent.clone();
        tokio::spawn(async move {
            if relogin.is_none() {
                match supervisor.apply_pending_move(&agent).await {
                    Ok(true) => return,
                    Ok(false) => {}
                    Err(error) => {
                        tracing::warn!(%agent, code = code_of(&error), "could not move a worker to its role's runtime");
                        return;
                    }
                }
            }
            if let Err(error) = supervisor.switch_account(&agent, relogin, None).await {
                tracing::warn!(%agent, code = code_of(&error), "could not give a worker the project's account");
            }
        });
    }

    /// Notices received after a selection must not enter the old account's input queue, even while its final turn is running.
    pub(super) async fn holds_for_switch(
        &self,
        process: &Process,
        text: String,
        receipt: Option<Receipt>,
    ) -> Option<HeldTurn> {
        let agent = &process.agent;
        {
            // The switch removes the worker from `switching` before it takes the turns that waited, so a turn kept under this guard is always among them.
            let switching = lock(&self.inner.switching);
            if switching.contains(agent) {
                lock(&self.inner.switch_turns)
                    .entry(agent.clone())
                    .or_default()
                    .push((text, receipt));
                return None;
            }
        }
        let account = lock(&self.inner.running)
            .get(agent)
            .filter(|run| {
                run.generation == process.generation && !run.detached.load(Ordering::SeqCst)
            })
            .map(|run| run.account.clone())?;
        match self
            .current_account(process.runtime, process.model.as_deref())
            .await
        {
            Ok(current) if current == account => Some((text, receipt)),
            _ => {
                let first = {
                    let mut turns = lock(&self.inner.switch_turns);
                    let held = turns.entry(agent.clone()).or_default();
                    held.push((text, receipt));
                    held.len() == 1
                };
                if first {
                    self.owed_turns_changed();
                }
                None
            }
        }
    }

    /// Ends the idle process of `agent` that started with another account than the project's, without changing its row, and runs Claude Code again in the same session with `--resume` and the project's account, as a daemon start resumes an idle worker. Its first turn holds the turns that waited for the switch (see [`Supervisor::holds_for_switch`]) and the notices that came while the process changed; without them it runs no turn, unless work waits for a lead. A working worker, one with a turn still queued, one that waits for a person's answer, one that fold started to answer a message and one under another restart keep their process, which takes the turns that waited, and the end of their next turn looks again. A worker that was stopped meanwhile ends `stopped`; in a paused project the row stays for the resume, which reads the account again.
    pub(super) async fn switch_account(
        &self,
        agent: &AgentName,
        relogin: Option<u64>,
        target: Option<&MoveTo>,
    ) -> Result<(), AgentError> {
        let mut sent_turn = false;
        let Some((ran, held)) = self
            .switch_process(agent, relogin, &mut sent_turn, target)
            .await?
        else {
            if target.is_some() {
                return Err(moved());
            }
            // A busy or unavailable binding keeps its queue until the next eligible boundary.
            return Ok(());
        };
        let mut texts = lock(&self.inner.switch_turns)
            .remove(agent)
            .unwrap_or_default();
        texts.extend(held);
        if ran {
            self.account_replaced(agent, relogin, sent_turn || !texts.is_empty());
        }
        if !ran && target.is_some() {
            if !texts.is_empty() {
                self.send_held(agent, texts);
            }
            return Err(moved());
        }
        if !texts.is_empty() {
            self.send_held(agent, texts);
        }
        Ok(())
    }

    /// Whether omp's own login binds the model of `run` now, as its next launch checks it.
    async fn omp_login_binds(&self, run: &super::Running) -> bool {
        let Ok(config) = load_config(&self.inner.paths).await else {
            return false;
        };
        self.omp_binding(&config, run.model.as_deref())
            .await
            .is_ok()
    }

    /// [`Supervisor::switch_account`] up to the turn: whether a new process runs, and the notices held while the process changed; `None` when another restart of the worker is under way, which the turns that wait for a switch go to. `relogin` restarts a process that runs with the project's account already, while its turn waits for a working login.
    async fn switch_process(
        &self,
        agent: &AgentName,
        relogin: Option<u64>,
        sent_turn: &mut bool,
        target: Option<&MoveTo>,
    ) -> Result<Option<(bool, Vec<HeldTurn>)>, AgentError> {
        let none = || Ok(Some((false, Vec::new())));
        let Some(run) = lock(&self.inner.running).get(agent).cloned() else {
            return none();
        };
        let Ok(current) = (match target {
            Some(next) => {
                self.current_account(next.runtime, next.model.as_deref())
                    .await
            }
            None => {
                self.current_account(run.runtime, run.model.as_deref())
                    .await
            }
        }) else {
            // The new selection is unavailable. Never flush its queue on the preceding login.
            return Ok(None);
        };
        if relogin.is_some_and(|generation| {
            generation != run.generation || run.account.is_some() || current.is_some()
        }) {
            return Ok(None);
        }
        if relogin.is_some() && run.runtime == Runtime::Omp {
            // Read before the check, so a login that lands during it still counts as a change.
            let seen = self.login_mark_of(Runtime::Omp).await;
            if !self.omp_login_binds(&run).await {
                // A change of omp's store that leaves no login, such as `omp logout`, keeps the wait: a start now would fail the worker. The next change of the store tries again.
                self.relogin_seen(run.generation, seen);
                return Ok(None);
            }
        }
        if run.turns.is_open() {
            return Ok(None);
        }
        if target.is_none() && run.account == current && relogin.is_none() {
            return none();
        }
        let mut conn = self
            .inner
            .store
            .read()
            .acquire()
            .await
            .map_err(StoreError::from)?;
        let found = agents::find_worker_process(&mut conn, agent).await?;
        drop(conn);
        let Some(row) = found else {
            return none();
        };
        // A move that another boundary applied already, such as a switch that ran first, leaves the new process as it is.
        if target.is_some_and(|next| {
            row.session_id != next.session
                || row.pid != run.pid.map(i64::from)
                || (row.planned_runtime == next.runtime && row.planned_model == next.model)
        }) {
            return Err(moved());
        }
        let waits_for_login = row
            .wait
            .as_ref()
            .is_some_and(|wait| wait.reason == fold_core::turn_waits::WaitReason::Login);
        if row.state != WorkerState::Idle
            || (relogin.is_some() && !waits_for_login)
            || self.waits_for_answer(&row).await?
        {
            return Ok(None);
        }
        if row.role == fold_core::Role::Main {
            let config = load_config(&self.inner.paths).await?;
            if self.main_refusal(&config).is_some() {
                return none();
            }
        }
        if !lock(&self.inner.refreshing).insert(agent.clone()) {
            return Ok(None);
        }
        if !lock(&self.inner.running).get(agent).is_some_and(|live| {
            live.generation == run.generation && !live.detached.load(Ordering::SeqCst)
        }) {
            lock(&self.inner.refreshing).remove(agent);
            return Ok(None);
        }
        lock(&self.inner.switching).insert(agent.clone());
        let held: Arc<Mutex<Vec<HeldTurn>>> = Arc::default();
        let sink: StdinSink = {
            let held = Arc::clone(&held);
            // The receipt goes with the text, so the answer of the turn that takes it reads its messages.
            Arc::new(move |text: &str, receipt: Option<Receipt>| {
                lock(&held).push((text.to_owned(), receipt));
                true
            })
        };
        self.inner.push.register_stdin(agent, sink);
        // A turn that reached the process before its notices were held keeps the process, with every notice held since.
        if run.turns.is_open() {
            self.inner
                .push
                .register_stdin(agent, stdin_sink(run.input.clone()));
            lock(&self.inner.switching).remove(agent);
            lock(&self.inner.refreshing).remove(agent);
            return Ok(Some((false, std::mem::take(&mut *lock(&held)))));
        }
        let switched = self.switch_row(agent, &run, &row, sent_turn, target).await;
        lock(&self.inner.switching).remove(agent);
        lock(&self.inner.refreshing).remove(agent);
        if !matches!(switched, Ok(true)) {
            self.forget_answering(agent);
            self.inner.push.clear_stdin(agent);
            // No process takes the held notices: their messages become owed again.
            let dropped = std::mem::take(&mut *lock(&held));
            self.drop_receipts(dropped.into_iter().filter_map(|(_, receipt)| receipt))
                .await;
            return switched.map(|_| Some((false, Vec::new())));
        }
        // Unlike ordinary notices, direct sends that arrived during the
        // switch wait in the project database, not the old stdin sink.
        if row.role == fold_core::Role::Main {
            tokio::spawn(self.clone().offer_main_message());
        }
        Ok(Some((true, std::mem::take(&mut *lock(&held)))))
    }

    /// The part of [`Supervisor::switch_account`] after the notices wait: the end of the process, the row's check and the new start. Returns whether the new process runs.
    async fn switch_row(
        &self,
        agent: &AgentName,
        run: &super::Running,
        row: &agents::WorkerProcessRow,
        sent_turn: &mut bool,
        target: Option<&MoveTo>,
    ) -> Result<bool, AgentError> {
        run.detached.store(true, Ordering::SeqCst);
        self.terminate(run, false).await;
        let clock = &*self.inner.clock;
        let now = clock.now();
        let mut buffer = EventBuffer::new();
        let current = self
            .inner
            .store
            .write(async |tx| {
                let Some(current) = agents::find_worker_process(tx.conn(), agent).await? else {
                    return Ok::<_, AgentError>(None);
                };
                if current.id != row.id
                    || current.session_id != row.session_id
                    || agents::pause_state(tx.conn()).await?.is_paused()
                {
                    return Ok(None);
                }
                match current.state {
                    WorkerState::Stopping => {
                        agents::record_exit(tx, current.id, ProcessEnd::Stopped, None, now).await?;
                        buffer
                            .append(tx, &stopped_event(&current, None, false)?, now)
                            .await?;
                        notify_ended_requester_in_tx(tx, &mut buffer, agent, now).await?;
                        Ok(None)
                    }
                    WorkerState::Idle | WorkerState::Working => {
                        let started = crate::services::start_ordered_now(tx, clock).await?;
                        agents::restart_worker_process(tx, current.id, started).await?;
                        let mut updated = current;
                        if let Some(next) = target {
                            agents::moves::apply(
                                tx,
                                updated.id,
                                next.runtime,
                                next.model.as_deref(),
                                now,
                            )
                            .await?;
                            updated.planned_runtime = next.runtime;
                            updated.planned_model.clone_from(&next.model);
                        }
                        Ok(Some(updated))
                    }
                    _ => Ok(None),
                }
            })
            .await?;
        self.inner.bus.publish(buffer);
        let Some(current) = current else {
            return Ok(false);
        };
        let kept = BTreeSet::from([agent.clone()]);
        let turn = self.with_catch_up(&current, None, &kept).await;
        *sent_turn = turn.is_some();
        // Stands for a process that cannot start on the new account, as a failed spawn leaves it.
        #[cfg(feature = "failpoints")]
        if fail::eval("account_switch_launch", |_| ()).is_some() {
            self.fail(current.id, agent, "spawn").await?;
            return Ok(false);
        }
        let Some(watch) = self.launch(&current, true, turn).await? else {
            return Ok(false);
        };
        tokio::spawn(self.clone().restart_lost(agent.clone(), watch, None));
        Ok(true)
    }
}

#[cfg(test)]
mod tests {
    use std::sync::Arc;

    use fold_core::config::Runtime;
    use fold_core::{Actor, AgentName, Role, WorkerState, codes};
    use fold_store::agents::{self, NewWorkerProcess};
    use fold_store::testing::TestProject;

    use crate::services::agents::workers::code_of;
    use crate::services::agents::{AgentError, AgentService};
    use crate::services::events::EventBus;

    const ASTRA: &str = "openai-codex/gpt-6.3-astra";

    #[tokio::test]
    async fn a_pin_at_rest_refuses_an_idle_row_whose_process_started_since_the_person_saw_it() {
        let project = TestProject::new().await;
        let service = AgentService::new(
            project.store().clone(),
            EventBus::new(),
            Arc::new(project.clock().clone()),
        );
        let name = AgentName::parse("review-lead").unwrap();
        let now = project.now();
        project
            .store()
            .write(async |tx| {
                let agent_id = agents::insert_agent(tx, &name, now).await?;
                let id = agents::insert_worker_process(
                    tx,
                    &NewWorkerProcess {
                        agent_id,
                        role: Role::ReviewLead,
                        area_id: None,
                        model: None,
                        session_id: "lead-session",
                        started_by: "main",
                        now,
                    },
                )
                .await?;
                agents::set_worker_state(tx, id, WorkerState::Idle, now).await?;
                Ok::<_, AgentError>(())
            })
            .await
            .unwrap();
        let find = async || {
            let mut conn = project.store().read().acquire().await.unwrap();
            agents::find_worker_process(&mut conn, &name)
                .await
                .unwrap()
                .unwrap()
        };
        // The person saw it dormant; a wake of the lead then gave the same row a process.
        let seen = find().await;
        assert_eq!(seen.pid, None);
        project
            .store()
            .write(async |tx| agents::set_worker_pid(tx, seen.id, Some(4242)).await)
            .await
            .unwrap();

        let refused = service
            .plan_at_rest(&Actor::System, &seen, Runtime::Omp, Some(ASTRA.to_owned()))
            .await
            .unwrap_err();
        assert_eq!(code_of(&refused), codes::WORKER_BUSY);
        let row = find().await;
        assert_eq!(row.planned_runtime, Runtime::Claude);
        assert_eq!(
            agents::moves::find(project.store().read(), row.id)
                .await
                .unwrap(),
            None
        );

        // The row as it is now takes the pin.
        service
            .plan_at_rest(&Actor::System, &row, Runtime::Omp, Some(ASTRA.to_owned()))
            .await
            .unwrap();
        let pinned = find().await;
        assert_eq!(pinned.planned_runtime, Runtime::Omp);
        assert_eq!(pinned.planned_model.as_deref(), Some(ASTRA));
    }
}
