use fold_core::container::completes_by_children;
use fold_core::events::types;
use fold_core::policy::{self, UserWords};
use fold_core::tasks::reopen::{CodeReopen, ReopenReason, check_code_reopen};
use fold_core::{
    Actor, ChecklistItemId, FoldError, NewEvent, TaskDescription, TaskId, TaskKind, TaskStatus,
    Timestamp, codes,
};
use fold_store::tasks::checklists;
use fold_store::tasks::reopens::{self, Reopener};
use fold_store::{SqliteConnection, StoreError, WriteTx, agents, tasks};
use serde_json::json;

use super::watches::from_message;
use super::{TaskError, TaskPatch, TaskService, TaskView, recompute, task_not_found, update_in_tx};
use crate::services::agents::starter_of;
use crate::services::events::EventBuffer;
use crate::services::messages::tell_task_area_lead_in_tx;

/// What a caller gives to reopen a Done code task: the three parts of the reason and the corrected description, each as the caller wrote it. A part left out is refused by the reopen of a code task; a human task takes none of them.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct ReopenFields {
    pub defect: Option<String>,
    pub how_found: Option<String>,
    pub evidence: Option<String>,
    pub description: Option<String>,
}

impl ReopenFields {
    fn is_empty(&self) -> bool {
        self.defect.is_none()
            && self.how_found.is_none()
            && self.evidence.is_none()
            && self.description.is_none()
    }
}

impl TaskService {
    /// Reopens a Done task: in one transaction it writes the `task_reopens` row that reverses the task's newest completion, appends `task.reopened`, unticks the linked checklist items that point at the task, and recomputes the task and its dependents, so the task leaves Done and its dependents wait for it again. A human reopens any such task; the main agent only with the user's `words` (`policy::can_reopen_task`), which the row and the event keep.
    ///
    /// A Done code task (a kind other than human) reopens only with `fields`: the reason (defect, how found, evidence) and the corrected description. `check_code_reopen` refuses a missing reason part (`task_reopen_reason_missing`), a description that changes no text outside its Decisions section (`task_reopen_description_unchanged`) and one without a new dated entry that has a source (`task_reopen_decision_missing`). The same transaction stores the reason in the reopen row and the description on the task (`task.updated`), and when the task is ready again it tells the lead of its area, else the main agent, so a task worker can start on it; the old completion, integration and proposal stay in history, and the next proposal of the task is allowed. A human task takes no `fields`: any of them is refused with `invalid_request`.
    ///
    /// A task that is not Done is refused with `task_not_done`, and an archived task with `task_closed`. A linked child of a Done task is refused with `task_closed` and `details.reason` `done_parent`, and nothing changes: the container rule completed the parent with the child, and a Done task's checklists are locked. A parent whose children are all Done is refused with `task_closed` and `details.reason` `completed_by_children`, and nothing changes: the container rule would complete it again in the same transaction.
    pub async fn reopen_task(
        &self,
        actor: &Actor,
        task: TaskId,
        words: Option<&UserWords>,
        fields: &ReopenFields,
    ) -> Result<TaskView, TaskError> {
        let now = self.clock.now();
        let mut buffer = EventBuffer::new();
        self.store
            .write(async |tx| reopen_in_tx(tx, &mut buffer, actor, task, words, fields, now).await)
            .await?;
        self.bus.publish(buffer);
        self.get(task).await
    }
}

async fn reopen_in_tx(
    tx: &mut WriteTx,
    buffer: &mut EventBuffer,
    actor: &Actor,
    task: TaskId,
    words: Option<&UserWords>,
    fields: &ReopenFields,
    now: Timestamp,
) -> Result<(), TaskError> {
    let starter = starter_of(tx, actor).await?;
    policy::can_reopen_task(&starter, words).map_err(FoldError::from)?;
    let open_items = items_a_reopen_unticks(tx.conn(), task).await?;
    let row = tasks::fetch(tx.conn(), task)
        .await?
        .ok_or_else(|| task_not_found(task))?;
    let reason = reopen_reason(&row, fields)?;
    let by = match actor {
        Actor::Human { name } => Reopener::Human(name),
        Actor::Agent(agent) => {
            let id = agents::find_agent(tx.conn(), &agent.agent)
                .await?
                .ok_or(StoreError::Corrupt("agents.name"))?
                .id;
            let words = words.ok_or(StoreError::Invalid(
                "an agent reopens only with the user's words",
            ))?;
            Reopener::Agent { id, words }
        }
        Actor::System => return Err(StoreError::Invalid("the system reopens no task").into()),
    };
    if reason.is_some() {
        let patch = TaskPatch {
            description: fields.description.clone().map(TaskDescription::new),
            ..TaskPatch::default()
        };
        update_in_tx(tx, buffer, actor, task, &patch, now).await?;
    }
    reopens::insert(tx, task, by, reason.as_ref(), now).await?;
    let mut data = json!({});
    if let Some(words) = words {
        data["user_words"] = json!(words.as_str());
    }
    let event = NewEvent::new(types::TASK_REOPENED, actor.event_actor())?
        .task(task)
        .data(data)?;
    buffer.append(tx, &event, now).await?;
    for (owner, item) in open_items {
        let ticked = checklists::fetch_item(tx.conn(), item)
            .await?
            .is_some_and(|row| row.done_at.is_some());
        if !ticked {
            continue;
        }
        checklists::set_done(tx, item, None).await?;
        let event = NewEvent::new(types::CHECKLIST_ITEM_UPDATED, actor.event_actor())?
            .task(owner)
            .data(json!({"item": item.to_string(), "fields": ["done"]}))?;
        buffer.append(tx, &event, now).await?;
    }
    buffer.extend(recompute(tx, &[task], now).await?.events);
    if reason.is_some() {
        let ready = tasks::fetch(tx.conn(), task)
            .await?
            .is_some_and(|row| row.status == TaskStatus::Todo);
        if ready {
            let text = format!(
                "{task} was reopened because its integrated work has a defect, and its description is corrected. It is ready again: start a task worker for it, and read its new description and Decisions with get_task."
            );
            tell_task_area_lead_in_tx(tx, buffer, task, text, now)
                .await
                .map_err(from_message)?;
        }
    }
    Ok(())
}

