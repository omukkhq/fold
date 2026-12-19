use std::collections::BTreeSet;

use fold_core::tasks::goal_control::Control;
use fold_core::{AgentName, Event, GoalId, Role, WorkerState};
use fold_store::agents::{self, WorkerProcessRow};
use fold_store::tasks::goal_controls;
use fold_store::{SqliteConnection, StoreError};

use super::Supervisor;
use super::own_work::OwnWork;
use crate::services::agents::workers::code_of;

/// The first turn of each task worker that runs again in its own session after the resume of its goal. Its claims kept their leases through the pause.
pub const GOAL_PAUSE_TURN: &str = "fold resumed you after a person paused the goal of your task. Your claims kept their leases. Check your inbox, your claims and your workspace, then continue your work.";

/// The pause that holds a bound task of the task worker `row`, as the goal and the id of its control row; the worker then does not run.
pub(super) async fn goal_hold(
    conn: &mut SqliteConnection,
    row: &WorkerProcessRow,
) -> Result<Option<(GoalId, i64)>, StoreError> {
    if row.role != Role::TaskWorker || row.tasks.is_empty() {
        return Ok(None);
    }
    let held = goal_controls::held(&mut *conn).await?;
    let Some(goal) = row
        .tasks
        .iter()
        .find_map(|task| held.get(task).map(|hold| hold.goal))
    else {
        return Ok(None);
    };
    Ok(goal_controls::latest(conn, goal)
        .await?
        .map(|latest| (goal, latest.id)))
}

/// Whether a paused goal holds a bound task of the task worker `row`, which then does not run.
pub(super) async fn goal_holds(
    conn: &mut SqliteConnection,
    row: &WorkerProcessRow,
) -> Result<bool, StoreError> {
    Ok(goal_hold(conn, row).await?.is_some())
}

impl Supervisor {
    /// Stops each task worker that the pause of `goal` now holds, or for a cancellation each task worker of the goal's tasks, the way `stop_worker` stops it: a working turn is interrupted, and the worker keeps its session, claims and files. Each stop records on the worker's row that this control stopped it ([`Supervisor::stop_for_goal`]), so no resume that fold owes the worker starts it: a paused goal's resume queues the workers its pause stopped to run again in their own sessions, and a cancelled goal's workers run again only when a person or their lead starts them. A stopped worker gives up its place under the worker limits, so other work can take it during the pause. The claims of a paused goal's workers keep their leases until the resume; a cancelled goal's tasks are normal tasks, whose claims run out so that a person hears of them. Only the goal's latest control stops workers, so the event of a pause that a resume already followed stops none.
    pub(super) async fn stop_goal_workers(self, goal: GoalId, control: Control) {
        let rows = match self.goal_workers(goal, control).await {
            Ok(rows) => rows,
            Err(error) => {
                tracing::warn!(
                    code = error.code().unwrap_or("store_error"),
                    "could not read the task workers of a paused or cancelled goal"
                );
                return;
            }
        };
        let Some((id, rows)) = rows else {
            return;
        };
        let mut stops = tokio::task::JoinSet::new();
        for row in rows {
            let supervisor = self.clone();
            stops.spawn(async move {
                if let Err(error) = supervisor.stop_for_goal(&row.agent, goal, id).await {
                    tracing::warn!(agent = %row.agent, code = code_of(&error), "could not stop a worker of a paused or cancelled goal");
                }
            });
        }
        while stops.join_next().await.is_some() {}
    }

    /// The id of the goal's latest control, when it is still the pause or cancellation `control`, with the task workers that have not ended and that work on a task of `goal`: for a pause only while the pause still holds the task.
    async fn goal_workers(
        &self,
        goal: GoalId,
        control: Control,
    ) -> Result<Option<(i64, Vec<WorkerProcessRow>)>, StoreError> {
        let mut conn = self.inner.store.read().acquire().await?;
        let Some(latest) = goal_controls::latest(&mut conn, goal).await? else {
            return Ok(None);
        };
        if Control::after(Some(latest.action)) != control || control == Control::Runs {
            return Ok(None);
        }
        let tasks: BTreeSet<_> = match control {
            Control::Paused => goal_controls::held(&mut conn)
                .await?
                .into_iter()
                .filter(|(_, hold)| hold.goal == goal)
                .map(|(task, _)| task)
                .collect(),
            Control::Cancelled | Control::Runs => goal_controls::goal_tasks(&mut conn, goal)
                .await?
                .into_iter()
                .collect(),
        };
        let rows = agents::list_running_worker_processes(&mut conn)
            .await?
            .into_iter()
            .filter(|row| {
                row.role == Role::TaskWorker
                    && row.state != WorkerState::Stopping
                    && row.tasks.iter().any(|task| tasks.contains(task))
            })
            .collect();
        Ok(Some((latest.id, rows)))
    }

