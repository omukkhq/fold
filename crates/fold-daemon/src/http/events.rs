use std::borrow::Cow;
use std::time::Duration;

use axum::Json;
use axum::extract::State;
use axum::http::request::Parts;
use axum::response::sse::{self, KeepAlive, Sse};
use fold_core::events::{Event, EventType, types};
use fold_core::{LiveEvent, Presence, ProposalId, RevisionId, TaskId, Timestamp, WorkspaceId};
use futures_util::{Stream, StreamExt as _};
use serde::{Deserialize, Serialize};
use utoipa::openapi::schema::{ObjectBuilder, SchemaType, Type};
use utoipa::openapi::{RefOr, Schema};
use utoipa::{IntoParams, PartialSchema, ToSchema};
use utoipa_axum::router::OpenApiRouter;
use utoipa_axum::routes;

use super::actor::cookie;
use super::agents::PresenceState;
use super::auth::SESSION_COOKIE;
use super::error::{ApiError, ApiQuery, ErrorEnvelope};
use super::{Project, Transport};
use crate::daemon::AppState;
pub use crate::live::{
    ActivityState, ChangeKind, ChangedFile, CheckpointSummary, LiveActivity, LiveCall,
    LiveCheckRun, LiveWorkspace,
};
use crate::services::events::{self, Feed, FeedItem, HistoryPage, parse_last_event_id};
use crate::services::projects;

/// A comment line this often keeps proxies from closing a quiet stream; the web client counts the stream dead after three missed periods.
const KEEP_ALIVE: Duration = Duration::from_secs(15);

pub fn routes() -> OpenApiRouter<AppState> {
    OpenApiRouter::new()
        .routes(routes!(stream_events))
        .routes(routes!(list_event_history))
}

/// The project's events as Server-Sent Events: every stored event after `Last-Event-ID`, then one `snapshot` of the live workspaces, then each stored and live event as it happens. A stored event's frame carries its `seq` as the SSE `id`; live and snapshot frames carry none, so the browser keeps the last stored `seq`. Live frames a client has not read yet collapse to the newest per workspace and per agent. A client that falls more than the bus capacity behind has its stream ended and reconnects with its last id. Over TCP the stream ends at the first keep-alive period after its session is signed out, revoked or expired, and the reconnect gets `auth_required`.
#[utoipa::path(
    get,
    path = "/api/v1/projects/{slug}/events",
    operation_id = "stream_events",
    params(
        ("slug" = String, Path, description = "The project slug"),
        ("Last-Event-ID" = Option<String>, Header, description = "The `seq` of the last stored event the client applied. Without it the stream starts at the snapshot and sends no older event."),
    ),
    responses(
        (status = 200, description = "The event stream; the `data` of every frame is one `EventEnvelope`", content_type = "text/event-stream", body = EventEnvelope),
        (status = 400, description = "`invalid_last_event_id`: `Last-Event-ID` is not a number or is above the newest event of the project", body = ErrorEnvelope),
        (status = 404, description = "`project_not_found`: the slug is not registered", body = ErrorEnvelope),
        (status = 503, description = "The project failed to open", body = ErrorEnvelope),
        (status = 500, description = "Internal error", body = ErrorEnvelope),
    )
)]
pub async fn stream_events(
    State(state): State<AppState>,
    Project(handle): Project,
    parts: Parts,
) -> Result<Sse<impl Stream<Item = Result<sse::Event, axum::Error>>>, ApiError> {
    let headers = &parts.headers;
    let session = (parts.extensions.get::<Transport>() != Some(&Transport::Socket))
        .then(|| cookie(headers, SESSION_COOKIE))
        .flatten();
    let last_event_id = headers
        .get("last-event-id")
        .map(|value| parse_last_event_id(value.as_bytes()))
        .transpose()?;
    let feed = Feed::open(&handle.store, &handle.bus, &handle.live, last_event_id).await?;
    let frames = futures_util::stream::unfold(feed, async |mut feed| {
        loop {
            match feed.next().await? {
                Ok(item) => {
                    if let Some(frame) = frame(item) {
                        return Some((frame, feed));
                    }
                }
                Err(error) => {
                    tracing::warn!(
                        code = error.log_code(),
                        "the event stream could not read the events and ends"
                    );
                    return None;
                }
            }
        }
    });
    let frames = frames.take_until(session_ended(state, session));
    Ok(Sse::new(frames).keep_alive(KeepAlive::new().interval(KEEP_ALIVE)))
}

