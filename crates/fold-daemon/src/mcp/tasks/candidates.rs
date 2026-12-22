use fold_core::policy::PlanRoute;
use fold_core::tasks::PlanRef;
use fold_core::tasks::amendments::{CandidateKind, Exposure, Failure, Operation};
use fold_core::{Actor, FoldError, MilestoneId, codes};
use fold_store::tasks::candidates::MilestoneScope;
use rmcp::model::JsonObject;
use rmcp::schemars::JsonSchema;
use serde::Deserialize;
use serde_json::{Value, json};

use super::{
    PROPOSE_REPLAN, PlannedTaskInput, id, plan_preview, plan_registry, planned_models,
    planned_tasks,
};
use crate::http::candidates::{
    EscalationView, GoalHistoryView, MilestoneReplansView, PlanCandidatePage, PlanCandidateSummary,
    PlanCandidateView, PlanDecisionAction, PlanKindView, marked_summaries,
};
use crate::mcp::error::from_task;
use crate::mcp::{FoldServer, parse};
use crate::services::tasks::{
    PlanOptions, PlanPreview, PlanSource, ReplanInput, TaskError, TaskService,
};

#[derive(Debug, Deserialize, JsonSchema)]
#[schemars(crate = "rmcp::schemars")]
#[serde(deny_unknown_fields)]
pub struct CandidateInput {
    /// A stable plan name: 1 to 80 ASCII letters, digits, - or _.
    pub name: String,
    /// 0 for a new plan, otherwise its latest version from get_plan_candidate.
    #[serde(deserialize_with = "crate::mcp::args::version")]
    pub expected_version: u32,
    /// A unique key for this preparation. Reuse it only to retry the same input after a lost reply.
    pub request_key: String,
    /// What this exact version will publish, for the human reviewing the plan.
    pub summary: String,
    /// The discussion's message id, such as m-41, when there is one.
    pub thread: Option<String>,
    /// Required for milestone work. Leave it out only for a standalone plan.
    pub scope: Option<MilestoneScopeInput>,
    /// Validate only, without saving a version or creating tasks. Defaults to false.
    #[serde(default)]
    pub dry_run: bool,
    /// Personal milestone drafts only: pass the draft_digest returned by publish_task_plan with candidate and dry_run true for the exact draft the user approved.
    pub draft_digest: Option<String>,
    /// Personal main only: the user's words approving this milestone plan in the terminal. Never authorizes supervised work.
    pub approval: Option<String>,
    /// Milestone work only: why this plan serves the milestone, 1 to 2000 characters. Leave it out when the summary says it.
    #[serde(default)]
    pub reason: Option<String>,
    /// Milestone work only: the keys of the goal version's criteria this plan serves, such as ["sync"]. A criterion outside the milestone goes to a person under a delegation.
    #[serde(default)]
    pub criteria: Vec<String>,
    /// Milestone work only: what the plan brings in beyond the project's own work. Leave it out when it brings in nothing.
    #[serde(default)]
    pub exposure: Option<ExposureInput>,
}

/// A provider, payer, spending or external resource a delegation does not list always goes to a person; a fallback model never stands in for a provider. A task's model in the omp form provider/id names its provider without being listed here.
#[derive(Debug, Default, Deserialize, JsonSchema)]
#[schemars(crate = "rmcp::schemars")]
#[serde(deny_unknown_fields)]
pub struct ExposureInput {
    /// Providers, as omp names them, such as openai-codex.
    #[serde(default)]
    pub providers: Vec<String>,
    /// Fold accounts that pay for the work, by name.
    #[serde(default)]
    pub payers: Vec<String>,
    /// The spending the change needs, in micro-dollars (1000000 is one dollar).
    #[serde(default)]
    pub spend_micro_usd: Option<u64>,
    /// External resources the change reaches, such as a hosted queue.
    #[serde(default)]
    pub external_resources: Vec<String>,
}

impl ExposureInput {
    pub(super) fn exposure(self) -> Exposure {
        Exposure {
            providers: self.providers.into_iter().collect(),
            payers: self.payers.into_iter().collect(),
            spend_micro_usd: self.spend_micro_usd,
            external_resources: self.external_resources.into_iter().collect(),
        }
    }
}

