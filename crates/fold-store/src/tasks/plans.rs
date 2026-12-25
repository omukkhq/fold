use std::collections::{BTreeMap, HashMap};

use fold_core::tasks::{PlanRef, PlannedChecklistItem, PlannedReview, PlannedTask};
use fold_core::{
    AgentName, HumanName, LabelName, TaskDescription, TaskId, TaskKind, TaskTitle, Timestamp,
};
use sqlx::{SqliteConnection, SqliteExecutor};

use crate::columns::{count, optional_time, time};
use crate::error::StoreError;
use crate::store::WriteTx;

/// A plan is a draft until it is published; a discarded draft is deleted.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PlanState {
    Drafting,
    Published,
}

impl PlanState {
    fn parse(text: &str) -> Result<Self, StoreError> {
        match text {
            "drafting" => Ok(Self::Drafting),
            "published" => Ok(Self::Published),
            _ => Err(StoreError::Corrupt("task_plans.state")),
        }
    }
}

/// Who writes a new plan: an agent by its row id or a human by name.
#[derive(Debug, Clone, Copy)]
pub enum NewPlanAuthor<'a> {
    Agent(i64),
    Human(&'a HumanName),
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum PlanAuthor {
    Agent(AgentName),
    Human(HumanName),
}

/// A plan as stored. `id` is the row id, which stays inside the daemon; people and agents name a plan by `name`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PlanRow {
    pub id: i64,
    pub name: String,
    pub author: PlanAuthor,
    pub summary: Option<String>,
    /// The user's word that approved the plan, with the time it was given; set on publication.
    pub approval: Option<(String, Timestamp)>,
    pub state: PlanState,
    pub created_at: Timestamp,
    pub updated_at: Timestamp,
    pub published_at: Option<Timestamp>,
}

/// What a publication stores on the plan record.
#[derive(Debug, Clone, Copy)]
pub struct Publication<'a> {
    pub summary: &'a str,
    pub approval: &'a str,
    pub approved_at: Timestamp,
    pub now: Timestamp,
}

/// Creates a draft plan. A name that any plan has, a draft or a published one, fails on `task_plans.name`.
pub async fn insert_draft(
    tx: &mut WriteTx,
    name: &str,
    author: NewPlanAuthor<'_>,
    summary: Option<&str>,
    now: Timestamp,
) -> Result<i64, StoreError> {
    let (agent, human) = match author {
        NewPlanAuthor::Agent(id) => (Some(id), None),
        NewPlanAuthor::Human(name) => (None, Some(name.as_str())),
    };
    let now = now.as_millis();
    let id = sqlx::query_scalar!(
        "INSERT INTO task_plans (name, author_agent_id, author_human, summary, created_at, updated_at)
         VALUES (?1, ?2, ?3, ?4, ?5, ?5)
         RETURNING id",
        name,
        agent,
        human,
        summary,
        now
    )
    .fetch_one(tx.conn())
    .await?;
    Ok(id)
}

struct RawPlan {
    id: i64,
    name: String,
    agent: Option<String>,
    author_human: Option<String>,
    summary: Option<String>,
    approval: Option<String>,
    approved_at: Option<i64>,
    state: String,
    created_at: i64,
    updated_at: i64,
    published_at: Option<i64>,
}

/// The columns of [`RawPlan`] with the author agent's name, followed by the tail of each read.
macro_rules! select_plans {
    ($tail:literal $(, $arg:expr)* $(,)?) => {
        sqlx::query_as!(
            RawPlan,
            r#"SELECT p.id, p.name, a.name AS "agent?: String", p.author_human, p.summary,
                      p.approval, p.approved_at, p.state, p.created_at, p.updated_at, p.published_at
               FROM task_plans p
               LEFT JOIN agents a ON a.id = p.author_agent_id "# + $tail
            $(, $arg)*
        )
    };
}