/// Resolves once the web session `session` no longer signs anyone in, checked once per keep-alive period; never for a stream without a session. A failed check ends the stream too, so a stream never outlives a session it cannot confirm.
async fn session_ended(state: AppState, session: Option<String>) {
    let Some(session) = session else {
        return std::future::pending().await;
    };
    loop {
        tokio::time::sleep(KEEP_ALIVE).await;
        match projects::check_web_session(&state.registry, state.clock.as_ref(), &session).await {
            Ok(Some(_)) => {}
            Ok(None) => return,
            Err(error) => {
                tracing::warn!(
                    code = error.log_code(),
                    "the event stream could not check its session and ends"
                );
                return;
            }
        }
    }
}

#[derive(Debug, Deserialize, IntoParams)]
#[into_params(parameter_in = Query)]
pub struct HistoryQuery {
    /// Only events with a lower `seq`; the newest events when absent.
    pub before: Option<u64>,
    /// At most this many events; 100 when absent, at least 1, and above 500 gives 500.
    pub limit: Option<u32>,
}

/// One page of stored events, newest first.
#[derive(Debug, Serialize, ToSchema)]
pub struct EventHistory {
    #[schema(value_type = Vec<DurableEvent>)]
    pub events: Vec<Event>,
    /// Pass it as `before` for the next older page; null once the page reaches the first event.
    #[schema(required = true)]
    pub before: Option<u64>,
}

impl From<HistoryPage> for EventHistory {
    fn from(page: HistoryPage) -> Self {
        Self {
            events: page.events,
            before: page.before,
        }
    }
}

/// The project's stored events, newest first, one page at a time. The event stream carries every newer event as it happens.
#[utoipa::path(
    get,
    path = "/api/v1/projects/{slug}/events/history",
    operation_id = "list_event_history",
    params(("slug" = String, Path, description = "The project slug"), HistoryQuery),
    responses(
        (status = 200, description = "One page of stored events", body = EventHistory),
        (status = 400, description = "`invalid_request`: the query string is not valid; `invalid_event_filter`: `limit` is 0", body = ErrorEnvelope),
        (status = 404, description = "`project_not_found`: the slug is not registered", body = ErrorEnvelope),
        (status = 503, description = "The project failed to open", body = ErrorEnvelope),
        (status = 500, description = "Internal error", body = ErrorEnvelope),
    )
)]
pub async fn list_event_history(
    Project(handle): Project,
    ApiQuery(query): ApiQuery<HistoryQuery>,
) -> Result<Json<EventHistory>, ApiError> {
    let page = events::history(&handle.store, query.before, query.limit).await?;
    Ok(Json(page.into()))
}

/// `None` for a live event that has no envelope variant, which this daemon never sends.
fn frame(item: FeedItem) -> Option<Result<sse::Event, axum::Error>> {
    match item {
        FeedItem::Durable(event) => Some(
            sse::Event::default()
                .event(event.event_type.as_str())
                .id(event.seq.to_string())
                .json_data(Frame::Event(&event)),
        ),
        FeedItem::Snapshot { seq, workspaces } => Some(
            sse::Event::default()
                .event("snapshot")
                .json_data(Frame::Snapshot {
                    seq,
                    workspaces: workspaces.iter().map(|state| &state.view).collect(),
                }),
        ),
        FeedItem::Live(event) => live_frame(&event).map(|frame| {
            sse::Event::default()
                .event(event.event_type.as_str())
                .json_data(frame)
        }),
    }
}

