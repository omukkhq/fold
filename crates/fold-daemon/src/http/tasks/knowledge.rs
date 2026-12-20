use axum::Json;
use axum::extract::Path;
use fold_core::tasks::knowledge::{KnowledgeAction, KnowledgeKind, KnowledgeStatus, is_rule};
use fold_core::{FoldError, KnowledgeId, Timestamp};
use fold_store::tasks::knowledge::{DecisionRow, EntryRow, ScopeRef};
use serde::{Deserialize, Serialize};
use serde_json::json;
use utoipa::{IntoParams, ToSchema};
use utoipa_axum::router::OpenApiRouter;
use utoipa_axum::routes;

use super::super::Project;
use super::super::actor::Human;
use super::super::error::{ApiError, ApiJson, ApiQuery, ErrorEnvelope, fold};
use crate::daemon::AppState;
use crate::services::tasks::{
    KnowledgeCorrection, KnowledgeFilter, KnowledgeSwitch, MAX_KNOWLEDGE_LIMIT,
};

pub fn routes() -> OpenApiRouter<AppState> {
    OpenApiRouter::new()
        .routes(routes!(list_knowledge))
        .routes(routes!(decide_knowledge))
        .routes(routes!(correct_knowledge))
        .routes(routes!(set_knowledge_switch))
}

/// Whether the project's agents search and record knowledge, and the newest choice of it.
#[derive(Debug, Serialize, ToSchema)]
pub struct KnowledgeSwitchEntry {
    /// False for a project that never chose: knowledge is off by default.
    pub enabled: bool,
    /// Who chose it, such as `human:ana`; null for a project that never chose.
    #[schema(required = true)]
    pub set_by: Option<String>,
    /// UTC milliseconds of the choice; null for a project that never chose.
    #[schema(value_type = Option<i64>, required = true)]
    pub set_at: Option<Timestamp>,
}

impl From<KnowledgeSwitch> for KnowledgeSwitchEntry {
    fn from(switch: KnowledgeSwitch) -> Self {
        let (set_by, set_at) = switch.set.unzip();
        Self {
            enabled: switch.enabled,
            set_by,
            set_at,
        }
    }
}

#[derive(Debug, Deserialize, ToSchema)]
#[serde(deny_unknown_fields)]
pub struct KnowledgeSwitchBody {
    pub enabled: bool,
}

/// A named human turns knowledge on or off for the project's agents. The entries stay as they are either way; choosing the setting the project has already changes nothing.
#[utoipa::path(
    put,
    path = "/api/v1/projects/{slug}/knowledge-switch",
    operation_id = "set_knowledge_switch",
    params(("slug" = String, Path, description = "The project slug")),
    request_body = KnowledgeSwitchBody,
    responses(
        (status = 200, description = "The setting after the choice", body = KnowledgeSwitchEntry),
        (status = 400, description = "`invalid_request`", body = ErrorEnvelope),
        (status = 401, description = "`human_name_required`", body = ErrorEnvelope),
        (status = 404, description = "`project_not_found`", body = ErrorEnvelope),
        (status = 503, description = "`project_unavailable`", body = ErrorEnvelope),
        (status = 500, description = "Internal error", body = ErrorEnvelope),
    )
)]
pub async fn set_knowledge_switch(
    human: Human,
    project: Project,
    ApiJson(body): ApiJson<KnowledgeSwitchBody>,
) -> Result<Json<KnowledgeSwitchEntry>, ApiError> {
    let switch = project
        .0
        .tasks
        .set_knowledge(&human.actor(), body.enabled)
        .await?;
    Ok(Json(switch.into()))
}

/// What an entry is:
/// - `observation`: a reusable lesson an agent recorded from evidence.
/// - `rule`: a standing instruction an agent proposed; agents follow it only once a person verified it.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
#[serde(rename_all = "snake_case")]
pub enum KnowledgeKindName {
    Observation,
    Rule,
}

impl From<KnowledgeKind> for KnowledgeKindName {
    fn from(kind: KnowledgeKind) -> Self {
        match kind {
            KnowledgeKind::Observation => Self::Observation,
            KnowledgeKind::Rule => Self::Rule,
        }
    }
}

/// Where an entry stands: `unverified` until a person verifies it, `verified`, or ended as `rejected`, `retired` or `superseded`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
#[serde(rename_all = "snake_case")]
pub enum KnowledgeStatusName {
    Unverified,
    Verified,
    Rejected,
    Retired,
    Superseded,
}

