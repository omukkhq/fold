use std::num::NonZeroU32;

use axum::Json;
use axum::extract::Path;
use fold_core::tasks::adoption::AdoptionGroup;
use fold_core::tasks::goals::{GoalDecisionAction, GoalDraft, Object};
use fold_core::{FoldError, GoalId, MilestoneId, TaskId, codes};
use fold_store::tasks::adoption::AdoptionRow;
use serde::{Deserialize, Serialize};
use utoipa::{IntoParams, ToSchema};
use utoipa_axum::router::OpenApiRouter;
use utoipa_axum::routes;

use super::Project;
use super::actor::Human;
use super::candidates::PlanCandidateView;
use super::error::{ApiError, ApiJson, ApiQuery, ErrorEnvelope};
use super::tasks::{TaskStatus, id};
use crate::daemon::AppState;
use crate::goal_wire::{GoalDecisionRequest, GoalDraftBody, GoalPageView, GoalVersionView};
use crate::services::tasks::{
    Adoption, AdoptionPreview, EvidenceSource, GoalMilestones, GoalProgress, LinkEvidence,
};

pub(super) fn routes() -> OpenApiRouter<AppState> {
    OpenApiRouter::new()
        .routes(routes!(list_goals, create_goal))
        .routes(routes!(get_goal))
        .routes(routes!(get_goal_progress))
        .routes(routes!(list_goal_milestones))
        .routes(routes!(link_goal_evidence))
        .routes(routes!(revise_goal))
        .routes(routes!(submit_goal))
        .routes(routes!(decide_goal))
        .routes(routes!(change_goal_delegation))
        .routes(routes!(get_milestone))
        .routes(routes!(get_adoption_preview))
        .routes(routes!(adopt_tasks))
}

#[derive(Debug, Deserialize, IntoParams)]
#[serde(deny_unknown_fields)]
#[into_params(parameter_in = Query)]
struct ListGoalsParams {
    /// Return goals strictly after this goal id, such as G-1.
    after: Option<String>,
    /// Page size. Defaults to 25; values over 100 are capped at 100.
    #[param(minimum = 1, default = 25)]
    limit: Option<u32>,
    /// Which goals the page holds, `all` when omitted: `approved`, a person approved a version, whatever happened since, which makes the project goal-led; `active`, the active version is not achieved and the goal is not cancelled, paused or not; `awaiting`, the latest version was submitted, no person decided it and the goal is not cancelled; `achieved`, the active version has an achievement record. A goal can match two filters: its active version still runs while a newer version waits for a decision.
    #[param(inline)]
    filter: Option<GoalListFilter>,
}

/// Which goals a list holds.
#[derive(Debug, Clone, Copy, Deserialize, ToSchema)]
#[serde(rename_all = "snake_case")]
enum GoalListFilter {
    All,
    Approved,
    Active,
    Awaiting,
    Achieved,
}

impl From<GoalListFilter> for fold_store::tasks::goals::GoalFilter {
    fn from(filter: GoalListFilter) -> Self {
        match filter {
            GoalListFilter::All => Self::All,
            GoalListFilter::Approved => Self::Approved,
            GoalListFilter::Active => Self::Active,
            GoalListFilter::Awaiting => Self::Awaiting,
            GoalListFilter::Achieved => Self::Achieved,
        }
    }
}

/// The latest version of each goal and its review status in ascending goal number order.
#[utoipa::path(
    get,
    path = "/api/v1/projects/{slug}/goals",
    operation_id = "list_goals",
    params(("slug" = String, Path, description = "The project slug"), ListGoalsParams),
    responses(
        (status = 200, description = "One page of goal summaries", body = GoalPageView),
        (status = 400, description = "`invalid_id` or `invalid_request`", body = ErrorEnvelope),
        (status = 404, description = "`project_not_found`", body = ErrorEnvelope),
        (status = 503, description = "`project_unavailable`", body = ErrorEnvelope),
        (status = 500, description = "Internal error", body = ErrorEnvelope),
    )
)]
async fn list_goals(
    Project(project): Project,
    ApiQuery(params): ApiQuery<ListGoalsParams>,
) -> Result<Json<GoalPageView>, ApiError> {
    let after = params.after.as_deref().map(id).transpose()?;
    let filter = params.filter.map_or_else(Default::default, Into::into);
    let page = project.tasks.goals(after, params.limit, filter).await?;
    Ok(Json(page.into()))
}

#[derive(Debug, Deserialize, IntoParams)]
#[serde(deny_unknown_fields)]
#[into_params(parameter_in = Query)]
struct GetGoalParams {
    /// A positive draft version. Omit for the latest.
    #[param(minimum = 1)]
    version: Option<u32>,
}

