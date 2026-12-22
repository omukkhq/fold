use std::sync::atomic::Ordering;

use fold_core::config::Runtime;
use fold_core::events::types;
use fold_core::recovery::TurnStop;
use fold_core::roles::{
    HANDOFF_REQUEST, HandoffAt, RUNTIME_HANDOFF_REQUEST, RefreshFacts, SUMMARY_ITEMS,
    SummaryProposal, SummaryTask, UPGRADE_HANDOFF_REQUEST, handoff_due, handoff_overdue,
    handoff_reask_due, needs_update_note, refresh_turn,
};
use fold_core::{AgentName, AreaName, EventActor, NewEvent, Role, WorkerState};
use fold_store::agents::{self, ProcessEnd, SessionEnd, WorkerProcessRow, moves};
use fold_store::{StoreError, messages};
use serde_json::json;

use super::dormant::IDLE_LEAD_HANDOFF_TOKENS;
use super::launch::hands_off_on_update;
use super::moves::waits_for_note;
use super::stop::stopped_event;
use super::{HeldTurn, Input, Supervisor, lock};
use crate::push::Receipt;
use crate::services::agents::workers::new_session;
use crate::services::agents::{AgentError, TURN_SUMMARY_CHARS, Told, assignment_text};
use crate::services::events::EventBuffer;
use crate::services::projects::load_config;
use crate::services::tasks::notify_ended_requester_in_tx;

/// The last error of an omp worker that fold stops by [`Supervisor::stop_opened_full`].
const OPENED_FULL: &str = "The new session that fold started for this worker's full context began past its hand-off point, so another new session would too. Raise the role's handoff_at or choose a model with a larger context window, then restart the worker in a new session.";

/// Whether an omp task worker's session ends for a new one: its newest turn stopped because its context no longer fits the model, or its context reached the hand-off point `at` in the model's `window`, the window default for a task worker. omp compacts nothing, so a session past that point only fills. A session whose context fold never measured, such as a new one whose first request was already too long, keeps its stop for a person, since a new session would stop the same way.
fn context_full(row: &WorkerProcessRow, window: u64, at: HandoffAt) -> bool {
    if row.stop == Some(TurnStop::ContextExhausted) {
        return row.context_tokens > 0;
    }
    handoff_due(row.context_tokens, window, at)
}

/// The context window of the worker's model among the windows a result reported: the entry of `model`, else the smallest one reported, else 0 for unknown.
fn context_window(windows: &[(String, u64)], model: Option<&str>) -> u64 {
    model
        .and_then(|model| windows.iter().find(|(name, _)| name == model))
        .map(|(_, window)| *window)
        .or_else(|| {
            windows
                .iter()
                .map(|(_, window)| *window)
                .filter(|window| *window > 0)
                .min()
        })
        .unwrap_or(0)
}

impl Supervisor {
    /// After each turn of a long-lived worker: a note of its session starts it fresh; otherwise a context past its role's `handoff_at`, or a lead's session that started under another fold, asks once for a note, and a lead that let [`fold_core::roles::HANDOFF_TURNS`] turns pass since the ask without one starts fresh with the fold summary alone. A worker that fold started to answer a message stops once it has answered, a task worker that fold kept for a wait of its own stops once its work is still done (see [`Supervisor::stop_if_done`]), a reviewer that waits only for a person's answer is parked (see [`Supervisor::park_if_asking`]), and a worker whose process started with another account than the project's continues with the project's.
    ///
    /// `opening` is the context that the first request of the turn read, when the turn is the first of its session that measured one.
    pub(super) async fn after_turn(
        &self,
        agent: &AgentName,
        windows: &[(String, u64)],
        opening: Option<u64>,
    ) {
        lock(&self.inner.windows).extend(
            windows
                .iter()
                .filter(|(_, window)| *window > 0)
                .map(|(model, window)| (model.clone(), *window)),
        );
        if let Err(error) = self.settle_move(agent).await {
            tracing::warn!(%agent, code = crate::services::agents::code_of(&error), "could not settle a worker's move to another runtime");
        }
        match self.check_handoff(agent, windows, opening).await {
            // The worker goes on in its new session, whose start decides the rest.
            Ok(true) => return,
            Ok(false) => {}
            Err(error) => {
                tracing::warn!(%agent, code = crate::services::agents::code_of(&error), "could not check a worker's context size");
            }
        }
        self.stop_if_answered(agent).await;
        self.stop_if_done(agent).await;
        self.park_if_asking(agent).await;
        self.switch_soon(agent);
    }

