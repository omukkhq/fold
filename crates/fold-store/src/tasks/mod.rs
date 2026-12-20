use std::collections::{BTreeMap, HashSet};

use fold_core::reviews::HumanReviewMark;
use fold_core::{
    EventActor, HoldMark, HoldReason, HumanName, LabelColor, LabelName, TaskDescription, TaskId,
    TaskKind, TaskStatus, TaskTitle, Timestamp,
};
use sqlx::{SqliteConnection, SqliteExecutor, SqlitePool};

use crate::columns::time as timestamp;
use crate::error::StoreError;
use crate::store::WriteTx;

pub mod adoption;
pub mod candidates;
pub mod checklists;
pub mod claims;
pub mod completions;
mod dependencies;
pub mod evidence;
pub mod flow_tests;
pub mod goal_controls;
pub mod goals;
mod hold;
mod human_review;
pub mod knowledge;
pub mod moves;
mod overlap;
pub mod plans;
mod ready;
mod recompute;
mod removal;
pub mod reopens;
pub mod reports;
pub mod requests;
mod views;

pub use dependencies::{
    EdgeRow, delete_edge, dependent_edges, edges, edges_conn, edges_of, fetch_edge, insert_edge,
    needs_transitively, prerequisite_statuses,
};
pub use hold::{WaitingTask, clear_hold, held_tasks, ready_human_tasks, set_hold};
pub use human_review::{
    MarkedProposal, clear_human_review, marked_open_proposals, set_human_review,
};
pub use overlap::{OverlapFacts, expected_paths, overlap_facts, set_expected_paths};
pub use ready::{HeldTodoRow, ReadyRow, ReadySnapshot, held_todo, ready_snapshot};
pub use recompute::{LoadedFacts, feature_facts, load_facts, write_cache};
pub use removal::{
    TaskHistory, delete, delete_edges_touching, delete_linked_items, history, linked_item_owners,
    set_archived,
};
pub use views::{
    BoardSnapshot, ChecklistCounts, TaskRef, WorkspaceTimes, board_snapshot, live_workspace,
    status_counts, task_refs,
};

/// A task as stored. The row id stays inside this crate; callers address a task by its public number.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TaskRow {
    pub id: TaskId,
    pub title: TaskTitle,
    pub description: TaskDescription,
    pub created_by: String,
    pub created_at: Timestamp,
    pub updated_at: Timestamp,
    pub archived_at: Option<Timestamp>,
    pub human_review: Option<HumanReviewMark>,
    pub status: TaskStatus,
    pub blocked: bool,
    pub kind: TaskKind,
    /// `None` while the task is not on hold.
    pub hold: Option<HoldMark>,
    /// The model the task asks its worker to use; `None` follows the area, role and default model.
    pub model: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LabelRow {
    pub name: LabelName,
    pub color: LabelColor,
    pub created_at: Timestamp,
}

/// The values of a new task. `status` and `blocked` take the column defaults.
#[derive(Debug, Clone)]
pub struct NewTask<'a> {
    pub number: TaskId,
    pub title: &'a TaskTitle,
    pub description: &'a TaskDescription,
    pub created_by: &'a str,
    pub kind: TaskKind,
    pub now: Timestamp,
}

struct RawTask {
    number: i64,
    title: String,
    description: String,
    created_by: String,
    created_at: i64,
    updated_at: i64,
    archived_at: Option<i64>,
    human_review: bool,
    human_reviewer: Option<String>,
    human_review_reason: Option<String>,
    human_review_set_by: Option<String>,
    status: String,
    blocked: bool,
    kind: String,
    hold_reason: Option<String>,
    hold_set_by: Option<String>,
    hold_set_at: Option<i64>,
    model: Option<String>,
}

/// The columns of [`RawTask`], followed by the tail of each read: every task row maps the same way.
macro_rules! select_tasks {
    ($tail:literal $(, $arg:expr)* $(,)?) => {
        sqlx::query_as!(
            RawTask,
            r#"SELECT number, title, description, created_by, created_at, updated_at, archived_at,
                      human_review AS "human_review: bool", human_reviewer, human_review_reason,
                      human_review_set_by, status, blocked AS "blocked: bool", kind,
                      hold_reason, hold_set_by, hold_set_at, model
               FROM tasks
               "# + $tail
            $(, $arg)*
        )
    };
}

