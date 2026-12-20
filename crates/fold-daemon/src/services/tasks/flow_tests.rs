use std::collections::BTreeSet;

use fold_core::container::{
    StaleFlowOrigin, awaits_flow_test, ready_for_flow_test, stale_flow_origin,
};
use fold_core::events::types;
use fold_core::policy::{self, Starter};
use fold_core::reviews::checks::{ChecksFile, Preview};
use fold_core::{
    Actor, AddressedAs, FoldError, HumanName, MessageBody, NewEvent, Recipient, RevisionId, Target,
    TaskId, TaskStatus, Timestamp, WorkerName, codes,
};
use fold_store::tasks::flow_tests::{self, Recorder};
use fold_store::{StoreError, WriteTx, agents, tasks, workspaces};
use serde_json::json;
use tokio::sync::broadcast::{self, error::RecvError};

use super::views::main_agents;
use super::{TaskError, TaskService, recompute, task_not_found};
use crate::services::agents::starter_of;
use crate::services::events::{BusMessage, EventBuffer, EventBus};
use crate::services::messages::send_from_fold_in_tx;
use crate::services::random_secret;
use crate::services::workspaces::WorkspaceService;

/// The longest evidence text of a flow test, in characters.
pub const MAX_EVIDENCE_CHARS: usize = 20_000;

/// The `result` in the data of `flow_test.recorded` for a test that passed.
pub const RESULT_PASSED: &str = "passed";
/// The `result` in the data of `flow_test.recorded` for a test that failed.
pub const RESULT_FAILED: &str = "failed";

/// A human verifies this revision independently; the daemon creates no checkout.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FlowTestStart {
    pub origin: String,
    pub revision: RevisionId,
}

/// A report identifies the exact human start or the main agent's copy, never a path or a
/// revision parsed from the evidence.
#[derive(Debug, Clone, Copy)]
pub struct FlowTestReport<'a> {
    pub origin: &'a str,
    pub copy: Option<&'a str>,
    pub passed: bool,
    pub evidence: &'a str,
}

/// What `record_flow_test` stored.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FlowTestRecorded {
    pub task: TaskId,
    pub passed: bool,
    /// Whether the feature parent is Done. A retest never reopens a completed feature.
    pub done: bool,
}

impl TaskService {
    /// Capture the target before the signed-in person runs the flow. Only this person can
    /// report against the start, and only on this feature in this project.
    pub async fn start_flow_test(
        &self,
        human: &HumanName,
        task: TaskId,
    ) -> Result<FlowTestStart, TaskError> {
        self.store
            .write(async |tx| {
                let facts = feature_facts(tx, task).await?;
                require_ready(&facts, &Starter::Human)?;
                let origin = random_secret()?;
                let revision = flow_tests::start_human(tx, task, human, &origin, self.clock.now())
                    .await?
                    .ok_or_else(|| {
                        FoldError::new(codes::REVISION_NOT_FOUND, "main has no revision")
                            .with_hint("run `fld init` to create the first revision")
                    })?;
                Ok(FlowTestStart { origin, revision })
            })
            .await
    }

    /// Validate the capture and append a verdict, its small public event and any resulting
    /// completions in the same project transaction. A retried verdict emits nothing.
    pub async fn record_flow_test(
        &self,
        actor: &Actor,
        task: TaskId,
        report: FlowTestReport<'_>,
    ) -> Result<FlowTestRecorded, TaskError> {
        let mut buffer = EventBuffer::new();
        let done = self
            .store
            .write(async |tx| {
                record_in_tx(tx, &mut buffer, actor, task, report, self.clock.now()).await
            })
            .await?;
        self.bus.publish(buffer);
        Ok(FlowTestRecorded {
            task,
            passed: report.passed,
            done,
        })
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
            if !flow_tests::notice_sent(&mut conn, loaded.task, loaded.container.child_boundary())
                .await?
            {
                ready.push(loaded.task);
            }
        }
        Ok(ready)
    }
}

async fn feature_facts(tx: &mut WriteTx, task: TaskId) -> Result<tasks::LoadedFacts, TaskError> {
    tasks::load_facts(tx.conn(), &[task])
        .await?
        .pop()
        .ok_or_else(|| task_not_found(task))
}