    /// Returns whether the worker starts in a new session.
    async fn check_handoff(
        &self,
        agent: &AgentName,
        windows: &[(String, u64)],
        opening: Option<u64>,
    ) -> Result<bool, AgentError> {
        let mut conn = self
            .inner
            .store
            .read()
            .acquire()
            .await
            .map_err(StoreError::from)?;
        let Some(row) = agents::find_worker_process(&mut conn, agent).await? else {
            return Ok(false);
        };
        drop(conn);
        // A person's move of a lead or the supervised main goes before every other hand-off: its new session starts on the new runtime.
        if row.role.is_long_lived()
            && row.state.is_running()
            && row.state != WorkerState::Stopping
            && let Some(pending) = self.pending_move(&row).await?
            && waits_for_note(&row, pending.runtime)
        {
            self.advance_move(&row, &pending).await?;
            return Ok(false);
        }
        if row.role == Role::TaskWorker && row.planned_runtime == Runtime::Omp {
            if !row.state.is_running() || row.state == WorkerState::Stopping {
                return Ok(false);
            }
            let (window, at) = self.handoff_point(&row, windows).await?;
            if !context_full(&row, window, at) {
                return Ok(false);
            }
            if opening.is_some_and(|opening| handoff_due(opening, window, at))
                && self.started_by_handoff(row.id).await?
            {
                self.stop_opened_full(&row).await?;
                return Ok(false);
            }
            self.fresh_for_context_soon(agent);
            return Ok(true);
        }
        if !row.role.is_long_lived() || row.state == WorkerState::Stopping {
            return Ok(false);
        }
        // omp compacts nothing, so an omp lead's session past its hand-off point only fills. A turn that no longer fits the model leaves no room for a note, so the lead goes on in a fresh session with the fold summary alone; a fresh session that began past the point stops for a person, since every next one would begin the same way.
        if row.planned_runtime == Runtime::Omp && row.state.is_running() {
            let (window, at) = self.handoff_point(&row, windows).await?;
            if opening.is_some_and(|opening| handoff_due(opening, window, at))
                && self.started_by_handoff(row.id).await?
            {
                self.stop_opened_full(&row).await?;
                return Ok(false);
            }
            if row.stop == Some(TurnStop::ContextExhausted) && row.context_tokens > 0 {
                self.refresh_soon(agent);
                return Ok(false);
            }
        }
        let mut conn = self
            .inner
            .store
            .read()
            .acquire()
            .await
            .map_err(StoreError::from)?;
        if row.role == Role::Main && row.state == WorkerState::Idle {
            let due = lock(&self.inner.cleanup_due).clone();
            if let Some(due) = due {
                due.notify_one();
            }
        }
        if agents::session_handoff(&mut *conn, &row.session_id)
            .await?
            .is_some()
        {
            self.refresh_soon(agent);
            return Ok(false);
        }
        if let Some(asked) = agents::handoff_asked(&mut *conn, row.id).await? {
            if row.role == Role::Main {
                if handoff_reask_due(asked, row.turns) {
                    self.send_turn(agent, HANDOFF_REQUEST);
                }
            } else if handoff_overdue(asked, row.turns) {
                self.refresh_soon(agent);
            }
            return Ok(false);
        }
        drop(conn);
        let Some(request) = self.handoff_request(&row, windows).await? else {
            return Ok(false);
        };
        if self.mark_handoff_asked(&row).await? {
            self.send_turn(agent, request);
        }
        Ok(false)
    }

    /// The model's window and the role's `handoff_at` that set an omp worker's hand-off point: the window of the turn's model, else the one fold last saw for the row's model.
    async fn handoff_point(
        &self,
        row: &WorkerProcessRow,
        windows: &[(String, u64)],
    ) -> Result<(u64, HandoffAt), AgentError> {
        let config = load_config(&self.inner.paths).await?;
        let at = config
            .role(row.role)
            .handoff_at
            .unwrap_or(HandoffAt::Default);
        let mut window = context_window(windows, row.model.as_deref());
        if window == 0 {
            window = row
                .model
                .as_ref()
                .and_then(|model| lock(&self.inner.windows).get(model).copied())
                .unwrap_or(0);
        }
        Ok((window, at))
    }