#[derive(Debug, Deserialize, JsonSchema)]
#[schemars(crate = "rmcp::schemars")]
#[serde(deny_unknown_fields)]
pub struct MilestoneScopeInput {
    /// The approved goal's id, such as G-1.
    pub goal: String,
    /// The active approved version from get_goal, not a pending replacement.
    #[serde(deserialize_with = "crate::mcp::args::version")]
    pub goal_version: u32,
    /// The milestone id in this version, such as MS-1.
    pub milestone: String,
    /// Current published revision from get_plan_candidate with milestone, 0 for the first publication.
    pub expected_plan_revision: u32,
}

fn milestone_id(text: &str) -> Result<MilestoneId, FoldError> {
    id(text).map_err(|error| error.with_hint("call get_goal for a milestone id such as MS-1"))
}

impl CandidateInput {
    /// Either dry-run flag forbids writes. Never silently choose between two descriptions of consent.
    pub(super) fn for_draft(
        mut self,
        dry_run: bool,
        summary: Option<String>,
        approval: Option<String>,
    ) -> Result<Self, FoldError> {
        if summary.as_ref().is_some_and(|text| text != &self.summary)
            || matches!((&approval, &self.approval), (Some(a), Some(b)) if a != b)
        {
            return Err(FoldError::new(codes::INVALID_REQUEST, "the draft and candidate give conflicting summary or approval text")
                .with_hint("give summary once in candidate; only personal main supplies terminal approval there"));
        }
        self.dry_run |= dry_run;
        self.approval = self.approval.or(approval);
        Ok(self)
    }

    fn options(self) -> Result<PlanOptions, FoldError> {
        let scope = match self.scope {
            Some(scope) => Some(MilestoneScope {
                goal: id(&scope.goal).map_err(|error| {
                    error.with_hint("call list_goals for a goal id such as G-1")
                })?,
                goal_version: scope.goal_version,
                milestone: milestone_id(&scope.milestone)?,
                expected_plan_revision: scope.expected_plan_revision,
            }),
            None => None,
        };
        Ok(PlanOptions {
            name: self.name,
            expected_version: self.expected_version,
            request_key: self.request_key,
            summary: self.summary,
            scope,
            thread: self
                .thread
                .as_deref()
                .map(id)
                .transpose()
                .map_err(|error| {
                    error.with_hint(
                        "call get_inbox for the message id of the discussion, such as m-41",
                    )
                })?,
            dry_run: self.dry_run,
            draft_digest: self.draft_digest,
            approval: self.approval,
            kind: CandidateKind::Plan,
            reason: self.reason,
            criteria: self.criteria,
            operations: Vec::new(),
            exposure: self.exposure.unwrap_or_default().exposure(),
            preview_digest: None,
        })
    }
}

/// The writer checks the caller's current role even for legacy calls without a candidate.
pub(super) fn publication_error(error: TaskError) -> FoldError {
    let error = from_task(error);
    match error.code() {
        codes::PLAN_APPROVAL_REQUIRED => error.with_hint(
            "supervised main must pass candidate with name, expected_version, request_key and summary; check get_plan_candidate before retrying and wait for human approval",
        ),
        _ => error,
    }
}

fn candidate_error(error: TaskError) -> FoldError {
    let error = from_task(error);
    match error.code() {
        codes::MAIN_AGENT_REQUIRED => error.with_hint(
            "ask main to handle the candidate; area leads use get_task_plan for visible drafts and publish their own area's work without candidate",
        ),
        codes::PLAN_VERSION_STALE if error.details().and_then(|details| details.get("reason")).and_then(Value::as_str) == Some("draft_changed") => error,
        codes::PLAN_VERSION_STALE => error.with_hint(
            "read get_plan_candidate by name and, for milestone work, by milestone; compare the latest version and published revision before preparing a replacement",
        ),
        codes::PLAN_REQUEST_CONFLICT => error.with_hint(
            "read get_plan_candidate for the original result; use a new request_key for different work",
        ),
        codes::PLAN_DECISION_CONFLICT => error.with_hint(
            "read get_plan_candidate for the recorded decision and any task ids; do not republish the work",
        ),
        codes::GOAL_NOT_APPROVED | codes::GOAL_VERSION_STALE => error.with_hint(
            "call get_goal to find the active approved version; wait for a human decision if there is none",
        ),
        codes::MILESTONE_BLOCKED => error.with_hint(
            "read get_goal for the milestone prerequisites and get_plan_candidate with milestone for published plans; resolve blockers before publishing",
        ),
        _ => error,
    }
}

