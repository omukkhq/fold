use std::collections::BTreeSet;

use fold_core::container::{awaits_flow_test, ready_for_flow_test};
use fold_core::events::types;
use fold_core::policy::{self, Starter};
use fold_core::reviews::checks::{ChecksFile, Preview};
use fold_core::{
    Actor, AddressedAs, FoldError, MessageBody, NewEvent, Recipient, Sender, Target, TaskId,
    Timestamp, WorkerName, codes,
};
use fold_store::messages::{self, ThreadFilter};
use fold_store::tasks::flow_tests::{self, Recorder};
use fold_store::{StoreError, WriteTx, agents, tasks, workspaces};
use serde_json::json;
use tokio::sync::broadcast::{self, error::RecvError};

use super::views::main_agents;
use super::{TaskError, TaskService, recompute, task_not_found};
use crate::services::agents::starter_of;
use crate::services::events::{BusMessage, EventBuffer, EventBus};
use crate::services::messages::send_from_fold_in_tx;
use crate::services::workspaces::WorkspaceService;

/// The longest evidence text of a flow test, in characters.
pub const MAX_EVIDENCE_CHARS: usize = 20_000;

/// The `result` in the data of `flow_test.recorded` for a test that passed.
pub const RESULT_PASSED: &str = "passed";
/// The `result` in the data of `flow_test.recorded` for a test that failed.
pub const RESULT_FAILED: &str = "failed";

/// The most threads read to find out whether a ready-to-test notice exists; the notice is the newest thread of its task unless more than this many threads of the task are newer.
const NOTICE_THREADS: u32 = 50;

/// What `record_flow_test` stored.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FlowTestRecorded {
    pub task: TaskId,
    pub passed: bool,
    /// The feature parent is Done after this test: a passed test completed it.
    pub done: bool,
}

impl TaskService {
    /// Records one flow test of the feature parent `task`, in one write: the `flow_tests` row, a `flow_test.recorded` event whose data holds the `result` (`passed` or `failed`) and nothing of the evidence text, and the recompute that completes the parent when the test passed strictly after its newest child completion. Only a human or the main agent records one (`policy::can_record_flow_test`). The target check is `container::ready_for_flow_test` on the facts `load_facts` reads: a task that is not a feature parent is refused with `task_not_feature_parent`, and one with no linked child or a child that is not Done with `feature_children_not_done`; the hint of each names the step of a human or of the main agent. Evidence that is blank or longer than [`MAX_EVIDENCE_CHARS`] is refused with `invalid_request`. A missing task is `task_not_found`, an archived one `task_closed`.
    pub async fn record_flow_test(
        &self,
        actor: &Actor,
        task: TaskId,
        passed: bool,
        evidence: &str,
    ) -> Result<FlowTestRecorded, TaskError> {
        let now = self.clock.now();
        let mut buffer = EventBuffer::new();
        let done = self
            .store
            .write(async |tx| {
                record_in_tx(tx, &mut buffer, actor, task, passed, evidence, now).await
            })
            .await?;
        self.bus.publish(buffer);
        Ok(FlowTestRecorded { task, passed, done })
    }

    /// Tells the main agent once that a feature parent is ready to test: the parent has every child Done, no valid passed test, and no ready-to-test notice after its newest child completion. `child` names the task whose completion was just stored and limits the parents read to its own; without it every feature parent is read, such as after the bus dropped events. A crash between the commit that completed the child and this write loses the notice only; the `flow_test` wait still names the parent. Returns the parents told.
    pub(crate) async fn announce_ready_features(
        &self,
        workspaces: &WorkspaceService,
        child: Option<TaskId>,
    ) -> Result<Vec<TaskId>, TaskError> {
        let ready = self.features_to_announce(child).await?;
        if ready.is_empty() {
            return Ok(ready);
        }
        let preview = main_preview(&self.store, workspaces).await?;
        let now = self.clock.now();
        let mut buffer = EventBuffer::new();
        let told = self
            .store
            .write(async |tx| {
                let mut told = Vec::new();
                for task in &ready {
                    if tell_main_in_tx(tx, &mut buffer, *task, &preview, now).await? {
                        told.push(*task);
                    }
                }
                Ok::<_, TaskError>(told)
            })
            .await?;
        self.bus.publish(buffer);
        Ok(told)
    }

    /// The feature parents that wait for a flow test and have no notice yet.
    async fn features_to_announce(&self, child: Option<TaskId>) -> Result<Vec<TaskId>, TaskError> {
        let mut conn = self
            .store
            .read()
            .acquire()
            .await
            .map_err(StoreError::from)?;
        let candidates: Vec<TaskId> = match child {
            Some(child) => tasks::linked_item_owners(&mut conn, child)
                .await?
                .into_iter()
                .map(|(owner, _)| owner)
                .collect::<BTreeSet<_>>()
                .into_iter()
                .collect(),
            None => tasks::list_conn(&mut conn, false)
                .await?
                .into_iter()
                .map(|row| row.id)
                .collect(),
        };
        let mut ready = Vec::new();
        for loaded in tasks::load_facts(&mut conn, &candidates).await? {
            if loaded.archived || !awaits_flow_test(&loaded.container) {
                continue;
            }
            if !notice_sent(
                &mut conn,
                loaded.task,
                loaded.container.newest_child_completion,
            )
            .await?
            {
                ready.push(loaded.task);
            }
        }
        Ok(ready)
    }
}

