use std::collections::BTreeMap;

use fold_core::tasks::evidence::{Progress, Stage, Verdict};
use fold_core::tasks::goals::ProofKind;
use fold_store::SqliteConnection;
use fold_store::tasks::{evidence as store, goals::GoalVersion};
use serde::{Deserialize, Serialize};
use utoipa::ToSchema;

use super::{Assessment, TaskError};

#[derive(Clone, Debug, Serialize, Deserialize, ToSchema)]
pub struct GoalProgress {
    pub goal: String,
    pub version: u32,
    pub active: bool,
    pub head: String,
    #[schema(required = true)]
    pub achieved_revision: Option<String>,
    #[schema(required = true)]
    pub achieved_at: Option<i64>,
    pub health: String,
    pub required: usize,
    pub verified: usize,
    pub criteria: Vec<CriterionProgress>,
    pub milestones: Vec<MilestoneProgress>,
    pub next: String,
}

#[derive(Clone, Debug, Serialize, Deserialize, ToSchema)]
pub struct CriterionProgress {
    pub key: String,
    /// Review precondition for this version, applicable work and latest association.
    pub scope: String,
    pub required: bool,
    pub proof: String,
    pub state: String,
    pub ready: bool,
    pub history: Vec<GoalEvidenceView>,
}

#[derive(Clone, Debug, Serialize, Deserialize, ToSchema)]
pub struct MilestoneProgress {
    pub id: String,
    pub key: String,
    pub state: String,
    pub tasks: Vec<String>,
    pub missing: Vec<String>,
}

#[derive(Clone, Debug, Serialize, Deserialize, ToSchema)]
pub struct GoalEvidenceView {
    pub number: u32,
    pub actor: String,
    pub created_at: i64,
    pub passed: bool,
    pub revision: String,
    #[schema(required = true)]
    pub check: Option<String>,
    #[schema(required = true)]
    pub task: Option<String>,
    #[schema(required = true)]
    pub origin: Option<String>,
    pub note: String,
    #[schema(required = true)]
    pub regression: Option<String>,
    #[schema(required = true)]
    pub invalidates: Option<u32>,
    pub used_for_achievement: bool,
}

pub(super) fn next(subject: &GoalVersion, progress: &Progress) -> String {
    let summary = &subject.summary;
    if summary.review.active_version != Some(summary.version) {
        return match summary.review.active_version {
            Some(v) => format!("Inspect the active version v{v}."),
            None if summary.review.submitted_at.is_some() && summary.review.decision.is_none() => {
                "A person must review this goal version.".into()
            }
            None => "Submit the latest draft for human review.".into(),
        };
    }
    if progress.achieved {
        return "All required outcomes are verified.".into();
    }
    for c in subject.draft.criteria.iter().filter(|c| c.required) {
        let criterion = &progress.criteria[&c.key];
        if criterion.ready && criterion.state != Verdict::Passed {
            return match c.proof {
                ProofKind::Human => {
                    format!("A person must verify {} on the named revision.", c.key)
                }
                proof => format!(
                    "Main or a person must link a current {proof} result for {}.",
                    c.key
                ),
            };
        }
    }
    for m in &subject.draft.milestones {
        let id = subject.milestone_ids[&m.key];
        if progress.milestones[&id].stage == Stage::NeedsPlan {
            return format!("Main must prepare a plan for {id}.");
        }
    }
    "Finish the outstanding milestone work.".into()
}

async fn saved_later(
    conn: &mut SqliteConnection,
    goal: fold_core::GoalId,
    version: u32,
) -> Result<bool, TaskError> {
    Ok(fold_store::tasks::goals::latest_version(conn, goal)
        .await?
        .is_some_and(|latest| latest > version))
}

pub(super) async fn present(
    conn: &mut SqliteConnection,
    subject: GoalVersion,
    status: Assessment,
) -> Result<GoalProgress, TaskError> {
    let Assessment {
        progress,
        outcome,
        history,
        ..
    } = status;
    let (goal, version) = (subject.summary.goal, subject.summary.version);
    let active = subject.summary.review.active_version == Some(version);
    let head = store::head(conn).await?.to_string();
    let proof: BTreeMap<_, _> = if outcome.is_some() {
        store::achievement_proof(conn, goal, version)
            .await?
            .into_iter()
            .collect()
    } else {
        BTreeMap::new()
    };
    let mut by_key = BTreeMap::<_, Vec<_>>::new();
    for row in history.into_iter().rev() {
        let used_for_achievement = proof.get(&row.key) == Some(&row.number);
        by_key.entry(row.key).or_default().push(GoalEvidenceView {
            number: row.number,
            actor: row.actor,
            created_at: row.created_at.as_millis(),
            passed: row.passed,
            revision: row.revision.to_string(),
            check: row.check.map(|id| id.to_string()),
            task: row.task.map(|id| id.to_string()),
            origin: row.origin,
            note: row.note,
            regression: row.regression.map(|id| id.to_string()),
            invalidates: row.invalidates,
            used_for_achievement,
        });
    }
    let next = if !active && saved_later(conn, goal, version).await? {
        "Open the latest goal version to inspect its review.".to_owned()
    } else if !active
        && subject.summary.review.decision == Some(fold_core::tasks::goals::GoalDecision::Return)
    {
        "Revise the returned goal and submit the replacement version.".to_owned()
    } else {
        next(&subject, &progress)
    };
    let mut required = 0;
    let mut verified = 0;
    let mut regressed = false;
    let mut waiting = false;
    let criteria = subject
        .draft
        .criteria
        .into_iter()
        .map(|criterion| {
            let state = &progress.criteria[&criterion.key];
            if criterion.required {
                required += 1;
                verified += usize::from(state.state == Verdict::Passed);
                waiting |= state.ready && state.state != Verdict::Passed;
                regressed |= state.state == Verdict::Regressed
                    || (state.state == Verdict::Failed && outcome.is_some());
            }
            let history = by_key.remove(&criterion.key).unwrap_or_default();
            let scope = super::snapshot(
                goal,
                version,
                &criterion.key,
                &state.scope,
                history.first().map_or(0, |r| r.number),
            );
            CriterionProgress {
                scope,
                history,
                key: criterion.key,
                required: criterion.required,
                proof: criterion.proof.to_string(),
                state: state.state.as_str().to_owned(),
                ready: state.ready,
            }
        })
        .collect();
    let milestones = subject
        .draft
        .milestones
        .into_iter()
        .map(|m| {
            let id = subject.milestone_ids[&m.key];
            let state = &progress.milestones[&id];
            MilestoneProgress {
                id: id.to_string(),
                key: m.key,
                state: state.stage.as_str().to_owned(),
                tasks: state.tasks.iter().map(ToString::to_string).collect(),
                missing: state.missing.clone(),
            }
        })
        .collect();
    let health = if !active {
        "inactive"
    } else if regressed {
        "regressed"
    } else if progress.achieved {
        "verified"
    } else if waiting || outcome.is_some() {
        "needs_verification"
    } else {
        "in_progress"
    };
    Ok(GoalProgress {
        goal: goal.to_string(),
        version,
        active,
        head,
        achieved_revision: outcome.as_ref().map(|row| row.revision.to_string()),
        achieved_at: outcome.map(|row| row.created_at.as_millis()),
        health: health.to_owned(),
        required,
        verified,
        criteria,
        milestones,
        next,
    })
}