impl RawTask {
    fn into_row(self) -> Result<TaskRow, StoreError> {
        Ok(TaskRow {
            id: TaskId::try_from_db(self.number).ok_or(StoreError::Corrupt("tasks.number"))?,
            title: TaskTitle::parse(&self.title).map_err(|_| StoreError::Corrupt("tasks.title"))?,
            description: TaskDescription::new(self.description),
            created_by: self.created_by,
            created_at: timestamp(self.created_at, "tasks.created_at")?,
            updated_at: timestamp(self.updated_at, "tasks.updated_at")?,
            archived_at: self
                .archived_at
                .map(|millis| timestamp(millis, "tasks.archived_at"))
                .transpose()?,
            human_review: mark(
                self.human_review,
                self.human_reviewer,
                self.human_review_reason,
                self.human_review_set_by,
            )?,
            status: self
                .status
                .parse()
                .map_err(|_| StoreError::Corrupt("tasks.status"))?,
            blocked: self.blocked,
            kind: self
                .kind
                .parse()
                .map_err(|_| StoreError::Corrupt("tasks.kind"))?,
            hold: hold_mark(self.hold_reason, self.hold_set_by, self.hold_set_at)?,
            model: self.model,
        })
    }
}

/// The mark the three `hold_*` columns hold. A trigger keeps them all set or all null.
fn hold_mark(
    reason: Option<String>,
    set_by: Option<String>,
    set_at: Option<i64>,
) -> Result<Option<HoldMark>, StoreError> {
    let Some(reason) = reason else {
        return Ok(None);
    };
    let reason =
        HoldReason::parse(&reason).map_err(|_| StoreError::Corrupt("tasks.hold_reason"))?;
    let set_by = set_by
        .and_then(|actor| EventActor::parse(&actor).ok())
        .ok_or(StoreError::Corrupt("tasks.hold_set_by"))?;
    let set_at = timestamp(
        set_at.ok_or(StoreError::Corrupt("tasks.hold_set_at"))?,
        "tasks.hold_set_at",
    )?;
    Ok(Some(HoldMark {
        reason,
        set_by,
        set_at,
    }))
}

/// The mark the four `human_review` columns hold. A mark that is on always has a reason and a setter; the columns of a mark that is off are ignored.
pub(crate) fn mark(
    on: bool,
    reviewer: Option<String>,
    reason: Option<String>,
    set_by: Option<String>,
) -> Result<Option<HumanReviewMark>, StoreError> {
    if !on {
        return Ok(None);
    }
    let reviewer = reviewer
        .map(|name| HumanName::parse(&name))
        .transpose()
        .map_err(|_| StoreError::Corrupt("tasks.human_reviewer"))?;
    let reason = reason.ok_or(StoreError::Corrupt("tasks.human_review_reason"))?;
    let set_by = set_by
        .and_then(|actor| EventActor::parse(&actor).ok())
        .ok_or(StoreError::Corrupt("tasks.human_review_set_by"))?;
    Ok(Some(HumanReviewMark {
        reviewer,
        reason,
        set_by,
    }))
}

fn label_row(name: &str, color: &str, created_at: i64) -> Result<LabelRow, StoreError> {
    Ok(LabelRow {
        name: LabelName::parse(name).map_err(|_| StoreError::Corrupt("labels.name"))?,
        color: color
            .parse()
            .map_err(|_| StoreError::Corrupt("labels.color"))?,
        created_at: timestamp(created_at, "labels.created_at")?,
    })
}

/// Inserts a task at `status = backlog`, `blocked = 0`. A number that already exists fails on `tasks.number`.
pub async fn insert(tx: &mut WriteTx, task: &NewTask<'_>) -> Result<(), StoreError> {
    let number = task.number.to_db();
    let title = task.title.as_str();
    let description = task.description.as_str();
    let kind = task.kind.as_str();
    let now = task.now.as_millis();
    sqlx::query!(
        "INSERT INTO tasks (number, title, description, created_by, kind, created_at, updated_at)
         VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?6)",
        number,
        title,
        description,
        task.created_by,
        kind,
        now
    )
    .execute(tx.conn())
    .await?;
    Ok(())
}

/// Replaces the title and the description and stamps `updated_at`. The task must exist.
pub async fn update_text(
    tx: &mut WriteTx,
    task: TaskId,
    title: &TaskTitle,
    description: &TaskDescription,
    now: Timestamp,
) -> Result<(), StoreError> {
    let number = task.to_db();
    let title = title.as_str();
    let description = description.as_str();
    let now = now.as_millis();
    let result = sqlx::query!(
        "UPDATE tasks SET title = ?2, description = ?3, updated_at = ?4 WHERE number = ?1",
        number,
        title,
        description,
        now
    )
    .execute(tx.conn())
    .await?;
    expect_one(result.rows_affected())
}

