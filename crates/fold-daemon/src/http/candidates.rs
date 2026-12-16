use axum::Json;
use axum::extract::{Path, State};
use fold_core::tasks::goals::Object;
use fold_core::{FoldError, GoalId, MessageId, MilestoneId, TaskId, Timestamp, codes};
use fold_store::tasks::candidates::{MilestoneScope, PlanCandidate, PlanDecision};
use serde::{Deserialize, Serialize};
use utoipa::{IntoParams, ToSchema};
use utoipa_axum::router::OpenApiRouter;
use utoipa_axum::routes;

use super::Project;
use super::actor::Human;
use super::error::{ApiError, ApiJson, ApiQuery, ErrorEnvelope};
use super::tasks::id;
use crate::daemon::AppState;
use crate::services::tasks::FrozenTask;

pub(super) fn routes() -> OpenApiRouter<AppState> {
    OpenApiRouter::new()
        .routes(routes!(list_plan_candidates))
        .routes(routes!(get_plan_candidate))
        .routes(routes!(decide_plan))
        .routes(routes!(list_milestone_plans))
}

/// The exact goal and milestone plan revision this candidate was prepared against.
#[derive(Debug, Deserialize, Serialize, ToSchema)]
pub struct PlanScopeView {
    #[schema(value_type = String, example = "G-1")]
    pub goal: GoalId,
    pub goal_version: u32,
    #[schema(value_type = String, example = "MS-1")]
    pub milestone: MilestoneId,
    pub expected_plan_revision: u32,
}

impl From<MilestoneScope> for PlanScopeView {
    fn from(scope: MilestoneScope) -> Self {
        Self {
            goal: scope.goal,
            goal_version: scope.goal_version,
            milestone: scope.milestone,
            expected_plan_revision: scope.expected_plan_revision,
        }
    }
}

#[derive(Debug, Deserialize, Serialize, ToSchema)]
pub struct PublishedPlanTask {
    pub key: String,
    #[schema(value_type = String, example = "T-12")]
    pub id: TaskId,
}

#[derive(Clone, Copy, Debug, Deserialize, Serialize, ToSchema)]
#[serde(rename_all = "snake_case")]
pub enum PlanDecisionAction {
    ApproveAndPublish,
    RequestChanges,
    /// A personal main recorded terminal consent, not an authenticated human action.
    TerminalConsent,
}

#[derive(Debug, Deserialize, Serialize, ToSchema)]
pub struct PlanDecisionView {
    pub action: PlanDecisionAction,
    pub actor: String,
    /// UTC milliseconds.
    #[schema(value_type = i64)]
    pub at: Timestamp,
    #[schema(required = true)]
    pub reason: Option<String>,
    /// The original publication receipt; empty for a return.
    pub tasks: Vec<PublishedPlanTask>,
}

impl TryFrom<PlanDecision> for PlanDecisionView {
    type Error = FoldError;

    fn try_from(decision: PlanDecision) -> Result<Self, Self::Error> {
        let action = match decision.action.as_str() {
            "approve_and_publish" => PlanDecisionAction::ApproveAndPublish,
            "request_changes" => PlanDecisionAction::RequestChanges,
            "terminal_consent" => PlanDecisionAction::TerminalConsent,
            _ => {
                return Err(FoldError::new(
                    codes::INTERNAL_ERROR,
                    "unknown plan decision",
                ));
            }
        };
        Ok(Self {
            action,
            actor: decision.actor,
            at: decision.at,
            reason: decision.reason,
            tasks: decision
                .tasks
                .into_iter()
                .map(|(key, id)| PublishedPlanTask { key, id })
                .collect(),
        })
    }
}

#[derive(Debug, Deserialize, Serialize, ToSchema)]
pub struct PlanCandidateSummary {
    pub name: String,
    pub version: u32,
    /// A newer version makes this one read-only.
    pub latest_version: u32,
    pub summary: String,
    pub author: String,
    /// UTC milliseconds.
    #[schema(value_type = i64)]
    pub created_at: Timestamp,
    #[schema(required = true)]
    pub source_draft: Option<String>,
    #[schema(required = true)]
    pub scope: Option<PlanScopeView>,
    #[schema(value_type = Option<String>, required = true)]
    pub thread: Option<MessageId>,
    /// Whether the project required human review of all proposal tasks at preparation.
    pub review_all: bool,
    #[schema(required = true)]
    pub decision: Option<PlanDecisionView>,
}

impl TryFrom<PlanCandidate> for PlanCandidateSummary {
    type Error = FoldError;

