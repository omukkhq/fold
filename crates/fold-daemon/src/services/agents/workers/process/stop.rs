use std::collections::HashSet;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Duration;

use fold_core::config::Runtime;
use fold_core::events::types;
use fold_core::{
    AgentName, EventActor, FoldError, GoalId, MessageId, NewEvent, Role, TaskId, TaskStatus,
    WorkerState, codes,
};
use fold_store::agents::{self, ProcessEnd, WorkerProcessRow};
use fold_store::messages::{self, AskScope};
use fold_store::tasks::goal_controls;
use fold_store::{SqliteConnection, StoreError, tasks};
use serde_json::json;
use tokio::sync::watch;

use super::{Control, Input, Running, Supervisor, lock};
use crate::services::agents::AgentError;
use crate::services::agents::workers::code_of;
use crate::services::events::EventBuffer;
use crate::services::projects::load_config;
use crate::services::reviews::{HeldBatch, held_open_batches, tell_batch_holder};
use crate::services::tasks::notify_ended_requester_in_tx;

/// How long a stop waits for the exit after SIGKILL.
const KILL_WAIT: Duration = Duration::from_secs(10);

/// How often a stop looks at the clock while it waits for an exit.
const STOP_POLL: Duration = Duration::from_millis(50);

/// How long the stop of a finished worker waits for its turn to end before it stops the worker between two tool calls.
const DONE_SETTLE: Duration = Duration::from_secs(30);

/// How long the stop of a finished worker waits at most, for a tool call that never returns.
const DONE_GRACE: Duration = Duration::from_secs(120);

/// How often the stop of a finished worker reads its row while it waits for the turn to end.
const DONE_POLL: Duration = Duration::from_millis(100);

impl Supervisor {
    /// Marks the agent's running worker `stopping`, then ends its process: the interrupt of a working turn and a closed stdin, then SIGINT, SIGTERM and SIGKILL, each after its timeout. It returns once the process has exited and its exit is recorded, with whether it stopped a running worker. A worker that is not running is left as it is; one whose row runs without a process here ends `stopped` at once.
    pub(in crate::services::agents::workers) async fn stop(
        &self,
        agent: &AgentName,
    ) -> Result<bool, AgentError> {
        Ok(self
            .stop_when(agent, |_| true, false, ParkStep::Keep)
            .await?
            .stopped)
    }

    /// [`Supervisor::stop`] for a caller of `stop_worker` that names no park: it also ends the park of a parked worker, running or ended, with its waits, in the transaction that marks it `stopping`. The stop of a parked worker that has ended appends `worker.stopped` with `park_ended` as `actor` and starts no process; the stop of a parked worker that still stops gives `park_ended` to the `worker.stopped` of its exit. With `hold`, a supervised main is also held, for a human who wants it to stay stopped: the row is held in the transaction that marks it `stopping`, or at once when it has ended already, so no notice, message or catch-up starts it until a human starts it again.
    pub(in crate::services::agents::workers) async fn stop_plain(
        &self,
        agent: &AgentName,
        hold: bool,
        actor: EventActor,
    ) -> Result<Stop, AgentError> {
        self.stop_when(agent, |_| true, hold, ParkStep::End(actor))
            .await
    }

    /// [`Supervisor::stop`] that parks the worker for `park`: in the transaction that marks it `stopping`, or at once when it has ended already, the row records the agent that parked it and what it waits for, with `worker.parked`. The worker keeps its session and claims, and only the parking agent's message or a person's resumes it; another agent's message waits for that go. Returns whether it stopped a running worker.
    pub(in crate::services::agents::workers) async fn stop_and_park(
        &self,
        agent: &AgentName,
        park: &Park,
    ) -> Result<bool, AgentError> {
        Ok(self
            .stop_when(agent, |_| true, false, ParkStep::Park(park))
            .await?
            .stopped)
    }

    /// [`Supervisor::stop_and_park`] of a worker that `still` holds for, read in the transaction that marks it `stopping`, so a row that changed since the caller read it is left running.
    pub(in crate::services::agents::workers) async fn stop_and_park_when(
        &self,
        agent: &AgentName,
        park: &Park,
        still: impl Fn(&WorkerProcessRow) -> bool,
    ) -> Result<bool, AgentError> {
        Ok(self
            .stop_when(agent, still, false, ParkStep::Park(park))
            .await?
            .stopped)
    }

    /// Stops the task worker `agent` for the pause or cancellation `control` of `goal`, the way [`Supervisor::stop`] does, and records on its row in the transaction that marks it `stopping` that this control stopped it ([`goal_controls::mark_goal_stop`]). That transaction reads the goal's latest control first, so a resume or another control that committed before it leaves the worker running; a resume that commits after it finds the mark and queues the worker. An ended worker is left as it is. Returns whether it stopped a running worker.
    pub(super) async fn stop_for_goal(
        &self,
        agent: &AgentName,
        goal: GoalId,
        control: i64,
    ) -> Result<bool, AgentError> {
        #[cfg(feature = "failpoints")]
        fail::fail_point!("worker_goal_stop_before");
        let stop = self
            .stop_when(
                agent,
                |row| row.role == Role::TaskWorker,
                false,
                ParkStep::Goal { goal, control },
            )
            .await?;
        #[cfg(feature = "failpoints")]
        fail::fail_point!("worker_goal_stop_done");
        Ok(stop.stopped)
    }