pub(super) async fn prepare(
    server: &FoldServer,
    actor: &Actor,
    source: PlanSource<'_>,
    candidate: CandidateInput,
) -> Result<Value, FoldError> {
    let draft = match &source {
        PlanSource::Draft(name) => Some(*name),
        PlanSource::Direct(_, _) => None,
    };
    let preview = server
        .tasks
        .prepare_plan(actor, source, candidate.options()?, plan_registry(server))
        .await
        .map_err(candidate_error)?;
    answer(draft, preview)
}

fn answer(draft: Option<&str>, preview: PlanPreview) -> Result<Value, FoldError> {
    let mut value = match preview.candidate {
        Some(plan) => receipt(&plan.try_into()?),
        None => {
            let mut value = plan_preview(draft, preview.tasks, &preview.problems);
            if let Some(digest) = preview.draft_digest {
                value["draft_digest"] = Value::String(digest);
            }
            value
        }
    };
    if let Some(route) = &preview.route {
        value["route"] = json!(match route {
            PlanRoute::Delegated => "delegated",
            PlanRoute::Human { .. } => "human",
            PlanRoute::Terminal => "terminal",
        });
    }
    if !preview.escalations.is_empty() {
        value["escalations"] = json!(
            preview
                .escalations
                .iter()
                .map(|(escalation, hint)| {
                    let mut item = json!(EscalationView::from(escalation));
                    item["hint"] = json!(hint);
                    item
                })
                .collect::<Vec<_>>()
        );
    }
    Ok(value)
}

/// Keep publication ids distinct from the original frozen task descriptions, even on a replay.
fn receipt(plan: &PlanCandidateSummary) -> Value {
    let mut value = json!({
        "plan": plan.name,
        "version": plan.version,
        "latest_version": plan.latest_version,
        "summary": plan.summary,
    });
    if let Some(thread) = &plan.thread {
        value["thread"] = json!(thread);
    }
    if plan.kind != PlanKindView::Plan {
        value["kind"] = json!(plan.kind);
    }
    if plan.scope.is_some() {
        value["route"] = json!(plan.route);
    }
    let state = match &plan.decision {
        Some(decision) => {
            value["decision"] = json!({
                "action": decision.action,
                "actor": decision.actor,
                "at": decision.at,
                "reason": decision.reason,
            });
            match decision.action {
                PlanDecisionAction::RequestChanges => "changes_requested",
                PlanDecisionAction::ApproveAndPublish
                | PlanDecisionAction::TerminalConsent
                | PlanDecisionAction::Delegated => {
                    value["tasks"] = json!(decision.tasks);
                    "published"
                }
            }
        }
        None if plan.version != plan.latest_version => "superseded",
        None => "awaiting_approval",
    };
    value["state"] = json!(state);
    value
}

#[derive(Debug, Deserialize, JsonSchema)]
#[schemars(crate = "rmcp::schemars")]
#[serde(deny_unknown_fields)]
pub(super) struct GetPlanCandidateInput {
    /// Read one plan by name. Leave out to list candidates.
    name: Option<String>,
    /// With name only: the exact version, starting at 1. Leave out for latest.
    #[serde(default, deserialize_with = "crate::mcp::args::optional_version")]
    version: Option<u32>,
    /// Pass alone to get the milestone's published revision and plan summaries, for example MS-1.
    milestone: Option<String>,
    /// List only plans awaiting human approval. Without name or milestone only.
    pending_only: Option<bool>,
    /// Continue the list after the previous page's next plan name.
    after: Option<String>,
    /// List page size, up to 100. Defaults to 25.
    limit: Option<u32>,
}

