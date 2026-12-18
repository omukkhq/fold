use std::collections::BTreeSet;
use std::sync::Arc;

use fold_core::events::types;
use fold_core::messages::{AskParts, ask_questions, resolve};
use fold_core::policy::UserWords;
use fold_core::tasks::areas::feedback_to;
use fold_core::{
    Actor, Address, AddressedAs, AgentName, Choice, Clock, EventError, FoldError, HumanName,
    IdKind, MessageBody, MessageChoices, MessageId, NewEvent, ProposalId, QuestionSet, Recipient,
    RequestId, Sender, SetQuestion, Target, TaskId, Timestamp, WorkerName, codes, policy,
};
use fold_store::messages::{
    self, AskScope, MessageHead, MessageLines, MessageRow, NewMessage, RecipientRow,
};
use fold_store::{Store, StoreError, WriteTx, agents, counters, projects, reviews, tasks};
use serde_json::json;
use thiserror::Error;

use crate::push::PushTargets;
use crate::services::agents::reviewer::ReviewGuard;
use crate::services::agents::{actor_worker, worker_actor, worker_not_found};
use crate::services::events::{EventBuffer, EventBus};
#[cfg(feature = "failpoints")]
use crate::services::fired;

mod asks;
mod direct;
mod forward;
mod inbox;
mod threads;

pub use asks::{ASK_NOTICE_WAIT, AskStatus, DismissScope, OpenAskView};
pub(crate) use asks::{asked_proposals, not_open as ask_not_open};
pub use direct::{MainState, MainStatus};
pub(crate) use forward::{
    forward_in_tx, tell_actor_in_tx, tell_deputy_and_main_about_request_in_tx, tell_lead_in_tx,
    tell_main_in_tx, tell_review_decider_in_tx, tell_review_lead_and_main_in_tx,
    tell_task_area_lead_in_tx,
};
pub use inbox::{Acknowledged, InboxItem, StopCarry, unread_count};
pub(crate) use inbox::{
    carry_for_push, is_owed_work_note, record_pushed, undelivered_needing_turn,
    unread_needing_turn, unshown_without_owed_work,
};
pub use threads::{
    DEFAULT_THREAD_LIMIT, Feedback, MAX_THREAD_LIMIT, ThreadPage, ThreadQuery, ThreadView,
};

