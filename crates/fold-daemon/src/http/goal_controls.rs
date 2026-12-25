use axum::Json;
use axum::extract::Path;
use fold_core::tasks::goal_control::ControlAction;
use fold_core::tasks::goals::Object;
use serde::Deserialize;
use utoipa::ToSchema;
use utoipa_axum::router::OpenApiRouter;
use utoipa_axum::routes;

use super::Project;
use super::actor::Human;
use super::error::{ApiError, ApiJson, ErrorEnvelope};
use super::goals::check_session;
use super::tasks::id;
use crate::daemon::AppState;
use crate::services::tasks::{
    ControlCommand, GoalControlOutcome, GoalImpactView, TaskOwnershipView, TaskTransferView,
    TransferCommand,
};

pub(super) fn routes() -> OpenApiRouter<AppState> {
    OpenApiRouter::new()
        .routes(routes!(pause_goal))
        .routes(routes!(resume_goal))
        .routes(routes!(cancel_goal))
        .routes(routes!(get_goal_cancel_preview))
        .routes(routes!(transfer_task))
        .routes(routes!(get_task_ownership))
}

#[derive(Debug, Deserialize, ToSchema)]
#[serde(deny_unknown_fields)]
struct GoalControlBody {
    /// If supplied, reject a changed session. This does not identify the caller.
    expected_human: Option<String>,
    /// Reuse only to retry this exact command.
    #[schema(min_length = 1, max_length = 128)]
    request_key: String,
    /// Why the goal pauses or resumes, 1 to 1000 characters.
    #[schema(min_length = 1, max_length = 1000)]
    reason: String,
}

#[derive(Debug, Deserialize, ToSchema)]
#[serde(deny_unknown_fields)]
struct CancelGoalBody {
    /// If supplied, reject a changed session. This does not identify the caller.
    expected_human: Option<String>,
    /// Reuse only to retry this exact command.
    #[schema(min_length = 1, max_length = 128)]
    request_key: String,
    /// Why the goal ends, 1 to 1000 characters.
    #[schema(min_length = 1, max_length = 1000)]
    reason: String,
    /// The `digest` of the cancel preview you read.
    preview_digest: String,
}

async fn control(
    project: &crate::projects::ProjectHandle,
    human: &Human,
    goal: &str,
    command: ControlCommand<'_>,
) -> Result<Json<GoalControlOutcome>, ApiError> {
    let outcome = project
        .tasks
        .control_goal(&human.actor(), id(goal)?, command)
        .await?;
    Ok(Json(outcome))
}

/// Pause a goal as the signed-in person: fold starts, restarts and claims none of its work until a resume, and main's delegated plans of it wait for a person's decision. Its task workers stop with their claims, files and sessions kept, and their places under the worker limits go to other work. Running checks, reviews and integrations go on, and so does the work of other goals.
#[utoipa::path(
    post,
    path = "/api/v1/projects/{slug}/goals/{goal}/pause",
    operation_id = "pause_goal",
    params(
        ("slug" = String, Path, description = "The project slug"),
        ("goal" = String, Path, description = "The goal id, such as G-1"),
    ),
    request_body = GoalControlBody,
    responses(
        (status = 200, description = "The goal's control and impact after the pause", body = GoalControlOutcome),
        (status = 400, description = "`invalid_id`, `invalid_request` (`details.reason` `already_paused` or `achieved`) or `invalid_name`", body = ErrorEnvelope),
        (status = 401, description = "`human_name_required` or `auth_required`", body = ErrorEnvelope),
        (status = 403, description = "`human_required`", body = ErrorEnvelope),
        (status = 404, description = "`not_found` or `project_not_found`", body = ErrorEnvelope),
        (status = 409, description = "`goal_not_approved`, `goal_cancelled` or `goal_request_conflict`", body = ErrorEnvelope),
        (status = 503, description = "`project_unavailable`", body = ErrorEnvelope),
        (status = 500, description = "Internal error", body = ErrorEnvelope),
    )
)]
async fn pause_goal(
    Project(project): Project,
    human: Human,
    Path((_slug, goal)): Path<(String, String)>,
    ApiJson(Object(body)): ApiJson<Object<GoalControlBody>>,
) -> Result<Json<GoalControlOutcome>, ApiError> {
    check_session(&human, body.expected_human.as_deref())?;
    let command = ControlCommand {
        action: ControlAction::Pause,
        request_key: &body.request_key,
        reason: &body.reason,
        preview_digest: None,
    };
    control(&project, &human, &goal, command).await
}