fn plan_row(raw: RawPlan) -> Result<PlanRow, StoreError> {
    let author = match (raw.agent, raw.author_human) {
        (Some(agent), None) => PlanAuthor::Agent(
            AgentName::parse(&agent)
                .map_err(|_| StoreError::Corrupt("task_plans.author_agent_id"))?,
        ),
        (None, Some(human)) => PlanAuthor::Human(
            HumanName::parse(&human).map_err(|_| StoreError::Corrupt("task_plans.author_human"))?,
        ),
        _ => return Err(StoreError::Corrupt("task_plans.author")),
    };
    let approval = match (raw.approval, raw.approved_at) {
        (Some(text), Some(at)) => Some((text, time(at, "task_plans.approved_at")?)),
        (None, None) => None,
        _ => return Err(StoreError::Corrupt("task_plans.approval")),
    };
    Ok(PlanRow {
        id: raw.id,
        name: raw.name,
        author,
        summary: raw.summary,
        approval,
        state: PlanState::parse(&raw.state)?,
        created_at: time(raw.created_at, "task_plans.created_at")?,
        updated_at: time(raw.updated_at, "task_plans.updated_at")?,
        published_at: optional_time(raw.published_at, "task_plans.published_at")?,
    })
}

pub async fn find_plan(
    executor: impl SqliteExecutor<'_>,
    name: &str,
) -> Result<Option<PlanRow>, StoreError> {
    select_plans!("WHERE p.name = ?", name)
        .fetch_optional(executor)
        .await?
        .map(plan_row)
        .transpose()
}

/// Every plan, drafts and published records, oldest first.
pub async fn list_plans(executor: impl SqliteExecutor<'_>) -> Result<Vec<PlanRow>, StoreError> {
    select_plans!("ORDER BY p.created_at, p.id")
        .fetch_all(executor)
        .await?
        .into_iter()
        .map(plan_row)
        .collect()
}

/// The published plan that created `task`, if any.
pub async fn plan_of_task(
    executor: impl SqliteExecutor<'_>,
    task: TaskId,
) -> Result<Option<PlanRow>, StoreError> {
    let number = task.to_db();
    select_plans!(
        "WHERE p.id = (SELECT plan_id FROM task_plan_tasks WHERE task_number = ?)",
        number
    )
    .fetch_optional(executor)
    .await?
    .map(plan_row)
    .transpose()
}

async fn require_drafting(tx: &mut WriteTx, plan: i64) -> Result<(), StoreError> {
    let state = sqlx::query_scalar!("SELECT state FROM task_plans WHERE id = ?", plan)
        .fetch_optional(tx.conn())
        .await?;
    match state.as_deref() {
        Some("drafting") => Ok(()),
        Some(_) => Err(StoreError::Invalid("the plan is published, not a draft")),
        None => Err(StoreError::Invalid("the plan does not exist")),
    }
}

