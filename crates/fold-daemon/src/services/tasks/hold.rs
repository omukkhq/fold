use fold_core::events::types;
use fold_core::{
    Actor, FoldError, HoldMark, HoldReason, LabelName, NewEvent, PolicyDenied, TaskId, TaskKind,
    TaskStatus, codes, policy, policy::Starter, policy::TaskStart,
};
use fold_store::tasks::{self, TaskRow, claims};
use fold_store::{WriteTx, reviews, workspaces};
use serde_json::json;

use super::{TaskDetail, TaskError, TaskService, TaskView, areas_of, task_not_found};
use crate::services::agents::starter_of;
use crate::services::events::EventBuffer;

/// The hold mark, which the board shows as On hold. Each command is one write transaction that appends `task.hold_set` or `task.hold_cleared`; neither runs `recompute`, because the hold never changes a status, but a new hold takes the task out of a review plan that waits for it.
impl TaskService {
    /// Puts a task that no agent has started on hold with `reason`, or changes the reason of its hold, by a human, the main agent or the lead of an area whose label the task carries. A task with a claim, a live task workspace or an open proposal, or one past Todo, is refused with `task_hold_denied` and the detail reason `started`. The same reason again changes nothing and appends no event. While the hold is on, `get_ready_tasks` leaves the task out, a claim is refused and no lead starts a task worker for it.
    pub async fn set_hold(
        &self,
        actor: &Actor,
        task: TaskId,
        reason: &str,
    ) -> Result<TaskView, TaskError> {
        let reason = HoldReason::parse(reason).map_err(|error| {
            FoldError::from(error)
                .with_details([("field", json!("reason"))])
                .with_hint("say in a line or two why the task must wait for a person")
        })?;
        let now = self.clock.now();
        let mut buffer = EventBuffer::new();
        self.store
            .write(async |tx| {
                let row = tasks::fetch(tx.conn(), task)
                    .await?
                    .ok_or_else(|| task_not_found(task))?;
                let starter = starter_of(tx, actor).await?;
                let labels = labels_of(tx, task).await?;
                let areas = areas_of(tx, &labels).await?;
                policy::can_set_hold(&starter, &areas).map_err(|denied| refusal(denied, task))?;
                if let Some(closed) = closed(&row, true) {
                    return Err(closed);
                }
                let start = TaskStart {
                    status: row.status,
                    claimed: claims::unreleased_for_task(tx.conn(), task)
                        .await?
                        .is_some(),
                    workspace: workspaces::live_task_workspace(tx.conn(), task)
                        .await?
                        .is_some(),
                    open_proposal: reviews::open_for_task(tx.conn(), task).await?.is_some(),
                };
                policy::can_hold_task(&start).map_err(|denied| {
                    TaskError::from(FoldError::from(denied).with_details([
                        ("task", json!(task.to_string())),
                        ("reason", json!("started")),
                    ]))
                })?;
                if row.hold.as_ref().is_some_and(|hold| hold.reason == reason) {
                    return Ok(());
                }
                let mark = HoldMark {
                    reason: reason.clone(),
                    set_by: actor.event_actor(),
                    set_at: now,
                };
                tasks::set_hold(tx, task, &mark, now).await?;
                let event = NewEvent::new(types::TASK_HOLD_SET, actor.event_actor())?
                    .task(task)
                    .data(json!({"reason": mark.reason.as_str()}))?;
                buffer.append(tx, &event, now).await?;
                crate::services::reviews::settle_plans(tx, &mut buffer, now).await?;
                Ok::<_, TaskError>(())
            })
            .await?;
        self.bus.publish(buffer);
        self.get(task).await
    }

    /// Takes a task off hold, by a human or the main agent. The event keeps the reason the hold had. A task without a hold changes nothing.
    pub async fn clear_hold(&self, actor: &Actor, task: TaskId) -> Result<TaskView, TaskError> {
        let now = self.clock.now();
        let mut buffer = EventBuffer::new();
        self.store
            .write(async |tx| {
                let row = tasks::fetch(tx.conn(), task)
                    .await?
                    .ok_or_else(|| task_not_found(task))?;
                let starter = starter_of(tx, actor).await?;
                policy::can_clear_hold(&starter).map_err(|denied| refusal(denied, task))?;
                if let Some(closed) = closed(&row, false) {
                    return Err(closed);
                }
                let Some(previous) = row.hold else {
                    return Ok(());
                };
                tasks::clear_hold(tx, task, now).await?;
                let event = NewEvent::new(types::TASK_HOLD_CLEARED, actor.event_actor())?
                    .task(task)
                    .data(json!({"reason": previous.reason.as_str()}))?;
                buffer.append(tx, &event, now).await?;
                Ok::<_, TaskError>(())
            })
            .await?;
        self.bus.publish(buffer);
        self.get(task).await
    }
}

