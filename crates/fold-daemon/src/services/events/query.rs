use fold_core::events::types;
use fold_core::{AgentName, Event, EventFilter, EventType, FoldError, ProposalId, TaskId, codes};
use fold_store::agents::WorkerRow;
use fold_store::events::{MessageWake, Reach};
use fold_store::{Store, StoreError, events};
use serde_json::json;
use thiserror::Error;

use super::EventBus;

/// The page size when a call names no `limit`.
pub const DEFAULT_LIMIT: u32 = 100;

/// The largest page one call returns; a larger `limit` is lowered to it.
pub const MAX_LIMIT: u32 = 500;

#[derive(Debug, Error)]
pub enum EventsError {
    #[error(transparent)]
    Fold(#[from] FoldError),
    #[error(transparent)]
    Store(#[from] StoreError),
}

/// A request for stored events as a transport receives it. The service parses it, so every transport refuses the same input with the same `invalid_event_filter`.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct EventQuery {
    /// Read after this `seq` and leave the cursor alone; `None` reads after the worker's cursor.
    pub after: Option<u64>,
    /// Exact declared event types; empty matches every type.
    pub types: Vec<String>,
    pub task: Option<String>,
    pub proposal: Option<String>,
    pub limit: Option<u32>,
}

/// Events in `seq` order and the `seq` to read after next time: the highest one returned, or the starting point when nothing matched.
#[derive(Debug, Clone, PartialEq)]
pub struct EventPage {
    pub events: Vec<Event>,
    pub next: u64,
}

fn invalid(message: impl Into<String>) -> FoldError {
    FoldError::new(codes::INVALID_EVENT_FILTER, message).with_hint("call get_events")
}

/// The parsed selection shared by `get_events` and `wait_for_events`.
pub(super) fn parse_filter(
    types: &[String],
    task: Option<&str>,
    proposal: Option<&str>,
) -> Result<EventFilter, FoldError> {
    let mut matched = Vec::new();
    for name in types {
        for event_type in event_types_of(name)? {
            if !matched.contains(&event_type) {
                matched.push(event_type);
            }
        }
    }
    let types = matched;
    let task = task
        .map(|id| id.parse::<TaskId>())
        .transpose()
        .map_err(|_| invalid("task is not a task id such as T-12"))?;
    let proposal = proposal
        .map(|id| id.parse::<ProposalId>())
        .transpose()
        .map_err(|_| invalid("proposal is not a proposal id such as P-3"))?;
    Ok(EventFilter {
        types,
        task,
        proposal,
    })
}

/// Names agents often guess for a declared event type, each with the type it means. An alias names one type whose meaning is the same, never a type that also fires for something else.
pub const EVENT_ALIASES: [(&str, EventType); 6] = [
    ("proposal.created", types::PROPOSAL_OPENED),
    ("proposal.updated", types::PROPOSAL_VERSION_ADDED),
    ("proposal.merged", types::PROPOSAL_INTEGRATED),
    ("task.done", types::TASK_COMPLETED),
    ("checks.completed", types::CHECKS_FINISHED),
    ("message.received", types::MESSAGE_SENT),
];

/// The declared types that one entry of `types` names: a declared type, `<domain>.*` for every declared type of that domain, or an alias of [`EVENT_ALIASES`]. Anything else, also a prefix that matches no declared type, is `invalid_event_filter` with the nearest declared types.
fn event_types_of(name: &str) -> Result<Vec<EventType>, FoldError> {
    if let Ok(declared) = EventType::parse(name) {
        return Ok(vec![declared]);
    }
    if let Some((_, declared)) = EVENT_ALIASES.iter().find(|(alias, _)| *alias == name) {
        return Ok(vec![*declared]);
    }
    if let Some(domain) = name.strip_suffix(".*") {
        let of_domain: Vec<EventType> = EventType::ALL
            .iter()
            .copied()
            .filter(|declared| {
                declared
                    .as_str()
                    .split_once('.')
                    .is_some_and(|(prefix, _)| prefix == domain)
            })
            .collect();
        if !of_domain.is_empty() {
            return Ok(of_domain);
        }
    }
    let declared = EventType::ALL.iter().map(|declared| declared.as_str());
    Err(invalid(
        "an event type in types is not declared, a <domain>.* prefix of declared types or a known alias",
    )
    .with_details([
        ("type", json!(name)),
        ("nearest", json!(nearest_name(name, declared.clone()))),
        (
            "closest",
            json!(nearest_names(name, declared, CLOSEST_TYPES)),
        ),
        ("declared_count", json!(EventType::ALL.len())),
    ]))
}

/// How many declared types an `invalid_event_filter` refusal lists in `closest`; the whole list has about 150.
pub const CLOSEST_TYPES: usize = 5;

/// The `count` candidates with the fewest single-character edits from `name`, closest first, in candidate order on a tie.
pub fn nearest_names<'a>(
    name: &str,
    candidates: impl Iterator<Item = &'a str>,
    count: usize,
) -> Vec<&'a str> {
    let mut ranked: Vec<(usize, &'a str)> = candidates
        .map(|candidate| (edit_distance(name, candidate), candidate))
        .collect();
    ranked.sort_by_key(|(distance, _)| *distance);
    ranked
        .into_iter()
        .take(count)
        .map(|(_, candidate)| candidate)
        .collect()
}

