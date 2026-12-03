use std::future::Future;
use std::pin::Pin;

use fold_core::{Event, FoldError, MessageId, RequestId};
use fold_store::agents::WorkerRow;
use rmcp::RoleServer;
use rmcp::handler::server::common::schema_for_type;
use rmcp::model::{JsonObject, ProgressNotificationParam, Tool};
use rmcp::schemars::JsonSchema;
use rmcp::service::RequestContext;
use serde::Deserialize;
use serde_json::{Map, Value, json};

use super::error::{from_agent, from_events, from_message};
use super::parse;
use super::{FoldServer, FooterCounts, FooterPart, FooterSource, footer};
use crate::services::agents::{AgentService, SessionContext};
use crate::services::events::{
    EventPage, EventQuery, EventService, WaitQuery, WaitStep, cap_for_cache,
};

pub const GET_EVENTS: &str = "get_events";
pub const WAIT_FOR_EVENTS: &str = "wait_for_events";

#[derive(Debug, Deserialize, JsonSchema)]
#[schemars(crate = "rmcp::schemars")]
pub struct GetEventsInput {
    /// Return events after this seq and leave your cursor where it is. Leave it out to read after your cursor and move the cursor to the last event returned.
    #[serde(default)]
    pub after: Option<u64>,
    /// Only these event types: declared types such as task.created or claim.acquired, a domain prefix such as proposal.* for every type of that domain, or the common names proposal.created, proposal.updated, proposal.merged, task.done, checks.completed and message.received, each read as the declared type it means. Leave it out for every type. Any other name is invalid_event_filter with the nearest type and the 5 closest declared types in details.
    #[serde(default)]
    pub types: Vec<String>,
    /// Only events about this task, such as T-12.
    #[serde(default)]
    pub task: Option<String>,
    /// Only events about this proposal, such as P-3.
    #[serde(default)]
    pub proposal: Option<String>,
    /// The most events to return: 1 to 500, 100 when left out.
    #[serde(default)]
    pub limit: Option<u32>,
}

#[derive(Debug, Deserialize, JsonSchema)]
#[schemars(crate = "rmcp::schemars")]
pub struct WaitForEventsInput {
    /// Wake only for these event types: declared types such as proposal.integrated, a domain prefix such as proposal.* for every type of that domain, or the common names proposal.created, proposal.updated, proposal.merged, task.done, checks.completed and message.received, each read as the declared type it means; a worker.stalled or claim.stale named here wakes you only for the workers fold tells you of. Leave it out to wake for every type; any other name is invalid_event_filter with the nearest type and the 5 closest declared types in details. A new message to you ends the wait whatever this says, and so does a worker.stalled or claim.stale that fold tells you, and, for the main agent and an area lead, a request that waits for a drafter.
    #[serde(default)]
    pub types: Vec<String>,
    /// Wake only for events about this task, such as T-12.
    #[serde(default)]
    pub task: Option<String>,
    /// Wake only for events about this proposal, such as P-3.
    #[serde(default)]
    pub proposal: Option<String>,
    /// Wake only for events about a task of this area, such as web; your new messages, the requests you may draft and the stalls fold tells you of still end the wait. Leave it out for every area.
    #[serde(default)]
    pub area: Option<String>,
    /// The longest wait in seconds: 300 when left out, at most 1500. When fold started you with the five-minute prompt cache, it ends the wait after at most 270 whatever this says; a task worker or a reviewer calls again when a wait returns with nothing new, and an area lead or the review lead ends its turn instead.
    #[serde(default)]
    pub timeout_s: Option<u64>,
}

pub fn tools() -> Vec<Tool> {
    vec![
        Tool::new(
            GET_EVENTS,
            "Read the project's events in seq order, after your cursor or after a seq you name, filtered by type, task or proposal. A read after your cursor moves it to the last event returned, past the events a filter left out.",
            schema_for_type::<GetEventsInput>(),
        ),
        Tool::new(
            WAIT_FOR_EVENTS,
            "Block until a matching event arrives after your cursor, then return it with every match committed with it and move your cursor to the last one, past the events a filter left out. A new message to you also ends the wait, whatever the filter says; the result then carries your new messages in `inbox`, so call get_inbox only when it says more wait. A message that `inbox` gives whole counts as read; a cut one stays unread until get_thread. For the main agent and an area lead, a request that another agent or a human created or released and that nobody drafts ends the wait too; the result names it in `requests`: read it with get_request, then claim_request it when it is yours. A worker.stalled or claim.stale that fold tells you of ends the wait too, with a hint to call restart_worker. A lead or the review lead whose context has grown past its handoff_at, or whose session started under an older fold, gets `handoff` in the result: call write_handoff as it says. Use it instead of polling get_events. An area lead or the review lead waits only with a task, proposal or area filter, and ends its turn when nothing is due: fold gives it ready tasks, requests, messages and stalls as new turns.",
            schema_for_type::<WaitForEventsInput>(),
        ),
    ]
}

