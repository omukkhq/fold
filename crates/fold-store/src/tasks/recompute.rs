use std::collections::BTreeMap;

use fold_core::container::{ContainerFacts, FlowTestFact, ItemFact};
use fold_core::status::{ProposalFact, TaskFacts, TaskStatus, completion_stands};
use fold_core::{TaskId, TaskKind};
use sqlx::SqliteConnection;

use crate::columns::{count, optional_time, time};
use crate::error::StoreError;
use crate::store::WriteTx;

/// One task's stored cache next to the facts that decide it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LoadedFacts {
    pub task: TaskId,
    pub status: TaskStatus,
    pub blocked: bool,
    pub archived: bool,
    pub facts: TaskFacts,
    pub container: ContainerFacts,
}

/// Reads the facts of `ids` from the tables that hold them: the task's kind, completions and the reopens that reversed them, dependencies with the prerequisites' stored statuses, task workspaces, the unreleased implementation claim, the open report, the open proposal, its highest version and the latest verdict on that version, and for the container rule the checklist items with their linked children's stored statuses, whether a task workspace ever existed, the feature mark, the newest completion of a linked child and the newest flow test by row id. Reviews with the verdict `comment` are not verdicts and are skipped; among the rest the newest by `created_at`, then by row id, decides, whoever wrote it. Run on the writer's connection (`WriteTx::conn`) it sees the prerequisite statuses this transaction last wrote; on a read connection it sees the committed ones. Unknown numbers are left out; the result is in number order.
pub async fn load_facts(
    conn: &mut SqliteConnection,
    ids: &[TaskId],
) -> Result<Vec<LoadedFacts>, StoreError> {
    let numbers =
        serde_json::Value::from(ids.iter().map(|id| id.to_db()).collect::<Vec<i64>>()).to_string();
    let mut prerequisites: BTreeMap<i64, Vec<(TaskId, TaskStatus)>> = BTreeMap::new();
    let edges = sqlx::query!(
        r#"SELECT t.number AS "task!: i64", n.number AS "needs!: i64", n.status AS "status!: String"
           FROM dependencies d
           JOIN tasks t ON t.id = d.task_id
           JOIN tasks n ON n.id = d.needs_task_id
           WHERE t.number IN (SELECT value FROM json_each(?1))
           ORDER BY t.number, n.number"#,
        numbers
    )
    .fetch_all(&mut *conn)
    .await?;
    for edge in edges {
        let needs = TaskId::try_from_db(edge.needs).ok_or(StoreError::Corrupt("tasks.number"))?;
        prerequisites
            .entry(edge.task)
            .or_default()
            .push((needs, parse_status(&edge.status)?));
    }
    let mut items: BTreeMap<i64, Vec<ItemFact>> = BTreeMap::new();
    let item_rows = sqlx::query!(
        r#"SELECT t.number AS "task!: i64",
                  i.done_at IS NOT NULL AS "ticked!: bool",
                  l.status AS "child_status?: String"
           FROM checklist_items i
           JOIN checklists c ON c.id = i.checklist_id
           JOIN tasks t ON t.id = c.task_id
           LEFT JOIN tasks l ON l.id = i.linked_task_id
           WHERE t.number IN (SELECT value FROM json_each(?1))
           ORDER BY t.number, c.position, i.position"#,
        numbers
    )
    .fetch_all(&mut *conn)
    .await?;
    for row in item_rows {
        let fact = match row.child_status {
            None => ItemFact::Step { ticked: row.ticked },
            Some(status) => ItemFact::Linked {
                child_done: parse_status(&status)? == TaskStatus::Done,
            },
        };
        items.entry(row.task).or_default().push(fact);
    }
    let rows = sqlx::query!(
        r#"SELECT t.number AS "number!: i64",
                  t.status,
                  t.blocked AS "blocked: bool",
                  t.archived_at IS NOT NULL AS "archived!: bool",
                  t.kind,
                  t.feature AS "feature: bool",
                  (SELECT MAX(c.created_at)
                   FROM checklist_items i
                   JOIN checklists l ON l.id = i.checklist_id
                   JOIN completions c ON c.task_id = i.linked_task_id
                   WHERE l.task_id = t.id) AS "newest_child_completion?: i64",
                  (SELECT f.passed FROM flow_tests f WHERE f.task_id = t.id ORDER BY f.id DESC LIMIT 1) AS "flow_test_passed?: bool",
                  (SELECT f.created_at FROM flow_tests f WHERE f.task_id = t.id ORDER BY f.id DESC LIMIT 1) AS "flow_test_at?: i64",
                  (SELECT COUNT(*) FROM completions c WHERE c.task_id = t.id) AS "completions!: i64",
                  (SELECT COUNT(*) FROM task_reopens r WHERE r.task_id = t.id) AS "reopens!: i64",
                  EXISTS (
                      SELECT 1 FROM claims c
                      WHERE c.task_id = t.id AND c.kind = 'implementation' AND c.released_at IS NULL
                  ) AS "claimed!: bool",
                  EXISTS (
                      SELECT 1 FROM task_reports r WHERE r.task_id = t.id AND r.resolution IS NULL
                  ) AS "reported!: bool",
                  EXISTS (
                      SELECT 1 FROM workspaces w
                      WHERE w.task_id = t.id AND w.kind = 'task' AND w.state IN ('active', 'missing')
                  ) AS "active_workspace!: bool",
                  EXISTS (
                      SELECT 1 FROM workspaces w WHERE w.task_id = t.id AND w.kind = 'task'
                  ) AS "ever_had_workspace!: bool",
                  p.checks_failed AS "checks_failed?: bool",
                  (SELECT pv.verdict FROM proposal_verdicts pv WHERE pv.proposal_id = p.id) AS "verdict?: String"
           FROM tasks t
           LEFT JOIN proposals p ON p.task_id = t.id AND p.state = 'open'
           WHERE t.number IN (SELECT value FROM json_each(?1))
           ORDER BY t.number"#,
        numbers
    )
    .fetch_all(&mut *conn)
    .await?;
    rows.into_iter()
        .map(|row| {
            let proposal = match row.checks_failed {
                None => ProposalFact::None,
                Some(checks_failed) => ProposalFact::open(
                    row.verdict.as_deref() == Some("request_changes"),
                    checks_failed,
                ),
            };
            let kind = row
                .kind
                .parse::<TaskKind>()
                .map_err(|_| StoreError::Corrupt("tasks.kind"))?;
            let completed = completion_stands(
                count(row.completions, "completions.task_id")?,
                count(row.reopens, "task_reopens.task_id")?,
            );
            let newest_flow_test = match (row.flow_test_passed, row.flow_test_at) {
                (Some(passed), Some(at)) => Some(FlowTestFact {
                    passed,
                    at: time(at, "flow_tests.created_at")?,
                }),
                _ => None,
            };
            Ok(LoadedFacts {
                task: TaskId::try_from_db(row.number).ok_or(StoreError::Corrupt("tasks.number"))?,
                status: parse_status(&row.status)?,
                blocked: row.blocked,
                archived: row.archived,
                facts: TaskFacts {
                    kind,
                    completed,
                    proposal,
                    has_active_workspace: row.active_workspace,
                    claimed: row.claimed,
                    reported: row.reported,
                    prerequisites: prerequisites.remove(&row.number).unwrap_or_default(),
                },
                container: ContainerFacts {
                    items: items.remove(&row.number).unwrap_or_default(),
                    ever_had_workspace: row.ever_had_workspace,
                    completed,
                    archived: row.archived,
                    human_task: kind == TaskKind::Human,
                    feature: row.feature,
                    newest_child_completion: optional_time(
                        row.newest_child_completion,
                        "completions.created_at",
                    )?,
                    newest_flow_test,
                },
            })
        })
        .collect()
}

