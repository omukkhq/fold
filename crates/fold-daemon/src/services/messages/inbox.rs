use std::collections::BTreeSet;

use fold_core::carry::{CarriedLines, CarriedMessage, carry};
use fold_core::events::types;
use fold_core::{
    Actor, AddressedAs, AgentActor, AgentName, Choice, FoldError, MessageId, NewEvent, ProposalId,
    RequestId, Sender, TaskId, Timestamp, WorkerName, codes, policy,
};
use fold_store::agents::WorkerRow;
use fold_store::messages::{self, InboxRow, MessageLines};
use fold_store::reviews::{self, ProposalState};
use fold_store::{SqliteConnection, Store, StoreError, WriteTx, agents};
use serde_json::json;

use super::{MessageError, MessageService, MessageView, message_not_found};
use crate::services::agents::reviewer::ReviewGuard;
use crate::services::agents::{actor_worker, worker_not_found};
use crate::services::events::EventBuffer;
#[cfg(feature = "failpoints")]
use crate::services::fired;

/// What one `acknowledge_all` call did, both lists in message number order.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Acknowledged {
    /// The messages this call marked read.
    pub acknowledged: Vec<MessageId>,
    /// The given ids that were read before the call: a push, a wait or `get_thread` that gives a message whole marks it read, so the call was not needed for them.
    pub already_read: Vec<MessageId>,
}

/// One unacknowledged message of a worker's inbox.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct InboxItem {
    pub id: MessageId,
    pub thread: MessageId,
    pub reply_to: Option<MessageId>,
    pub sender: Sender,
    /// The worker whose row this is.
    pub to: WorkerName,
    pub addressed_as: AddressedAs,
    pub task: Option<TaskId>,
    pub proposal: Option<ProposalId>,
    pub request: Option<RequestId>,
    pub body: String,
    pub sent_at: Timestamp,
    /// The first time an inbox returned the row.
    pub delivered_at: Timestamp,
    /// The options of a multiple-choice question; empty for any other message.
    pub choices: Vec<Choice>,
    /// The short header of a multiple-choice question.
    pub header: Option<String>,
    /// The sender marked the message as asking a human for an answer.
    pub asks_human: bool,
    /// The lines of a version of the message's proposal that the message asks about.
    pub lines: Option<MessageLines>,
}

fn item(row: InboxRow, now: Timestamp) -> InboxItem {
    let message = row.message;
    InboxItem {
        id: message.id,
        thread: message.thread,
        reply_to: message.reply_to,
        sender: message.sender,
        to: row.worker,
        addressed_as: row.addressed_as,
        task: message.task,
        proposal: message.proposal,
        request: message.request,
        body: message.body,
        sent_at: message.created_at,
        delivered_at: row.delivered_at.unwrap_or(now),
        choices: message.choices,
        header: message.header,
        asks_human: message.asks_human,
        lines: message.lines,
    }
}

impl MessageService {
    /// The acting worker's unacknowledged rows in message number order. The same write transaction sets `delivered_at` on the rows that had none, so a returned row is always marked delivered and a marked row was always returned. Reading never acknowledges: the rows come back on every call until `acknowledge`. A worker whose owed work is held gets no note of that work (see [`is_owed_work_note`]), and its row stays undelivered for the resume after its stop.
    pub async fn inbox(&self, actor: &Actor) -> Result<Vec<InboxItem>, MessageError> {
        self.authorized_inbox(actor, None).await
    }