/// [`EventEnvelope`] as it is sent, borrowing the event every subscriber shares instead of a copy of it.
#[derive(Serialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
enum Frame<'a> {
    Event(&'a Event),
    WorkspaceChanged(&'a serde_json::Value),
    AgentPresenceChanged(&'a serde_json::Value),
    WorkerOutput(&'a serde_json::Value),
    MessagePushed(&'a serde_json::Value),
    ChecksOutput(&'a serde_json::Value),
    DirectChangeQueueChanged(&'a serde_json::Value),
    WorkerQueueChanged(&'a serde_json::Value),
    NeedsYouChanged(&'a serde_json::Value),
    Snapshot {
        seq: u64,
        workspaces: Vec<&'a LiveWorkspace>,
    },
}

/// A workspace change is the serialised `LiveWorkspace` itself. The other live events are built from fields, so their data is checked against the envelope first.
fn live_frame(event: &LiveEvent) -> Option<Frame<'_>> {
    let data = &event.data;
    let (frame, matches) = if event.event_type == types::WORKSPACE_CHANGED {
        (Frame::WorkspaceChanged(data), true)
    } else if event.event_type == types::AGENT_PRESENCE_CHANGED {
        (
            Frame::AgentPresenceChanged(data),
            PresenceChange::deserialize(data).is_ok(),
        )
    } else if event.event_type == types::WORKER_OUTPUT {
        (
            Frame::WorkerOutput(data),
            WorkerOutput::deserialize(data).is_ok(),
        )
    } else if event.event_type == types::MESSAGE_PUSHED {
        (
            Frame::MessagePushed(data),
            MessagePushed::deserialize(data).is_ok(),
        )
    } else if event.event_type == types::CHECKS_OUTPUT {
        (
            Frame::ChecksOutput(data),
            ChecksOutput::deserialize(data).is_ok(),
        )
    } else if event.event_type == types::DIRECT_CHANGE_QUEUE_CHANGED {
        (
            Frame::DirectChangeQueueChanged(data),
            DirectChangeQueueChanged::deserialize(data).is_ok(),
        )
    } else if event.event_type == types::WORKER_QUEUE_CHANGED {
        (
            Frame::WorkerQueueChanged(data),
            WorkerQueueChanged::deserialize(data).is_ok(),
        )
    } else if event.event_type == types::NEEDS_YOU_CHANGED {
        (
            Frame::NeedsYouChanged(data),
            NeedsYouChanged::deserialize(data).is_ok(),
        )
    } else {
        return None;
    };
    if !matches {
        tracing::error!(
            event_type = event.event_type.as_str(),
            "a live event does not match its envelope"
        );
        return None;
    }
    Some(frame)
}

/// One frame of a project's event stream, told apart by `kind`: a stored event, a live workspace change, a live presence change, a live worker step, a live message push, live check output, a live change of a direct change's queued mark, a live change of the worker start queue, a live change of Needs you, or the snapshot sent after a replay.
// The `event` variant serialises as the stored `Event` plus `kind`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, ToSchema)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum EventEnvelope {
    #[schema(value_type = DurableEvent)]
    Event(Event),
    WorkspaceChanged(LiveWorkspace),
    AgentPresenceChanged(PresenceChange),
    WorkerOutput(WorkerOutput),
    MessagePushed(MessagePushed),
    ChecksOutput(ChecksOutput),
    DirectChangeQueueChanged(DirectChangeQueueChanged),
    WorkerQueueChanged(WorkerQueueChanged),
    NeedsYouChanged(NeedsYouChanged),
    Snapshot(Snapshot),
}

/// A stored event. The related ids are public ids.
// Never built: it only describes the serialised `Event`, and a test holds the two to the same fields.
#[derive(ToSchema)]
pub struct DurableEvent {
    /// The per-project sequence number; it is never reused.
    pub seq: u64,
    #[schema(rename = "type")]
    pub event_type: DurableEventType,
    /// A worker (`frontend`), a human (`human:ana`) or `fold`.
    pub actor: String,
    #[schema(value_type = Option<String>, required = true, example = "T-12")]
    pub task: Option<TaskId>,
    #[schema(value_type = Option<String>, required = true, example = "P-3")]
    pub proposal: Option<ProposalId>,
    #[schema(value_type = Option<String>, required = true, example = "ws-9")]
    pub workspace: Option<WorkspaceId>,
    #[schema(value_type = Option<String>, required = true, example = "r17")]
    pub revision: Option<RevisionId>,
    /// Ids, counts and names; never content.
    #[schema(value_type = std::collections::BTreeMap<String, serde_json::Value>)]
    pub data: serde_json::Value,
    /// UTC milliseconds.
    #[schema(value_type = i64)]
    pub created_at: Timestamp,
}

/// Every stored event type. The live types arrive only as their own variants: `workspace.changed` as `workspace_changed`, `agent.presence_changed` as `agent_presence_changed`, `worker.output` as `worker_output`, `message.pushed` as `message_pushed`, `checks.output` as `checks_output`, `direct_change.queue_changed` as `direct_change_queue_changed`, `worker.queue_changed` as `worker_queue_changed` and `needs_you.changed` as `needs_you_changed`.
pub struct DurableEventType;

impl DurableEventType {
    pub fn names() -> impl Iterator<Item = &'static str> {
        EventType::ALL
            .iter()
            .filter(|event_type| !event_type.is_live())
            .map(|event_type| event_type.as_str())
    }
}

impl PartialSchema for DurableEventType {
    fn schema() -> RefOr<Schema> {
        ObjectBuilder::new()
            .schema_type(SchemaType::new(Type::String))
            .enum_values(Some(Self::names()))
            .into()
    }
}

impl ToSchema for DurableEventType {
    fn name() -> Cow<'static, str> {
        Cow::Borrowed("DurableEventType")
    }
}

/// An agent's presence after it crossed a boundary: `active` after a call of an agent that was not active, and the new presence once an active agent's window passes or its last session ends. It is the `data` of the live `agent.presence_changed` event.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
pub struct PresenceChange {
    #[schema(example = "frontend")]
    pub agent: String,
    #[schema(value_type = PresenceState)]
    pub presence: Presence,
}

/// One step a worker's Claude Code process reported on stdout: its kind, and the tool's name or the text's length, never the text or the tool's input. It is the `data` of the live `worker.output` event.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
pub struct WorkerOutput {
    /// The worker's agent name.
    #[schema(example = "web-worker")]
    pub agent: String,
    /// Such as `init`, `thinking`, `text`, `tool_use`, `tool_result`, `permission_request`, `result` or `result_error`.
    #[schema(example = "tool_use")]
    pub step: String,
    /// The tool of a `tool_use`, `permission_request` or `permission_denied` step.
    #[serde(default)]
    #[schema(required = true, example = "Bash")]
    pub tool: Option<String>,
    /// The length in bytes of a `text` step's text or of a `result` step's final text.
    #[serde(default)]
    #[schema(required = true)]
    pub text_length: Option<u64>,
}

/// A notice about a message got through to a session or the worker process of a recipient agent for the first time, so the message's thread shows that the message waits there. It is the `data` of the live `message.pushed` event; the recipients' `pushed_at` is committed before it is sent.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
pub struct MessagePushed {
    #[schema(example = "m-210")]
    pub message: String,
    /// The thread of the message: the id of its first message.
    #[schema(example = "m-208")]
    pub thread: String,
    /// The recipient agent whose session or worker process took the notice.
    #[schema(example = "backend")]
    pub agent: String,
}

/// A notice that the output of a check run's command grew, sent at most once a second while the command runs and once at its end: ids, the command's place and the output's size, never its text. Read the output with the run's route. It is the `data` of the live `checks.output` event.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
pub struct ChecksOutput {
    #[schema(example = "cr-4")]
    pub run: String,
    /// The command's place in the run, from 0.
    pub position: u32,
    /// The check's name, or `setup` for the setup command.
    #[schema(example = "test")]
    pub name: String,
    pub setup: bool,
    /// The size of the output so far.
    pub log_bytes: u64,
    /// False in the notice of the command's end.
    pub running: bool,
}

/// A notice that a submit of a direct change of the main workspace set or released its queued mark: the mark is set when the main agent submits the change and released once its integration run is stored or the submit ends without one. Read the waiting changes again for the state. It is the `data` of the live `direct_change.queue_changed` event.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
pub struct DirectChangeQueueChanged {
    #[schema(example = "C-40")]
    pub changeset: String,
}

/// A notice that the worker start queue changed as a pass of the queue found it: a start joined, started or dropped, or the place, the order or the reason of a waiting start changed, such as after a hand edit of `.fold/config.toml`. Read the workers again for the queue. It is the `data` of the live `worker.queue_changed` event.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
pub struct WorkerQueueChanged {
    /// The number of starts that wait now.
    pub count: u64,
}

/// A notice that a Needs you item appeared only because time passed, such as the item of a proposal of Main once its grace ended, with no stored event at that moment. Read Needs you again for the items. It is the `data` of the live `needs_you.changed` event.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
pub struct NeedsYouChanged {
    /// The project's slug.
    #[schema(example = "demo")]
    pub project: String,
}

/// The newest durable sequence number and every live workspace, sent after a replay so a client starts from current state.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, ToSchema)]
pub struct Snapshot {
    /// 0 while the project has no stored event.
    pub seq: u64,
    pub workspaces: Vec<LiveWorkspace>,
}

#[cfg(test)]
mod tests {
    use fold_core::EventActor;

    use super::*;

    fn same(frame: &Frame<'_>, envelope: &EventEnvelope) {
        assert_eq!(
            serde_json::to_value(frame).unwrap(),
            serde_json::to_value(envelope).unwrap()
        );
    }

    #[test]
    fn a_frame_serialises_as_its_envelope() {
        let event = Event {
            seq: 7,
            event_type: types::TASK_CREATED,
            actor: EventActor::fold(),
            task: None,
            proposal: None,
            workspace: None,
            revision: None,
            data: serde_json::json!({"title": "x"}),
            created_at: Timestamp::from_millis(5).unwrap(),
        };
        same(&Frame::Event(&event), &EventEnvelope::Event(event.clone()));
        let presence = PresenceChange {
            agent: "frontend".into(),
            presence: Presence::Active,
        };
        let data = serde_json::to_value(&presence).unwrap();
        same(
            &Frame::AgentPresenceChanged(&data),
            &EventEnvelope::AgentPresenceChanged(presence),
        );
        same(
            &Frame::Snapshot {
                seq: 3,
                workspaces: Vec::new(),
            },
            &EventEnvelope::Snapshot(Snapshot {
                seq: 3,
                workspaces: Vec::new(),
            }),
        );
    }

    #[test]
    fn a_live_event_that_does_not_match_its_envelope_is_not_sent() {
        let bad =
            LiveEvent::new(types::AGENT_PRESENCE_CHANGED, None, serde_json::json!({})).unwrap();
        assert!(live_frame(&bad).is_none());
        let output = WorkerOutput {
            agent: "web-worker".into(),
            step: "text".into(),
            tool: None,
            text_length: Some(4),
        };
        let good = LiveEvent::new(
            types::WORKER_OUTPUT,
            None,
            serde_json::to_value(&output).unwrap(),
        )
        .unwrap();
        let frame = live_frame(&good).unwrap();
        same(&frame, &EventEnvelope::WorkerOutput(output));
        let pushed = MessagePushed {
            message: "m-2".into(),
            thread: "m-1".into(),
            agent: "backend".into(),
        };
        let good = LiveEvent::new(
            types::MESSAGE_PUSHED,
            None,
            serde_json::to_value(&pushed).unwrap(),
        )
        .unwrap();
        same(
            &live_frame(&good).unwrap(),
            &EventEnvelope::MessagePushed(pushed),
        );
        let bad = LiveEvent::new(
            types::MESSAGE_PUSHED,
            None,
            serde_json::json!({"message": "m-2"}),
        )
        .unwrap();
        assert!(live_frame(&bad).is_none());
        let output = ChecksOutput {
            run: "cr-4".into(),
            position: 1,
            name: "test".into(),
            setup: false,
            log_bytes: 12,
            running: true,
        };
        let good = LiveEvent::new(
            types::CHECKS_OUTPUT,
            None,
            serde_json::to_value(&output).unwrap(),
        )
        .unwrap();
        same(
            &live_frame(&good).unwrap(),
            &EventEnvelope::ChecksOutput(output),
        );
        let bad = LiveEvent::new(
            types::CHECKS_OUTPUT,
            None,
            serde_json::json!({"run": "cr-4"}),
        )
        .unwrap();
        assert!(live_frame(&bad).is_none());
        let queued = DirectChangeQueueChanged {
            changeset: "C-40".into(),
        };
        let good = LiveEvent::new(
            types::DIRECT_CHANGE_QUEUE_CHANGED,
            None,
            serde_json::to_value(&queued).unwrap(),
        )
        .unwrap();
        same(
            &live_frame(&good).unwrap(),
            &EventEnvelope::DirectChangeQueueChanged(queued),
        );
        let bad = LiveEvent::new(
            types::DIRECT_CHANGE_QUEUE_CHANGED,
            None,
            serde_json::json!({}),
        )
        .unwrap();
        assert!(live_frame(&bad).is_none());
        let queue = WorkerQueueChanged { count: 2 };
        let good = LiveEvent::new(
            types::WORKER_QUEUE_CHANGED,
            None,
            serde_json::to_value(&queue).unwrap(),
        )
        .unwrap();
        same(
            &live_frame(&good).unwrap(),
            &EventEnvelope::WorkerQueueChanged(queue),
        );
        let bad = LiveEvent::new(types::WORKER_QUEUE_CHANGED, None, serde_json::json!({})).unwrap();
        assert!(live_frame(&bad).is_none());
        let changed = NeedsYouChanged {
            project: "demo".into(),
        };
        let good = LiveEvent::new(
            types::NEEDS_YOU_CHANGED,
            None,
            serde_json::to_value(&changed).unwrap(),
        )
        .unwrap();
        same(
            &live_frame(&good).unwrap(),
            &EventEnvelope::NeedsYouChanged(changed),
        );
        let bad = LiveEvent::new(types::NEEDS_YOU_CHANGED, None, serde_json::json!({})).unwrap();
        assert!(live_frame(&bad).is_none());
    }
}