/// The facts of every feature parent, in number order, for the board: one query for their numbers, then the queries of [`load_facts`], so the count of queries is fixed whatever the number of tasks.
pub async fn feature_facts(conn: &mut SqliteConnection) -> Result<Vec<LoadedFacts>, StoreError> {
    let numbers = sqlx::query_scalar!(
        r#"SELECT number AS "number!: i64" FROM tasks WHERE feature = 1 ORDER BY number"#
    )
    .fetch_all(&mut *conn)
    .await?;
    let ids = numbers
        .into_iter()
        .map(|number| TaskId::try_from_db(number).ok_or(StoreError::Corrupt("tasks.number")))
        .collect::<Result<Vec<_>, _>>()?;
    if ids.is_empty() {
        return Ok(Vec::new());
    }
    load_facts(conn, &ids).await
}

/// Stores a calculated status and blocked flag. Recompute is the only caller: the two columns are a cache of `fold_core::status::calculate`, and any other writer would let the board disagree with the facts.
pub async fn write_cache(
    tx: &mut WriteTx,
    task: TaskId,
    status: TaskStatus,
    blocked: bool,
) -> Result<(), StoreError> {
    let number = task.to_db();
    let status = status.as_str();
    let result = sqlx::query!(
        "UPDATE tasks SET status = ?2, blocked = ?3 WHERE number = ?1",
        number,
        status,
        blocked
    )
    .execute(tx.conn())
    .await?;
    if result.rows_affected() == 1 {
        Ok(())
    } else {
        Err(StoreError::Invalid("the task does not exist"))
    }
}

fn parse_status(text: &str) -> Result<TaskStatus, StoreError> {
    text.parse()
        .map_err(|_| StoreError::Corrupt("tasks.status"))
}
