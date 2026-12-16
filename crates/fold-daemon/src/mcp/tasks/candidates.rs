use fold_core::{Actor, FoldError, MilestoneId, codes};
use fold_store::tasks::candidates::MilestoneScope;
use rmcp::model::JsonObject;
use rmcp::schemars::JsonSchema;
use serde::Deserialize;
use serde_json::{Value, json};

use super::{id, plan_preview, plan_registry};
use crate::http::candidates::{
    PlanCandidatePage, PlanCandidateSummary, PlanCandidateView, PlanDecisionAction,
};
use crate::mcp::error::from_task;
use crate::mcp::{FoldServer, parse};
use crate::services::tasks::{PlanOptions, PlanSource, TaskError, TaskService};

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
    match preview.candidate {
        Some(plan) => Ok(receipt(&plan.try_into()?)),
        None => {
            let mut value = plan_preview(draft, preview.tasks, &preview.problems);
            if let Some(digest) = preview.draft_digest {
                value["draft_digest"] = Value::String(digest);
            }
            Ok(value)
        }
    }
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
                PlanDecisionAction::ApproveAndPublish | PlanDecisionAction::TerminalConsent => {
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
            let plan = PlanCandidateView::try_from(candidate)?;
            let mut value = receipt(&plan.summary);
            value["author"] = json!(plan.summary.author);
            value["created_at"] = json!(plan.summary.created_at);
            value["source_draft"] = json!(plan.summary.source_draft);
            value["scope"] = json!(plan.summary.scope);
            value["review_all"] = json!(plan.summary.review_all);
            value["frozen_tasks"] = json!(plan.tasks);
            Ok(value)
        }
        (None, Some(milestone)) if !listing && input.version.is_none() => {
            let (revision, plans) = tasks.milestone_plans(milestone_id(&milestone)?).await.map_err(candidate_error)?;
            let plans = plans.into_iter().map(PlanCandidateSummary::try_from).collect::<Result<Vec<_>, _>>()?;
            Ok(json!({"revision": revision, "plans": plans}))
        }
        (None, None) if input.version.is_none() => {
            let page = tasks.plan_candidates(input.pending_only.unwrap_or(false), input.after.as_deref(), input.limit)
                .await.map_err(candidate_error)?;
            Ok(json!(PlanCandidatePage::try_from(page)?))
        }
        _ => Err(FoldError::new(codes::INVALID_REQUEST, "incompatible plan candidate selectors")
            .with_hint("give name with optional version, milestone alone, or list with optional pending_only, after and limit")),
    }
}
