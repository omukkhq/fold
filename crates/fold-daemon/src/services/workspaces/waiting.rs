use std::collections::BTreeMap;

use fold_core::reviews::checks::RunState;
use fold_core::{ChangesetId, CheckRunId, TaskId, TaskTitle};
use fold_store::reviews::checks::{self, CheckRunRow};
use fold_store::workspaces::{self, Changeset, Checkpoint, WorkspaceKind};
use fold_store::{SqliteConnection, StoreError, tasks};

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

/// Where the direct integration of a changeset of the main workspace stands, read from the stored runs of its integration checks and the live queued mark of its submits. A conflicting merge stores no run and ends its submit, so it shows as `None`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DirectIntegration {
    /// No submit of the changeset is queued, and no integration run of it runs now or failed last.
    None,
    /// A submit of the changeset waits for its integration turn or its merge, and no integration run of it runs: the mark lives only in memory, so a restart ends it.
    Queued,
    /// The integration checks of the changeset run now.
    Running { check_run: CheckRunId },
    /// The newest integration run of the changeset failed its checks.
    ChecksFailed { check_run: CheckRunId },
}

impl DirectIntegration {
    /// The state after the newest run of the changeset's integration checks and whether a submit of it is `queued`. A running run wins over the mark. The mark wins over a run that ended, because a submit releases its mark only once its own run is stored, so a run that ended while a mark lives belongs to an earlier submit. A run that passed, or that stopped without a verdict on the change (fold's own fault, a cancel, a daemon stop), leaves the changeset waiting for a new submit.
    fn after(newest: Option<&CheckRunRow>, queued: bool) -> Self {
        match newest {
            Some(run) if run.state == RunState::Running => Self::Running { check_run: run.id },
            _ if queued => Self::Queued,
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
                Some(match changesets.first() {
                    Some(newest) => self.direct_integration(&mut read, newest.id).await?,
                    None => DirectIntegration::None,
                })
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

    /// The newest changeset of the live main workspace while a submit of it waits for its integration turn or its merge, as [`DirectIntegration::Queued`]; `None` otherwise.
    pub(crate) async fn queued_direct_change(&self) -> Result<Option<Changeset>, WorkspaceError> {
        let mut read = self
            .store
            .read()
            .acquire()
            .await
            .map_err(StoreError::from)?;
        let Some(main) = workspaces::live_main_workspace(&mut *read).await? else {
            return Ok(None);
        };
        let Some(newest) = workspaces::list_changesets(&mut *read, main.id)
            .await?
            .pop()
        else {
            return Ok(None);
        };
        let state = self.direct_integration(&mut read, newest.id).await?;
        Ok((state == DirectIntegration::Queued).then_some(newest))
    }

    /// Where the direct integration of `changeset` stands.
    async fn direct_integration(
        &self,
        read: &mut SqliteConnection,
        changeset: ChangesetId,
    ) -> Result<DirectIntegration, StoreError> {
        // The mark is read before the runs: a submit releases it only after its run is stored, so the run read after a released mark is there.
        let queued = self
            .live
            .as_ref()
            .is_some_and(|live| live.direct_queued(changeset));
        let newest_run = checks::runs_of_changeset(&mut *read, changeset)
            .await?
            .into_iter()
            .next();
        Ok(DirectIntegration::after(newest_run.as_ref(), queued))
    }
}
