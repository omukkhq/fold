use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Weak};
use std::time::Duration;

use crate::services::agents::claude::measurement::TurnUsage;
use fold_core::accounts::AccountName;
use fold_core::config::Runtime;
use fold_core::events::types;
use fold_core::roles::MCP_UNAVAILABLE;
use fold_core::turn_errors::MODEL_UNREACHABLE_TURNS;
use fold_core::turn_waits::{LimitKind, TurnWait, WaitGroup};
use fold_core::{AgentName, EventActor, LiveEvent, NewEvent, WorkerState, codes};
use fold_store::StoreError;
use fold_store::agents::{self, ProcessEnd, TurnTotals};
use serde_json::json;
use tokio::process::{Child, ChildStdout};
use tokio::sync::broadcast::error::RecvError;
use tokio::sync::watch;

use super::super::output::{Activity, LineEffect, Request, RowChange, ToolEvent, TurnError};
use super::lines::Lines;
use super::resume;
use super::stop::stopped_event;
use super::turns;
use super::{Control, Inner, Input, Process, Supervisor, lock};
use crate::push::Receipt;
use crate::services::agents::AgentError;
use crate::services::agents::workers::code_of;
use crate::services::events::{BusMessage, EventBuffer};
use crate::services::projects::file_clock_now;
use crate::services::tasks::notify_ended_requester_in_tx;

mod claude;

/// How long the reader waits for one more line after the process ended.
const LAST_LINES: Duration = Duration::from_millis(200);

impl Supervisor {
    /// Reads the process's stdout line by line until it closes, then records the exit. A line that is not UTF-8 or is longer than [`super::lines::MAX_LINE_BYTES`] is skipped, so the reader keeps draining the pipe whatever the process writes.
    pub(super) async fn drive(
        self,
        mut child: Child,
        stdout: ChildStdout,
        process: Process,
        exit: watch::Sender<bool>,
        detached: Arc<AtomicBool>,
        reaped: Arc<AtomicBool>,
    ) {
        let mut lines = Lines::new(stdout);
        let mut usage = TurnUsage::default();
        let status = loop {
            tokio::select! {
                line = lines.next_line() => match line {
                    Ok(Some(line)) => {
                        self.on_line(&process, &line, detached.load(Ordering::SeqCst), &mut usage).await;
                    }
                    Ok(None) | Err(_) => {
                        let status = child.wait().await;
                        reaped.store(true, Ordering::SeqCst);
                        break status;
                    }
                },
                status = child.wait() => {
                    reaped.store(true, Ordering::SeqCst);
                    // A child of the process can keep the pipe open after the process ended, so the lines it wrote last are read only while they keep coming.
                    while let Ok(Ok(Some(line))) =
                        tokio::time::timeout(LAST_LINES, lines.next_line()).await
                    {
                        self.on_line(&process, &line, detached.load(Ordering::SeqCst), &mut usage).await;
                    }
                    break status;
                }
            }
        };
        // An omp worker's adapter ends what its shell commands started; when it could not, such as after a SIGKILL, the processes that still carry the run's tag end here.
        if process.runtime == Runtime::Omp {
            let tag = super::omp::run_tag(&self.inner.run_space, process.id, process.generation);
            let _ = tokio::task::spawn_blocking(move || super::omp::kill_tagged(&tag)).await;
        }
        self.inner
            .tool_windows
            .close_all(&process.agent, file_clock_now());
        // The notices whose turns the process never answered go back to the wakes before its exit is recorded, so the exit's serving of owed messages finds them. A process that the daemon's stop let go of keeps their marks: the next start points the worker to its inbox.
        let unanswered = process.turns.drain();
        if detached.load(Ordering::SeqCst) {
            unanswered.into_iter().for_each(Receipt::forget);
        } else {
            for receipt in unanswered {
                receipt.dropped().await;
            }
        }
        let code = status.ok().and_then(exit_code);
        if let Err(error) = self
            .on_exit(&process, code, detached.load(Ordering::SeqCst))
            .await
        {
            tracing::warn!(agent = %process.agent, code = code_of(&error), "could not record a worker's exit");
        }
        // Only once the row says the process ended, so no stall decision reads a running row without its stream.
        self.inner.streams.ended(&process.agent, process.generation);
        // A newer process of the agent owns the replays from here on.
        let newer = lock(&self.inner.running)
            .get(&process.agent)
            .is_some_and(|run| run.generation != process.generation);
        if !newer {
            lock(&self.inner.replays).remove(&process.agent);
            if !lock(&self.inner.switching).contains(&process.agent) {
                self.forget_answering(&process.agent);
                let held = lock(&self.inner.switch_turns).remove(&process.agent);
                let receipts = held
                    .into_iter()
                    .flatten()
                    .filter_map(|(_, receipt)| receipt);
                if detached.load(Ordering::SeqCst) {
                    receipts.for_each(Receipt::forget);
                } else {
                    self.drop_receipts(receipts).await;
                }
                self.drop_stop_turns(&process.agent, detached.load(Ordering::SeqCst))
                    .await;
            }
            lock(&self.inner.kept_waiting).remove(&process.agent);
        }
        self.forget(&process);
        self.forget_wait_generation(process.generation);
        self.forget_waiters(process.generation);
        let _ = exit.send(true);
    }

