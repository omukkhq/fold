use axum::Json;
use axum::extract::Path;
use fold_core::cost::{
    Amount, CostPart, HelperReports, TaskCostReport, Tokens, TurnGroup, TurnPhase,
};
use fold_core::{TaskId, Timestamp};
use serde::{Deserialize, Serialize};
use utoipa::{IntoParams, ToSchema};
use utoipa_axum::router::OpenApiRouter;
use utoipa_axum::routes;

use super::super::Project;
use super::super::error::{ApiError, ApiQuery, ErrorEnvelope};
use super::super::tasks::id;
use super::workers::{WorkerProcessState, WorkerRole, WorkerRuntime};
use crate::daemon::AppState;
use crate::services::agents::ProjectCost;

pub fn routes() -> OpenApiRouter<AppState> {
    OpenApiRouter::new()
        .routes(routes!(project_cost))
        .routes(routes!(task_cost))
}

/// A time of a query string, in UTC milliseconds.
pub(crate) fn time_param(millis: i64) -> Result<Timestamp, ApiError> {
    Timestamp::from_millis(millis)
        .map_err(|_| ApiError::invalid_request("a time is UTC milliseconds within range"))
}

#[derive(Debug, Deserialize, IntoParams)]
#[into_params(parameter_in = Query)]
pub struct CostQuery {
    /// UTC milliseconds: count only the turns that ended at or after it, such as the start of the viewer's day; every turn without it.
    pub since: Option<i64>,
}

/// The tokens of turns, each turn's own from the reported usage. A stop's interrupt adds none.
#[derive(Debug, Serialize, ToSchema)]
pub struct TokenCounts {
    /// Input tokens that the prompt cache did not hold.
    pub input: u64,
    pub output: u64,
    pub cache_read: u64,
    pub cache_write: u64,
    /// All four added up.
    pub total: u64,
}

impl From<Tokens> for TokenCounts {
    fn from(tokens: Tokens) -> Self {
        Self {
            input: tokens.input,
            output: tokens.output,
            cache_read: tokens.cache_read,
            cache_write: tokens.cache_write,
            total: tokens.total(),
        }
    }
}

/// A sum of turns.
#[derive(Debug, Serialize, ToSchema)]
pub struct CostAmount {
    /// Known equivalent in millionths of a US dollar, not an invoice. See measurements for coverage.
    pub cost_micro_usd: u64,
    pub tokens: TokenCounts,
    pub turns: u64,
    /// How many workers ran the turns.
    pub workers: u64,
}

impl From<Amount> for CostAmount {
    fn from(amount: Amount) -> Self {
        Self {
            cost_micro_usd: amount.cost_micro_usd,
            tokens: amount.tokens.into(),
            turns: amount.turns,
            workers: amount.workers,
        }
    }
}

#[derive(Debug, Serialize, ToSchema)]
pub struct RoleCost {
    pub role: WorkerRole,
    pub cost_micro_usd: u64,
    pub tokens: TokenCounts,
    pub turns: u64,
    pub workers: u64,
}

#[derive(Debug, Serialize, ToSchema)]
pub struct AreaCost {
    /// Null for the review lead and the reviewers, who review the work of every area.
    #[schema(required = true, example = "web")]
    pub area: Option<String>,
    pub cost_micro_usd: u64,
    pub tokens: TokenCounts,
    pub turns: u64,
    pub workers: u64,
}

#[derive(Debug, Serialize, ToSchema)]
pub struct ModelCost {
    /// Null for turns with no model on record.
    #[schema(required = true, example = "claude-sonnet-5")]
    pub model: Option<String>,
    pub cost_micro_usd: u64,
    pub tokens: TokenCounts,
    pub turns: u64,
    pub workers: u64,
}

/// One worker's turns in the range. A stopped, failed or restarted worker keeps its turns.
#[derive(Debug, Serialize, ToSchema)]
pub struct WorkerCost {
    #[schema(example = "web-worker")]
    pub name: String,
    pub role: WorkerRole,
    /// Null for the review lead and reviewers.
    #[schema(required = true)]
    pub area: Option<String>,
    pub state: WorkerProcessState,
    /// The model of the worker's newest turn in the range.
    #[schema(required = true)]
    pub model: Option<String>,
    pub turns: u64,
    pub cost_micro_usd: u64,
    pub tokens: TokenCounts,
}

