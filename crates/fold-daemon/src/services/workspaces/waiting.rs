use std::collections::BTreeMap;

use fold_core::reviews::checks::RunState;
use fold_core::{CheckRunId, TaskId, TaskTitle};
use fold_store::reviews::checks::{self, CheckRunRow};
use fold_store::workspaces::{self, Changeset, Checkpoint, WorkspaceKind};
use fold_store::{StoreError, tasks};

use super::{WorkspaceError, WorkspaceService, WorkspaceView};

/// A live workspace with the recorded work main does not hold yet: its changesets and its newest checkpoint. The working changes nobody recorded are in the workspace's live state.
#[derive(Debug, Clone)]
pub struct WaitingWorkspace {
    pub workspace: WorkspaceView,
    /// `None` for the main workspace, which belongs to no task.
    pub task_title: Option<TaskTitle>,
    /// The newest checkpoint that is not pruned.
    pub checkpoint: Option<Checkpoint>,
    /// Newest first. The newest changeset of the main workspace is the direct change the main agent submits next.
    pub changesets: Vec<Changeset>,
    /// `Some` for the main workspace only: where the direct integration of its newest changeset stands.
    pub direct_integration: Option<DirectIntegration>,
}

/// Where the direct integration of a changeset of the main workspace stands, read from the stored runs of its integration checks. A submitted change that waits for its integration turn has no run yet, and a conflicting merge stores no run, so both show as `None`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DirectIntegration {
    /// No integration run of the changeset runs now or failed last.
    None,
    /// The integration checks of the changeset run now.
    Running { check_run: CheckRunId },
    /// The newest integration run of the changeset failed its checks.
    ChecksFailed { check_run: CheckRunId },
}

impl DirectIntegration {
    /// The state after the newest run of the changeset's integration checks, `None` when it has no run. A run that passed, or that stopped without a verdict on the change (fold's own fault, a cancel, a daemon stop), leaves the changeset waiting for a new submit.
    fn after(newest: Option<&CheckRunRow>) -> Self {
        match newest {
            Some(run) if run.state == RunState::Running => Self::Running { check_run: run.id },
            Some(run) if run.state == RunState::Failed => Self::ChecksFailed { check_run: run.id },
            _ => Self::None,
        }
    }
}

impl WorkspaceService {
    /// The live main workspace first, then every task workspace in state `active` or `missing` by id, each with its changesets and newest checkpoint. A live workspace's changesets are not in main: an integration archives the workspace it brings onto main.
    pub async fn waiting_changes(&self) -> Result<Vec<WaitingWorkspace>, WorkspaceError> {
        let mut read = self
            .store
            .read()
            .acquire()
            .await
            .map_err(StoreError::from)?;
        let mut rows = workspaces::live_main_workspace(&mut *read)
            .await?
            .into_iter()
            .collect::<Vec<_>>();
        rows.extend(workspaces::list_live_task_workspaces(&mut *read).await?);
        let task_ids: Vec<TaskId> = rows.iter().filter_map(|row| row.task).collect();
        let titles: BTreeMap<TaskId, TaskTitle> = tasks::task_refs(&mut read, &task_ids)
            .await?
            .into_iter()
            .map(|task| (task.id, task.title))
            .collect();
        let mut waiting = Vec::with_capacity(rows.len());
        for row in rows {
            let mut changesets = workspaces::list_changesets(&mut *read, row.id).await?;
            changesets.reverse();
            let checkpoint = workspaces::latest_checkpoint(&mut *read, row.id).await?;
            let direct_integration = if row.kind == WorkspaceKind::Main {
                let newest_run = match changesets.first() {
                    Some(newest) => checks::runs_of_changeset(&mut *read, newest.id)
                        .await?
                        .into_iter()
                        .next(),
                    None => None,
                };
                Some(DirectIntegration::after(newest_run.as_ref()))
            } else {
                None
            };
            let task_title = row
                .task
                .map(|task| {
                    titles
                        .get(&task)
                        .cloned()
                        .ok_or(StoreError::Corrupt("workspaces.task_id"))
                })
                .transpose()?;
            waiting.push(WaitingWorkspace {
                workspace: WorkspaceView::from(row),
                task_title,
                checkpoint,
                changesets,
                direct_integration,
            });
        }
        Ok(waiting)
    }
}