/// Resume a paused goal as the signed-in person: the task workers its pause stopped go back into the start queue in the order they had and run again in their own sessions as places free, its claims get a full lease and its queued starts are served.
#[utoipa::path(
    post,
    path = "/api/v1/projects/{slug}/goals/{goal}/resume",
    operation_id = "resume_goal",
    params(
        ("slug" = String, Path, description = "The project slug"),
        ("goal" = String, Path, description = "The goal id, such as G-1"),
    ),
    request_body = GoalControlBody,
    responses(
        (status = 200, description = "The goal's control and impact after the resume", body = GoalControlOutcome),
        (status = 400, description = "`invalid_id`, `invalid_request` (`details.reason` `not_paused`) or `invalid_name`", body = ErrorEnvelope),
        (status = 401, description = "`human_name_required` or `auth_required`", body = ErrorEnvelope),
        (status = 403, description = "`human_required`", body = ErrorEnvelope),
        (status = 404, description = "`not_found` or `project_not_found`", body = ErrorEnvelope),
        (status = 409, description = "`goal_not_approved`, `goal_cancelled` or `goal_request_conflict`", body = ErrorEnvelope),
        (status = 503, description = "`project_unavailable`", body = ErrorEnvelope),
        (status = 500, description = "Internal error", body = ErrorEnvelope),
    )
)]
async fn resume_goal(
    Project(project): Project,
    human: Human,
    Path((_slug, goal)): Path<(String, String)>,
    ApiJson(Object(body)): ApiJson<Object<GoalControlBody>>,
) -> Result<Json<GoalControlOutcome>, ApiError> {
    check_session(&human, body.expected_human.as_deref())?;
    let command = ControlCommand {
        action: ControlAction::Resume,
        request_key: &body.request_key,
        reason: &body.reason,
        preview_digest: None,
    };
    control(&project, &human, &goal, command).await
}

/// Cancel a goal as the signed-in person, confirming the impact of the cancel preview by its digest. Its task workers stop, its queued starts drop, and no plan, amendment, version or evidence of it is written. Its open tasks become normal tasks again: a person finishes, archives or adopts them into another goal. Its proposals, claims, workspaces and history stay for a person to dispose of through their own commands.
#[utoipa::path(
    post,
    path = "/api/v1/projects/{slug}/goals/{goal}/cancel",
    operation_id = "cancel_goal",
    params(
        ("slug" = String, Path, description = "The project slug"),
        ("goal" = String, Path, description = "The goal id, such as G-1"),
    ),
    request_body = CancelGoalBody,
    responses(
        (status = 200, description = "The goal's control and the impact left after the cancellation", body = GoalControlOutcome),
        (status = 400, description = "`invalid_id`, `invalid_request` (`details.reason` `achieved`) or `invalid_name`", body = ErrorEnvelope),
        (status = 401, description = "`human_name_required` or `auth_required`", body = ErrorEnvelope),
        (status = 403, description = "`human_required`", body = ErrorEnvelope),
        (status = 404, description = "`not_found` or `project_not_found`", body = ErrorEnvelope),
        (status = 409, description = "`goal_version_stale` (`details.reason` `impact_changed`: read the preview again), `goal_not_approved`, `goal_cancelled` or `goal_request_conflict`", body = ErrorEnvelope),
        (status = 503, description = "`project_unavailable`", body = ErrorEnvelope),
        (status = 500, description = "Internal error", body = ErrorEnvelope),
    )
)]
async fn cancel_goal(
    Project(project): Project,
    human: Human,
    Path((_slug, goal)): Path<(String, String)>,
    ApiJson(Object(body)): ApiJson<Object<CancelGoalBody>>,
) -> Result<Json<GoalControlOutcome>, ApiError> {
    check_session(&human, body.expected_human.as_deref())?;
    let command = ControlCommand {
        action: ControlAction::Cancel,
        request_key: &body.request_key,
        reason: &body.reason,
        preview_digest: Some(&body.preview_digest),
    };
    control(&project, &human, &goal, command).await
}

/// Read what a cancellation of the goal would leave for a person: its tasks, open proposals, claims, queued starts, live workspaces, task workers and the work of others that needs it, with the digest a cancellation confirms. Side-effect free.
#[utoipa::path(
    get,
    path = "/api/v1/projects/{slug}/goals/{goal}/cancel-preview",
    operation_id = "get_goal_cancel_preview",
    params(
        ("slug" = String, Path, description = "The project slug"),
        ("goal" = String, Path, description = "The goal id, such as G-1"),
    ),
    responses(
        (status = 200, description = "The goal's control and impact", body = GoalImpactView),
        (status = 400, description = "`invalid_id`", body = ErrorEnvelope),
        (status = 404, description = "`not_found` or `project_not_found`", body = ErrorEnvelope),
        (status = 503, description = "`project_unavailable`", body = ErrorEnvelope),
        (status = 500, description = "Internal error", body = ErrorEnvelope),
    )
)]
async fn get_goal_cancel_preview(
    Project(project): Project,
    Path((_slug, goal)): Path<(String, String)>,
) -> Result<Json<GoalImpactView>, ApiError> {
    Ok(Json(project.tasks.goal_impact(id(&goal)?).await?))
}

