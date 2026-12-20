use std::fmt::Write as _;
use std::sync::atomic::Ordering;

use fold_core::events::types;
use fold_core::roles::{Role, StartFacts, first_turn};
use fold_core::{AgentName, AreaName, EventActor, FoldError, NewEvent, WorkerState, codes};
use fold_store::agents::{self, ProcessEnd, SessionEnd, WorkerProcessRow};
use fold_store::{StoreError, messages};
use serde_json::json;

use super::message::owed_list;
use super::own_work::OwnWork;
use super::stop::stopped_event;
use super::{Supervisor, knowledge_on, lock, resume, reviewer_batch, turn_area};
use crate::services::agents::workers::limits::{Turn, check_running};
use crate::services::agents::workers::{
    new_session, not_supervised, refuse_while_goal_holds, refuse_while_paused,
};
use crate::services::agents::{AgentError, TURN_SUMMARY_CHARS, Told, assignment_text};
use crate::services::events::EventBuffer;
use crate::services::projects::load_config;
use crate::services::tasks::notify_ended_requester_in_tx;

/// What every worker that a human or the main agent started again in a new session is told first.
const FRESH_START: &str = "A human, the main agent or your lead asked fold to start you again in a new session, so you do not remember your earlier session. You keep your name, your claims and your workers.";

/// What an omp task worker whose context filled is told first, in place of [`FRESH_START`].
const CONTEXT_FULL_START: &str = "Your session's context reached the size at which fold hands it off, so fold started you again in a new session, and you do not remember your earlier session. You keep your name, your claims and your workers.";

/// Why fold starts a worker again in a new session.
#[derive(Clone, Copy, PartialEq, Eq)]
enum FreshCause {
    /// A human, the main agent or the worker's lead asked for it.
    Requested,
    /// An omp task worker's context reached its hand-off point or no longer fits the model. omp compacts nothing, so only a new session goes on with the assignment.
    ContextFull,
}

/// What a task worker is told after [`FRESH_START`], before its assignment summary.
const FRESH_TASK_WORKER: &str = "Your claims, task workspaces and proposals from fold records are below. Send a new version of an open proposal with update_proposal; do not open a second one.";

/// What a reviewer is told after [`FRESH_START`], before its assignment summary.
const FRESH_REVIEWER: &str = "Your proposals from fold records are below; give a verdict only to those that have none from you.";

/// What a lead is told after [`FRESH_START`], before its assignment summary and its latest hand-off note.
const FRESH_LEAD: &str = "Your work from fold records is below; read more with get_task_graph and list_workers when you need it.";

/// What a task worker is told after [`FRESH_START`] when fold could not read its assignment summary.
const LOOK_TASK_WORKER: &str = "Check your claims, your task workspaces and the proposals you already sent before you go on. Send a new version of an open proposal with update_proposal; do not open a second one.";

/// What a reviewer is told after [`FRESH_START`] when fold could not read its assignment summary.
const LOOK_REVIEWER: &str = "Read each of your proposals with get_proposal and give a verdict only to those that have none from you.";

/// What a lead is told after [`FRESH_START`] when fold could not read its assignment summary.
const LOOK_LEAD: &str =
    "Read your area with get_task_graph and your workers with list_workers before you go on.";

/// The tool a caller retries a restart with.
const RESTART_WORKER: &str = "restart_worker";

/// The row changed while fold ended its process, such as by another start.
fn changed(agent: &AgentName) -> AgentError {
    FoldError::new(
        codes::WORKER_EXISTS,
        format!("worker {agent} started again while fold ended its process"),
    )
    .with_details([("agent", json!(agent.as_str()))])
    .with_hint("call list_workers, then call restart_worker again")
    .into()
}

impl Supervisor {
    /// Starts the worker again in a new Claude Code session, for a worker of any role whose session a human or the main agent wants to leave. The steps run on a task of their own, so a caller that goes away never leaves a process ended under a row that still runs, and one new session of an agent is under way at a time, a hand-off refresh included. A paused project refuses with `project_paused`, and a stopped or failed short-lived worker over the worker limits with `worker_limit_reached`, as does a lead's restart of one whose place goes to a resume fold owes first; a person's restart obeys only the limits.
    pub(in crate::services::agents::workers) async fn restart_fresh(
        &self,
        agent: &AgentName,
        by: &EventActor,
        instructions: Option<&str>,
        queued: Option<i64>,
    ) -> Result<WorkerProcessRow, AgentError> {
        let supervisor = self.clone();
        let agent = agent.clone();
        let by = by.clone();
        let instructions = instructions.map(str::to_owned);
        tokio::spawn(async move {
            if !lock(&supervisor.inner.refreshing).insert(agent.clone()) {
                return Err(FoldError::new(
                    codes::WORKER_EXISTS,
                    format!("worker {agent} is starting in a new session already"),
                )
                .with_details([("agent", json!(agent.as_str()))])
                .with_hint("call list_workers")
                .into());
            }
            #[cfg(feature = "failpoints")]
            fail::fail_point!("worker_restart_marked");
            let restarted = supervisor
                .restart_held(
                    &agent,
                    &by,
                    instructions.as_deref(),
                    queued,
                    FreshCause::Requested,
                )
                .await;
            lock(&supervisor.inner.refreshing).remove(&agent);
            restarted
        })
        .await
        .unwrap_or_else(|error| {
            Err(FoldError::new(
                codes::INTERNAL_ERROR,
                format!("the restart of a worker stopped: {error}"),
            )
            .into())
        })
    }