    /// A process the daemon lets go of at its stop changes no row: the interrupted turn's result would make a working worker look idle, and the next start resumes the worker by the state it had.
    async fn on_line(&self, process: &Process, line: &str, detached: bool, usage: &mut TurnUsage) {
        let decoded = match process.runtime {
            Runtime::Claude => {
                claude::decode(line, process.resumed, process.confined, usage).map_err(|_| ())
            }
            Runtime::Omp => super::super::output::omp::decode(
                line,
                process.resumed,
                process.model.as_deref(),
                self.inner.clock.now(),
            ),
        };
        let Ok((session, output)) = decoded else {
            tracing::debug!(agent = %process.agent, "a worker wrote an invalid output line");
            return;
        };
        let LineEffect {
            step,
            activity,
            change,
            request,
            input,
        } = output;
        let starts = matches!(change, RowChange::TurnStarted { .. });
        if !detached && (input || starts) {
            // Only Claude Code starts a turn for lines it queued while another turn ran.
            process
                .turns
                .boundary(starts && process.runtime == Runtime::Claude);
        }
        if process.confined
            && let Activity::Tools { calls, .. } = &activity
        {
            self.track_tool_calls(&process.agent, calls);
        }
        if !detached {
            self.inner.streams.line(
                &process.agent,
                process.generation,
                self.inner.clock.now(),
                activity,
            );
        }
        if let Some(went) = session {
            let first = process.session.send_if_modified(|seen| {
                let first = seen.is_none();
                if first {
                    *seen = Some(went);
                }
                first
            });
            // The session read the turn of its start, so a later new session must not tell the own work of that turn again.
            if first && went {
                lock(&self.inner.resumed_own_work).remove(&process.agent);
            }
            if !first && !went && !detached && process.runtime == Runtime::Omp {
                process.lost_after_ready.send_replace(true);
            }
        }
        match request {
            Some(Request::Unsupported(id)) => {
                if let Some(run) = lock(&self.inner.running)
                    .get(&process.agent)
                    .filter(|run| run.generation == process.generation)
                {
                    let _ = run.input.send(Input::Control(Control::Unsupported(id)));
                }
            }
            Some(Request::Permission(request)) if !detached => {
                self.on_tool_request(process, request).await;
            }
            Some(Request::Permission(_)) | None => {}
        }
        let id = process.id;
        let mut ended = None;
        let mut waits = false;
        // The result of a turn that a pause or a stop interrupted after fold let go of its process still counts what the turn spent. An omp process reports only a turn it ran; a Claude Code process also writes a result fold no longer follows, so only the result of the turn that was open when fold let go of it counts, once.
        let interrupted = detached
            && matches!(change, RowChange::TurnEnded { .. })
            && (process.runtime == Runtime::Omp || process.turns.take_open());
        let written: Result<(), AgentError> = match change {
            RowChange::TurnEnded { totals, .. } if interrupted => {
                let now = self.inner.clock.now();
                self.inner
                    .store
                    .write(async |tx| {
                        if agents::find_worker_process(tx.conn(), &process.agent)
                            .await?
                            .is_some_and(|current| {
                                current.id == process.id
                                    && current.session_id == process.session_id
                                    && current.pid == process.pid.map(i64::from)
                            })
                        {
                            agents::record_interruption(tx, process.id, (*totals).clone(), now)
                                .await?;
                        }
                        Ok::<_, StoreError>(())
                    })
                    .await
                    .map_err(AgentError::from)
            }
            _ if detached => Ok(()),
            RowChange::None => Ok(()),
            RowChange::RegistrationFailed => {
                self.fail_unreachable(process).await;
                return;
            }
            RowChange::PermissionMode => {
                tracing::warn!(agent = %process.agent, "a Claude Code worker runs in another permission mode than fold started it with");
                self.fail_registration(process, fold_core::roles::CLAUDE_PERMISSION_MODE)
                    .await;
                return;
            }
            RowChange::Unsupported => {
                tracing::warn!(agent = %process.agent, "the omp on the host is older than the oldest supported release");
                self.fail_registration(process, fold_core::roles::OMP_UNSUPPORTED)
                    .await;
                return;
            }
            RowChange::ModelNotListed => {
                tracing::warn!(agent = %process.agent, "omp lists no such model for the reviewer's login");
                self.fail_registration(process, codes::OMP_MODEL_NOT_LISTED)
                    .await;
                return;
            }
            RowChange::EffortNotListed => {
                tracing::warn!(agent = %process.agent, "an omp reviewer's model does not run at the role's effort");
                self.fail_registration(process, codes::OMP_EFFORT_NOT_LISTED)
                    .await;
                return;
            }
            RowChange::ProtocolFailed(text) => {
                tracing::warn!(agent = %process.agent, "the omp adapter of a worker refused what omp sent");
                self.fail_registration_with(process, fold_core::roles::OMP_PROTOCOL, Some(&text))
                    .await;
                return;
            }
            RowChange::RouteChanged => {
                tracing::warn!(agent = %process.agent, "an omp reviewer found its model's destination changed");
                self.fail_registration(process, codes::OMP_ROUTE_CHANGED)
                    .await;
                return;
            }
            RowChange::Destination { api, base_url } => {
                let kept = self
                    .inner
                    .store
                    .write(async |tx| {
                        let kept = agents::routes::pin_destination(tx, id, &api, &base_url).await?;
                        if kept {
                            agents::routes::registered(tx, id, &process.session_id).await?;
                        }
                        Ok::<_, fold_store::StoreError>(kept)
                    })
                    .await;
                match kept {
                    Ok(true) => Ok(()),
                    Ok(false) => {
                        tracing::warn!(agent = %process.agent, "an omp reviewer reported another destination than its assignment's first launch");
                        self.fail_registration(process, codes::OMP_ROUTE_CHANGED)
                            .await;
                        return;
                    }
                    Err(error) => Err(AgentError::from(error)),
                }
            }
            RowChange::TurnStarted { model } => self
                .inner
                .store
                .write(async |tx| {
                    agents::set_worker_context(tx, id, model.as_deref(), None).await?;
                    agents::mark_worker_working(tx, id).await?;
                    Ok::<_, StoreError>(())
                })
                .await
                .map_err(AgentError::from),
            RowChange::Context { tokens, model } => {
                let recorded = self.record_context(process, tokens, model.as_deref()).await;
                // The model's answer has read the notices that its turn showed it: their messages are read before the turn's Stop hook counts the unread ones.
                if tokens > 0 {
                    for receipt in process.turns.answered() {
                        receipt.taken().await;
                    }
                }
                recorded
            }
            RowChange::TurnEnded {
                totals,
                windows,
                mut error,
                context,
                opening,
            } => {
                // The opening context counts only for the session's first measured turn: no turn of the session recorded a context before.
                let mut first = None;
                // A runtime that reports the context only at the turn's end records it before the end, as Claude Code's answers record theirs during the turn.
                if let Some(tokens) = context {
                    if opening.is_some() && !self.context_measured(process).await {
                        first = opening;
                    }
                    if let Err(error) = self.record_context(process, tokens, None).await {
                        tracing::warn!(agent = %process.agent, code = code_of(&error), "could not record a worker's context");
                    }
                }
                if process.native
                    && process.runtime == Runtime::Claude
                    && let Some(error) = &mut error
                {
                    error.text = "Claude Code reported an error on the named native login. Check the account on the host.".to_owned();
                }
                ended = Some((windows, first));
                // A turn that ended well and reached the model read the notices it showed the model, even without a reported context; this comes before the turn counts as ended, so no check of an answered worker finds the messages unread. A turn that never reached the model, waits, or ended in an interrupt or error gives the messages it did not settle back to the wakes.
                let settled = process.turns.ended(
                    error.is_none() && turns::reached_model(&totals),
                    process.runtime == Runtime::Claude,
                );
                for receipt in settled.taken {
                    receipt.taken().await;
                }
                for receipt in settled.dropped {
                    receipt.dropped().await;
                }
                match self.end_turn(process, *totals, error.as_deref()).await {
                    Ok(true) => {
                        waits = true;
                        Ok(())
                    }
                    Ok(false) => Ok(()),
                    Err(error) => Err(error),
                }
            }
        };
        if let Err(error) = &written {
            tracing::warn!(agent = %process.agent, code = code_of(error), "could not record a worker's output");
        }
        if let Ok(event) = LiveEvent::new(
            types::WORKER_OUTPUT,
            None,
            step.data(process.agent.as_str()),
        ) {
            self.inner.bus.publish_live(event);
        }
        // A turn that waits asks for no hand-off and is no answer: fold owes the worker the turn.
        if let Some((windows, opening)) = ended
            && written.is_ok()
            && !waits
        {
            self.after_turn(&process.agent, &windows, opening).await;
            if !process.confined {
                tokio::spawn(self.clone().offer_main_message());
            }
        }
    }

