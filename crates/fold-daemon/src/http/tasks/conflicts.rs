use axum::Json;
use fold_core::tasks::overlap::{ConflictReport, LiveSide};
use serde::Serialize;
use utoipa::ToSchema;
use utoipa_axum::router::OpenApiRouter;
use utoipa_axum::routes;

use super::super::Project;
use super::super::error::{ApiError, ErrorEnvelope};
use crate::daemon::AppState;

pub fn routes() -> OpenApiRouter<AppState> {
    OpenApiRouter::new().routes(routes!(conflict_report))
}

/// Which proposals and workspaces touch the same paths, from stored ids and paths only. The history counts read the newest 500 proposals; `live` reads every task with an implementation claim. It never blocks, orders or locks work.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, ToSchema)]
pub struct ProjectConflictReport {
    /// Conflicted integrations, the early test-merges of the integration queue included.
    pub conflicts: u64,
    /// Distinct proposals with a conflicted integration.
    pub proposals: u64,
    /// Proposals with at least one recorded changed file: the denominator of `proposals`.
    pub touched: u64,
    /// The most conflicted files first.
    pub paths: Vec<PathConflictsView>,
    /// Versions that only moved a reviewed change onto a newer main; a reviewer reviewed each again.
    pub conflict_only_versions: u64,
    /// The median time in milliseconds from the start of a claim to integration, over every integrated proposal; null when none integrated.
    #[schema(required = true)]
    pub wait_ms: Option<i64>,
    /// Pairs of tasks with an implementation claim that touch the same paths now, by their expected paths, their open proposal's newest version or their live workspace's conflicts.
    pub live: Vec<LivePairView>,
    /// Pairs left out of `live` past its limit.
    pub more_live: u64,
}

/// How one file fared at integration.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, ToSchema)]
pub struct PathConflictsView {
    #[schema(example = "web/src/board.ts")]
    pub path: String,
    /// Conflicted integrations whose report names the file.
    pub conflicts: u64,
    /// Distinct proposals among them.
    pub proposals: u64,
    /// Proposals whose versions changed the file.
    pub touched: u64,
    /// Of `touched`, those that never conflicted on the file.
    pub clean: u64,
}

/// Two live assignments and the paths they share, as `[first's, second's]`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, ToSchema)]
pub struct LivePairView {
    pub first: LiveSideView,
    pub second: LiveSideView,
    pub paths: Vec<[String; 2]>,
    /// Shared paths left out of `paths` past its limit.
    pub more_paths: u64,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, ToSchema)]
pub struct LiveSideView {
    #[schema(example = "T-12")]
    pub task: String,
    #[schema(example = "P-3", required = true)]
    pub proposal: Option<String>,
    #[schema(example = "ws-9", required = true)]
    pub workspace: Option<String>,
}

fn more(total: usize, shown: usize) -> u64 {
    u64::try_from(total.saturating_sub(shown)).unwrap_or(u64::MAX)
}

impl From<LiveSide> for LiveSideView {
    fn from(side: LiveSide) -> Self {
        Self {
            task: side.task.to_string(),
            proposal: side.proposal.map(|id| id.to_string()),
            workspace: side.workspace.map(|id| id.to_string()),
        }
    }
}

impl From<ConflictReport> for ProjectConflictReport {
    fn from(report: ConflictReport) -> Self {
        Self {
            conflicts: report.conflicts,
            proposals: report.proposals,
            touched: report.touched,
            paths: report
                .paths
                .into_iter()
                .map(|path| PathConflictsView {
                    path: path.path,
                    conflicts: path.conflicts,
                    proposals: path.proposals,
                    touched: path.touched,
                    clean: path.clean,
                })
                .collect(),
            conflict_only_versions: report.conflict_only_versions,
            wait_ms: report.wait_ms,
            more_live: more(report.live_pair_count, report.live.len()),
            live: report
                .live
                .into_iter()
                .map(|pair| LivePairView {
                    first: pair.first.into(),
                    second: pair.second.into(),
                    more_paths: more(pair.path_count, pair.paths.len()),
                    paths: pair
                        .paths
                        .into_iter()
                        .map(|(first, second)| [first, second])
                        .collect(),
                })
                .collect(),
        }
    }
}

/// The project's read-only conflict report. It reads only.
#[utoipa::path(
    get,
    path = "/api/v1/projects/{slug}/conflicts",
    operation_id = "conflict_report",
    params(("slug" = String, Path, description = "The project slug")),
    responses(
        (status = 200, description = "The conflict report", body = ProjectConflictReport),
        (status = 404, description = "`project_not_found`", body = ErrorEnvelope),
        (status = 503, description = "`project_unavailable`", body = ErrorEnvelope),
        (status = 500, description = "Internal error", body = ErrorEnvelope),
    )
)]
pub async fn conflict_report(project: Project) -> Result<Json<ProjectConflictReport>, ApiError> {
    let report = project.0.tasks.conflict_report().await?;
    Ok(Json(report.into()))
}
