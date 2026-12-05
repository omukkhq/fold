use fold_core::events::types;
use fold_core::{
    Actor, AddressedAs, AgentActor, AgentName, EventActor, FoldError, MessageBody, NewEvent,
    ProposalId, Recipient, Target, TaskId, Timestamp, WorkerName, WorkspaceId, codes,
};
use fold_store::reviews::pending_fixes::{self, PendingFixRow};
use fold_store::reviews::{self};
use fold_store::workspaces;
use fold_store::{StoreError, WriteTx};
use serde_json::json;
use tokio::sync::mpsc;

use super::checks::{FixJob, is_refusal};
use super::human_edits::{author_working, current_version};
use super::proposals::{require_open, usable_workspace};
use super::review_fixes::{FixInput, FixWrite, fix_in_tx};
use super::{ReviewError, ReviewService};
use crate::services::events::{BusMessage, EventBuffer};
use crate::services::messages::send_from_fold_in_tx;

/// Which pending fixes a turn end or a missed event makes due.
enum Due {
    Author(AgentName),
    All,
    Nothing,
}

/// Why fold dropped a pending review fix.
#[derive(Debug, Clone, Copy)]
pub(crate) enum DropReason<'a> {
    /// Another version of the proposal came first.
    NewVersion,
    /// A refusal stopped the fix when fold applied it.
    Refused(&'a FoldError),
}

impl DropReason<'_> {
    /// The `reason` of `proposal.review_fix_dropped`: `new_version`, or the code of the refusal.
    fn code(self) -> &'static str {
        match self {
            DropReason::NewVersion => "new_version",
            DropReason::Refused(error) => error.code(),
        }
    }

    /// For a `worker_busy` refusal, its own reason, such as `newer_work`.
    fn busy(self) -> Option<String> {
        match self {
            DropReason::Refused(error) if error.code() == codes::WORKER_BUSY => error
                .details()
                .and_then(|details| details.get("reason"))
                .and_then(serde_json::Value::as_str)
                .map(str::to_owned),
            _ => None,
        }
    }
}

impl ReviewService {
    /// Applies each pending review fix of the proposals that a worker of `author` wrote, or every pending fix when `author` is `None`, as fold does when a worker's turn ends and when the project opens. A fix whose author works again waits for the next turn end; a refusal of the fix drops it with `proposal.review_fix_dropped` and a message from fold to the review claim holder. Each failure that is not a refusal is logged and leaves the fix pending.
    pub(crate) async fn apply_pending_fixes(&self, author: Option<&AgentName>) {
        let rows = match pending_fixes::list_by_author(self.store.read(), author).await {
            Ok(rows) => rows,
            Err(error) => {
                tracing::warn!(
                    code = error.log_code(),
                    "could not read the pending review fixes"
                );
                return;
            }
        };
        for pending in rows {
            let proposal = pending.proposal;
            if let Err(error) = self.apply_pending_fix(&pending).await {
                tracing::warn!(proposal = %proposal, code = error.log_code(), "could not apply a pending review fix");
            }
        }
    }

    /// Applies the pending fixes as worker turns end: `turn_ends` names the agent whose turn ended, and a stopped or failed worker counts as one. Every pending fix is tried once at the start, for authors that do not run, and again when a proposal is integrated or closed, so the fix of a proposal that is no longer open is dropped at once. It ends when the project closes.
    pub(crate) fn follow_pending_fixes(&self, mut turn_ends: mpsc::UnboundedReceiver<AgentName>) {
        let service = self.clone();
        let mut events = self.bus.subscribe();
        let mut closing = self.bus.closing();
        tokio::spawn(async move {
            service.apply_pending_fixes(None).await;
            loop {
                let due = tokio::select! {
                    biased;
                    _ = closing.wait_for(|closed| *closed) => return,
                    ended = turn_ends.recv() => match ended {
                        Some(agent) => Due::Author(agent),
                        None => return,
                    },
                    received = events.recv() => match received {
                        Ok(BusMessage::Durable(event))
                            if event.event_type == types::WORKER_STOPPED
                                || event.event_type == types::WORKER_FAILED =>
                        {
                            event
                                .data
                                .get("agent")
                                .and_then(serde_json::Value::as_str)
                                .and_then(|name| AgentName::parse(name).ok())
                                .map_or(Due::Nothing, Due::Author)
                        }
                        Ok(BusMessage::Durable(event))
                            if event.event_type == types::PROPOSAL_INTEGRATED
                                || event.event_type == types::PROPOSAL_CLOSED =>
                        {
                            Due::All
                        }
                        Ok(_) => Due::Nothing,
                        Err(tokio::sync::broadcast::error::RecvError::Lagged(_)) => Due::All,
                        Err(tokio::sync::broadcast::error::RecvError::Closed) => return,
                    },
                };
                match due {
                    Due::Author(agent) => service.apply_pending_fixes(Some(&agent)).await,
                    Due::All => service.apply_pending_fixes(None).await,
                    Due::Nothing => {}
                }
            }
        });
    }