    pub(crate) async fn authorized_inbox(
        &self,
        actor: &Actor,
        review: Option<&ReviewGuard>,
    ) -> Result<Vec<InboxItem>, MessageError> {
        let agent = policy::can_use_inbox(actor).map_err(FoldError::from)?;
        let now = self.clock.now();
        self.store
            .write(async |tx| {
                if let Some(review) = review {
                    review.check_actor(tx.conn(), actor).await?;
                }
                let worker = acting_worker(tx, agent).await?;
                let mut rows = messages::inbox(tx.conn(), &[worker.id]).await?;
                if let Some(review) = review {
                    rows.retain(|row| {
                        row.message
                            .proposal
                            .is_none_or(|id| id == review.proposal())
                    });
                }
                let name = worker.name.agent();
                if self.holds_owed_work(&name) {
                    rows = without_owed_work(tx.conn(), &name, rows).await?;
                }
                let undelivered: Vec<i64> = rows
                    .iter()
                    .filter(|row| row.delivered_at.is_none())
                    .map(|row| row.row)
                    .collect();
                messages::mark_delivered(tx, &undelivered, now).await?;
                #[cfg(feature = "failpoints")]
                fail::fail_point!("inbox_after_delivery", |_| Err(MessageError::from(fired(
                    "inbox_after_delivery"
                ))));
                if let Some(review) = review {
                    review.check_live()?;
                }
                Ok(rows.into_iter().map(|row| item(row, now)).collect())
            })
            .await
    }

    /// Acknowledges the acting worker's row of `message`, or with `up_to` every unacknowledged row of that worker up to it, and returns the ids this call changed. A row acknowledged before keeps its time, so a repeat changes nothing and appends no event. A message the worker did not receive is `message_not_found`.
    pub async fn acknowledge(
        &self,
        actor: &Actor,
        message: MessageId,
        up_to: bool,
    ) -> Result<Vec<MessageId>, MessageError> {
        Ok(self
            .acknowledge_all(actor, &[message], up_to)
            .await?
            .acknowledged)
    }

    /// [`Self::acknowledge`] for several messages in one transaction: a message the worker did not receive refuses the whole call and acknowledges nothing. The ids come back in message number order.
    pub async fn acknowledge_all(
        &self,
        actor: &Actor,
        targets: &[MessageId],
        up_to: bool,
    ) -> Result<Acknowledged, MessageError> {
        self.acknowledge_authorized(actor, targets, up_to, None)
            .await
    }

    pub(crate) async fn acknowledge_authorized(
        &self,
        actor: &Actor,
        targets: &[MessageId],
        up_to: bool,
        review: Option<&ReviewGuard>,
    ) -> Result<Acknowledged, MessageError> {
        let agent = policy::can_use_inbox(actor).map_err(FoldError::from)?;
        let now = self.clock.now();
        let mut buffer = EventBuffer::new();
        let acknowledged = self
            .store
            .write(async |tx| {
                if let Some(review) = review {
                    review.check_actor(tx.conn(), actor).await?;
                    if up_to {
                        return Err(FoldError::new(
                            codes::INVALID_REQUEST,
                            "a pinned acknowledgement needs exact message ids",
                        )
                        .with_hint("give the ids read through get_inbox and omit up_to")
                        .into());
                    }
                }
                let worker = acting_worker(tx, agent).await?;
                let mut ids = BTreeSet::new();
                for message in targets {
                    if let Some(review) = review
                        && messages::find(tx.conn(), *message)
                            .await?
                            .and_then(|row| row.proposal)
                            .is_some_and(|id| id != review.proposal())
                    {
                        return Err(message_not_found(*message).into());
                    }
                    let changed = messages::acknowledge(tx, worker.id, *message, up_to, now)
                        .await?
                        .ok_or_else(|| message_not_found(*message))?;
                    ids.extend(changed);
                }
                let ids: Vec<MessageId> = ids.into_iter().collect();
                append_acknowledged(tx, &mut buffer, actor, &ids, now).await?;
                if let Some(review) = review {
                    review.check_live()?;
                }
                Ok::<_, MessageError>(ids)
            })
            .await?;
        self.bus.publish(buffer);
        let already_read = targets
            .iter()
            .copied()
            .filter(|target| acknowledged.binary_search(target).is_err())
            .collect::<BTreeSet<_>>()
            .into_iter()
            .collect();
        Ok(Acknowledged {
            acknowledged,
            already_read,
        })
    }

