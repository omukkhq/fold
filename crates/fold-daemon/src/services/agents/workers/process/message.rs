use std::collections::BTreeSet;
use std::fmt::Write as _;
use std::sync::atomic::Ordering;

use fold_core::config::Runtime;
use fold_core::events::types;
use fold_core::roles::{BoundTask, MessageStart, MessageStartFacts, check_limits, message_start};
use fold_core::{AgentName, Event, LiveEvent, Role, Sender, WorkerState, codes};
use fold_store::agents::{self, WorkerProcessRow};
use fold_store::messages::{self, OwedMessage};
use fold_store::reviews;
use fold_store::tasks;
use fold_store::{StoreError, WriteTx};
use serde_json::json;

use super::own_work::ENDED;
use super::resume::{Resumed, SessionStart};
use super::{Input, Supervisor, lock};
use crate::services::agents::AgentError;
use crate::services::agents::workers::{
    SESSION_LOST, code_of, is_limit_refusal, is_paused_refusal, session_lost,
};
use crate::services::events::EventBuffer;
use crate::services::messages::{
    forward_in_tx, record_pushed, undelivered_needing_turn, unshown_without_owed_work,
};
use crate::services::projects::load_config;

impl Supervisor {
    /// Starts each stopped or failed worker again that has a message to answer; see [`Supervisor::answer_messages`]. A paused project leaves the messages owed, and the resume of the pause serves them.
    pub(super) async fn resume_owed_messages(self) {
        let owed = match messages::owed_to_stopped(self.inner.store.read(), None).await {
            Ok(owed) => owed,
            Err(error) => {
                tracing::warn!(
                    code = error.log_code(),
                    "could not read the messages owed by stopped workers"
                );
                return;
            }
        };
        let agents: BTreeSet<AgentName> = owed.into_iter().map(|owed| owed.agent).collect();
        for agent in agents {
            if let Err(error) = self.answer_messages(&agent).await {
                tracing::warn!(%agent, code = code_of(&error), "could not start a worker to answer a message");
            }
        }
    }

    /// Resumes the worker of `agent` in its own session for one turn that names the messages it owes. A parked worker starts only for a message from the agent that parked it or from a person, or for the review lead's message to a reviewer that fold's notice of an unanswered ask told it may ask (see [`Supervisor::review_lead_go`]); the turn then names every message it owes. Whether the worker starts, waits or sends the messages on is [`message_start`]'s decision. A worker whose own resume is owed, such as requested changes to a task worker or a new version to a reviewer, waits for that resume, which moves its start, and answers once it stops again: a start for a message first would move the start too and leave the owed work untold. A task worker that is not coding starts beyond full worker limits and stops again once it has answered. A worker whose newest turn stopped at a spend limit or a full context does not start, because the same session would stop again: its messages wait for a restart, which tells them (see [`Supervisor::holds_for_stop`]). When the worker cannot start, because a worker limit refuses it or the owed resume, because its session is gone or because its process ends before it runs, every message goes on to a lead; see [`forward_in_tx`]. The one exception is the review lead's go to a reviewer that parked itself: a worker limit leaves it owed, and the stop or the raised limit that frees a place starts the reviewer with it.
    async fn answer_messages(&self, agent: &AgentName) -> Result<(), AgentError> {
        if !self.start_ticket().await {
            return Ok(());
        }
        if !lock(&self.inner.message_starts).insert(agent.clone()) {
            return Ok(());
        }
        let served = self.answer_messages_once(agent).await;
        lock(&self.inner.message_starts).remove(agent);
        served
    }