async fn record_in_tx(
    tx: &mut WriteTx,
    buffer: &mut EventBuffer,
    actor: &Actor,
    task: TaskId,
    passed: bool,
    evidence: &str,
    now: Timestamp,
) -> Result<bool, TaskError> {
    let starter = starter_of(tx, actor).await?;
    policy::can_record_flow_test(&starter).map_err(FoldError::from)?;
    check_evidence(evidence)?;
    let row = tasks::fetch(tx.conn(), task)
        .await?
        .ok_or_else(|| task_not_found(task))?;
    if row.archived_at.is_some() {
        return Err(FoldError::new(codes::TASK_CLOSED, format!("{task} is archived"))
            .with_details([("reason", json!("archived")), ("task", json!(task))])
            .with_hint("an archived task takes no flow test; call get_task on the feature parent that is not archived")
            .into());
    }
    let facts = tasks::load_facts(tx.conn(), &[task])
        .await?
        .pop()
        .ok_or_else(|| task_not_found(task))?;
    ready_for_flow_test(&facts.container).map_err(|error| refusal_for(error, &starter, task))?;
    let by = match actor {
        Actor::Human { name } => Recorder::Human(name),
        Actor::Agent(agent) => {
            let id = agents::find_agent(tx.conn(), &agent.agent)
                .await?
                .ok_or(StoreError::Corrupt("agents.name"))?
                .id;
            Recorder::Agent(id)
        }
        Actor::System => return Err(StoreError::Invalid("the system records no flow test").into()),
    };
    flow_tests::insert(tx, task, passed, evidence, by, now).await?;
    let result = if passed { RESULT_PASSED } else { RESULT_FAILED };
    let event = NewEvent::new(types::FLOW_TEST_RECORDED, actor.event_actor())?
        .task(task)
        .data(json!({"result": result}))?;
    buffer.append(tx, &event, now).await?;
    buffer.extend(recompute(tx, &[task], now).await?.events);
    let done = tasks::load_facts(tx.conn(), &[task])
        .await?
        .pop()
        .is_some_and(|loaded| loaded.status == fold_core::TaskStatus::Done);
    Ok(done)
}

fn check_evidence(evidence: &str) -> Result<(), FoldError> {
    if evidence.trim().is_empty() {
        return Err(FoldError::new(
            codes::INVALID_REQUEST,
            "the evidence of a flow test is empty",
        )
        .with_details([("reason", json!("evidence_empty"))])
        .with_hint("give the evidence: the steps of the user flow that you ran and what you saw"));
    }
    let length = evidence.chars().count();
    if length > MAX_EVIDENCE_CHARS {
        return Err(FoldError::new(
            codes::INVALID_REQUEST,
            format!("the evidence of a flow test has {length} characters, and the limit is {MAX_EVIDENCE_CHARS}"),
        )
        .with_details([("reason", json!("evidence_too_long")), ("max_chars", json!(MAX_EVIDENCE_CHARS))])
        .with_hint("shorten the evidence to the steps and the result"));
    }
    Ok(())
}

/// The refusal of the target check with the hint of the step the actor can take. A human works in the web interface, so the hint of the main agent, which names tools, does not fit.
fn refusal_for(error: FoldError, starter: &Starter, task: TaskId) -> TaskError {
    let error = error.with_detail("task", json!(task));
    let error = match (starter, error.code()) {
        (Starter::Human, codes::TASK_NOT_FEATURE_PARENT) => error.with_hint(
            "open the feature parent in the web interface and record the flow test there",
        ),
        (Starter::Human, codes::FEATURE_CHILDREN_NOT_DONE) => error.with_hint(
            "wait until every child of the feature parent is Done; its page lists the children that are not",
        ),
        _ => error,
    };
    error.into()
}

const NOTICE_TAIL: &str = "is ready to test.";

fn notice_head(task: TaskId) -> String {
    format!("#{task} {NOTICE_TAIL}")
}

/// Whether fold already told the main agent that `task` is ready to test after `since`, the newest completion of its children. A notice of the same time counts, because it was written after the completion it answers.
async fn notice_sent(
    conn: &mut fold_store::SqliteConnection,
    task: TaskId,
    since: Option<Timestamp>,
) -> Result<bool, StoreError> {
    let head = notice_head(task);
    let threads = messages::thread_page(
        conn,
        &ThreadFilter {
            task: Some(task),
            ..ThreadFilter::default()
        },
        NOTICE_THREADS,
    )
    .await?;
    let ids: Vec<_> = threads.iter().map(|thread| thread.thread).collect();
    if ids.is_empty() {
        return Ok(false);
    }
    Ok(messages::threads(conn, &ids).await?.iter().any(|message| {
        message.sender == Sender::Fold
            && message.task == Some(task)
            && message.body.starts_with(&head)
            && since.is_none_or(|since| message.created_at >= since)
    }))
}