    /// Marks the thread that `message` belongs to read for the acting human: their unacknowledged recipient rows of its messages take this time, and `message.acknowledged` names them. Returns the ids this call changed; a repeat changes nothing and appends no event. Another recipient's rows never change.
    pub async fn mark_read(
        &self,
        actor: &Actor,
        message: MessageId,
    ) -> Result<Vec<MessageId>, MessageError> {
        let human = policy::can_mark_read(actor).map_err(FoldError::from)?;
        let now = self.clock.now();
        let mut buffer = EventBuffer::new();
        let read = self
            .store
            .write(async |tx| {
                let head = messages::find(tx.conn(), message)
                    .await?
                    .ok_or_else(|| message_not_found(message))?;
                let ids = messages::acknowledge_human(tx, human, head.thread, None, now).await?;
                append_acknowledged(tx, &mut buffer, actor, &ids, now).await?;
                Ok::<_, MessageError>(ids)
            })
            .await?;
        self.bus.publish(buffer);
        Ok(read)
    }

    /// What the Stop hook of `agent` gets: how many messages that another sender sent to its worker are unacknowledged, without those that wait in a main agent's digest (see [`without_digest`]), and the text that carries those of them that no inbox, notice or wait has shown yet, as many as fit. A message the worker sent itself is in neither. A stop keeps the turn going at most once for a message the agent has seen: when every unacknowledged message has been shown and an earlier stop already named it, the answer is empty, and a new message, or one no stop or read has shown yet, makes it name them all again. Nothing is marked: the hook may not get the answer to its session in time, so it reports the ids it used with [`MessageService::mark_carried`].
    pub async fn carry_for_stop(&self, agent: &AgentName) -> Result<StopCarry, MessageError> {
        let mut conn = self
            .store
            .read()
            .acquire()
            .await
            .map_err(StoreError::from)?;
        let Some(row) = agents::find_agent(&mut *conn, agent).await? else {
            return Err(FoldError::new(
                codes::AGENT_NOT_REGISTERED,
                format!("agent {agent} is not registered"),
            )
            .with_hint("call register_agent")
            .into());
        };
        let Some(worker) = agents::main_worker(&mut *conn, row.id).await? else {
            return Ok(StopCarry::default());
        };
        let mut from_others = messages::inbox(&mut conn, &[worker.id]).await?;
        from_others.retain(|row| !sent_to_itself(row));
        from_others = without_digest(&mut conn, &worker, from_others).await?;
        if self.holds_owed_work(agent) {
            from_others = without_owed_work(&mut conn, agent, from_others).await?;
        }
        if from_others
            .iter()
            .all(|row| row.delivered_at.is_some() && row.stop_named_at.is_some())
        {
            return Ok(StopCarry::default());
        }
        let unread = from_others.len() as u64;
        let named = from_others.iter().map(|row| row.message.id).collect();
        let rows = to_carry(&mut conn, &worker, from_others).await?;
        let Some(head) = new_messages_head(&rows) else {
            return Ok(StopCarry {
                unread,
                named,
                ..StopCarry::default()
            });
        };
        let carried = carry_rows(&head, &rows);
        Ok(StopCarry {
            unread,
            text: Some(carried.text),
            messages: carried.messages.into_iter().map(|(id, _)| id).collect(),
            named,
        })
    }

