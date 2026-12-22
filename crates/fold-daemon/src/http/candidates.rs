use axum::Json;
use axum::extract::{Path, State};
use fold_core::tasks::PlanRef;
use fold_core::tasks::amendments::{CandidateKind, Escalation, Exposure, Failure, Operation};
use fold_core::tasks::goals::Object;
use fold_core::{
    FoldError, GoalId, MessageId, MilestoneId, RequestId, RevisionId, TaskId, Timestamp, codes,
};
use fold_store::tasks::candidates::{MilestoneScope, PlanCandidate, PlanDecision};
use fold_store::tasks::goals::{HistoryKind, HistoryRow};
use serde::{Deserialize, Serialize};
use utoipa::{IntoParams, ToSchema};
use utoipa_axum::router::OpenApiRouter;
use utoipa_axum::routes;

use super::Project;
use super::actor::Human;
use super::error::{ApiError, ApiJson, ApiQuery, ErrorEnvelope};
use super::tasks::id;
use crate::daemon::AppState;
use crate::services::tasks::{FrozenTask, route_of};

pub(super) fn routes() -> OpenApiRouter<AppState> {
    OpenApiRouter::new()
        .routes(routes!(list_plan_candidates))
        .routes(routes!(get_plan_candidate))
        .routes(routes!(decide_plan))
        .routes(routes!(list_milestone_plans))
        .routes(routes!(list_milestone_replans))
        .routes(routes!(get_milestone_replan))
        .routes(routes!(get_goal_history))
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
    /// Main published the revision under the delegation a person granted for the goal version; no person decided this exact revision.
    Delegated,
}

#[derive(Debug, Deserialize, Serialize, ToSchema)]
pub struct PlanDecisionView {
    pub action: PlanDecisionAction,
    pub actor: String,
    /// UTC milliseconds.
    #[schema(value_type = i64)]
    pub at: Timestamp,
    /// The reason of a return, the user's words of terminal consent, or why a delegated revision fits the granted terms.
    #[schema(required = true)]
    pub reason: Option<String>,
    /// The original publication receipt; empty for a return.
    pub tasks: Vec<PublishedPlanTask>,
    /// The digest of the granted terms a delegated decision published under; null for every other action.
    #[schema(required = true)]
    pub delegation_digest: Option<String>,
}

/// What a milestone revision does.
#[derive(Clone, Copy, Debug, Deserialize, Serialize, ToSchema, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum PlanKindView {
    /// It creates new tasks.
    Plan,
    /// It changes published work of the milestone through named operations.
    Amendment,
    /// It makes existing tasks the milestone's own and creates none.
    Adoption,
}

impl From<CandidateKind> for PlanKindView {
    fn from(kind: CandidateKind) -> Self {
        match kind {
            CandidateKind::Plan => Self::Plan,
            CandidateKind::Amendment => Self::Amendment,
            CandidateKind::Adoption => Self::Adoption,
        }
    }
}

/// How a revision reaches the board.
#[derive(Clone, Copy, Debug, Deserialize, Serialize, ToSchema, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum PlanRouteView {
    /// Main published it under the granted delegation.
    Delegated,
    /// A person decides it, or decided it.
    Human,
    /// Personal main published it with the user's words.
    Terminal,
}

impl PlanRouteView {
    fn of(decision: Option<&PlanDecision>) -> Self {
        match decision.and_then(|d| route_of(&d.action)) {
            Some("delegated") => Self::Delegated,
            Some("terminal") => Self::Terminal,
            _ => Self::Human,
        }
    }
}

