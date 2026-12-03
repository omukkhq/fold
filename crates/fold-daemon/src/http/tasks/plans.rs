use axum::Json;
use axum::extract::Path;
use fold_core::{TaskId, Timestamp};
use fold_store::tasks::plans::{PlanAuthor, PlanRow};
use serde::Serialize;
use utoipa::ToSchema;
use utoipa_axum::router::OpenApiRouter;
use utoipa_axum::routes;

use super::super::Project;
use super::super::error::{ApiError, ErrorEnvelope};
use super::id;
use crate::daemon::AppState;

pub fn routes() -> OpenApiRouter<AppState> {
    OpenApiRouter::new()
        .routes(routes!(list_task_plans))
        .routes(routes!(task_plan_of_task))
}

/// A task a published plan created, by the plan-local key it had in the draft.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, ToSchema)]
pub struct PlanTaskLink {
    #[schema(example = "api")]
    pub key: String,
    #[schema(example = "T-12")]
    pub id: String,
}

/// The record of a published plan: the user's approval and the tasks it created.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, ToSchema)]
pub struct TaskPlanRecord {
    #[schema(example = "billing-v2")]
    pub name: String,
    /// The agent that wrote the plan, or `human:<name>`.
    #[schema(example = "main")]
    pub author: String,
    pub summary: String,
    /// The user's words that approved the plan.
    pub approval: String,
    /// UTC milliseconds.
    #[schema(value_type = i64)]
    pub published_at: Timestamp,
    /// The tasks the plan created, in the order it created them. A task deleted since is left out.
    pub tasks: Vec<PlanTaskLink>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, ToSchema)]
pub struct TaskPlanRecords {
    /// Oldest first.
    pub plans: Vec<TaskPlanRecord>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, ToSchema)]
pub struct TaskPlanOfTask {
    /// The published plan that created the task; null for a task no plan created.
    #[schema(required = true)]
    pub plan: Option<TaskPlanRecord>,
}

fn record(plan: PlanRow, tasks: Vec<(String, TaskId)>) -> Option<TaskPlanRecord> {
    let author = match plan.author {
        PlanAuthor::Agent(name) => name.to_string(),
        PlanAuthor::Human(name) => format!("human:{name}"),
    };
    let (approval, _) = plan.approval?;
    Some(TaskPlanRecord {
        name: plan.name,
        author,
        summary: plan.summary?,
        approval,
        published_at: plan.published_at?,
        tasks: tasks
            .into_iter()
            .map(|(key, id)| PlanTaskLink {
                key,
                id: id.to_string(),
            })
            .collect(),
    })
}

/// The records of the published plans. A draft is no record and stays out.
#[utoipa::path(
    get,
    path = "/api/v1/projects/{slug}/task-plans",
    operation_id = "list_task_plans",
    params(("slug" = String, Path, description = "The project slug")),
    responses(
        (status = 200, description = "The published plans, oldest first", body = TaskPlanRecords),
        (status = 404, description = "`project_not_found`", body = ErrorEnvelope),
        (status = 503, description = "`project_unavailable`", body = ErrorEnvelope),
        (status = 500, description = "Internal error", body = ErrorEnvelope),
    )
)]
pub async fn list_task_plans(project: Project) -> Result<Json<TaskPlanRecords>, ApiError> {
    let records = project.0.tasks.plan_records().await?;
    Ok(Json(TaskPlanRecords {
        plans: records
            .into_iter()
            .filter_map(|(plan, tasks)| record(plan, tasks))
            .collect(),
    }))
}

/// The published plan a task came from.
#[utoipa::path(
    get,
    path = "/api/v1/projects/{slug}/tasks/{id}/plan",
    operation_id = "task_plan_of_task",
    params(
        ("slug" = String, Path, description = "The project slug"),
        ("id" = String, Path, description = "The task id, such as T-12"),
    ),
    responses(
        (status = 200, description = "The plan, or null", body = TaskPlanOfTask),
        (status = 400, description = "`invalid_id`", body = ErrorEnvelope),
        (status = 404, description = "`task_not_found` or `project_not_found`", body = ErrorEnvelope),
        (status = 503, description = "`project_unavailable`", body = ErrorEnvelope),
        (status = 500, description = "Internal error", body = ErrorEnvelope),
    )
)]
pub async fn task_plan_of_task(
    project: Project,
    Path((_slug, task)): Path<(String, String)>,
) -> Result<Json<TaskPlanOfTask>, ApiError> {
    let plan = project.0.tasks.plan_of_task(id(&task)?).await?;
    Ok(Json(TaskPlanOfTask {
        plan: plan.and_then(|(plan, tasks)| record(plan, tasks)),
    }))
}
