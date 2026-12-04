use fold_core::events::types;
use fold_core::messages::first_line;
use std::time::Duration;

use fold_core::{
    Actor, AddressedAs, AgentName, FoldError, MessageBody, MessageId, NewEvent, ProposalId,
    Recipient, RequestId, Sender, SetQuestion, Target, TaskId, Timestamp, codes, policy,
};
use fold_store::messages::{self, AskClosure, AskScope, OpenAsk, UnansweredAsk};
use fold_store::{StoreError, WriteTx, agents};
use serde_json::json;

use super::{
    MessageError, MessageService, message_not_found, require_task, row_questions,
    send_from_fold_in_tx,
};
use crate::services::events::EventBuffer;

/// The open asks a human marks answered at once.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DismissScope {
    /// The thread that holds this message.
    Thread(MessageId),
    /// Every ask linked to this task.
    Task(TaskId),
    /// This ask alone, so another ask of its thread keeps waiting.
    Ask(MessageId),
}

/// One open ask of an agent, as the main agent lists it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct OpenAskView {
    pub id: MessageId,
    pub thread: MessageId,
    /// The asking agent.
    pub agent: AgentName,
    pub task: Option<TaskId>,
    pub proposal: Option<ProposalId>,
    pub request: Option<RequestId>,
    /// The first line of the ask's text.
    pub first_line: String,
    /// The questions of the ask as one set, in order.
    pub questions: Vec<SetQuestion>,
    /// A worker's `AskUserQuestion` call, which only a human's reply in its thread ends.
    pub worker_question: bool,
}

impl MessageService {
    /// Every agent's open ask to a human, oldest first, for the main agent or a human; another agent is `main_agent_required`.
    pub async fn open_asks(&self, actor: &Actor) -> Result<Vec<OpenAskView>, MessageError> {
        let mut conn = self
            .store
            .read()
            .acquire()
            .await
            .map_err(StoreError::from)?;
        let standing = agents::standing_of(&mut *conn, actor).await?;
        policy::can_list_open_asks(actor, standing).map_err(FoldError::from)?;
        let rows = messages::awaiting_human(&mut conn).await?;
        Ok(rows
            .into_iter()
            .filter_map(|row| {
                let Sender::Worker(worker) = &row.sender else {
                    return None;
                };
                Some(OpenAskView {
                    id: row.id,
                    thread: row.thread,
                    agent: worker.agent(),
                    task: row.task,
                    proposal: row.proposal,
                    request: row.request,
                    first_line: first_line(&row.body),
                    questions: row_questions(&row),
                    worker_question: row.worker_question,
                })
            })
            .collect())
    }

    /// Records that the user answered the open ask `message` outside its thread, with `message.ask_closed` in the same transaction, so it stops waiting for a human. Only the asking agent or the main agent records it. A message that is no open ask is `ask_not_open`, and so is a worker's `AskUserQuestion` message (`details.reason` `reply_only`), which ends only with its answers because its worker waits for them.
    pub async fn mark_answered(
        &self,
        actor: &Actor,
        message: MessageId,
    ) -> Result<MessageId, MessageError> {
        let now = self.clock.now();
        let mut buffer = EventBuffer::new();
        self.store
            .write(async |tx| {
                let ask = messages::open_asks(tx.conn(), AskScope::Message(message))
                    .await?
                    .pop();
                let Some(ask) = ask else {
                    if messages::find(tx.conn(), message).await?.is_none() {
                        return Err(message_not_found(message).into());
                    }
                    return Err(not_open(message).into());
                };
                if ask.worker_question {
                    return Err(not_open(message)
                        .with_details([
                            ("message", json!(message.to_string())),
                            ("reason", json!("reply_only")),
                        ])
                        .with_hint("a worker's AskUserQuestion ends only with its answers: call mark_answered with message and answers, one per question in order, from the user's words")
                        .into());
                }
                let standing = agents::standing_of(tx.conn(), actor).await?;
                policy::can_close_ask(actor, standing, &ask.sender).map_err(FoldError::from)?;
                close(
                    tx,
                    &mut buffer,
                    actor,
                    &ask,
                    AskClosure::AnsweredElsewhere,
                    now,
                )
                .await
            })
            .await?;
        self.bus.publish(buffer);
        Ok(message)
    }