/// One named change of an amendment or adoption. New tasks are named by their key in the frozen command.
#[derive(Debug, Deserialize, Serialize, ToSchema, PartialEq, Eq)]
#[serde(tag = "op", rename_all = "snake_case")]
pub enum PlanOperationView {
    /// The source gets the new tasks as linked children and completes once they are done.
    Split {
        #[schema(value_type = String, example = "T-4")]
        task: TaskId,
        /// The keys of the new children.
        into: Vec<String>,
    },
    /// `task` needs `after`.
    Order {
        #[schema(value_type = String, example = "T-5")]
        task: TaskId,
        #[schema(value_type = String, example = "T-4")]
        after: TaskId,
    },
    AddPrerequisite {
        #[schema(value_type = String, example = "T-5")]
        task: TaskId,
        /// An existing task such as T-3, or the key of a new task.
        needs: String,
    },
    /// A corrective task for the latest failure of a criterion or of a feature's flow test.
    Retry {
        /// The key of the corrective task.
        task: String,
        #[schema(required = true)]
        criterion: Option<String>,
        /// The number of the failed evidence of `criterion`.
        #[schema(required = true)]
        evidence: Option<u32>,
        /// The feature parent whose newest flow test failed.
        #[schema(value_type = Option<String>, required = true, example = "T-2")]
        feature: Option<TaskId>,
    },
    Adopt {
        #[schema(value_type = String, example = "T-9")]
        task: TaskId,
    },
}

impl From<&Operation> for PlanOperationView {
    fn from(operation: &Operation) -> Self {
        match operation {
            Operation::Split { task, into } => Self::Split {
                task: *task,
                into: into.clone(),
            },
            Operation::Order { task, after } => Self::Order {
                task: *task,
                after: *after,
            },
            Operation::AddPrerequisite { task, needs } => Self::AddPrerequisite {
                task: *task,
                needs: match needs {
                    PlanRef::Existing(id) => id.to_string(),
                    PlanRef::Key(key) => key.clone(),
                },
            },
            Operation::Retry { failure, task } => {
                let (criterion, evidence, feature) = match failure {
                    Failure::Criterion { key, evidence } => {
                        (Some(key.clone()), Some(*evidence), None)
                    }
                    Failure::Flow { feature } => (None, None, Some(*feature)),
                };
                Self::Retry {
                    task: task.clone(),
                    criterion,
                    evidence,
                    feature,
                }
            }
            Operation::Adopt { task } => Self::Adopt { task: *task },
        }
    }
}

/// One way a staged revision goes beyond the goal version's granted delegation, read when the plan is read.
#[derive(Debug, Deserialize, Serialize, ToSchema)]
pub struct EscalationView {
    #[schema(value_type = String, example = "area_not_permitted")]
    pub reason: String,
    /// The 1-based position of the operation at fault; null for the change as a whole or a new task.
    #[schema(required = true)]
    pub operation: Option<u32>,
    /// The key of the new task at fault; null for the change as a whole or an operation.
    #[schema(required = true)]
    pub task: Option<String>,
}

impl From<&Escalation> for EscalationView {
    fn from(escalation: &Escalation) -> Self {
        Self {
            reason: escalation.reason.as_str().to_owned(),
            operation: escalation
                .operation
                .and_then(|position| u32::try_from(position).ok()),
            task: escalation.task.clone(),
        }
    }
}

impl TryFrom<PlanDecision> for PlanDecisionView {
    type Error = FoldError;

    fn try_from(decision: PlanDecision) -> Result<Self, Self::Error> {
        let action = match decision.action.as_str() {
            "approve_and_publish" => PlanDecisionAction::ApproveAndPublish,
            "request_changes" => PlanDecisionAction::RequestChanges,
            "terminal_consent" => PlanDecisionAction::TerminalConsent,
            "delegated" => PlanDecisionAction::Delegated,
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
            delegation_digest: decision.delegation_digest,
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
    pub kind: PlanKindView,
    /// Why the revision changes the milestone's work; required for an amendment and an adoption.
    #[schema(required = true)]
    pub reason: Option<String>,
    /// The keys of the goal version's criteria the revision serves.
    pub criteria: Vec<String>,
    /// The named changes in the order the author gave them; empty for a plan.
    pub operations: Vec<PlanOperationView>,
    /// How the revision reached or reaches the board: an undecided or returned revision is a person's.
    pub route: PlanRouteView,
    /// What the revision brings in beyond the project's own work.
    pub exposure: ExposureView,
    /// The undecided latest version of milestone work goes beyond its goal version's granted delegation, so a person decides it; the full view's `escalations` say how. False for every other version.
    #[serde(default)]
    pub beyond_delegation: bool,
}

/// The providers, payers, spending and external resources a revision brings in. A provider is declared, or named by a task's model in the omp form provider/id. A delegation never covers one its terms do not list.
#[derive(Debug, Default, Deserialize, Serialize, ToSchema, PartialEq, Eq)]
pub struct ExposureView {
    pub providers: Vec<String>,
    pub payers: Vec<String>,
    /// In micro-dollars.
    #[schema(required = true)]
    pub spend_micro_usd: Option<u64>,
    pub external_resources: Vec<String>,
}

impl From<&Exposure> for ExposureView {
    fn from(exposure: &Exposure) -> Self {
        Self {
            providers: exposure.providers.iter().cloned().collect(),
            payers: exposure.payers.iter().cloned().collect(),
            spend_micro_usd: exposure.spend_micro_usd,
            external_resources: exposure.external_resources.iter().cloned().collect(),
        }
    }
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
            route: PlanRouteView::of(candidate.decision.as_ref()),
            kind: candidate.kind.into(),
            reason: candidate.reason,
            criteria: candidate.criteria,
            operations: candidate.operations.iter().map(Into::into).collect(),
            exposure: (&candidate.exposure).into(),
            decision: candidate.decision.map(TryInto::try_into).transpose()?,
            beyond_delegation: false,
        })
    }
}