    /// Marks `agent`'s rows of `carried` delivered, as an inbox read does, and its rows of `named` named by a stop, once the Stop hook has given its reason to the session. Rows read or acknowledged since keep their times; an id the agent has no unacknowledged row of is skipped. Returns how many rows it marked delivered.
    pub async fn mark_carried(
        &self,
        agent: &AgentName,
        carried: &[MessageId],
        named: &[MessageId],
    ) -> Result<u64, MessageError> {
        let now = self.clock.now();
        self.store
            .write(async |tx| {
                let Some(worker) = agent_worker(tx.conn(), agent).await? else {
                    return Ok(0);
                };
                let inbox = messages::inbox(tx.conn(), &[worker.id]).await?;
                let rows: Vec<i64> = inbox
                    .iter()
                    .filter(|row| row.delivered_at.is_none() && carried.contains(&row.message.id))
                    .map(|row| row.row)
                    .collect();
                messages::mark_delivered(tx, &rows, now).await?;
                let stopped: Vec<i64> = inbox
                    .iter()
                    .filter(|row| named.contains(&row.message.id))
                    .map(|row| row.row)
                    .collect();
                messages::mark_stop_named(tx, &stopped, now).await?;
                Ok::<_, MessageError>(rows.len() as u64)
            })
            .await
    }

    /// The text of a wait that a message ended: the messages to `worker` that nothing has shown yet, or `None` when there is none. The carried rows are marked delivered in the same transaction.
    pub async fn carry_for_wait(&self, worker: &WorkerRow) -> Result<Option<String>, MessageError> {
        let now = self.clock.now();
        let hold = self.holds_owed_work(&worker.name.agent());
        self.store
            .write(async |tx| carry_in_tx(tx, worker, hold, now).await)
            .await
    }

    /// Whether the push targets hold the owed work of `agent`, whose worker answers beyond the worker limits (see [`crate::push::PushTargets::hold_owed_work`]).
    fn holds_owed_work(&self, agent: &AgentName) -> bool {
        self.push
            .as_ref()
            .is_some_and(|push| push.holds_owed_work(agent))
    }

    /// [`MessageService::thread`] for `actor`: an agent has read each message of the thread whole, so its worker's rows of them count as read, as [`mark_read_in_full`] marks them. A human or fold reads without marking.
    pub async fn read_thread(
        &self,
        actor: &Actor,
        message: MessageId,
    ) -> Result<Vec<MessageView>, MessageError> {
        let views = self.thread(message).await?;
        self.mark_shown(actor, &views).await?;
        Ok(views)
    }

    /// The thread a reader names by a message of it, by a request whose clarification thread it is, or by both, read as [`MessageService::read_thread`] and [`MessageService::read_request_thread`] read it. Both name one thread only when that message lies in the request's clarification thread; otherwise, and when neither is given, the read is `invalid_request`.
    pub async fn read_named_thread(
        &self,
        actor: &Actor,
        thread: Option<MessageId>,
        request: Option<RequestId>,
    ) -> Result<Vec<MessageView>, MessageError> {
        match (thread, request) {
            (Some(message), None) => self.read_thread(actor, message).await,
            (None, Some(request)) => self.read_request_thread(actor, request).await,
            (Some(message), Some(request)) => {
                let views = self.thread(message).await?;
                if views.first().and_then(|view| view.request) != Some(request) {
                    return Err(FoldError::new(
                        codes::INVALID_REQUEST,
                        format!("{message} is not in the clarification thread of {request}"),
                    )
                    .with_details([
                        ("reason", json!("thread_request_mismatch")),
                        ("thread", json!(message.to_string())),
                        ("request", json!(request.to_string())),
                    ])
                    .with_hint("call get_thread with the thread alone or the request alone")
                    .into());
                }
                self.mark_shown(actor, &views).await?;
                Ok(views)
            }
            (None, None) => Err(
                FoldError::new(codes::INVALID_REQUEST, "give thread or request")
                    .with_hint(
                        "call get_thread with a thread such as m-31 or a request such as RQ-4",
                    )
                    .into(),
            ),
        }
    }

    /// [`MessageService::request_thread`]'s messages for `actor`, marked read as [`MessageService::read_thread`] marks them; empty when nobody wrote about the request yet.
    pub async fn read_request_thread(
        &self,
        actor: &Actor,
        request: RequestId,
    ) -> Result<Vec<MessageView>, MessageError> {
        let views = self
            .request_thread(request)
            .await?
            .map(|thread| thread.messages)
            .unwrap_or_default();
        self.mark_shown(actor, &views).await?;
        Ok(views)
    }