    /// A human marks the open asks of `scope` answered, each with `message.ask_closed` in one transaction, and gets their ids in number order; none when nothing waits. A worker's `AskUserQuestion` message stays open, because its worker waits for the human's reply in the thread.
    pub async fn dismiss_asks(
        &self,
        actor: &Actor,
        scope: DismissScope,
    ) -> Result<Vec<MessageId>, MessageError> {
        let now = self.clock.now();
        let mut buffer = EventBuffer::new();
        let closed = self
            .store
            .write(async |tx| {
                let scope = match scope {
                    DismissScope::Thread(message) => {
                        let head = messages::find(tx.conn(), message)
                            .await?
                            .ok_or_else(|| message_not_found(message))?;
                        AskScope::Thread(head.thread)
                    }
                    DismissScope::Task(task) => {
                        require_task(tx, task).await?;
                        AskScope::Task(task)
                    }
                    DismissScope::Ask(message) => {
                        if messages::find(tx.conn(), message).await?.is_none() {
                            return Err(message_not_found(message).into());
                        }
                        AskScope::Message(message)
                    }
                };
                let standing = agents::standing_of(tx.conn(), actor).await?;
                let mut closed = Vec::new();
                for ask in messages::open_asks(tx.conn(), scope).await? {
                    if ask.worker_question {
                        continue;
                    }
                    policy::can_close_ask(actor, standing, &ask.sender).map_err(FoldError::from)?;
                    close(tx, &mut buffer, actor, &ask, AskClosure::Dismissed, now).await?;
                    closed.push(ask.id);
                }
                Ok::<_, MessageError>(closed)
            })
            .await?;
        self.bus.publish(buffer);
        Ok(closed)
    }
}

/// How long a reviewer's ask to the humans waits for a human answer before fold tells the reviewer that it may ask the review lead.
pub const ASK_NOTICE_WAIT: Duration = Duration::from_secs(30 * 60);

impl MessageService {
    /// Tells each reviewer whose open ask to the humans has had no human answer for [`ASK_NOTICE_WAIT`] since it was sent, or since the end of the latest pause when that is later, at the clock's `now`: one message from fold that names the ask and the proposal and says that the reviewer may now ask the review lead, written with its `message_ask_notices` row in one transaction. The notice's own `message.sent` resumes a reviewer that parked itself to wait (see the worker supervisor); a running reviewer gets it as any message. While the project's agents are paused nothing is sent. An ask gets one notice ever, so a repeated run tells nobody again; an ask that a human answered, that someone closed or whose reviewer stopped since the read is left alone. Returns how many notices it sent.
    pub async fn notice_unanswered_asks(&self) -> Result<usize, MessageError> {
        let now = self.clock.now();
        let Some(before) = now.checked_sub(ASK_NOTICE_WAIT) else {
            return Ok(0);
        };
        let pause = agents::pause_state(self.store.read()).await?;
        if pause.is_paused() || pause.resumed_at.is_some_and(|resumed| resumed >= before) {
            return Ok(0);
        }
        let due = {
            let mut conn = self
                .store
                .read()
                .acquire()
                .await
                .map_err(StoreError::from)?;
            messages::unanswered_reviewer_asks(&mut conn, before).await?
        };
        let mut sent = 0;
        for ask in due {
            let mut buffer = EventBuffer::new();
            let done = self
                .store
                .write(async |tx| {
                    if agents::pause_state(tx.conn()).await?.is_paused() {
                        return Ok::<_, MessageError>(false);
                    }
                    let still = messages::unanswered_reviewer_asks(tx.conn(), before)
                        .await?
                        .iter()
                        .any(|due| due.id == ask.id);
                    if !still {
                        return Ok(false);
                    }
                    let body = MessageBody::parse(notice_text(&ask))?;
                    let recipients = vec![Recipient {
                        target: Target::Worker(ask.sender.clone()),
                        addressed_as: AddressedAs::Agent,
                    }];
                    let notice = send_from_fold_in_tx(
                        tx,
                        &mut buffer,
                        recipients,
                        (ask.task, ask.proposal),
                        &body,
                        now,
                    )
                    .await?;
                    if !messages::record_ask_notice(tx, ask.id, notice.id, now).await? {
                        return Err(StoreError::Invalid("the ask has a notice already").into());
                    }
                    Ok(true)
                })
                .await?;
            self.bus.publish(buffer);
            sent += usize::from(done);
        }
        Ok(sent)
    }
}