#[derive(Debug, Error)]
pub enum MessageError {
    #[error(transparent)]
    Fold(#[from] FoldError),
    #[error(transparent)]
    Store(#[from] StoreError),
    /// A command built an event the declared types refuse: a defect in the command, not in the input.
    #[error(transparent)]
    Event(#[from] EventError),
}

impl MessageError {
    /// The stable code of a refusal, `None` for an internal failure.
    pub fn code(&self) -> Option<&'static str> {
        match self {
            MessageError::Fold(error) => Some(error.code()),
            MessageError::Store(error) => error.code(),
            MessageError::Event(_) => None,
        }
    }

    /// The code a log line names: the stable code, or `internal_error` for an internal failure.
    pub fn log_code(&self) -> &'static str {
        self.code().unwrap_or(codes::INTERNAL_ERROR)
    }
}

/// A message to send. `task` and `proposal` left `None` on a reply take the parent's.
#[derive(Debug, Clone)]
pub struct SendMessage {
    pub to: Vec<Address>,
    pub body: MessageBody,
    pub task: Option<TaskId>,
    pub proposal: Option<ProposalId>,
    pub reply_to: Option<MessageId>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RecipientView {
    /// The worker name, or `human:<name>`.
    pub name: Target,
    pub addressed_as: AddressedAs,
    pub delivered_at: Option<Timestamp>,
    pub acknowledged_at: Option<Timestamp>,
    /// The first time a notice about the message reached a session or the worker process of the recipient's agent; `None` for a human and while no notice got through.
    pub pushed_at: Option<Timestamp>,
    /// Whether a notice to the recipient's agent would reach one of its sessions now; `None` for a human, for an agent without a connected session, and for every recipient of a service without the project's push targets.
    pub reachable: Option<bool>,
    /// The lead fold sent the message on to because the recipient, a stopped worker, could not start to answer it; the sender itself when the sender is that lead.
    pub forwarded_to: Option<WorkerName>,
}

/// A message with public ids only.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MessageView {
    pub id: MessageId,
    /// The id of the thread's first message.
    pub thread: MessageId,
    pub reply_to: Option<MessageId>,
    pub sender: Sender,
    pub task: Option<TaskId>,
    pub proposal: Option<ProposalId>,
    /// The request whose clarification thread holds the message.
    pub request: Option<RequestId>,
    pub body: String,
    pub sent_at: Timestamp,
    pub recipients: Vec<RecipientView>,
    /// The options of a multiple-choice question, in order; empty for any other message.
    pub choices: Vec<Choice>,
    /// The short header of a multiple-choice question.
    pub header: Option<String>,
    /// The sender marked the message as asking a human for an answer.
    pub asks_human: bool,
    /// The lines of a version of the message's proposal that the message asks about.
    pub lines: Option<MessageLines>,
    /// The questions of an ask as a set, in order: the questions of a question set, or the one question that a question with choices or a marked ask is, with the body as its text; empty for any other message.
    pub questions: Vec<SetQuestion>,
    /// The answers of a human's reply to an ask, one per question of `answers_ask`, in order; empty for any other message.
    pub answers: Vec<String>,
    /// The ask whose questions `answers` answer.
    pub answers_ask: Option<MessageId>,
    /// The message stands for a worker's `AskUserQuestion` call, which only a human's reply in its thread ends.
    pub worker_question: bool,
    /// Where the message stands as a worker's ask to a human. Only the thread reads, [`MessageService::threads`] and [`MessageService::thread_view`], set it; it is `None` for any other message and in every other read and send result.
    pub ask: Option<AskStatus>,
}

/// The questions of a stored message as a set, as [`ask_questions`] decides them.
pub(crate) fn row_questions(row: &MessageRow) -> Vec<SetQuestion> {
    ask_questions(AskParts {
        stored: &row.questions,
        body: &row.body,
        choices: &row.choices,
        header: row.header.as_deref(),
        marked: row.asks_human || row.worker_question,
    })
}

fn recipient_view(row: RecipientRow) -> RecipientView {
    RecipientView {
        name: row.target,
        addressed_as: row.addressed_as,
        delivered_at: row.delivered_at,
        acknowledged_at: row.acked_at,
        pushed_at: row.pushed_at,
        reachable: None,
        forwarded_to: row.forwarded_to,
    }
}

fn message_view(row: MessageRow) -> MessageView {
    let questions = row_questions(&row);
    MessageView {
        id: row.id,
        thread: row.thread,
        reply_to: row.reply_to,
        sender: row.sender,
        task: row.task,
        proposal: row.proposal,
        request: row.request,
        body: row.body,
        sent_at: row.created_at,
        recipients: row.recipients.into_iter().map(recipient_view).collect(),
        choices: row.choices,
        header: row.header,
        asks_human: row.asks_human,
        lines: row.lines,
        questions,
        answers: row.answers,
        answers_ask: row.answers_ask,
        worker_question: row.worker_question,
        ask: None,
    }
}

/// The messages of one project. Humans live in the host registry, so the service reads `registry` before each send to resolve `human:<name>` and `humans`. A message never writes a task, claim or status row.
#[derive(Clone)]
pub struct MessageService {
    store: Store,
    registry: Store,
    bus: EventBus,
    clock: Arc<dyn Clock>,
    push: Option<PushTargets>,
}

impl std::fmt::Debug for MessageService {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("MessageService").finish_non_exhaustive()
    }
}

impl MessageService {
    pub fn new(store: Store, registry: Store, bus: EventBus, clock: Arc<dyn Clock>) -> Self {
        Self {
            store,
            registry,
            bus,
            clock,
            push: None,
        }
    }

    /// Lets the thread views tell whether each agent recipient can be reached by a notice now.
    #[must_use]
    pub fn with_push_targets(mut self, push: PushTargets) -> Self {
        self.push = Some(push);
        self
    }

    /// The agents with a connected session, read only when the service has push targets to judge them by.
    async fn connected(
        &self,
        conn: &mut fold_store::SqliteConnection,
    ) -> Result<BTreeSet<AgentName>, MessageError> {
        if self.push.is_none() {
            return Ok(BTreeSet::new());
        }
        Ok(agents::open_bound_sessions(conn)
            .await?
            .into_iter()
            .map(|session| session.agent)
            .collect())
    }

    /// Sets `reachable` of every agent recipient with a connected session from the push targets as they are now. An agent without one, such as a supervised worker between its turns, is left `None`: no session of it could take a notice, and nothing is wrong with that.
    fn mark_reach(&self, messages: &mut [MessageView], connected: &BTreeSet<AgentName>) {
        let Some(push) = &self.push else {
            return;
        };
        for recipient in messages
            .iter_mut()
            .flat_map(|message| message.recipients.iter_mut())
        {
            if let Target::Worker(worker) = &recipient.name
                && connected.contains(&worker.agent())
            {
                recipient.reachable = Some(push.reach(&worker.agent()).reachable());
            }
        }
    }

    /// Sends `m-<n>` from the actor to every recipient `to` resolves to. A reply joins its parent's thread; any other message starts a thread whose id is its own number.
    pub async fn send(
        &self,
        actor: &Actor,
        input: SendMessage,
    ) -> Result<MessageView, MessageError> {
        self.send_linked(actor, input, None).await
    }

