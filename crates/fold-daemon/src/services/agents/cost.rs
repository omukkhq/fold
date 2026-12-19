use fold_core::context_size::{self, RoleContext};
use fold_core::cost::{self, CostReport, GoalCostReport, ReworkReport, TaskCostReport, TurnGroup};
use fold_core::{FoldError, GoalId, TaskId, Timestamp, codes};
use fold_store::StoreError;
use fold_store::agents::{self, CostSlot, CostTotals};

use super::{AgentError, AgentService};
use crate::services::tasks::task_missing;

/// The days before today that the week's total adds: today and the six days before it.
const WEEK_DAYS_BEFORE: i64 = 6;

const DAY_MILLIS: i64 = 24 * 60 * 60 * 1000;

/// Supervised workers only. Interactive sessions outside the supervisor are not measured.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ProjectCost {
    pub since: Option<Timestamp>,
    pub report: CostReport,
    pub attribution: cost::Attribution,
    pub rework: ReworkReport,
    pub measurements: Vec<TurnGroup>,
    pub slots: Vec<CostSlot>,
    pub slot_millis: i64,
    pub context: Vec<RoleContext>,
}

impl AgentService {
    /// The project's turns since `since`, or of all time, by the login part that ran them, as their launches recorded it; turns without a recorded launch are left out.
    pub async fn login_usage(
        &self,
        since: Option<Timestamp>,
    ) -> Result<Vec<(cost::LoginPart, cost::Amount)>, AgentError> {
        let groups = agents::cost_groups(self.store.read(), since, None, None).await?;
        Ok(cost::by_login(&groups))
    }

    /// Read groups and slots from one snapshot so a concurrent turn cannot unbalance the report.
    pub async fn project_cost(&self, since: Option<Timestamp>) -> Result<ProjectCost, AgentError> {
        let slot_millis = cost::slot_millis(since, self.clock.now());
        let mut snapshot = self.store.read().begin().await.map_err(StoreError::from)?;
        let groups = agents::cost_groups(&mut *snapshot, since, None, None).await?;
        let slots = agents::cost_slots(&mut *snapshot, since, slot_millis).await?;
        let contexts = agents::turn_contexts(&mut *snapshot, since).await?;
        snapshot.commit().await.map_err(StoreError::from)?;
        Ok(ProjectCost {
            since,
            report: cost::report(&groups),
            attribution: cost::attribution(&groups),
            rework: cost::rework_report(&groups),
            measurements: groups,
            slots,
            slot_millis,
            context: context_size::by_role(&contexts),
        })
    }

    /// What one task cost: the turns of its task workers and of the reviewers of its proposals. An unknown task is `task_not_found`.
    pub async fn task_cost(
        &self,
        task: TaskId,
    ) -> Result<(TaskCostReport, Vec<TurnGroup>), AgentError> {
        let pool = self.store.read();
        if fold_store::tasks::get_by_number(pool, task)
            .await?
            .is_none()
        {
            return Err(task_missing(task).into());
        }
        let groups = agents::cost_groups(pool, None, Some(task), None).await?;
        Ok((cost::task_report(&groups), groups))
    }

    /// What one goal's work cost in all: its own turns and those of its tasks with no recorded owner, and those groups, so a client's coverage reads the turns of the total and no shared work. An unknown goal is `not_found`.
    pub async fn goal_cost(
        &self,
        goal: GoalId,
    ) -> Result<(GoalCostReport, Vec<TurnGroup>), AgentError> {
        let mut snapshot = self.store.read().begin().await.map_err(StoreError::from)?;
        if fold_store::tasks::goals::get(&mut snapshot, goal, None)
            .await?
            .is_none()
        {
            return Err(FoldError::new(codes::NOT_FOUND, format!("no goal {goal}"))
                .with_hint("list the goals in this project and choose an existing goal")
                .into());
        }
        let mut groups = agents::cost_groups(&mut *snapshot, None, None, Some(goal)).await?;
        snapshot.commit().await.map_err(StoreError::from)?;
        groups.retain(|group| group.in_goal(goal));
        Ok((cost::goal_report(goal, &groups), groups))
    }
}

/// The totals of every turn, of the turns since `today` and of those since `week`. Without `today`, the day starts at midnight UTC of `now`; without `week`, the week starts six days before the day.
pub async fn cost_totals(
    store: &fold_store::Store,
    today: Option<Timestamp>,
    week: Option<Timestamp>,
    now: Timestamp,
) -> Result<CostTotals, StoreError> {
    let today = today.unwrap_or_else(|| {
        let millis = now.as_millis();
        Timestamp::from_millis(millis - millis.rem_euclid(DAY_MILLIS)).unwrap_or(now)
    });
    let week = week.unwrap_or_else(|| {
        Timestamp::from_millis(
            today
                .as_millis()
                .saturating_sub(WEEK_DAYS_BEFORE * DAY_MILLIS),
        )
        .unwrap_or(today)
    });
    agents::cost_totals(store.read(), today, week).await
}