    /// [`Supervisor::stop`] of a worker that `still` holds for, read in the transaction that marks it `stopping`; with `hold`, a supervised main is also held (see [`Supervisor::stop_plain`]); `park` parks the worker (see [`Supervisor::stop_and_park`]), ends its park (see [`Supervisor::stop_plain`]) or keeps it as it is.
    async fn stop_when(
        &self,
        agent: &AgentName,
        still: impl Fn(&WorkerProcessRow) -> bool,
        hold: bool,
        park: ParkStep<'_>,
    ) -> Result<Stop, AgentError> {
        let now = self.inner.clock.now();
        let mut buffer = EventBuffer::new();
        // Set before the commit, so the exit's `worker.stopped`, whose write comes after this one, says the park ended.
        let mut flagged: Option<Arc<AtomicBool>> = None;
        let written = self
            .inner
            .store
            .write(async |tx| {
                let Some(row) = agents::find_worker_process(tx.conn(), agent).await? else {
                    return Ok::<_, AgentError>((None, false));
                };
                let hold = hold && row.role == Role::Main;
                if !row.state.is_running() {
                    if hold && row.state != WorkerState::Starting {
                        agents::hold_worker(tx, row.id, now).await?;
                    }
                    let ended = match &park {
                        ParkStep::Keep | ParkStep::Goal { .. } => false,
                        ParkStep::Park(park) => {
                            park_row(tx, &mut buffer, &row, park, now).await?;
                            false
                        }
                        ParkStep::End(actor) => {
                            let ended = agents::end_park(tx, row.id).await?;
                            if ended {
                                let event = NewEvent::new(types::WORKER_STOPPED, actor.clone())?
                                    .data(stopped_data(&row, None, true))?;
                                buffer.append(tx, &event, now).await?;
                                notify_ended_requester_in_tx(tx, &mut buffer, &row.agent, now)
                                    .await?;
                            }
                            ended
                        }
                    };
                    return Ok((None, ended));
                }
                if !still(&row) {
                    return Ok((None, false));
                }
                if let ParkStep::Goal { goal, control } = &park
                    && goal_controls::latest(tx.conn(), *goal)
                        .await?
                        .is_none_or(|latest| latest.id != *control)
                {
                    return Ok((None, false));
                }
                let working = row.state == WorkerState::Working;
                agents::set_worker_state(tx, row.id, WorkerState::Stopping, now).await?;
                if hold {
                    agents::hold_worker(tx, row.id, now).await?;
                }
                if let ParkStep::Goal { control, .. } = &park {
                    goal_controls::mark_goal_stop(tx, row.id, *control).await?;
                }
                let ended = match &park {
                    ParkStep::Keep | ParkStep::Goal { .. } => false,
                    ParkStep::Park(park) => {
                        park_row(tx, &mut buffer, &row, park, now).await?;
                        false
                    }
                    ParkStep::End(_) => agents::end_park(tx, row.id).await?,
                };
                if ended && let Some(run) = lock(&self.inner.running).get(agent) {
                    run.park_ended.store(true, Ordering::SeqCst);
                    flagged = Some(Arc::clone(&run.park_ended));
                }
                Ok((Some((row, working)), ended))
            })
            .await;
        let (started, park_ended) = match written {
            Ok(written) => written,
            Err(error) => {
                if let Some(flag) = flagged {
                    flag.store(false, Ordering::SeqCst);
                }
                return Err(error);
            }
        };
        self.inner.bus.publish(buffer);
        let Some((row, working)) = started else {
            return Ok(Stop {
                stopped: false,
                park_ended,
            });
        };
        #[cfg(feature = "failpoints")]
        if matches!(park, ParkStep::Goal { .. }) {
            fail::fail_point!("worker_goal_stop_marked");
        }
        let running = lock(&self.inner.running).get(agent).cloned();
        match running {
            Some(run) => self.terminate(&run, working).await,
            None => self.stopped_without_process(&row, park_ended).await?,
        }
        Ok(Stop {
            stopped: true,
            park_ended,
        })
    }

    /// Stops `agent` in a task of its own, as a worker whose work is done, once its turn has settled (see [`Supervisor::until_turn_settled`]).
    ///
    /// A worker that kept working meanwhile is stopped only while it is still done by the rule of [`Supervisor::stop_done_workers`] and no user turn waits in its stdin, since a requested change or a message can have given it work again. An omp reviewer's process, which carries its review pin, instead holds every turn that comes while it finishes (see [`super::omp::FinishingTurns`]) and stops: one whose proposal has its verdict can take no turn, and a version added meanwhile is owed to it after the stop. The review that the stop owes it takes the held turns; without one they are dropped, as a notice to a stopped worker is, and a message they were about is served as any message to a stopped reviewer is. A stop that leaves it running gives them to its process. While the stop waits, the worker's `wait_for_events` returns at once.
    ///
    /// The worker is marked finishing before the task runs, so a handoff that the next event of the bus gives it, such as the conflict of the integration its approval started, sees the stop and waits for it (see [`Supervisor::until_stop_settled`]).
    pub(super) fn spawn_stop(&self, agent: AgentName) {
        self.inner.finishing.send_modify(|set| {
            set.insert(agent.clone());
        });
        let omp = lock(&self.inner.running)
            .get(&agent)
            .filter(|run| run.runtime == Runtime::Omp && run.review.is_some())
            .map(|run| run.generation);
        if let Some(generation) = omp {
            lock(&self.inner.finishing_turns).begin(&agent, generation);
        }
        let supervisor = self.clone();
        tokio::spawn(async move {
            // A worker that answers beyond the limits stops by the rule of its answer, whatever its owed work waits for.
            let held = !supervisor.tells_owed_work(&agent);
            let settled = supervisor.until_turn_settled(&agent).await;
            #[cfg(feature = "failpoints")]
            fail::fail_point!("worker_finishing_settled");
            let stop = match settled {
                Settled::AtOnce => !supervisor.keeps_place_for_own_wait(&agent).await,
                Settled::TurnEnded | Settled::InTurn if held => {
                    supervisor.answered(&agent).await.unwrap_or(false)
                }
                Settled::TurnEnded => supervisor.still_done(&agent, false).await,
                Settled::InTurn => supervisor.still_done(&agent, true).await,
            };
            let stopped = stop && supervisor.stop(&agent).await.unwrap_or_else(|error| {
                tracing::warn!(%agent, code = code_of(&error), "could not stop a finished worker");
                false
            });
            // The hold ends before the finishing mark, so a turn that comes after the hold reaches the process as it would without a stop.
            let held = lock(&supervisor.inner.finishing_turns).end(&agent);
            supervisor.inner.finishing.send_modify(|set| {
                set.remove(&agent);
            });
            let Some(held) = held else { return };
            if stopped {
                supervisor.resume_owed_review_with(&agent, &held).await;
            } else if let Some(run) = lock(&supervisor.inner.running).get(&agent) {
                let _ = run.input.send(Input::Turn(held));
            }
        });
    }