    /// [`MessageService::send`] with the message linked to `request`, so it joins the request's clarification thread: the thread its first message started, or a new one. Anyone may write there, and the message never changes the request. A reply takes its parent's request; a reply that names another request, or a request for a parent outside its thread, is `invalid_request` with `details.reason = "request_thread"`.
    pub async fn send_linked(
        &self,
        actor: &Actor,
        input: SendMessage,
        request: Option<RequestId>,
    ) -> Result<MessageView, MessageError> {
        self.send_with_choices(actor, input, request, None).await
    }

    /// [`MessageService::send_linked`] for a question with `choices`: the recipients answer with a normal reply that names one choice, or with free text. Every send passes `policy::can_send_message`, which admits every registered agent, every named human and fold itself.
    pub async fn send_with_choices(
        &self,
        actor: &Actor,
        input: SendMessage,
        request: Option<RequestId>,
        choices: Option<MessageChoices>,
    ) -> Result<MessageView, MessageError> {
        self.send_inner(actor, input, request, choices, SendOptions::default())
            .await
    }

    /// Sends a message with the sender's `marks`. A question with choices, a question set and a message that `asks_human` marks each ask a human for an answer and wait for a human until a human writes in their thread or the ask is closed; an ask without a human recipient is `invalid_request`. The humans answer a question set together in one reply with [`MessageService::answer`]. A message with `no_reply` reaches a main agent in its digest of notices that need no action; an ask with `no_reply` is `invalid_request` with `details.reason = "no_reply_ask"`, because an ask waits for an answer.
    pub async fn send_with_marks(
        &self,
        actor: &Actor,
        input: SendMessage,
        request: Option<RequestId>,
        marks: SendMarks,
    ) -> Result<MessageView, MessageError> {
        self.send_authorized(actor, input, request, marks, None)
            .await
    }

    pub(crate) async fn send_authorized(
        &self,
        actor: &Actor,
        input: SendMessage,
        request: Option<RequestId>,
        marks: SendMarks,
        review: Option<&ReviewGuard>,
    ) -> Result<MessageView, MessageError> {
        if marks.no_reply
            && (marks.asks_human || marks.choices.is_some() || marks.questions.is_some())
        {
            return Err(ask_with_no_reply().into());
        }
        // A question set asks by itself; its sender's mark adds nothing to it.
        let send = SendOptions {
            review,
            asks_human: marks.asks_human && marks.questions.is_none(),
            questions: marks.questions,
            no_reply: marks.no_reply,
            ..SendOptions::default()
        };
        self.send_inner(actor, input, request, marks.choices, send)
            .await
    }

    /// A human, or the main agent with the answers the user gave it, answers every question of the open ask `ask` in one reply: one answer per question in order, each a choice of its question or free text. The reply joins the ask's thread from the one who answers, goes to the asker, holds each question with its answer, and stores the answers, so the ask stops waiting while another ask of the thread still waits; a worker's `AskUserQuestion` gets them as its tool's answer. The main agent answers only with the user's quoted `words`, which the answers store as relayed by it, else `user_words_required`; another agent is `main_agent_required`; an ask that is not open is `ask_not_open`; answers that do not match the questions one to one are `invalid_request`.
    pub async fn answer(
        &self,
        actor: &Actor,
        ask: MessageId,
        answers: &[String],
        words: Option<&UserWords>,
    ) -> Result<MessageView, MessageError> {
        let mut conn = self
            .store
            .read()
            .acquire()
            .await
            .map_err(StoreError::from)?;
        let standing = agents::standing_of(&mut *conn, actor).await?;
        let relay = policy::can_answer_ask(actor, standing, words)
            .map_err(FoldError::from)?
            .cloned();
        let row = messages::get(&mut conn, ask)
            .await?
            .ok_or_else(|| message_not_found(ask))?;
        drop(conn);
        let questions = row_questions(&row);
        if questions.is_empty() {
            return Err(asks::not_open(ask).into());
        }
        let answers = fold_core::messages::set_answers(&questions, answers)?;
        let body = MessageBody::parse(fold_core::messages::answers_body(&questions, &answers))?;
        let recipients: Vec<Target> = row
            .recipients
            .into_iter()
            .map(|recipient| recipient.target)
            .collect();
        let to = fold_core::messages::reply_addresses(&row.sender, &recipients, &Sender::of(actor));
        let send = SendOptions {
            answers: Some(answers),
            relay,
            ..SendOptions::default()
        };
        self.send_inner(
            actor,
            SendMessage {
                to,
                body,
                task: None,
                proposal: None,
                reply_to: Some(ask),
            },
            None,
            None,
            send,
        )
        .await
    }