pub(super) async fn get(
    tasks: &TaskService,
    actor: &Actor,
    arguments: &JsonObject,
) -> Result<Value, FoldError> {
    tasks
        .require_plan_reader(actor)
        .await
        .map_err(candidate_error)?;
    let input: GetPlanCandidateInput = parse(arguments)?;
    let listing = input.pending_only.is_some() || input.after.is_some() || input.limit.is_some();
    match (input.name, input.milestone) {
        (Some(name), None) if !listing => {
            let candidate = tasks.plan_candidate(&name, input.version).await.map_err(|error| {
                let error = candidate_error(error);
                if error.code() == codes::NOT_FOUND {
                    error.with_hint("call get_plan_candidate without arguments to find the plan name and latest version")
                } else {
                    error
                }
            })?;
            let escalations = tasks.plan_escalations(&candidate).await.map_err(candidate_error)?;
            let plan = PlanCandidateView::with_escalations(candidate, &escalations)?;
            let mut value = receipt(&plan.summary);
            value["author"] = json!(plan.summary.author);
            value["created_at"] = json!(plan.summary.created_at);
            value["source_draft"] = json!(plan.summary.source_draft);
            value["scope"] = json!(plan.summary.scope);
            value["review_all"] = json!(plan.summary.review_all);
            value["kind"] = json!(plan.summary.kind);
            if let Some(reason) = &plan.summary.reason {
                value["reason"] = json!(reason);
            }
            if !plan.summary.criteria.is_empty() {
                value["criteria"] = json!(plan.summary.criteria);
            }
            if !plan.summary.operations.is_empty() {
                value["operations"] = json!(plan.summary.operations);
            }
            if let Some(digest) = plan.summary.decision.as_ref().and_then(|d| d.delegation_digest.as_ref()) {
                value["decision"]["delegation_digest"] = json!(digest);
            }
            if !plan.escalations.is_empty() {
                value["escalations"] = json!(plan.escalations);
            }
            value["frozen_tasks"] = json!(plan.tasks);
            Ok(value)
        }
        (None, Some(milestone)) if !listing && input.version.is_none() => {
            let (revision, plans) = tasks.milestone_plans(milestone_id(&milestone)?).await.map_err(candidate_error)?;
            let plans = marked_summaries(tasks, plans).await.map_err(candidate_error)?;
            Ok(json!({"revision": revision, "plans": plans}))
        }
        (None, None) if input.version.is_none() => {
            let (plans, next) = tasks.plan_candidates(input.pending_only.unwrap_or(false), input.after.as_deref(), input.limit)
                .await.map_err(candidate_error)?;
            let plans = marked_summaries(tasks, plans).await.map_err(candidate_error)?;
            Ok(json!(PlanCandidatePage { plans, next }))
        }
        _ => Err(FoldError::new(codes::INVALID_REQUEST, "incompatible plan candidate selectors")
            .with_hint("give name with optional version, milestone alone, or list with optional pending_only, after and limit")),
    }
}

/// One named change of published work. A new task it creates is one of tasks, named by its key.
#[derive(Debug, Deserialize, JsonSchema)]
#[schemars(crate = "rmcp::schemars")]
#[serde(tag = "op", rename_all = "snake_case", deny_unknown_fields)]
pub(super) enum OperationInput {
    /// Split an unstarted task of this milestone: the new tasks of into become its linked children, and it completes when they are done. Give each child parent set to the task, its area label and kind, at least its human review mark and hold, and all its needs.
    Split {
        /// The task to split, such as T-4: never claimed, never in a workspace, not done, with no plain checklist step left.
        task: String,
        /// The keys of the new children in tasks.
        into: Vec<String>,
    },
    /// Make one unstarted task of this milestone wait for another task of it. This is how work is reordered.
    Order {
        /// The task that waits, such as T-5.
        task: String,
        /// The task it waits for, such as T-4.
        after: String,
    },
    /// Give an unstarted task of this milestone a new prerequisite.
    AddPrerequisite {
        /// The task that waits, such as T-5.
        task: String,
        /// An existing task such as T-3, or the key of a new task in tasks.
        needs: String,
    },
    /// Make an existing task that no milestone owns the milestone's own, whatever its status, also a task of a stand-alone plan. An adoption has only adopt operations and no tasks, and takes the route of a change: main adopts under the goal's granted delegation, or as personal main with the user's words, and otherwise a person decides it; get_adoption_preview lists the tasks that can join.
    Adopt {
        /// The task to adopt, such as T-9.
        task: String,
    },
    /// Answer the latest failure of a criterion of this milestone, or the newest failed flow test of its feature parent, with one corrective task.
    Retry {
        /// The key of the corrective task in tasks. Under a feature parent its parent is that feature; otherwise it is in the area of the failed work.
        task: String,
        /// The failed criterion's key, with evidence. Leave out for a flow test.
        #[serde(default)]
        criterion: Option<String>,
        /// The number of the criterion's latest failed evidence, from get_goal_progress.
        #[serde(default)]
        evidence: Option<u32>,
        /// The feature parent whose newest flow test failed, such as T-2. Leave out for a criterion.
        #[serde(default)]
        feature: Option<String>,
    },
}

