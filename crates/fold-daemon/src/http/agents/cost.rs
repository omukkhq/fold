use axum::Json;
use axum::extract::{Path, State};
use fold_core::context_size::{RoleContext, Spread};
use fold_core::cost::{
    Amount, Attribution, CostPart, FixClass, GoalCostReport, HelperBreakdown, HelperModel,
    HelperStatus, ReviewKind, ReviewSplit, ReworkCause, ReworkReport, ReworkSplit, TaskCostReport,
    Tokens, TurnGroup, TurnPhase,
};
use fold_core::{GoalId, TaskId, Timestamp};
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
use crate::services::projects::usage::{self, HostUsage};

pub fn routes() -> OpenApiRouter<AppState> {
    OpenApiRouter::new()
        .routes(routes!(project_cost))
        .routes(routes!(task_cost))
        .routes(routes!(goal_cost))
        .routes(routes!(connection_usage))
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

/// Whether a helper's usage is known for the turns: `not_applicable` when the runtime or the launch rules the helper out, `unavailable` when no turn reported it.
#[derive(Debug, Clone, Copy, Serialize, ToSchema)]
#[serde(rename_all = "snake_case")]
pub enum HelperState {
    Measured,
    Unavailable,
    NotApplicable,
}

/// One model's share of a helper's calls.
#[derive(Debug, Serialize, ToSchema)]
pub struct HelperModelUsage {
    /// Null when the runtime did not name the model.
    #[schema(required = true, example = "claude-opus-5-5")]
    pub model: Option<String>,
    pub calls: u64,
    /// Null when the calls were seen without their tokens.
    #[schema(required = true)]
    pub tokens: Option<TokenCounts>,
}

/// A helper's part of the turns: a subset of the turn usage, not extra tokens or a separate charge.
#[derive(Debug, Serialize, ToSchema)]
pub struct HelperReport {
    pub status: HelperState,
    /// Turns with an attributable report, including measured zero.
    pub reports: u64,
    /// Advisor consultations or subagent requests in the reported turns.
    pub calls: u64,
    /// Null when a reported turn saw calls without their tokens, such as a subagent's.
    #[schema(required = true)]
    pub tokens: Option<TokenCounts>,
    /// The calls by model; null when a reported turn did not name its calls by model.
    #[schema(required = true)]
    pub models: Option<Vec<HelperModelUsage>>,
    /// The helper's own API-price equivalent, part of the turns' cost; null when it is not separable from the turns' other models.
    #[schema(required = true)]
    pub cost_micro_usd: Option<u64>,
}

impl HelperReport {
    fn new(status: HelperStatus, breakdown: HelperBreakdown) -> Self {
        let (state, reports) = match status {
            HelperStatus::Measured(reports) => (HelperState::Measured, Some(reports)),
            HelperStatus::Unavailable => (HelperState::Unavailable, None),
            HelperStatus::NotApplicable => (HelperState::NotApplicable, None),
        };
        let measured = reports.is_some();
        Self {
            status: state,
            reports: reports.map_or(0, |r| r.reports),
            calls: reports.map_or(0, |r| r.calls),
            tokens: reports.and_then(|r| r.tokens).map(TokenCounts::from),
            models: breakdown.models.filter(|_| measured).map(|models| {
                models
                    .into_iter()
                    .map(
                        |HelperModel {
                             model,
                             calls,
                             tokens,
                         }| HelperModelUsage {
                            model,
                            calls,
                            tokens: tokens.map(TokenCounts::from),
                        },
                    )
                    .collect()
            }),
            cost_micro_usd: breakdown.cost_micro_usd.filter(|_| measured),
        }
    }
}

#[derive(Debug, Clone, Copy, Serialize, ToSchema)]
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

impl From<TurnPhase> for CostPhase {
    fn from(phase: TurnPhase) -> Self {
        match phase {
            TurnPhase::Build => Self::Build,
            TurnPhase::Rework => Self::Rework,
            TurnPhase::Review => Self::Review,
            TurnPhase::Shared => Self::Shared,
            TurnPhase::Unknown => Self::Unknown,
        }
    }
}

/// Why a task worker reworked, read when its turn started.
#[derive(Debug, Clone, Copy, Serialize, ToSchema)]
#[serde(rename_all = "snake_case")]
pub enum ReworkCauseKind {
    /// The review asked for changes.
    Changes,
    /// The checks failed.
    Checks,
    Both,
}

impl From<ReworkCause> for ReworkCauseKind {
    fn from(cause: ReworkCause) -> Self {
        match cause {
            ReworkCause::Changes => Self::Changes,
            ReworkCause::Checks => Self::Checks,
            ReworkCause::Both => Self::Both,
        }
    }
}

/// The class of fix that stored rows prove: the checks failed, the version only moved a reviewed change onto a newer main, or the review asked for changes, whose class the reviewer would have to give.
#[derive(Debug, Clone, Copy, Serialize, ToSchema)]
#[serde(rename_all = "snake_case")]
pub enum FixClassKind {
    FailedCheck,
    IntegrationConflict,
    ReviewRequested,
}

impl From<FixClass> for FixClassKind {
    fn from(class: FixClass) -> Self {
        match class {
            FixClass::FailedCheck => Self::FailedCheck,
            FixClass::IntegrationConflict => Self::IntegrationConflict,
            FixClass::ReviewRequested => Self::ReviewRequested,
        }
    }
}

/// Which version a review reviewed: the first, a later one, or one that only resolved an integration conflict.
#[derive(Debug, Clone, Copy, Serialize, ToSchema)]
#[serde(rename_all = "snake_case")]
pub enum ReviewKindView {
    Initial,
    Revision,
    ConflictOnly,
}

impl From<ReviewKind> for ReviewKindView {
    fn from(kind: ReviewKind) -> Self {
        match kind {
            ReviewKind::Initial => Self::Initial,
            ReviewKind::Revision => Self::Revision,
            ReviewKind::ConflictOnly => Self::ConflictOnly,
        }
    }
}

/// One goal version's milestone and its cost.
#[derive(Debug, Serialize, ToSchema)]
pub struct OwnedCost {
    #[schema(example = "G-7")]
    pub goal: String,
    pub goal_version: u32,
    #[schema(example = "MS-2")]
    pub milestone: String,
    pub amount: CostAmount,
}

/// The total split by owner: `owned`, `shared` and `unattributed` add up to the total's cost, tokens and turns. Their worker counts overlap.
#[derive(Debug, Serialize, ToSchema)]
pub struct AttributionView {
    /// By goal, goal version and milestone, the owner recorded with each turn when it ended: its task's receipt, or for a task split off a published task, the receipt of the nearest published task above it.
    pub owned: Vec<OwnedCost>,
    /// Leads, the supervised main and batches: work for no single task, never split across the tasks it touched.
    pub shared: CostAmount,
    /// Task work without a recorded owner, such as turns recorded before owners were or tasks outside a goal.
    pub unattributed: CostAmount,
}

impl From<Attribution> for AttributionView {
    fn from(split: Attribution) -> Self {
        Self {
            owned: split
                .owned
                .into_iter()
                .map(|((goal, goal_version, milestone), amount)| OwnedCost {
                    goal: goal.to_string(),
                    goal_version,
                    milestone: milestone.to_string(),
                    amount: amount.into(),
                })
                .collect(),
            shared: split.shared.into(),
            unattributed: split.unattributed.into(),
        }
    }
}

/// Rework by its cause at turn start. `unknown` is rework recorded before causes were.
#[derive(Debug, Serialize, ToSchema)]
pub struct ReworkCauses {
    /// The review asked for changes.
    pub changes: CostAmount,
    /// The checks failed.
    pub checks: CostAmount,
    pub both: CostAmount,
    pub unknown: CostAmount,
}

impl From<ReworkSplit> for ReworkCauses {
    fn from(split: ReworkSplit) -> Self {
        Self {
            changes: split.changes.into(),
            checks: split.checks.into(),
            both: split.both.into(),
            unknown: split.unknown.into(),
        }
    }
}

/// Reviews by the version they reviewed: the first, a later one, or one that only resolved an integration conflict. `unknown` is a review without a recorded version.
#[derive(Debug, Serialize, ToSchema)]
pub struct ReviewKinds {
    pub initial: CostAmount,
    pub revision: CostAmount,
    pub conflict_only: CostAmount,
    pub unknown: CostAmount,
}

impl From<ReviewSplit> for ReviewKinds {
    fn from(split: ReviewSplit) -> Self {
        Self {
            initial: split.initial.into(),
            revision: split.revision.into(),
            conflict_only: split.conflict_only.into(),
            unknown: split.unknown.into(),
        }
    }
}

/// One task's build, rework and review. Build turns come before the task has a version, so they belong to the task.
#[derive(Debug, Serialize, ToSchema)]
pub struct TaskRework {
    #[schema(example = "T-12")]
    pub task: String,
    pub title: String,
    pub build: CostAmount,
    pub rework: ReworkCauses,
    pub review: ReviewKinds,
    /// The task's proposals that the turns reworked or reviewed, in number order.
    pub proposals: Vec<String>,
    /// Versions of those proposals that a reviewer made with a fix: a count of versions, not a cost.
    pub reviewer_fix_versions: u64,
}

/// Task work by phase. `build` equals the build phase, `rework` the rework phase and `review` the review phase.
#[derive(Debug, Serialize, ToSchema)]
pub struct ReworkView {
    pub build: CostAmount,
    pub rework: ReworkCauses,
    pub review: ReviewKinds,
    pub reviewer_fix_versions: u64,
    /// The most rework first.
    pub tasks: Vec<TaskRework>,
}

impl From<ReworkReport> for ReworkView {
    fn from(report: ReworkReport) -> Self {
        Self {
            build: report.build.into(),
            rework: report.rework.into(),
            review: report.review.into(),
            reviewer_fix_versions: report.reviewer_fix_versions,
            tasks: report
                .tasks
                .into_iter()
                .map(|row| TaskRework {
                    task: row.task.to_string(),
                    title: row.title,
                    build: row.build.into(),
                    rework: row.rework.into(),
                    review: row.review.into(),
                    proposals: row.proposals.iter().map(ToString::to_string).collect(),
                    reviewer_fix_versions: row.reviewer_fix_versions,
                })
                .collect(),
        }
    }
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
    /// The host account the launch ran on, `default` for the runtime's own login: the login that ran the turns, never the project's current selection. Null without a recorded binding.
    #[schema(required = true, example = "work-a")]
    pub account: Option<String>,
    /// UTC milliseconds when the host added `account`, which tells a removed account from a later one of the same name; null for `default` and without a recorded binding.
    #[schema(required = true, value_type = Option<i64>)]
    pub account_added_at: Option<Timestamp>,
    /// The provider of the login part that ran the turns: `anthropic` for Claude Code, the model's provider for omp. Null without a recorded binding or an omp model.
    #[schema(required = true, example = "anthropic")]
    pub provider: Option<String>,
    /// The worker's model at the end of the turn, as the runtime reported it.
    #[schema(required = true)]
    pub model: Option<String>,
    /// The model the launch of the turns asked for, which the runtime can resolve to another name, such as an alias; null without a recorded launch or for a launch that named none.
    #[schema(required = true)]
    pub launch_model: Option<String>,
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
    /// Set only for `rework`; null for rework recorded before causes were.
    #[schema(required = true)]
    pub rework_cause: Option<ReworkCauseKind>,
    /// Set only for `review` with a recorded version of its own proposal.
    #[schema(required = true)]
    pub review_kind: Option<ReviewKindView>,
    /// The fix class of a `rework` with a recorded cause, or of a `review` of a `conflict_only` version; absent otherwise.
    #[serde(skip_serializing_if = "Option::is_none")]
    #[schema(required = false, nullable = false)]
    pub fix_class: Option<FixClassKind>,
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
    /// The requests the worker's own model made in the turns of `call_reports`; null when no turn reported them. Advisor and subagent requests are counted in `advisor` and `subagent`.
    #[schema(required = true)]
    pub model_calls: Option<u64>,
    /// Turns out of `turns` that reported their model calls: an interrupted, failed or synthetic Claude Code turn and a turn recorded before fold counted them report none. An omp turn reports the responses of the model that it saw, a failed one too.
    pub call_reports: u64,
    /// The advisor's calls that stored turns recorded. fold gives no worker an advisor, so a new turn records none and a turn of a launch that turned the advisor tool off reads as `not_applicable`.
    pub advisor: HelperReport,
    /// Native subagents: their requests by model, never their tokens.
    pub subagent: HelperReport,
}

impl From<TurnGroup> for TurnMeasurement {
    fn from(group: TurnGroup) -> Self {
        let coverage = group.coverage;
        let helpers = group.helpers.clone();
        let review_kind = group.review_kind();
        let fix_class = group.fix_class();
        let proposal = group
            .proposal
            .or_else(|| coverage.revision.map(|(proposal, _)| proposal));
        let provider = coverage
            .runtime
            .filter(|_| group.login.is_some())
            .and_then(|runtime| runtime.provider_of(group.model.as_deref()))
            .map(str::to_owned);
        let login = group.login.clone();
        Self {
            worker: group.agent.to_string(),
            role: group.role.into(),
            area: group.report_area().map(ToString::to_string),
            part: group.part().into(),
            runtime: coverage.runtime.map(WorkerRuntime::from),
            account: login.as_ref().map(|login| login.account.to_string()),
            account_added_at: login.and_then(|login| login.added_at),
            provider,
            model: group.model,
            launch_model: group.launch_model,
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
            phase: coverage.phase.into(),
            rework_cause: coverage.rework_cause.map(ReworkCauseKind::from),
            review_kind: review_kind.map(ReviewKindView::from),
            fix_class: fix_class.map(FixClassKind::from),
            turns: group.turns,
            interrupted: coverage.interrupted,
            cost_micro_usd: (coverage.cost_reports > 0).then_some(group.cost_micro_usd),
            cost_reports: coverage.cost_reports,
            tokens: group.tokens.into(),
            token_reports: coverage.token_reports,
            model_calls: (coverage.call_reports > 0).then_some(coverage.model_calls),
            call_reports: coverage.call_reports,
            advisor: HelperReport::new(coverage.advisor, helpers.advisor),
            subagent: HelperReport::new(coverage.subagent, helpers.subagent),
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
    pub attribution: AttributionView,
    pub rework: ReworkView,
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
    /// Each role with a turn in the range, in role order: the context of its turns' requests and its cache writes by lifetime.
    pub context: Vec<RoleContextView>,
}

/// The median, the 90th percentile and the largest of some context sizes in tokens, each one of the sizes by the nearest rank.
#[derive(Debug, Serialize, ToSchema)]
pub struct ContextSpread {
    pub median: u64,
    pub p90: u64,
    pub max: u64,
}

impl From<Spread> for ContextSpread {
    fn from(spread: Spread) -> Self {
        Self {
            median: spread.median,
            p90: spread.p90,
            max: spread.max,
        }
    }
}

/// One role's context over its turns in the range. A request's context is its input, cache read and cache write tokens.
#[derive(Debug, Serialize, ToSchema)]
pub struct RoleContextView {
    pub role: WorkerRole,
    pub turns: u64,
    /// The turns that reported their requests; a turn of omp, or one recorded before fold measured context, did not.
    pub context_reports: u64,
    /// The spread of each reporting turn's first request; null when no turn reported one.
    #[schema(required = true)]
    pub first: Option<ContextSpread>,
    /// The spread of each reporting turn's largest request; null when no turn reported one.
    #[schema(required = true)]
    pub peak: Option<ContextSpread>,
    /// The turns whose cache writes came split by lifetime.
    pub cache_reports: u64,
    /// The cache writes with a 5-minute lifetime of the turns in `cache_reports`.
    pub cache_write_5m: u64,
    /// The cache writes with a 1-hour lifetime of the turns in `cache_reports`.
    pub cache_write_1h: u64,
}

impl From<RoleContext> for RoleContextView {
    fn from(context: RoleContext) -> Self {
        Self {
            role: context.role.into(),
            turns: context.turns,
            context_reports: context.context_reports,
            first: context.first.map(Into::into),
            peak: context.peak.map(Into::into),
            cache_reports: context.cache_reports,
            cache_write_5m: context.cache_writes.five_minutes,
            cache_write_1h: context.cache_writes.one_hour,
        }
    }
}

impl From<ProjectCost> for ProjectCostView {
    fn from(cost: ProjectCost) -> Self {
        let ProjectCost {
            since,
            report,
            attribution,
            rework,
            measurements,
            slots,
            slot_millis,
            context,
        } = cost;
        let name = |area: Option<fold_core::AreaName>| area.map(|area| area.to_string());
        Self {
            since,
            total: report.total.into(),
            measurements: measurements
                .into_iter()
                .map(TurnMeasurement::from)
                .collect(),
            attribution: attribution.into(),
            rework: rework.into(),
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
            context: context.into_iter().map(Into::into).collect(),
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

/// One goal version's milestone in one phase.
#[derive(Debug, Serialize, ToSchema)]
pub struct GoalPhaseCost {
    pub goal_version: u32,
    #[schema(example = "MS-2")]
    pub milestone: String,
    pub phase: CostPhase,
    pub amount: CostAmount,
}

/// A task of the goal whose turns have no recorded owner.
#[derive(Debug, Serialize, ToSchema)]
pub struct UnattributedTaskCost {
    #[schema(example = "T-12")]
    pub task: String,
    pub title: String,
    pub amount: CostAmount,
}

/// Reported equivalents for the work on one goal in all time: the turns whose recorded owner is the goal, and the turns of its tasks that have no recorded owner. Shared work is in no goal.
#[derive(Debug, Serialize, ToSchema)]
pub struct GoalCostView {
    #[schema(example = "G-7")]
    pub goal: String,
    /// `owned` and `unattributed` added up.
    pub total: CostAmount,
    pub owned_total: CostAmount,
    /// By goal version, milestone and phase.
    pub owned: Vec<GoalPhaseCost>,
    pub unattributed_total: CostAmount,
    /// The most expensive first.
    pub unattributed: Vec<UnattributedTaskCost>,
    /// The goal's task work by phase, with rework by cause; its rework cost against `total` is the rework share.
    pub rework: ReworkView,
    /// The same turns by worker and assignment, with report coverage.
    pub measurements: Vec<TurnMeasurement>,
    /// UTC milliseconds of the end of the goal's earliest turn; null without a turn.
    #[schema(value_type = Option<i64>, required = true)]
    pub first_turn_at: Option<Timestamp>,
    /// UTC milliseconds of the end of the goal's latest turn; null without a turn.
    #[schema(value_type = Option<i64>, required = true)]
    pub last_turn_at: Option<Timestamp>,
}

fn goal_cost_view(goal: GoalId, report: GoalCostReport, groups: Vec<TurnGroup>) -> GoalCostView {
    GoalCostView {
        goal: goal.to_string(),
        total: report.total.into(),
        owned_total: report.owned_total.into(),
        owned: report
            .owned
            .into_iter()
            .map(|((goal_version, milestone, phase), amount)| GoalPhaseCost {
                goal_version,
                milestone: milestone.to_string(),
                phase: phase.into(),
                amount: amount.into(),
            })
            .collect(),
        unattributed_total: report.unattributed_total.into(),
        unattributed: report
            .unattributed
            .into_iter()
            .map(|(task, title, amount)| UnattributedTaskCost {
                task: task.to_string(),
                title,
                amount: amount.into(),
            })
            .collect(),
        rework: report.rework.into(),
        measurements: groups.into_iter().map(TurnMeasurement::from).collect(),
        first_turn_at: report.first_turn_at,
        last_turn_at: report.last_turn_at,
    }
}

/// What the work on one goal cost, by goal version, milestone and phase, with the goal's task work that has no recorded owner.
#[utoipa::path(
    get,
    path = "/api/v1/projects/{slug}/goals/{goal}/cost",
    operation_id = "goal_cost",
    params(
        ("slug" = String, Path, description = "The project slug"),
        ("goal" = String, Path, description = "The goal id, such as G-7"),
    ),
    responses(
        (status = 200, description = "The goal's cost", body = GoalCostView),
        (status = 400, description = "`invalid_id`", body = ErrorEnvelope),
        (status = 404, description = "`not_found`: no such goal; `project_not_found`", body = ErrorEnvelope),
        (status = 503, description = "`project_unavailable`", body = ErrorEnvelope),
        (status = 500, description = "Internal error", body = ErrorEnvelope),
    )
)]
pub async fn goal_cost(
    project: Project,
    Path((_slug, goal)): Path<(String, String)>,
) -> Result<Json<GoalCostView>, ApiError> {
    let goal: GoalId = id(&goal)?;
    let (report, groups) = project.0.agents().goal_cost(goal).await?;
    Ok(Json(goal_cost_view(goal, report, groups)))
}

/// One project's turns on a connection.
#[derive(Debug, Serialize, ToSchema)]
pub struct ProjectConnectionUsage {
    #[schema(example = "web")]
    pub slug: String,
    pub name: String,
    /// Known equivalent in millionths of a US dollar, not an invoice.
    pub cost_micro_usd: u64,
    /// False when the project's turns on the connection reported no cost: `cost_micro_usd` is then unknown, not zero.
    pub cost_reported: bool,
    pub tokens: TokenCounts,
    pub turns: u64,
    pub workers: u64,
}

/// What one login part of a host account ran: the account, its runtime and the model's provider, with the total across the projects and each project's share.
#[derive(Debug, Serialize, ToSchema)]
pub struct ConnectionUsageEntry {
    /// The host account, `default` for the runtime's own login.
    #[schema(example = "work-a")]
    pub account: String,
    /// UTC milliseconds when the host added the account; an account removed and added again under the same name is another connection. Null for `default`.
    #[schema(required = true, value_type = Option<i64>)]
    pub account_added_at: Option<Timestamp>,
    pub runtime: WorkerRuntime,
    /// `anthropic` for Claude Code, the model's provider for omp; null for an omp model without one.
    #[schema(required = true, example = "anthropic")]
    pub provider: Option<String>,
    /// The total of `projects`; it counts only the shares whose `cost_reported` is true.
    pub cost_micro_usd: u64,
    /// False when no project's share of the connection reported a cost: `cost_micro_usd` is then unknown, not zero.
    pub cost_reported: bool,
    pub tokens: TokenCounts,
    pub turns: u64,
    pub workers: u64,
    /// The most expensive first.
    pub projects: Vec<ProjectConnectionUsage>,
}

/// The usage of each connection across the projects of this daemon.
#[derive(Debug, Serialize, ToSchema)]
pub struct ConnectionUsageList {
    /// The `since` of the request; null for all time.
    #[schema(value_type = Option<i64>, required = true)]
    pub since: Option<Timestamp>,
    /// The most expensive first.
    pub connections: Vec<ConnectionUsageEntry>,
    /// Projects in fold whose turns are not counted, because the daemon has them not open or could not read them, by slug.
    pub not_counted: Vec<String>,
}

fn connection_list(since: Option<Timestamp>, host: HostUsage) -> ConnectionUsageList {
    ConnectionUsageList {
        since,
        connections: host
            .connections
            .into_iter()
            .map(|entry| ConnectionUsageEntry {
                account: entry.part.login.account.to_string(),
                account_added_at: entry.part.login.added_at,
                runtime: entry.part.runtime.into(),
                provider: entry.part.provider,
                cost_micro_usd: entry.total.cost_micro_usd,
                cost_reported: entry.cost_reported,
                tokens: entry.total.tokens.into(),
                turns: entry.total.turns,
                workers: entry.total.workers,
                projects: entry
                    .projects
                    .into_iter()
                    .map(|share| ProjectConnectionUsage {
                        slug: share.slug,
                        name: share.name,
                        cost_micro_usd: share.amount.cost_micro_usd,
                        cost_reported: share.cost_reported,
                        tokens: share.amount.tokens.into(),
                        turns: share.amount.turns,
                        workers: share.amount.workers,
                    })
                    .collect(),
            })
            .collect(),
        not_counted: host.not_counted,
    }
}

/// The turns of each connection, a host account's login of one runtime and provider, across the projects of this daemon, with each project's share. A turn counts for the login its launch ran on, never for a project's current selection. A shared project's socket does not serve it, so a person sees only the projects the daemon serves them.
#[utoipa::path(
    get,
    path = "/api/v1/connections/usage",
    operation_id = "connection_usage",
    params(CostQuery),
    responses(
        (status = 200, description = "The usage of each connection", body = ConnectionUsageList),
        (status = 400, description = "`invalid_request`: `since` is not a time", body = ErrorEnvelope),
        (status = 500, description = "Internal error", body = ErrorEnvelope),
    )
)]
pub async fn connection_usage(
    State(state): State<AppState>,
    ApiQuery(query): ApiQuery<CostQuery>,
) -> Result<Json<ConnectionUsageList>, ApiError> {
    let since = query.since.map(time_param).transpose()?;
    let host = usage::connection_usage(&state, since).await?;
    Ok(Json(connection_list(since, host)))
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
            launch_model: None,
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
            helpers: fold_core::cost::GroupHelpers::default(),
            login: None,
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

    #[test]
    fn model_calls_are_unknown_until_a_turn_reports_them() {
        let row = TurnMeasurement::from(reviewer_group(3));
        assert_eq!((row.model_calls, row.call_reports), (None, 0));
        let mut group = reviewer_group(3);
        group.coverage.call_reports = 1;
        group.coverage.model_calls = 4;
        let row = TurnMeasurement::from(group);
        assert_eq!((row.model_calls, row.call_reports), (Some(4), 1));
    }

    #[test]
    fn a_helper_report_keeps_unknown_apart_from_zero_and_from_not_applicable() {
        use fold_core::cost::{HelperBreakdown, HelperModel, HelperReports, HelperStatus};

        use super::{HelperReport, HelperState};
        let breakdown = HelperBreakdown {
            models: Some(vec![HelperModel {
                model: Some("claude-opus-5-5".to_owned()),
                calls: 1,
                tokens: None,
            }]),
            cost_micro_usd: Some(100),
        };
        let measured = HelperReport::new(
            HelperStatus::Measured(HelperReports {
                reports: 2,
                calls: 1,
                tokens: None,
            }),
            breakdown.clone(),
        );
        assert!(matches!(measured.status, HelperState::Measured));
        assert!(
            measured.tokens.is_none(),
            "tokens seen without counts stay unknown"
        );
        assert_eq!(measured.cost_micro_usd, Some(100));
        assert_eq!(measured.models.as_ref().map(Vec::len), Some(1));
        for (status, state) in [
            (HelperStatus::Unavailable, "unavailable"),
            (HelperStatus::NotApplicable, "not_applicable"),
        ] {
            let report =
                serde_json::to_value(HelperReport::new(status, breakdown.clone())).unwrap();
            assert_eq!(report["status"], state);
            assert_eq!(report["reports"], 0);
            assert!(report["models"].is_null());
            assert!(
                report["cost_micro_usd"].is_null(),
                "no measurement is never $0"
            );
        }
    }
}