/// Appends a part to a draft: its tasks follow the draft's tasks in order, with their needs, labels, checklist items and the model `models` gives by key. Only a draft takes tasks; a key the draft already has fails on `task_plan_draft_tasks.plan_id, task_plan_draft_tasks.key`.
pub async fn add_draft_tasks(
    tx: &mut WriteTx,
    plan: i64,
    tasks: &[PlannedTask],
    models: &BTreeMap<String, String>,
    now: Timestamp,
) -> Result<(), StoreError> {
    require_drafting(tx, plan).await?;
    let last = sqlx::query_scalar!(
        r#"SELECT COALESCE(MAX(position), 0) AS "last!: i64" FROM task_plan_draft_tasks WHERE plan_id = ?"#,
        plan
    )
    .fetch_one(tx.conn())
    .await?;
    let now_millis = now.as_millis();
    for (position, task) in (last + 1..).zip(tasks) {
        let title = task.title.as_str();
        let description = task.description.as_str();
        let kind = task.kind.as_str();
        let (parent_key, parent_number) = split_ref(task.parent.as_ref());
        let human_review = task.human_review.is_some();
        let reviewer = task
            .human_review
            .as_ref()
            .and_then(|review| review.reviewer.as_ref())
            .map(HumanName::as_str);
        let reason = task
            .human_review
            .as_ref()
            .map(|review| review.reason.as_str());
        let hold = task.hold.as_deref();
        let model = models.get(&task.key).map(String::as_str);
        let id = sqlx::query_scalar!(
            "INSERT INTO task_plan_draft_tasks
                 (plan_id, key, position, title, description, kind, parent_key, parent_task_number,
                  human_review, human_reviewer, human_review_reason, hold_reason, main_approves, feature, model, created_at)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12, ?13, ?14, ?15, ?16)
             RETURNING id",
            plan,
            task.key,
            position,
            title,
            description,
            kind,
            parent_key,
            parent_number,
            human_review,
            reviewer,
            reason,
            hold,
            task.main_approves,
            task.feature,
            model,
            now_millis
        )
        .fetch_one(tx.conn())
        .await?;
        for (place, reference) in (1_i64..).zip(&task.needs) {
            let (key, number) = split_ref(Some(reference));
            sqlx::query!(
                "INSERT INTO task_plan_draft_needs (draft_task_id, position, needs_key, needs_task_number)
                 VALUES (?1, ?2, ?3, ?4)",
                id,
                place,
                key,
                number
            )
            .execute(tx.conn())
            .await?;
        }
        for (place, label) in (1_i64..).zip(&task.labels) {
            let label = label.as_str();
            sqlx::query!(
                "INSERT INTO task_plan_draft_labels (draft_task_id, position, label) VALUES (?1, ?2, ?3)",
                id,
                place,
                label
            )
            .execute(tx.conn())
            .await?;
        }
        for (place, item) in (1_i64..).zip(&task.checklist) {
            sqlx::query!(
                "INSERT INTO task_plan_draft_checklist_items (draft_task_id, position, text, checklist)
                 VALUES (?1, ?2, ?3, ?4)",
                id,
                place,
                item.text,
                item.checklist
            )
            .execute(tx.conn())
            .await?;
        }
    }
    sqlx::query!(
        "UPDATE task_plans SET updated_at = ?2 WHERE id = ?1",
        plan,
        now_millis
    )
    .execute(tx.conn())
    .await?;
    Ok(())
}

fn split_ref(reference: Option<&PlanRef>) -> (Option<&str>, Option<i64>) {
    match reference {
        Some(PlanRef::Key(key)) => (Some(key.as_str()), None),
        Some(PlanRef::Existing(id)) => (None, Some(id.to_db())),
        None => (None, None),
    }
}

fn join_ref(
    key: Option<String>,
    number: Option<i64>,
    column: &'static str,
) -> Result<Option<PlanRef>, StoreError> {
    match (key, number) {
        (Some(key), None) => Ok(Some(PlanRef::Key(key))),
        (None, Some(number)) => {
            let number: u32 = count(number, column)?;
            let id = TaskId::from_number(number).ok_or(StoreError::Corrupt(column))?;
            Ok(Some(PlanRef::Existing(id)))
        }
        (None, None) => Ok(None),
        (Some(_), Some(_)) => Err(StoreError::Corrupt(column)),
    }
}