    /// The steps of [`Supervisor::restart_fresh`]. With `queued`, the restart runs the queued restart of that row id: it lets the owed resumes go first whoever queued it, the row ends `started` in the restart's transaction, `worker.refreshed` says `queued` and the starter gets a notice there. A worker with a process here ends it the way a hand-off refresh ends a lead's: its row keeps its state and its place under the limits, so no `worker.stopped` resumes it in its old session and no other start takes its place. A worker without one is stopped first if it runs. Then one transaction with `worker.refreshed` keeps the old session id as a previous session, closes the questions of the old session and gives the row a new session, and Claude Code runs the role's first turn in it, with the work a task worker still owes on its proposals and reports, and the own work since the row's start that those do not name, read inside that transaction (see [`OwnWork`]). The worker keeps its name, its claims, its bound tasks and proposals, and the workers it started. A stop that comes while the process ends wins: the worker ends `stopped` and the restart is refused with `worker_busy`.
    async fn restart_held(
        &self,
        agent: &AgentName,
        by: &EventActor,
        instructions: Option<&str>,
        queued: Option<i64>,
        cause: FreshCause,
    ) -> Result<WorkerProcessRow, AgentError> {
        self.inner
            .store
            .write(async |tx| refuse_while_paused(tx).await)
            .await?;
        let mut conn = self
            .inner
            .store
            .read()
            .acquire()
            .await
            .map_err(StoreError::from)?;
        let row = agents::find_worker_process(&mut conn, agent)
            .await?
            .ok_or_else(|| not_supervised(agent))?;
        drop(conn);
        if row.role == Role::Main
            && let Some(refusal) = self.main_refusal(&load_config(&self.inner.paths).await?)
        {
            return Err(refusal);
        }
        let run = lock(&self.inner.running).get(agent).cloned();
        let kept = match run {
            Some(run) if row.state.is_running() && row.state != WorkerState::Stopping => {
                run.detached.store(true, Ordering::SeqCst);
                self.terminate(&run, row.state == WorkerState::Working)
                    .await;
                true
            }
            _ => {
                if row.state.is_running() {
                    self.stop(agent).await?;
                }
                false
            }
        };
        self.until_let_go_exited(agent, RESTART_WORKER).await?;
        let owed = self.owed_to_unstarted(&row).await?;
        let sent_back = self.send_backs_of_unstarted(&row).await?;
        let told = OwnWork {
            items: owed.iter().map(resume::Found::item).collect(),
            send_backs: sent_back
                .as_ref()
                .map(|(_, tasks)| tasks.clone())
                .unwrap_or_default(),
            ..OwnWork::default()
        };
        // The messages that waited while a stop held a stopped worker; a worker without a stop was started for each of them already.
        let waited = if !kept && row.stop.is_some() {
            messages::owed_to_stopped(self.inner.store.read(), Some(agent)).await?
        } else {
            Vec::new()
        };
        #[cfg(feature = "failpoints")]
        fail::fail_point!("worker_restart_owed_read");
        let config = load_config(&self.inner.paths).await?;
        let limits = config.workers.limits();
        let session = new_session()?;
        let clock = &*self.inner.clock;
        let mut buffer = EventBuffer::new();
        let fresh = self
            .inner
            .store
            .write(async |tx| {
                let now = crate::services::start_ordered_now(tx, clock).await?;
                let current = agents::find_worker_process(tx.conn(), agent)
                    .await?
                    .ok_or_else(|| not_supervised(agent))?;
                if kept {
                    if current.state == WorkerState::Stopping && current.id == row.id {
                        agents::record_exit(tx, current.id, ProcessEnd::Stopped, None, now).await?;
                        agents::close_open_questions(tx, current.id, now).await?;
                        buffer
                            .append(tx, &stopped_event(&current, None, false)?, now)
                            .await?;
                        notify_ended_requester_in_tx(tx, &mut buffer, agent, now).await?;
                        return Ok(None);
                    }
                    if current.id != row.id
                        || current.session_id != row.session_id
                        || !current.state.is_running()
                    {
                        return Err(changed(agent));
                    }
                    refuse_while_paused(tx).await?;
                    refuse_while_goal_holds(tx.conn(), &fold_core::Actor::System, &current).await?;
                } else {
                    if current.state.is_running() {
                        return Err(changed(agent));
                    }
                    refuse_while_paused(tx).await?;
                    refuse_while_goal_holds(tx.conn(), &fold_core::Actor::System, &current).await?;
                    let queue = if by.is_human() && queued.is_none() {
                        Turn::Limits
                    } else {
                        Turn::Owed {
                            agent: Some(agent),
                            tool: RESTART_WORKER,
                        }
                    };
                    check_running(
                        tx.conn(),
                        limits,
                        current.role,
                        current.area_id.zip(current.area.as_ref()),
                        queue,
                    )
                    .await?;
                }
                if let Some(queued) = queued {
                    crate::services::agents::workers::queue::mark_started(
                        tx, queued, current.id, now,
                    )
                    .await?;
                }
                let since =
                    OwnWork::read(tx.conn(), &current, std::slice::from_ref(&current.state))
                        .await?
                        .without(&told);
                agents::close_open_questions(tx, current.id, now).await?;
                let end = match cause {
                    FreshCause::Requested => SessionEnd::Requested,
                    FreshCause::ContextFull => SessionEnd::Handoff,
                };
                agents::record_previous_session(tx, current.id, end, now).await?;
                agents::refresh_session(tx, current.id, &session, now).await?;
                agents::clear_turn_stop(tx, current.id).await?;
                // The first turn tells this work, so its tasks hold the worker as its claims do.
                for task in since.tasks(tx).await? {
                    agents::bind_task(tx, current.id, task).await?;
                }
                let mut data = json!({
                    "agent": agent.as_str(),
                    "role": current.role.as_str(),
                    "area": current.area.as_ref().map(AreaName::as_str),
                    "old_session": current.session_id,
                    "new_session": session,
                    "context_tokens": current.context_tokens,
                    "handoff": false,
                    "requested": cause == FreshCause::Requested,
                });
                if queued.is_some() {
                    data["queued"] = json!(true);
                }
                let event = NewEvent::new(types::WORKER_REFRESHED, by.clone())?.data(data)?;
                buffer.append(tx, &event, now).await?;
                if queued.is_some() {
                    crate::services::agents::workers::queue::tell_started_in_tx(
                        tx,
                        &mut buffer,
                        by,
                        agent,
                        &current.tasks,
                        &current.proposals,
                        now,
                    )
                    .await?;
                }
                let fresh = agents::find_worker_process(tx.conn(), agent)
                    .await?
                    .ok_or(StoreError::Corrupt("worker_processes"))?;
                Ok::<_, AgentError>(Some((fresh, since)))
            })
            .await?;
        self.inner.bus.publish(buffer);
        let Some((fresh, since)) = fresh else {
            return Err(FoldError::new(
                codes::WORKER_BUSY,
                format!("worker {agent} was stopped while fold started it in a new session"),
            )
            .with_details([("agent", json!(agent.as_str()))])
            .with_hint("call list_workers, then call restart_worker again")
            .into());
        };
        // The old session's sockets and answered questions belong to a process that has ended; the new session registers its own.
        self.inner.push.clear(agent);
        lock(&self.inner.replays).remove(agent);
        lock(&self.inner.held_lost).remove(agent);
        // The new session also never read the turn of a lost `--resume` start.
        let since = self.take_resumed_own_work(agent).without(&told).join(since);
        // The row already runs, so a read that fails leaves the rest untold rather than the process unlaunched.
        let more = match self.own_work_turn(agent, &since).await {
            Ok(more) => more,
            Err(error) => {
                tracing::warn!(%agent, code = crate::services::agents::code_of(&error), "could not read the own work a start marks served");
                None
            }
        };
        let said = match &more {
            Some(_) => told.clone().join(since).told(),
            None => told.told(),
        };
        let mut text = self
            .fresh_instructions(
                &fresh,
                &fresh.session_id,
                match cause {
                    FreshCause::Requested => FRESH_START,
                    FreshCause::ContextFull => CONTEXT_FULL_START,
                },
                instructions,
                &said,
            )
            .await?;
        if !owed.is_empty() {
            let _ = write!(text, "\n\n{}", resume::notice_turn(&owed));
        }
        if let Some((part, _)) = sent_back {
            let _ = write!(text, "\n\n{part}");
        }
        if let Some(more) = more {
            let _ = write!(text, "\n\n{more}");
        }
        if !waited.is_empty() {
            let _ = write!(
                text,
                "\n\n{}\n\nRead them with get_inbox and answer them.",
                owed_list(&waited)
            );
        }
        if let Some(line) = self.stopped_messages(&row, &waited, &text).await? {
            let _ = write!(text, "\n\n{line}");
        }
        let turn = self.role_turn(&fresh, &text).await?;
        // The notices held for the stop follow as a turn of their own with their receipts, so the model's answer to it marks their messages read.
        let held = self.take_stop_turns(agent);
        self.launch(&fresh, false, Some(turn)).await?;
        self.send_held(agent, held);
        for owed in &waited {
            self.record_told(agent, owed).await;
        }
        self.tell_owed_since_start(agent).await;
        Ok(fresh)
    }