    fn try_from(candidate: PlanCandidate) -> Result<Self, Self::Error> {
        Ok(Self {
            name: candidate.name,
            version: candidate.version,
            latest_version: candidate.latest_version,
            summary: candidate.summary,
            author: candidate.author,
            created_at: candidate.created_at,
            source_draft: candidate.source_draft,
            scope: candidate.scope.map(Into::into),
            thread: candidate.thread,
            review_all: candidate.review_all,
            decision: candidate.decision.map(TryInto::try_into).transpose()?,
        })
    }
}

fn summaries(plans: Vec<PlanCandidate>) -> Result<Vec<PlanCandidateSummary>, FoldError> {
    plans
        .into_iter()
        .map(PlanCandidateSummary::try_from)
        .collect()
}

#[derive(Debug, Deserialize, Serialize, ToSchema)]
pub struct PlanCandidatePage {
    pub plans: Vec<PlanCandidateSummary>,
    /// Pass as after with the same project and filter. Null on the last page.
    #[schema(required = true)]
    pub next: Option<String>,
}

impl TryFrom<(Vec<PlanCandidate>, Option<String>)> for PlanCandidatePage {
    type Error = FoldError;

    fn try_from((plans, next): (Vec<PlanCandidate>, Option<String>)) -> Result<Self, Self::Error> {
        Ok(Self {
            plans: summaries(plans)?,
            next,
        })
    }
}

#[derive(Debug, Deserialize, Serialize, ToSchema)]
pub struct PlanCandidateView {
    pub summary: PlanCandidateSummary,
    /// Frozen tasks in plan order, not the current contents of a mutable draft.
    pub tasks: Vec<FrozenTask>,
}

impl TryFrom<PlanCandidate> for PlanCandidateView {
    type Error = FoldError;

    fn try_from(candidate: PlanCandidate) -> Result<Self, Self::Error> {
        let tasks = serde_json::from_str(&candidate.command)
            .map_err(|_| FoldError::new(codes::INTERNAL_ERROR, "cannot read the frozen plan"))?;
        Ok(Self {
            summary: candidate.try_into()?,
            tasks,
        })
    }
}

#[derive(Debug, Serialize, ToSchema)]
pub struct MilestonePlansView {
    /// Current published revision; zero until the first publication.
    pub revision: u32,
    pub plans: Vec<PlanCandidateSummary>,
}

#[derive(Debug, Deserialize, IntoParams)]
#[serde(deny_unknown_fields)]
#[into_params(parameter_in = Query)]
struct ListPlanCandidatesParams {
    /// Only plans awaiting a decision. Defaults to false.
    pending_only: Option<bool>,
    /// Continue strictly after this plan name.
    after: Option<String>,
    /// Page size. Defaults to 25; values over 100 are capped at 100.
    #[param(minimum = 1, default = 25)]
    limit: Option<u32>,
}

/// The latest version of each plan in ascending plan name order.
#[utoipa::path(
    get,
    path = "/api/v1/projects/{slug}/main/plans",
    operation_id = "list_plan_candidates",
    params(("slug" = String, Path, description = "The project slug"), ListPlanCandidatesParams),
    responses(
        (status = 200, description = "A page of plans", body = PlanCandidatePage),
        (status = 400, description = "`invalid_request`", body = ErrorEnvelope),
        (status = 404, description = "`project_not_found`", body = ErrorEnvelope),
        (status = 503, description = "`project_unavailable`", body = ErrorEnvelope),
        (status = 500, description = "Internal error", body = ErrorEnvelope),
    )
)]
async fn list_plan_candidates(
    Project(project): Project,
    ApiQuery(params): ApiQuery<ListPlanCandidatesParams>,
) -> Result<Json<PlanCandidatePage>, ApiError> {
    let page = project
        .tasks
        .plan_candidates(
            params.pending_only.unwrap_or(false),
            params.after.as_deref(),
            params.limit,
        )
        .await?;
    Ok(Json(page.try_into()?))
}

fn exact_version(text: &str) -> Result<u32, ApiError> {
    text.parse::<u32>()
        .ok()
        .filter(|v| *v > 0)
        .ok_or_else(|| ApiError::invalid_request("the plan version must be a positive number"))
}

/// The complete plan as frozen, including any decision on this exact version.
#[utoipa::path(
    get,
    path = "/api/v1/projects/{slug}/main/plans/{name}/versions/{version}",
    operation_id = "get_plan_candidate",
    params(
        ("slug" = String, Path, description = "The project slug"),
        ("name" = String, Path, description = "The plan name"),
        ("version" = u32, Path, minimum = 1, description = "The plan version"),
    ),
    responses(
        (status = 200, description = "The frozen plan", body = PlanCandidateView),
        (status = 400, description = "`invalid_request`", body = ErrorEnvelope),
        (status = 404, description = "`not_found`: no such plan version; `project_not_found`", body = ErrorEnvelope),
        (status = 503, description = "`project_unavailable`", body = ErrorEnvelope),
        (status = 500, description = "Internal error", body = ErrorEnvelope),
    )
)]
async fn get_plan_candidate(
    Project(project): Project,
    Path((_slug, name, version)): Path<(String, String, String)>,
) -> Result<Json<PlanCandidateView>, ApiError> {
    let plan = project
        .tasks
        .plan_candidate(&name, Some(exact_version(&version)?))
        .await?;
    Ok(Json(plan.try_into()?))
}

