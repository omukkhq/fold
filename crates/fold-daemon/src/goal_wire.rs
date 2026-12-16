use std::collections::BTreeMap;

use fold_core::tasks::goals::{GoalDecision, GoalDraft};
use fold_core::{GoalId, MilestoneId, Timestamp};
use fold_store::tasks::goals::{GoalPage, GoalReview, GoalSummary, GoalVersion};
use rmcp::schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use utoipa::ToSchema;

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

#[derive(Deserialize, ToSchema)]
#[serde(rename_all = "snake_case")]
pub(crate) enum GoalDecisionAction {
    Approve,
    Return,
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

#[derive(Debug, Serialize, ToSchema)]
pub(crate) struct GoalVersionView {
    summary: GoalSummaryView,
    #[schema(value_type = GoalDraftBody)]
    draft: GoalDraft,
    /// Maps each milestone key in this draft to its stable public id, such as MS-1.
    #[schema(value_type = BTreeMap<String, String>)]
    milestone_ids: BTreeMap<String, MilestoneId>,
}

impl From<GoalVersion> for GoalVersionView {
    fn from(version: GoalVersion) -> Self {
        Self {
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