    async fn answer_messages_once(&self, agent: &AgentName) -> Result<(), AgentError> {
        // The row and the messages are read under the lock, so another start of the same worker finds it running and the messages it served told.
        let resuming = self.inner.resuming.lock().await;
        let read = self.inner.store.read();
        let mut conn = read.acquire().await.map_err(StoreError::from)?;
        let Some(row) = agents::find_worker_process(&mut conn, agent).await? else {
            return Ok(());
        };
        drop(conn);
        if !ENDED.contains(&row.state) {
            return Ok(());
        }
        // The supervised main has no lead to take its messages; its own start tells them with the other work that waits, and a human's stop holds them for the session a human starts.
        if row.role == Role::Main {
            drop(resuming);
            return self.ensure_main(None).await;
        }
        let owed = messages::owed_to_stopped(read, Some(agent)).await?;
        if owed.is_empty() {
            return Ok(());
        }
        // The same session would stop again at once; the messages wait for a person's restart, which tells them.
        if row.stop.is_some() {
            return Ok(());
        }
        // The review lead's go to a reviewer that parked itself waits for a place, as fold's notice of an unanswered ask does, and is never sent on: the review lead would only get its own go back.
        let mut lead_go = false;
        if let Some(park) = &row.park
            && !owed.iter().any(|owed| is_go(&owed.sender, &park.by))
        {
            if !self.review_lead_go(&row, &owed).await? {
                return Ok(());
            }
            lead_go = true;
        }
        if session_lost(&row) {
            drop(resuming);
            return self.forward(&row, &owed, false).await;
        }
        if self.owes_own_resume(&row).await? {
            drop(resuming);
            return self.after_own_resume(&row, &owed, lead_go).await;
        }
        // An omp reviewer runs only on its review pin, which its launch reads too: without one, such as after its verdict or once its proposal integrated, no turn of its can answer, so the messages go on to a lead without a start that would only stop or fail it.
        if row.planned_runtime == Runtime::Omp
            && row.role == Role::Reviewer
            && self.pin(&row).await.is_err()
        {
            drop(resuming);
            return self.forward(&row, &owed, false).await;
        }
        #[cfg(feature = "failpoints")]
        fail::fail_point!("worker_answer_owed_work_read");
        let turn = message_turn(&owed);
        lock(&self.inner.answering).insert(agent.clone());
        let mut started = self.resume_to_answer(agent, turn.clone(), false).await;
        // The refusal of the start inside its transaction is the limits' answer, the owed-first check included.
        if let Err(error) = &started
            && is_limit_refusal(error)
        {
            match self.message_start(&row, false, true).await {
                Ok(MessageStart::Start {
                    beyond_limits: true,
                }) => {
                    self.inner.push.hold_owed_work(agent);
                    #[cfg(feature = "failpoints")]
                    fail::fail_point!("worker_answer_beyond_limits_decided");
                    started = self
                        .resume_to_answer(agent, answer_only_turn(&owed), true)
                        .await;
                }
                Ok(_) => {}
                Err(error) => {
                    self.forget_answering(agent);
                    return Err(error);
                }
            }
        }
        let watch = match started {
            Ok(Resumed::Started(watch)) => watch,
            // Own work became owed after the read above; the start found it on the writer and left it owed.
            Ok(Resumed::Owed) => {
                self.forget_answering(agent);
                drop(resuming);
                return self.after_own_resume(&row, &owed, lead_go).await;
            }
            Err(error) => {
                self.forget_answering(agent);
                return match error {
                    // The messages stay owed, and the resume of the pause serves them.
                    error if is_paused_refusal(&error) => Ok(()),
                    // A start outside this path came first; the worker takes this turn as its next one. A process that fold let go of takes no turn, so the messages stay owed.
                    AgentError::Fold(error) if error.code() == codes::WORKER_EXISTS => {
                        let input = lock(&self.inner.running)
                            .get(agent)
                            .filter(|run| !run.detached.load(Ordering::SeqCst))
                            .map(|run| run.input.clone());
                        if let Some(input) = input
                            && input.send(Input::Turn(turn)).is_ok()
                        {
                            drop(resuming);
                            for owed in &owed {
                                self.record_told(agent, owed).await;
                            }
                        }
                        Ok(())
                    }
                    // The go stays owed: the stop or the raised limit that frees a place serves it.
                    AgentError::Fold(error)
                        if error.code() == codes::WORKER_LIMIT_REACHED && lead_go =>
                    {
                        Ok(())
                    }
                    AgentError::Fold(error) if error.code() == codes::WORKER_LIMIT_REACHED => {
                        drop(resuming);
                        self.forward(&row, &owed, false).await
                    }
                    error => Err(error),
                };
            }
        };
        drop(resuming);
        let outcome = match watch {
            Some(watch) => watch.outcome().await,
            None => SessionStart::Ended,
        };
        match outcome {
            SessionStart::Went => {
                for owed in &owed {
                    self.record_told(agent, owed).await;
                }
                Ok(())
            }
            // A new session would not know the work the sender asks about.
            SessionStart::Lost => {
                self.forget_answering(agent);
                self.forward(&row, &owed, true).await
            }
            // A pause that ended the process leaves the messages owed for its resume.
            SessionStart::Ended => {
                self.forget_answering(agent);
                if self.is_paused().await? {
                    return Ok(());
                }
                self.forward(&row, &owed, false).await
            }
        }
    }