/// The tasks of a draft in the order its parts added them, each as it was planned.
pub async fn draft_tasks(
    conn: &mut SqliteConnection,
    plan: i64,
) -> Result<Vec<PlannedTask>, StoreError> {
    let mut needs: HashMap<i64, Vec<PlanRef>> = HashMap::new();
    for row in sqlx::query!(
        "SELECT n.draft_task_id, n.needs_key, n.needs_task_number
         FROM task_plan_draft_needs n
         JOIN task_plan_draft_tasks t ON t.id = n.draft_task_id
         WHERE t.plan_id = ?
         ORDER BY n.draft_task_id, n.position",
        plan
    )
    .fetch_all(&mut *conn)
    .await?
    {
        if let Some(reference) = join_ref(
            row.needs_key,
            row.needs_task_number,
            "task_plan_draft_needs.needs",
        )? {
            needs.entry(row.draft_task_id).or_default().push(reference);
        }
    }
    let mut labels: HashMap<i64, Vec<LabelName>> = HashMap::new();
    for row in sqlx::query!(
        "SELECT l.draft_task_id, l.label
         FROM task_plan_draft_labels l
         JOIN task_plan_draft_tasks t ON t.id = l.draft_task_id
         WHERE t.plan_id = ?
         ORDER BY l.draft_task_id, l.position",
        plan
    )
    .fetch_all(&mut *conn)
    .await?
    {
        let label = LabelName::parse(&row.label)
            .map_err(|_| StoreError::Corrupt("task_plan_draft_labels.label"))?;
        labels.entry(row.draft_task_id).or_default().push(label);
    }
    let mut checklist: HashMap<i64, Vec<PlannedChecklistItem>> = HashMap::new();
    for row in sqlx::query!(
        "SELECT c.draft_task_id, c.text, c.checklist
         FROM task_plan_draft_checklist_items c
         JOIN task_plan_draft_tasks t ON t.id = c.draft_task_id
         WHERE t.plan_id = ?
         ORDER BY c.draft_task_id, c.position",
        plan
    )
    .fetch_all(&mut *conn)
    .await?
    {
        checklist
            .entry(row.draft_task_id)
            .or_default()
            .push(PlannedChecklistItem {
                text: row.text,
                checklist: row.checklist,
            });
    }
    let rows = sqlx::query!(
        r#"SELECT id, key, title, description, kind, parent_key, parent_task_number,
                  human_review AS "human_review: bool", human_reviewer, human_review_reason,
                  hold_reason, main_approves AS "main_approves: bool",
                  feature AS "feature: bool"
           FROM task_plan_draft_tasks
           WHERE plan_id = ?
           ORDER BY position"#,
        plan
    )
    .fetch_all(&mut *conn)
    .await?;
    rows.into_iter()
        .map(|row| {
            let human_review = match (row.human_review, row.human_review_reason) {
                (true, Some(reason)) => Some(PlannedReview {
                    reviewer: row
                        .human_reviewer
                        .map(|name| HumanName::parse(&name))
                        .transpose()
                        .map_err(|_| StoreError::Corrupt("task_plan_draft_tasks.human_reviewer"))?,
                    reason,
                }),
                (false, None) => None,
                _ => return Err(StoreError::Corrupt("task_plan_draft_tasks.human_review")),
            };
            Ok(PlannedTask {
                title: TaskTitle::parse(&row.title)
                    .map_err(|_| StoreError::Corrupt("task_plan_draft_tasks.title"))?,
                description: TaskDescription::new(row.description),
                labels: labels.remove(&row.id).unwrap_or_default(),
                kind: TaskKind::parse(&row.kind)
                    .ok_or(StoreError::Corrupt("task_plan_draft_tasks.kind"))?,
                needs: needs.remove(&row.id).unwrap_or_default(),
                parent: join_ref(
                    row.parent_key,
                    row.parent_task_number,
                    "task_plan_draft_tasks.parent",
                )?,
                human_review,
                hold: row.hold_reason,
                checklist: checklist.remove(&row.id).unwrap_or_default(),
                main_approves: row.main_approves,
                feature: row.feature,
                expected_paths: Vec::new(),
                key: row.key,
            })
        })
        .collect()
}

/// The model of each task of a draft that names one, by its key.
pub async fn draft_models(
    conn: &mut SqliteConnection,
    plan: i64,
) -> Result<BTreeMap<String, String>, StoreError> {
    let rows = sqlx::query!(
        r#"SELECT key, model AS "model!: String"
           FROM task_plan_draft_tasks
           WHERE plan_id = ? AND model IS NOT NULL"#,
        plan
    )
    .fetch_all(&mut *conn)
    .await?;
    Ok(rows.into_iter().map(|row| (row.key, row.model)).collect())
}