/// Read one immutable version of a goal.
#[utoipa::path(
    get,
    path = "/api/v1/projects/{slug}/goals/{goal}",
    operation_id = "get_goal",
    params(
        ("slug" = String, Path, description = "The project slug"),
        ("goal" = String, Path, description = "The goal id, such as G-1"),
        GetGoalParams,
    ),
    responses(
        (status = 200, description = "The requested draft", body = GoalVersionView),
        (status = 400, description = "`invalid_id` or `invalid_request`", body = ErrorEnvelope),
        (status = 404, description = "`not_found`: no such goal or version; `project_not_found`", body = ErrorEnvelope),
        (status = 503, description = "`project_unavailable`", body = ErrorEnvelope),
        (status = 500, description = "Internal error", body = ErrorEnvelope),
    )
)]
async fn get_goal(
    Project(project): Project,
    Path((_slug, goal)): Path<(String, String)>,
    ApiQuery(params): ApiQuery<GetGoalParams>,
) -> Result<Json<GoalVersionView>, ApiError> {
    let version = project.tasks.goal(id(&goal)?, params.version).await?;
    Ok(Json(GoalVersionView::at(version, project.tasks.now())))
}

/// Read current verification and the immutable achievement, if any, for one goal version.
#[utoipa::path(
    get,
    path = "/api/v1/projects/{slug}/goals/{goal}/progress",
    operation_id = "get_goal_progress",
    params(
        ("slug" = String, Path, description = "The project slug"),
        ("goal" = String, Path, description = "The goal id, such as G-1"),
        GetGoalParams,
    ),
    responses(
        (status = 200, description = "Progress, evidence history and next action", body = GoalProgress),
        (status = 400, description = "`invalid_id` or `invalid_request`", body = ErrorEnvelope),
        (status = 404, description = "`not_found` or `project_not_found`", body = ErrorEnvelope),
        (status = 503, description = "`project_unavailable`", body = ErrorEnvelope),
        (status = 500, description = "Internal error", body = ErrorEnvelope),
    )
)]
async fn get_goal_progress(
    Project(project): Project,
    Path((_slug, goal)): Path<(String, String)>,
    ApiQuery(params): ApiQuery<GetGoalParams>,
) -> Result<Json<GoalProgress>, ApiError> {
    Ok(Json(
        project
            .tasks
            .goal_progress(id(&goal)?, params.version)
            .await?,
    ))
}

/// The milestones of one goal version with their stage, published plan revision and work counts.
#[utoipa::path(
    get,
    path = "/api/v1/projects/{slug}/goals/{goal}/milestones",
    operation_id = "list_goal_milestones",
    params(
        ("slug" = String, Path, description = "The project slug"),
        ("goal" = String, Path, description = "The goal id, such as G-1"),
        GetGoalParams,
    ),
    responses(
        (status = 200, description = "The version's milestones in draft order", body = GoalMilestones),
        (status = 400, description = "`invalid_id` or `invalid_request`", body = ErrorEnvelope),
        (status = 404, description = "`not_found`: no such goal or version; `project_not_found`", body = ErrorEnvelope),
        (status = 503, description = "`project_unavailable`", body = ErrorEnvelope),
        (status = 500, description = "Internal error", body = ErrorEnvelope),
    )
)]
async fn list_goal_milestones(
    Project(project): Project,
    Path((_slug, goal)): Path<(String, String)>,
    ApiQuery(params): ApiQuery<GetGoalParams>,
) -> Result<Json<GoalMilestones>, ApiError> {
    Ok(Json(
        project
            .tasks
            .goal_milestones(id(&goal)?, params.version)
            .await?,
    ))
}

/// Provide exactly one of task + check, task + origin, revision + passed,
/// revision + regression, or invalidate alone.
#[derive(Debug, Deserialize, ToSchema)]
#[serde(deny_unknown_fields)]
struct LinkGoalEvidenceBody {
    /// Reject a changed session. This does not identify the caller.
    expected_human: Option<String>,
    /// The active approved version you inspected.
    #[schema(minimum = 1)]
    expected_goal_version: u32,
    /// Opaque scope from this criterion in the progress report you inspected.
    expected_scope: String,
    /// Reuse only to retry this exact write.
    #[schema(min_length = 1, max_length = 128)]
    request_key: String,
    /// Explain why this evidence applies to the criterion, or why it no longer applies.
    #[schema(min_length = 1, max_length = 1000)]
    note: String,
    /// Task covered by the integration check or recorded flow.
    task: Option<String>,
    /// Integration check run id, such as cr-1.
    check: Option<String>,
    /// Exact origin of the recorded flow test.
    origin: Option<String>,
    /// Current head inspected for an attestation or regression.
    revision: Option<String>,
    /// Personal attestation of the verdict on a human criterion.
    passed: Option<bool>,
    /// Corrective request id, such as RQ-1.
    regression: Option<String>,
    /// Number of the latest association to invalidate.
    #[schema(minimum = 1)]
    invalidate: Option<u32>,
}