    /// Write attribution includes nested calls and continues while a detached process drains.
    fn track_tool_calls(&self, agent: &AgentName, calls: &[ToolEvent]) {
        let windows = &self.inner.tool_windows;
        for call in calls {
            match call {
                ToolEvent::Opened {
                    id,
                    may_write: true,
                    ..
                } => {
                    windows.open(agent, id, file_clock_now());
                }
                ToolEvent::Opened {
                    may_write: false, ..
                } => {}
                ToolEvent::Closed { id } => windows.close(agent, id, file_clock_now()),
            }
        }
    }

    /// Whether the row of `process` holds a context that a turn of its current session recorded. A row that fold cannot read, or that another process or session owns now, counts as measured.
    async fn context_measured(&self, process: &Process) -> bool {
        let Ok(mut conn) = self.inner.store.read().acquire().await else {
            return true;
        };
        agents::find_worker_process(&mut conn, &process.agent)
            .await
            .ok()
            .flatten()
            .is_none_or(|row| {
                row.id != process.id
                    || row.session_id != process.session_id
                    || row.context_tokens > 0
            })
    }

    /// Records the context size of a request the model answered. A model that answers ends the worker's wait for the network, a usage limit or a working login at once, with the wait's error and with `worker.wait_ended`, and releases the turns that wait for the same cause, so the turn that runs again shows as work while it works.
    async fn record_context(
        &self,
        process: &Process,
        tokens: u64,
        model: Option<&str>,
    ) -> Result<(), AgentError> {
        let now = self.inner.clock.now();
        let id = process.id;
        let agent = &process.agent;
        let mut buffer = EventBuffer::new();
        let cleared = self
            .inner
            .store
            .write(async |tx| {
                agents::set_worker_context(tx, id, model, Some(tokens)).await?;
                if tokens == 0 {
                    return Ok::<_, AgentError>(None);
                }
                let cleared = agents::clear_turn_wait(tx, id).await?;
                if let Some(group) = cleared {
                    // The error was the wait's own text, which no longer holds.
                    agents::clear_turn_error(tx, id).await?;
                    buffer.append(tx, &wait_ended(agent, group)?, now).await?;
                }
                Ok(cleared)
            })
            .await?;
        self.inner.bus.publish(buffer);
        if cleared.is_some() {
            self.turn_answered(process, true, cleared);
        }
        Ok(())
    }