    /// The send of [`MessageService::send_with_marks`]. With `send.to_drafter` the message goes to the drafter of `request`, read in the send's own transaction, instead of to `input.to`.
    pub(super) async fn send_inner(
        &self,
        actor: &Actor,
        input: SendMessage,
        request: Option<RequestId>,
        choices: Option<MessageChoices>,
        send: SendOptions<'_>,
    ) -> Result<MessageView, MessageError> {
        policy::can_send_message(actor).map_err(FoldError::from)?;
        let humans = projects::list_humans(self.registry.read()).await?;
        let sender = Sender::of(actor);
        let now = self.clock.now();
        let mut buffer = EventBuffer::new();
        let view = self
            .store
            .write(async |tx| {
                if let Some(review) = send.review {
                    review.check_actor(tx.conn(), actor).await?;
                }
                let sender_worker = require_sender(tx, actor).await?;
                let parent = match input.reply_to {
                    Some(parent) => Some(
                        messages::find(tx.conn(), parent)
                            .await?
                            .ok_or_else(|| message_not_found(parent))?,
                    ),
                    None => None,
                };
                if let Some(review) = send.review
                    && (input.proposal != Some(review.proposal())
                        || input.task.is_some()
                        || request.is_some()
                        || parent.is_some_and(|parent| {
                            parent.proposal.is_some_and(|id| id != review.proposal())
                                || parent.request.is_some()
                        }))
                {
                    return Err(FoldError::new(
                        codes::INVALID_REQUEST,
                        "a pinned message must concern its assigned proposal",
                    )
                    .with_hint("send a message linked only to the assigned proposal")
                    .into());
                }
                if let (Some(request), Some(parent)) = (request, parent)
                    && parent.request != Some(request)
                {
                    return Err(other_thread(request, parent.id).into());
                }
                let request = request.or(parent.and_then(|p| p.request));
                let join = match (request, parent) {
                    (Some(request), None) => require_request(tx, request).await?,
                    _ => None,
                };
                if let Some(task) = input.task {
                    require_task(tx, task).await?;
                }
                if let Some(proposal) = input.proposal
                    && !reviews::proposal_exists(tx.conn(), proposal).await?
                {
                    return Err(crate::services::reviews::proposal_missing(proposal).into());
                }
                let to = match request {
                    Some(request) if send.to_drafter => {
                        let row = tasks::requests::fetch(tx.conn(), request)
                            .await?
                            .ok_or_else(|| crate::services::tasks::request_missing(request))?;
                        let drafter = row.drafter.ok_or_else(|| threads::no_drafter(request))?;
                        vec![Address::of_worker(&drafter.worker)]
                    }
                    _ => input.to.clone(),
                };
                let directory = messages::directory(tx.conn(), humans).await?;
                let recipients = resolve(&to, &directory, &sender).map_err(FoldError::from)?;
                if (send.asks_human || send.questions.is_some()) && !reaches_human(&recipients) {
                    return Err(ask_without_human().into());
                }
                if send.answers.is_some()
                    && let Some(parent) = parent
                    && messages::open_asks(tx.conn(), AskScope::Message(parent.id))
                        .await?
                        .is_empty()
                {
                    return Err(asks::not_open(parent.id).into());
                }
                let draft = Draft {
                    actor,
                    sender: &sender,
                    task: input.task.or(parent.and_then(|p| p.task)),
                    proposal: input.proposal.or(parent.and_then(|p| p.proposal)),
                    request,
                    join,
                    parent,
                    body: &input.body,
                    choices: choices.as_ref(),
                    questions: send.questions.as_ref(),
                    asks_human: send.asks_human,
                    no_reply: send.no_reply,
                    lines: None,
                    answers: send.answers.as_deref().zip(parent.map(|parent| parent.id)),
                    relay: send.relay.as_ref(),
                    recipients,
                    now,
                };
                let view = write_message(tx, &mut buffer, draft).await?;
                // A reply also acknowledges the message it answers for a sender that received it.
                if let (Some(worker), Some(parent)) = (&sender_worker, parent) {
                    let changed =
                        fold_store::messages::acknowledge(tx, worker.id, parent.id, false, now)
                            .await?
                            .unwrap_or_default();
                    inbox::append_acknowledged(tx, &mut buffer, actor, &changed, now).await?;
                }
                #[cfg(feature = "failpoints")]
                fail::fail_point!("send_message_in_transaction", |_| Err(fired(
                    "send_message_in_transaction"
                )
                .into()));
                if let Some(review) = send.review {
                    review.check_live()?;
                }
                Ok::<_, MessageError>(view)
            })
            .await?;
        #[cfg(feature = "failpoints")]
        fail::fail_point!("send_message_after_commit", |_| Err(fired(
            "send_message_after_commit"
        )
        .into()));
        self.bus.publish(buffer);
        Ok(view)
    }

