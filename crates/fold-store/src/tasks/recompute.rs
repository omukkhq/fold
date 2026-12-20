use std::collections::BTreeMap;

use fold_core::container::{
    ChildCompletion, ContainerFacts, FlowOriginFact, FlowTestFact, ItemFact,
};
use fold_core::status::{ProposalFact, TaskFacts, TaskStatus, completion_stands};
use fold_core::{RevisionId, TaskId, TaskKind};
use sqlx::SqliteConnection;

use crate::columns::{count, optional_time};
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
    /// The standing completion came from the container rule, regardless of whether a new test could certify it today.
    pub completed_by_children: bool,
    pub container: ContainerFacts,
}

#[derive(Default)]
struct ChecklistFacts {
    items: Vec<ItemFact>,
    newest_completion_at: Option<i64>,
}

/// Read task and proposal facts with the prerequisite statuses this connection sees. For a feature, include each linked child's current completion and successful integration revision, plus the capture of the latest verdict. Unknown numbers are left out; the result is in number order.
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
    let mut checklists: BTreeMap<i64, ChecklistFacts> = BTreeMap::new();
    let item_rows = sqlx::query!(
        r#"SELECT t.number AS "task!: i64",
                  i.done_at IS NOT NULL AS "ticked!: bool",
                  l.status AS "child_status?: String",
                  d.created_at AS "completed_at?: i64",
                  CASE WHEN d.integration_id IS NULL OR r.id IS NOT NULL THEN d.id END AS "completion?: i64",
                  r.number AS "revision?: i64"
           FROM checklist_items i
           JOIN checklists c ON c.id = i.checklist_id
           JOIN tasks t ON t.id = c.task_id
           LEFT JOIN tasks l ON l.id = i.linked_task_id
           LEFT JOIN completions d ON t.feature = 1 AND l.id IS NOT NULL
              AND d.id = (SELECT MAX(id) FROM completions WHERE task_id = l.id)
              AND NOT EXISTS (SELECT 1 FROM task_reopens WHERE completion_id = d.id)
           LEFT JOIN integrations g ON g.id = d.integration_id AND g.result = 'succeeded'
           LEFT JOIN revisions r ON r.id = g.revision_id
           WHERE t.number IN (SELECT value FROM json_each(?1))
           ORDER BY t.number, c.position, i.position"#,
        numbers
    )
    .fetch_all(&mut *conn)
    .await?;
    for row in item_rows {
        let checklist = checklists.entry(row.task).or_default();
        checklist.newest_completion_at = checklist.newest_completion_at.max(row.completed_at);
        let fact = match row.child_status {
            None => ItemFact::Step { ticked: row.ticked },
            Some(status) => {
                let revision = row.revision.map(revision).transpose()?;
                ItemFact::Linked {
                    child_done: parse_status(&status)? == TaskStatus::Done,
                    completion: row
                        .completion
                        .map(|order| ChildCompletion { order, revision }),
                }
            }
        };
        checklist.items.push(fact);
    }
    let rows = sqlx::query!(
        r#"SELECT t.number AS "number!: i64",
                  t.status,
                  t.blocked AS "blocked: bool",
                  t.archived_at IS NOT NULL AS "archived!: bool",
                  t.kind,
                  t.feature AS "feature: bool",
                  f.passed AS "flow_test_passed?: bool",
                  capture.id AS "capture?: i64",
                  capture.completion_id AS "boundary?: i64",
                  tested.number AS "revision?: i64",
                  (SELECT COUNT(*) FROM completions c WHERE c.task_id = t.id) AS "completions!: i64",
                  (SELECT COUNT(*) FROM task_reopens r WHERE r.task_id = t.id) AS "reopens!: i64",
                  (SELECT c.kind = 'children' FROM completions c WHERE c.task_id = t.id
                   ORDER BY c.id DESC LIMIT 1) AS "last_by_children?: bool",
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
           LEFT JOIN flow_tests f ON f.id = (SELECT MAX(id) FROM flow_tests WHERE task_id = t.id)
           LEFT JOIN flow_test_origins o ON o.origin = f.origin
           LEFT JOIN flow_test_captures capture ON capture.id = o.capture_id
           LEFT JOIN revisions tested ON tested.id = capture.revision_id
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
            let checklist = checklists.remove(&row.number).unwrap_or_default();
            let origin = match (row.capture, row.revision) {
                (Some(order), Some(number)) => Some(FlowOriginFact {
                    order,
                    revision: revision(number)?,
                    completion: row.boundary,
                }),
                _ => None,
            };
            let newest_flow_test = row
                .flow_test_passed
                .map(|passed| FlowTestFact { passed, origin });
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
                completed_by_children: completed && row.last_by_children == Some(true),
                container: ContainerFacts {
                    items: checklist.items,
                    ever_had_workspace: row.ever_had_workspace,
                    completed,
                    archived: row.archived,
                    human_task: kind == TaskKind::Human,
                    feature: row.feature,
                    newest_child_completion: optional_time(
                        checklist.newest_completion_at,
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

pub(super) fn revision(number: i64) -> Result<RevisionId, StoreError> {
    RevisionId::try_from_db(number).ok_or(StoreError::Corrupt("revisions.number"))
}

fn parse_status(text: &str) -> Result<TaskStatus, StoreError> {
    text.parse()
        .map_err(|_| StoreError::Corrupt("tasks.status"))
}
