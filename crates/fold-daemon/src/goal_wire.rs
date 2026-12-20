use std::collections::BTreeMap;

use fold_core::tasks::goals::{GoalDecision, GoalDraft};
use fold_core::{GoalId, MilestoneId, Timestamp};
use fold_store::tasks::goals::{GoalPage, GoalReview, GoalSummary, GoalVersion};
use rmcp::schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use utoipa::ToSchema;

use crate::services::tasks::DelegationView;

/// The complete draft, not a patch. A draft grants no authority to start work.
#[derive(Debug, Deserialize, Serialize, JsonSchema, ToSchema)]
#[schemars(crate = "rmcp::schemars")]
#[serde(deny_unknown_fields)]
pub(crate) struct GoalDraftBody {
    /// What the user should be able to do or observe.
    outcome: String,
    /// Why the result matters. May be empty.
    rationale: String,
    /// Boundaries the work must respect.
    constraints: Vec<String>,
    /// Results explicitly outside this goal.
    exclusions: Vec<String>,
    /// Observable facts and the proof each calls for. May be empty.
    criteria: Vec<CriterionDraftBody>,
    /// Demonstrable results and their dependencies. May be empty.
    milestones: Vec<MilestoneDraftBody>,
    /// The bounded planning this version proposes: what main may publish without a person's decision on each plan, once a person grants these exact terms. Leave it out to plan the goal plan by plan.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    delegation: Option<DelegationBody>,
}

/// Terms are sealed with the goal version and named by a digest, so a person grants exactly these.
#[derive(Debug, Deserialize, Serialize, JsonSchema, ToSchema)]
#[schemars(crate = "rmcp::schemars")]
#[serde(deny_unknown_fields)]
pub(crate) struct DelegationBody {
    /// The changes main may make under the delegation: `publish` the first plan of a milestone, `split` an unstarted task, `order` two unstarted tasks, `add_prerequisite` to an unstarted task, or `retry` a failed criterion or flow test. At least one.
    operations: Vec<DelegatedOpBody>,
    /// The areas, by name, whose tasks main may create or change. Each must be an area of the project.
    areas: Vec<String>,
    /// The task kinds main may create.
    kinds: Vec<DelegatedKindBody>,
    /// The models a delegated task may name. Empty or left out, no delegated task names a model.
    #[serde(default)]
    models: Vec<String>,
    /// Areas, also listed in `areas`, whose delegated tasks must carry the human review mark.
    #[serde(default)]
    human_review_areas: Vec<String>,
    /// Whether a delegated task may let main approve its proposal. False when left out.
    #[serde(default)]
    allow_main_approves: bool,
    /// The task, revision and retry limits of the delegation.
    limits: DelegationLimitsBody,
    /// UTC milliseconds after which the delegation ends. Left out, it ends only when a person withdraws it or approves a newer goal version.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    expires_at: Option<i64>,
    /// The providers, as omp names them, whose models a delegated change may name. A change that names any other provider, also through a task's model, goes to a person; a fallback model never stands in for one.
    #[serde(default)]
    providers: Vec<String>,
    /// The fold accounts a delegated change may name as payer. Any other payer goes to a person.
    #[serde(default)]
    payers: Vec<String>,
    /// The most spending, in micro-dollars, the delegated changes of this version may declare together. Left out, a change that declares spending goes to a person.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    max_spend_micro_usd: Option<u64>,
    /// The external resources, such as a hosted service, a delegated change may name. Any other goes to a person.
    #[serde(default)]
    external_resources: Vec<String>,
}

#[derive(Debug, Deserialize, Serialize, JsonSchema, ToSchema)]
#[schemars(crate = "rmcp::schemars")]
#[serde(rename_all = "snake_case")]
enum DelegatedOpBody {
    Publish,
    Split,
    Order,
    AddPrerequisite,
    Retry,
}