    /// A human's feedback on `task`, linked to it. It goes to the task's readers only: to `to` when every entry names one, otherwise to the first reader, the claim holder when there is one.
    pub async fn send_feedback(
        &self,
        actor: &Actor,
        task: TaskId,
        body: MessageBody,
        to: Option<Vec<Address>>,
    ) -> Result<MessageView, MessageError> {
        policy::can_send_feedback(actor).map_err(FoldError::from)?;
        let humans = projects::list_humans(self.registry.read()).await?;
        let sender = Sender::of(actor);
        let now = self.clock.now();
        let mut buffer = EventBuffer::new();
        let view = self
            .store
            .write(async |tx| {
                require_task(tx, task).await?;
                let readers = crate::services::tasks::readers_in(tx.conn(), task).await?;
                let to = feedback_to(task, to, &readers)?;
                let directory = messages::directory(tx.conn(), humans).await?;
                let recipients = resolve(&to, &directory, &sender).map_err(FoldError::from)?;
                let draft = Draft {
                    actor,
                    sender: &sender,
                    task: Some(task),
                    proposal: None,
                    request: None,
                    join: None,
                    parent: None,
                    body: &body,
                    choices: None,
                    questions: None,
                    asks_human: false,
                    no_reply: false,
                    lines: None,
                    answers: None,
                    relay: None,
                    recipients,
                    now,
                };
                write_message(tx, &mut buffer, draft).await
            })
            .await?;
        self.bus.publish(buffer);
        Ok(view)
    }

    /// Every message of the thread that `message` belongs to, in number order. Any message of the thread names it, its first message included.
    pub async fn thread(&self, message: MessageId) -> Result<Vec<MessageView>, MessageError> {
        let mut tx = self.store.read().begin().await.map_err(StoreError::from)?;
        let head = messages::find(&mut tx, message)
            .await?
            .ok_or_else(|| message_not_found(message))?;
        let rows = messages::thread(&mut tx, head.thread).await?;
        tx.commit().await.map_err(StoreError::from)?;
        Ok(rows.into_iter().map(message_view).collect())
    }
}

struct Draft<'a> {
    actor: &'a Actor,
    sender: &'a Sender,
    task: Option<TaskId>,
    proposal: Option<ProposalId>,
    request: Option<RequestId>,
    /// The thread a message without a parent joins: its request's thread.
    join: Option<MessageId>,
    parent: Option<MessageHead>,
    body: &'a MessageBody,
    choices: Option<&'a MessageChoices>,
    questions: Option<&'a QuestionSet>,
    asks_human: bool,
    /// The sender marked the message as needing no reply.
    no_reply: bool,
    /// The lines of a version of `proposal` the message asks about.
    lines: Option<MessageLines>,
    /// The answers the message gives, one per question, to the open ask it replies to.
    answers: Option<(&'a [String], MessageId)>,
    /// The user's words for `answers` when the main agent relays them.
    relay: Option<&'a UserWords>,
    recipients: Vec<Recipient>,
    now: Timestamp,
}

/// How [`MessageService::send_inner`] sends beyond its input.
#[derive(Clone, Default)]
pub(super) struct SendOptions<'a> {
    pub review: Option<&'a ReviewGuard>,
    /// The message goes to the drafter of its request instead of to its `to`.
    pub to_drafter: bool,
    /// The sender marks the message as asking a human for an answer.
    pub asks_human: bool,
    /// The message asks these questions as one set.
    pub questions: Option<QuestionSet>,
    /// The sender marks the message as needing no reply.
    pub no_reply: bool,
    /// The message is a reply that answers each question of the open ask it replies to, in order.
    pub answers: Option<Vec<String>>,
    /// The user's words for `answers` when the main agent relays them.
    pub relay: Option<UserWords>,
}

fn reaches_human(recipients: &[Recipient]) -> bool {
    recipients
        .iter()
        .any(|recipient| matches!(recipient.target, Target::Human(_)))
}

fn ask_without_human() -> FoldError {
    FoldError::new(
        codes::INVALID_REQUEST,
        "only a message to a human asks a human for an answer",
    )
    .with_hint("send the ask to humans or human:<name>, or leave out asks_human")
}

fn ask_with_no_reply() -> FoldError {
    FoldError::new(
        codes::INVALID_REQUEST,
        "a message that asks for an answer cannot be marked no_reply",
    )
    .with_details([("reason", json!("no_reply_ask"))])
    .with_hint(
        "call send_message again without no_reply, or without asks_human, choices and questions",
    )
}