fn task_ref(text: &str) -> Result<fold_core::TaskId, FoldError> {
    id(text).map_err(|error| {
        error.with_hint("call get_milestone for the milestone's tasks, such as T-4")
    })
}

impl OperationInput {
    fn operation(self) -> Result<Operation, FoldError> {
        Ok(match self {
            Self::Split { task, into } => Operation::Split {
                task: task_ref(&task)?,
                into,
            },
            Self::Order { task, after } => Operation::Order {
                task: task_ref(&task)?,
                after: task_ref(&after)?,
            },
            Self::AddPrerequisite { task, needs } => Operation::AddPrerequisite {
                task: task_ref(&task)?,
                needs: PlanRef::parse(&needs),
            },
            Self::Adopt { task } => Operation::Adopt {
                task: id(&task).map_err(|error| {
                    error.with_hint(
                        "call get_adoption_preview for the tasks that can join, such as T-9",
                    )
                })?,
            },
            Self::Retry {
                task,
                criterion,
                evidence,
                feature,
            } => {
                let failure = match (criterion, evidence, feature) {
                    (Some(key), Some(evidence), None) => Failure::Criterion { key, evidence },
                    (None, None, Some(feature)) => Failure::Flow {
                        feature: task_ref(&feature)?,
                    },
                    _ => {
                        return Err(FoldError::new(
                            codes::INVALID_REQUEST,
                            "a retry names one failure",
                        )
                        .with_detail("reason", json!("retry_failure"))
                        .with_hint("give criterion with evidence, or feature alone"));
                    }
                };
                Operation::Retry { failure, task }
            }
        })
    }
}

#[derive(Debug, Deserialize, JsonSchema)]
#[schemars(crate = "rmcp::schemars")]
#[serde(deny_unknown_fields)]
pub(super) struct ProposeReplanInput {
    /// The approved goal's id, such as G-1.
    goal: String,
    /// The goal's active approved version from get_goal.
    #[serde(deserialize_with = "crate::mcp::args::version")]
    expected_goal_version: u32,
    /// The milestone whose published work changes, such as MS-1.
    milestone: String,
    /// The milestone's current published revision from get_plan_candidate with milestone. Each published change makes it one higher.
    expected_plan_revision: u32,
    /// A stable name for this change: 1 to 80 ASCII letters, digits, - or _.
    name: String,
    /// 0 for a new name, otherwise its latest version from get_plan_candidate.
    #[serde(deserialize_with = "crate::mcp::args::version")]
    expected_version: u32,
    /// A unique key for this change. Reuse it only to retry the same input after a lost reply.
    request_key: String,
    /// What this change does, for the person who reads it.
    summary: String,
    /// Why the milestone's work must change, such as the failure it answers: 1 to 2000 characters.
    reason: String,
    /// The keys of the goal version's criteria this change serves, such as ["sync"]. A retry of a criterion lists it.
    #[serde(default)]
    criteria: Vec<String>,
    /// The changes in order: split, order, add_prerequisite or retry, each new task in tasks named by exactly one of them; or only adopt, with no tasks, to adopt existing tasks.
    operations: Vec<OperationInput>,
    /// With only adopt operations: the digest from get_adoption_preview with exactly the adopted tasks. fold adopts them directly only if they are still as that preview showed; a staged adoption does not need it.
    preview_digest: Option<String>,
    /// The new tasks the operations name by key, in the form of create_task_plan. Leave out when the change creates no task.
    #[serde(default)]
    tasks: Vec<PlannedTaskInput>,
    /// The discussion's message id, such as m-41, when there is one.
    thread: Option<String>,
    /// Check only: get the route and each escalation without saving or changing anything. Defaults to false.
    #[serde(default)]
    dry_run: bool,
    /// Personal main only: the user's words approving this exact change or adoption, for one the delegation does not cover.
    approval: Option<String>,
    /// What the change brings in beyond the project's own work. Leave it out when it brings in nothing.
    #[serde(default)]
    exposure: Option<ExposureInput>,
}