    /// Counts a finished turn. A turn that ended in an error leaves Claude Code's text on the row; the turn that makes [`MODEL_UNREACHABLE_TURNS`] in a row that reached no model appends `worker.model_unreachable`, once per run of such turns, so the main agent and the worker's starter hear of it. A turn that ended for a cause outside the worker, the network, a usage limit or a working login, is no failed turn: the row holds the wait, the start of a wait appends `worker.waiting`, and fold runs the turn again once the cause has passed (see [`Supervisor::owed_turns_changed`]). Any other end of a turn ends the row's wait with `worker.wait_ended`, and a turn that reached the model or ended well releases the turns that wait for it. A turn that ended well clears the error. Returns whether the turn waits.
    async fn end_turn(
        &self,
        process: &Process,
        totals: TurnTotals,
        error: Option<&TurnError>,
    ) -> Result<bool, AgentError> {
        let now = self.inner.clock.now();
        let id = process.id;
        let agent = &process.agent;
        let mut buffer = EventBuffer::new();
        let wait = error.and_then(|error| error.wait.as_ref());
        // The account the process ran with is the one whose login a refused turn names; a project's own account can have changed since the start.
        let Some(account) = lock(&self.inner.running)
            .get(agent)
            .filter(|run| {
                run.generation == process.generation && !run.detached.load(Ordering::SeqCst)
            })
            .map(|run| {
                run.account
                    .as_ref()
                    .map_or_else(AccountName::default_account, |stamp| stamp.name.clone())
            })
        else {
            // A detached result neither changes the replacement's row nor starts its hand-off.
            return Ok(true);
        };
        let answered = error.is_none_or(|error| error.reached_model);
        let cleared = self
            .inner
            .store
            .write(async |tx| {
                let mut cleared = None;
                match (error, wait) {
                    (Some(error), Some(wait)) => {
                        let new =
                            agents::record_turn_wait(tx, id, &error.text, wait, &account, now)
                                .await?;
                        if matches!(wait, TurnWait::Login) && process.runtime == Runtime::Claude {
                            agents::record_refused_login(tx, &account, now).await?;
                        }
                        if new == Some(true) {
                            // A full lease from the start of the wait, which the sweeper keeps while it lasts.
                            if let Some(row) = agents::find_worker_process(tx.conn(), agent).await?
                            {
                                let renewal = fold_store::tasks::claims::renew_of_agent(
                                    tx,
                                    row.agent_id,
                                    now,
                                )
                                .await?;
                                crate::services::tasks::append_renewed::<AgentError>(
                                    tx,
                                    &mut buffer,
                                    &renewal,
                                    now,
                                )
                                .await?;
                            }
                            let group = wait.group();
                            let event = NewEvent::new(types::WORKER_WAITING, EventActor::fold())?
                                .data(json!({
                                "agent": agent.as_str(),
                                "reason": group.reason.as_str(),
                                "limit": group.limit.map(LimitKind::as_str),
                            }))?;
                            buffer.append(tx, &event, now).await?;
                        }
                    }
                    (Some(error), None) => {
                        if !process.confined
                            && let Some(row) = agents::find_worker_process(tx.conn(), agent).await?
                        {
                            self.note_main_failure(process.generation, row.turns);
                        }
                        let failed = agents::record_turn_error(
                            tx,
                            id,
                            &error.text,
                            error.reached_model,
                            error.stop,
                            now,
                        )
                        .await?;
                        if failed == Some(MODEL_UNREACHABLE_TURNS) {
                            let event =
                                NewEvent::new(types::WORKER_MODEL_UNREACHABLE, EventActor::fold())?
                                    .data(json!({
                                        "agent": agent.as_str(),
                                        "turns": MODEL_UNREACHABLE_TURNS,
                                    }))?;
                            buffer.append(tx, &event, now).await?;
                        }
                    }
                    (None, _) => agents::clear_turn_error(tx, id).await?,
                }
                // Native renewal keeps the registration stamp. A setup token instead needs a new stamp.
                if process.runtime == Runtime::Claude
                    && answered
                    && wait.is_none()
                    && (account.is_default() || process.native)
                {
                    agents::clear_refused_login(tx, &account).await?;
                }
                if wait.is_none() {
                    cleared = agents::clear_turn_wait(tx, id).await?;
                    if let Some(group) = cleared {
                        buffer.append(tx, &wait_ended(agent, group)?, now).await?;
                    }
                }
                agents::record_turn(tx, id, totals.clone(), now).await?;
                Ok::<_, AgentError>(cleared)
            })
            .await?;
        self.inner.bus.publish(buffer);
        self.turn_ended(agent);
        if let Some(wait) = wait {
            tracing::info!(%agent, reason = wait.group().reason.as_str(), "a worker's turn waits for a cause outside it");
            self.turn_waiting(process, wait.group());
        } else {
            self.turn_answered(process, answered, cleared);
        }
        if error.is_none() {
            self.release_stop_turns(process);
        }
        Ok(wait.is_some())
    }