#[derive(Debug, Deserialize, ToSchema)]
#[serde(deny_unknown_fields)]
struct TransferTaskBody {
    /// If supplied, reject a changed session. This does not identify the caller.
    expected_human: Option<String>,
    /// The open task to move, such as `T-4`, which another milestone owns now.
    task: String,
    /// Why the task belongs to this milestone, 1 to 1000 characters.
    #[schema(min_length = 1, max_length = 1000)]
    reason: String,
    /// Reuse only to retry this exact move.
    #[schema(min_length = 1, max_length = 128)]
    request_key: String,
}

/// Move an open task to this milestone as the signed-in person, from the milestone that owns it now, in the same goal or another. The move is recorded with its reason; the earlier receipt or adoption stays as history, turns already recorded keep the owner they were recorded with, and later turns belong to this milestone. Statuses, claims, workspaces and proposals stay as they are. A retry with the same key returns the same move.
#[utoipa::path(
    post,
    path = "/api/v1/projects/{slug}/milestones/{id}/transfers",
    operation_id = "transfer_task",
    params(
        ("slug" = String, Path, description = "The project slug"),
        ("id" = String, Path, description = "The target milestone id, such as MS-3"),
    ),
    request_body = TransferTaskBody,
    responses(
        (status = 200, description = "The move, including on an identical retry", body = TaskTransferView),
        (status = 400, description = "`invalid_id`, `invalid_request` (`details.reason` `not_owned` or `same_milestone`) or `invalid_name`", body = ErrorEnvelope),
        (status = 401, description = "`human_name_required` or `auth_required`", body = ErrorEnvelope),
        (status = 403, description = "`human_required`", body = ErrorEnvelope),
        (status = 404, description = "`not_found`, `task_not_found` or `project_not_found`", body = ErrorEnvelope),
        (status = 409, description = "`task_closed`: the task is done or archived; `goal_cancelled`; `goal_not_approved`; `milestone_blocked`: the milestone is outside its goal's active version (`details.reason` `outside_version`) or the version is achieved (`goal_achieved`); `dependency_cycle`: the task's needs would reverse the milestone order; `goal_request_conflict`", body = ErrorEnvelope),
        (status = 503, description = "`project_unavailable`", body = ErrorEnvelope),
        (status = 500, description = "Internal error", body = ErrorEnvelope),
    )
)]
async fn transfer_task(
    Project(project): Project,
    human: Human,
    Path((_slug, milestone)): Path<(String, String)>,
    ApiJson(Object(body)): ApiJson<Object<TransferTaskBody>>,
) -> Result<Json<TaskTransferView>, ApiError> {
    check_session(&human, body.expected_human.as_deref())?;
    let command = TransferCommand {
        task: id(&body.task)?,
        to: id(&milestone)?,
        reason: &body.reason,
        request_key: &body.request_key,
        approval: None,
    };
    Ok(Json(
        project.tasks.transfer_task(&human.actor(), command).await?,
    ))
}

/// Read which milestone owns a task now and every milestone that owned it before, oldest first, with the reason of each move. Side-effect free.
#[utoipa::path(
    get,
    path = "/api/v1/projects/{slug}/tasks/{task}/ownership",
    operation_id = "get_task_ownership",
    params(
        ("slug" = String, Path, description = "The project slug"),
        ("task" = String, Path, description = "The task id, such as T-4"),
    ),
    responses(
        (status = 200, description = "The task's current milestone and its ownership history", body = TaskOwnershipView),
        (status = 400, description = "`invalid_id`", body = ErrorEnvelope),
        (status = 404, description = "`task_not_found` or `project_not_found`", body = ErrorEnvelope),
        (status = 503, description = "`project_unavailable`", body = ErrorEnvelope),
        (status = 500, description = "Internal error", body = ErrorEnvelope),
    )
)]
async fn get_task_ownership(
    Project(project): Project,
    Path((_slug, task)): Path<(String, String)>,
) -> Result<Json<TaskOwnershipView>, ApiError> {
    Ok(Json(project.tasks.task_ownership(id(&task)?).await?))
}