/// What a named human may do now with the hold of a task, with the Done mark of a human task and with the two corrections of a task, as a task view offers it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct HumanTaskRights {
    pub set_hold: bool,
    pub clear_hold: bool,
    pub mark_done: bool,
    pub send_back: bool,
    pub reopen: bool,
}

/// The rights of a named human on `detail`; a request that names no human gets none. A human puts a task on hold when no agent has started it, takes the hold off a task that is not archived and marks a human task Done while it is open; `complete_task` still checks the prerequisites. A human sends a task back to To-do and reopens one when the checks of `back_to_todo` and `reopen_task` pass.
pub fn human_task_rights(detail: &TaskDetail, named_human: bool) -> HumanTaskRights {
    let open = detail.task.archived_at.is_none();
    HumanTaskRights {
        set_hold: named_human && detail.hold_allowed,
        clear_hold: named_human && open && detail.task.hold.is_some(),
        mark_done: named_human
            && open
            && detail.task.kind == TaskKind::Human
            && detail.task.status != TaskStatus::Done,
        send_back: named_human
            && policy::can_return_task_to_todo(&Starter::Human, None).is_ok()
            && detail.send_back_allowed,
        reopen: named_human
            && policy::can_reopen_human_task(&Starter::Human, None).is_ok()
            && detail.reopen_allowed,
    }
}

/// Refuses agent work on a human task with `task_needs_human` and on a task on hold with `task_on_hold`: a claim, a task workspace, a proposal or a task worker started for it. `None` for a task an agent may take. The reason of the hold stays out of the error; `get_task` shows it.
pub(crate) fn agent_refusal(row: &TaskRow) -> Option<FoldError> {
    let task = json!(row.id.to_string());
    if row.kind == TaskKind::Human {
        return Some(
            FoldError::new(
                codes::TASK_NEEDS_HUMAN,
                format!("{} is a human task: a person does it outside fold", row.id),
            )
            .with_details([("task", task)])
            .with_hint(
                "no agent works on a human task; a human or the main agent marks it Done; call get_ready_tasks for other work",
            ),
        );
    }
    let hold = row.hold.as_ref()?;
    Some(
        FoldError::new(
            codes::TASK_ON_HOLD,
            format!("{} is on hold and waits for a person", row.id),
        )
        .with_details([("task", task), ("set_by", json!(hold.set_by.as_str()))])
        .with_hint(
            "wait until a human or the main agent calls clear_hold; get_task shows the reason; call get_ready_tasks for other work",
        ),
    )
}

/// `task_closed` for an archived task, and with `done` for a Done one too.
fn closed(row: &TaskRow, done: bool) -> Option<TaskError> {
    let reason = if row.archived_at.is_some() {
        "archived"
    } else if done && row.status == TaskStatus::Done {
        "done"
    } else {
        return None;
    };
    Some(
        FoldError::new(codes::TASK_CLOSED, format!("{} is {reason}", row.id))
            .with_details([("reason", json!(reason))])
            .with_hint("a Done or archived task needs no hold")
            .into(),
    )
}

async fn labels_of(tx: &mut WriteTx, task: TaskId) -> Result<Vec<LabelName>, TaskError> {
    Ok(tasks::labels_for_conn(tx.conn(), task)
        .await?
        .into_iter()
        .map(|label| label.name)
        .collect())
}

/// The hint of a `set_hold` whose reason names a task: a hold waits only for a person, so work that waits for a task needs a dependency.
pub const HOLD_NAMES_TASK_HINT: &str = "a hold waits for a person, never for a task: to wait for the task the reason names, call add_dependency; a human or the main agent clears the hold";

/// Whether a hold reason names a task as `#T-<n>`, where `<n>` is a task number without a leading zero.
pub fn reason_names_task(reason: &str) -> bool {
    reason.match_indices("#T-").any(|(at, mark)| {
        let digits = &reason[at + mark.len()..];
        digits
            .chars()
            .next()
            .is_some_and(|first| first.is_ascii_digit() && first != '0')
    })
}

fn refusal(denied: PolicyDenied, task: TaskId) -> TaskError {
    FoldError::from(denied)
        .with_details([("task", json!(task.to_string()))])
        .into()
}

#[cfg(test)]
mod tests {
    use super::reason_names_task;

    #[test]
    fn a_reason_names_a_task_only_with_the_mark_and_a_number() {
        assert!(reason_names_task("Wait for #T-12 to land"));
        assert!(reason_names_task("#T-7"));
        assert!(reason_names_task("after the API (#T-3, #T-4)"));
        assert!(reason_names_task("T-0 first, then #T-9"));
        assert!(!reason_names_task("Wait for the app id"));
        assert!(!reason_names_task("Wait for T-12"));
        assert!(!reason_names_task("Wait for #T-"));
        assert!(!reason_names_task("Wait for #T-0"));
        assert!(!reason_names_task("Wait for #T-x"));
        assert!(!reason_names_task("Wait for #P-3"));
    }
}