    /// Starts an omp task worker again in a new session, as a restart does, once its context filled (see [`FreshCause::ContextFull`]). It runs on a task of its own, so the reader of the worker's output that asks for it never waits for the end of its own process, and it does nothing while another new session of the agent is under way.
    pub(super) fn fresh_for_context_soon(&self, agent: &AgentName) {
        if !lock(&self.inner.refreshing).insert(agent.clone()) {
            return;
        }
        let supervisor = self.clone();
        let agent = agent.clone();
        tokio::spawn(async move {
            if let Err(error) = supervisor
                .restart_held(
                    &agent,
                    &EventActor::fold(),
                    None,
                    None,
                    FreshCause::ContextFull,
                )
                .await
            {
                tracing::warn!(%agent, code = crate::services::agents::code_of(&error), "could not start an omp task worker in a new session");
            }
            lock(&supervisor.inner.refreshing).remove(&agent);
        });
    }

    pub(super) async fn role_turn(
        &self,
        fresh: &WorkerProcessRow,
        text: &str,
    ) -> Result<String, AgentError> {
        let (label, coordinator) = turn_area(&self.inner.store, fresh).await?;
        Ok(first_turn(&StartFacts {
            role: fresh.role,
            name: &fresh.agent,
            area: fresh.area.as_ref().zip(label.as_ref()),
            tasks: &fresh.tasks,
            proposals: &fresh.proposals,
            batch: reviewer_batch(&self.inner.store, fresh).await?,
            coordinator: coordinator.as_ref(),
            knowledge: knowledge_on(&self.inner.store).await?,
            instructions: Some(text),
        }))
    }