    async fn mark_shown(&self, actor: &Actor, views: &[MessageView]) -> Result<(), MessageError> {
        let Actor::Agent(agent) = actor else {
            return Ok(());
        };
        let shown: Vec<MessageId> = views.iter().map(|view| view.id).collect();
        if shown.is_empty() {
            return Ok(());
        }
        let now = self.clock.now();
        self.store
            .write(async |tx| {
                let worker = acting_worker(tx, agent).await?;
                mark_read_in_full(tx, worker.id, &shown, now).await?;
                Ok::<_, MessageError>(())
            })
            .await
    }

    /// The time on this service's clock, which a wait records as its start.
    pub fn now(&self) -> Timestamp {
        self.clock.now()
    }

    /// [`unread_count`] for this service's project, without the notes of owed work that a held `agent` does not get (see [`is_owed_work_note`]).
    pub async fn unread_count(
        &self,
        agent_id: i64,
        agent: &AgentName,
    ) -> Result<u64, MessageError> {
        let count = unread_count(&self.store, agent_id).await?;
        if !self.holds_owed_work(agent) {
            return Ok(count);
        }
        let mut conn = self
            .store
            .read()
            .acquire()
            .await
            .map_err(StoreError::from)?;
        let Some(worker) = agent_worker(&mut conn, agent).await? else {
            return Ok(count);
        };
        let rows = messages::inbox(&mut conn, &[worker.id]).await?;
        let all = rows.len();
        let shown = without_owed_work(&mut conn, agent, rows).await?.len();
        Ok(count.saturating_sub(u64::try_from(all - shown).unwrap_or(u64::MAX)))
    }
}

/// The unacknowledged rows of the worker of the agent `agent_id`, read from the read pool: the unread part of the footer.
pub async fn unread_count(store: &Store, agent_id: i64) -> Result<u64, MessageError> {
    Ok(messages::unread_count(store.read(), agent_id).await?)
}

/// Records that a notice reached a session or the worker process of `agent` at `now`: `pushed_at` on the agent's rows of each of `pushed`, the message the notice is about and the messages it carried, where they have none, `delivered_at` on the rows `carried`, as an inbox read marks them, and the acknowledgement of the worker's rows of `read`, the messages the notice gave in full. Returns the messages whose rows got `pushed_at` here. It appends no stored event, as reading an inbox appends none; the caller sends a live `message.pushed` for each after the commit.
pub(crate) async fn record_pushed(
    store: &Store,
    agent: &AgentName,
    pushed: &[MessageId],
    carried: &[i64],
    read: &[MessageId],
    now: Timestamp,
) -> Result<Vec<MessageId>, MessageError> {
    Ok(store
        .write(async |tx| {
            // The route may have changed since the push was prepared. An omp
            // reviewer's pointer is not a receipt, including a restart's message turn.
            if agents::routes::is_omp_reviewer(tx.conn(), agent).await? {
                return Ok(Vec::new());
            }
            messages::mark_delivered(tx, carried, now).await?;
            if !read.is_empty()
                && let Some(worker) = agent_worker(tx.conn(), agent).await?
            {
                mark_read_in_full(tx, worker.id, read, now).await?;
            }
            let mut first = Vec::new();
            for message in pushed {
                if messages::mark_pushed(tx, *message, agent, now).await? > 0 {
                    first.push(*message);
                }
            }
            Ok::<_, StoreError>(first)
        })
        .await?)
}

/// The unread count the Stop hook blocks on, its text and the messages the text carries, which count as delivered once the hook reports that it used them.
#[derive(Default)]
pub struct StopCarry {
    pub unread: u64,
    pub text: Option<String>,
    pub messages: Vec<MessageId>,
    /// Every unacknowledged message the stop keeps the turn going for, which no later stop names again once the hook reports it with [`MessageService::mark_carried`].
    pub named: Vec<MessageId>,
}

