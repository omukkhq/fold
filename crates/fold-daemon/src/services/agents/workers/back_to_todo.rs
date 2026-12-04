use fold_core::events::types;
use fold_core::policy::{self, UserWords};
use fold_core::roles::Role;
use fold_core::{
    Actor, AgentName, FoldError, NewEvent, ProposalId, TaskId, TaskStatus, Timestamp, WorkerName,
    WorkspaceId, codes,
};
use fold_store::tasks::claims::{self, ClaimRow, ReleaseReason};
use fold_store::tasks::reports;
use fold_store::{SqliteConnection, StoreError, WriteTx, agents, reviews, tasks, workspaces};
use serde_json::json;

use super::super::{AgentError, AgentService};
use super::starter_of;
use crate::services::events::EventBuffer;
use crate::services::reviews::checks::CancelTarget;
use crate::services::reviews::{Retirement, retire_proposal};
use crate::services::tasks::{closed_refusal, recompute, task_not_found};
use crate::services::workspaces::abandon_live_in_tx;

/// The reason the proposal close and the workspace abandon of a send-back carry.
const SENT_BACK_REASON: &str = "sent back to To-do";

/// What [`AgentService::back_to_todo`] did.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SentBackToTodo {
    pub task: TaskId,
    /// The task's status after the command: To-do, or Backlog while a prerequisite is open.
    pub status: TaskStatus,
    /// The worker whose implementation claim the command released.
    pub released: WorkerName,
    /// The command stopped the claim holder's running task worker.
    pub stopped: bool,
    /// The live task workspace the command abandoned.
    pub workspace: Option<WorkspaceId>,
    /// The open proposal the command closed.
    pub proposal: Option<ProposalId>,
}

/// What the transaction of a send-back did. `Moved` writes nothing: the task's live workspace is no longer the one whose lock the command holds, and the command reads it again.
enum Step {
    Done(SentBackToTodo),
    Moved,
}

impl AgentService {
    /// Sends claimed work back to To-do without a turn of the worker that holds it: a human does it, or the main agent with the user's `words` (`policy::can_return_task_to_todo`). The claim holder's worker is stopped first when it is a running task worker, and its running check runs are cancelled as a stop cancels them. Then one transaction, under the operation lock of the task's live workspace, closes the open proposal (`proposal.closed`), abandons the live workspace (`workspace.abandoned`; fold takes its final checkpoint and removes its directory after the commit), releases the implementation claim with `released` (`claim.released`, which carries the user's words when given) and recomputes the task. Nothing here waits for the project's pause, so it works while the project is paused; a worker the pause ended is stopped, so the resume does not run it again. A task without an unreleased implementation claim is refused with `not_claimed`, a Done or archived task with `task_closed`, and a task whose report waits for a lead check with `invalid_request` (`details.reason` `reported`).
    pub async fn back_to_todo(
        &self,
        actor: &Actor,
        task: TaskId,
        words: Option<&UserWords>,
    ) -> Result<SentBackToTodo, AgentError> {
        let starter = self.starter(actor).await?;
        policy::can_return_task_to_todo(&starter, words).map_err(FoldError::from)?;
        let process = {
            let mut conn = self
                .store
                .read()
                .acquire()
                .await
                .map_err(StoreError::from)?;
            let holder = claimed_task(&mut conn, task).await?;
            agents::find_worker_process(&mut conn, &holder.worker.agent()).await?
        };
        let stopped = match process {
            Some(row) if row.role == Role::TaskWorker && row.state.is_running() => {
                self.stop_task_worker(actor, &row.agent).await?
            }
            Some(_) | None => false,
        };
        loop {
            let locked = workspaces::live_task_workspace(self.store.read(), task)
                .await?
                .map(|live| live.id);
            let _op = match locked {
                Some(workspace) => Some(self.ops.lock(workspace).await),
                None => None,
            };
            let now = self.clock.now();
            let mut buffer = EventBuffer::new();
            let step = self
                .store
                .write(async |tx| {
                    send_back_in_tx(tx, &mut buffer, actor, task, words, locked, stopped, now).await
                })
                .await?;
            let Step::Done(sent_back) = step else {
                continue;
            };
            self.bus.publish(buffer);
            if let (Some(live), Some(workspace)) = (&self.live, sent_back.workspace) {
                live.detach(workspace).await;
            }
            return Ok(sent_back);
        }
    }