/// The text of fold's notice to the reviewer of `ask`.
fn notice_text(ask: &UnansweredAsk) -> String {
    let about = ask
        .proposal
        .map(|proposal| format!(" about {proposal}"))
        .unwrap_or_default();
    let id = ask.id;
    format!(
        "Your ask {id} to the humans{about} has had no human answer for 30 minutes. You may now ask the review lead with send_message. A person can still answer in the thread of {id}. When you wait parked again, the review lead's answer resumes you, and so does a person's answer."
    )
}

async fn close(
    tx: &mut WriteTx,
    buffer: &mut EventBuffer,
    actor: &Actor,
    ask: &OpenAsk,
    reason: AskClosure,
    now: Timestamp,
) -> Result<(), MessageError> {
    let by = actor.event_actor();
    messages::close_ask(tx, ask.id, reason, by.as_str(), now).await?;
    let event = NewEvent::new(types::MESSAGE_ASK_CLOSED, by)?
        .message(ask.id)
        .task(ask.task)
        .data(json!({
            "message": ask.id.to_string(),
            "thread": ask.thread.to_string(),
            "reason": reason.as_str(),
        }))?;
    buffer.append(tx, &event, now).await?;
    Ok(())
}

pub(super) fn not_open(message: MessageId) -> FoldError {
    FoldError::new(
        codes::ASK_NOT_OPEN,
        format!("{message} is not an open ask to a human"),
    )
    .with_details([("message", json!(message.to_string()))])
    .with_hint("call get_thread to see the thread; a human's reply or an earlier close already ended the ask")
}

/// The proposals that an open ask of `agent` to the humans names, by the rule of the `open_human_questions` view.
pub(crate) async fn asked_proposals(
    store: &fold_store::Store,
    agent: &AgentName,
) -> Result<std::collections::BTreeSet<ProposalId>, StoreError> {
    let mut conn = store.read().acquire().await.map_err(StoreError::from)?;
    Ok(messages::awaiting_human(&mut conn)
        .await?
        .into_iter()
        .filter(|ask| matches!(&ask.sender, Sender::Worker(worker) if worker.agent() == *agent))
        .filter_map(|ask| ask.proposal)
        .collect())
}

#[cfg(test)]
mod tests {
    use super::*;
    use fold_core::WorkerName;

    fn unanswered(proposal: Option<u32>) -> UnansweredAsk {
        UnansweredAsk {
            id: MessageId::from_number(12).unwrap(),
            thread: MessageId::from_number(12).unwrap(),
            task: TaskId::from_number(3),
            proposal: proposal.and_then(ProposalId::from_number),
            sender: WorkerName::parse("reviewer-7").unwrap(),
        }
    }

    #[test]
    fn the_notice_names_the_ask_its_proposal_and_the_review_lead() {
        assert_eq!(
            notice_text(&unanswered(Some(4))),
            "Your ask m-12 to the humans about P-4 has had no human answer for 30 minutes. You may now ask the review lead with send_message. A person can still answer in the thread of m-12. When you wait parked again, the review lead's answer resumes you, and so does a person's answer."
        );
        assert!(
            notice_text(&unanswered(None))
                .starts_with("Your ask m-12 to the humans has had no human answer for 30 minutes.")
        );
    }
}
