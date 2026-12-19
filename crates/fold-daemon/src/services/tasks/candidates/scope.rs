use fold_core::tasks::amendments::CandidateKind;
use fold_core::tasks::{DraftFacts, PlannedTask, milestones};
use fold_core::{FoldError, MilestoneId, TaskId, codes};
use fold_store::tasks::candidates::{self, MilestoneScope};
use fold_store::tasks::goals;
use fold_store::{SqliteConnection, StoreError};
use serde_json::json;

use super::TaskError;

/// `adopted` are the existing tasks the revision makes the milestone's own: they join the milestone order as its work, like its new tasks. Existing work can join any milestone of the active version, so an adoption needs no verified prerequisite milestone; it still keeps the milestone order of the task graph. New work waits for the prerequisites.
pub(super) async fn check(
    conn: &mut SqliteConnection,
    kind: CandidateKind,
    scope: MilestoneScope,
    plan: &[PlannedTask],
    adopted: &[TaskId],
    facts: &DraftFacts,
) -> Result<(), TaskError> {
    let active = goals::active_version(conn, scope.goal).await?;
    if active != Some(scope.goal_version) {
        return Err(FoldError::new(codes::GOAL_NOT_APPROVED, "the milestone requires the active approved goal version")
            .with_details([("goal",json!(scope.goal)),("active_version",json!(active))])
            .with_hint("read the goal's active version with get_goal; wait for a human decision before planning a new version")
            .into());
    }
    let version = goals::get(conn, scope.goal, active)
        .await?
        .ok_or(StoreError::Corrupt("goal_decisions.version"))?;
    if !version
        .milestone_ids
        .values()
        .any(|&id| id == scope.milestone)
    {
        return Err(FoldError::new(
            codes::MILESTONE_BLOCKED,
            "the milestone is outside this goal version",
        )
        .with_hint("use get_goal to select a milestone from the active version")
        .into());
    }
    let current = candidates::revision(conn, scope.milestone).await?;
    if current != scope.expected_plan_revision {
        return Err(FoldError::new(
            codes::PLAN_VERSION_STALE,
            "the milestone plan revision changed",
        )
        .with_details([
            ("milestone", json!(scope.milestone)),
            ("current_revision", json!(current)),
        ])
        .with_hint(
            "inspect the latest milestone plan with get_plan_candidate before preparing more tasks",
        )
        .into());
    }
    let needs = candidates::prerequisites(conn).await?;
    if !needs.is_empty() {
        let mut owners = candidates::owners(conn).await?;
        // A task another milestone owns is refused as an adoption conflict, so only an unowned one joins the order here.
        let adopted: Vec<_> = adopted
            .iter()
            .filter(|task| !owners.iter().any(|(owned, _)| owned == *task))
            .map(|task| (*task, scope.milestone))
            .collect();
        owners.extend(adopted);
        milestones::check_order(Some(scope.milestone), plan, &facts.edges, &owners, &needs)?;
    }
    let status = super::super::evidence::assessment(conn, &version).await?;
    if status.outcome.is_some() {
        return Err(FoldError::new(
            codes::MILESTONE_BLOCKED,
            "the approved goal version has already been achieved",
        )
        .with_detail("reason", json!("goal_achieved"))
        .with_hint(
            "report a regression or draft a successor goal version before planning more work",
        )
        .into());
    }
    if kind == CandidateKind::Adoption {
        return Ok(());
    }
    let target = version
        .draft
        .milestones
        .iter()
        .find(|m| version.milestone_ids[&m.key] == scope.milestone)
        .ok_or(StoreError::Corrupt("milestone_versions.key"))?;
    for key in &target.needs {
        let id = version.milestone_ids[key];
        let prerequisite = &status.progress.milestones[&id];
        use fold_core::tasks::evidence::Stage;
        match prerequisite.stage {
            Stage::Verified => {}
            Stage::Verifying => return Err(blocked(id, "missing_evidence")),
            _ => return Err(blocked(id, "unfinished_work")),
        }
    }
    Ok(())
}

fn blocked(id: MilestoneId, reason: &'static str) -> TaskError {
    FoldError::new(codes::MILESTONE_BLOCKED,format!("prerequisite {id} is not verified"))
        .with_details([("milestone",json!(id)),("reason",json!(reason))])
        .with_hint("inspect the prerequisite with get_milestone; finish its work and verify the required criteria before publishing the dependent milestone")
        .into()
}