    /// What the new session `session` is told after its role's start line: that it starts again, the one rule its role needs, the assignment summary from fold records without what the rest of the turn tells in full (`told`), a lead's latest hand-off note, then the instructions of whoever asked for the new session. A session whose turn carries the summary is marked, so its first session-start hook leaves it out.
    pub(super) async fn fresh_instructions(
        &self,
        row: &WorkerProcessRow,
        session: &str,
        reason: &str,
        instructions: Option<&str>,
        told: &Told,
    ) -> Result<String, AgentError> {
        let summary = assignment_text(
            &self.inner.store,
            row,
            self.inner.clock.now(),
            TURN_SUMMARY_CHARS,
            told,
        )
        .await;
        {
            let mut summarized = lock(&self.inner.summarized);
            if summary.is_some() {
                summarized.insert(row.agent.clone(), session.to_owned());
            } else {
                summarized.remove(&row.agent);
            }
        }
        let rule = match (row.role, summary.is_some()) {
            (Role::TaskWorker, true) => FRESH_TASK_WORKER,
            (Role::TaskWorker, false) => LOOK_TASK_WORKER,
            (Role::Reviewer, true) => FRESH_REVIEWER,
            (Role::Reviewer, false) => LOOK_REVIEWER,
            (Role::AreaLead | Role::ReviewLead | Role::Main, true) => FRESH_LEAD,
            (Role::AreaLead | Role::ReviewLead | Role::Main, false) => LOOK_LEAD,
        };
        let mut text = format!("{reason} {rule}");
        if let Some(summary) = summary {
            let _ = write!(text, "\n\n{summary}");
        }
        if row.role.is_long_lived()
            && let Some(note) =
                agents::latest_handoff(self.inner.store.read(), row.agent_id).await?
        {
            let _ = write!(
                text,
                "\n\nYour latest hand-off note:\n\n{}",
                note.body.trim()
            );
        }
        if let Some(extra) = instructions.map(str::trim).filter(|text| !text.is_empty()) {
            let _ = write!(text, "\n\n{extra}");
        }
        Ok(text)
    }
}

impl Supervisor {
    /// Whether the first turn of `session` of `agent` carried its assignment summary and no session-start hook of that session ran yet; the answer is true once.
    pub(crate) fn take_summarized(&self, agent: &AgentName, session: &str) -> bool {
        let mut summarized = lock(&self.inner.summarized);
        if summarized
            .get(agent)
            .is_some_and(|marked| marked == session)
        {
            summarized.remove(agent);
            true
        } else {
            false
        }
    }
}