#[derive(Debug, Deserialize, Serialize, JsonSchema, ToSchema)]
#[schemars(crate = "rmcp::schemars")]
#[serde(rename_all = "snake_case")]
enum DelegatedKindBody {
    Proposal,
    NoProposal,
    Human,
}

#[derive(Debug, Deserialize, Serialize, JsonSchema, ToSchema)]
#[schemars(crate = "rmcp::schemars")]
#[serde(deny_unknown_fields)]
struct DelegationLimitsBody {
    /// The most tasks one delegated revision creates, 1 to 100.
    max_tasks_per_revision: u32,
    /// The most revisions main publishes under the delegation of this goal version, 1 to 1000.
    max_revisions: u32,
    /// The most delegated retries of one failed criterion or one feature's failed flow test, 0 to 20.
    max_retries: u32,
}

#[derive(Debug, Deserialize, Serialize, JsonSchema, ToSchema)]
#[schemars(crate = "rmcp::schemars")]
#[serde(deny_unknown_fields)]
struct CriterionDraftBody {
    /// Stable goal-local key, such as C1. Start with an ASCII letter; use at most 64 ASCII letters, digits, hyphens or underscores.
    key: String,
    /// Whether this fact is required for the goal.
    required: bool,
    /// How to establish the fact: a check, an end-to-end flow or a human decision.
    proof: GoalProofKind,
    /// The observable fact to establish.
    expect: String,
    /// Where to establish it. May be empty.
    target: String,
}

#[derive(Debug, Deserialize, Serialize, JsonSchema, ToSchema)]
#[schemars(crate = "rmcp::schemars")]
#[serde(rename_all = "snake_case")]
enum GoalProofKind {
    Check,
    Flow,
    Human,
}

#[derive(Debug, Deserialize, Serialize, JsonSchema, ToSchema)]
#[schemars(crate = "rmcp::schemars")]
#[serde(deny_unknown_fields)]
struct MilestoneDraftBody {
    /// Stable goal-local key, not the public milestone id. Start with an ASCII letter; use at most 64 ASCII letters, digits, hyphens or underscores.
    key: String,
    /// A result that can be demonstrated independently.
    outcome: String,
    /// Criterion keys from this draft.
    criteria: Vec<String>,
    /// Prerequisite milestone keys from this draft, not public ids.
    needs: Vec<String>,
}

/// A decision as it is recorded on a version. A grant of the version's delegation is its own record, shown in `delegation`.
#[derive(Deserialize, ToSchema)]
#[serde(rename_all = "snake_case")]
pub(crate) enum GoalDecisionAction {
    Approve,
    Return,
}

/// A person's decision on a submitted version. A version that proposes delegation terms takes `approve_with_delegation` with their `delegation_digest`, or `approve_without_delegation`; `approve` is refused for it with `delegation_choice_required`.
#[derive(Clone, Copy, Debug, Deserialize, ToSchema)]
#[serde(rename_all = "snake_case", try_from = "String")]
pub(crate) enum GoalDecisionRequest {
    Approve,
    ApproveWithDelegation,
    ApproveWithoutDelegation,
    Return,
}

/// Only the name is an action, never a map that serde would also read as a variant.
impl TryFrom<String> for GoalDecisionRequest {
    type Error = &'static str;

    fn try_from(value: String) -> Result<Self, Self::Error> {
        match value.as_str() {
            "approve" => Ok(Self::Approve),
            "approve_with_delegation" => Ok(Self::ApproveWithDelegation),
            "approve_without_delegation" => Ok(Self::ApproveWithoutDelegation),
            "return" => Ok(Self::Return),
            _ => Err(
                "action must be approve, approve_with_delegation, approve_without_delegation or return",
            ),
        }
    }
}

/// How a version is planned: `bounded` exactly when it proposes delegation terms in `draft.delegation`, `plan_by_plan` otherwise. Bounded planning holds only while `delegation.standing` is `granted`.
#[derive(Clone, Copy, Debug, Serialize, ToSchema)]
#[serde(rename_all = "snake_case")]
pub(crate) enum GoalPlanning {
    PlanByPlan,
    Bounded,
}