fn summaries(plans: Vec<PlanCandidate>) -> Result<Vec<PlanCandidateSummary>, FoldError> {
    plans
        .into_iter()
        .map(PlanCandidateSummary::try_from)
        .collect()
}

/// Marks the summaries of `plans` that go beyond their goal version's granted delegation.
pub(crate) async fn marked_summaries(
    tasks: &crate::services::tasks::TaskService,
    plans: Vec<PlanCandidate>,
) -> Result<Vec<PlanCandidateSummary>, crate::services::tasks::TaskError> {
    let beyond = tasks.beyond_delegation(&plans).await?;
    let mut summaries = summaries(plans).map_err(crate::services::tasks::TaskError::Fold)?;
    for summary in &mut summaries {
        summary.beyond_delegation = beyond.contains(&(summary.name.clone(), summary.version));
    }
    Ok(summaries)
}

#[derive(Debug, Deserialize, Serialize, ToSchema)]
pub struct PlanCandidatePage {
    pub plans: Vec<PlanCandidateSummary>,
    /// Pass as after with the same project and filter. Null on the last page.
    #[schema(required = true)]
    pub next: Option<String>,
}

#[derive(Debug, Deserialize, Serialize, ToSchema)]
pub struct PlanCandidateView {
    pub summary: PlanCandidateSummary,
    /// Frozen tasks in plan order, not the current contents of a mutable draft.
    pub tasks: Vec<FrozenTask>,
    /// For the undecided latest version of milestone work: each way it goes beyond the goal version's granted delegation, so a person decides it. Empty when the version has no granted delegation.
    pub escalations: Vec<EscalationView>,
}

impl TryFrom<PlanCandidate> for PlanCandidateView {
    type Error = FoldError;

    fn try_from(candidate: PlanCandidate) -> Result<Self, Self::Error> {
        let tasks = serde_json::from_str(&candidate.command)
            .map_err(|_| FoldError::new(codes::INTERNAL_ERROR, "cannot read the frozen plan"))?;
        Ok(Self {
            summary: candidate.try_into()?,
            tasks,
            escalations: Vec::new(),
        })
    }
}

impl PlanCandidateView {
    /// The view with the escalations the service read for it.
    pub fn with_escalations(
        candidate: PlanCandidate,
        escalations: &[Escalation],
    ) -> Result<Self, FoldError> {
        let mut view = Self::try_from(candidate)?;
        view.escalations = escalations.iter().map(Into::into).collect();
        view.summary.beyond_delegation = !view.escalations.is_empty();
        Ok(view)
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
    let (plans, next) = project
        .tasks
        .plan_candidates(
            params.pending_only.unwrap_or(false),
            params.after.as_deref(),
            params.limit,
        )
        .await?;
    Ok(Json(PlanCandidatePage {
        plans: marked_summaries(&project.tasks, plans).await?,
        next,
    }))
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
    let escalations = project.tasks.plan_escalations(&plan).await?;
    Ok(Json(PlanCandidateView::with_escalations(
        plan,
        &escalations,
    )?))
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
        (status = 409, description = "`plan_version_stale`, `plan_decision_conflict`, `milestone_blocked`, `dependency_cycle`, `dependency_exists`, `goal_not_approved`, `goal_evidence_stale`, `task_closed`, `amendment_target_started` or `adoption_conflict`: a task of an adoption belongs to a milestone now", body = ErrorEnvelope),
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
        plans: marked_summaries(&project.tasks, plans).await?,
    }))
}