    /// The messages `owed` of the worker of `row`, whose own resume is owed: they wait for that resume, which tells them once the worker stops again, unless [`message_start`] sends them on. With `lead_go`, the review lead's go to a reviewer that parked itself, they are never sent on. The owed resumes are served now, as far as the limits let them start.
    async fn after_own_resume(
        &self,
        row: &WorkerProcessRow,
        owed: &[OwedMessage],
        lead_go: bool,
    ) -> Result<(), AgentError> {
        let limits_refuse = self.limits_refuse(row).await?;
        if !lead_go && self.message_start(row, true, limits_refuse).await? == MessageStart::Forward
        {
            return self.forward(row, owed, false).await;
        }
        tokio::spawn(self.clone().resume_pending());
        tokio::spawn(self.clone().resume_owed_send_backs());
        tokio::spawn(self.clone().resume_owed_gate_runs());
        tokio::spawn(self.clone().resume_owed_reviewers(None));
        Ok(())
    }

    /// Whether the park of `row` keeps it stopped: another agent parked it, and no go of that agent or of a person waits for it. The requested changes, check runs, send-backs, versions and conflicts that would resume it stay owed, so the start of the go serves them. A reviewer that parked itself to wait for a person keeps these resumes.
    pub(super) async fn held_by_park(&self, row: &WorkerProcessRow) -> Result<bool, AgentError> {
        let Some(park) = row.park.as_ref().filter(|park| park.by != row.agent) else {
            return Ok(false);
        };
        let owed = messages::owed_to_stopped(self.inner.store.read(), Some(&row.agent)).await?;
        Ok(!owed.iter().any(|owed| is_go(&owed.sender, &park.by)))
    }

    /// [`message_start`] for the worker of `row`, with the states of its bound tasks read now. A bound task that no longer exists needs no code.
    async fn message_start(
        &self,
        row: &WorkerProcessRow,
        owed_resume: bool,
        limits_refuse: bool,
    ) -> Result<MessageStart, AgentError> {
        let read = self.inner.store.read();
        let mut bound = Vec::with_capacity(row.tasks.len());
        for task in &row.tasks {
            let Some(found) = tasks::get_by_number(read, *task).await? else {
                continue;
            };
            bound.push(BoundTask {
                status: found.status,
                open_proposal: reviews::open_for_task(read, *task).await?.is_some(),
                archived: found.archived_at.is_some(),
            });
        }
        Ok(message_start(&MessageStartFacts {
            role: row.role,
            tasks: &bound,
            owed_resume,
            limits_refuse,
        }))
    }

    /// Whether the worker limits refuse a start of the worker of `row` now.
    async fn limits_refuse(&self, row: &WorkerProcessRow) -> Result<bool, AgentError> {
        let limits = load_config(&self.inner.paths).await?.workers.limits();
        let (running, in_area) =
            agents::running_counts(self.inner.store.read(), row.role, row.area_id).await?;
        Ok(check_limits(
            limits,
            row.role,
            running,
            row.area_id
                .and(row.area.as_ref())
                .map(|area| (area, in_area)),
        )
        .is_err())
    }

    /// A session got its turn about `owed`: the delivery line shows the message waiting for the worker, as for a running worker, until the worker reads its inbox.
    pub(super) async fn record_told(&self, agent: &AgentName, owed: &OwedMessage) {
        let now = self.inner.clock.now();
        match record_pushed(&self.inner.store, agent, &[owed.message], &[], &[], now).await {
            Ok(first) if first.is_empty() => {}
            Ok(_) => {
                let event = LiveEvent::new(
                    types::MESSAGE_PUSHED,
                    None,
                    json!({
                        "message": owed.message.to_string(),
                        "thread": owed.thread.to_string(),
                        "agent": agent.as_str(),
                    }),
                );
                match event {
                    Ok(event) => self.inner.bus.publish_live(event),
                    Err(error) => {
                        tracing::error!(%agent, %error, "could not build message.pushed");
                    }
                }
            }
            Err(error) => {
                tracing::warn!(%agent, code = error.log_code(), "could not record the turn that told a worker of a message");
            }
        }
    }

    /// Sends each of `owed` on to the lead of the worker of `row`; with `lost`, also records that the worker's session is gone.
    async fn forward(
        &self,
        row: &WorkerProcessRow,
        owed: &[OwedMessage],
        lost: bool,
    ) -> Result<(), AgentError> {
        let now = self.inner.clock.now();
        let mut buffer = EventBuffer::new();
        self.inner
            .store
            .write(async |tx| {
                if lost {
                    agents::mark_session_lost(tx, row.id, SESSION_LOST).await?;
                }
                for owed in owed {
                    if still_owed(tx, owed).await? {
                        forward_in_tx(tx, &mut buffer, owed, row, now).await?;
                    }
                }
                Ok::<_, AgentError>(())
            })
            .await?;
        self.inner.bus.publish(buffer);
        if lost {
            // A reviewer that held a conflict fold gave it no longer can take it: the review lead is told.
            tokio::spawn(self.clone().give_owed_conflicts_to_ended());
        }
        Ok(())
    }

