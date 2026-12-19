use std::collections::BTreeMap;

use fold_core::dag::Dag;
use fold_core::readiness::{Candidate, ready_order, unblock_count};
use fold_core::{AreaName, TaskId, TaskTitle, Timestamp};
use fold_store::tasks;

use crate::services::agents::named_area;

use super::{LabelView, TaskError, TaskService, label_view};

/// One task an agent can claim now. `unblocks` is how many direct dependents only this task holds back.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ReadyTask {
    pub id: TaskId,
    pub title: TaskTitle,
    pub labels: Vec<LabelView>,
    pub unblocks: usize,
    pub created_at: Timestamp,
}

impl TaskService {
    /// The Todo tasks that are not archived, that no one holds an implementation claim on and that no paused or cancelled goal holds, the one that frees the most tasks first, then the oldest, then the lowest number.
    pub async fn ready(&self) -> Result<Vec<ReadyTask>, TaskError> {
        self.ready_in(None).await
    }

    /// [`TaskService::ready`], or only the tasks that carry the label of the area `area` when it is given; an unknown area is `area_not_found`.
    pub async fn ready_in(&self, area: Option<&AreaName>) -> Result<Vec<ReadyTask>, TaskError> {
        let label = match area {
            Some(name) => Some(
                named_area::<TaskError>(self.store.read(), name)
                    .await?
                    .label,
            ),
            None => None,
        };
        let snapshot = tasks::ready_snapshot(self.store.read()).await?;
        let held = {
            let mut conn = self
                .store
                .read()
                .acquire()
                .await
                .map_err(fold_store::StoreError::from)?;
            super::held_tasks(&mut conn).await?
        };
        let dag = Dag::from_edges(snapshot.edges);
        let mut rows: Vec<(usize, tasks::ReadyRow)> = snapshot
            .candidates
            .into_iter()
            .filter(|row| {
                !held.contains_key(&row.id)
                    && label
                        .as_ref()
                        .is_none_or(|label| row.labels.iter().any(|own| own.name == *label))
            })
            .map(|row| (unblock_count(row.id, &dag, &snapshot.statuses), row))
            .collect();
        let candidates: Vec<Candidate> = rows
            .iter()
            .map(|(unblocks, row)| Candidate {
                task: row.id,
                unblock_count: *unblocks,
                created_at: row.created_at,
            })
            .collect();
        let rank: BTreeMap<TaskId, usize> = ready_order(&candidates)
            .into_iter()
            .enumerate()
            .map(|(rank, task)| (task, rank))
            .collect();
        rows.sort_by_key(|(_, row)| rank.get(&row.id).copied());
        Ok(rows
            .into_iter()
            .map(|(unblocks, row)| ReadyTask {
                id: row.id,
                title: row.title,
                labels: row.labels.into_iter().map(label_view).collect(),
                unblocks,
                created_at: row.created_at,
            })
            .collect())
    }
}