/// One published revision of a milestone: the change that made it, who decided it and how it reached the board.
#[derive(Debug, Deserialize, Serialize, ToSchema)]
pub struct ReplanView {
    /// The milestone's revision this publication made, from 1.
    pub revision: u32,
    /// The change with its kind, reason, operations, route and decision.
    pub plan: PlanCandidateSummary,
}

impl TryFrom<PlanCandidate> for ReplanView {
    type Error = FoldError;

    fn try_from(candidate: PlanCandidate) -> Result<Self, Self::Error> {
        let revision = candidate
            .scope
            .map(|scope| scope.expected_plan_revision + 1)
            .ok_or_else(|| FoldError::new(codes::INTERNAL_ERROR, "a revision without scope"))?;
        Ok(Self {
            revision,
            plan: candidate.try_into()?,
        })
    }
}

#[derive(Debug, Deserialize, Serialize, ToSchema)]
pub struct MilestoneReplansView {
    #[schema(value_type = String, example = "MS-2")]
    pub milestone: MilestoneId,
    /// The current published revision; zero until the first publication.
    pub revision: u32,
    /// Every published revision in order.
    pub replans: Vec<ReplanView>,
}

impl MilestoneReplansView {
    pub fn new(
        milestone: MilestoneId,
        revision: u32,
        revisions: Vec<PlanCandidate>,
    ) -> Result<Self, FoldError> {
        Ok(Self {
            milestone,
            revision,
            replans: revisions
                .into_iter()
                .map(ReplanView::try_from)
                .collect::<Result<_, _>>()?,
        })
    }
}

/// The published revisions of a milestone in order, each with its kind, route, reason, operations and decider.
#[utoipa::path(
    get,
    path = "/api/v1/projects/{slug}/milestones/{id}/replans",
    operation_id = "list_milestone_replans",
    params(
        ("slug" = String, Path, description = "The project slug"),
        ("id" = String, Path, description = "The milestone id, such as MS-1"),
    ),
    responses(
        (status = 200, description = "The milestone's published revisions", body = MilestoneReplansView),
        (status = 400, description = "`invalid_id`", body = ErrorEnvelope),
        (status = 404, description = "`not_found`: no such milestone; `project_not_found`", body = ErrorEnvelope),
        (status = 503, description = "`project_unavailable`", body = ErrorEnvelope),
        (status = 500, description = "Internal error", body = ErrorEnvelope),
    )
)]
async fn list_milestone_replans(
    Project(project): Project,
    Path((_slug, milestone)): Path<(String, String)>,
) -> Result<Json<MilestoneReplansView>, ApiError> {
    let milestone = id(&milestone)?;
    let (revision, revisions) = project.tasks.milestone_replans(milestone).await?;
    Ok(Json(MilestoneReplansView::new(
        milestone, revision, revisions,
    )?))
}

/// One published revision of a milestone.
#[utoipa::path(
    get,
    path = "/api/v1/projects/{slug}/milestones/{id}/replans/{revision}",
    operation_id = "get_milestone_replan",
    params(
        ("slug" = String, Path, description = "The project slug"),
        ("id" = String, Path, description = "The milestone id, such as MS-1"),
        ("revision" = u32, Path, description = "The published revision, from 1"),
    ),
    responses(
        (status = 200, description = "The revision", body = ReplanView),
        (status = 400, description = "`invalid_id` or `invalid_request`", body = ErrorEnvelope),
        (status = 404, description = "`not_found`: no such milestone or revision; `project_not_found`", body = ErrorEnvelope),
        (status = 503, description = "`project_unavailable`", body = ErrorEnvelope),
        (status = 500, description = "Internal error", body = ErrorEnvelope),
    )
)]
async fn get_milestone_replan(
    Project(project): Project,
    Path((_slug, milestone, revision)): Path<(String, String, String)>,
) -> Result<Json<ReplanView>, ApiError> {
    let revision = exact_version(&revision)?;
    let (_, revisions) = project.tasks.milestone_replans(id(&milestone)?).await?;
    let found = revisions
        .into_iter()
        .find(|plan| {
            plan.scope
                .is_some_and(|scope| scope.expected_plan_revision + 1 == revision)
        })
        .ok_or_else(|| {
            FoldError::new(codes::NOT_FOUND, "no such published revision")
                .with_hint("list the milestone's revisions and choose one of them")
        })?;
    Ok(Json(found.try_into()?))
}