/// The candidate with the fewest single-character edits from `name`, the first one in candidate order on a tie; `None` only without candidates.
pub fn nearest_name<'a>(name: &str, candidates: impl Iterator<Item = &'a str>) -> Option<&'a str> {
    candidates.min_by_key(|candidate| edit_distance(name, candidate))
}

/// The Levenshtein distance between `a` and `b`, counted in chars.
fn edit_distance(a: &str, b: &str) -> usize {
    let b: Vec<char> = b.chars().collect();
    let mut row: Vec<usize> = (0..=b.len()).collect();
    for (i, left) in a.chars().enumerate() {
        let mut diagonal = row[0];
        row[0] = i + 1;
        for (j, right) in b.iter().enumerate() {
            let above = row[j + 1];
            row[j + 1] = if left == *right {
                diagonal
            } else {
                1 + diagonal.min(above).min(row[j])
            };
            diagonal = above;
        }
    }
    row[b.len()]
}

fn parse_limit(limit: Option<u32>) -> Result<usize, FoldError> {
    match limit {
        Some(0) => Err(invalid("limit must be at least 1")),
        Some(limit) => Ok(limit.min(MAX_LIMIT) as usize),
        None => Ok(DEFAULT_LIMIT as usize),
    }
}

/// One read-pool query: the events after `query.after` (0 when absent) that match the filter. It never touches a cursor.
pub async fn query(store: &Store, query: &EventQuery) -> Result<EventPage, EventsError> {
    let filter = parse_filter(
        &query.types,
        query.task.as_deref(),
        query.proposal.as_deref(),
    )?;
    let limit = parse_limit(query.limit)?;
    let after = query.after.unwrap_or(0);
    let events = events::read_after(store.read(), after, &filter, limit).await?;
    Ok(page(events, after))
}

/// Stored events newest first and the `before` of the next older page: the lowest `seq` returned, or `None` once the page reaches the first event.
#[derive(Debug, Clone, PartialEq)]
pub struct HistoryPage {
    pub events: Vec<Event>,
    pub before: Option<u64>,
}

/// The newest stored events with `seq < before` (every event when `before` is absent or past the newest one), newest first, at most `limit` ([`DEFAULT_LIMIT`] when absent, lowered to [`MAX_LIMIT`]). Stored events are numbered without holes, so the page is the range just below `before`, read with the same query as [`query`].
pub async fn history(
    store: &Store,
    before: Option<u64>,
    limit: Option<u32>,
) -> Result<HistoryPage, EventsError> {
    let limit = u64::try_from(parse_limit(limit)?).unwrap_or(u64::MAX);
    let past_newest = events::head_seq(store.read()).await?.saturating_add(1);
    let before = before.map_or(past_newest, |before| before.min(past_newest));
    let after = before.saturating_sub(1).saturating_sub(limit);
    let count = before.saturating_sub(1) - after;
    let mut events = events::read_after(
        store.read(),
        after,
        &EventFilter::default(),
        usize::try_from(count).unwrap_or(usize::MAX),
    )
    .await?;
    events.reverse();
    let before = events
        .last()
        .map(|oldest| oldest.seq)
        .filter(|oldest| *oldest > 1);
    Ok(HistoryPage { events, before })
}

/// The events after the worker's cursor (0 when it has none), and the cursor moved to the highest `seq` returned in the same write transaction. A query with an explicit `after` is [`query`] and leaves the cursor alone.
pub async fn read_since_cursor(
    store: &Store,
    worker: &WorkerRow,
    query: &EventQuery,
) -> Result<EventPage, EventsError> {
    if query.after.is_some() {
        return self::query(store, query).await;
    }
    let filter = parse_filter(
        &query.types,
        query.task.as_deref(),
        query.proposal.as_deref(),
    )?;
    let limit = parse_limit(query.limit)?;
    cursor_page(store, worker, &filter, limit, None, &[]).await
}

fn page(events: Vec<Event>, start: u64) -> EventPage {
    let next = events.last().map_or(start, |event| event.seq);
    EventPage { events, next }
}