    /// Stops a task worker that fold kept running only for a check run, an ask or a permission question of its own (see [`Supervisor::done_among`]), or for a turn that waited in its stdin when its stop came, once its work is still done by the rule of [`Supervisor::stop_done_workers`]; one that still waits is kept again.
    pub(super) async fn stop_if_done(&self, agent: &AgentName) {
        if self.inner.finishing.borrow().contains(agent)
            || !lock(&self.inner.kept_waiting).contains(agent)
        {
            return;
        }
        let done = async {
            let mut conn = self.inner.store.read().acquire().await?;
            let task_worker = agents::find_worker_process(&mut conn, agent)
                .await?
                .is_some_and(|row| row.role == Role::TaskWorker);
            drop(conn);
            Ok::<_, StoreError>(task_worker && self.done_among(Some(agent)).await?.contains(agent))
        };
        match done.await {
            Ok(true) => self.spawn_stop(agent.clone()),
            Ok(false) => {}
            Err(error) => {
                tracing::warn!(%agent, code = error.log_code(), "could not check whether a task worker is done");
            }
        }
    }

    /// [`Supervisor::stop_if_done`] for every running task worker, after the end of something a task worker may wait on: a check run, an ask or a permission question.
    pub(super) async fn stop_done_task_workers(self) {
        let rows = async {
            let mut conn = self.inner.store.read().acquire().await?;
            agents::list_running_worker_processes(&mut conn).await
        };
        match rows.await {
            Ok(rows) => {
                for row in rows.into_iter().filter(|row| row.role == Role::TaskWorker) {
                    self.stop_if_done(&row.agent).await;
                }
            }
            Err(error) => {
                tracing::warn!(
                    code = error.log_code(),
                    "could not check for finished task workers"
                );
            }
        }
    }

    /// Whether `agent` is a task worker that waits on a check run, an ask or a permission question of its own, so its stop waits for that wait's end (see [`Supervisor::stop_if_done`]). A failed read keeps the place too.
    async fn keeps_place_for_own_wait(&self, agent: &AgentName) -> bool {
        let waits = async {
            let mut conn = self.inner.store.read().acquire().await?;
            let Some(row) = agents::find_worker_process(&mut conn, agent).await? else {
                return Ok(false);
            };
            Ok::<_, StoreError>(!waits_on_own(&mut conn, &[row]).await?.is_empty())
        };
        match waits.await {
            Ok(false) => false,
            Ok(true) => {
                lock(&self.inner.kept_waiting).insert(agent.clone());
                true
            }
            Err(error) => {
                tracing::warn!(%agent, code = error.log_code(), "could not check whether a task worker waits on its own work");
                true
            }
        }
    }

    /// Whether fold waits to stop `agent` as a finished worker, or stops it now.
    pub(super) async fn is_stopping(&self, agent: &AgentName) -> Result<bool, StoreError> {
        if self.inner.finishing.borrow().contains(agent) {
            return Ok(true);
        }
        let mut conn = self.inner.store.read().acquire().await?;
        Ok(agents::find_worker_process(&mut conn, agent)
            .await?
            .is_some_and(|row| row.state == WorkerState::Stopping))
    }

    /// Waits until fold neither waits to stop `agent` as a finished worker nor stops it, at most as long as the wait for its turn and the steps of a stop take; false when that time passed first.
    pub(super) async fn until_stop_settled(&self, agent: &AgentName) -> bool {
        let timeouts = *lock(&self.inner.timeouts);
        let most = DONE_GRACE + timeouts.interrupt + timeouts.sigint + timeouts.sigterm + KILL_WAIT;
        let settled = async {
            loop {
                match self.is_stopping(agent).await {
                    Ok(false) => return true,
                    Ok(true) => tokio::time::sleep(DONE_POLL).await,
                    Err(error) => {
                        tracing::warn!(%agent, code = error.log_code(), "could not read whether a worker stops");
                        return false;
                    }
                }
            }
        };
        tokio::time::timeout(most, settled).await.unwrap_or(false)
    }