/// What one entry of a goal's history records.
#[derive(Clone, Copy, Debug, Deserialize, Serialize, ToSchema, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum GoalHistoryKind {
    /// A version was saved.
    Version,
    Submitted,
    Approved,
    Returned,
    DelegationGranted,
    DelegationRevoked,
    /// A milestone revision was published.
    PlanPublished,
    /// A person returned a staged milestone revision.
    PlanReturned,
    Achieved,
    Regression,
    /// A person or the main agent moved a task into or out of one of the goal's milestones; `transfer` names both sides and `actor` who moved it.
    TaskTransferred,
}

impl From<HistoryKind> for GoalHistoryKind {
    fn from(kind: HistoryKind) -> Self {
        match kind {
            HistoryKind::Version => Self::Version,
            HistoryKind::Submitted => Self::Submitted,
            HistoryKind::Approved => Self::Approved,
            HistoryKind::Returned => Self::Returned,
            HistoryKind::DelegationGranted => Self::DelegationGranted,
            HistoryKind::DelegationRevoked => Self::DelegationRevoked,
            HistoryKind::PlanPublished => Self::PlanPublished,
            HistoryKind::PlanReturned => Self::PlanReturned,
            HistoryKind::Achieved => Self::Achieved,
            HistoryKind::Regression => Self::Regression,
            HistoryKind::TaskTransferred => Self::TaskTransferred,
        }
    }
}

/// A milestone revision as a goal's history names it.
#[derive(Debug, Deserialize, Serialize, ToSchema, PartialEq, Eq)]
pub struct GoalHistoryPlan {
    #[schema(value_type = String, example = "MS-2")]
    pub milestone: MilestoneId,
    pub name: String,
    pub version: u32,
    /// The milestone revision the publication made; null for a return.
    #[schema(required = true)]
    pub revision: Option<u32>,
    pub kind: PlanKindView,
    /// How it reached the board; null for a return.
    #[schema(required = true)]
    pub route: Option<PlanRouteView>,
}

/// A move of a task between milestones, by a person or the main agent, as a goal's history names it.
#[derive(Debug, Deserialize, Serialize, ToSchema, PartialEq, Eq)]
pub struct GoalHistoryTransfer {
    #[schema(value_type = String, example = "T-4")]
    pub task: TaskId,
    /// The milestone the task left.
    #[schema(value_type = String, example = "MS-1")]
    pub from: MilestoneId,
    /// The milestone the task joined.
    #[schema(value_type = String, example = "MS-3")]
    pub to: MilestoneId,
}

#[derive(Debug, Deserialize, Serialize, ToSchema, PartialEq, Eq)]
pub struct GoalHistoryEntry {
    /// UTC milliseconds.
    pub at: i64,
    pub kind: GoalHistoryKind,
    /// The goal version the entry belongs to.
    pub version: u32,
    /// Who acted; null for what fold recorded itself, such as an achievement.
    #[schema(required = true)]
    pub actor: Option<String>,
    /// The reason of a return or a withdrawal, or the reason a milestone revision gives for its change; the decision of the revision, with its own reason, is in its replans entry.
    #[schema(required = true)]
    pub reason: Option<String>,
    #[schema(required = true)]
    pub plan: Option<GoalHistoryPlan>,
    /// The digest of the terms a grant or a delegated revision names.
    #[schema(required = true)]
    pub digest: Option<String>,
    /// The revision an achievement or a regression names, such as r12.
    #[schema(value_type = Option<String>, required = true)]
    pub revision: Option<RevisionId>,
    /// The criterion a regression names.
    #[schema(required = true)]
    pub criterion: Option<String>,
    /// The corrective request a regression links, such as RQ-3.
    #[schema(value_type = Option<String>, required = true)]
    pub request: Option<RequestId>,
    /// The task a move names, with the milestone it left and the one it joined; the reason is in `reason`.
    #[schema(required = true)]
    pub transfer: Option<GoalHistoryTransfer>,
}