impl From<KnowledgeStatus> for KnowledgeStatusName {
    fn from(status: KnowledgeStatus) -> Self {
        match status {
            KnowledgeStatus::Unverified => Self::Unverified,
            KnowledgeStatus::Verified => Self::Verified,
            KnowledgeStatus::Rejected => Self::Rejected,
            KnowledgeStatus::Retired => Self::Retired,
            KnowledgeStatus::Superseded => Self::Superseded,
        }
    }
}

impl From<KnowledgeStatusName> for KnowledgeStatus {
    fn from(status: KnowledgeStatusName) -> Self {
        match status {
            KnowledgeStatusName::Unverified => Self::Unverified,
            KnowledgeStatusName::Verified => Self::Verified,
            KnowledgeStatusName::Rejected => Self::Rejected,
            KnowledgeStatusName::Retired => Self::Retired,
            KnowledgeStatusName::Superseded => Self::Superseded,
        }
    }
}

/// A person's decision on an entry:
/// - `verify`: it holds; a verified rule becomes a project rule.
/// - `reject`: it never held; only for an unverified entry.
/// - `retire`: it held once and no longer does.
/// - `supersede`: the newer entry `superseded_by` replaces it.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
#[serde(rename_all = "snake_case")]
pub enum KnowledgeActionName {
    Verify,
    Reject,
    Retire,
    Supersede,
}

impl From<KnowledgeActionName> for KnowledgeAction {
    fn from(action: KnowledgeActionName) -> Self {
        match action {
            KnowledgeActionName::Verify => Self::Verify,
            KnowledgeActionName::Reject => Self::Reject,
            KnowledgeActionName::Retire => Self::Retire,
            KnowledgeActionName::Supersede => Self::Supersede,
        }
    }
}

impl From<KnowledgeAction> for KnowledgeActionName {
    fn from(action: KnowledgeAction) -> Self {
        match action {
            KnowledgeAction::Verify => Self::Verify,
            KnowledgeAction::Reject => Self::Reject,
            KnowledgeAction::Retire => Self::Retire,
            KnowledgeAction::Supersede => Self::Supersede,
        }
    }
}

/// The scope of an entry: the whole project, or one area, goal or milestone, which `area`, `goal` or `milestone` names.
#[derive(Debug, Serialize, ToSchema)]
pub struct KnowledgeScopeEntry {
    #[schema(example = "area")]
    pub kind: String,
    #[schema(required = true)]
    pub area: Option<String>,
    #[schema(required = true, example = "G-2")]
    pub goal: Option<String>,
    #[schema(required = true, example = "MS-4")]
    pub milestone: Option<String>,
}

/// The sources of an entry's evidence; at least one is set.
#[derive(Debug, Serialize, ToSchema)]
pub struct KnowledgeSources {
    #[schema(required = true, example = "T-12")]
    pub task: Option<String>,
    #[schema(required = true, example = "P-3")]
    pub proposal: Option<String>,
    #[schema(required = true, example = "rc-5")]
    pub comment: Option<String>,
    #[schema(required = true, example = "cr-4")]
    pub check_run: Option<String>,
}

#[derive(Debug, Serialize, ToSchema)]
pub struct KnowledgeDecisionEntry {
    pub action: KnowledgeActionName,
    #[schema(required = true, example = "K-7")]
    pub superseded_by: Option<String>,
    /// Who decided, such as `human:ana`, or the agent whose newer observation superseded the entry.
    pub decided_by: String,
    #[schema(required = true)]
    pub reason: Option<String>,
    /// UTC milliseconds.
    #[schema(value_type = i64)]
    pub at: Timestamp,
}

impl From<&DecisionRow> for KnowledgeDecisionEntry {
    fn from(row: &DecisionRow) -> Self {
        Self {
            action: row.action.into(),
            superseded_by: row.superseded_by.map(|id| id.to_string()),
            decided_by: row.decided_by.clone(),
            reason: row.reason.clone(),
            at: row.at,
        }
    }
}

/// One knowledge entry with its origin and its decisions, oldest first.
#[derive(Debug, Serialize, ToSchema)]
pub struct KnowledgeEntry {
    #[schema(example = "K-3")]
    pub id: String,
    pub kind: KnowledgeKindName,
    pub status: KnowledgeStatusName,
    /// True only for a rule a person verified, which agents follow.
    pub rule: bool,
    pub title: String,
    pub body: String,
    pub scope: KnowledgeScopeEntry,
    /// The revision of main the entry applies from.
    #[schema(example = "r12")]
    pub revision: String,
    pub sources: KnowledgeSources,
    #[schema(required = true)]
    pub evidence: Option<String>,
    pub recorded_by: String,
    /// UTC milliseconds.
    #[schema(value_type = i64)]
    pub recorded_at: Timestamp,
    /// The older entries this one superseded.
    pub supersedes: Vec<String>,
    pub decisions: Vec<KnowledgeDecisionEntry>,
}