#[derive(Debug, Serialize, ToSchema)]
struct GoalReviewView {
    /// The currently approved version of this goal, even when viewing a replacement draft.
    #[schema(required = true)]
    active_version: Option<u32>,
    /// Actor who submitted this exact version for review.
    #[schema(required = true)]
    submitted_by: Option<String>,
    /// UTC milliseconds.
    #[schema(value_type = Option<i64>, required = true)]
    submitted_at: Option<Timestamp>,
    #[schema(value_type = Option<GoalDecisionAction>, required = true)]
    decision: Option<GoalDecision>,
    /// Authenticated human who decided this version.
    #[schema(required = true)]
    decided_by: Option<String>,
    /// UTC milliseconds.
    #[schema(value_type = Option<i64>, required = true)]
    decided_at: Option<Timestamp>,
    #[schema(required = true)]
    reason: Option<String>,
}

impl From<GoalReview> for GoalReviewView {
    fn from(review: GoalReview) -> Self {
        Self {
            active_version: review.active_version,
            submitted_by: review.submitted_by,
            submitted_at: review.submitted_at,
            decision: review.decision,
            decided_by: review.decided_by,
            decided_at: review.decided_at,
            reason: review.reason,
        }
    }
}

#[derive(Debug, Serialize, ToSchema)]
struct GoalSummaryView {
    #[schema(value_type = String, example = "G-1")]
    goal: GoalId,
    version: u32,
    /// The actor who created the goal.
    owner: String,
    outcome: String,
    /// The actor who wrote this version.
    created_by: String,
    /// UTC milliseconds.
    #[schema(value_type = i64)]
    created_at: Timestamp,
    review: GoalReviewView,
}

impl From<GoalSummary> for GoalSummaryView {
    fn from(summary: GoalSummary) -> Self {
        Self {
            goal: summary.goal,
            version: summary.version,
            owner: summary.owner,
            outcome: summary.outcome,
            created_by: summary.created_by,
            created_at: summary.created_at,
            review: summary.review.into(),
        }
    }
}

/// One immutable goal version. A version proposes bounded planning exactly when `draft.delegation` holds terms; `planning` says so and `delegation` gives the digest a person grants and where the terms stand.
#[derive(Debug, Serialize, ToSchema)]
pub(crate) struct GoalVersionView {
    summary: GoalSummaryView,
    #[schema(value_type = GoalDraftBody)]
    draft: GoalDraft,
    /// Maps each milestone key in this draft to its stable public id, such as MS-1.
    #[schema(value_type = BTreeMap<String, String>)]
    milestone_ids: BTreeMap<String, MilestoneId>,
    planning: GoalPlanning,
    /// Null exactly when `draft.delegation` is.
    #[schema(required = true)]
    delegation: Option<DelegationView>,
}

impl GoalVersionView {
    /// `now` decides whether the terms have expired.
    pub(crate) fn at(version: GoalVersion, now: Timestamp) -> Self {
        let delegation = DelegationView::of(&version, now);
        Self {
            planning: if version.draft.delegation.is_some() {
                GoalPlanning::Bounded
            } else {
                GoalPlanning::PlanByPlan
            },
            delegation,
            summary: version.summary.into(),
            draft: version.draft,
            milestone_ids: version.milestone_ids,
        }
    }
}

#[derive(Debug, Serialize, ToSchema)]
pub(crate) struct GoalPageView {
    goals: Vec<GoalSummaryView>,
    /// Pass as after to fetch the next page. Null on the last page.
    #[schema(value_type = Option<String>, required = true)]
    next: Option<GoalId>,
}

impl From<GoalPage> for GoalPageView {
    fn from(page: GoalPage) -> Self {
        Self {
            goals: page.goals.into_iter().map(GoalSummaryView::from).collect(),
            next: page.next,
        }
    }
}