/// Reads after the worker's stored cursor, keeps at most `limit` matching events and moves the cursor to the last one kept. With `recipients`, a sent message is kept only when a worker of the worker's agent receives it, and an acknowledgement only when a worker of the agent made it: acknowledging changes only the acknowledging worker's inbox. A `Some` wake inside it also keeps the sent messages its worker receives whatever the filter says, and with `recipients` the events of `wake_types` are kept whatever the filter says too. The page is one read-pool query; the single writer is taken only to move the cursor, and only while the cursor still stands where the read started, so two reads of one worker never return the same event. A read that lost that race reads again from where the other one left the cursor.
pub(super) async fn cursor_page(
    store: &Store,
    worker: &WorkerRow,
    filter: &EventFilter,
    limit: usize,
    recipients: Option<Option<MessageWake>>,
    wake_types: &[EventType],
) -> Result<EventPage, EventsError> {
    loop {
        let start = events::cursor(store.read(), worker.id).await?;
        let kept = if let Some(wake) = recipients {
            let reach = Reach {
                agent_id: worker.agent_id,
                message_types: &[types::MESSAGE_SENT],
                own_types: &[types::MESSAGE_ACKNOWLEDGED],
                wake,
                wake_types,
            };
            events::read_reaching(store.read(), start, filter, reach, limit).await?
        } else {
            events::read_after(store.read(), start, filter, limit).await?
        };
        let page = page(kept, start);
        if page.next == start {
            return Ok(page);
        }
        let moved = store
            .write(async |tx| events::move_cursor(tx, worker.id, start, page.next).await)
            .await?;
        if moved {
            return Ok(page);
        }
    }
}

/// The most new events the footer counts; a larger number shows as `100+`.
pub const NEW_EVENTS_CAP: u64 = 100;

/// Queries and cursors of one project's events. Reading never appends an event and never changes task state; the only write is the reading worker's cursor.
#[derive(Debug, Clone)]
pub struct EventService {
    store: Store,
    bus: EventBus,
}

impl EventService {
    pub fn new(store: Store, bus: EventBus) -> Self {
        Self { store, bus }
    }

    pub(super) fn store(&self) -> &Store {
        &self.store
    }

    pub(super) fn bus(&self) -> &EventBus {
        &self.bus
    }

    /// `get_events` for `worker`, after its own cursor.
    pub async fn get_events(
        &self,
        worker: &WorkerRow,
        query: &EventQuery,
    ) -> Result<EventPage, EventsError> {
        read_since_cursor(&self.store, worker, query).await
    }

    /// How many events after the worker's cursor concern its agent by the rule of `fold_core::concerns`, counted up to one more than [`NEW_EVENTS_CAP`]. A task worker or a reviewer counts none: fold pushes it what its work needs, and it never acted on the count. It only reads, in one read transaction, so building a footer never moves the cursor and never loads the events it counts.
    pub async fn new_event_count(
        &self,
        worker: &WorkerRow,
        agent: &AgentName,
    ) -> Result<u64, EventsError> {
        let mut tx = self.store.read().begin().await.map_err(StoreError::from)?;
        let standing = fold_store::agents::standing(&mut *tx, agent).await?;
        if standing.role.is_some_and(|role| !role.is_long_lived()) {
            return Ok(0);
        }
        let after = events::cursor(&mut *tx, worker.id).await?;
        let facts = events::agent_facts(&mut tx, worker.agent_id, agent).await?;
        let mut tasks = facts.claimed.clone();
        tasks.extend(facts.prerequisites.iter().copied());
        let mut proposals = facts.authored.clone();
        proposals.extend(facts.reviewing.iter().copied());
        let count = events::count_concerning(
            &mut *tx,
            after,
            agent,
            &tasks,
            &proposals,
            &[types::MAIN_ADVANCED],
            NEW_EVENTS_CAP + 1,
        )
        .await?;
        tx.commit().await.map_err(StoreError::from)?;
        Ok(count)
    }
}

#[cfg(test)]
mod tests {
    use fold_core::EventType;

    use super::{edit_distance, nearest_name, nearest_names};

    fn declared() -> impl Iterator<Item = &'static str> {
        EventType::ALL.iter().map(|declared| declared.as_str())
    }

    #[test]
    fn the_edit_distance_counts_inserts_deletes_and_changes() {
        assert_eq!(edit_distance("", ""), 0);
        assert_eq!(edit_distance("abc", ""), 3);
        assert_eq!(edit_distance("", "abc"), 3);
        assert_eq!(edit_distance("kitten", "sitting"), 3);
        assert_eq!(edit_distance("created", "opened"), 4);
        assert_eq!(edit_distance("created", "closed"), 4);
    }

    #[test]
    fn the_nearest_declared_type_is_the_closest_and_the_first_declared_on_a_tie() {
        assert_eq!(
            nearest_name("proposal.created", declared()),
            Some("proposal.opened")
        );
        assert_eq!(
            nearest_name("task.create", declared()),
            Some("task.created")
        );
        assert_eq!(
            nearest_name("worker.stalled", declared()),
            Some("worker.stalled")
        );
        assert_eq!(nearest_name("b", ["a", "c"].into_iter()), Some("a"));
        assert_eq!(nearest_name("x", std::iter::empty()), None);
    }

    #[test]
    fn the_nearest_names_are_the_closest_first_and_in_candidate_order_on_a_tie() {
        let names = ["abcd", "abd", "abc", "zzzz", "ab"].into_iter();
        assert_eq!(nearest_names("abc", names, 3), vec!["abc", "abcd", "abd"]);
        assert_eq!(nearest_names("x", ["a"].into_iter(), 5), vec!["a"]);
        let closest = nearest_names("proposal.created", declared(), 5);
        assert_eq!(closest.len(), 5);
        assert_eq!(closest[0], "proposal.opened");
    }
}