/// Append evidence as the signed-in person. Corrections never rewrite history.
#[utoipa::path(
    post,
    path = "/api/v1/projects/{slug}/goals/{goal}/criteria/{key}/evidence",
    operation_id = "link_goal_evidence",
    params(
        ("slug" = String, Path, description = "The project slug"),
        ("goal" = String, Path, description = "The goal id, such as G-1"),
        ("key" = String, Path, description = "The criterion key in this goal version"),
    ),
    request_body = LinkGoalEvidenceBody,
    responses(
        (status = 200, description = "Progress including the recorded evidence", body = GoalProgress),
        (status = 400, description = "`invalid_id`, `invalid_request`, `invalid_name` or `goal_evidence_invalid`", body = ErrorEnvelope),
        (status = 401, description = "`human_name_required` or `auth_required`", body = ErrorEnvelope),
        (status = 404, description = "`not_found` or `project_not_found`", body = ErrorEnvelope),
        (status = 409, description = "`goal_evidence_stale`, `goal_evidence_blocked`, `goal_version_stale`, `goal_not_approved` or `goal_request_conflict`", body = ErrorEnvelope),
        (status = 503, description = "`project_unavailable`", body = ErrorEnvelope),
        (status = 500, description = "Internal error", body = ErrorEnvelope),
    )
)]
async fn link_goal_evidence(
    Project(project): Project,
    human: Human,
    Path((_slug, goal, key)): Path<(String, String, String)>,
    ApiJson(Object(body)): ApiJson<Object<LinkGoalEvidenceBody>>,
) -> Result<Json<GoalProgress>, ApiError> {
    check_session(&human, body.expected_human.as_deref())?;
    let source = match (
        body.task,
        body.check,
        body.origin,
        body.revision,
        body.passed,
        body.regression,
        body.invalidate,
    ) {
        (Some(task), Some(run), None, None, None, None, None) => EvidenceSource::Check {
            task: id(&task)?,
            run: id(&run)?,
        },
        (Some(task), None, Some(origin), None, None, None, None) => EvidenceSource::Flow {
            task: id(&task)?,
            origin,
        },
        (None, None, None, Some(revision), Some(passed), None, None) => EvidenceSource::Human {
            revision: id(&revision)?,
            passed,
        },
        (None, None, None, Some(revision), None, Some(request), None) => {
            EvidenceSource::Regression {
                revision: id(&revision)?,
                request: id(&request)?,
            }
        }
        (None, None, None, None, None, None, Some(number)) => EvidenceSource::Invalidate { number },
        _ => {
            return Err(ApiError::invalid_request(
                "give only task and check, task and origin, revision and passed, revision and regression, or invalidate",
            ));
        }
    };
    let input = LinkEvidence {
        key,
        version: body.expected_goal_version,
        expected_scope: body.expected_scope,
        request_key: body.request_key,
        note: body.note,
        source,
    };
    Ok(Json(
        project
            .tasks
            .link_goal_evidence(&human.actor(), id(&goal)?, input)
            .await?,
    ))
}

/// Read the most recent goal version containing this milestone, even if a later draft removed it.
#[utoipa::path(
    get,
    path = "/api/v1/projects/{slug}/milestones/{id}",
    operation_id = "get_milestone",
    params(
        ("slug" = String, Path, description = "The project slug"),
        ("id" = String, Path, description = "The milestone id, such as MS-1"),
    ),
    responses(
        (status = 200, description = "The containing draft", body = GoalVersionView),
        (status = 400, description = "`invalid_id`", body = ErrorEnvelope),
        (status = 404, description = "`not_found`: no such milestone; `project_not_found`", body = ErrorEnvelope),
        (status = 503, description = "`project_unavailable`", body = ErrorEnvelope),
        (status = 500, description = "Internal error", body = ErrorEnvelope),
    )
)]
async fn get_milestone(
    Project(project): Project,
    Path((_slug, milestone)): Path<(String, String)>,
) -> Result<Json<GoalVersionView>, ApiError> {
    let version = project.tasks.milestone(id(&milestone)?).await?;
    Ok(Json(GoalVersionView::at(version, project.tasks.now())))
}

#[derive(Debug, Deserialize, ToSchema)]
#[serde(deny_unknown_fields)]
struct DraftGoalBody {
    /// If supplied, reject a changed session before saving. This does not identify the caller.
    expected_human: Option<String>,
    /// A unique key for this actor's write. Reuse it only to retry the identical request.
    #[schema(min_length = 1, max_length = 128)]
    request_key: String,
    /// Zero for a new goal; the current version for a revision.
    expected_goal_version: u32,
    #[schema(value_type = GoalDraftBody)]
    draft: Object<GoalDraft>,
}