pub(super) async fn propose(
    server: &FoldServer,
    actor: &Actor,
    arguments: &JsonObject,
) -> Result<Value, FoldError> {
    let input: ProposeReplanInput = parse(arguments)?;
    let models = planned_models(&input.tasks, false)?;
    let tasks = planned_tasks(input.tasks, PROPOSE_REPLAN)?;
    let scope = MilestoneScope {
        goal: id(&input.goal)
            .map_err(|error| error.with_hint("call list_goals for a goal id such as G-1"))?,
        goal_version: input.expected_goal_version,
        milestone: milestone_id(&input.milestone)?,
        expected_plan_revision: input.expected_plan_revision,
    };
    let operations = input
        .operations
        .into_iter()
        .map(OperationInput::operation)
        .collect::<Result<_, _>>()?;
    let thread = input
        .thread
        .as_deref()
        .map(id)
        .transpose()
        .map_err(|error| {
            error.with_hint("call get_inbox for the message id of the discussion, such as m-41")
        })?;
    let replan = ReplanInput {
        scope,
        name: input.name,
        expected_version: input.expected_version,
        request_key: input.request_key,
        summary: input.summary,
        reason: input.reason,
        criteria: input.criteria,
        operations,
        tasks,
        models,
        exposure: input.exposure.unwrap_or_default().exposure(),
        thread,
        dry_run: input.dry_run,
        approval: input.approval,
        preview_digest: input.preview_digest,
    };
    let preview = server
        .tasks
        .propose_replan(actor, replan, plan_registry(server))
        .await
        .map_err(candidate_error)?;
    answer(None, preview)
}

#[derive(Debug, Deserialize, JsonSchema)]
#[schemars(crate = "rmcp::schemars")]
#[serde(deny_unknown_fields)]
pub(super) struct GetReplanInput {
    /// A milestone such as MS-2: its published revisions in order, each with kind, route, reason, operations and decider. Give milestone or goal, not both.
    milestone: Option<String>,
    /// With milestone only: one published revision, from 1. Leave out for all of them.
    #[serde(default, deserialize_with = "crate::mcp::args::optional_version")]
    revision: Option<u32>,
    /// A goal such as G-1: its history in time order, with versions, decisions, delegation grants and withdrawals, milestone revisions, achievements, regressions and the moves of tasks into or out of its milestones.
    goal: Option<String>,
    /// With goal only: continue after this many entries, the next of the previous page.
    after: Option<u32>,
    /// With goal only: page size, up to 500. Defaults to 100.
    limit: Option<u32>,
}

pub(super) async fn get_replan(
    tasks: &TaskService,
    actor: &Actor,
    arguments: &JsonObject,
) -> Result<Value, FoldError> {
    tasks
        .require_plan_reader(actor)
        .await
        .map_err(candidate_error)?;
    let input: GetReplanInput = parse(arguments)?;
    match (input.milestone, input.goal) {
        (Some(milestone), None) if input.after.is_none() && input.limit.is_none() => {
            let milestone = milestone_id(&milestone)?;
            let (revision, revisions) = tasks
                .milestone_replans(milestone)
                .await
                .map_err(candidate_error)?;
            let view = MilestoneReplansView::new(milestone, revision, revisions)?;
            match input.revision {
                None => Ok(json!(view)),
                Some(wanted) => view
                    .replans
                    .into_iter()
                    .find(|replan| replan.revision == wanted)
                    .map(|replan| json!(replan))
                    .ok_or_else(|| {
                        FoldError::new(codes::NOT_FOUND, "no such published revision")
                            .with_hint("call get_replan with milestone alone to list its revisions")
                    }),
            }
        }
        (None, Some(goal)) if input.revision.is_none() => {
            let goal = id(&goal)
                .map_err(|error| error.with_hint("call list_goals for a goal id such as G-1"))?;
            let (rows, next) = tasks
                .goal_history(goal, input.after, input.limit)
                .await
                .map_err(from_task)?;
            Ok(json!(GoalHistoryView::new(goal, rows, next)?))
        }
        _ => Err(
            FoldError::new(codes::INVALID_REQUEST, "incompatible replan selectors").with_hint(
                "give milestone with optional revision, or goal with optional after and limit",
            ),
        ),
    }
}