/// What a sender marks on a message besides its text and links.
#[derive(Debug, Clone, Default)]
pub struct SendMarks {
    /// A multiple-choice question.
    pub choices: Option<MessageChoices>,
    /// A question set to the humans.
    pub questions: Option<QuestionSet>,
    /// The message asks a human for an answer.
    pub asks_human: bool,
    /// The message needs no reply. A message that asks for an answer cannot have it.
    pub no_reply: bool,
}

/// Allocates the number, writes the message, its answers and its recipient rows, and appends `message.sent`, whose data names the recipients and never holds the body. A human's message also names in `answered` the agents' asks to the humans that it ends, which the asks of its thread open before it and not after it show.
async fn write_message(
    tx: &mut WriteTx,
    buffer: &mut EventBuffer,
    draft: Draft<'_>,
) -> Result<MessageView, MessageError> {
    write_with_receipt(tx, buffer, draft, None).await
}

async fn write_with_receipt(
    tx: &mut WriteTx,
    buffer: &mut EventBuffer,
    draft: Draft<'_>,
    main_submission: Option<(&HumanName, &str)>,
) -> Result<MessageView, MessageError> {
    let by_human = matches!(draft.sender, Sender::Human(_));
    let joined = draft.parent.map(|parent| parent.thread).or(draft.join);
    let open_before: Vec<MessageId> = match joined.filter(|_| by_human) {
        Some(thread) => messages::open_asks(tx.conn(), AskScope::Thread(thread))
            .await?
            .into_iter()
            .map(|ask| ask.id)
            .collect(),
        None => Vec::new(),
    };
    let number = counters::allocate(tx, IdKind::Message).await?;
    let id = MessageId::from_number(number).ok_or(StoreError::Corrupt("counters.next"))?;
    let thread = draft
        .parent
        .map(|parent| parent.thread)
        .or(draft.join)
        .unwrap_or(id);
    let reply_to = draft.parent.map(|parent| parent.id);
    messages::insert(
        tx,
        &NewMessage {
            number: id,
            thread,
            reply_to,
            sender: draft.sender,
            task: draft.task,
            proposal: draft.proposal,
            request: draft.request,
            body: draft.body.as_str(),
            asks_human: draft.asks_human,
            no_reply: draft.no_reply,
            now: draft.now,
        },
    )
    .await?;
    match (draft.answers, draft.relay) {
        (Some((answers, ask)), Some(words)) => {
            let by = draft.actor.event_actor();
            messages::insert_relayed_answers(tx, id, ask, answers, by.as_str(), words).await?;
        }
        (Some((answers, ask)), None) => messages::insert_answers(tx, id, ask, answers).await?,
        (None, _) => {}
    }
    for recipient in &draft.recipients {
        messages::insert_recipient(tx, id, recipient).await?;
    }
    let choices: Vec<Choice> = draft
        .choices
        .map(|choices| choices.options().to_vec())
        .unwrap_or_default();
    let header = draft
        .choices
        .and_then(MessageChoices::header)
        .map(str::to_owned);
    messages::insert_choices(tx, id, &choices, header.as_deref()).await?;
    let stored: Vec<SetQuestion> = draft
        .questions
        .map(|set| set.questions().to_vec())
        .unwrap_or_default();
    messages::insert_questions(tx, id, &stored).await?;
    let questions = ask_questions(AskParts {
        stored: &stored,
        body: draft.body.as_str(),
        choices: &choices,
        header: header.as_deref(),
        marked: draft.asks_human,
    });
    if let (Some(lines), Some(proposal)) = (&draft.lines, draft.proposal) {
        messages::insert_lines(tx, id, proposal, lines).await?;
    }
    let names: Vec<String> = draft
        .recipients
        .iter()
        .map(|recipient| recipient.target.to_string())
        .collect();
    let mut data = json!({
        "message": id.to_string(),
        "thread": thread.to_string(),
        "reply_to": reply_to.map(|parent| parent.to_string()),
        "recipients": names,
    });
    if let Some((human, submission_id)) = main_submission {
        messages::record_main_receipt(tx, human, submission_id, id).await?;
        data["main_conversation"] = json!(true);
    }
    if let Some(request) = draft.request {
        data["request"] = json!(request.to_string());
    }
    if draft.no_reply {
        data["no_reply"] = json!(true);
    }
    if !open_before.is_empty() {
        let open_after: Vec<MessageId> = messages::open_asks(tx.conn(), AskScope::Thread(thread))
            .await?
            .into_iter()
            .map(|ask| ask.id)
            .collect();
        let answered: Vec<String> = open_before
            .iter()
            .filter(|ask| !open_after.contains(ask))
            .map(ToString::to_string)
            .collect();
        if !answered.is_empty() {
            data["answered"] = json!(answered);
        }
    }
    let mut event = NewEvent::new(types::MESSAGE_SENT, draft.actor.event_actor())?
        .message(id)
        .data(data)?;
    if let Some(task) = draft.task {
        event = event.task(task);
    }
    if let Some(proposal) = draft.proposal {
        event = event.proposal(proposal);
    }
    buffer.append(tx, &event, draft.now).await?;
    // A human who writes in a thread has read what came before in it.
    if joined.is_some()
        && let Actor::Human { name } = draft.actor
    {
        let changed = messages::acknowledge_human(tx, name, thread, Some(id), draft.now).await?;
        inbox::append_acknowledged(tx, buffer, draft.actor, &changed, draft.now).await?;
    }
    Ok(MessageView {
        id,
        thread,
        reply_to,
        sender: draft.sender.clone(),
        task: draft.task,
        proposal: draft.proposal,
        request: draft.request,
        body: draft.body.as_str().to_owned(),
        sent_at: draft.now,
        recipients: draft
            .recipients
            .into_iter()
            .map(|recipient| RecipientView {
                name: recipient.target,
                addressed_as: recipient.addressed_as,
                delivered_at: None,
                acknowledged_at: None,
                pushed_at: None,
                reachable: None,
                forwarded_to: None,
            })
            .collect(),
        choices,
        header,
        asks_human: draft.asks_human,
        lines: draft.lines,
        questions,
        answers: draft
            .answers
            .map(|(answers, _)| answers.to_vec())
            .unwrap_or_default(),
        answers_ask: draft.answers.map(|(_, ask)| ask),
        worker_question: false,
        ask: None,
    })
}