/// One event with public ids only; reference fields that are absent are left out.
fn event_json(event: &Event) -> Value {
    let mut object = Map::new();
    object.insert("seq".into(), json!(event.seq));
    object.insert("type".into(), json!(event.event_type.as_str()));
    object.insert("actor".into(), json!(event.actor.as_str()));
    let references = [
        ("task", event.task.map(|id| id.to_string())),
        ("proposal", event.proposal.map(|id| id.to_string())),
        ("workspace", event.workspace.map(|id| id.to_string())),
        ("revision", event.revision.map(|id| id.to_string())),
    ];
    for (key, value) in references {
        if let Some(value) = value {
            object.insert(key.into(), json!(value));
        }
    }
    object.insert("created_at".into(), json!(event.created_at));
    object.insert("data".into(), event.data.clone());
    Value::Object(object)
}

fn page_json(page: &EventPage) -> Value {
    json!({
        "events": page.events.iter().map(event_json).collect::<Vec<_>>(),
        "next": page.next,
    })
}

/// What a wait that messages ended tells about them besides their ids.
enum Inbox {
    /// The messages that nothing had shown the worker yet, which the wait has marked delivered.
    Carried(String),
    /// A notice or an inbox read showed every one of them already.
    Shown,
    /// They could not be read, so the worker reads its inbox itself.
    Unread,
}

/// The hint of a wait that requests ended.
pub const REQUESTS_HINT: &str =
    "a request in requests waits for a drafter; call get_request, then claim_request";

/// The hint of a wait whose page holds a stall that fold told the agent of.
pub const STALL_HINT: &str = "a worker in worker.stalled or claim.stale waits for you to act; call restart_worker, or send_message to wake it";

/// The page of a wait, with the messages in it that wait for the worker and, in `inbox`, those that nothing had shown it yet, as many as fit, and the requests in it that wait for an orchestrator to draft them.
fn wait_json(
    page: &EventPage,
    waiting: &[MessageId],
    inbox: Inbox,
    requests: &[RequestId],
    stalled: bool,
) -> Value {
    let mut result = page_json(page);
    let mut hints = Vec::new();
    if !waiting.is_empty() {
        let ids: Vec<String> = waiting.iter().map(ToString::to_string).collect();
        result["messages"] = json!(ids);
        match inbox {
            Inbox::Carried(text) => result["inbox"] = json!(text),
            Inbox::Shown => {}
            Inbox::Unread => hints.push("a message waits for you; call get_inbox"),
        }
    }
    if !requests.is_empty() {
        let ids: Vec<String> = requests.iter().map(ToString::to_string).collect();
        result["requests"] = json!(ids);
        hints.push(REQUESTS_HINT);
    }
    if stalled {
        hints.push(STALL_HINT);
    }
    if !hints.is_empty() {
        result["hint"] = json!(hints.join("; "));
    }
    result
}

/// `result` with `handoff`, the request for a hand-off note, when the waiting worker is a lead past its role's `handoff_at` or in a session of an older fold. A failed check leaves the result as it is: the check after the lead's turn asks again.
async fn with_handoff(server: &FoldServer, worker: &WorkerRow, mut result: Value) -> Value {
    match server.agents.wait_handoff(&worker.name.agent()).await {
        Ok(Some(request)) => result["handoff"] = json!(request),
        Ok(None) => {}
        Err(error) => {
            tracing::warn!(
                code = from_agent(error).code(),
                "could not check a waiting lead's context size"
            );
        }
    }
    result
}

pub async fn get_events(
    server: &FoldServer,
    worker: &WorkerRow,
    arguments: &JsonObject,
) -> Result<Value, FoldError> {
    let input: GetEventsInput = parse(arguments)?;
    let query = EventQuery {
        after: input.after,
        types: input.types,
        task: input.task,
        proposal: input.proposal,
        limit: input.limit,
    };
    let page = server
        .events
        .get_events(worker, &query)
        .await
        .map_err(from_events)?;
    Ok(page_json(&page))
}