    /// Whether `agent` is still a finished worker after the wait for its turn: done by the rule of [`Supervisor::stop_done_workers`], with no user line written to its stdin since the turn it is `in_turn` began, or since its turn ended.
    async fn still_done(&self, agent: &AgentName, in_turn: bool) -> bool {
        let queued = lock(&self.inner.running).get(agent).is_some_and(|run| {
            if in_turn {
                run.turns.joined() > 0
            } else {
                run.turns.is_open()
            }
        });
        if queued {
            // The waiting turn, such as fold's message about a check run's end, may leave the work done: its end looks again.
            lock(&self.inner.kept_waiting).insert(agent.clone());
            return false;
        }
        // An omp reviewer takes no turn while fold finishes it, and its review pin refuses every turn once its proposal has a verdict: it stops, and a version that came meanwhile waits for the owed review after the stop.
        if lock(&self.inner.running)
            .get(agent)
            .is_some_and(|run| run.runtime == Runtime::Omp && run.review.is_some())
        {
            return true;
        }
        match self.done_among(Some(agent)).await {
            Ok(done) => done.contains(agent),
            Err(error) => {
                tracing::warn!(%agent, code = error.code().unwrap_or(codes::INTERNAL_ERROR), "could not check whether a worker is still done");
                false
            }
        }
    }

    /// Waits until a finished worker's turn ends, so the call that finished its work, such as `create_proposal` or `submit_review`, returns its result into the session: an interrupt during the call would end it as a rejected tool use, which the resumed session starts with. After [`DONE_SETTLE`] it also ends once no tool call of the worker is open, and after [`DONE_GRACE`] in any case, for a call that never returns. The limits are read from the project's clock; a row that cannot be read ends the wait. Returns how the wait ended.
    async fn until_turn_settled(&self, agent: &AgentName) -> Settled {
        let started = self.inner.clock.now();
        let settle = started.checked_add(DONE_SETTLE);
        let grace = started.checked_add(DONE_GRACE);
        let mut waited = false;
        loop {
            let working = async {
                let mut conn = self
                    .inner
                    .store
                    .read()
                    .acquire()
                    .await
                    .map_err(StoreError::from)?;
                Ok::<_, StoreError>(
                    agents::find_worker_process(&mut conn, agent)
                        .await?
                        .is_some_and(|row| row.state == WorkerState::Working),
                )
            }
            .await
            .unwrap_or(false);
            if !working {
                return if waited {
                    Settled::TurnEnded
                } else {
                    Settled::AtOnce
                };
            }
            let now = self.inner.clock.now();
            if grace.is_none_or(|grace| now >= grace) {
                return Settled::InTurn;
            }
            let between_calls = self
                .inner
                .streams
                .facts(agent)
                .is_none_or(|facts| facts.open_call.is_none());
            if between_calls && settle.is_none_or(|settle| now >= settle) {
                return Settled::InTurn;
            }
            waited = true;
            tokio::time::sleep(DONE_POLL).await;
        }
    }

    /// Ends a `stopping` row that has no process here. A process that a racing launch started and ended itself may have recorded the stop already, so a row that has left `stopping` is left as it is.
    pub(super) async fn stopped_without_process(
        &self,
        row: &WorkerProcessRow,
        park_ended: bool,
    ) -> Result<(), AgentError> {
        let now = self.inner.clock.now();
        let mut buffer = EventBuffer::new();
        self.inner
            .store
            .write(async |tx| {
                let stopping = agents::find_worker_process(tx.conn(), &row.agent)
                    .await?
                    .is_some_and(|current| {
                        current.id == row.id && current.state == WorkerState::Stopping
                    });
                if !stopping {
                    return Ok(());
                }
                agents::record_exit(tx, row.id, ProcessEnd::Stopped, None, now).await?;
                agents::close_open_questions(tx, row.id, now).await?;
                buffer
                    .append(tx, &stopped_event(row, None, park_ended)?, now)
                    .await?;
                notify_ended_requester_in_tx(tx, &mut buffer, &row.agent, now).await?;
                Ok::<_, AgentError>(())
            })
            .await?;
        self.inner.bus.publish(buffer);
        Ok(())
    }

    /// Waits until a process of `agent` that fold let go of has exited, such as one whose fold MCP server did not connect: its row has ended already, but a new start of the agent must not run beside it in the same row and session. It waits as long as a stop's steps take, then refuses with `worker_exists`, whose hint names `retry`, the tool of the start that waits.
    pub(super) async fn until_let_go_exited(
        &self,
        agent: &AgentName,
        retry: &str,
    ) -> Result<(), AgentError> {
        let exited = lock(&self.inner.running)
            .get(agent)
            .filter(|run| run.detached.load(Ordering::SeqCst))
            .map(|run| run.exited.clone());
        let Some(mut exited) = exited else {
            return Ok(());
        };
        let timeouts = *lock(&self.inner.timeouts);
        let wait = timeouts.interrupt + timeouts.sigint + timeouts.sigterm + KILL_WAIT;
        if matches!(
            tokio::time::timeout(wait, exited.wait_for(|done| *done)).await,
            Ok(Ok(_))
        ) {
            return Ok(());
        }
        Err(FoldError::new(
            codes::WORKER_EXISTS,
            format!("the last process of worker {agent} is still ending"),
        )
        .with_details([("agent", json!(agent.as_str()))])
        .with_hint(format!("call list_workers, then call {retry} again"))
        .into())
    }

    pub(super) async fn terminate(&self, run: &Running, working: bool) {
        let timeouts = *lock(&self.inner.timeouts);
        if working {
            let interrupt = Control::Interrupt(self.request_id());
            let _ = run.input.send(Input::Control(interrupt));
        }
        let _ = run.input.send(Input::Close);
        let mut exited = run.exited.clone();
        for (signal, wait) in [
            (rustix::process::Signal::INT, timeouts.interrupt),
            (rustix::process::Signal::TERM, timeouts.sigint),
            (rustix::process::Signal::KILL, timeouts.sigterm),
        ] {
            if self.wait_exit(&mut exited, wait).await {
                return;
            }
            if run.reaped.load(Ordering::SeqCst) {
                continue;
            }
            signal_group(run, signal);
        }
        // SIGKILL cannot be ignored, so only the reader's last lines and the recorded exit remain; the timeout guards against a pid that was never known.
        let killed = tokio::time::timeout(KILL_WAIT, exited.wait_for(|done| *done)).await;
        if !matches!(killed, Ok(Ok(_))) {
            tracing::warn!("a worker process did not exit after SIGKILL");
        }
    }