/// Marks a task created in this transaction as the sync task of `remote_commit`. A trigger keeps the commit once it is set.
pub async fn set_remote_commit(
    tx: &mut WriteTx,
    task: TaskId,
    remote_commit: &str,
) -> Result<(), StoreError> {
    let number = task.to_db();
    let result = sqlx::query!(
        "UPDATE tasks SET remote_commit = ?2 WHERE number = ?1",
        number,
        remote_commit
    )
    .execute(tx.conn())
    .await?;
    expect_one(result.rows_affected())
}

/// The remote commit a sync task resolves; `None` for every other task.
pub async fn remote_commit(
    executor: impl SqliteExecutor<'_>,
    task: TaskId,
) -> Result<Option<String>, StoreError> {
    let number = task.to_db();
    let commit = sqlx::query_scalar!("SELECT remote_commit FROM tasks WHERE number = ?", number)
        .fetch_optional(executor)
        .await?;
    Ok(commit.flatten())
}

/// The newest sync task of `remote_commit` that is neither Done nor archived.
pub async fn open_sync_task(
    executor: impl SqliteExecutor<'_>,
    remote_commit: &str,
) -> Result<Option<TaskId>, StoreError> {
    let number = sqlx::query_scalar!(
        r#"SELECT number AS "number!: i64" FROM tasks
           WHERE remote_commit = ? AND archived_at IS NULL AND status != 'done'
           ORDER BY number DESC
           LIMIT 1"#,
        remote_commit
    )
    .fetch_optional(executor)
    .await?;
    number
        .map(|number| TaskId::try_from_db(number).ok_or(StoreError::Corrupt("tasks.number")))
        .transpose()
}

/// Stamps `updated_at` without changing anything else.
pub async fn touch(tx: &mut WriteTx, task: TaskId, now: Timestamp) -> Result<(), StoreError> {
    let number = task.to_db();
    let now = now.as_millis();
    let result = sqlx::query!(
        "UPDATE tasks SET updated_at = ?2 WHERE number = ?1",
        number,
        now
    )
    .execute(tx.conn())
    .await?;
    expect_one(result.rows_affected())
}

/// Sets the task's model, or clears it with `None`, and stamps `updated_at`. The task must exist.
pub async fn set_model(
    tx: &mut WriteTx,
    task: TaskId,
    model: Option<&str>,
    now: Timestamp,
) -> Result<(), StoreError> {
    let number = task.to_db();
    let now = now.as_millis();
    let result = sqlx::query!(
        "UPDATE tasks SET model = ?2, updated_at = ?3 WHERE number = ?1",
        number,
        model,
        now
    )
    .execute(tx.conn())
    .await?;
    expect_one(result.rows_affected())
}

/// Marks the task as a feature parent, or clears the mark, and stamps `updated_at`. The task must exist. The caller runs recompute in the same transaction, because the mark changes the container rule.
pub async fn set_feature(
    tx: &mut WriteTx,
    task: TaskId,
    feature: bool,
    now: Timestamp,
) -> Result<(), StoreError> {
    let number = task.to_db();
    let now = now.as_millis();
    let result = sqlx::query!(
        "UPDATE tasks SET feature = ?2, updated_at = ?3 WHERE number = ?1",
        number,
        feature,
        now
    )
    .execute(tx.conn())
    .await?;
    expect_one(result.rows_affected())
}

fn expect_one(affected: u64) -> Result<(), StoreError> {
    if affected == 1 {
        Ok(())
    } else {
        Err(StoreError::Invalid("the task does not exist"))
    }
}

pub async fn get_by_number(pool: &SqlitePool, task: TaskId) -> Result<Option<TaskRow>, StoreError> {
    let mut conn = pool.acquire().await?;
    fetch(&mut conn, task).await
}

/// The same read on the writer's connection, so a command sees its own uncommitted changes.
pub async fn fetch(
    conn: &mut SqliteConnection,
    task: TaskId,
) -> Result<Option<TaskRow>, StoreError> {
    let number = task.to_db();
    select_tasks!("WHERE number = ?", number)
        .fetch_optional(conn)
        .await?
        .map(RawTask::into_row)
        .transpose()
}

/// Tasks in number order. Archived tasks are left out unless `include_archived`.
pub async fn list(pool: &SqlitePool, include_archived: bool) -> Result<Vec<TaskRow>, StoreError> {
    let mut conn = pool.acquire().await?;
    list_conn(&mut conn, include_archived).await
}

/// The same read on the given connection, so a caller reads it inside its transaction.
pub async fn list_conn(
    conn: &mut SqliteConnection,
    include_archived: bool,
) -> Result<Vec<TaskRow>, StoreError> {
    select_tasks!(
        "WHERE ?1 OR archived_at IS NULL ORDER BY number",
        include_archived
    )
    .fetch_all(conn)
    .await?
    .into_iter()
    .map(RawTask::into_row)
    .collect()
}