/// What a wake carries: its text, the recipient rows of the messages in it, which count as delivered once the text reaches the agent, the messages it gives in full, which count as read once the agent has read the text (for a worker's stdin, once the model answered the turn that carried it; see [`crate::push::Receipt`]), and each message with its thread.
pub(crate) struct CarriedInbox {
    pub text: String,
    pub rows: Vec<i64>,
    pub read: Vec<MessageId>,
    pub messages: Vec<(MessageId, MessageId)>,
}

/// The push notice `head` with the messages to the worker of `agent` that nothing has shown yet, as many as fit after it, read from the read pool. Nothing is marked: the push marks the rows once the notice gets through. An unknown agent has none. For a notice about the message `about`, `None` when nothing has that message left to show: an earlier notice, wait or inbox read showed it, and a head that names it must never carry only newer messages, whose own notices then find nothing to carry.
pub(crate) async fn carry_for_push(
    store: &Store,
    agent: &AgentName,
    head: &str,
    about: Option<MessageId>,
    hold_owed_work: bool,
) -> Result<Option<CarriedInbox>, MessageError> {
    let mut conn = store.read().acquire().await.map_err(StoreError::from)?;
    let Some(worker) = agent_worker(&mut conn, agent).await? else {
        return Ok(about.is_none().then(|| carry_rows(head, &[])));
    };
    let mut inbox = messages::inbox(&mut conn, &[worker.id]).await?;
    if hold_owed_work {
        inbox = without_owed_work(&mut conn, agent, inbox).await?;
    }
    let rows = to_carry(&mut conn, &worker, inbox).await?;
    if about.is_some_and(|about| !rows.iter().any(|row| row.message.id == about)) {
        return Ok(None);
    }
    Ok(Some(carry_rows(head, &rows)))
}

/// Whether a message from `sender` linked to `proposal` is fold's own note of work that the proposal owes `agent` now: the open proposal is the agent's, and its changes are requested or its integration checks failed. A worker that fold started beyond the worker limits only to answer is not told of it; the message stays unread, and the resume that fold owes the worker after its stop tells the work.
pub(crate) async fn is_owed_work_note(
    conn: &mut SqliteConnection,
    agent: &AgentName,
    sender: &Sender,
    proposal: Option<ProposalId>,
) -> Result<bool, StoreError> {
    let (Sender::Fold, Some(proposal)) = (sender, proposal) else {
        return Ok(false);
    };
    Ok(reviews::get_proposal(&mut *conn, proposal)
        .await?
        .is_some_and(|row| {
            row.state == ProposalState::Open
                && row.author.agent() == *agent
                && (row.changes_requested || row.checks_failed)
        }))
}

/// `rows` of `agent`'s inbox without fold's notes of owed work (see [`is_owed_work_note`]).
async fn without_owed_work(
    conn: &mut SqliteConnection,
    agent: &AgentName,
    rows: Vec<InboxRow>,
) -> Result<Vec<InboxRow>, StoreError> {
    let mut kept = Vec::with_capacity(rows.len());
    for row in rows {
        if !is_owed_work_note(conn, agent, &row.message.sender, row.message.proposal).await? {
            kept.push(row);
        }
    }
    Ok(kept)
}

/// How many messages to `agent` that another sender sent no inbox, notice or wait has shown yet, without fold's notes of owed work: what a worker that fold started beyond the worker limits only to answer still has to read.
pub(crate) async fn unshown_without_owed_work(
    store: &Store,
    agent: &AgentName,
) -> Result<usize, StoreError> {
    let mut conn = store.read().acquire().await.map_err(StoreError::from)?;
    let Some(worker) = agent_worker(&mut conn, agent).await? else {
        return Ok(0);
    };
    let inbox = messages::inbox(&mut conn, &[worker.id]).await?;
    let unshown = undelivered(inbox);
    Ok(without_owed_work(&mut conn, agent, unshown).await?.len())
}

