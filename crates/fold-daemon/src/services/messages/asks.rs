use fold_core::events::types;
use fold_core::messages::first_line;
use std::collections::HashMap;
use std::time::Duration;

use fold_core::policy::UserWords;
use fold_core::{
    Actor, AddressedAs, AgentName, FoldError, MessageBody, MessageId, NewEvent, ProposalId,
    Recipient, RequestId, Sender, SetQuestion, Target, TaskId, Timestamp, codes, policy,
};
use fold_store::messages::{
    self, AskClosure, AskScope, AskState, AskStatusRow, OpenAsk, UnansweredAsk,
};
use fold_store::{StoreError, WriteTx, agents};
use serde_json::json;

use super::{
    MessageError, MessageService, MessageView, message_not_found, require_task, row_questions,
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

/// Where a worker's ask to a human stands in its current answer round, for the one who reads its thread.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AskStatus {
    pub state: AskState,
    /// The reader may reopen the ask now, by [`policy::can_reopen_ask`]: the ask no longer waits, it is no worker's `AskUserQuestion`, and the reader is a human or the asking agent.
    pub can_reopen: bool,
    /// The main agent that relayed the user's answers or closure, as events name it; `None` when a human or the asking agent gave them, and while the ask waits.
    pub relayed_by: Option<String>,
    /// The user's quoted words that the main agent relayed with them.
    pub user_words: Option<String>,
}

/// The rows of [`messages::ask_statuses`] by the id of their ask, as [`mark_asks`] takes them.
pub(super) fn by_ask(rows: Vec<AskStatusRow>) -> HashMap<MessageId, AskStatusRow> {
    rows.into_iter().map(|row| (row.id, row)).collect()
}

/// Sets `ask` on each message of `messages` that `statuses` holds, taking its row out, with `can_reopen` for `reader`; `None` reads as no reader, who may reopen nothing.
pub(super) fn mark_asks(
    messages: &mut [MessageView],
    statuses: &mut HashMap<MessageId, AskStatusRow>,
    reader: Option<&Actor>,
) {
    for message in messages {
        let Some(row) = statuses.remove(&message.id) else {
            continue;
        };
        let can_reopen = row.state != AskState::Open
            && !message.worker_question
            && match (&message.sender, reader) {
                (Sender::Worker(asker), Some(reader)) => {
                    policy::can_reopen_ask(reader, asker).is_ok()
                }
                _ => false,
            };
        message.ask = Some(AskStatus {
            state: row.state,
            can_reopen,
            relayed_by: row.relayed_by,
            user_words: row.user_words,
        });
    }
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

    /// Records that the user answered the open ask `message` outside its thread, with `message.ask_closed` in the same transaction, so it stops waiting for a human. Only the asking agent or the main agent records it; the main agent closes another agent's ask only with the user's quoted `words`, which the closure stores as relayed by it, else `user_words_required`. A message that is no open ask is `ask_not_open`, and so is a worker's `AskUserQuestion` message (`details.reason` `reply_only`), which ends only with its answers because its worker waits for them.
    pub async fn mark_answered(
        &self,
        actor: &Actor,
        message: MessageId,
        words: Option<&UserWords>,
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
                        .with_hint("a worker's AskUserQuestion ends only with its answers: call mark_answered with message, answers, one per question in order, and the user's words as user_words")
                        .into());
                }
                let standing = agents::standing_of(tx.conn(), actor).await?;
                let relay = policy::can_close_ask(actor, standing, &ask.sender, words)
                    .map_err(FoldError::from)?;
                close(
                    tx,
                    &mut buffer,
                    actor,
                    &ask,
                    (AskClosure::AnsweredElsewhere, relay),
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
                    let relay = policy::can_close_ask(actor, standing, &ask.sender, None)
                        .map_err(FoldError::from)?;
                    close(
                        tx,
                        &mut buffer,
                        actor,
                        &ask,
                        (AskClosure::Dismissed, relay),
                        now,
                    )
                    .await?;
                    closed.push(ask.id);
                }
                Ok::<_, MessageError>(closed)
            })
            .await?;
        self.bus.publish(buffer);
        Ok(closed)
    }
}