/// Inserts a label. A name that exists fails on `labels.name`.
pub async fn insert_label(
    tx: &mut WriteTx,
    name: &LabelName,
    color: LabelColor,
    now: Timestamp,
) -> Result<(), StoreError> {
    let name = name.as_str();
    let color = color.as_str();
    let now = now.as_millis();
    sqlx::query!(
        "INSERT INTO labels (name, color, created_at) VALUES (?, ?, ?)",
        name,
        color,
        now
    )
    .execute(tx.conn())
    .await?;
    Ok(())
}

/// The names in `names` that no label carries, in the given order.
pub async fn missing_labels(
    conn: &mut SqliteConnection,
    names: &[LabelName],
) -> Result<Vec<LabelName>, StoreError> {
    let list = name_list(names)?;
    let known: HashSet<String> = sqlx::query_scalar!(
        r#"SELECT name FROM labels WHERE name IN (SELECT value FROM json_each(?))"#,
        list
    )
    .fetch_all(conn)
    .await?
    .into_iter()
    .collect();
    Ok(names
        .iter()
        .filter(|name| !known.contains(name.as_str()))
        .cloned()
        .collect())
}

fn name_list(names: &[LabelName]) -> Result<String, StoreError> {
    serde_json::to_string(&names.iter().map(LabelName::as_str).collect::<Vec<_>>())
        .map_err(|_| StoreError::Invalid("label names"))
}

/// Makes the label set of `task` exactly `names`. Every name must exist.
pub async fn replace_labels(
    tx: &mut WriteTx,
    task: TaskId,
    names: &[LabelName],
) -> Result<(), StoreError> {
    let number = task.to_db();
    sqlx::query!(
        "DELETE FROM task_labels WHERE task_id = (SELECT id FROM tasks WHERE number = ?)",
        number
    )
    .execute(tx.conn())
    .await?;
    let list = name_list(names)?;
    sqlx::query!(
        "INSERT OR IGNORE INTO task_labels (task_id, label_id)
         SELECT t.id, l.id FROM tasks t, labels l
         WHERE t.number = ? AND l.name IN (SELECT value FROM json_each(?))",
        number,
        list
    )
    .execute(tx.conn())
    .await?;
    Ok(())
}

/// The labels of `task` in name order.
pub async fn labels_for(pool: &SqlitePool, task: TaskId) -> Result<Vec<LabelRow>, StoreError> {
    let mut conn = pool.acquire().await?;
    labels_for_conn(&mut conn, task).await
}

pub async fn labels_for_conn(
    conn: &mut SqliteConnection,
    task: TaskId,
) -> Result<Vec<LabelRow>, StoreError> {
    let number = task.to_db();
    let rows = sqlx::query!(
        "SELECT l.name, l.color, l.created_at
         FROM task_labels tl
         JOIN tasks t ON t.id = tl.task_id
         JOIN labels l ON l.id = tl.label_id
         WHERE t.number = ?
         ORDER BY l.name",
        number
    )
    .fetch_all(conn)
    .await?;
    rows.into_iter()
        .map(|row| label_row(&row.name, &row.color, row.created_at))
        .collect()
}

/// The labels of every task by task, each list in name order; archived tasks only when `include_archived`. One read serves a whole list of tasks.
pub async fn labels_by_task(
    conn: &mut SqliteConnection,
    include_archived: bool,
) -> Result<BTreeMap<TaskId, Vec<LabelRow>>, StoreError> {
    let rows = sqlx::query!(
        r#"SELECT t.number AS "number!: i64", l.name, l.color, l.created_at
           FROM task_labels tl
           JOIN tasks t ON t.id = tl.task_id
           JOIN labels l ON l.id = tl.label_id
           WHERE ?1 OR t.archived_at IS NULL
           ORDER BY t.number, l.name"#,
        include_archived
    )
    .fetch_all(conn)
    .await?;
    let mut labels: BTreeMap<TaskId, Vec<LabelRow>> = BTreeMap::new();
    for row in rows {
        let task = TaskId::try_from_db(row.number).ok_or(StoreError::Corrupt("tasks.number"))?;
        labels
            .entry(task)
            .or_default()
            .push(label_row(&row.name, &row.color, row.created_at)?);
    }
    Ok(labels)
}

/// Every label in name order.
pub async fn list_labels(pool: &SqlitePool) -> Result<Vec<LabelRow>, StoreError> {
    let rows = sqlx::query!("SELECT name, color, created_at FROM labels ORDER BY name")
        .fetch_all(pool)
        .await?;
    rows.into_iter()
        .map(|row| label_row(&row.name, &row.color, row.created_at))
        .collect()
}
