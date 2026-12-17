use std::collections::BTreeSet;
use std::sync::atomic::Ordering;
use std::sync::{Arc, Mutex};

use fold_core::accounts::AccountStamp;
use fold_core::{AgentName, WorkerState};
use fold_store::StoreError;
use fold_store::agents::{self, ProcessEnd};

use super::stop::stopped_event;
use super::{Input, Process, Supervisor, lock};
use crate::push::StdinSink;
use crate::services::agents::workers::code_of;
use crate::services::agents::{AgentError, accounts};
use crate::services::events::EventBuffer;
use crate::services::projects::load_config;
use crate::services::tasks::notify_ended_requester_in_tx;

impl Supervisor {
    /// The account the project names now, `None` for Claude Code's own login. An account that cannot be read or that the host lacks gives `Err`, and then no worker changes its account: a start would fail, while the running process can go on.
    pub(super) async fn current_account(&self) -> Result<Option<AccountStamp>, ()> {
        let config = load_config(&self.inner.paths).await.map_err(|_| ())?;
        let Some(name) = config.account else {
            return Ok(None);
        };
        let Some(dir) = lock(&self.inner.launcher).accounts.clone() else {
            return Err(());
        };
        match tokio::task::spawn_blocking(move || accounts::stamp(&dir, &name)).await {
            Ok(Ok(Some(stamp))) => Ok(Some(stamp)),
            _ => Err(()),
        }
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

    /// [`Supervisor::switch_soon`] for an idle process that runs with the project's account already and whose turn waits for a working login: Claude Code's own login changed, the `login`th change the loop of the owed turns saw, and the process starts again in its session so it reads the new one.
    pub(super) fn restart_soon(&self, agent: &AgentName, login: u64) {
        self.switch_task(agent, Some(login));
    }

    fn switch_task(&self, agent: &AgentName, relogin: Option<u64>) {
        let supervisor = self.clone();
        let agent = agent.clone();
        tokio::spawn(async move {
            if let Err(error) = supervisor.switch_account(&agent, relogin).await {
                tracing::warn!(%agent, code = code_of(&error), "could not give a worker the project's account");
            }
        });
    }

    /// Notices received after a selection must not enter the old account's input queue, even while its final turn is running.
    pub(super) async fn holds_for_switch(&self, process: &Process, text: String) -> Option<String> {
        let agent = &process.agent;
        {
            // The switch removes the worker from `switching` before it takes the turns that waited, so a turn kept under this guard is always among them.
            let switching = lock(&self.inner.switching);
            if switching.contains(agent) {
                lock(&self.inner.switch_turns)
                    .entry(agent.clone())
                    .or_default()
                    .push(text);
                return None;
            }
        }
        let account = lock(&self.inner.running)
            .get(agent)
            .filter(|run| {
                run.generation == process.generation && !run.detached.load(Ordering::SeqCst)
            })
            .map(|run| run.account.clone())?;
        match self.current_account().await {
            Ok(current) if current == account => Some(text),
            _ => {
                let first = {
                    let mut turns = lock(&self.inner.switch_turns);
                    let held = turns.entry(agent.clone()).or_default();
                    held.push(text);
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
    async fn switch_account(
        &self,
        agent: &AgentName,
        relogin: Option<u64>,
    ) -> Result<(), AgentError> {
        let mut sent_turn = false;
        let Some((ran, held)) = self.switch_process(agent, relogin, &mut sent_turn).await? else {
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
        if !texts.is_empty() {
            let text = texts.join("\n\n");
            self.send_turn(agent, &text);
        }
        Ok(())
    }

    /// [`Supervisor::switch_account`] up to the turn: whether a new process runs, and the notices held while the process changed; `None` when another restart of the worker is under way, which the turns that wait for a switch go to. `relogin` restarts a process that runs with the project's account already, while its turn waits for a working login.
    async fn switch_process(
        &self,
        agent: &AgentName,
        relogin: Option<u64>,
        sent_turn: &mut bool,
    ) -> Result<Option<(bool, Vec<String>)>, AgentError> {
        let none = || Ok(Some((false, Vec::new())));
        let Some(run) = lock(&self.inner.running).get(agent).cloned() else {
            return none();
        };
        let Ok(current) = self.current_account().await else {
            // The new selection is unavailable. Never flush its queue on the preceding login.
            return Ok(None);
        };
        if relogin.is_some_and(|generation| {
            generation != run.generation || run.account.is_some() || current.is_some()
        }) {
            return Ok(None);
        }
        if run.account == current && relogin.is_none() {
            return none();
        }
        if run.open_turns.load(Ordering::SeqCst) > 0 {
            return Ok(None);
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
        let held: Arc<Mutex<Vec<String>>> = Arc::default();
        let sink: StdinSink = {
            let held = Arc::clone(&held);
            Arc::new(move |text: &str| {
                lock(&held).push(text.to_owned());
                true
            })
        };
        self.inner.push.register_stdin(agent, sink);
        // A turn that reached the process before its notices were held keeps the process, with every notice held since.
        if run.open_turns.load(Ordering::SeqCst) > 0 {
            let input = run.input.clone();
            let live: StdinSink =
                Arc::new(move |text: &str| input.send(Input::Turn(text.to_owned())).is_ok());
            self.inner.push.register_stdin(agent, live);
            lock(&self.inner.switching).remove(agent);
            lock(&self.inner.refreshing).remove(agent);
            return Ok(Some((false, std::mem::take(&mut *lock(&held)))));
        }
        let switched = self.switch_row(agent, &run, &row, sent_turn).await;
        lock(&self.inner.switching).remove(agent);
        lock(&self.inner.refreshing).remove(agent);
        if !matches!(switched, Ok(true)) {
            self.forget_answering(agent);
            self.inner.push.clear_stdin(agent);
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
                        Ok(Some(current))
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
        let Some(watch) = self.launch(&current, true, turn).await? else {
            return Ok(false);
        };
        tokio::spawn(self.clone().restart_lost(agent.clone(), watch, None));
        Ok(true)
    }
}