/// Sends `body` from `fold` to `recipients` inside the caller's transaction, linked to `task` and `proposal` when it has them, so a command can tell the agents concerned about what it just did in the same commit. A direct change of the main agent has neither. The caller knows each recipient worker exists and publishes the buffer after the commit.
pub(crate) async fn send_from_fold_in_tx(
    tx: &mut WriteTx,
    buffer: &mut EventBuffer,
    recipients: Vec<Recipient>,
    links: (impl Into<Option<TaskId>>, Option<ProposalId>),
    body: &MessageBody,
    now: Timestamp,
) -> Result<MessageView, MessageError> {
    write_notice(
        tx,
        buffer,
        (&Actor::System, recipients),
        links,
        body,
        (false, None),
        now,
    )
    .await
}

/// [`send_from_fold_in_tx`] for a message marked `no_reply`, which reaches a main agent in its digest of notices that need no action and any other recipient as any message.
pub(crate) async fn send_no_reply_from_fold_in_tx(
    tx: &mut WriteTx,
    buffer: &mut EventBuffer,
    recipients: Vec<Recipient>,
    links: (impl Into<Option<TaskId>>, Option<ProposalId>),
    body: &MessageBody,
    now: Timestamp,
) -> Result<MessageView, MessageError> {
    write_notice(
        tx,
        buffer,
        (&Actor::System, recipients),
        links,
        body,
        (true, None),
        now,
    )
    .await
}

/// Main stages the plan so human replies reach its author. Fold reports the decision.
pub(crate) async fn plan_notice_in_tx(
    tx: &mut WriteTx,
    buffer: &mut EventBuffer,
    author: Option<&WorkerName>,
    recipients: Vec<Recipient>,
    thread: Option<MessageId>,
    body: &MessageBody,
    now: Timestamp,
) -> Result<MessageId, MessageError> {
    let actor = author.map_or(Actor::System, worker_actor);
    let notice = write_notice(
        tx,
        buffer,
        (&actor, recipients),
        (None, None),
        body,
        (false, thread),
        now,
    )
    .await?;
    Ok(notice.thread)
}

async fn write_notice(
    tx: &mut WriteTx,
    buffer: &mut EventBuffer,
    (actor, recipients): (&Actor, Vec<Recipient>),
    links: (impl Into<Option<TaskId>>, Option<ProposalId>),
    body: &MessageBody,
    (no_reply, join): (bool, Option<MessageId>),
    now: Timestamp,
) -> Result<MessageView, MessageError> {
    let draft = Draft {
        actor,
        sender: &Sender::of(actor),
        task: links.0.into(),
        proposal: links.1,
        request: None,
        join,
        parent: None,
        body,
        choices: None,
        questions: None,
        asks_human: false,
        no_reply,
        lines: None,
        answers: None,
        relay: None,
        recipients,
        now,
    };
    write_message(tx, buffer, draft).await
}

/// A human's question to the worker `to` about `lines` of a version of `links.1`, or about the whole proposal, linked to the proposal and its task `links.0`.
pub(crate) struct AuthorQuestion<'a> {
    pub actor: &'a Actor,
    pub to: WorkerName,
    pub links: (TaskId, ProposalId),
    pub body: &'a MessageBody,
    /// `None` for a question about the whole proposal.
    pub lines: Option<MessageLines>,
    pub now: Timestamp,
}

