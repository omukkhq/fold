use axum::Json;
use axum::extract::Path;
use axum::http::StatusCode;
use fold_core::ExperimentId;
use fold_core::experiments::{
    Arm, ArmReport, Comparison, Decision, ExperimentState, Spread, Variable,
};
use serde::{Deserialize, Serialize};
use utoipa::ToSchema;
use utoipa_axum::router::OpenApiRouter;
use utoipa_axum::routes;

use super::super::Project;
use super::super::actor::Human;
use super::super::error::{ApiError, ApiJson, ErrorEnvelope};
use super::super::tasks::id;
use super::workers::WorkerRole;
use crate::daemon::AppState;
use crate::services::agents::{ExperimentView, StartExperiment};

pub fn routes() -> OpenApiRouter<AppState> {
    OpenApiRouter::new()
        .routes(routes!(list_experiments, start_experiment))
        .routes(routes!(get_experiment))
        .routes(routes!(decide_experiment))
}

/// The launch setting an experiment varies. Only `effort` and `cache_ttl` can start; `advisor` names a stored experiment on the advisor, which reads and reports but cannot start, since fold gives no worker an advisor.
#[derive(Debug, Clone, Copy, Serialize, Deserialize, ToSchema)]
#[serde(rename_all = "snake_case")]
pub enum ExperimentVariable {
    Advisor,
    Effort,
    CacheTtl,
    AssignmentSummary,
    Prompt,
}

impl From<Variable> for ExperimentVariable {
    fn from(variable: Variable) -> Self {
        match variable {
            Variable::Advisor => Self::Advisor,
            Variable::Effort => Self::Effort,
            Variable::CacheTtl => Self::CacheTtl,
            Variable::AssignmentSummary => Self::AssignmentSummary,
            Variable::Prompt => Self::Prompt,
        }
    }
}

impl From<ExperimentVariable> for Variable {
    fn from(variable: ExperimentVariable) -> Self {
        match variable {
            ExperimentVariable::Advisor => Self::Advisor,
            ExperimentVariable::Effort => Self::Effort,
            ExperimentVariable::CacheTtl => Self::CacheTtl,
            ExperimentVariable::AssignmentSummary => Self::AssignmentSummary,
            ExperimentVariable::Prompt => Self::Prompt,
        }
    }
}

#[derive(Debug, Clone, Copy, Serialize, ToSchema)]
#[serde(rename_all = "snake_case")]
pub enum ExperimentArm {
    Control,
    Treatment,
}

impl From<Arm> for ExperimentArm {
    fn from(arm: Arm) -> Self {
        match arm {
            Arm::Control => Self::Control,
            Arm::Treatment => Self::Treatment,
        }
    }
}

#[derive(Debug, Clone, Copy, Serialize, ToSchema)]
#[serde(rename_all = "snake_case")]
pub enum ExperimentStatus {
    Running,
    Decided,
}

impl From<ExperimentState> for ExperimentStatus {
    fn from(state: ExperimentState) -> Self {
        match state {
            ExperimentState::Running => Self::Running,
            ExperimentState::Decided => Self::Decided,
        }
    }
}

#[derive(Debug, Clone, Copy, Serialize, Deserialize, ToSchema)]
#[serde(rename_all = "snake_case")]
pub enum ExperimentDecision {
    Adopt,
    Reject,
}

impl From<Decision> for ExperimentDecision {
    fn from(decision: Decision) -> Self {
        match decision {
            Decision::Adopt => Self::Adopt,
            Decision::Reject => Self::Reject,
        }
    }
}

impl From<ExperimentDecision> for Decision {
    fn from(decision: ExperimentDecision) -> Self {
        match decision {
            ExperimentDecision::Adopt => Self::Adopt,
            ExperimentDecision::Reject => Self::Reject,
        }
    }
}

/// The smallest, middle and largest value over an arm's tasks; the middle of an even count is the lower one.
#[derive(Debug, Serialize, ToSchema)]
pub struct SpreadView {
    pub min: u64,
    pub median: u64,
    pub max: u64,
}

impl From<Spread> for SpreadView {
    fn from(spread: Spread) -> Self {
        Self {
            min: spread.min,
            median: spread.median,
            max: spread.max,
        }
    }
}

