use std::collections::{BTreeMap, BTreeSet};

use fold_core::tasks::{DraftFacts, PlannedTask, milestones};
use fold_core::{FoldError, MilestoneId, codes};
use fold_store::tasks::candidates::{self, MilestoneScope};
use fold_store::tasks::goals;
use fold_store::{SqliteConnection, StoreError};
use serde_json::json;

use super::TaskError;

pub(super) async fn check(
    conn: &mut SqliteConnection,
    scope: MilestoneScope,
    plan: &[PlannedTask],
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
    let by_key: BTreeMap<_, _> = version
        .draft
        .milestones
        .iter()
        .map(|m| (m.key.as_str(), m))
        .collect();
    let Some((key, _)) = version
        .milestone_ids
        .iter()
        .find(|(_, id)| **id == scope.milestone)
    else {
        return Err(FoldError::new(
            codes::MILESTONE_BLOCKED,
            "the milestone is outside this goal version",
        )
        .with_hint("use get_goal to select a milestone from the active version")
        .into());
    };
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
    if needs.is_empty() {
        return Ok(());
    }
    let owners = candidates::owners(conn).await?;
    milestones::check_order(Some(scope.milestone), plan, &facts.edges, &owners, &needs)?;
    let required: BTreeSet<_> = version
        .draft
        .criteria
        .iter()
        .filter(|c| c.required)
        .map(|c| &c.key)
        .collect();
    let Some(root) = by_key.get(key.as_str()) else {
        return Err(StoreError::Corrupt("milestone_versions.key").into());
    };
    if root.needs.is_empty() {
        return Ok(());
    }
    let finished: BTreeSet<_> =
        candidates::finished_milestones(conn, scope.goal, scope.goal_version)
            .await?
            .into_iter()
            .collect();
    let mut pending = root.needs.iter().collect::<Vec<_>>();
    let mut visited = BTreeSet::new();
    while let Some(need) = pending.pop() {
        if !visited.insert(need) {
            continue;
        }
        let prerequisite = by_key
            .get(need.as_str())
            .ok_or(StoreError::Corrupt("milestone_needs.needs_key"))?;
        let id = *version
            .milestone_ids
            .get(need)
            .ok_or(StoreError::Corrupt("milestones.key"))?;
        if !finished.contains(&id) {
            return Err(blocked(id, "unfinished_work"));
        }
        // A task completion is never evidence for a required criterion.
        if prerequisite
            .criteria
            .iter()
            .any(|key| required.contains(key))
        {
            return Err(blocked(id, "missing_evidence"));
        }
        pending.extend(&prerequisite.needs);
    }
    Ok(())
}

fn blocked(id: MilestoneId, reason: &'static str) -> TaskError {
    FoldError::new(codes::MILESTONE_BLOCKED,format!("prerequisite {id} is not verified"))
        .with_details([("milestone",json!(id)),("reason",json!(reason))])
        .with_hint("inspect the prerequisite with get_milestone; finish its work and verify the required criteria before publishing the dependent milestone")
        .into()
}