    /// Makes `pending` the next version when its author does not work, in one write with the deletion of the row and the reviewer's message; a refusal drops it.
    async fn apply_pending_fix(&self, pending: &PendingFixRow) -> Result<(), ReviewError> {
        let prepared = match self.prepare_pending(pending).await {
            Ok(prepared) => prepared,
            Err(error) if is_refusal(&error) => return self.drop_refused(pending, &error).await,
            Err(error) => return Err(error),
        };
        let Some((workspace, fixed)) = prepared else {
            return Ok(());
        };
        let mut conn = self
            .store
            .read()
            .acquire()
            .await
            .map_err(StoreError::from)?;
        let current = current_version(&mut conn, pending.proposal).await?;
        drop(conn);
        let conflict_only = self
            .conflict_only_version(pending.proposal, &current, pending.base, fixed.tree)
            .await?;
        let actor = reviewer_actor(&pending.worker);
        let input = FixInput {
            actor: &actor,
            proposal: pending.proposal,
            base: pending.base,
            workspace,
            fixed: &fixed,
            evidence: &pending.evidence,
            intent: pending.intent.as_ref(),
            fix: FixJob {
                version: pending.version,
                checkout: pending.checkout,
                files: pending.files.len(),
            },
            checks_changed: pending.checks_changed,
            applying: true,
            conflict_only,
        };
        let clock = &*self.clock;
        let mut buffer = EventBuffer::new();
        let written = self
            .store
            .write(async |tx| {
                let version_at = crate::services::start_ordered_now(tx, clock).await?;
                fix_in_tx(tx, &mut buffer, &input, version_at).await
            })
            .await;
        drop(fixed);
        match written {
            Ok(FixWrite::Made(made)) => {
                self.bus.publish(buffer);
                self.workspaces
                    .proposal_changed(workspace, Some(pending.proposal))
                    .await;
                tracing::info!(proposal = %pending.proposal, version = made.version, "fold applied a pending review fix");
                Ok(())
            }
            Ok(FixWrite::Pending | FixWrite::Unchanged) => Ok(()),
            Err(error) if is_refusal(&error) => self.drop_refused(pending, &error).await,
            Err(error) => Err(error),
        }
    }

    /// The task workspace and the fix's tree with the locks of a fix, or `None` while the author works; the refusals of a closed proposal or an unusable task workspace come here, the others again in [`fix_in_tx`].
    async fn prepare_pending(
        &self,
        pending: &PendingFixRow,
    ) -> Result<Option<(WorkspaceId, crate::services::workspaces::ReviewFixTree)>, ReviewError>
    {
        let proposal = pending.proposal;
        let mut conn = self
            .store
            .read()
            .acquire()
            .await
            .map_err(StoreError::from)?;
        let row = require_open(reviews::get_proposal(&mut *conn, proposal).await?, proposal)?;
        if author_working(&mut conn, &row.author).await? {
            return Ok(None);
        }
        let live = workspaces::live_task_workspace(&mut *conn, row.task).await?;
        let workspace = usable_workspace(live, row.task, &row.author)?;
        drop(conn);
        let fixed = self
            .workspaces
            .stored_review_fix(
                workspace.id,
                pending.checkout,
                pending.base,
                pending.tree,
                pending.files.clone(),
            )
            .await?;
        Ok(Some((workspace.id, fixed)))
    }

    /// Drops `pending` for `error` in one write, when the proposal still holds that same pending fix.
    async fn drop_refused(
        &self,
        pending: &PendingFixRow,
        error: &ReviewError,
    ) -> Result<(), ReviewError> {
        let ReviewError::Fold(refusal) = error else {
            return Ok(());
        };
        let now = self.clock.now();
        let mut buffer = EventBuffer::new();
        let dropped = self
            .store
            .write(async |tx| {
                let current = pending_fixes::get(tx.conn(), pending.proposal).await?;
                if current.as_ref() != Some(pending) {
                    return Ok::<_, ReviewError>(false);
                }
                drop_in_tx(
                    tx,
                    &mut buffer,
                    pending.proposal,
                    DropReason::Refused(refusal),
                    now,
                )
                .await?;
                Ok(true)
            })
            .await?;
        if dropped {
            self.bus.publish(buffer);
            tracing::info!(proposal = %pending.proposal, code = refusal.code(), "fold dropped a pending review fix");
        }
        Ok(())
    }
}

