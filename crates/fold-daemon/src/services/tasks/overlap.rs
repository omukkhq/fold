use std::collections::BTreeSet;

use fold_core::TaskId;
use fold_core::tasks::overlap::{
    ConflictReport, HISTORY_PROPOSALS, OverlapWarning, conflict_report, overlap_warning,
};
use fold_store::{StoreError, tasks};

use super::{TaskError, TaskService};

impl TaskService {
    /// The overlap warning of each task of `assigned` that has expected paths a live assignment of another task touches: by that task's expected paths, the changed files of its open proposal's newest version or the conflicts of its live workspace. The tasks of `assigned` never warn of each other, as one worker builds them. A warning is a scheduling preference for the starter: it never refuses, orders or locks work. Stored rows only, in task order.
    pub async fn overlap_warnings(
        &self,
        assigned: &[TaskId],
    ) -> Result<Vec<OverlapWarning>, TaskError> {
        let mut conn = self
            .store
            .read()
            .acquire()
            .await
            .map_err(StoreError::from)?;
        let mut expected = Vec::new();
        for task in assigned.iter().collect::<BTreeSet<_>>() {
            let paths = tasks::expected_paths(&mut conn, *task).await?;
            if !paths.is_empty() {
                expected.push((*task, paths));
            }
        }
        drop(conn);
        if expected.is_empty() {
            return Ok(Vec::new());
        }
        let mut facts = tasks::overlap_facts(self.store.read(), HISTORY_PROPOSALS).await?;
        facts
            .live
            .retain(|assignment| !assigned.contains(&assignment.task));
        Ok(expected
            .into_iter()
            .filter_map(|(task, paths)| overlap_warning(task, &paths, &facts.live, &facts.history))
            .collect())
    }

    /// The project's read-only conflict report over the newest [`HISTORY_PROPOSALS`] proposals: conflicted integrations by file against how often each file changed, the versions that only resolved a conflict, the wait from claim to integration, and the live assignments that touch the same paths now. Stored rows only; no file content.
    pub async fn conflict_report(&self) -> Result<ConflictReport, TaskError> {
        let facts = tasks::overlap_facts(self.store.read(), HISTORY_PROPOSALS).await?;
        Ok(conflict_report(&facts.history, &facts.live))
    }
}