/// What one task cost in the range: `build` is its task workers' turns, `review` the turns of the reviewers of its proposals.
#[derive(Debug, Serialize, ToSchema)]
pub struct TaskCost {
    #[schema(example = "T-12")]
    pub task: String,
    pub title: String,
    /// The area of the task workers that built it; null while only reviewers worked on it.
    #[schema(required = true)]
    pub area: Option<String>,
    pub build_micro_usd: u64,
    pub review_micro_usd: u64,
    pub total_micro_usd: u64,
    pub tokens: TokenCounts,
    pub turns: u64,
}

/// The cost of one role's turns in one slot of `slot_minutes`.
#[derive(Debug, Serialize, ToSchema)]
pub struct CostSlot {
    /// UTC milliseconds of the start of the slot.
    #[schema(value_type = i64)]
    pub start: Timestamp,
    pub role: WorkerRole,
    pub cost_micro_usd: u64,
    /// Every token of the slot's turns.
    pub tokens: u64,
}

/// A subset of the turn usage, not extra tokens or a separate charge.
#[derive(Debug, Serialize, ToSchema)]
pub struct HelperUsage {
    /// Turns with an attributable report, including measured zero.
    pub reports: u64,
    /// Advisor iterations or distinct nested model requests.
    pub calls: u64,
    pub tokens: TokenCounts,
}

impl From<HelperReports> for HelperUsage {
    fn from(helper: HelperReports) -> Self {
        Self {
            reports: helper.reports,
            calls: helper.usage.calls,
            tokens: helper.usage.tokens.into(),
        }
    }
}

#[derive(Debug, Serialize, ToSchema)]
#[serde(rename_all = "snake_case")]
pub enum CostPhase {
    Build,
    /// The author's open revision needed changes or failed integration checks at turn start.
    Rework,
    Review,
    /// A lead, supervised main or a worker without a single bound subject.
    Shared,
    /// Historical or missing turn-start evidence.
    Unknown,
}

/// One non-overlapping part of the total. Owner and revision describe the work
/// at the time, not the current goal draft or the proposal's latest revision.
#[derive(Debug, Serialize, ToSchema)]
pub struct TurnMeasurement {
    pub worker: String,
    pub role: WorkerRole,
    /// The area the cost view counts the turns for: null for the review lead, the reviewers and the main agent, which serve every area.
    #[schema(required = true)]
    pub area: Option<String>,
    /// The part of the task's cost, the same split as the task's build and review amounts. A shared turn is `build`.
    pub part: CostPartKind,
    /// Actual launch runtime. Null without a recorded binding.
    #[schema(required = true)]
    pub runtime: Option<WorkerRuntime>,
    /// The worker's model at the end of the turn.
    #[schema(required = true)]
    pub model: Option<String>,
    /// The task built or reviewed. Null for shared work.
    #[schema(required = true)]
    pub task: Option<String>,
    #[schema(required = true)]
    pub proposal: Option<String>,
    #[schema(required = true)]
    pub proposal_version: Option<u32>,
    #[schema(required = true)]
    pub goal: Option<String>,
    #[schema(required = true)]
    pub goal_version: Option<u32>,
    #[schema(required = true)]
    pub milestone: Option<String>,
    pub phase: CostPhase,
    pub turns: u64,
    /// Interruptions are not turns, but their reported cost still counts.
    pub interrupted: u64,
    /// Reported API-price equivalent subtotal; null without a report. Not billed spend.
    #[schema(required = true)]
    pub cost_micro_usd: Option<u64>,
    /// Reports out of `turns + interrupted`.
    pub cost_reports: u64,
    pub tokens: TokenCounts,
    /// Usage reports out of `turns`. For historical data only nonzero usage is identifiable.
    pub token_reports: u64,
    /// Null without a complete, attributable report.
    #[schema(required = true)]
    pub advisor: Option<HelperUsage>,
    #[schema(required = true)]
    pub subagent: Option<HelperUsage>,
}