    /// Ends a worker whose fold MCP server did not connect, which without the fold tools can only end its turns: the row ends `failed` with [`MCP_UNAVAILABLE`] at once, and the process is let go of and stopped, so the rest of its turn changes no row. A worker that a stop is ending is left to the stop. A failure that cannot be recorded still stops the process, whose exit then records the failure. The stop runs in a task of its own, because it waits for the exit that this process's reader records.
    async fn fail_unreachable(&self, process: &Process) {
        tracing::warn!(agent = %process.agent, "the fold MCP server of a worker did not connect");
        self.fail_registration(process, MCP_UNAVAILABLE).await;
    }

    /// [`Supervisor::fail_unreachable`] with another failure `reason`, for a process that registered where it must not run.
    async fn fail_registration(&self, process: &Process, reason: &str) {
        self.fail_registration_with(process, reason, None).await;
    }

    /// [`Supervisor::fail_registration`] that also leaves `error` as the row's last error.
    async fn fail_registration_with(&self, process: &Process, reason: &str, error: Option<&str>) {
        let run = lock(&self.inner.running)
            .get(&process.agent)
            .filter(|run| run.generation == process.generation)
            .cloned();
        let Some(run) = run else {
            return;
        };
        // Let go of before the row ends, so a resume that sees the failed row also waits for this process. A process that a pause or the daemon's stop let go of already is theirs.
        if run.detached.swap(true, Ordering::SeqCst) {
            return;
        }
        let failed = self
            .fail_when(process.id, &process.agent, reason, error, |row| {
                row.state != WorkerState::Stopping
            })
            .await;
        match failed {
            Ok(true) => {}
            Ok(false) => {
                run.detached.store(false, Ordering::SeqCst);
                return;
            }
            Err(error) => {
                run.detached.store(false, Ordering::SeqCst);
                tracing::warn!(agent = %process.agent, code = code_of(&error), "could not record a worker that cannot reach fold");
            }
        }
        let supervisor = self.clone();
        tokio::spawn(async move { supervisor.terminate(&run, true).await });
    }