pub(super) fn check_session(human: &Human, expected: Option<&str>) -> Result<(), ApiError> {
    if expected.is_some_and(|name| name != human.0.as_str()) {
        return Err(
            FoldError::new(codes::AUTH_REQUIRED, "the signed-in person changed")
                .with_hint("sign in again as the person who started this action")
                .into(),
        );
    }
    Ok(())
}

async fn draft_goal(
    Project(project): Project,
    human: Human,
    goal: Option<GoalId>,
    body: DraftGoalBody,
) -> Result<Json<GoalVersionView>, ApiError> {
    check_session(&human, body.expected_human.as_deref())?;
    let version = project
        .tasks
        .draft_goal(
            &human.actor(),
            goal,
            body.expected_goal_version,
            &body.request_key,
            &body.draft.0,
        )
        .await?;
    Ok(Json(GoalVersionView::at(version, project.tasks.now())))
}

/// Save the first draft. This creates no tasks and authorizes no work.
#[utoipa::path(
    post,
    path = "/api/v1/projects/{slug}/goals",
    operation_id = "create_goal",
    params(("slug" = String, Path, description = "The project slug")),
    request_body = DraftGoalBody,
    responses(
        (status = 200, description = "The first draft, including on an identical retry", body = GoalVersionView),
        (status = 400, description = "`invalid_request` or `invalid_name`", body = ErrorEnvelope),
        (status = 401, description = "`human_name_required` or `auth_required`", body = ErrorEnvelope),
        (status = 404, description = "`project_not_found`", body = ErrorEnvelope),
        (status = 409, description = "`goal_request_conflict`: this actor already used the key for a different request", body = ErrorEnvelope),
        (status = 503, description = "`project_unavailable`", body = ErrorEnvelope),
        (status = 500, description = "Internal error", body = ErrorEnvelope),
    )
)]
async fn create_goal(
    project: Project,
    human: Human,
    ApiJson(Object(body)): ApiJson<Object<DraftGoalBody>>,
) -> Result<Json<GoalVersionView>, ApiError> {
    draft_goal(project, human, None, body).await
}

/// Append a complete replacement draft without changing earlier versions.
#[utoipa::path(
    post,
    path = "/api/v1/projects/{slug}/goals/{goal}/versions",
    operation_id = "revise_goal",
    params(
        ("slug" = String, Path, description = "The project slug"),
        ("goal" = String, Path, description = "The goal id, such as G-1"),
    ),
    request_body = DraftGoalBody,
    responses(
        (status = 200, description = "The saved version, including on an identical retry", body = GoalVersionView),
        (status = 400, description = "`invalid_id`, `invalid_request` or `invalid_name`", body = ErrorEnvelope),
        (status = 401, description = "`human_name_required` or `auth_required`", body = ErrorEnvelope),
        (status = 404, description = "`not_found`: no such goal; `project_not_found`", body = ErrorEnvelope),
        (status = 409, description = "`goal_version_stale`: the base version is out of date; `goal_request_conflict`: this actor already used the key for a different request", body = ErrorEnvelope),
        (status = 503, description = "`project_unavailable`", body = ErrorEnvelope),
        (status = 500, description = "Internal error", body = ErrorEnvelope),
    )
)]
async fn revise_goal(
    project: Project,
    human: Human,
    Path((_slug, goal)): Path<(String, String)>,
    ApiJson(Object(body)): ApiJson<Object<DraftGoalBody>>,
) -> Result<Json<GoalVersionView>, ApiError> {
    draft_goal(project, human, Some(id(&goal)?), body).await
}

fn version_number(text: &str) -> Result<u32, ApiError> {
    text.parse::<NonZeroU32>()
        .map(NonZeroU32::get)
        .map_err(|_| ApiError::invalid_request("goal version must be a positive integer"))
}

#[derive(Debug, Deserialize, ToSchema)]
#[serde(deny_unknown_fields)]
struct SubmitGoalBody {
    /// If supplied, reject a changed session. This does not identify the caller.
    expected_human: Option<String>,
    /// Reuse only to retry this exact submission.
    #[schema(min_length = 1, max_length = 128)]
    request_key: String,
}