    /// Waits until the process has exited or `wait` has passed on the project's clock.
    async fn wait_exit(&self, exited: &mut watch::Receiver<bool>, wait: Duration) -> bool {
        let Some(deadline) = self.inner.clock.now().checked_add(wait) else {
            return *exited.borrow();
        };
        loop {
            if *exited.borrow() {
                return true;
            }
            if self.inner.clock.now() >= deadline {
                return false;
            }
            tokio::select! {
                changed = exited.changed() => {
                    if changed.is_err() {
                        return true;
                    }
                }
                () = tokio::time::sleep(STOP_POLL) => {}
            }
        }
    }

    /// Ends every worker process as the daemon's stop does, with no time limit; see [`Supervisor::detach_all`].
    pub async fn shutdown(&self) {
        self.detach_all(false).await;
    }

    /// [`Supervisor::shutdown`] for the daemon's stop: it lets the stop go after [`crate::shutdown::WORKER_STOPS_LIMIT`], then sends SIGKILL to the process group of every process it found at the start that is not reaped yet, so neither a process nor a command of its tools runs on beside the worker that the next start resumes. The SIGKILL comes from a guard, so it also runs when the stop itself is dropped.
    pub async fn shutdown_within(&self, project: &str) {
        let running: Vec<(AgentName, Running)> = lock(&self.inner.running)
            .iter()
            .map(|(agent, run)| (agent.clone(), run.clone()))
            .collect();
        let _kill = KillLeft { project, running };
        crate::shutdown::within(
            "worker_stops",
            Some(project),
            crate::shutdown::WORKER_STOPS_LIMIT,
            self.detach_all(false),
        )
        .await;
    }

    /// Ends every worker process the way a stop does, all at once, but keeps each row's state, so the next daemon start or the resume of a pause runs the workers that were working or idle again in their own sessions. A pause leaves a worker that is `stopping` to finish its stop.
    pub(in crate::services::agents::workers) async fn detach_all(&self, leave_stopping: bool) {
        self.forget_queued();
        let rows = match self.inner.store.read().acquire().await {
            Ok(mut conn) => agents::list_running_worker_processes(&mut conn)
                .await
                .unwrap_or_default(),
            Err(_) => Vec::new(),
        };
        let state_of = |agent: &AgentName| {
            rows.iter()
                .find(|row| row.agent == *agent)
                .map(|row| row.state)
        };
        let running: Vec<(AgentName, Running)> = lock(&self.inner.running)
            .iter()
            .filter(|(agent, _)| {
                !(leave_stopping && state_of(agent) == Some(WorkerState::Stopping))
            })
            .map(|(agent, run)| (agent.clone(), run.clone()))
            .collect();
        let mut stops = tokio::task::JoinSet::new();
        for (agent, run) in running {
            let working = state_of(&agent) == Some(WorkerState::Working);
            run.detached.store(true, Ordering::SeqCst);
            let supervisor = self.clone();
            stops.spawn(async move { supervisor.terminate(&run, working).await });
        }
        while stops.join_next().await.is_some() {}
    }

    /// The short-lived workers whose work `event` finished: a task worker once no bound task awaits its work (see [`agents::tasks_awaiting_proposal`]), checked when it opens a proposal, sends a new version or reports a task without a proposal and when a bound task is archived; a task worker whose bound task is Done, by an integration or a completion, once it holds no other claim; a reviewer once every bound proposal has a verdict or is closed or integrated and it holds no open batch with a member left, checked on its proposals' verdicts and ends and on a submitted or closed batch. A reviewer that is done but for such a batch is in `held`, with the batch, so fold tells it to send the batch's review or take the members out.
    pub(super) async fn done_workers(
        &self,
        event: &fold_core::Event,
    ) -> Result<DoneWorkers, StoreError> {
        let kind = event.event_type;
        let read = self.inner.store.read();
        let mut done = Vec::new();
        if (kind == types::PROPOSAL_OPENED
            || kind == types::PROPOSAL_VERSION_ADDED
            || kind == types::TASK_ARCHIVED
            || kind == types::TASK_REPORTED)
            && let Some(task) = event.task
        {
            let task_workers = agents::task_workers_of_task(read, task).await?;
            let ids: Vec<i64> = task_workers
                .iter()
                .map(|task_worker| task_worker.id)
                .collect();
            let waiting = agents::tasks_awaiting_proposal(read, &ids).await?;
            done.extend(
                task_workers
                    .into_iter()
                    .filter(|task_worker| waiting.get(&task_worker.id) == Some(&0))
                    .map(|task_worker| task_worker.agent),
            );
        }
        if (kind == types::PROPOSAL_INTEGRATED || kind == types::TASK_COMPLETED)
            && let Some(task) = event.task
        {
            let task_workers = agents::task_workers_of_task(read, task).await?;
            let ids: Vec<i64> = task_workers
                .iter()
                .map(|task_worker| task_worker.id)
                .collect();
            let held = agents::claims_held(read, &ids).await?;
            for task_worker in task_workers {
                if held.get(&task_worker.id) == Some(&0) && !done.contains(&task_worker.agent) {
                    done.push(task_worker.agent);
                }
            }
        }
        let reviewers = if (kind == types::REVIEW_SUBMITTED
            || kind == types::PROPOSAL_CLOSED
            || kind == types::PROPOSAL_INTEGRATED)
            && let Some(proposal) = event.proposal
        {
            agents::reviewers_of_proposal(read, proposal).await?
        } else if kind == types::REVIEW_BATCH_SUBMITTED || kind == types::REVIEW_BATCH_CLOSED {
            // A batch event names its batch, not each member, so every running reviewer is checked.
            let mut conn = read.acquire().await.map_err(StoreError::from)?;
            agents::list_running_worker_processes(&mut conn)
                .await?
                .into_iter()
                .filter(|row| {
                    row.role == fold_core::Role::Reviewer && row.state != WorkerState::Stopping
                })
                .map(|row| agents::BoundWorker {
                    id: row.id,
                    agent: row.agent,
                })
                .collect()
        } else {
            Vec::new()
        };
        let ids: Vec<i64> = reviewers.iter().map(|reviewer| reviewer.id).collect();
        let missing = agents::proposals_without_verdict(read, &ids).await?;
        let batches = if reviewers.is_empty() {
            Vec::new()
        } else {
            let mut conn = read.acquire().await.map_err(StoreError::from)?;
            held_open_batches(&mut conn).await?
        };
        let mut held = Vec::new();
        for reviewer in reviewers {
            if missing.get(&reviewer.id) != Some(&0) || done.contains(&reviewer.agent) {
                continue;
            }
            let own: Vec<HeldBatch> = batches
                .iter()
                .filter(|batch| batch.holder.belongs_to(&reviewer.agent))
                .cloned()
                .collect();
            if own.is_empty() {
                done.push(reviewer.agent);
            } else {
                held.extend(own);
            }
        }
        Ok(DoneWorkers { stop: done, held })
    }