/// The one worker of `agent`, or `None` for an agent the project does not know.
async fn agent_worker(
    conn: &mut SqliteConnection,
    agent: &AgentName,
) -> Result<Option<WorkerRow>, StoreError> {
    let Some(row) = agents::find_agent(&mut *conn, agent).await? else {
        return Ok(None);
    };
    agents::main_worker(&mut *conn, row.id).await
}

async fn carry_in_tx(
    tx: &mut WriteTx,
    worker: &WorkerRow,
    hold_owed_work: bool,
    now: Timestamp,
) -> Result<Option<String>, MessageError> {
    let mut inbox = messages::inbox(tx.conn(), &[worker.id]).await?;
    if hold_owed_work {
        inbox = without_owed_work(tx.conn(), &worker.name.agent(), inbox).await?;
    }
    let rows = to_carry(tx.conn(), worker, inbox).await?;
    let Some(head) = new_messages_head(&rows) else {
        return Ok(None);
    };
    let carried = carry_rows(&head, &rows);
    messages::mark_delivered(tx, &carried.rows, now).await?;
    mark_read_in_full(tx, worker.id, &carried.read, now).await?;
    Ok(Some(carried.text))
}

/// The first sentence of a wake that has no event of its own, or `None` without a message.
fn new_messages_head(rows: &[InboxRow]) -> Option<String> {
    match rows.len() {
        0 => None,
        1 => Some("fold: 1 new message.".to_owned()),
        count => Some(format!("fold: {count} new messages.")),
    }
}

/// The rows of `inbox`, the unacknowledged rows of `worker`, that a push, a wait or the Stop hook carries, by the rule of [`undelivered`] and without the rows of [`without_digest`].
async fn to_carry(
    conn: &mut SqliteConnection,
    worker: &WorkerRow,
    inbox: Vec<InboxRow>,
) -> Result<Vec<InboxRow>, StoreError> {
    Ok(undelivered(without_digest(conn, worker, inbox).await?))
}

/// Excludes digest notices and direct conversation turns from generic wakes.
/// The supervisor dispatches direct sends individually, even after an inbox read.
async fn without_digest(
    conn: &mut SqliteConnection,
    worker: &WorkerRow,
    inbox: Vec<InboxRow>,
) -> Result<Vec<InboxRow>, StoreError> {
    let main = agents::standing(&mut *conn, &worker.name.agent())
        .await?
        .holds_main;
    Ok(inbox
        .into_iter()
        .filter(|row| !(main && (row.message.no_reply || row.main_conversation)))
        .collect())
}

/// [`unread_count`] without the rows of [`without_digest`]: the unread messages that need a turn of the agent with the row id `agent_id`.
pub(crate) async fn unread_needing_turn(
    conn: &mut SqliteConnection,
    agent_id: i64,
) -> Result<u64, StoreError> {
    let Some(worker) = agents::main_worker(&mut *conn, agent_id).await? else {
        return Ok(0);
    };
    let inbox = messages::inbox(&mut *conn, &[worker.id]).await?;
    Ok(without_digest(conn, &worker, inbox).await?.len() as u64)
}

/// How many messages to `agent` that need a turn no inbox, notice or wait has shown yet, without the rows of [`without_digest`]. An unknown agent has none.
pub(crate) async fn undelivered_needing_turn(
    store: &Store,
    agent: &AgentName,
) -> Result<usize, StoreError> {
    let mut conn = store.read().acquire().await.map_err(StoreError::from)?;
    let Some(worker) = agent_worker(&mut conn, agent).await? else {
        return Ok(0);
    };
    let inbox = messages::inbox(&mut conn, &[worker.id]).await?;
    Ok(without_digest(&mut conn, &worker, inbox)
        .await?
        .iter()
        .filter(|row| row.delivered_at.is_none())
        .count())
}