#[derive(Debug, Deserialize, Serialize, ToSchema)]
#[serde(rename_all = "snake_case", try_from = "String")]
pub enum PlanReviewAction {
    ApproveAndPublish,
    RequestChanges,
}

impl TryFrom<String> for PlanReviewAction {
    type Error = &'static str;

    fn try_from(value: String) -> Result<Self, Self::Error> {
        match value.as_str() {
            "approve_and_publish" => Ok(Self::ApproveAndPublish),
            "request_changes" => Ok(Self::RequestChanges),
            _ => Err("use approve_and_publish or request_changes"),
        }
    }
}

#[derive(Debug, Deserialize, ToSchema)]
#[serde(deny_unknown_fields)]
struct PlanDecisionBody {
    action: PlanReviewAction,
    /// Required when requesting changes; omit when approving.
    reason: Option<String>,
    /// If supplied, reject a changed session. This does not identify the caller.
    expected_human: Option<String>,
}

/// Publish this exact frozen graph or return it for changes. A retry returns the prior receipt.
#[utoipa::path(
    post,
    path = "/api/v1/projects/{slug}/main/plans/{name}/versions/{version}/decision",
    operation_id = "decide_plan",
    params(
        ("slug" = String, Path, description = "The project slug"),
        ("name" = String, Path, description = "The plan name"),
        ("version" = u32, Path, minimum = 1, description = "The version reviewed"),
    ),
    request_body = PlanDecisionBody,
    responses(
        (status = 200, description = "The decided version and its publication receipt", body = PlanCandidateView),
        (status = 400, description = "`invalid_request`, `invalid_name` or `invalid_draft`", body = ErrorEnvelope),
        (status = 401, description = "`human_name_required` or `auth_required`", body = ErrorEnvelope),
        (status = 404, description = "`not_found`, `task_not_found`, `label_not_found` or `project_not_found`", body = ErrorEnvelope),
        (status = 409, description = "`plan_version_stale`, `plan_decision_conflict`, `milestone_blocked`, `dependency_cycle` or `goal_not_approved`", body = ErrorEnvelope),
        (status = 503, description = "`project_unavailable`", body = ErrorEnvelope),
        (status = 500, description = "Internal error", body = ErrorEnvelope),
    )
)]
async fn decide_plan(
    State(state): State<AppState>,
    Project(project): Project,
    human: Human,
    Path((_slug, name, version)): Path<(String, String, String)>,
    ApiJson(Object(body)): ApiJson<Object<PlanDecisionBody>>,
) -> Result<Json<PlanCandidateView>, ApiError> {
    if body
        .expected_human
        .as_deref()
        .is_some_and(|name| name != human.0.as_str())
    {
        return Err(
            FoldError::new(codes::AUTH_REQUIRED, "the signed-in person changed")
                .with_hint("sign in again as the person who reviewed this plan")
                .into(),
        );
    }
    let plan = project
        .tasks
        .decide_plan(
            &human.actor(),
            &name,
            exact_version(&version)?,
            matches!(body.action, PlanReviewAction::ApproveAndPublish),
            body.reason.as_deref(),
            Some(&state.registry),
        )
        .await?;
    Ok(Json(plan.try_into()?))
}

/// The published revision and latest versions of plans for this milestone.
#[utoipa::path(
    get,
    path = "/api/v1/projects/{slug}/milestones/{id}/plans",
    operation_id = "list_milestone_plans",
    params(
        ("slug" = String, Path, description = "The project slug"),
        ("id" = String, Path, description = "The milestone id, such as MS-1"),
    ),
    responses(
        (status = 200, description = "The milestone's plans", body = MilestonePlansView),
        (status = 400, description = "`invalid_id`", body = ErrorEnvelope),
        (status = 404, description = "`not_found`: no such milestone; `project_not_found`", body = ErrorEnvelope),
        (status = 503, description = "`project_unavailable`", body = ErrorEnvelope),
        (status = 500, description = "Internal error", body = ErrorEnvelope),
    )
)]
async fn list_milestone_plans(
    Project(project): Project,
    Path((_slug, milestone)): Path<(String, String)>,
) -> Result<Json<MilestonePlansView>, ApiError> {
    let (revision, plans) = project.tasks.milestone_plans(id(&milestone)?).await?;
    Ok(Json(MilestonePlansView {
        revision,
        plans: summaries(plans)?,
    }))
}