/// Sends a question about lines of a proposal version, or about the whole proposal, inside the caller's transaction, as one message that starts its own thread. The worker is resolved as any other send resolves it. The caller publishes the buffer after the commit.
pub(crate) async fn ask_author_in_tx(
    tx: &mut WriteTx,
    buffer: &mut EventBuffer,
    question: AuthorQuestion<'_>,
) -> Result<MessageView, MessageError> {
    let sender = Sender::of(question.actor);
    let directory = messages::directory(tx.conn(), Vec::new()).await?;
    let recipients = resolve(&[Address::of_worker(&question.to)], &directory, &sender)
        .map_err(FoldError::from)?;
    let draft = Draft {
        actor: question.actor,
        sender: &sender,
        task: Some(question.links.0),
        proposal: Some(question.links.1),
        request: None,
        join: None,
        parent: None,
        body: question.body,
        choices: None,
        questions: None,
        asks_human: false,
        no_reply: false,
        lines: question.lines,
        answers: None,
        relay: None,
        recipients,
        now: question.now,
    };
    write_message(tx, buffer, draft).await
}

/// A worker's question to every human in `humans`, linked to `task`, with `choices` when the question offers them.
pub(crate) struct WorkerQuestion<'a> {
    pub humans: Vec<HumanName>,
    pub worker: &'a WorkerName,
    pub task: Option<TaskId>,
    pub body: &'a MessageBody,
    pub choices: Option<&'a MessageChoices>,
    /// The questions of a call that asks more than one, as one set.
    pub questions: Option<&'a QuestionSet>,
    pub now: Timestamp,
}

/// Sends a worker's question inside the caller's transaction. It stands in for the `AskUserQuestion` call that a headless worker cannot show to anyone. The caller publishes the buffer after the commit.
pub(crate) async fn ask_humans_in_tx(
    tx: &mut WriteTx,
    buffer: &mut EventBuffer,
    question: WorkerQuestion<'_>,
) -> Result<MessageView, MessageError> {
    let sender = Sender::Worker(question.worker.clone());
    let directory = messages::directory(tx.conn(), question.humans).await?;
    let recipients = resolve(&[Address::Humans], &directory, &sender).map_err(FoldError::from)?;
    let actor = worker_actor(question.worker);
    let draft = Draft {
        actor: &actor,
        sender: &sender,
        task: question.task,
        proposal: None,
        request: None,
        join: None,
        parent: None,
        body: question.body,
        choices: question.choices,
        questions: question.questions,
        asks_human: false,
        no_reply: false,
        lines: None,
        answers: None,
        relay: None,
        recipients,
        now: question.now,
    };
    write_message(tx, buffer, draft).await
}

/// The registered worker an agent sends through; a human or the system needs no row and gets `None`.
async fn require_sender(
    tx: &mut WriteTx,
    actor: &Actor,
) -> Result<Option<agents::WorkerRow>, MessageError> {
    let Actor::Agent(agent) = actor else {
        return Ok(None);
    };
    match actor_worker(tx.conn(), agent).await? {
        Some(worker) => Ok(Some(worker)),
        None => Err(worker_not_found().into()),
    }
}

async fn require_task(tx: &mut WriteTx, task: TaskId) -> Result<(), MessageError> {
    if tasks::fetch(tx.conn(), task).await?.is_none() {
        return Err(crate::services::tasks::task_missing(task).into());
    }
    Ok(())
}

/// The request's thread, which a new message about it joins; refused with `request_not_found` when the request does not exist.
async fn require_request(
    tx: &mut WriteTx,
    request: RequestId,
) -> Result<Option<MessageId>, MessageError> {
    if fold_store::tasks::requests::fetch(tx.conn(), request)
        .await?
        .is_none()
    {
        return Err(crate::services::tasks::request_missing(request).into());
    }
    Ok(messages::request_thread(tx.conn(), request).await?)
}

fn other_thread(request: RequestId, parent: MessageId) -> FoldError {
    FoldError::new(
        codes::INVALID_REQUEST,
        format!("{parent} is not in the thread of {request}"),
    )
    .with_details([
        ("reason", json!("request_thread")),
        ("request", json!(request.to_string())),
        ("reply_to", json!(parent.to_string())),
    ])
    .with_hint("call get_thread with the request to see its messages, then leave out reply_to to join the request's thread, or leave out request to reply")
}

pub(crate) fn message_not_found(message: MessageId) -> FoldError {
    FoldError::new(
        codes::MESSAGE_NOT_FOUND,
        format!("{message} does not exist"),
    )
    .with_hint("call get_inbox to see your messages")
}