/// Ask a human to review the latest version. This does not approve the goal or publish work.
#[utoipa::path(
    post,
    path = "/api/v1/projects/{slug}/goals/{goal}/versions/{version}/submit",
    operation_id = "submit_goal",
    params(
        ("slug" = String, Path, description = "The project slug"),
        ("goal" = String, Path, description = "The goal id, such as G-1"),
        ("version" = u32, Path, minimum = 1, description = "The exact draft version to submit"),
    ),
    request_body = SubmitGoalBody,
    responses(
        (status = 200, description = "The submitted version and review status", body = GoalVersionView),
        (status = 400, description = "`invalid_id`, `invalid_request` or `invalid_name`", body = ErrorEnvelope),
        (status = 401, description = "`human_name_required` or `auth_required`", body = ErrorEnvelope),
        (status = 404, description = "`not_found` or `project_not_found`", body = ErrorEnvelope),
        (status = 409, description = "`goal_version_stale`, `goal_not_pending` or `goal_request_conflict`", body = ErrorEnvelope),
        (status = 503, description = "`project_unavailable`", body = ErrorEnvelope),
        (status = 500, description = "Internal error", body = ErrorEnvelope),
    )
)]
async fn submit_goal(
    Project(project): Project,
    human: Human,
    Path((_slug, goal, version)): Path<(String, String, String)>,
    ApiJson(Object(body)): ApiJson<Object<SubmitGoalBody>>,
) -> Result<Json<GoalVersionView>, ApiError> {
    check_session(&human, body.expected_human.as_deref())?;
    let submitted = project
        .tasks
        .submit_goal(
            &human.actor(),
            id(&goal)?,
            version_number(&version)?,
            &body.request_key,
        )
        .await?;
    Ok(Json(GoalVersionView::at(submitted, project.tasks.now())))
}

#[derive(Debug, Deserialize, ToSchema)]
#[serde(deny_unknown_fields)]
struct DecideGoalBody {
    /// If supplied, reject a changed session. This does not identify the caller.
    expected_human: Option<String>,
    /// Reuse only to retry this exact decision.
    #[schema(min_length = 1, max_length = 128)]
    request_key: String,
    action: GoalDecisionRequest,
    /// The `delegation.digest` of the version you read. Required with `approve_with_delegation` and refused with any other action.
    delegation_digest: Option<String>,
    /// Required when returning a goal for revision.
    reason: Option<String>,
}

fn decision_action(
    action: GoalDecisionRequest,
    digest: Option<String>,
) -> Result<GoalDecisionAction, ApiError> {
    match (action, digest) {
        (GoalDecisionRequest::ApproveWithDelegation, Some(digest)) => {
            Ok(GoalDecisionAction::ApproveWithDelegation { digest })
        }
        (GoalDecisionRequest::ApproveWithDelegation, None) => Err(ApiError::invalid_request(
            "approve_with_delegation needs the delegation_digest of the version you read",
        )),
        (_, Some(_)) => Err(ApiError::invalid_request(
            "give delegation_digest only with approve_with_delegation",
        )),
        (GoalDecisionRequest::Approve, None) => Ok(GoalDecisionAction::Approve),
        (GoalDecisionRequest::ApproveWithoutDelegation, None) => {
            Ok(GoalDecisionAction::ApproveWithoutDelegation)
        }
        (GoalDecisionRequest::Return, None) => Ok(GoalDecisionAction::Return),
    }
}

/// Approve the exact submitted version or return it for revision. Approval does not publish a plan. A version with delegation terms is approved with or without its delegation; with it, the grant is written in the same transaction.
#[utoipa::path(
    post,
    path = "/api/v1/projects/{slug}/goals/{goal}/versions/{version}/decision",
    operation_id = "decide_goal",
    params(
        ("slug" = String, Path, description = "The project slug"),
        ("goal" = String, Path, description = "The goal id, such as G-1"),
        ("version" = u32, Path, minimum = 1, description = "The exact submitted version to decide"),
    ),
    request_body = DecideGoalBody,
    responses(
        (status = 200, description = "The reviewed version and recorded decision", body = GoalVersionView),
        (status = 400, description = "`invalid_id`, `invalid_request` (`details.reason` `delegation_choice_required`: the version proposes a delegation, so choose `approve_with_delegation` or `approve_without_delegation`; `no_delegation`: it proposes none) or `invalid_name`", body = ErrorEnvelope),
        (status = 401, description = "`human_name_required` or `auth_required`", body = ErrorEnvelope),
        (status = 404, description = "`not_found` or `project_not_found`", body = ErrorEnvelope),
        (status = 409, description = "`goal_version_stale` (`details.reason` `delegation_changed`: the digest names other terms), `goal_not_pending`, `goal_request_conflict` or `delegation_inactive`: the terms have expired", body = ErrorEnvelope),
        (status = 503, description = "`project_unavailable`", body = ErrorEnvelope),
        (status = 500, description = "Internal error", body = ErrorEnvelope),
    )
)]
async fn decide_goal(
    Project(project): Project,
    human: Human,
    Path((_slug, goal, version)): Path<(String, String, String)>,
    ApiJson(Object(body)): ApiJson<Object<DecideGoalBody>>,
) -> Result<Json<GoalVersionView>, ApiError> {
    check_session(&human, body.expected_human.as_deref())?;
    let action = decision_action(body.action, body.delegation_digest)?;
    let decided = project
        .tasks
        .decide_goal(
            &human.actor(),
            id(&goal)?,
            version_number(&version)?,
            &body.request_key,
            action,
            body.reason.as_deref(),
        )
        .await?;
    Ok(Json(GoalVersionView::at(decided, project.tasks.now())))
}