/// A wake carries only the rows no inbox, notice or wait has shown: a delivered message that waits for its acknowledgement, such as fold's note of an integration, would fill the text before the message that caused the wake. A message its reader sent itself is never carried back to it.
fn undelivered(rows: Vec<InboxRow>) -> Vec<InboxRow> {
    rows.into_iter()
        .filter(|row| row.delivered_at.is_none() && !sent_to_itself(row))
        .collect()
}

/// A message its reader sent itself, such as a note for its next session: no wake carries it and it never keeps a turn going, while the inbox and the footer count it like any other.
fn sent_to_itself(row: &InboxRow) -> bool {
    matches!(&row.message.sender, Sender::Worker(sender) if *sender == row.worker)
}

/// One entry per row of one worker's inbox, in its order.
fn carry_rows(head: &str, rows: &[InboxRow]) -> CarriedInbox {
    let entries: Vec<CarriedMessage<'_>> = rows
        .iter()
        .map(|row| {
            let message = &row.message;
            CarriedMessage {
                id: message.id,
                sender: message.sender.to_string(),
                reply_to: message.reply_to,
                task: message.task,
                proposal: message.proposal,
                request: message.request,
                body: &message.body,
                lines: message
                    .lines
                    .as_ref()
                    .zip(message.proposal)
                    .map(|(lines, proposal)| CarriedLines {
                        proposal,
                        version: lines.version,
                        path: &lines.path,
                        side: lines.side.as_str(),
                        start_line: lines.start_line,
                        end_line: lines.end_line,
                        excerpt: &lines.excerpt,
                        excerpt_cut: lines.excerpt_cut,
                    }),
                choices: message
                    .choices
                    .iter()
                    .map(|choice| choice.label.as_str())
                    .collect(),
            }
        })
        .collect();
    let carried = carry(head, &entries);
    let rows = &rows[..carried.count];
    let whole = if carried.cut { &rows[1..] } else { rows };
    CarriedInbox {
        text: carried.text,
        rows: rows.iter().map(|row| row.row).collect(),
        read: whole.iter().map(|row| row.message.id).collect(),
        messages: rows
            .iter()
            .map(|row| (row.message.id, row.message.thread))
            .collect(),
    }
}

/// Acknowledges the rows of the worker `worker_id` of `read`, the messages a wake gave in full: the agent has read them, so neither the footer nor the Stop hook counts them. A cut message stays unread until `acknowledge_message` or `get_thread`. It appends no `message.acknowledged`: the reader did not act, and the event would end the reader's own wait and count as the answer of a worker that fold started for a message.
async fn mark_read_in_full(
    tx: &mut WriteTx,
    worker_id: i64,
    read: &[MessageId],
    now: Timestamp,
) -> Result<(), StoreError> {
    for message in read {
        messages::acknowledge(tx, worker_id, *message, false, now).await?;
    }
    Ok(())
}

async fn acting_worker(tx: &mut WriteTx, agent: &AgentActor) -> Result<WorkerRow, MessageError> {
    Ok(actor_worker(tx.conn(), agent)
        .await?
        .ok_or_else(worker_not_found)?)
}

/// Appends `message.acknowledged` for the ids a call changed; nothing when none changed. The event names the newest message it covers; `wait_for_events` returns it only to the acknowledging worker's agent, whose inbox it changed.
pub(super) async fn append_acknowledged(
    tx: &mut WriteTx,
    buffer: &mut EventBuffer,
    actor: &Actor,
    ids: &[MessageId],
    now: Timestamp,
) -> Result<(), MessageError> {
    if let Some(newest) = ids.last() {
        let event = NewEvent::new(types::MESSAGE_ACKNOWLEDGED, actor.event_actor())?
            .message(*newest)
            .data(json!({
                "ids": ids.iter().map(ToString::to_string).collect::<Vec<_>>(),
            }))?;
        buffer.append(tx, &event, now).await?;
    }
    Ok(())
}