/// One arm's numbers from its launches. Failed and interrupted turns count in the cost; sums hold only the turns that reported them, and the unknown counts say how many did not.
#[derive(Debug, Serialize, ToSchema)]
pub struct ExperimentArmView {
    pub arm: ExperimentArm,
    pub tasks: u64,
    /// Tasks completed by an integration whose merged-tree checks passed and that no reopen reversed within 14 days.
    pub verified: u64,
    pub turns: u64,
    pub failed_turns: u64,
    pub interrupted_turns: u64,
    pub cost_micro_usd: u64,
    pub cost_unknown_turns: u64,
    /// Null while a turn's cost is unknown or no task is verified.
    #[schema(required = true)]
    pub cost_per_verified_micro_usd: Option<u64>,
    /// Over the tasks whose every turn reported its cost; null without one.
    #[schema(required = true)]
    pub cost_per_task: Option<SpreadView>,
    pub input_tokens: u64,
    pub output_tokens: u64,
    pub cache_read_tokens: u64,
    pub cache_write_tokens: u64,
    pub tokens_unknown_turns: u64,
    /// The input and cache tokens of each task's first turn in the arm.
    #[schema(required = true)]
    pub first_request_tokens: Option<SpreadView>,
    /// Proposal versions after each task's first: for a reviewer, after the version it found under review.
    pub extra_versions: u64,
    pub failed_check_runs: u64,
    pub request_changes: u64,
    /// From the arm's assignment to the task's completion.
    #[schema(required = true)]
    pub time_to_integration_ms: Option<SpreadView>,
    /// Turns that the arm's launches ran on another task or on no task, such as a reviewer's later proposal of another task. They ran with this arm's value but are in none of the numbers above.
    pub outside_turns: u64,
    /// The cost of those turns that reported one.
    pub outside_cost_micro_usd: u64,
    pub outside_cost_unknown_turns: u64,
}

impl From<ArmReport> for ExperimentArmView {
    fn from(report: ArmReport) -> Self {
        Self {
            arm: report.arm.into(),
            tasks: report.tasks,
            verified: report.verified,
            turns: report.turns,
            failed_turns: report.failed_turns,
            interrupted_turns: report.interrupted_turns,
            cost_micro_usd: report.cost_micro_usd,
            cost_unknown_turns: report.cost_unknown_turns,
            cost_per_verified_micro_usd: report.cost_per_verified_micro_usd,
            cost_per_task: report.cost_per_task.map(Into::into),
            input_tokens: report.input_tokens,
            output_tokens: report.output_tokens,
            cache_read_tokens: report.cache_read_tokens,
            cache_write_tokens: report.cache_write_tokens,
            tokens_unknown_turns: report.tokens_unknown_turns,
            first_request_tokens: report.first_request_tokens.map(Into::into),
            extra_versions: report.extra_versions,
            failed_check_runs: report.failed_check_runs,
            request_changes: report.request_changes,
            time_to_integration_ms: report.time_to_integration_ms.map(Into::into),
            outside_turns: report.outside_turns,
            outside_cost_micro_usd: report.outside_cost_micro_usd,
            outside_cost_unknown_turns: report.outside_cost_unknown_turns,
        }
    }
}

/// The treatment against the control, in thousandths: 1000 is equal.
#[derive(Debug, Serialize, ToSchema)]
pub struct ExperimentComparison {
    pub control_verified_permille: u64,
    pub treatment_verified_permille: u64,
    /// Null while either arm has a turn of unknown cost or no verified task.
    #[schema(required = true)]
    pub cost_per_verified_permille: Option<u64>,
    #[schema(required = true)]
    pub median_cost_per_task_permille: Option<u64>,
}

impl From<Comparison> for ExperimentComparison {
    fn from(comparison: Comparison) -> Self {
        Self {
            control_verified_permille: comparison.control_verified_permille,
            treatment_verified_permille: comparison.treatment_verified_permille,
            cost_per_verified_permille: comparison.cost_per_verified_permille,
            median_cost_per_task_permille: comparison.median_cost_per_task_permille,
        }
    }
}