    /// Tells the holder of each batch in `held` why fold keeps it running; see [`Supervisor::done_workers`].
    pub(super) async fn tell_batch_holders(&self, held: &[HeldBatch]) {
        for batch in held {
            let now = self.inner.clock.now();
            if let Err(error) =
                tell_batch_holder(&self.inner.store, &self.inner.bus, batch, now).await
            {
                tracing::warn!(batch = %batch.batch, code = error.log_code(), "could not tell a reviewer about the open batch it holds");
            }
        }
    }

    /// Stops every short-lived worker that has been idle for its role's `idle_minutes` at `now`, except one whose turn waits for the network, a usage limit or a working login, a task worker that a paused goal holds, and except while the project's agents are paused: a resume gives each worker a new idle time. A worker is stopped only while it is still idle since the same moment, so one that took a turn after the rows were read keeps running. A worker that cannot be stopped is logged and the sweep goes on. Returns the agents it stopped.
    pub async fn sweep_idle(
        &self,
        now: fold_core::Timestamp,
    ) -> Result<Vec<AgentName>, AgentError> {
        if self.is_paused().await? {
            return Ok(Vec::new());
        }
        let config = load_config(&self.inner.paths).await?;
        let mut conn = self
            .inner
            .store
            .read()
            .acquire()
            .await
            .map_err(StoreError::from)?;
        let rows = agents::list_running_worker_processes(&mut conn).await?;
        let held = fold_store::tasks::goal_controls::held(&mut conn).await?;
        drop(conn);
        let mut stopped = Vec::new();
        for row in rows {
            let Some(minutes) = config.role(row.role).idle_minutes else {
                continue;
            };
            if row.role == Role::TaskWorker && row.tasks.iter().any(|task| held.contains_key(task))
            {
                continue;
            }
            // A worker whose turn waits is idle only until fold runs that turn again.
            let Some(since) = row
                .idle_since
                .filter(|_| row.state == WorkerState::Idle && row.wait.is_none())
            else {
                continue;
            };
            let due = since
                .checked_add(Duration::from_secs(minutes.saturating_mul(60)))
                .is_some_and(|due| due <= now);
            if !due {
                continue;
            }
            #[cfg(feature = "failpoints")]
            fail::fail_point!("worker_sweep_before_stop");
            let id = row.id;
            let still_idle = |current: &WorkerProcessRow| {
                current.id == id
                    && current.state == WorkerState::Idle
                    && current.idle_since == Some(since)
            };
            match self
                .stop_when(&row.agent, still_idle, false, ParkStep::Keep)
                .await
            {
                Ok(stop) if stop.stopped => stopped.push(row.agent),
                Ok(_) => {}
                Err(error) => {
                    tracing::warn!(agent = %row.agent, code = code_of(&error), "could not stop an idle worker");
                }
            }
        }
        Ok(stopped)
    }

    /// Stops each running short-lived worker whose work is done by the stored state; see [`Supervisor::done_among`].
    pub(super) async fn stop_done_workers(&self) {
        match self.done_among(None).await {
            Ok(done) => {
                for agent in done {
                    self.spawn_stop(agent);
                }
            }
            Err(error) => tracing::warn!(
                code = error.code().unwrap_or(codes::INTERNAL_ERROR),
                "could not check for finished workers"
            ),
        }
    }

