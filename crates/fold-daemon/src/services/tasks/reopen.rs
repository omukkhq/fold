use fold_core::events::types;
use fold_core::policy::{self, UserWords};
use fold_core::{
    Actor, ChecklistItemId, FoldError, NewEvent, TaskId, TaskKind, TaskStatus, Timestamp, codes,
};
use fold_store::tasks::checklists;
use fold_store::tasks::reopens::{self, Reopener};
use fold_store::{SqliteConnection, StoreError, WriteTx, agents, tasks};
use serde_json::json;

use super::{TaskError, TaskService, TaskView, recompute, task_not_found};
use crate::services::agents::starter_of;
use crate::services::events::EventBuffer;

impl TaskService {
    /// Reopens a Done human task that a person marked Done by mistake: in one transaction it writes the `task_reopens` row that reverses the task's newest completion, appends `task.reopened`, unticks the linked checklist items that point at the task, and recomputes the task and its dependents, so the task leaves Done and its dependents wait for it again. A human reopens any such task; the main agent only with the user's `words` (`policy::can_reopen_task`), which the row and the event keep. A task that is not Done is refused with `task_not_done`, and an archived task with `task_closed`. A linked child of a Done task is refused with `task_closed` and `details.reason` `done_parent`, and nothing changes: the container rule completed the parent with the child, and a Done task's checklists are locked. A Done task of another kind is refused with `task_kind_mismatch`: this call carries no reason, and the store refuses a reopen of a code task without one.
    pub async fn reopen_task(
        &self,
        actor: &Actor,
        task: TaskId,
        words: Option<&UserWords>,
    ) -> Result<TaskView, TaskError> {
        let now = self.clock.now();
        let mut buffer = EventBuffer::new();
        self.store
            .write(async |tx| reopen_in_tx(tx, &mut buffer, actor, task, words, now).await)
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
    now: Timestamp,
) -> Result<(), TaskError> {
    let starter = starter_of(tx, actor).await?;
    policy::can_reopen_task(&starter, words).map_err(FoldError::from)?;
    let open_items = items_a_reopen_unticks(tx.conn(), task).await?;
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
    reopens::insert(tx, task, by, None, now).await?;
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
    Ok(())
}

/// The linked checklist items that point at `task`, each with its owner, which a reopen unticks, or the refusal of the reopen: `task_not_found`, `task_closed` for an archived task, `task_not_done` for an open one, `task_closed` with `details.reason` `done_parent` for a linked child of a Done task, and `task_kind_mismatch` for a Done task that is not a human task.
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
    if row.kind != TaskKind::Human {
        return Err(FoldError::new(
            codes::TASK_KIND_MISMATCH,
            format!(
                "{task} is a {} task, and only a human task reopens through this call",
                row.kind.as_str()
            ),
        )
        .with_details([("task", json!(task)), ("kind", json!(row.kind.as_str()))])
        .with_hint("create a new task for the change with create_task")
        .into());
    }
    Ok(owners)
}
