use fold_core::events::types;
use fold_core::tasks::goal_control::Control;
use fold_core::tasks::goals::check_request_key;
use fold_core::tasks::milestones::check_order;
use fold_core::tasks::transfer::{TransferFacts, check_reason, check_transfer};
use fold_core::{Actor, FoldError, MilestoneId, NewEvent, TaskId, TaskStatus, codes, policy};
use fold_store::tasks::moves::{self, NewTransfer, OwnerRecord, Transfer};
use fold_store::tasks::{self as task_rows, candidates, goal_controls, goals};
use fold_store::{SqliteConnection, StoreError};
use serde::{Deserialize, Serialize};
use serde_json::json;
use utoipa::ToSchema;

use super::{TaskError, TaskService, tell_main_text};
use crate::services::agents::starter_of;
use crate::services::events::EventBuffer;

/// A person's move of a task from one milestone to another.
pub struct TransferCommand<'a> {
    pub task: TaskId,
    pub to: MilestoneId,
    pub reason: &'a str,
    pub request_key: &'a str,
}

/// A task's move to another milestone, as recorded. Turns recorded before it keep the milestone that owned the task then; later turns belong to `to`.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
pub struct TaskTransferView {
    pub task: String,
    /// The milestone that owned the task before the move.
    pub from: String,
    pub to: String,
    /// The goal of `to`.
    pub goal: String,
    /// The goal's active approved version at the move.
    pub goal_version: u32,
    /// The published revision of `to` when the task joined it.
    pub plan_revision: u32,
    /// The person who moved the task.
    pub by: String,
    pub reason: String,
    pub request_key: String,
    /// UTC milliseconds of the move.
    pub at: i64,
}

impl From<Transfer> for TaskTransferView {
    fn from(row: Transfer) -> Self {
        Self {
            task: row.task.to_string(),
            from: row.from.to_string(),
            to: row.to.to_string(),
            goal: row.goal.to_string(),
            goal_version: row.goal_version,
            plan_revision: row.plan_revision,
            by: row.actor,
            reason: row.reason,
            request_key: row.request_key,
            at: row.at.as_millis(),
        }
    }
}

/// One record of which milestone owned a task.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
pub struct OwnerRecordView {
    /// `receipt` (the milestone revision that created the task), `adoption` or `transfer`.
    pub kind: String,
    pub goal: String,
    pub goal_version: u32,
    pub milestone: String,
    /// The milestone's published revision when the task joined it.
    pub plan_revision: u32,
    /// The milestone revision that made a receipt or an adoption.
    #[schema(required = true)]
    pub plan: Option<String>,
    /// The milestone a transfer moved the task from.
    #[schema(required = true)]
    pub from: Option<String>,
    /// The person who moved the task, for a transfer.
    #[schema(required = true)]
    pub by: Option<String>,
    #[schema(required = true)]
    pub reason: Option<String>,
    /// UTC milliseconds of a transfer.
    #[schema(required = true)]
    pub at: Option<i64>,
}

impl From<OwnerRecord> for OwnerRecordView {
    fn from(record: OwnerRecord) -> Self {
        let transfer = record.transfer;
        Self {
            kind: record.kind.as_str().to_owned(),
            goal: record.goal.to_string(),
            goal_version: record.goal_version,
            milestone: record.milestone.to_string(),
            plan_revision: record.plan_revision,
            plan: record
                .plan
                .map(|(name, version)| format!("{name} v{version}")),
            from: transfer.as_ref().map(|t| t.from.to_string()),
            by: transfer.as_ref().map(|t| t.actor.clone()),
            reason: transfer.as_ref().map(|t| t.reason.clone()),
            at: transfer.map(|t| t.at.as_millis()),
        }
    }
}

/// Which milestone owns a task now and which owned it before, oldest first. A cancellation of the goal of the newest record released the task, so then no milestone owns it now and the history stays.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
pub struct TaskOwnershipView {
    pub task: String,
    /// The milestone that owns the task now.
    #[schema(required = true)]
    pub milestone: Option<String>,
    /// The goal of `milestone`.
    #[schema(required = true)]
    pub goal: Option<String>,
    pub records: Vec<OwnerRecordView>,
}

fn same(previous: &Transfer, command: &TransferCommand<'_>, reason: &str) -> bool {
    previous.task == command.task && previous.to == command.to && previous.reason == reason
}

/// The facts [`check_transfer`] decides on, read in the write.
async fn facts(
    conn: &mut SqliteConnection,
    task: TaskId,
    to: MilestoneId,
) -> Result<TransferFacts, TaskError> {
    let row = task_rows::fetch(conn, task)
        .await?
        .ok_or_else(|| super::super::task_missing(task))?;
    let owner = candidates::subject(conn, task)
        .await?
        .and_then(|subject| subject.owner);
    let Some((goal, _)) = goals::milestone_goal(conn, to).await? else {
        return Err(
            FoldError::new(codes::NOT_FOUND, format!("{to} does not exist"))
                .with_detail("milestone", json!(to))
                .with_hint("choose a milestone from milestone_ids of the goal's active version")
                .into(),
        );
    };
    let control = Control::after(
        goal_controls::latest(conn, goal)
            .await?
            .map(|latest| latest.action),
    );
    let active = goals::active_version(conn, goal).await?;
    let (in_version, achieved) = match active {
        Some(version) => {
            let version = goals::get(conn, goal, Some(version))
                .await?
                .ok_or(StoreError::Corrupt("goal_decisions.version"))?;
            let in_version = version.milestone_ids.values().any(|&id| id == to);
            let achieved = super::super::evidence::assessment(conn, &version)
                .await?
                .outcome
                .is_some();
            (in_version, achieved)
        }
        None => (false, false),
    };
    Ok(TransferFacts {
        task,
        owner,
        done: row.status == TaskStatus::Done,
        archived: row.archived_at.is_some(),
        to,
        target_goal: goal,
        target_control: control,
        target_active_version: active,
        target_in_version: in_version,
        target_achieved: achieved,
    })
}