impl From<TurnGroup> for TurnMeasurement {
    fn from(group: TurnGroup) -> Self {
        let coverage = group.coverage;
        let proposal = group
            .proposal
            .or_else(|| coverage.revision.map(|(proposal, _)| proposal));
        Self {
            worker: group.agent.to_string(),
            role: group.role.into(),
            area: group.report_area().map(ToString::to_string),
            part: group.part().into(),
            runtime: coverage.runtime.map(WorkerRuntime::from),
            model: group.model,
            task: group.subject.map(|(task, _)| task.to_string()),
            proposal: proposal.map(|proposal| proposal.to_string()),
            proposal_version: coverage
                .revision
                .filter(|(revision, _)| Some(*revision) == proposal)
                .map(|(_, version)| version),
            goal: coverage.owner.map(|(goal, _, _)| goal.to_string()),
            goal_version: coverage.owner.map(|(_, version, _)| version),
            milestone: coverage
                .owner
                .map(|(_, _, milestone)| milestone.to_string()),
            phase: match coverage.phase {
                TurnPhase::Build => CostPhase::Build,
                TurnPhase::Rework => CostPhase::Rework,
                TurnPhase::Review => CostPhase::Review,
                TurnPhase::Shared => CostPhase::Shared,
                TurnPhase::Unknown => CostPhase::Unknown,
            },
            turns: group.turns,
            interrupted: coverage.interrupted,
            cost_micro_usd: (coverage.cost_reports > 0).then_some(group.cost_micro_usd),
            cost_reports: coverage.cost_reports,
            tokens: group.tokens.into(),
            token_reports: coverage.token_reports,
            advisor: coverage.advisor.measured().map(HelperUsage::from),
            subagent: coverage.subagent.measured().map(HelperUsage::from),
        }
    }
}

/// Reported equivalents for supervised workers since `since`. No price table
/// or interactive sessions outside the supervisor are included.
#[derive(Debug, Serialize, ToSchema)]
pub struct ProjectCostView {
    /// The `since` of the request; null for all time.
    #[schema(value_type = Option<i64>, required = true)]
    pub since: Option<Timestamp>,
    pub total: CostAmount,
    /// The same total split by launch runtime, assignment and phase, with report coverage.
    pub measurements: Vec<TurnMeasurement>,
    /// UTC milliseconds of the end of the oldest turn in the range; null without a turn.
    #[schema(value_type = Option<i64>, required = true)]
    pub first_turn_at: Option<Timestamp>,
    /// Every role, a role without a turn with 0.
    pub by_role: Vec<RoleCost>,
    /// The most expensive first.
    pub by_area: Vec<AreaCost>,
    /// The most expensive first.
    pub by_model: Vec<ModelCost>,
    /// The most expensive first.
    pub workers: Vec<WorkerCost>,
    /// Every task a turn in the range counts for, the most expensive first.
    pub tasks: Vec<TaskCost>,
    /// Oldest first; a slot without a turn is left out. A range of up to seven days has 15-minute slots, which add up to any viewer's own hours and days, because every time zone's offset is a whole number of them; a longer range has hour slots, which a viewer adds up into days.
    pub slots: Vec<CostSlot>,
    #[schema(example = 15)]
    pub slot_minutes: u32,
}