/// The `[preview]` of main's `fold-checks.toml`, or why there is none.
#[derive(Debug, Clone, PartialEq, Eq)]
enum MainPreview {
    Section(Preview),
    NoSection,
    InvalidFile,
}

async fn main_preview(
    store: &fold_store::Store,
    workspaces: &WorkspaceService,
) -> Result<MainPreview, TaskError> {
    let head = workspaces::head(store.read())
        .await?
        .ok_or(StoreError::Corrupt("refs.main"))?;
    let input = workspaces
        .checks_input(head.tree_hash, head.tree_hash)
        .await
        .map_err(|error| TaskError::Fold(FoldError::from(error)))?;
    Ok(match input.file {
        None => MainPreview::NoSection,
        Some(text) => match ChecksFile::parse(&text) {
            Ok(file) => file
                .preview
                .map_or(MainPreview::NoSection, MainPreview::Section),
            Err(_) => MainPreview::InvalidFile,
        },
    })
}

/// The text of the notice: the first line names the task, the rest the preview commands.
fn notice_text(task: TaskId, preview: &MainPreview) -> String {
    let head = notice_head(task);
    let how = match preview {
        MainPreview::Section(preview) => {
            let seed = preview
                .seed
                .as_deref()
                .map(|seed| format!(" Seed it with `{seed}`."))
                .unwrap_or_default();
            format!(
                "Start the preview with `{}`.{seed} Open it at {}.",
                preview.up, preview.url
            )
        }
        MainPreview::NoSection => "main's fold-checks.toml has no [preview] section, so fold has no commands to start the preview.".to_owned(),
        MainPreview::InvalidFile => "main's fold-checks.toml is invalid, so fold cannot read its [preview] section.".to_owned(),
    };
    format!(
        "{head} Every child is Done. {how} Run the whole user flow, then call record_flow_test with the result and the evidence."
    )
}

/// Writes the notice for `task` to the main agent in the caller's write, unless one stands after the newest child completion; the check repeats here, in the writer, so two passes never send two. Returns whether it wrote. Nothing is written when no agent holds the main tag.
async fn tell_main_in_tx(
    tx: &mut WriteTx,
    buffer: &mut EventBuffer,
    task: TaskId,
    preview: &MainPreview,
    now: Timestamp,
) -> Result<bool, TaskError> {
    let Some(loaded) = tasks::load_facts(tx.conn(), &[task]).await?.pop() else {
        return Ok(false);
    };
    if loaded.archived
        || !awaits_flow_test(&loaded.container)
        || notice_sent(tx.conn(), task, loaded.container.newest_child_completion).await?
    {
        return Ok(false);
    }
    let main = main_agents(tx.conn()).await?;
    if main.is_empty() {
        return Ok(false);
    }
    let recipients = main
        .iter()
        .map(|agent| Recipient {
            target: Target::Worker(WorkerName::main(agent)),
            addressed_as: AddressedAs::Agent,
        })
        .collect();
    let body = MessageBody::parse(notice_text(task, preview))?;
    send_from_fold_in_tx(tx, buffer, recipients, (task, None), &body, now)
        .await
        .map_err(|error| TaskError::Fold(FoldError::from(error)))?;
    Ok(true)
}

/// Tells the main agent of each feature parent that becomes ready to test: after each stored `task.completed` (a lead check, a human task marked Done, a container that the container rule completed) and each `proposal.integrated`, whose completion writes no `task.completed`, it reads the parents of the completed task and sends the notice that [`TaskService::announce_ready_features`] decides on. After the bus dropped events it reads every feature parent. It ends when the project closes.
pub async fn follow_ready_features(
    service: TaskService,
    workspaces: WorkspaceService,
    bus: EventBus,
    mut events: broadcast::Receiver<BusMessage>,
) {
    let mut closing = bus.closing();
    loop {
        let child = tokio::select! {
            biased;
            _ = closing.wait_for(|closed| *closed) => return,
            received = events.recv() => match received {
                Ok(BusMessage::Durable(event))
                    if event.event_type == types::TASK_COMPLETED
                        || event.event_type == types::PROPOSAL_INTEGRATED =>
                {
                    let Some(task) = event.task else { continue };
                    Some(task)
                }
                Ok(_) => continue,
                Err(RecvError::Lagged(_)) => None,
                Err(RecvError::Closed) => return,
            },
        };
        if let Err(error) = service.announce_ready_features(&workspaces, child).await {
            tracing::warn!(
                code = error.log_code(),
                "the ready-to-test notice was not sent; the flow_test wait of the feature parent still shows"
            );
        }
    }
}