    /// Serves, after the resume of `goal`, the resumes, send-backs, failed checks and messages that its pause held back. The resume itself queued the task workers that the pause stopped (see the start queue); a task worker of the goal that kept a running state without a process, such as one that a daemon stop left before the pause stopped it, keeps its place and runs again here in its own session with [`GOAL_PAUSE_TURN`]. A worker that another paused goal still holds, or any worker while the project is paused, stays as it is.
    pub(super) async fn resume_goal_workers(self, goal: GoalId) {
        match self.is_paused().await {
            Ok(false) => {}
            Ok(true) => return,
            Err(error) => {
                tracing::warn!(
                    code = error.code().unwrap_or("store_error"),
                    "could not read the pause of the project"
                );
                return;
            }
        }
        let rows = match self.goal_rows(goal).await {
            Ok(rows) => rows,
            Err(error) => {
                tracing::warn!(
                    code = error.code().unwrap_or("store_error"),
                    "could not read the task workers of a resumed goal"
                );
                Vec::new()
            }
        };
        let kept: BTreeSet<AgentName> = rows.iter().map(|row| row.agent.clone()).collect();
        for row in rows {
            if self.is_running(&row.agent) {
                continue;
            }
            let turn = self
                .with_catch_up(&row, Some(GOAL_PAUSE_TURN.to_owned()), &kept)
                .await;
            if let Err(error) = self.relaunch(&row, turn, None, &OwnWork::default()).await {
                tracing::warn!(agent = %row.agent, code = code_of(&error), "could not resume a worker after the pause of its goal");
            }
        }
        tokio::spawn(self.clone().resume_pending());
        tokio::spawn(self.clone().resume_owed_send_backs());
        tokio::spawn(self.clone().resume_owed_gate_runs());
        tokio::spawn(self.clone().resume_owed_messages());
        self.owed_turns_changed();
    }

    /// The task workers of `goal` that kept a running state without a process and that no held goal holds now.
    async fn goal_rows(&self, goal: GoalId) -> Result<Vec<WorkerProcessRow>, StoreError> {
        let mut conn = self.inner.store.read().acquire().await?;
        let tasks: BTreeSet<_> = goal_controls::goal_tasks(&mut conn, goal)
            .await?
            .into_iter()
            .collect();
        let held = goal_controls::held(&mut conn).await?;
        Ok(agents::list_worker_processes(&mut conn)
            .await?
            .into_iter()
            .filter(|row| {
                row.role == Role::TaskWorker
                    && matches!(
                        row.state,
                        WorkerState::Working | WorkerState::Idle | WorkerState::Starting
                    )
                    && row.tasks.iter().any(|task| tasks.contains(task))
                    && !row.tasks.iter().any(|task| held.contains_key(task))
            })
            .collect())
    }
}

/// The goal whose resume `event` stored, for [`Supervisor::resume_goal_workers`].
pub(super) fn resumed_goal(event: &Event) -> Option<GoalId> {
    if event.event_type != fold_core::events::types::GOAL_RESUMED {
        return None;
    }
    goal_of(event)
}

/// The goal whose pause or cancellation `event` stored, with the control it put in force, for [`Supervisor::stop_goal_workers`].
pub(super) fn stopped_goal(event: &Event) -> Option<(GoalId, Control)> {
    use fold_core::events::types;
    let control = if event.event_type == types::GOAL_PAUSED {
        Control::Paused
    } else if event.event_type == types::GOAL_CANCELLED {
        Control::Cancelled
    } else {
        return None;
    };
    Some((goal_of(event)?, control))
}

fn goal_of(event: &Event) -> Option<GoalId> {
    event.data.get("goal")?.as_str()?.parse().ok()
}