impl From<ProjectCost> for ProjectCostView {
    fn from(cost: ProjectCost) -> Self {
        let ProjectCost {
            since,
            report,
            measurements,
            slots,
            slot_millis,
        } = cost;
        let name = |area: Option<fold_core::AreaName>| area.map(|area| area.to_string());
        Self {
            since,
            total: report.total.into(),
            measurements: measurements
                .into_iter()
                .map(TurnMeasurement::from)
                .collect(),
            first_turn_at: report.first_turn_at,
            by_role: report
                .by_role
                .into_iter()
                .map(|(role, amount)| RoleCost {
                    role: role.into(),
                    cost_micro_usd: amount.cost_micro_usd,
                    tokens: amount.tokens.into(),
                    turns: amount.turns,
                    workers: amount.workers,
                })
                .collect(),
            by_area: report
                .by_area
                .into_iter()
                .map(|(area, amount)| AreaCost {
                    area: name(area),
                    cost_micro_usd: amount.cost_micro_usd,
                    tokens: amount.tokens.into(),
                    turns: amount.turns,
                    workers: amount.workers,
                })
                .collect(),
            by_model: report
                .by_model
                .into_iter()
                .map(|(model, amount)| ModelCost {
                    model,
                    cost_micro_usd: amount.cost_micro_usd,
                    tokens: amount.tokens.into(),
                    turns: amount.turns,
                    workers: amount.workers,
                })
                .collect(),
            workers: report
                .workers
                .into_iter()
                .map(|worker| WorkerCost {
                    name: worker.agent.to_string(),
                    role: worker.role.into(),
                    area: name(worker.area),
                    state: worker.state.into(),
                    model: worker.model,
                    turns: worker.turns,
                    cost_micro_usd: worker.cost_micro_usd,
                    tokens: worker.tokens.into(),
                })
                .collect(),
            tasks: report
                .tasks
                .into_iter()
                .map(|task| TaskCost {
                    total_micro_usd: task.total_micro_usd(),
                    task: task.task.to_string(),
                    title: task.title,
                    area: name(task.area),
                    build_micro_usd: task.build_micro_usd,
                    review_micro_usd: task.review_micro_usd,
                    tokens: task.tokens.into(),
                    turns: task.turns,
                })
                .collect(),
            slots: slots
                .into_iter()
                .map(|slot| CostSlot {
                    start: slot.start,
                    role: slot.role.into(),
                    cost_micro_usd: slot.cost_micro_usd,
                    tokens: slot.tokens,
                })
                .collect(),
            slot_minutes: u32::try_from(slot_millis / 60_000).unwrap_or(15),
        }
    }
}

/// What the project's supervised workers cost: the total, the splits by role, area, model, worker and task, and the cost by slot and role.
#[utoipa::path(
    get,
    path = "/api/v1/projects/{slug}/cost",
    operation_id = "project_cost",
    params(("slug" = String, Path, description = "The project slug"), CostQuery),
    responses(
        (status = 200, description = "The project's cost", body = ProjectCostView),
        (status = 400, description = "`invalid_request`: `since` is not a time", body = ErrorEnvelope),
        (status = 404, description = "`project_not_found`", body = ErrorEnvelope),
        (status = 503, description = "`project_unavailable`", body = ErrorEnvelope),
        (status = 500, description = "Internal error", body = ErrorEnvelope),
    )
)]
pub async fn project_cost(
    project: Project,
    ApiQuery(query): ApiQuery<CostQuery>,
) -> Result<Json<ProjectCostView>, ApiError> {
    let since = query.since.map(time_param).transpose()?;
    let cost = project.0.agents().project_cost(since).await?;
    Ok(Json(cost.into()))
}

/// Which part of a task's cost a worker's turns are: `review` for turns bound to a proposal, `build` for the others.
#[derive(Debug, Clone, Copy, Serialize, ToSchema)]
#[serde(rename_all = "snake_case")]
pub enum CostPartKind {
    Build,
    Review,
}

impl From<CostPart> for CostPartKind {
    fn from(part: CostPart) -> Self {
        match part {
            CostPart::Build => Self::Build,
            CostPart::Review => Self::Review,
        }
    }
}

/// One worker's turns for the task.
#[derive(Debug, Serialize, ToSchema)]
pub struct TaskWorkerCost {
    #[schema(example = "web-worker")]
    pub name: String,
    pub role: WorkerRole,
    pub part: CostPartKind,
    /// The model of the worker's newest turn for the task.
    #[schema(required = true)]
    pub model: Option<String>,
    /// The proposals of the task a reviewer reviewed, such as `P-3`, in number order; empty for a build.
    pub proposals: Vec<String>,
    pub turns: u64,
    pub cost_micro_usd: u64,
    pub tokens: TokenCounts,
}

/// Reported equivalents for the task workers and the reviewers of the task's proposals.
#[derive(Debug, Serialize, ToSchema)]
pub struct TaskCostView {
    #[schema(example = "T-12")]
    pub task: String,
    pub build_micro_usd: u64,
    pub review_micro_usd: u64,
    pub total_micro_usd: u64,
    pub tokens: TokenCounts,
    pub turns: u64,
    /// The builders first, then the reviewers, each in the order they first worked on the task.
    pub workers: Vec<TaskWorkerCost>,
    pub measurements: Vec<TurnMeasurement>,
}