fn require_ready(facts: &tasks::LoadedFacts, starter: &Starter) -> Result<(), TaskError> {
    let task = facts.task;
    if facts.archived {
        let hint = if *starter == Starter::Human {
            "open a feature parent that is not archived to start a flow test"
        } else {
            "an archived task takes no flow test; call get_task on the feature parent that is not archived"
        };
        return Err(
            FoldError::new(codes::TASK_CLOSED, format!("{task} is archived"))
                .with_details([("reason", json!("archived")), ("task", json!(task))])
                .with_hint(hint)
                .into(),
        );
    }
    ready_for_flow_test(&facts.container).map_err(|error| refusal_for(error, starter, task))
}

async fn record_in_tx(
    tx: &mut WriteTx,
    buffer: &mut EventBuffer,
    actor: &Actor,
    task: TaskId,
    report: FlowTestReport<'_>,
    now: Timestamp,
) -> Result<bool, TaskError> {
    let starter = starter_of(tx, actor).await?;
    policy::can_record_flow_test(&starter).map_err(FoldError::from)?;
    let FlowTestReport {
        origin,
        copy,
        passed,
        evidence,
    } = report;
    check_evidence(evidence)?;
    let facts = feature_facts(tx, task).await?;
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
    let resolved = flow_tests::resolve(tx.conn(), task, by, copy, origin).await?;
    // The stored receipt stands even if work changed while the response was in transit.
    if let Some((was_passed, was_evidence)) = resolved.as_ref().and_then(|row| row.report.as_ref())
    {
        if *was_passed == passed && was_evidence == evidence {
            return Ok(facts.status == TaskStatus::Done);
        }
        let hint = if starter == Starter::Human {
            "read the saved result on the feature; to record another result, start a new test"
        } else {
            "call get_task to read the saved result; to record another result, call create_main_copy and retest"
        };
        return Err(FoldError::new(
            codes::FLOW_ORIGIN_CONFLICT,
            "a different result was already recorded for this test",
        )
        .with_detail("task", json!(task))
        .with_hint(hint)
        .into());
    }
    require_ready(&facts, &starter)?;
    let resolved = resolved.ok_or_else(|| invalid_origin(&starter, task))?;
    if let Some(stale) = stale_flow_origin(&facts.container, resolved.fact) {
        return Err(stale_origin(&starter, task, stale).into());
    }
    flow_tests::insert(tx, task, origin, passed, evidence, by, now).await?;
    let result = if passed { RESULT_PASSED } else { RESULT_FAILED };
    let event = NewEvent::new(types::FLOW_TEST_RECORDED, actor.event_actor())?
        .task(task)
        .data(json!({"result": result}))?;
    buffer.append(tx, &event, now).await?;
    buffer.extend(recompute(tx, &[task], now).await?.events);
    Ok(tasks::fetch(tx.conn(), task)
        .await?
        .ok_or_else(|| task_not_found(task))?
        .status
        == TaskStatus::Done)
}

fn invalid_origin(starter: &Starter, task: TaskId) -> FoldError {
    let hint = if *starter == Starter::Human {
        "sign in as the person who started the test on this feature, or start a new test and verify the revision shown"
    } else {
        "reload the tool schema, call create_main_copy and retest; pass copy and origin from that exact call to record_flow_test"
    };
    FoldError::new(
        codes::FLOW_ORIGIN_INVALID,
        "this test reference does not identify a valid start for this report",
    )
    .with_detail("task", json!(task))
    .with_hint(hint)
}

fn stale_origin(starter: &Starter, task: TaskId, stale: StaleFlowOrigin) -> FoldError {
    let (reason, message) = match stale {
        StaleFlowOrigin::ChildrenChanged => (
            "children_changed",
            "this test started before all current child work was complete",
        ),
        StaleFlowOrigin::NewerTest => (
            "newer_test",
            "a result from a newer test of this feature has already been recorded",
        ),
    };
    let hint = if *starter == Starter::Human {
        "review the latest result, then start a new test and repeat the flow on the revision shown"
    } else {
        "call get_task, then create_main_copy and retest the whole flow; report the new copy and origin"
    };
    FoldError::new(codes::FLOW_ORIGIN_STALE, message)
        .with_details([("task", json!(task)), ("reason", json!(reason))])
        .with_hint(hint)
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
        "#{task} is ready to test. Every child is Done. Call create_main_copy and work only in that copy. {how} Run the whole user flow, then call record_flow_test with its copy and origin, the result and the evidence."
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
    let boundary = loaded.container.child_boundary();
    if loaded.archived
        || !awaits_flow_test(&loaded.container)
        || flow_tests::notice_sent(tx.conn(), task, boundary).await?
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
    flow_tests::mark_notice_sent(tx, task, boundary).await?;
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