#[derive(Clone, Copy, Debug, Deserialize, ToSchema)]
#[serde(rename_all = "snake_case", try_from = "String")]
enum DelegationAction {
    Grant,
    Revoke,
}

impl TryFrom<String> for DelegationAction {
    type Error = &'static str;

    fn try_from(value: String) -> Result<Self, Self::Error> {
        match value.as_str() {
            "grant" => Ok(Self::Grant),
            "revoke" => Ok(Self::Revoke),
            _ => Err("action must be grant or revoke"),
        }
    }
}

/// Grant needs `delegation_digest`; revoke needs `reason`.
#[derive(Debug, Deserialize, ToSchema)]
#[serde(deny_unknown_fields)]
struct GoalDelegationBody {
    /// If supplied, reject a changed session. This does not identify the caller.
    expected_human: Option<String>,
    /// `grant` the terms of the active version that was approved plan by plan, or `revoke` (withdraw) a granted delegation.
    action: DelegationAction,
    /// The `delegation.digest` of the version you read. Only with `grant`.
    delegation_digest: Option<String>,
    /// Why the delegation ends, 1 to 1000 characters. Only with `revoke`.
    #[schema(min_length = 1, max_length = 1000)]
    reason: Option<String>,
}

/// Grant or withdraw the delegation of the active approved version. A version takes one grant; a retry by the same person returns it, and a withdrawal changes no task, claim or plan.
#[utoipa::path(
    post,
    path = "/api/v1/projects/{slug}/goals/{goal}/versions/{version}/delegation",
    operation_id = "change_goal_delegation",
    params(
        ("slug" = String, Path, description = "The project slug"),
        ("goal" = String, Path, description = "The goal id, such as G-1"),
        ("version" = u32, Path, minimum = 1, description = "The active approved version"),
    ),
    request_body = GoalDelegationBody,
    responses(
        (status = 200, description = "The version with its delegation", body = GoalVersionView),
        (status = 400, description = "`invalid_id`, `invalid_request` (`details.reason` `no_delegation`: the version proposes none; `not_granted`: nothing to withdraw; `unknown_area`: the terms name an area the project no longer has) or `invalid_name`", body = ErrorEnvelope),
        (status = 401, description = "`human_name_required` or `auth_required`", body = ErrorEnvelope),
        (status = 404, description = "`not_found` or `project_not_found`", body = ErrorEnvelope),
        (status = 409, description = "`goal_version_stale` (`details.reason` `delegation_changed`), `goal_not_approved`, `goal_request_conflict` or `delegation_inactive`: the delegation was withdrawn, expired or ended with a newer approval (`details.standing`)", body = ErrorEnvelope),
        (status = 503, description = "`project_unavailable`", body = ErrorEnvelope),
        (status = 500, description = "Internal error", body = ErrorEnvelope),
    )
)]
async fn change_goal_delegation(
    Project(project): Project,
    human: Human,
    Path((_slug, goal, version)): Path<(String, String, String)>,
    ApiJson(Object(body)): ApiJson<Object<GoalDelegationBody>>,
) -> Result<Json<GoalVersionView>, ApiError> {
    check_session(&human, body.expected_human.as_deref())?;
    let (goal, version) = (id(&goal)?, version_number(&version)?);
    let changed = match (body.action, body.delegation_digest, body.reason) {
        (DelegationAction::Grant, Some(digest), None) => {
            project
                .tasks
                .grant_delegation(&human.actor(), goal, version, &digest)
                .await?
        }
        (DelegationAction::Revoke, None, Some(reason)) => {
            project
                .tasks
                .revoke_delegation(&human.actor(), goal, version, &reason)
                .await?
        }
        _ => {
            return Err(ApiError::invalid_request(
                "give delegation_digest to grant, or reason to revoke",
            ));
        }
    };
    Ok(Json(GoalVersionView::at(changed, project.tasks.now())))
}

