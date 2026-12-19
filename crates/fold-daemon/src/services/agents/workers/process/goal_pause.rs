use std::collections::BTreeSet;
use std::sync::atomic::Ordering;

use fold_core::{AgentName, Event, GoalId, Role, WorkerState};
use fold_store::agents::{self, WorkerProcessRow};
use fold_store::tasks::goal_controls;
use fold_store::{SqliteConnection, StoreError};

use super::own_work::OwnWork;
use super::{Supervisor, lock};
use crate::services::agents::workers::code_of;

/// The first turn of each task worker that the resume of its goal runs again in its own session. Its claims kept their leases through the pause.
pub const GOAL_PAUSE_TURN: &str = "fold resumed you after a person paused the goal of your task. Your claims kept their leases. Check your inbox, your claims and your workspace, then continue your work.";

/// Whether a paused or cancelled goal holds a bound task of the task worker `row`, which then stays without a process.
pub(super) async fn goal_holds(
    conn: &mut SqliteConnection,
    row: &WorkerProcessRow,
) -> Result<bool, StoreError> {
    if row.role != Role::TaskWorker || row.tasks.is_empty() {
        return Ok(false);
    }
    let held = goal_controls::held(conn).await?;
    Ok(row.tasks.iter().any(|task| held.contains_key(task)))
}

impl Supervisor {
    /// Ends the process of each task worker that a paused or cancelled goal now holds the way a pause of the project ends it: a working turn is interrupted, and the row keeps its state, claims, files and session. Every start of the row refuses while the goal holds it, so it stays without a process, across a daemon restart too, until the goal resumes.
    pub(super) async fn park_held_workers(self) {
        let rows = match self.inner.store.read().acquire().await {
            Ok(mut conn) => {
                let rows = agents::list_running_worker_processes(&mut conn).await;
                let held = goal_controls::held(&mut conn).await;
                match (rows, held) {
                    (Ok(rows), Ok(held)) => rows
                        .into_iter()
                        .filter(|row| {
                            row.role == Role::TaskWorker
                                && row.state != WorkerState::Stopping
                                && row.tasks.iter().any(|task| held.contains_key(task))
                        })
                        .collect(),
                    (Err(error), _) | (_, Err(error)) => {
                        tracing::warn!(
                            code = error.code().unwrap_or("store_error"),
                            "could not read the task workers of a paused goal"
                        );
                        Vec::new()
                    }
                }
            }
            Err(_) => Vec::new(),
        };
        let mut stops = tokio::task::JoinSet::new();
        for row in rows {
            let Some(run) = lock(&self.inner.running).get(&row.agent).cloned() else {
                continue;
            };
            run.detached.store(true, Ordering::SeqCst);
            let supervisor = self.clone();
            let working = row.state == WorkerState::Working;
            stops.spawn(async move { supervisor.terminate(&run, working).await });
        }
        while stops.join_next().await.is_some() {}
    }

    /// Runs again, after the resume of `goal`, each task worker of the goal that its pause left without a process, in its own session with [`GOAL_PAUSE_TURN`]; a worker that another held goal still holds, or any worker while the project is paused, stays as it is. The resumes, send-backs, failed checks and messages that the pause held back are then served.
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
    event.data.get("goal")?.as_str()?.parse().ok()
}