    /// A stop that fold asked for ends `stopped` with `worker.stopped`; any other exit ends `failed` with `worker.failed`. A process the daemon let go of at its own stop leaves the row as it was. A process that exited with an error and wrote to stderr leaves the last lines it wrote as the row's last error, unless fold stopped it: the signals of a stop end it with an error too.
    async fn on_exit(
        &self,
        process: &Process,
        code: Option<i32>,
        detached: bool,
    ) -> Result<(), AgentError> {
        let now = self.inner.clock.now();
        let id = process.id;
        if detached {
            if let Some(pid) = process.pid {
                self.inner
                    .store
                    .write(async |tx| agents::clear_worker_pid(tx, id, pid).await)
                    .await?;
            }
            return Ok(());
        }
        let stderr = match code {
            Some(0) => None,
            _ if process.runtime==Runtime::Omp => Some("The omp process stopped unexpectedly. omp's own error output is in omp-stderr.log in the worker's folder; check it and the login, then restart this worker.".to_owned()),
            _ if process.native => Some("Claude Code exited unsuccessfully on the named native login. Check the account on the host.".to_owned()),
            _ => process.stderr.text(LAST_LINES).await,
        };
        // A `--resume` that found no session exits too; fold starts the worker in a new session next, so the event says so.
        let session_lost = *process.session.borrow() == Some(false);
        let mut buffer = EventBuffer::new();
        let agent = &process.agent;
        self.inner
            .store
            .write(async |tx| {
                let Some(row) = agents::find_worker_process(tx.conn(), agent).await? else {
                    return Ok::<_, AgentError>(());
                };
                if row.id != id || !row.state.is_running() {
                    return Ok(());
                }
                agents::close_open_questions(tx, id, now).await?;
                let event = if row.state == WorkerState::Stopping {
                    agents::record_exit(tx, id, ProcessEnd::Stopped, code, now).await?;
                    stopped_event(&row, code, process.park_ended.load(Ordering::SeqCst))?
                } else {
                    if let Some(stderr) = &stderr {
                        agents::set_exit_error(tx, id, stderr, now).await?;
                    }
                    agents::record_exit(tx, id, ProcessEnd::Failed("exited"), code, now).await?;
                    let mut data = json!({
                        "agent": agent.as_str(),
                        "reason": "exited",
                        "exit_code": code,
                    });
                    if session_lost {
                        data["session_lost"] = json!(true);
                    }
                    NewEvent::new(types::WORKER_FAILED, EventActor::fold())?.data(data)?
                };
                buffer.append(tx, &event, now).await?;
                notify_ended_requester_in_tx(tx, &mut buffer, agent, now).await?;
                Ok(())
            })
            .await?;
        self.inner.bus.publish(buffer);
        Ok(())
    }