    /// The working or idle short-lived workers, of every agent or of `only`, whose work is done by the stored state, as the events of [`Supervisor::done_workers`] decide it. A done task worker that waits on a check run, an ask or a permission question of its own keeps its place: it is left out and remembered, so the end of its turn or of that wait looks again (see [`Supervisor::stop_if_done`]).
    async fn done_among(&self, only: Option<&AgentName>) -> Result<Vec<AgentName>, StoreError> {
        let read = self.inner.store.read();
        let mut conn = read.acquire().await.map_err(StoreError::from)?;
        let rows: Vec<WorkerProcessRow> = agents::list_running_worker_processes(&mut conn)
            .await?
            .into_iter()
            .filter(|row| matches!(row.state, WorkerState::Working | WorkerState::Idle))
            .filter(|row| only.is_none_or(|agent| row.agent == *agent))
            .collect();
        let mut with_done_task = HashSet::new();
        for row in rows
            .iter()
            .filter(|row| row.role == fold_core::Role::TaskWorker)
        {
            for task in &row.tasks {
                let done = fold_store::tasks::fetch(&mut conn, *task)
                    .await?
                    .is_some_and(|task| task.status == fold_core::TaskStatus::Done);
                if done {
                    with_done_task.insert(row.id);
                }
            }
        }
        let waits_on_own = waits_on_own(&mut conn, &rows).await?;
        drop(conn);
        let of_role = |role| -> Vec<i64> {
            rows.iter()
                .filter(|row| row.role == role)
                .map(|row| row.id)
                .collect()
        };
        let task_workers = of_role(fold_core::Role::TaskWorker);
        let waiting = agents::tasks_awaiting_proposal(read, &task_workers).await?;
        let held = agents::claims_held(read, &task_workers).await?;
        let missing =
            agents::proposals_without_verdict(read, &of_role(fold_core::Role::Reviewer)).await?;
        let mut conn = read.acquire().await.map_err(StoreError::from)?;
        let batches = held_open_batches(&mut conn).await?;
        drop(conn);
        let holds_batch =
            |agent: &AgentName| batches.iter().any(|batch| batch.holder.belongs_to(agent));
        let mut kept = Vec::new();
        let looked: Vec<AgentName> = rows.iter().map(|row| row.agent.clone()).collect();
        let done = rows
            .into_iter()
            .filter(|row| {
                let open = match row.role {
                    // As the events decide it: a task worker whose task is Done stops once it holds no claim, and one without a Done task once no bound task awaits its work.
                    fold_core::Role::TaskWorker if with_done_task.contains(&row.id) => {
                        held.get(&row.id)
                    }
                    fold_core::Role::TaskWorker => waiting.get(&row.id),
                    // A reviewer that holds an open batch with a member left is told so by the event that would stop it; here it only keeps running.
                    fold_core::Role::Reviewer if holds_batch(&row.agent) => None,
                    fold_core::Role::Reviewer => missing.get(&row.id),
                    fold_core::Role::AreaLead
                    | fold_core::Role::ReviewLead
                    | fold_core::Role::Main => None,
                };
                if open == Some(&0) && waits_on_own.contains(&row.id) {
                    kept.push(row.agent.clone());
                    return false;
                }
                open == Some(&0)
            })
            .map(|row| row.agent)
            .collect::<Vec<_>>();
        let mut kept_waiting = lock(&self.inner.kept_waiting);
        for agent in looked {
            kept_waiting.remove(&agent);
        }
        kept_waiting.extend(kept);
        drop(kept_waiting);
        Ok(done)
    }
}

/// The row ids of the task workers in `rows` that wait on something of their own: a running check run they started, an open ask to the humans about a bound task, or an open permission question.
async fn waits_on_own(
    conn: &mut fold_store::SqliteConnection,
    rows: &[WorkerProcessRow],
) -> Result<HashSet<i64>, StoreError> {
    let task_workers: Vec<&WorkerProcessRow> = rows
        .iter()
        .filter(|row| row.role == fold_core::Role::TaskWorker)
        .collect();
    if task_workers.is_empty() {
        return Ok(HashSet::new());
    }
    let checking: HashSet<AgentName> = fold_store::reviews::checks::running_runs(&mut *conn)
        .await?
        .into_iter()
        .filter_map(|run| run.worker.map(|worker| worker.agent()))
        .collect();
    let asked = fold_store::messages::tasks_awaiting_human(&mut *conn).await?;
    let questioned: HashSet<AgentName> = agents::open_questions(&mut *conn)
        .await?
        .into_iter()
        .map(|question| question.agent)
        .collect();
    Ok(task_workers
        .into_iter()
        .filter(|row| {
            checking.contains(&row.agent)
                || questioned.contains(&row.agent)
                || row.tasks.iter().any(|task| asked.contains_key(task))
        })
        .map(|row| row.id)
        .collect())
}

/// How the wait of [`Supervisor::until_turn_settled`] ended.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Settled {
    /// The worker was not working when the wait began.
    AtOnce,
    /// The worker's turn ended while fold waited.
    TurnEnded,
    /// A limit passed while the worker's turn still ran.
    InTurn,
}

/// What an event finished: the workers to stop, and the open batches whose holders are done but for them.
#[derive(Debug, Default)]
pub(super) struct DoneWorkers {
    pub stop: Vec<AgentName>,
    pub held: Vec<HeldBatch>,
}

/// Sends `signal` to the process group of `run`, when its pid is known.
fn signal_group(run: &Running, signal: rustix::process::Signal) {
    if let Some(pid) = run
        .pid
        .and_then(|pid| i32::try_from(pid).ok())
        .and_then(rustix::process::Pid::from_raw)
    {
        let _ = rustix::process::kill_process_group(pid, signal);
    }
}

/// The worker processes of a daemon stop, whose groups get SIGKILL when the stop ends or is dropped. A reaped process is skipped, so an ended process's reused pid is never signalled; one that has exited but is not reaped yet still holds its pid.
struct KillLeft<'a> {
    project: &'a str,
    running: Vec<(AgentName, Running)>,
}

