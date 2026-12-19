use std::collections::BTreeMap;

use fold_core::{AreaName, MilestoneId, TaskId, TaskStatus, TaskTitle};
use sqlx::SqliteConnection;

use crate::StoreError;

/// What an adoption preview shows of one task.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct AdoptionRow {
    pub task: TaskId,
    pub title: TaskTitle,
    pub status: TaskStatus,
    pub area: Option<AreaName>,
    /// The task whose checklist links this task, the lowest number when several do.
    pub parent: Option<TaskId>,
    pub feature: bool,
    pub archived: bool,
    /// The milestone whose receipt names the task.
    pub milestone: Option<MilestoneId>,
    /// Any receipt names the task: a milestone's, or a stand-alone plan's that a person decided. A task has at most one receipt.
    pub receipted: bool,
    pub open_proposal: bool,
    /// An unreleased implementation claim, stale or not.
    pub live_claim: bool,
    /// The cost of the turns on the task or its proposals that no milestone owns; an adoption leaves them so.
    pub unowned_cost_micro_usd: u64,
}

/// Every task with what an adoption preview needs of it, in task order.
pub async fn rows(conn: &mut SqliteConnection) -> Result<Vec<AdoptionRow>, StoreError> {
    let costs: BTreeMap<i64, i64> = sqlx::query!(
        r#"SELECT COALESCE(x.task_id, p.task_id) AS "task!: i64", SUM(x.cost_micro_usd) AS "cost!: i64"
           FROM worker_turns x LEFT JOIN proposals p ON p.id = x.proposal_id
           WHERE x.owner_task_number IS NULL AND COALESCE(x.task_id, p.task_id) IS NOT NULL
           GROUP BY COALESCE(x.task_id, p.task_id)"#
    )
    .fetch_all(&mut *conn)
    .await?
    .into_iter()
    .map(|row| (row.task, row.cost))
    .collect();
    let rows = sqlx::query!(
        r#"SELECT t.id, t.number, t.title, t.status, t.archived_at IS NOT NULL AS "archived!: bool",
                  t.feature AS "feature!: bool",
                  (SELECT pt.number FROM checklist_items i JOIN checklists c ON c.id = i.checklist_id
                   JOIN tasks pt ON pt.id = c.task_id
                   WHERE i.linked_task_id = t.id ORDER BY pt.number LIMIT 1) AS "parent?: i64",
                  (SELECT a.name FROM task_labels l JOIN areas a ON a.label_id = l.label_id
                   WHERE l.task_id = t.id ORDER BY a.name LIMIT 1) AS "area?: String",
                  (SELECT d.milestone_number FROM plan_candidate_tasks r
                   JOIN plan_decisions d ON d.name = r.name AND d.version = r.version
                   WHERE r.task_number = t.number) AS "milestone?: i64",
                  EXISTS (SELECT 1 FROM plan_candidate_tasks r WHERE r.task_number = t.number) AS "receipted!: bool",
                  EXISTS (SELECT 1 FROM proposals p WHERE p.task_id = t.id AND p.state = 'open') AS "open_proposal!: bool",
                  EXISTS (SELECT 1 FROM claims c
                          WHERE c.task_id = t.id AND c.kind = 'implementation' AND c.released_at IS NULL) AS "live_claim!: bool"
           FROM tasks t ORDER BY t.number"#
    )
    .fetch_all(conn)
    .await?;
    rows.into_iter()
        .map(|row| {
            let task = task_id(row.number)?;
            Ok(AdoptionRow {
                task,
                title: TaskTitle::parse(&row.title)
                    .map_err(|_| StoreError::Corrupt("tasks.title"))?,
                status: row
                    .status
                    .parse()
                    .map_err(|_| StoreError::Corrupt("tasks.status"))?,
                area: row
                    .area
                    .map(|name| AreaName::parse(&name))
                    .transpose()
                    .map_err(|_| StoreError::Corrupt("areas.name"))?,
                parent: row.parent.map(task_id).transpose()?,
                feature: row.feature,
                archived: row.archived,
                milestone: row
                    .milestone
                    .map(|number| {
                        MilestoneId::try_from_db(number)
                            .ok_or(StoreError::Corrupt("plan_decisions.milestone_number"))
                    })
                    .transpose()?,
                receipted: row.receipted,
                open_proposal: row.open_proposal,
                live_claim: row.live_claim,
                unowned_cost_micro_usd: u64::try_from(costs.get(&row.id).copied().unwrap_or(0))
                    .map_err(|_| StoreError::Corrupt("worker_turns.cost_micro_usd"))?,
            })
        })
        .collect()
}

fn task_id(number: i64) -> Result<TaskId, StoreError> {
    TaskId::try_from_db(number).ok_or(StoreError::Corrupt("tasks.number"))
}

/// Whether the receipt of a stand-alone plan that a person decided names `task`. Such a task can join no milestone, since a task has one receipt.
pub async fn standalone_receipt(
    conn: &mut SqliteConnection,
    task: TaskId,
) -> Result<bool, StoreError> {
    let number = task.to_db();
    Ok(sqlx::query_scalar!(
        r#"SELECT EXISTS (
               SELECT 1 FROM plan_candidate_tasks r
               JOIN plan_decisions d ON d.name = r.name AND d.version = r.version
               WHERE r.task_number = ? AND d.milestone_number IS NULL
           ) AS "receipted!: bool""#,
        number
    )
    .fetch_one(conn)
    .await?)
}