    /// Does from the stored state what the events the watcher missed would have done: answers each `ask` question whose messages all have their replies, stops each short-lived worker whose work is done, tells each running task worker about changes requested of it, and serves the resumes, send-backs, failed proposal checks, reviews of new versions and notices of unanswered asks the limits held back.
    async fn recover(self) {
        self.answer_open_asks().await;
        self.stop_done_workers().await;
        self.clone().wake_dormant().await;
        self.notify_running_authors().await;
        self.clone().resume_owed_send_backs().await;
        self.clone().resume_owed_gate_runs().await;
        self.clone().resume_owed_reviewers(None).await;
        self.clone().give_owed_conflicts().await;
        self.clone().resume_owed_messages().await;
        self.clone().resume_owed_ask_notices().await;
        self.clone().catch_up_main().await;
        self.resume_pending().await;
    }
}

/// The `worker.wait_ended` of `agent`'s wait in `group`.
fn wait_ended(agent: &AgentName, group: WaitGroup) -> Result<NewEvent, AgentError> {
    Ok(
        NewEvent::new(types::WORKER_WAIT_ENDED, EventActor::fold())?.data(json!({
            "agent": agent.as_str(),
            "reason": group.reason.as_str(),
            "limit": group.limit.map(LimitKind::as_str),
        }))?,
    )
}

/// A signal's exit is reported as 128 plus its number, as a shell does.
fn exit_code(status: std::process::ExitStatus) -> Option<i32> {
    use std::os::unix::process::ExitStatusExt;
    status
        .code()
        .or_else(|| status.signal().map(|signal| 128 + signal))
}