impl MessageService {
    /// Makes the answered or closed ask `message` wait for a human again: its earlier closures, answers and the human messages of its thread up to now count no more, so the ask can be answered again. The reopen row, `message.ask_reopened` and, when a human reopened it, fold's notice to the asking worker are written in one transaction. Only the asking agent or a human reopens (`ask_reopen_denied`). A message that is no worker's ask to a human is `invalid_request` with `details.reason` `not_an_ask`, a worker's `AskUserQuestion` one with `reply_only`, because its worker took the answer as its tool's result, and an ask that still waits is `ask_still_open`.
    pub async fn reopen_ask(
        &self,
        actor: &Actor,
        message: MessageId,
    ) -> Result<MessageId, MessageError> {
        let now = self.clock.now();
        let mut buffer = EventBuffer::new();
        self.store
            .write(async |tx| {
                let row = messages::get(tx.conn(), message)
                    .await?
                    .ok_or_else(|| message_not_found(message))?;
                let asker = match &row.sender {
                    Sender::Worker(worker) if asks_a_human(&row) => worker.clone(),
                    _ => return Err(cannot_reopen(message, "not_an_ask").into()),
                };
                policy::can_reopen_ask(actor, &asker).map_err(FoldError::from)?;
                if row.worker_question {
                    return Err(cannot_reopen(message, "reply_only").into());
                }
                if !messages::open_asks(tx.conn(), AskScope::Message(message))
                    .await?
                    .is_empty()
                {
                    return Err(still_open(message).into());
                }
                let by = actor.event_actor();
                messages::reopen_ask(tx, message, by.as_str(), now).await?;
                let event = NewEvent::new(types::MESSAGE_ASK_REOPENED, by)?
                    .message(message)
                    .task(row.task)
                    .data(json!({
                        "message": message.to_string(),
                        "thread": row.thread.to_string(),
                    }))?;
                buffer.append(tx, &event, now).await?;
                let by_asker = matches!(actor, Actor::Agent(agent) if agent.agent == asker.agent());
                if !by_asker {
                    let body = MessageBody::parse(reopen_notice_text(actor, message))?;
                    let recipients = vec![Recipient {
                        target: Target::Worker(asker),
                        addressed_as: AddressedAs::Agent,
                    }];
                    send_from_fold_in_tx(
                        tx,
                        &mut buffer,
                        recipients,
                        (row.task, row.proposal),
                        &body,
                        now,
                    )
                    .await?;
                }
                Ok::<_, MessageError>(())
            })
            .await?;
        self.bus.publish(buffer);
        Ok(message)
    }
}

/// The message asks a human for an answer, by the rule of the `human_asks` view: it has questions and a human among its recipients.
fn asks_a_human(row: &messages::MessageRow) -> bool {
    !row_questions(row).is_empty()
        && row.recipients.iter().any(|recipient| {
            matches!(
                recipient.addressed_as,
                AddressedAs::Human | AddressedAs::Humans
            )
        })
}

/// The text of fold's notice to the asker of `ask`, which `actor` reopened.
fn reopen_notice_text(actor: &Actor, ask: MessageId) -> String {
    let by = actor.event_actor();
    format!(
        "{by} reopened your ask {ask}: it waits for a human answer again, and its earlier answers count no more. Call get_thread with {ask} to read it, and wait for the new answer before you act on it."
    )
}

fn cannot_reopen(message: MessageId, reason: &str) -> FoldError {
    let hint = match reason {
        "reply_only" => {
            "a worker's AskUserQuestion takes its answer once; send a new ask with send_message to ask again"
        }
        _ => {
            "reopen_ask takes an ask that a worker sent to a human; call get_thread to find the ask"
        }
    };
    FoldError::new(
        codes::INVALID_REQUEST,
        format!("{message} is no ask that can reopen"),
    )
    .with_details([
        ("message", json!(message.to_string())),
        ("reason", json!(reason)),
    ])
    .with_hint(hint)
}

fn still_open(message: MessageId) -> FoldError {
    FoldError::new(
        codes::ASK_STILL_OPEN,
        format!("{message} still waits for a human answer"),
    )
    .with_details([("message", json!(message.to_string()))])
    .with_hint("only an answered or closed ask reopens; call get_thread to see the ask and wait for its answer")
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

/// Closes `ask` for `reason`; with the user's words of `relay`, the closure stores them as relayed by the main agent `actor`.
async fn close(
    tx: &mut WriteTx,
    buffer: &mut EventBuffer,
    actor: &Actor,
    ask: &OpenAsk,
    (reason, relay): (AskClosure, Option<&UserWords>),
    now: Timestamp,
) -> Result<(), MessageError> {
    let by = actor.event_actor();
    match relay {
        Some(words) => {
            messages::close_relayed_ask(tx, ask.id, reason, by.as_str(), words, now).await?;
        }
        None => messages::close_ask(tx, ask.id, reason, by.as_str(), now).await?,
    }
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

pub(crate) fn not_open(message: MessageId) -> FoldError {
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
