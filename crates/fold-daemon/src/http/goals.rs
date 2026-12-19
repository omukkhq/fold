use std::num::NonZeroU32;

use axum::Json;
use axum::extract::Path;
use fold_core::tasks::goals::{GoalDecisionAction, GoalDraft, Object};
use fold_core::{FoldError, GoalId, codes};
use serde::Deserialize;
use utoipa::{IntoParams, ToSchema};
use utoipa_axum::router::OpenApiRouter;
use utoipa_axum::routes;

use super::Project;
use super::actor::Human;
use super::error::{ApiError, ApiJson, ApiQuery, ErrorEnvelope};
use super::tasks::id;
use crate::daemon::AppState;
use crate::goal_wire::{GoalDecisionRequest, GoalDraftBody, GoalPageView, GoalVersionView};
use crate::services::tasks::{EvidenceSource, GoalMilestones, GoalProgress, LinkEvidence};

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
    let page = project.tasks.goals(after, params.limit).await?;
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
