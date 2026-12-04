use axum::Json;
use fold_core::AreaName;
use fold_core::tasks::decisions::DecisionLine;
use serde::{Deserialize, Serialize};
use utoipa::{IntoParams, ToSchema};
use utoipa_axum::router::OpenApiRouter;
use utoipa_axum::routes;

use super::super::Project;
use super::super::error::{ApiError, ApiQuery, ErrorEnvelope, fold};
use crate::daemon::AppState;
use crate::services::tasks::{DecisionFilter, TaskDecision};

pub fn routes() -> OpenApiRouter<AppState> {
    OpenApiRouter::new().routes(routes!(list_decisions))
}

#[derive(Debug, Deserialize, IntoParams)]
#[into_params(parameter_in = Query)]
pub struct DecisionsQuery {
    /// Words that each occur in a listed decision, in any case; every decision when it is left out.
    pub query: Option<String>,
    /// Only the tasks that carry this area's label.
    pub area: Option<String>,
    /// A date as YYYY-MM-DD: leaves out the entries of an earlier date. A line without the entry form has no date and stays.
    pub since: Option<String>,
}

/// The decisions in task number order, and in section order within a task.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, ToSchema)]
pub struct DecisionList {
    pub decisions: Vec<DecisionItem>,
}

/// One item of a task's Decisions section: `entry` when it has the entry form, else `text` as written.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, ToSchema)]
pub struct DecisionItem {
    #[schema(example = "T-12")]
    pub task: String,
    pub title: String,
    #[schema(required = true)]
    pub entry: Option<DecisionEntry>,
    #[schema(required = true)]
    pub text: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, ToSchema)]
pub struct DecisionEntry {
    /// The day of the decision as YYYY-MM-DD, UTC.
    #[schema(example = "2026-12-04")]
    pub date: String,
    pub decision: String,
    pub by: String,
    pub source: String,
    /// The value the decision replaces; null when the entry names none.
    #[schema(required = true)]
    pub replaces: Option<String>,
}

impl From<TaskDecision> for DecisionItem {
    fn from(decision: TaskDecision) -> Self {
        let (entry, text) = match decision.line {
            DecisionLine::Entry(entry) => (
                Some(DecisionEntry {
                    date: entry.date,
                    decision: entry.decision,
                    by: entry.by,
                    source: entry.source,
                    replaces: entry.replaces,
                }),
                None,
            ),
            DecisionLine::Text(text) => (None, Some(text)),
        };
        Self {
            task: decision.task.to_string(),
            title: decision.title.to_string(),
            entry,
            text,
        }
    }
}

/// The entries of the Decisions section of every task, archived tasks too. It reads only.
#[utoipa::path(
    get,
    path = "/api/v1/projects/{slug}/decisions",
    operation_id = "list_decisions",
    params(
        ("slug" = String, Path, description = "The project slug"),
        DecisionsQuery,
    ),
    responses(
        (status = 200, description = "The decisions in task order", body = DecisionList),
        (status = 400, description = "`invalid_request`: `since` is not a date as YYYY-MM-DD; `invalid_name`: `area` is not an area name", body = ErrorEnvelope),
        (status = 404, description = "`area_not_found` or `project_not_found`", body = ErrorEnvelope),
        (status = 503, description = "`project_unavailable`", body = ErrorEnvelope),
        (status = 500, description = "Internal error", body = ErrorEnvelope),
    )
)]
pub async fn list_decisions(
    project: Project,
    ApiQuery(query): ApiQuery<DecisionsQuery>,
) -> Result<Json<DecisionList>, ApiError> {
    let filter = DecisionFilter {
        query: query.query.unwrap_or_default(),
        area: fold(query.area.as_deref().map(AreaName::parse).transpose())?,
        since: query.since,
    };
    let decisions = project.0.tasks.decisions(&filter).await?;
    Ok(Json(DecisionList {
        decisions: decisions.into_iter().map(DecisionItem::from).collect(),
    }))
}