fn task_cost_view(task: TaskId, report: TaskCostReport, groups: Vec<TurnGroup>) -> TaskCostView {
    TaskCostView {
        task: task.to_string(),
        measurements: groups.into_iter().map(TurnMeasurement::from).collect(),
        build_micro_usd: report.build_micro_usd,
        review_micro_usd: report.review_micro_usd,
        total_micro_usd: report
            .build_micro_usd
            .saturating_add(report.review_micro_usd),
        tokens: report.tokens.into(),
        turns: report.turns,
        workers: report
            .workers
            .into_iter()
            .map(|row| TaskWorkerCost {
                name: row.agent.to_string(),
                role: row.role.into(),
                part: row.part.into(),
                model: row.model,
                proposals: row.proposals.iter().map(ToString::to_string).collect(),
                turns: row.turns,
                cost_micro_usd: row.cost_micro_usd,
                tokens: row.tokens.into(),
            })
            .collect(),
    }
}

/// What one task cost, with one row per worker that built it or reviewed one of its proposals.
#[utoipa::path(
    get,
    path = "/api/v1/projects/{slug}/cost/tasks/{id}",
    operation_id = "task_cost",
    params(
        ("slug" = String, Path, description = "The project slug"),
        ("id" = String, Path, description = "The task id, such as T-12"),
    ),
    responses(
        (status = 200, description = "The task's cost", body = TaskCostView),
        (status = 400, description = "`invalid_id`", body = ErrorEnvelope),
        (status = 404, description = "`task_not_found` or `project_not_found`", body = ErrorEnvelope),
        (status = 503, description = "`project_unavailable`", body = ErrorEnvelope),
        (status = 500, description = "Internal error", body = ErrorEnvelope),
    )
)]
pub async fn task_cost(
    project: Project,
    Path((_slug, task)): Path<(String, String)>,
) -> Result<Json<TaskCostView>, ApiError> {
    let task: TaskId = id(&task)?;
    let (report, groups) = project.0.agents().task_cost(task).await?;
    Ok(Json(task_cost_view(task, report, groups)))
}

#[cfg(test)]
mod tests {
    use fold_core::cost::{TurnCoverage, TurnGroup};
    use fold_core::{AgentName, AreaName, ProposalId, Role, TaskId, Timestamp, WorkerState};

    use super::{CostPartKind, TurnMeasurement};

    fn reviewer_group(revision: u32) -> TurnGroup {
        let proposal = ProposalId::from_number(3);
        TurnGroup {
            agent: AgentName::parse("reviewer-1").unwrap(),
            role: Role::Reviewer,
            area: Some(AreaName::parse("web").unwrap()),
            state: WorkerState::Idle,
            model: None,
            task: None,
            proposal,
            subject: Some((TaskId::from_number(1).unwrap(), "A".to_owned())),
            turns: 1,
            cost_micro_usd: 5,
            tokens: fold_core::cost::Tokens::default(),
            first_at: Timestamp::from_millis(1).unwrap(),
            last_at: Timestamp::from_millis(2).unwrap(),
            coverage: TurnCoverage {
                revision: ProposalId::from_number(revision).map(|id| (id, 2)),
                cost_reports: 1,
                ..TurnCoverage::default()
            },
        }
    }

    #[test]
    fn a_measurement_takes_the_part_and_area_of_the_totals_and_only_its_own_proposal_version() {
        let row = TurnMeasurement::from(reviewer_group(3));
        assert!(matches!(row.part, CostPartKind::Review));
        assert_eq!(row.area, None, "reviewers count for every area");
        assert_eq!(
            (row.proposal.as_deref(), row.proposal_version),
            (Some("P-3"), Some(2))
        );
        let other = TurnMeasurement::from(reviewer_group(4));
        assert_eq!(
            (other.proposal.as_deref(), other.proposal_version),
            (Some("P-3"), None),
            "a version of another proposal is not paired with P-3"
        );
    }
}