async fn delete_draft_tasks(tx: &mut WriteTx, plan: i64) -> Result<(), StoreError> {
    sqlx::query!(
        "DELETE FROM task_plan_draft_needs
         WHERE draft_task_id IN (SELECT id FROM task_plan_draft_tasks WHERE plan_id = ?)",
        plan
    )
    .execute(tx.conn())
    .await?;
    sqlx::query!(
        "DELETE FROM task_plan_draft_labels
         WHERE draft_task_id IN (SELECT id FROM task_plan_draft_tasks WHERE plan_id = ?)",
        plan
    )
    .execute(tx.conn())
    .await?;
    sqlx::query!(
        "DELETE FROM task_plan_draft_checklist_items
         WHERE draft_task_id IN (SELECT id FROM task_plan_draft_tasks WHERE plan_id = ?)",
        plan
    )
    .execute(tx.conn())
    .await?;
    sqlx::query!("DELETE FROM task_plan_draft_tasks WHERE plan_id = ?", plan)
        .execute(tx.conn())
        .await?;
    Ok(())
}

/// Deletes a draft with all its tasks, which frees its name. A published plan stays.
pub async fn discard_draft(tx: &mut WriteTx, plan: i64) -> Result<(), StoreError> {
    require_drafting(tx, plan).await?;
    delete_draft_tasks(tx, plan).await?;
    sqlx::query!("DELETE FROM task_plans WHERE id = ?", plan)
        .execute(tx.conn())
        .await?;
    Ok(())
}

/// Turns a draft into the published record: stores the summary and the approval, links each created task by its key, and deletes the draft's planned tasks, which now exist as tasks. The caller creates the tasks in the same transaction.
pub async fn publish(
    tx: &mut WriteTx,
    plan: i64,
    publication: &Publication<'_>,
    created: &[(String, TaskId)],
) -> Result<(), StoreError> {
    require_drafting(tx, plan).await?;
    let approved_at = publication.approved_at.as_millis();
    let now = publication.now.as_millis();
    sqlx::query!(
        "UPDATE task_plans
         SET state = 'published', summary = ?2, approval = ?3, approved_at = ?4,
             published_at = ?5, updated_at = ?5
         WHERE id = ?1",
        plan,
        publication.summary,
        publication.approval,
        approved_at,
        now
    )
    .execute(tx.conn())
    .await?;
    delete_draft_tasks(tx, plan).await?;
    for (key, task) in created {
        let number = task.to_db();
        sqlx::query!(
            "INSERT INTO task_plan_tasks (plan_id, task_number, key, created_at) VALUES (?1, ?2, ?3, ?4)",
            plan,
            number,
            key,
            now
        )
        .execute(tx.conn())
        .await?;
    }
    Ok(())
}

/// The tasks a published plan created, each with its key, in the order the plan created them. A task deleted since is left out.
pub async fn plan_tasks(
    executor: impl SqliteExecutor<'_>,
    plan: i64,
) -> Result<Vec<(String, TaskId)>, StoreError> {
    sqlx::query!(
        r#"SELECT l.key, l.task_number
           FROM task_plan_tasks l
           JOIN tasks t ON t.number = l.task_number
           WHERE l.plan_id = ?
           ORDER BY l.id"#,
        plan
    )
    .fetch_all(executor)
    .await?
    .into_iter()
    .map(|row| {
        let number: u32 = count(row.task_number, "task_plan_tasks.task_number")?;
        let id = TaskId::from_number(number)
            .ok_or(StoreError::Corrupt("task_plan_tasks.task_number"))?;
        Ok((row.key, id))
    })
    .collect()
}