    /// Stops a worker that fold started to answer a message once it is idle, has read every message sent to it and nothing bound to it waits for its work; a worker that fold started beyond the worker limits stops even when owed work waits, so the owed resume takes its turn among the others. It is checked when a turn ends and when the worker sends or acknowledges a message. Work for the supervised main can arrive while it answers, as a notice to its process, so fold's stop of the main is followed by a catch-up (see [`Supervisor::catch_up_after_stop`]).
    pub(super) async fn stop_if_answered(&self, agent: &AgentName) {
        if !lock(&self.inner.answering).contains(agent)
            || self.inner.finishing.borrow().contains(agent)
        {
            return;
        }
        match self.answered(agent).await {
            // The hold of owed work stays until the process ends, so nothing reaches the worker while it stops. A held worker also stays answering: when a new turn makes the stop give up, the end of that turn checks again.
            Ok(true) => {
                #[cfg(feature = "failpoints")]
                fail::fail_point!("worker_answered_before_stop");
                if self.tells_owed_work(agent) {
                    lock(&self.inner.answering).remove(agent);
                }
                self.spawn_stop(agent.clone());
            }
            Ok(false) => {}
            Err(error) => {
                tracing::warn!(%agent, code = error.log_code(), "could not check whether a worker answered its messages");
            }
        }
    }

    /// Whether the worker of `agent` is idle without a turn that waits, has read its inbox, has no user turn waiting in its stdin, and has no bound task that waits for its proposal or report and no bound proposal that waits for its verdict. A notice that carried a new message marks it delivered when it is queued on stdin, so the waiting turn is what holds the stop until the worker has seen the message. A worker whose owed work fold holds because it started beyond the worker limits (see [`crate::push::PushTargets::hold_owed_work`]) has answered once it has read every message but fold's notes of that work, whatever its bound work waits for: the owed resume after its stop tells that work.
    pub(super) async fn answered(&self, agent: &AgentName) -> Result<bool, StoreError> {
        let queued = lock(&self.inner.running)
            .get(agent)
            .is_some_and(|run| run.turns.is_open());
        if queued {
            return Ok(false);
        }
        let read = self.inner.store.read();
        let mut conn = read.acquire().await.map_err(StoreError::from)?;
        let Some(row) = agents::find_worker_process(&mut conn, agent).await? else {
            return Ok(false);
        };
        drop(conn);
        // A worker whose turn waits for the network, a usage limit or a working login owes that turn, so it has not answered.
        if row.state != WorkerState::Idle || row.wait.is_some() {
            return Ok(false);
        }
        if self.inner.push.holds_owed_work(agent) {
            return Ok(unshown_without_owed_work(&self.inner.store, agent).await? == 0);
        }
        if undelivered_needing_turn(&self.inner.store, agent).await? > 0 {
            return Ok(false);
        }
        let waiting = match row.role {
            Role::TaskWorker => agents::tasks_awaiting_proposal(read, &[row.id]).await?,
            Role::Reviewer => agents::proposals_without_verdict(read, &[row.id]).await?,
            Role::Main => {
                return Ok(messages::next_main_message(read, agent, None)
                    .await?
                    .is_none());
            }
            Role::AreaLead | Role::ReviewLead => return Ok(true),
        };
        Ok(waiting.get(&row.id) == Some(&0))
    }

    /// Forgets that the agent's process was started to answer a message, and ends the hold of its owed work, once the process ends or its start fails.
    pub(super) fn forget_answering(&self, agent: &AgentName) {
        lock(&self.inner.answering).remove(agent);
        self.inner.push.release_owed_work(agent);
    }

    /// Whether fold may tell the running process of `agent` of owed work as a turn on its stdin: not while the process answers beyond the worker limits, whose owed work waits for the resume after its stop.
    pub(super) fn tells_owed_work(&self, agent: &AgentName) -> bool {
        !self.inner.push.holds_owed_work(agent)
    }
}

/// The agent whose message, sent or acknowledged, may be the answer of a worker that fold started to answer a message.
pub(super) fn answering_agent(event: &Event) -> Option<AgentName> {
    if event.event_type != types::MESSAGE_SENT && event.event_type != types::MESSAGE_ACKNOWLEDGED {
        return None;
    }
    AgentName::parse(event.actor.agent()?).ok()
}