/// An experiment on one launch setting of a role, with each arm's numbers. A decided experiment stays, also with a negative result.
#[derive(Debug, Serialize, ToSchema)]
pub struct ExperimentEntry {
    #[schema(example = "X-3")]
    pub id: String,
    pub role: WorkerRole,
    pub variable: ExperimentVariable,
    #[schema(example = "high")]
    pub control: String,
    #[schema(example = "medium")]
    pub treatment: String,
    /// The tasks each arm needs before the arms are compared.
    pub min_tasks: u32,
    pub state: ExperimentStatus,
    #[schema(required = true)]
    pub decision: Option<ExperimentDecision>,
    #[schema(required = true)]
    pub decided_by: Option<String>,
    #[schema(required = true)]
    pub reason: Option<String>,
    pub started_by: String,
    #[schema(value_type = i64)]
    pub started_at: fold_core::Timestamp,
    #[schema(value_type = Option<i64>, required = true)]
    pub ended_at: Option<fold_core::Timestamp>,
    pub control_arm: ExperimentArmView,
    pub treatment_arm: ExperimentArmView,
    /// Null until both arms have `min_tasks` tasks.
    #[schema(required = true)]
    pub comparison: Option<ExperimentComparison>,
}

impl From<ExperimentView> for ExperimentEntry {
    fn from(view: ExperimentView) -> Self {
        let ExperimentView { row, report } = view;
        Self {
            id: row.number.to_string(),
            role: row.role.into(),
            variable: row.variable.into(),
            control: row.control,
            treatment: row.treatment,
            min_tasks: row.min_tasks,
            state: row.state.into(),
            decision: row.decision.map(Into::into),
            decided_by: row.decided_by,
            reason: row.reason,
            started_by: row.started_by,
            started_at: row.started_at,
            ended_at: row.ended_at,
            control_arm: report.control.into(),
            treatment_arm: report.treatment.into(),
            comparison: report.comparison.map(Into::into),
        }
    }
}

#[derive(Debug, Serialize, ToSchema)]
pub struct ExperimentList {
    /// Newest first.
    pub experiments: Vec<ExperimentEntry>,
}

#[derive(Debug, Deserialize, ToSchema)]
#[serde(deny_unknown_fields)]
pub struct StartExperimentBody {
    /// `task_worker` or `reviewer`: the arms are assigned by task.
    pub role: WorkerRole,
    pub variable: ExperimentVariable,
    /// The value to compare with: for `effort` a level or `default`, fold's default effort medium, which is no other value than `medium`; for `cache_ttl` `1h` or `5m`.
    #[schema(example = "high")]
    pub control: String,
    /// The value under test, of the same kind as `control`.
    #[schema(example = "medium")]
    pub treatment: String,
    /// The tasks each arm needs before a comparison; 5 when left out.
    #[serde(default)]
    pub min_tasks: Option<u32>,
}

#[derive(Debug, Deserialize, ToSchema)]
#[serde(deny_unknown_fields)]
pub struct DecideExperimentBody {
    pub decision: ExperimentDecision,
    /// What the report showed, kept with the decision.
    pub reason: String,
}

/// A recorded decision. Adoption changes no default by itself: the human applies `config_diff` to `.fold/config.toml`.
#[derive(Debug, Serialize, ToSchema)]
pub struct DecidedExperiment {
    pub experiment: ExperimentEntry,
    /// The exact change to the role's `[roles.<role>]` section against the config file as it is now; null for a rejection.
    #[schema(required = true)]
    pub config_diff: Option<String>,
}

/// Every experiment of the project with its report.
#[utoipa::path(
    get,
    path = "/api/v1/projects/{slug}/experiments",
    operation_id = "list_experiments",
    params(("slug" = String, Path, description = "The project slug")),
    responses(
        (status = 200, description = "The experiments, newest first", body = ExperimentList),
        (status = 401, description = "`human_name_required`", body = ErrorEnvelope),
        (status = 404, description = "`project_not_found`", body = ErrorEnvelope),
        (status = 503, description = "`project_unavailable`", body = ErrorEnvelope),
        (status = 500, description = "Internal error", body = ErrorEnvelope),
    )
)]
pub async fn list_experiments(
    human: Human,
    project: Project,
) -> Result<Json<ExperimentList>, ApiError> {
    let views = project.0.agents().experiments(&human.actor()).await?;
    Ok(Json(ExperimentList {
        experiments: views.into_iter().map(Into::into).collect(),
    }))
}