impl From<EntryRow> for KnowledgeEntry {
    fn from(row: EntryRow) -> Self {
        let status = row.status();
        let (area, goal, milestone) = match &row.scope {
            ScopeRef::Project => (None, None, None),
            ScopeRef::Area(area) => (Some(area.to_string()), None, None),
            ScopeRef::Goal(goal) => (None, Some(goal.to_string()), None),
            ScopeRef::Milestone(milestone) => (None, None, Some(milestone.to_string())),
        };
        Self {
            id: row.number.to_string(),
            kind: row.kind.into(),
            status: status.into(),
            rule: is_rule(row.kind, status),
            title: row.title,
            body: row.body,
            scope: KnowledgeScopeEntry {
                kind: row.scope.kind().as_str().to_owned(),
                area,
                goal,
                milestone,
            },
            revision: row.revision.to_string(),
            sources: KnowledgeSources {
                task: row.sources.task.map(|id| id.to_string()),
                proposal: row.sources.proposal.map(|id| id.to_string()),
                comment: row.sources.comment.map(|id| id.to_string()),
                check_run: row.sources.check_run.map(|id| id.to_string()),
            },
            evidence: row.evidence,
            recorded_by: row.recorded_by,
            recorded_at: row.recorded_at,
            supersedes: row.supersedes.iter().map(ToString::to_string).collect(),
            decisions: row
                .decisions
                .iter()
                .map(KnowledgeDecisionEntry::from)
                .collect(),
        }
    }
}

#[derive(Debug, Serialize, ToSchema)]
pub struct KnowledgeList {
    /// Newest first.
    pub entries: Vec<KnowledgeEntry>,
    /// How many entries matched before the limit.
    pub matched: usize,
}

#[derive(Debug, Deserialize, IntoParams)]
#[into_params(parameter_in = Query)]
pub struct KnowledgeQuery {
    /// Words that each occur, in any case, in an entry's title or body.
    pub query: Option<String>,
    /// Only the entries of this status; every status when it is left out.
    pub status: Option<KnowledgeStatusName>,
    /// The most entries to return, newest first: 1 to 100, 100 when left out.
    pub limit: Option<u32>,
}

/// The project's knowledge entries, newest first, every status unless `status` narrows them, with their origin and decisions.
#[utoipa::path(
    get,
    path = "/api/v1/projects/{slug}/knowledge",
    operation_id = "list_knowledge",
    params(("slug" = String, Path, description = "The project slug"), KnowledgeQuery),
    responses(
        (status = 200, description = "The entries, newest first", body = KnowledgeList),
        (status = 400, description = "`invalid_request`", body = ErrorEnvelope),
        (status = 404, description = "`project_not_found`", body = ErrorEnvelope),
        (status = 503, description = "`project_unavailable`", body = ErrorEnvelope),
        (status = 500, description = "Internal error", body = ErrorEnvelope),
    )
)]
pub async fn list_knowledge(
    project: Project,
    ApiQuery(query): ApiQuery<KnowledgeQuery>,
) -> Result<Json<KnowledgeList>, ApiError> {
    let found = project
        .0
        .tasks
        .search_knowledge(&KnowledgeFilter {
            query: query.query.unwrap_or_default(),
            statuses: Some(match query.status {
                Some(status) => vec![status.into()],
                None => vec![
                    KnowledgeStatus::Unverified,
                    KnowledgeStatus::Verified,
                    KnowledgeStatus::Rejected,
                    KnowledgeStatus::Retired,
                    KnowledgeStatus::Superseded,
                ],
            }),
            limit: Some(query.limit.map_or(MAX_KNOWLEDGE_LIMIT, |limit| {
                usize::try_from(limit).unwrap_or(MAX_KNOWLEDGE_LIMIT)
            })),
            ..KnowledgeFilter::default()
        })
        .await?;
    Ok(Json(KnowledgeList {
        entries: found
            .entries
            .into_iter()
            .map(KnowledgeEntry::from)
            .collect(),
        matched: found.matched,
    }))
}

#[derive(Debug, Deserialize, ToSchema)]
#[serde(deny_unknown_fields)]
pub struct KnowledgeDecisionBody {
    pub action: KnowledgeActionName,
    /// The newer entry that replaces this one, such as K-7; only with `supersede`.
    #[serde(default)]
    pub superseded_by: Option<String>,
    /// Why, in at most 2000 characters.
    #[serde(default)]
    pub reason: Option<String>,
}