/// Whether `owed` is still unread, untold and not settled, read again in the forward's own transaction.
async fn still_owed(tx: &mut WriteTx, owed: &OwedMessage) -> Result<bool, StoreError> {
    Ok(messages::owed_to_stopped(tx.conn(), Some(&owed.agent))
        .await?
        .iter()
        .any(|other| other.message == owed.message))
}

/// Whether a message from `sender` ends the park of a worker that `parker` parked: the parker's own message, or a person's. Another agent's message stays owed, and the go's turn names it.
fn is_go(sender: &Sender, parker: &AgentName) -> bool {
    match sender {
        Sender::Worker(worker) => worker.agent() == *parker,
        Sender::Human(_) => true,
        Sender::Fold => false,
    }
}

/// The turn of a worker that fold started again for `owed`. A worker can have stopped while its work waited for the answer, such as one that asked a human, so it goes on with that work.
pub(super) fn message_turn(owed: &[OwedMessage]) -> String {
    let mut text = owed_list(owed);
    text.push_str(
        "\n\nRead it with get_inbox. If your bound task or review still waits for your work, continue it. Else answer in its thread with send_message and reply_to, and end your turn: fold stops you again once you have answered.",
    );
    text
}

/// The turn of a task worker that fold started beyond the worker limits for `owed`: it only answers, because its own work takes a place under the limits.
fn answer_only_turn(owed: &[OwedMessage]) -> String {
    let mut text = owed_list(owed);
    text.push_str(
        "\n\nRead it with get_inbox, answer in its thread with send_message and reply_to, and end your turn. Answer only and do not work on your task now: fold started you beyond the worker limits, stops you again once you have answered, and resumes you for your own work when a place is free.",
    );
    text
}

/// The first line of a message turn and one line for each message of `owed`.
pub(super) fn owed_list(owed: &[OwedMessage]) -> String {
    let mut text =
        String::from("fold started you again for a message sent to you while you were stopped:");
    for owed in owed {
        let _ = write!(text, "\n- {} from {}", owed.message, owed.sender);
        if let Some(task) = owed.task {
            let _ = write!(text, " about {task}");
        }
    }
    text
}

#[cfg(test)]
mod tests {
    use super::*;
    use fold_core::{HumanName, MessageId, Sender, TaskId, WorkerName};

    #[test]
    fn the_turn_names_each_message_its_sender_and_task_and_how_it_ends() {
        let owed = [
            OwedMessage {
                agent: AgentName::parse("backend-worker-10").unwrap(),
                message: MessageId::from_number(221).unwrap(),
                thread: MessageId::from_number(221).unwrap(),
                task: TaskId::from_number(10),
                sender: Sender::Human(HumanName::parse("tanim").unwrap()),
            },
            OwedMessage {
                agent: AgentName::parse("backend-worker-10").unwrap(),
                message: MessageId::from_number(225).unwrap(),
                thread: MessageId::from_number(221).unwrap(),
                task: None,
                sender: Sender::Worker(WorkerName::parse("backend-lead").unwrap()),
            },
        ];
        let turn = message_turn(&owed);
        assert!(
            turn.starts_with("fold started you again for a message"),
            "{turn}"
        );
        assert!(
            turn.contains("\n- m-221 from human:tanim about T-10"),
            "{turn}"
        );
        assert!(turn.contains("\n- m-225 from backend-lead\n"), "{turn}");
        assert!(turn.contains("get_inbox"), "{turn}");
        assert!(
            turn.contains("If your bound task or review still waits for your work, continue it."),
            "{turn}"
        );
        assert!(!turn.contains("Do not start new work"), "{turn}");
        assert!(
            turn.ends_with("fold stops you again once you have answered."),
            "{turn}"
        );
    }

    #[test]
    fn the_turn_beyond_the_limits_names_the_messages_and_asks_for_an_answer_only() {
        let owed = [OwedMessage {
            agent: AgentName::parse("backend-worker-10").unwrap(),
            message: MessageId::from_number(221).unwrap(),
            thread: MessageId::from_number(221).unwrap(),
            task: TaskId::from_number(10),
            sender: Sender::Human(HumanName::parse("tanim").unwrap()),
        }];
        let turn = answer_only_turn(&owed);
        assert!(
            turn.starts_with(
                "fold started you again for a message sent to you while you were stopped:\n- m-221 from human:tanim about T-10\n\n"
            ),
            "{turn}"
        );
        assert!(
            turn.contains("Answer only and do not work on your task now"),
            "{turn}"
        );
        assert!(!turn.contains("continue it"), "{turn}");
    }
}