impl Drop for KillLeft<'_> {
    fn drop(&mut self) {
        for (agent, run) in &self.running {
            if run.reaped.load(Ordering::SeqCst) || *run.exited.borrow() {
                continue;
            }
            tracing::warn!(project = self.project, %agent, "a worker process did not end in time; fold sent SIGKILL to its process group");
            signal_group(run, rustix::process::Signal::KILL);
        }
    }
}

/// What a stop does with the worker's park.
enum ParkStep<'a> {
    /// Leaves the park as it is, such as fold's stop of a finished worker.
    Keep,
    /// Stops a running task worker for the goal control row `control` of `goal`, a pause or a cancellation, while it is still the goal's latest control, and records the goal stop on the row; leaves an ended row as it is.
    Goal { goal: GoalId, control: i64 },
    /// Parks the worker.
    Park(&'a Park),
    /// Ends the park with its waits, as the given actor: the plain stop of `stop_worker`.
    End(EventActor),
}

/// What [`Supervisor::stop_plain`] did.
#[derive(Debug, Clone, Copy)]
pub(in crate::services::agents::workers) struct Stop {
    /// It stopped a running worker.
    pub stopped: bool,
    /// It ended the worker's park.
    pub park_ended: bool,
}

/// Who parks a worker and what the worker waits for: the parking agent's event actor and agent, its words, and the tasks and the ask whose end fold tells the parking agent of (see [`crate::services::agents::follow_park_waits`]).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Park {
    pub actor: EventActor,
    pub by: AgentName,
    pub wait_for: String,
    /// Distinct tasks, in number order.
    pub tasks: Vec<TaskId>,
    pub ask: Option<MessageId>,
}

/// Refuses a park on a task that does not exist (`task_not_found`) or that is archived without being Done (`task_closed`, as it never becomes Done), and on an ask that does not exist (`message_not_found`) or is not open by the rule of the `open_human_questions` view (`ask_not_open`). A task that is Done already counts as met at once.
async fn check_park_waits(conn: &mut SqliteConnection, park: &Park) -> Result<(), AgentError> {
    for task in &park.tasks {
        let row = tasks::fetch(conn, *task)
            .await?
            .ok_or_else(|| crate::services::tasks::task_missing(*task))?;
        if row.archived_at.is_some() && row.status != TaskStatus::Done {
            return Err(
                FoldError::new(codes::TASK_CLOSED, format!("{task} is archived"))
                    .with_details([("reason", json!("archived")), ("task", json!(task))])
                    .with_hint(
                        "an archived task never becomes Done; leave it out of wait_for_tasks",
                    )
                    .into(),
            );
        }
    }
    if let Some(ask) = park.ask
        && messages::open_asks(conn, AskScope::Message(ask))
            .await?
            .is_empty()
    {
        if messages::find(conn, ask).await?.is_none() {
            return Err(crate::services::messages::message_not_found(ask).into());
        }
        return Err(crate::services::messages::ask_not_open(ask).into());
    }
    Ok(())
}

/// Parks the stopping or ended `row` for `park` and appends `worker.parked`, whose data names the waited tasks and ask when the park has them.
async fn park_row(
    tx: &mut fold_store::WriteTx,
    buffer: &mut EventBuffer,
    row: &WorkerProcessRow,
    park: &Park,
    now: fold_core::Timestamp,
) -> Result<(), AgentError> {
    check_park_waits(tx.conn(), park).await?;
    let by = agents::find_agent(tx.conn(), &park.by)
        .await?
        .ok_or(StoreError::Invalid("the parking agent is not registered"))?;
    agents::park_worker(
        tx,
        row.id,
        by.id,
        &park.wait_for,
        &park.tasks,
        park.ask,
        now,
    )
    .await?;
    // A full lease from the park, so no reader sees the claims lapse before the sweeper renews them while the parker runs.
    let renewal = fold_store::tasks::claims::renew_of_agent(tx, row.agent_id, now).await?;
    crate::services::tasks::append_renewed::<AgentError>(tx, buffer, &renewal, now).await?;
    let mut data = json!({
        "agent": row.agent.as_str(),
        "by": park.by.as_str(),
        "wait_for": park.wait_for,
    });
    if !park.tasks.is_empty() {
        data["wait_for_tasks"] = json!(park.tasks);
    }
    if let Some(ask) = park.ask {
        data["wait_for_ask"] = json!(ask);
    }
    let event = NewEvent::new(types::WORKER_PARKED, park.actor.clone())?.data(data)?;
    buffer.append(tx, &event, now).await?;
    Ok(())
}

/// The `worker.stopped` of `row` as fold appends it; `park_ended` says that a plain stop ended the row's park.
pub(super) fn stopped_event(
    row: &WorkerProcessRow,
    code: Option<i32>,
    park_ended: bool,
) -> Result<NewEvent, fold_core::EventError> {
    NewEvent::new(types::WORKER_STOPPED, EventActor::fold())?
        .data(stopped_data(row, code, park_ended))
}

/// The data of `worker.stopped`; `park_ended` is there, as true, only when the stop ended a park.
fn stopped_data(row: &WorkerProcessRow, code: Option<i32>, park_ended: bool) -> serde_json::Value {
    let mut data = json!({
        "agent": row.agent.as_str(),
        "role": row.role.as_str(),
        "area": row.area.as_ref().map(fold_core::AreaName::as_str),
        "exit_code": code,
        "turns": row.turns,
        "cost_micro_usd": row.cost_micro_usd,
        "cache_read_tokens": row.cache_read_tokens,
        "cache_write_tokens": row.cache_write_tokens,
    });
    if park_ended {
        data["park_ended"] = json!(true);
    }
    data
}