    /// Stops the claim holder's running task worker `agent` and cancels its running check runs, as a stop does. A lead or the main agent that holds the claim itself keeps running, and a service without worker processes stops nothing.
    async fn stop_task_worker(&self, actor: &Actor, agent: &AgentName) -> Result<bool, AgentError> {
        let Some(supervisor) = &self.workers else {
            return Ok(false);
        };
        let stopped = supervisor.stop(agent).await?;
        if stopped {
            self.cancel_check_runs(actor, CancelTarget::Worker(agent.clone()))
                .await;
        }
        Ok(stopped)
    }
}

/// The unreleased implementation claim of an open task, or the refusal of a send-back: `task_not_found`, `task_closed` for a Done or archived task, `invalid_request` with `details.reason` `reported` for a task whose report waits for a lead check, which the open report would keep in Review, and `not_claimed` for a task nobody holds.
async fn claimed_task(conn: &mut SqliteConnection, task: TaskId) -> Result<ClaimRow, AgentError> {
    let row = tasks::fetch(&mut *conn, task)
        .await?
        .ok_or_else(|| task_not_found(task))?;
    if let Some(refusal) = closed_refusal(&row) {
        return Err(refusal.into());
    }
    if reports::open_for_task(&mut *conn, task).await?.is_some() {
        return Err(FoldError::new(
            codes::INVALID_REQUEST,
            format!("{task} has a report that waits for a lead check"),
        )
        .with_details([("reason", json!("reported")), ("task", json!(task))])
        .with_hint("check the report first: complete_task, or send_back_task with a note")
        .into());
    }
    claims::unreleased_for_task(&mut *conn, task)
        .await?
        .ok_or_else(|| {
            FoldError::new(codes::NOT_CLAIMED, format!("{task} has no claim to send back"))
                .with_details([("task", json!(task))])
                .with_hint("nobody works on the task, so it is in To-do or Backlog already; call get_task to read its status")
                .into()
        })
}

#[expect(
    clippy::too_many_arguments,
    reason = "the transaction of one command, with the inputs its earlier steps produced"
)]
async fn send_back_in_tx(
    tx: &mut WriteTx,
    buffer: &mut EventBuffer,
    actor: &Actor,
    task: TaskId,
    words: Option<&UserWords>,
    locked: Option<WorkspaceId>,
    stopped: bool,
    now: Timestamp,
) -> Result<Step, AgentError> {
    let starter = starter_of(tx, actor).await?;
    policy::can_return_task_to_todo(&starter, words).map_err(FoldError::from)?;
    let claim = claimed_task(tx.conn(), task).await?;
    let live = workspaces::live_task_workspace(tx.conn(), task)
        .await?
        .map(|live| live.id);
    if live != locked {
        return Ok(Step::Moved);
    }
    let by = actor.event_actor();
    let proposal = reviews::open_for_task(tx.conn(), task).await?;
    if let Some(proposal) = proposal {
        let reason = SENT_BACK_REASON;
        retire_proposal(
            tx,
            buffer,
            &by,
            proposal,
            Retirement::Closed { reason },
            now,
        )
        .await?;
        let event = NewEvent::new(types::PROPOSAL_CLOSED, by.clone())?
            .task(task)
            .proposal(proposal)
            .data(json!({"reason": reason}))?;
        buffer.append(tx, &event, now).await?;
    }
    if let Some(workspace) = live {
        abandon_live_in_tx::<AgentError>(tx, buffer, &by, workspace, SENT_BACK_REASON, now).await?;
    }
    let reason = ReleaseReason::Released;
    claims::release(tx, task, claim.worker_id, reason, now).await?;
    let mut data = json!({
        "kind": "implementation",
        "worker": claim.worker.as_str(),
        "reason": reason.as_str(),
    });
    if let Some(words) = words {
        data["user_words"] = json!(words.as_str());
    }
    let event = NewEvent::new(types::CLAIM_RELEASED, by)?
        .task(task)
        .data(data)?;
    buffer.append(tx, &event, now).await?;
    buffer.extend(recompute(tx, &[task], now).await?.events);
    let status = tasks::fetch(tx.conn(), task)
        .await?
        .ok_or_else(|| task_not_found(task))?
        .status;
    Ok(Step::Done(SentBackToTodo {
        task,
        status,
        released: claim.worker,
        stopped,
        workspace: live,
        proposal,
    }))
}