    /// Whether the row's current session is one that fold started because the context of the one before it filled.
    async fn started_by_handoff(&self, id: i64) -> Result<bool, AgentError> {
        let mut conn = self
            .inner
            .store
            .read()
            .acquire()
            .await
            .map_err(StoreError::from)?;
        let sessions = agents::previous_sessions_of(&mut *conn, &[id]).await?;
        Ok(sessions
            .values()
            .flatten()
            .last()
            .is_some_and(|session| session.reason == SessionEnd::Handoff))
    }

    /// Stops the omp worker of `row` for a person, as a turn whose context no longer fits the model stops, when the session that fold started for a full context was past its hand-off point already as its first turn began: every new session would begin the same way. A stop the turn made itself stays as it is.
    async fn stop_opened_full(&self, row: &WorkerProcessRow) -> Result<(), AgentError> {
        if row.stop == Some(TurnStop::ContextExhausted) {
            return Ok(());
        }
        let now = self.inner.clock.now();
        self.inner
            .store
            .write(async |tx| {
                agents::record_turn_error(
                    tx,
                    row.id,
                    OPENED_FULL,
                    true,
                    Some(TurnStop::ContextExhausted),
                    now,
                )
                .await?;
                Ok::<_, AgentError>(())
            })
            .await?;
        tracing::warn!(agent = %row.agent, "an omp worker's new session began past its hand-off point");
        Ok(())
    }