/// A named human verifies, rejects, retires or supersedes an entry. A verified rule binds the agents; an agent never decides an entry.
#[utoipa::path(
    post,
    path = "/api/v1/projects/{slug}/knowledge/{id}/decision",
    operation_id = "decide_knowledge",
    params(
        ("slug" = String, Path, description = "The project slug"),
        ("id" = String, Path, description = "The entry, such as K-3"),
    ),
    request_body = KnowledgeDecisionBody,
    responses(
        (status = 200, description = "The entry after the decision", body = KnowledgeEntry),
        (status = 400, description = "`invalid_request` or `invalid_id`", body = ErrorEnvelope),
        (status = 401, description = "`human_name_required`", body = ErrorEnvelope),
        (status = 404, description = "`not_found` or `project_not_found`", body = ErrorEnvelope),
        (status = 409, description = "`knowledge_closed`: the entry, or the one that would replace it, has ended", body = ErrorEnvelope),
        (status = 503, description = "`project_unavailable`", body = ErrorEnvelope),
        (status = 500, description = "Internal error", body = ErrorEnvelope),
    )
)]
pub async fn decide_knowledge(
    human: Human,
    project: Project,
    Path((_, id)): Path<(String, String)>,
    ApiJson(body): ApiJson<KnowledgeDecisionBody>,
) -> Result<Json<KnowledgeEntry>, ApiError> {
    let id: KnowledgeId = fold(id.parse::<KnowledgeId>().map_err(FoldError::from))?;
    let superseded_by = fold(
        body.superseded_by
            .as_deref()
            .map(|text| {
                text.parse::<KnowledgeId>().map_err(|error| {
                    FoldError::from(error)
                        .with_details([("field", json!("superseded_by"))])
                        .with_hint("pass the newer entry's id, such as K-7")
                })
            })
            .transpose(),
    )?;
    let reason = body.reason.filter(|reason| !reason.trim().is_empty());
    let entry = project
        .0
        .tasks
        .decide_knowledge(
            &human.actor(),
            id,
            body.action.into(),
            superseded_by,
            reason,
        )
        .await?;
    Ok(Json(entry.into()))
}

#[derive(Debug, Deserialize, ToSchema)]
#[serde(deny_unknown_fields)]
pub struct KnowledgeCorrectionBody {
    /// One line that a search lists, 1 to 200 characters.
    pub title: String,
    /// The corrected lesson or rule, in Markdown, 1 to 4000 characters.
    pub body: String,
    /// The supporting test or review, in at most 2000 characters.
    #[serde(default)]
    pub evidence: Option<String>,
    /// Why the old text no longer holds, kept with the supersession, in at most 2000 characters.
    #[serde(default)]
    pub reason: Option<String>,
}

/// A named human writes the corrected text of an entry: a new entry of the same kind, scope and sources, verified by that person, supersedes the old one. A corrected rule binds the agents at once.
#[utoipa::path(
    post,
    path = "/api/v1/projects/{slug}/knowledge/{id}/correction",
    operation_id = "correct_knowledge",
    params(
        ("slug" = String, Path, description = "The project slug"),
        ("id" = String, Path, description = "The entry to correct, such as K-3"),
    ),
    request_body = KnowledgeCorrectionBody,
    responses(
        (status = 200, description = "The new entry, which supersedes the old one", body = KnowledgeEntry),
        (status = 400, description = "`invalid_request` or `invalid_id`", body = ErrorEnvelope),
        (status = 401, description = "`human_name_required`", body = ErrorEnvelope),
        (status = 404, description = "`not_found` or `project_not_found`", body = ErrorEnvelope),
        (status = 409, description = "`knowledge_closed`: the entry has ended", body = ErrorEnvelope),
        (status = 503, description = "`project_unavailable`", body = ErrorEnvelope),
        (status = 500, description = "Internal error", body = ErrorEnvelope),
    )
)]
pub async fn correct_knowledge(
    human: Human,
    project: Project,
    Path((_, id)): Path<(String, String)>,
    ApiJson(body): ApiJson<KnowledgeCorrectionBody>,
) -> Result<Json<KnowledgeEntry>, ApiError> {
    let id: KnowledgeId = fold(id.parse::<KnowledgeId>().map_err(FoldError::from))?;
    let optional = |text: Option<String>| text.filter(|text| !text.trim().is_empty());
    let entry = project
        .0
        .tasks
        .correct_knowledge(
            &human.actor(),
            id,
            KnowledgeCorrection {
                title: body.title,
                body: body.body,
                evidence: optional(body.evidence),
                reason: optional(body.reason),
            },
        )
        .await?;
    Ok(Json(entry.into()))
}