/// One task as an adoption preview shows it.
#[derive(Debug, Deserialize, Serialize, ToSchema)]
pub struct AdoptionTaskView {
    #[schema(value_type = String, example = "T-4")]
    pub id: TaskId,
    pub title: String,
    pub status: TaskStatus,
    /// The area its labels put it in.
    #[schema(required = true)]
    pub area: Option<String>,
    /// The task whose checklist links it.
    #[schema(value_type = Option<String>, required = true, example = "T-2")]
    pub parent: Option<TaskId>,
    pub feature: bool,
    pub archived: bool,
    /// A milestone owns it, by its receipt or an adoption, so no milestone can adopt it. A task of a stand-alone plan is not owned.
    pub owned: bool,
    /// The milestone that owns it.
    #[schema(value_type = Option<String>, required = true, example = "MS-1")]
    pub milestone: Option<MilestoneId>,
    pub open_proposal: bool,
    /// An unreleased implementation claim; an adoption keeps it.
    pub live_claim: bool,
    /// The cost of the turns on it so far, in millionths of a US dollar. An adoption leaves these turns without an owner.
    pub unowned_cost_micro_usd: u64,
}

impl From<AdoptionRow> for AdoptionTaskView {
    fn from(row: AdoptionRow) -> Self {
        Self {
            id: row.task,
            title: row.title.as_str().to_owned(),
            status: row.status.into(),
            area: row.area.map(|area| area.as_str().to_owned()),
            parent: row.parent,
            feature: row.feature,
            archived: row.archived,
            owned: row.milestone.is_some(),
            milestone: row.milestone,
            open_proposal: row.open_proposal,
            live_claim: row.live_claim,
            unowned_cost_micro_usd: row.unowned_cost_micro_usd,
        }
    }
}

/// Tasks that belong together, under one feature or root parent or joined by needs. The flags are for the person who decides; none refuses the adoption.
#[derive(Debug, Deserialize, Serialize, ToSchema)]
pub struct AdoptionGroupView {
    /// The feature parent or root parent the group hangs from.
    #[schema(value_type = Option<String>, required = true, example = "T-2")]
    pub anchor: Option<TaskId>,
    #[schema(value_type = Vec<String>)]
    pub tasks: Vec<TaskId>,
    /// Its tasks are in more than one area, or some in none.
    pub mixed_areas: bool,
    /// Its tasks with an open proposal.
    #[schema(value_type = Vec<String>)]
    pub open_proposals: Vec<TaskId>,
}

impl From<AdoptionGroup> for AdoptionGroupView {
    fn from(group: AdoptionGroup) -> Self {
        Self {
            anchor: group.anchor,
            tasks: group.tasks,
            mixed_areas: group.mixed_areas,
            open_proposals: group.open_proposals,
        }
    }
}

/// What adopting existing tasks into a milestone of the goal's active version would mean now.
#[derive(Debug, Deserialize, Serialize, ToSchema)]
pub struct AdoptionPreviewView {
    #[schema(value_type = String, example = "G-1")]
    pub goal: GoalId,
    /// The active approved version, whose milestone the tasks would join.
    pub goal_version: u32,
    #[schema(value_type = String, example = "MS-1")]
    pub milestone: MilestoneId,
    /// The milestone's published revision; an adoption gives it as `expected_plan_revision` and publishes the next one.
    pub revision: u32,
    /// Every task that no milestone owns and no archive closed, in groups.
    pub groups: Vec<AdoptionGroupView>,
    /// The selected tasks, or every task of `groups` without a selection, in task order.
    pub tasks: Vec<AdoptionTaskView>,
    /// Names the facts of `tasks` at this goal version and revision. An adoption of exactly these tasks gives it as `preview_digest`, and is refused with `adoption_conflict` when they or the active goal version changed.
    pub digest: String,
}

impl From<AdoptionPreview> for AdoptionPreviewView {
    fn from(preview: AdoptionPreview) -> Self {
        Self {
            goal: preview.goal,
            goal_version: preview.goal_version,
            milestone: preview.milestone,
            revision: preview.revision,
            groups: preview.groups.into_iter().map(Into::into).collect(),
            tasks: preview.tasks.into_iter().map(Into::into).collect(),
            digest: preview.digest,
        }
    }
}

/// The tasks of a comma separated list such as `T-4,T-9`.
pub fn task_list(text: &str) -> Result<Vec<TaskId>, FoldError> {
    text.split(',')
        .map(str::trim)
        .filter(|part| !part.is_empty())
        .map(|part| part.parse::<TaskId>().map_err(FoldError::from))
        .collect()
}

#[derive(Debug, Deserialize, IntoParams)]
#[serde(deny_unknown_fields)]
#[into_params(parameter_in = Query)]
struct AdoptionPreviewParams {
    /// The milestone the tasks would join, such as MS-2.
    milestone: String,
    /// The tasks to adopt, comma separated, such as `T-4,T-9`: `tasks` and `digest` then name exactly these. Omit to list every task that could join.
    tasks: Option<String>,
}