/// Deletes the pending fix of `proposal` in the caller's write, when it has one, with `proposal.review_fix_dropped` and a message from fold to the worker that holds the review claim now, which need not be the reviewer that sent the fix: a reviewer that took the claim over got `fix_pending` and waits for this notice. Without a claim holder, such as after a close or an integration, nobody gets the message.
pub(crate) async fn drop_in_tx(
    tx: &mut WriteTx,
    buffer: &mut EventBuffer,
    proposal: ProposalId,
    reason: DropReason<'_>,
    now: Timestamp,
) -> Result<(), ReviewError> {
    let Some(pending) = pending_fixes::delete(tx, proposal).await? else {
        return Ok(());
    };
    let task = reviews::get_proposal(tx.conn(), proposal)
        .await?
        .ok_or(StoreError::Corrupt("pending_review_fixes.proposal_id"))?
        .task;
    let mut data = json!({
        "version": pending.version,
        "checkout": pending.checkout.to_string(),
        "reason": reason.code(),
    });
    if let Some(busy) = reason.busy() {
        data["busy"] = json!(busy);
    }
    let event = NewEvent::new(types::PROPOSAL_REVIEW_FIX_DROPPED, EventActor::fold())?
        .task(task)
        .proposal(proposal)
        .workspace(pending.checkout)
        .data(data)?;
    buffer.append(tx, &event, now).await?;
    let Some(holder) = reviews::unreleased_review_claim(tx.conn(), proposal).await? else {
        return Ok(());
    };
    let body = dropped_notice(proposal, pending.version, reason.code());
    tell_reviewer(tx, buffer, &holder.worker, task, proposal, &body, now).await
}

/// The review claim holder's notice that fold dropped the pending fix of `version` for the `proposal.review_fix_dropped` reason `reason`. The supervisor repeats it as the turn that resumes a stopped holder, because fold's own messages start no worker.
pub(crate) fn dropped_notice(proposal: ProposalId, version: u32, reason: &str) -> String {
    let why = if reason == DropReason::NewVersion.code() {
        "the author sent a new version first".to_owned()
    } else {
        format!("the fix was refused with {reason}")
    };
    format!(
        "fold dropped your review fix of v{version} of {proposal}: {why}; read the current version and fix it again if it still needs the fix."
    )
}

/// Sends `body` from fold to the reviewer's worker, linked to the task and the proposal. It starts no stopped worker: a new version resumes a stopped claim holder through its owed review, and the supervisor resumes it for a drop by a refusal.
pub(super) async fn tell_reviewer(
    tx: &mut WriteTx,
    buffer: &mut EventBuffer,
    worker: &WorkerName,
    task: TaskId,
    proposal: ProposalId,
    body: &str,
    now: Timestamp,
) -> Result<(), ReviewError> {
    let body = MessageBody::parse(body)?;
    let to = Recipient {
        target: Target::Worker(worker.clone()),
        addressed_as: AddressedAs::Worker,
    };
    send_from_fold_in_tx(tx, buffer, vec![to], (task, Some(proposal)), &body, now).await?;
    Ok(())
}

/// `worker_busy` with the reason `fix_pending`: the proposal already holds a pending fix of `version`.
pub(super) fn fix_pending(proposal: ProposalId, version: u32) -> ReviewError {
    FoldError::new(
        codes::WORKER_BUSY,
        format!("a review fix of v{version} of {proposal} waits for the author's turn to end"),
    )
    .with_details([
        ("reason", json!("fix_pending")),
        ("proposal", json!(proposal.to_string())),
        ("version", json!(version)),
    ])
    .with_hint("do not send a fix again and do not approve: end your turn and act on fold's message. When fold applied the fix, review and approve the new version with submit_review; when fold dropped it, read the current version and fix it again if it still needs the fix")
    .into()
}

/// The reviewer as the actor of its stored fix; its rights are read again from the database.
fn reviewer_actor(worker: &WorkerName) -> Actor {
    Actor::Agent(AgentActor {
        agent: worker.agent(),
        worker: worker.clone(),
        tags: Vec::new(),
    })
}