impl TryFrom<HistoryRow> for GoalHistoryEntry {
    type Error = FoldError;

    fn try_from(row: HistoryRow) -> Result<Self, Self::Error> {
        let plan = match row.plan {
            Some(plan) => Some(GoalHistoryPlan {
                milestone: plan.milestone,
                name: plan.name,
                version: plan.version,
                revision: plan.revision,
                kind: CandidateKind::parse(&plan.kind)
                    .ok_or_else(|| FoldError::new(codes::INTERNAL_ERROR, "unknown plan kind"))?
                    .into(),
                route: match route_of(&plan.action) {
                    Some("delegated") => Some(PlanRouteView::Delegated),
                    Some("terminal") => Some(PlanRouteView::Terminal),
                    Some(_) => Some(PlanRouteView::Human),
                    None => None,
                },
            }),
            None => None,
        };
        Ok(Self {
            at: row.at.as_millis(),
            kind: row.kind.into(),
            version: row.version,
            actor: row.actor,
            reason: row.reason,
            plan,
            digest: row.digest,
            revision: row.revision,
            criterion: row.criterion,
            request: row.request,
            transfer: row.transfer.map(|transfer| GoalHistoryTransfer {
                task: transfer.task,
                from: transfer.from,
                to: transfer.to,
            }),
        })
    }
}

#[derive(Debug, Deserialize, Serialize, ToSchema)]
pub struct GoalHistoryView {
    #[schema(value_type = String, example = "G-1")]
    pub goal: GoalId,
    /// In time order; entries of one time in the order of their kinds.
    pub entries: Vec<GoalHistoryEntry>,
    /// Pass as after for the next page. Null on the last page.
    #[schema(required = true)]
    pub next: Option<u32>,
}

impl GoalHistoryView {
    pub fn new(goal: GoalId, rows: Vec<HistoryRow>, next: Option<u32>) -> Result<Self, FoldError> {
        Ok(Self {
            goal,
            entries: rows
                .into_iter()
                .map(GoalHistoryEntry::try_from)
                .collect::<Result<_, _>>()?,
            next,
        })
    }
}

#[derive(Debug, Deserialize, IntoParams)]
#[serde(deny_unknown_fields)]
#[into_params(parameter_in = Query)]
struct GoalHistoryParams {
    /// Continue after this many entries: the next of the previous page.
    after: Option<u32>,
    /// Page size. Defaults to 100; values over 500 are capped at 500.
    #[param(minimum = 1, default = 100)]
    limit: Option<u32>,
}

/// A goal's history in time order: versions, submissions, decisions, delegation grants and withdrawals, milestone revisions, achievements, regressions, and the moves of tasks into or out of its milestones.
#[utoipa::path(
    get,
    path = "/api/v1/projects/{slug}/goals/{goal}/history",
    operation_id = "get_goal_history",
    params(
        ("slug" = String, Path, description = "The project slug"),
        ("goal" = String, Path, description = "The goal id, such as G-1"),
        GoalHistoryParams,
    ),
    responses(
        (status = 200, description = "One page of the goal's history", body = GoalHistoryView),
        (status = 400, description = "`invalid_id` or `invalid_request`", body = ErrorEnvelope),
        (status = 404, description = "`not_found`: no such goal; `project_not_found`", body = ErrorEnvelope),
        (status = 503, description = "`project_unavailable`", body = ErrorEnvelope),
        (status = 500, description = "Internal error", body = ErrorEnvelope),
    )
)]
async fn get_goal_history(
    Project(project): Project,
    Path((_slug, goal)): Path<(String, String)>,
    ApiQuery(params): ApiQuery<GoalHistoryParams>,
) -> Result<Json<GoalHistoryView>, ApiError> {
    let goal = id(&goal)?;
    let (rows, next) = project
        .tasks
        .goal_history(goal, params.after, params.limit)
        .await?;
    Ok(Json(GoalHistoryView::new(goal, rows, next)?))
}