/// The reason of the reopen of `row`: `None` for a human task, which takes no `fields`, else what `check_code_reopen` returns for them against the task's current description.
fn reopen_reason(
    row: &tasks::TaskRow,
    fields: &ReopenFields,
) -> Result<Option<ReopenReason>, TaskError> {
    if row.kind == TaskKind::Human {
        if fields.is_empty() {
            return Ok(None);
        }
        return Err(FoldError::new(
            codes::INVALID_REQUEST,
            format!(
                "{} is a human task, which reopens without a reason or a description",
                row.id
            ),
        )
        .with_details([("reason", json!("fields_for_human_task"))])
        .with_hint("call reopen_task with only the task, and user_words for the main agent")
        .into());
    }
    let new_description = fields
        .description
        .as_deref()
        .unwrap_or(row.description.as_str());
    let reason = check_code_reopen(&CodeReopen {
        defect: fields.defect.as_deref().unwrap_or_default(),
        how_found: fields.how_found.as_deref().unwrap_or_default(),
        evidence: fields.evidence.as_deref().unwrap_or_default(),
        current_description: row.description.as_str(),
        new_description,
    })
    .map_err(FoldError::from)?;
    Ok(Some(reason))
}

/// The linked checklist items that point at `task`, each with its owner, which a reopen unticks, or the refusal of the reopen: `task_not_found`, `task_closed` for an archived task, `task_not_done` for an open one, `task_closed` with `details.reason` `done_parent` for a linked child of a Done task, and `task_closed` with `details.reason` `completed_by_children` for a task that the container rule would complete again in the reopen's own recompute, because its children are still Done.
pub(super) async fn items_a_reopen_unticks(
    conn: &mut SqliteConnection,
    task: TaskId,
) -> Result<Vec<(TaskId, ChecklistItemId)>, TaskError> {
    let row = tasks::fetch(&mut *conn, task)
        .await?
        .ok_or_else(|| task_not_found(task))?;
    if row.archived_at.is_some() {
        return Err(FoldError::new(codes::TASK_CLOSED, format!("{task} is archived"))
            .with_details([("reason", json!("archived")), ("task", json!(task))])
            .with_hint("an archived task does not reopen; create a new task for the work with create_task")
            .into());
    }
    policy::can_reopen_task_of(row.status).map_err(|denied| {
        FoldError::from(denied).with_details([
            ("task", json!(task)),
            ("kind", json!(row.kind.as_str())),
            ("status", json!(row.status.as_str())),
        ])
    })?;
    let owners = tasks::linked_item_owners(&mut *conn, task).await?;
    for (owner, _) in &owners {
        let owner = *owner;
        let parent = tasks::fetch(&mut *conn, owner)
            .await?
            .ok_or(StoreError::Corrupt("checklists.task_id"))?;
        if parent.status == TaskStatus::Done {
            return Err(FoldError::new(
                codes::TASK_CLOSED,
                format!("{owner} is done and its checklist links {task}"),
            )
            .with_details([
                ("reason", json!("done_parent")),
                ("task", json!(task)),
                ("parent", json!(owner)),
            ])
            .with_hint("the parent is Done with this task; create a new task for the missing work with create_task")
            .into());
        }
    }
    let mut container = tasks::load_facts(&mut *conn, &[task])
        .await?
        .pop()
        .ok_or_else(|| task_not_found(task))?
        .container;
    container.completed = false;
    if completes_by_children(&container) {
        return Err(FoldError::new(
            codes::TASK_CLOSED,
            format!("{task} is done by its children, which are all done"),
        )
        .with_details([("reason", json!("completed_by_children")), ("task", json!(task))])
        .with_hint("the task's children did its work, so a reopen would complete it again; create a new task for the missing work with create_task")
        .into());
    }
    Ok(owners)
}