/// Preview the adoption of existing tasks into a milestone of the goal's active version. Reads only.
#[utoipa::path(
    get,
    path = "/api/v1/projects/{slug}/goals/{goal}/adoption-preview",
    operation_id = "get_adoption_preview",
    params(
        ("slug" = String, Path, description = "The project slug"),
        ("goal" = String, Path, description = "The goal id, such as G-1"),
        AdoptionPreviewParams,
    ),
    responses(
        (status = 200, description = "The groups, the listed tasks and their digest", body = AdoptionPreviewView),
        (status = 400, description = "`invalid_id` or `invalid_request`", body = ErrorEnvelope),
        (status = 404, description = "`not_found`: the milestone is not the goal's; `task_not_found`: a selected task does not exist; `project_not_found`", body = ErrorEnvelope),
        (status = 409, description = "`goal_not_approved` or `milestone_blocked`: the milestone is outside the active version", body = ErrorEnvelope),
        (status = 503, description = "`project_unavailable`", body = ErrorEnvelope),
        (status = 500, description = "Internal error", body = ErrorEnvelope),
    )
)]
async fn get_adoption_preview(
    Project(project): Project,
    Path((_slug, goal)): Path<(String, String)>,
    ApiQuery(params): ApiQuery<AdoptionPreviewParams>,
) -> Result<Json<AdoptionPreviewView>, ApiError> {
    let selection = params.tasks.as_deref().map(task_list).transpose()?;
    let preview = project
        .tasks
        .adoption_preview(id(&goal)?, id(&params.milestone)?, selection.as_deref())
        .await?;
    Ok(Json(preview.into()))
}

#[derive(Debug, Deserialize, ToSchema)]
#[serde(deny_unknown_fields)]
struct AdoptTasksBody {
    /// If supplied, reject a changed session. This does not identify the caller.
    expected_human: Option<String>,
    /// The tasks to adopt, such as `["T-4", "T-9"]`: 1 to 1000 different tasks.
    tasks: Vec<String>,
    /// The milestone's `revision` from the preview.
    expected_plan_revision: u32,
    /// The `digest` of the preview of exactly these tasks.
    preview_digest: String,
    /// Why these tasks serve the milestone, 1 to 2000 characters.
    #[schema(min_length = 1, max_length = 2000)]
    reason: String,
    /// Reuse only to retry this exact adoption.
    #[schema(min_length = 1, max_length = 128)]
    request_key: String,
}

/// Make existing tasks the milestone's own as the signed-in person. One write records the adoption, its approval and an adoption record for each task; statuses, completions, claims, workspaces and the receipt of a stand-alone plan stay as they are, no delegation is granted, and earlier turns keep the owner they were recorded with, often none. Any milestone of the active version takes existing work, also before its prerequisite milestones are verified, if the tasks' needs keep the milestone order. A retry with the same key returns the same adoption.
#[utoipa::path(
    post,
    path = "/api/v1/projects/{slug}/milestones/{id}/adoptions",
    operation_id = "adopt_tasks",
    params(
        ("slug" = String, Path, description = "The project slug"),
        ("id" = String, Path, description = "The milestone id, such as MS-1"),
    ),
    request_body = AdoptTasksBody,
    responses(
        (status = 200, description = "The adoption and the tasks it adopted, including on an identical retry", body = PlanCandidateView),
        (status = 400, description = "`invalid_id`, `invalid_request` or `invalid_name`", body = ErrorEnvelope),
        (status = 401, description = "`human_name_required` or `auth_required`", body = ErrorEnvelope),
        (status = 404, description = "`not_found`, `task_not_found` or `project_not_found`", body = ErrorEnvelope),
        (status = 409, description = "`adoption_conflict`: a task belongs to a milestone, or changed after the preview (`details.reason` `preview_changed`); `plan_version_stale`: the milestone's revision changed; `dependency_cycle`: a task's needs would reverse the milestone order; `milestone_blocked`: the milestone is outside the active version, or the goal version is achieved; `plan_request_conflict`, `goal_not_approved` or `task_closed`", body = ErrorEnvelope),
        (status = 503, description = "`project_unavailable`", body = ErrorEnvelope),
        (status = 500, description = "Internal error", body = ErrorEnvelope),
    )
)]
async fn adopt_tasks(
    Project(project): Project,
    human: Human,
    Path((_slug, milestone)): Path<(String, String)>,
    ApiJson(Object(body)): ApiJson<Object<AdoptTasksBody>>,
) -> Result<Json<PlanCandidateView>, ApiError> {
    check_session(&human, body.expected_human.as_deref())?;
    let tasks = body
        .tasks
        .iter()
        .map(|task| id(task))
        .collect::<Result<Vec<TaskId>, _>>()?;
    let adoption = Adoption {
        milestone: id(&milestone)?,
        tasks,
        expected_plan_revision: body.expected_plan_revision,
        preview_digest: body.preview_digest,
        reason: body.reason,
        request_key: body.request_key,
    };
    let adopted = project.tasks.adopt(&human.actor(), adoption).await?;
    Ok(Json(adopted.try_into()?))
}