/// The move keeps the order of the milestones in the task graph: the task joins the order of `to` in place of the order of the milestone it leaves.
async fn check_moved_order(
    conn: &mut SqliteConnection,
    task: TaskId,
    to: MilestoneId,
) -> Result<(), TaskError> {
    let needs = candidates::prerequisites(conn).await?;
    if needs.is_empty() {
        return Ok(());
    }
    let mut owners = candidates::owners(conn).await?;
    owners.retain(|(owned, _)| *owned != task);
    owners.push((task, to));
    let edges: Vec<(TaskId, TaskId)> = task_rows::edges_conn(conn)
        .await?
        .into_iter()
        .map(|edge| (edge.task, edge.needs))
        .collect();
    check_order(None, &[], &edges, &owners, &needs).map_err(|error| {
        error
            .with_hint(
                "move the task into a milestone whose order fits the milestones of the tasks it needs and that need it, or remove the dependency on the board",
            )
            .into()
    })
}

impl TaskService {
    /// A person moves an open task from the milestone that owns it to another milestone of an active goal version, in the same goal or another. The move is a record of its own: the earlier receipt or adoption stays as history, turns already recorded keep the owner they were recorded with, and later turns belong to the new milestone. Statuses, claims, workspaces and proposals stay as they are. A retry with the same key gives the same move.
    pub async fn transfer_task(
        &self,
        actor: &Actor,
        command: TransferCommand<'_>,
    ) -> Result<TaskTransferView, TaskError> {
        check_request_key(command.request_key)?;
        let reason = command.reason.trim();
        check_reason(reason)?;
        let author = actor.event_actor();
        let mut events = EventBuffer::new();
        let transfer = self
            .store
            .write(async |tx| {
                let starter = starter_of(tx, actor).await?;
                policy::can_transfer_task(&starter).map_err(FoldError::from)?;
                if let Some(previous) =
                    moves::transfer_receipt(tx.conn(), author.as_str(), command.request_key).await?
                {
                    if same(&previous, &command, reason) {
                        return Ok(previous);
                    }
                    return Err(FoldError::new(
                        codes::GOAL_REQUEST_CONFLICT,
                        "this request key already names another move of a task",
                    )
                    .with_details([
                        ("task", json!(previous.task)),
                        ("milestone", json!(previous.to)),
                    ])
                    .with_hint("use a new request key for a different move")
                    .into());
                }
                let now = self.clock.now();
                let facts = facts(tx.conn(), command.task, command.to).await?;
                let (from, goal_version) = check_transfer(&facts)?;
                check_moved_order(tx.conn(), command.task, command.to).await?;
                let plan_revision = candidates::revision(tx.conn(), command.to).await?;
                let transfer = moves::insert_transfer(
                    tx,
                    &NewTransfer {
                        task: command.task,
                        from,
                        to: command.to,
                        goal_version,
                        plan_revision,
                        actor: author.as_str(),
                        reason,
                        request_key: command.request_key,
                        now,
                    },
                )
                .await?;
                let event = NewEvent::new(types::MILESTONE_TASK_TRANSFERRED, author.clone())?
                    .task(command.task)
                    .data(json!({
                        "task": command.task,
                        "from": from,
                        "milestone": command.to,
                        "goal": transfer.goal,
                        "version": goal_version,
                    }))?;
                events.append(tx, &event, now).await?;
                tell_main_text(
                    tx,
                    &mut events,
                    format!(
                        "A person moved {} from {from} to {} of {}. Its later turns count for {}.",
                        command.task, command.to, transfer.goal, command.to
                    ),
                    now,
                )
                .await?;
                Ok::<_, TaskError>(transfer)
            })
            .await?;
        self.bus.publish(events);
        Ok(transfer.into())
    }

    /// Which milestone owns `task` now and every earlier owner.
    pub async fn task_ownership(&self, task: TaskId) -> Result<TaskOwnershipView, TaskError> {
        let mut conn = self
            .store
            .read()
            .acquire()
            .await
            .map_err(StoreError::from)?;
        if task_rows::fetch(&mut conn, task).await?.is_none()
            && moves::ownership(&mut conn, task).await?.records.is_empty()
        {
            return Err(super::super::task_missing(task).into());
        }
        let ownership = moves::ownership(&mut conn, task).await?;
        let current = ownership
            .current
            .then(|| ownership.records.last())
            .flatten();
        Ok(TaskOwnershipView {
            task: task.to_string(),
            milestone: current.map(|record| record.milestone.to_string()),
            goal: current.map(|record| record.goal.to_string()),
            records: ownership
                .records
                .into_iter()
                .map(OwnerRecordView::from)
                .collect(),
        })
    }
}