/// Stops each short-lived worker whose work an event finished. A watcher that falls behind the bus checks the stored state instead of the events it missed. It holds the supervisor weakly, so the project's handle can drop.
pub(super) async fn watch_done(
    inner: Weak<Inner>,
    mut receiver: tokio::sync::broadcast::Receiver<BusMessage>,
) {
    loop {
        let event = match receiver.recv().await {
            Ok(BusMessage::Durable(event)) => event,
            Ok(BusMessage::Live(_)) => continue,
            Err(RecvError::Lagged(missed)) => {
                let Some(inner) = inner.upgrade() else {
                    return;
                };
                tracing::warn!(
                    missed,
                    "the worker supervisor missed events; it checks the stored state"
                );
                tokio::spawn(Supervisor { inner }.recover());
                continue;
            }
            Err(RecvError::Closed) => return,
        };
        let Some(inner) = inner.upgrade() else {
            return;
        };
        let supervisor = Supervisor { inner };
        supervisor.on_event(&event).await;
        tokio::spawn(supervisor.clone().wake_main(event.clone()));
        if fold_core::agents::push::is_pushed(&event) && !lock(&supervisor.inner.dormant).is_empty()
        {
            tokio::spawn(supervisor.clone().wake_dormant_for(event.clone()));
        }
        if event.event_type == types::WORKER_STOPPED {
            tokio::spawn(supervisor.clone().catch_up_after_stop(event.clone()));
        }
        if let Some((goal, control)) = super::goal_pause::stopped_goal(&event) {
            tokio::spawn(supervisor.clone().stop_goal_workers(goal, control));
        }
        if let Some(goal) = super::goal_pause::resumed_goal(&event) {
            tokio::spawn(supervisor.clone().resume_goal_workers(goal));
        }
        let done = match supervisor.done_workers(&event).await {
            Ok(done) => done,
            Err(error) => {
                tracing::warn!(
                    seq = event.seq,
                    code = error.code().unwrap_or(codes::INTERNAL_ERROR),
                    "could not check for finished workers"
                );
                continue;
            }
        };
        for agent in done.stop {
            supervisor.spawn_stop(agent);
        }
        if !done.held.is_empty() {
            let held = done.held;
            let supervisor = supervisor.clone();
            tokio::spawn(async move { supervisor.tell_batch_holders(&held).await });
        }
        let items = resume::resume_items(&event);
        if !items.is_empty() {
            tokio::spawn(supervisor.clone().resume_authors(items));
        }
        if let Some(owed) = super::conflict::conflict_fixer(&event) {
            tokio::spawn(supervisor.clone().give_conflict_to_reviewer(owed));
        }
        if let Some(run) = super::gate::gate_run(&event) {
            tokio::spawn(supervisor.clone().resume_gate_author(run));
        }
        if event.event_type == types::TASK_SENT_BACK
            && let Some(task) = event.task
        {
            tokio::spawn(supervisor.clone().resume_sent_back(task));
        }
        // A version that waits for a reviewer that has ended resumes that reviewer, which still holds the review claim; a reviewer's own fix version that fold applied after its turn ended is one, and so is a human's edit.
        if (event.event_type == types::PROPOSAL_VERSION_ADDED
            || event.event_type == types::PROPOSAL_HUMAN_EDITED
            || event.event_type == types::PROPOSAL_REVIEW_AGAIN_REQUESTED
            || event.event_type == types::PROPOSAL_REVIEWER_FIXED)
            && let Some(proposal) = event.proposal
        {
            tokio::spawn(supervisor.clone().resume_owed_reviewers(Some(proposal)));
        }
        // fold's message of a fix it dropped for a refusal starts no worker, so the review claim holder that waits stopped hears of it here; a drop for a new version, of the author or of a human's edit, resumes the reviewer through its owed review above.
        if event.event_type == types::PROPOSAL_REVIEW_FIX_DROPPED
            && let Some(proposal) = event.proposal
            && let Some(version) = event
                .data
                .get("version")
                .and_then(serde_json::Value::as_u64)
                .and_then(|version| u32::try_from(version).ok())
            && let Some(reason) = event
                .data
                .get("reason")
                .and_then(serde_json::Value::as_str)
                .filter(|reason| *reason != "new_version")
        {
            tokio::spawn(supervisor.clone().resume_for_dropped_fix(
                proposal,
                version,
                reason.to_owned(),
            ));
        }
        if let Some(agent) = super::message::answering_agent(&event) {
            supervisor.stop_if_answered(&agent).await;
        }
        // A task worker whose proposal waits for review keeps its place only while it waits on a check run, an ask or a permission question of its own.
        if event.event_type == types::CHECKS_FINISHED
            || event.event_type == types::MESSAGE_ASK_CLOSED
            || event.event_type == types::WORKER_PERMISSION_ANSWERED
        {
            tokio::spawn(supervisor.clone().stop_done_task_workers());
        }
        if event.event_type == types::WORKERS_ACCOUNT_CHANGED {
            supervisor.switch_accounts();
            let waiting = supervisor.clone();
            tokio::spawn(async move {
                if let Err(error) = waiting.resume_login_waits().await {
                    tracing::warn!(
                        code = super::super::code_of(&error),
                        "could not run the workers that waited for a login again"
                    );
                }
            });
        }
        // A message to a stopped worker starts it; one sent while it was stopping waits for its stop, and one the limits hold waits for a freed place or a raised limit.
        if event.event_type == types::MESSAGE_SENT
            || event.event_type == types::WORKER_STOPPED
            || event.event_type == types::WORKER_FAILED
            || event.event_type == types::WORKERS_LIMITS_CHANGED
        {
            tokio::spawn(supervisor.clone().resume_owed_messages());
        }
        // fold's notice of an unanswered ask starts the reviewer that parked itself to wait for a person, also once a place under the limits frees.
        if (event.event_type == types::MESSAGE_SENT
            && event.actor.as_str() == fold_core::EventActor::FOLD)
            || event.event_type == types::WORKER_STOPPED
            || event.event_type == types::WORKER_FAILED
            || event.event_type == types::WORKERS_LIMITS_CHANGED
        {
            tokio::spawn(supervisor.clone().resume_owed_ask_notices());
        }
        // A freed worker slot or a raised limit can serve a resume that the limits refused earlier.
        if event.event_type == types::WORKER_STOPPED
            || event.event_type == types::WORKER_FAILED
            || event.event_type == types::WORKERS_LIMITS_CHANGED
        {
            tokio::spawn(supervisor.clone().resume_owed_send_backs());
            tokio::spawn(supervisor.clone().resume_owed_gate_runs());
            tokio::spawn(supervisor.clone().resume_owed_reviewers(None));
            tokio::spawn(supervisor.clone().give_owed_conflicts_to_ended());
            tokio::spawn(supervisor.resume_pending());
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_signal_exit_counts_as_128_plus_the_signal() {
        use std::os::unix::process::ExitStatusExt;
        assert_eq!(exit_code(std::process::ExitStatus::from_raw(0)), Some(0));
        assert_eq!(exit_code(std::process::ExitStatus::from_raw(2)), Some(130));
        assert_eq!(
            exit_code(std::process::ExitStatus::from_raw(1 << 8)),
            Some(1)
        );
    }
}