/// Waits on the bus until a match, the timeout or the client's cancellation. Each tick renews the worker and the session as any tool call does, and sends a progress notification when the request carries a progress token.
pub async fn wait_for_events(
    server: &FoldServer,
    worker: &WorkerRow,
    arguments: &JsonObject,
    context: &RequestContext<RoleServer>,
) -> Result<Value, FoldError> {
    let input: WaitForEventsInput = parse(arguments)?;
    let ttl = server
        .agents
        .session_cache_ttl(&server.session().await)
        .await;
    let timeout_s = cap_for_cache(input.timeout_s, ttl);
    let query = WaitQuery {
        types: input.types,
        task: input.task,
        proposal: input.proposal,
        area: input.area,
        timeout_s,
    };
    let started = server.messages.now();
    let mut waiter = server
        .events
        .wait_as(worker, &query, started)
        .await
        .map_err(from_events)?;
    let progress = context.meta.get_progress_token();
    let agent = worker.name.agent();
    let work_done = server.agents.until_work_done(&agent);
    tokio::pin!(work_done);
    loop {
        let step = tokio::select! {
            step = waiter.next() => step.map_err(from_events)?,
            () = context.ct.cancelled() => return Ok(json!({"cancelled": true})),
            // fold stops a finished worker once its turn ends, so the wait returns rather than hold the turn open.
            () = &mut work_done => {
                return Ok(json!({
                    "work_done": true,
                    "hint": "your work is done and fold stops you once this turn ends: end your turn",
                }));
            }
        };
        match step {
            WaitStep::Events(page) => {
                let waiting = server
                    .events
                    .waiting_messages(worker, &page, started)
                    .await
                    .map_err(from_events)?;
                let inbox = if waiting.is_empty() {
                    Inbox::Shown
                } else {
                    match server.messages.carry_for_wait(worker).await {
                        Ok(Some(text)) => Inbox::Carried(text),
                        Ok(None) => Inbox::Shown,
                        Err(error) => {
                            tracing::warn!(
                                code = from_message(error).code(),
                                "could not carry the messages that ended a wait"
                            );
                            Inbox::Unread
                        }
                    }
                };
                let result = wait_json(&page, &waiting, inbox, waiter.requests(), waiter.stalled());
                return Ok(with_handoff(server, worker, result).await);
            }
            WaitStep::TimedOut => {
                return Ok(with_handoff(server, worker, json!({"timed_out": true})).await);
            }
            WaitStep::Tick(count) => {
                let session = server.session().await;
                if let Err(error) = server
                    .agents
                    .record_call(&session, worker, WAIT_FOR_EVENTS, None)
                    .await
                {
                    tracing::warn!(
                        code = from_agent(error).code(),
                        "could not renew a waiting worker"
                    );
                }
                if let Some(token) = progress.clone() {
                    let notice = ProgressNotificationParam::new(token, count as f64)
                        .with_message("waiting for events");
                    // A client that has gone away also cancels the request, which ends the loop.
                    let _ = context.peer.notify_progress(notice).await;
                }
            }
        }
    }
}

/// The `new events` part of the footer: the events after the calling worker's cursor that concern its agent.
pub struct NewEventsFooter {
    agents: AgentService,
    events: EventService,
}

impl NewEventsFooter {
    pub fn new(agents: AgentService, events: EventService) -> Self {
        Self { agents, events }
    }
}

impl FooterSource for NewEventsFooter {
    fn count<'a>(
        &'a self,
        session: &'a SessionContext,
    ) -> Pin<Box<dyn Future<Output = FooterCounts> + Send + 'a>> {
        footer::single(FooterPart::NewEvents, async move {
            let Some(agent) = session.agent.as_ref() else {
                return 0;
            };
            let worker = match self.agents.resolve_worker(session).await {
                Ok(worker) => worker,
                Err(error) => {
                    tracing::warn!(
                        code = from_agent(error).code(),
                        "could not count new events"
                    );
                    return 0;
                }
            };
            match self.events.new_event_count(&worker, agent).await {
                Ok(count) => count,
                Err(error) => {
                    tracing::warn!(
                        code = from_events(error).code(),
                        "could not count new events"
                    );
                    0
                }
            }
        })
    }
}