/// Starts an experiment of a role; the role's workers take an arm by task at their first launch while it runs. The project's config does not change.
#[utoipa::path(
    post,
    path = "/api/v1/projects/{slug}/experiments",
    operation_id = "start_experiment",
    params(("slug" = String, Path, description = "The project slug")),
    request_body = StartExperimentBody,
    responses(
        (status = 201, description = "The running experiment", body = ExperimentEntry),
        (status = 400, description = "`invalid_request`: a role without tasks, a variable fold cannot apply, or a value the role's runtime does not take", body = ErrorEnvelope),
        (status = 401, description = "`human_name_required`", body = ErrorEnvelope),
        (status = 404, description = "`project_not_found`, or `account_not_found` when omp cannot list the models of the omp role's login", body = ErrorEnvelope),
        (status = 409, description = "`experiment_running` while another experiment of the role runs, `omp_model_not_listed` when omp lists no such model for an omp role's login, `omp_effort_not_listed` when that model does not list an arm's effort, or `invalid_config` when the omp role names no usable model", body = ErrorEnvelope),
        (status = 503, description = "`project_unavailable`", body = ErrorEnvelope),
        (status = 500, description = "Internal error", body = ErrorEnvelope),
    )
)]
pub async fn start_experiment(
    human: Human,
    project: Project,
    ApiJson(body): ApiJson<StartExperimentBody>,
) -> Result<(StatusCode, Json<ExperimentEntry>), ApiError> {
    let view = project
        .0
        .agents()
        .start_experiment(
            &human.actor(),
            StartExperiment {
                role: body.role.into(),
                variable: body.variable.into(),
                control: &body.control,
                treatment: &body.treatment,
                min_tasks: body.min_tasks,
            },
        )
        .await?;
    Ok((StatusCode::CREATED, Json(view.into())))
}

/// One experiment with each arm's numbers.
#[utoipa::path(
    get,
    path = "/api/v1/projects/{slug}/experiments/{id}",
    operation_id = "get_experiment",
    params(
        ("slug" = String, Path, description = "The project slug"),
        ("id" = String, Path, description = "The experiment id, such as X-3"),
    ),
    responses(
        (status = 200, description = "The experiment", body = ExperimentEntry),
        (status = 400, description = "`invalid_id`", body = ErrorEnvelope),
        (status = 401, description = "`human_name_required`", body = ErrorEnvelope),
        (status = 404, description = "`experiment_not_found` or `project_not_found`", body = ErrorEnvelope),
        (status = 503, description = "`project_unavailable`", body = ErrorEnvelope),
        (status = 500, description = "Internal error", body = ErrorEnvelope),
    )
)]
pub async fn get_experiment(
    human: Human,
    project: Project,
    Path((_slug, experiment)): Path<(String, String)>,
) -> Result<Json<ExperimentEntry>, ApiError> {
    let number: ExperimentId = id(&experiment)?;
    let view = project
        .0
        .agents()
        .experiment(&human.actor(), number)
        .await?;
    Ok(Json(view.into()))
}

/// Records the human's decision and ends the experiment. Adoption answers with the exact `[roles.<role>]` change to apply; fold never writes `.fold/config.toml`.
#[utoipa::path(
    post,
    path = "/api/v1/projects/{slug}/experiments/{id}/decision",
    operation_id = "decide_experiment",
    params(
        ("slug" = String, Path, description = "The project slug"),
        ("id" = String, Path, description = "The experiment id, such as X-3"),
    ),
    request_body = DecideExperimentBody,
    responses(
        (status = 200, description = "The decided experiment and, for adoption, the config change", body = DecidedExperiment),
        (status = 400, description = "`invalid_id`, or `invalid_request` without a reason", body = ErrorEnvelope),
        (status = 401, description = "`human_name_required`", body = ErrorEnvelope),
        (status = 404, description = "`experiment_not_found` or `project_not_found`", body = ErrorEnvelope),
        (status = 409, description = "`experiment_decided`", body = ErrorEnvelope),
        (status = 503, description = "`project_unavailable`", body = ErrorEnvelope),
        (status = 500, description = "Internal error", body = ErrorEnvelope),
    )
)]
pub async fn decide_experiment(
    human: Human,
    project: Project,
    Path((_slug, experiment)): Path<(String, String)>,
    ApiJson(body): ApiJson<DecideExperimentBody>,
) -> Result<Json<DecidedExperiment>, ApiError> {
    let number: ExperimentId = id(&experiment)?;
    let decided = project
        .0
        .agents()
        .decide_experiment(&human.actor(), number, body.decision.into(), &body.reason)
        .await?;
    Ok(Json(DecidedExperiment {
        experiment: decided.view.into(),
        config_diff: decided.diff,
    }))
}