    /// The request for a hand-off note that the row's session is due, if any: [`HANDOFF_REQUEST`] for a context past its role's `handoff_at`, else [`UPGRADE_HANDOFF_REQUEST`] for an area lead or the review lead whose session read the role, skill and tool text of another fold than the one that runs.
    async fn handoff_request(
        &self,
        row: &WorkerProcessRow,
        windows: &[(String, u64)],
    ) -> Result<Option<&'static str>, AgentError> {
        if self.past_handoff_at(row, windows).await? {
            return Ok(Some(HANDOFF_REQUEST));
        }
        let upgraded = hands_off_on_update(row.role)
            && needs_update_note(
                row.fold_fingerprint.as_deref(),
                self.fingerprint(row.role).as_deref(),
            );
        Ok(upgraded.then_some(UPGRADE_HANDOFF_REQUEST))
    }

    /// Whether the row's context has reached its role's `handoff_at` in the window of its model among `windows`, or is an area lead's context over [`IDLE_LEAD_HANDOFF_TOKENS`] while its area has no open task.
    async fn past_handoff_at(
        &self,
        row: &WorkerProcessRow,
        windows: &[(String, u64)],
    ) -> Result<bool, AgentError> {
        if row.context_tokens > IDLE_LEAD_HANDOFF_TOKENS && self.area_is_empty(row).await? {
            return Ok(true);
        }
        let config = load_config(&self.inner.paths).await?;
        let Some(at) = config.role(row.role).handoff_at else {
            return Ok(false);
        };
        let window = context_window(windows, row.model.as_deref());
        Ok(handoff_due(row.context_tokens, window, at))
    }

    /// Records the first ask for a note of the row's session; returns whether this call asked.
    async fn mark_handoff_asked(&self, row: &WorkerProcessRow) -> Result<bool, AgentError> {
        let now = self.inner.clock.now();
        Ok(self
            .inner
            .store
            .write(async |tx| agents::set_handoff_asked(tx, row.id, row.turns, now).await)
            .await?)
    }

    /// The hand-off request for a `wait_for_events` of a lead that returns, by the rule of the check after each turn: a lead or the review lead whose session wrote no note yet and whose context has reached its role's `handoff_at`, in the window that the last result of its model reported, or whose session started under another fold. A lead can wait inside one turn for hours, so the check at the turn's end alone never asks it. The ask is recorded as that check records it, so the turns it then has to write the note count from it. A lead or the supervised main that a person moved to another runtime gets [`RUNTIME_HANDOFF_REQUEST`] once instead, and its move starts when that turn ends.
    pub(in crate::services::agents) async fn wait_handoff(
        &self,
        agent: &AgentName,
    ) -> Result<Option<&'static str>, AgentError> {
        let mut conn = self
            .inner
            .store
            .read()
            .acquire()
            .await
            .map_err(StoreError::from)?;
        let Some(row) = agents::find_worker_process(&mut conn, agent).await? else {
            return Ok(None);
        };
        let noted = agents::session_handoff(&mut *conn, &row.session_id)
            .await?
            .is_some();
        drop(conn);
        if !row.state.is_running() || noted {
            return Ok(None);
        }
        // A lead or the supervised main that a person moved to another runtime is asked once for the note its new session starts with.
        if self
            .pending_move(&row)
            .await?
            .is_some_and(|pending| waits_for_note(&row, pending.runtime))
        {
            return Ok(self
                .ask_for_move_note(&row)
                .await?
                .then_some(RUNTIME_HANDOFF_REQUEST));
        }
        if !matches!(row.role, Role::AreaLead | Role::ReviewLead) {
            return Ok(None);
        }
        let windows: Vec<(String, u64)> = lock(&self.inner.windows)
            .iter()
            .map(|(model, window)| (model.clone(), *window))
            .collect();
        let Some(request) = self.handoff_request(&row, &windows).await? else {
            return Ok(None);
        };
        self.mark_handoff_asked(&row).await?;
        Ok(Some(request))
    }

    /// Sends `text` as the next user turn of the agent's running process, if it has one.
    pub(super) fn send_turn(&self, agent: &AgentName, text: &str) {
        let input = lock(&self.inner.running)
            .get(agent)
            .map(|run| run.input.clone());
        if let Some(input) = input {
            let _ = input.send(Input::Turn(text.to_owned()));
        }
    }

    /// Sends the turns of `held` as one user turn of the agent's running process, with one receipt for their notices, and nothing when `held` is empty. Without a running process the receipt ends untaken, so its messages become owed again.
    pub(super) fn send_held(&self, agent: &AgentName, held: Vec<HeldTurn>) {
        if held.is_empty() {
            return;
        }
        let (texts, receipts): (Vec<String>, Vec<Option<Receipt>>) = held.into_iter().unzip();
        let text = texts.join("\n\n");
        let turn = Input::Notice(text, Receipt::join(receipts.into_iter().flatten()));
        let input = lock(&self.inner.running)
            .get(agent)
            .map(|run| run.input.clone());
        if let Some(input) = input {
            let _ = input.send(turn);
        }
    }

    /// Ends `receipts`, whose turns no model answered: their messages become undelivered again. Once one did, the messages owed to stopped workers are served, as the end of a worker serves them, so a stop that was recorded first still starts the worker for them or sends them on.
    pub(super) async fn drop_receipts(&self, receipts: impl IntoIterator<Item = Receipt>) {
        let mut undone = false;
        for receipt in receipts {
            undone |= receipt.dropped().await;
        }
        if undone {
            self.serve_owed_messages_soon();
        }
    }

    /// [`Supervisor::resume_owed_messages`] on a task of its own. A plain function, so the reader of a worker's output, which the serving can start, can ask for it.
    fn serve_owed_messages_soon(&self) {
        tokio::spawn(self.clone().resume_owed_messages());
    }

    /// Starts the lead again in a new session on a task of its own, once at a time per lead. The task never runs inside the reader of the lead's output, because the refresh waits for that reader to see the process exit.
    pub(in crate::services::agents::workers) fn refresh_soon(&self, agent: &AgentName) {
        if !lock(&self.inner.refreshing).insert(agent.clone()) {
            return;
        }
        let supervisor = self.clone();
        let agent = agent.clone();
        tokio::spawn(async move {
            if let Err(error) = supervisor.refresh(&agent).await {
                tracing::warn!(%agent, code = crate::services::agents::code_of(&error), "could not give a worker a fresh context");
            }
            lock(&supervisor.inner.refreshing).remove(&agent);
        });
    }

    /// Ends the lead's process without changing its row, then, in one transaction with `worker.refreshed`, gives the row a new session, and runs Claude Code in that session with a first turn that holds the old session's note, if any, and the fold summary. A person's pending move of the old session (see [`Supervisor::request_move`]) gives the new session its runtime and model in the same transaction, ends the old one as `runtime_changed`, and adds the work that waits for the lead to the first turn. A lead that was stopped meanwhile ends `stopped` instead.
    async fn refresh(&self, agent: &AgentName) -> Result<(), AgentError> {
        let mut conn = self
            .inner
            .store
            .read()
            .acquire()
            .await
            .map_err(StoreError::from)?;
        let Some(row) = agents::find_worker_process(&mut conn, agent).await? else {
            return Ok(());
        };
        drop(conn);
        if !row.role.is_long_lived() || !row.state.is_running() {
            return Ok(());
        }
        let run = lock(&self.inner.running).get(agent).cloned();
        if let Some(run) = run {
            run.detached.store(true, Ordering::SeqCst);
            self.terminate(&run, row.state == WorkerState::Working)
                .await;
        }
        let session = new_session()?;
        let clock = &*self.inner.clock;
        let mut buffer = EventBuffer::new();
        let refreshed = self
            .inner
            .store
            .write(async |tx| {
                let now = crate::services::start_ordered_now(tx, clock).await?;
                let Some(current) = agents::find_worker_process(tx.conn(), agent).await? else {
                    return Ok::<_, AgentError>(None);
                };
                // A pause keeps the row as it is, and its resume runs the lead again in the session it had.
                if current.id != row.id
                    || current.session_id != row.session_id
                    || !current.state.is_running()
                    || agents::pause_state(tx.conn()).await?.is_paused()
                {
                    return Ok(None);
                }
                if current.state == WorkerState::Stopping {
                    agents::record_exit(tx, current.id, ProcessEnd::Stopped, None, now).await?;
                    buffer
                        .append(tx, &stopped_event(&current, None, false)?, now)
                        .await?;
                    notify_ended_requester_in_tx(tx, &mut buffer, agent, now).await?;
                    return Ok(None);
                }
                let note = agents::session_handoff(tx.conn(), &current.session_id)
                    .await?
                    .map(|note| note.body);
                // A person's pending move of this session starts the new session on the new runtime.
                let moving = moves::find(tx.conn(), current.id)
                    .await?
                    .filter(|found| found.is_pending() && found.session_id == current.session_id);
                if let Some(found) = &moving {
                    moves::apply(tx, current.id, found.runtime, found.model.as_deref(), now)
                        .await?;
                }
                let (end, reason) = if moving
                    .as_ref()
                    .is_some_and(|found| found.runtime != current.planned_runtime)
                {
                    (SessionEnd::RuntimeChanged, Some("runtime_changed"))
                } else {
                    (SessionEnd::Handoff, None::<&str>)
                };
                agents::record_previous_session(tx, current.id, end, now).await?;
                agents::refresh_session(tx, current.id, &session, now).await?;
                let mut data = json!({
                    "agent": agent.as_str(),
                    "role": current.role.as_str(),
                    "area": current.area.as_ref().map(AreaName::as_str),
                    "old_session": current.session_id,
                    "new_session": session,
                    "context_tokens": current.context_tokens,
                    "handoff": note.is_some(),
                });
                if let Some(reason) = reason {
                    data["reason"] = json!(reason);
                }
                let event =
                    NewEvent::new(types::WORKER_REFRESHED, EventActor::fold())?.data(data)?;
                buffer.append(tx, &event, now).await?;
                let fresh = agents::find_worker_process(tx.conn(), agent)
                    .await?
                    .ok_or(StoreError::Corrupt("worker_processes"))?;
                Ok(Some((fresh, note, moving.is_some())))
            })
            .await?;
        self.inner.bus.publish(buffer);
        let Some((fresh, note, moved)) = refreshed else {
            return Ok(());
        };
        let mut turn = self.refresh_turn(&fresh, note.as_deref()).await?;
        // The new runtime's session starts with the work that waits for the lead, as a daemon start's resume tells it.
        if moved {
            let kept = std::collections::BTreeSet::from([agent.clone()]);
            turn = self
                .with_catch_up(&fresh, Some(turn.clone()), &kept)
                .await
                .unwrap_or(turn);
        }
        self.launch(&fresh, false, Some(turn)).await?;
        Ok(())
    }

    /// The first turn of the fresh session: the lead's assignment summary, the note, and the open proposals of the lead's area (every one for the review lead) with its unread count; the open tasks too when fold could not read the summary.
    async fn refresh_turn(
        &self,
        row: &WorkerProcessRow,
        note: Option<&str>,
    ) -> Result<String, AgentError> {
        let summary = assignment_text(
            &self.inner.store,
            row,
            self.inner.clock.now(),
            TURN_SUMMARY_CHARS,
            &Told::default(),
        )
        .await;
        let mut conn = self
            .inner
            .store
            .read()
            .acquire()
            .await
            .map_err(StoreError::from)?;
        let area = match &row.area {
            Some(area) => agents::find_area(&mut *conn, area).await?,
            None => None,
        };
        let label_id = area.as_ref().map(|area| area.label_id);
        let limit = SUMMARY_ITEMS as u64;
        let (tasks, task_count) = agents::open_area_tasks(&mut conn, label_id, limit).await?;
        let (proposals, proposal_count) =
            agents::open_area_proposals(&mut conn, label_id, limit).await?;
        let unread = messages::unread_count(&mut *conn, row.agent_id).await?;
        let tasks: Vec<SummaryTask> = tasks
            .into_iter()
            .map(|task| SummaryTask {
                id: task.id,
                status: task.status,
                title: task.title,
            })
            .collect();
        let proposals: Vec<SummaryProposal> = proposals
            .into_iter()
            .map(|proposal| SummaryProposal {
                id: proposal.id,
                task: proposal.task,
                title: proposal.title,
            })
            .collect();
        Ok(refresh_turn(&RefreshFacts {
            role: row.role,
            name: &row.agent,
            area: area.as_ref().map(|area| (&area.name, &area.label)),
            summary: summary.as_deref(),
            note,
            tasks: &tasks,
            task_count,
            proposals: &proposals,
            proposal_count,
            unread,
        }))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::services::agents::claude::ClaudeMessage;
    use fold_core::roles::HandoffAt;

    #[test]
    fn the_window_is_the_one_of_the_workers_model() {
        let windows = vec![
            ("claude-haiku-5-5".to_owned(), 200_000),
            ("claude-opus-5-5".to_owned(), 1_000_000),
        ];
        assert_eq!(context_window(&windows, Some("claude-opus-5-5")), 1_000_000);
        assert_eq!(context_window(&windows, Some("sonnet")), 200_000);
        assert_eq!(context_window(&windows, None), 200_000);
        assert_eq!(context_window(&[], Some("claude-opus-5-5")), 0);
        assert_eq!(context_window(&[("x".to_owned(), 0)], None), 0);
    }

    #[test]
    fn an_unknown_model_hands_off_at_the_default_of_the_smallest_window() {
        let windows = vec![
            ("claude-haiku-5-5".to_owned(), 200_000),
            ("claude-opus-5-5".to_owned(), 1_000_000),
        ];
        let unknown = context_window(&windows, None);
        assert!(!handoff_due(169_999, unknown, HandoffAt::Default));
        assert!(handoff_due(170_000, unknown, HandoffAt::Default));
        let opus = context_window(&windows, Some("claude-opus-5-5"));
        assert!(!handoff_due(599_999, opus, HandoffAt::Default));
        assert!(handoff_due(600_000, opus, HandoffAt::Default));
    }

    #[test]
    fn a_result_reports_the_window_of_each_model() {
        let path = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("tests/fixtures/claude/result.jsonl");
        let text = std::fs::read_to_string(path).unwrap();
        let result = text
            .lines()
            .filter_map(|line| match ClaudeMessage::parse(line).unwrap() {
                ClaudeMessage::Result(result) => Some(result),
                _ => None,
            })
            .next()
            .unwrap();
        assert_eq!(
            result.model_usage["claude-haiku-5-5"].context_window,
            1_000_000
        );
        let interrupted = ClaudeMessage::parse(
            r#"{"type":"result","subtype":"error_during_execution","is_error":true,"session_id":"s"}"#,
        )
        .unwrap();
        assert!(
            matches!(interrupted, ClaudeMessage::Result(result) if result.model_usage.is_empty())
        );
        assert!(!new_session().unwrap().is_empty());
    }
}
