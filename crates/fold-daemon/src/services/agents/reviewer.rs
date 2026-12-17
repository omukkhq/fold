use fold_core::claims::is_stale;
use fold_core::{FoldError, ProposalId, Role, Timestamp, WorkerState, codes};
use fold_store::reviews::{self, ProposalState};
use fold_store::{StoreError, agents};
use serde_json::json;

use super::{AgentError, AgentService, SessionContext, peers};

fn wrong_session() -> FoldError {
    FoldError::new(
        codes::WORKER_PEER_REFUSED,
        "this connection is not the running reviewer session",
    )
    .with_hint("use the fold tools of the reviewer that the review lead started")
}

fn not_assigned() -> FoldError {
    FoldError::new(
        codes::REVIEW_CLAIM_REQUIRED,
        "this session does not hold a single pending review of that proposal",
    )
    .with_hint("call list_workers to check your assignment and send_message to the review lead")
}

impl AgentService {
    /// A process can resume the same session, and a claim can change hands during a diff. Return neither the read nor its error unless the same process and assignment still hold.
    pub(crate) async fn reviewer_read<T>(
        &self,
        context: &SessionContext,
        session_id: &str,
        proposal: ProposalId,
        version: Option<u32>,
        read: impl Future<Output = Result<T, FoldError>>,
    ) -> Result<T, FoldError> {
        let version = version.ok_or_else(|| {
            FoldError::new(codes::INVALID_REQUEST, "reviewer_session requires version")
                .with_details([("field", json!("version"))])
                .with_hint("call the tool with the proposal version assigned for review")
        })?;
        let check = || self.review_assignment(context, session_id, proposal, version);
        let before = check().await?;
        let result = read.await;
        if check().await? != before {
            return Err(not_assigned());
        }
        result
    }

    async fn review_assignment(
        &self,
        context: &SessionContext,
        session_id: &str,
        proposal: ProposalId,
        version: u32,
    ) -> Result<(u64, Timestamp), AgentError> {
        let agent = context.peer.worker().ok_or_else(wrong_session)?;
        if context.agent.as_ref() != Some(agent) {
            return Err(wrong_session().into());
        }
        let supervisor = self.workers.as_ref().ok_or_else(wrong_session)?;
        let pid = supervisor.pid(agent).ok_or_else(wrong_session)?;
        let generation = supervisor
            .live_generation(agent, pid)
            .ok_or_else(wrong_session)?;
        let session = agents::find_session(self.store.read(), context.session_id)
            .await?
            .filter(|row| row.ended_at.is_none())
            .ok_or_else(wrong_session)?;
        // The socket may belong to a private fld mcp child. The handshake also attributes checks to their owner; those run outside the worker's process tree.
        let peer = u32::try_from(session.pid).map_err(|_| wrong_session())?;
        if peer != pid
            && !tokio::task::spawn_blocking(move || {
                peers::process_chain(peer).is_some_and(|chain| chain.contains(&pid))
            })
            .await
            .map_err(|_| wrong_session())?
        {
            return Err(wrong_session().into());
        }

        let lease = self.lease.minutes().await?;
        let mut read = self.store.read().begin().await.map_err(StoreError::from)?;
        let worker = agents::find_worker_process(&mut read, agent)
            .await?
            .filter(|row| {
                session.agent_id == Some(row.agent_id)
                    && row.role == Role::Reviewer
                    && row.session_id == session_id
                    && row.pid == Some(i64::from(pid))
                    && matches!(
                        row.state,
                        WorkerState::Starting | WorkerState::Working | WorkerState::Idle
                    )
            })
            .ok_or_else(wrong_session)?;
        if agents::pause_state(&mut *read).await?.is_paused() {
            return Err(FoldError::new(
                codes::PROJECT_PAUSED,
                "the agents of this project are paused",
            )
            .with_hint("wait for the user to resume the project")
            .into());
        }
        if worker.proposals != [proposal]
            || reviews::batches::open_batch_of(&mut *read, proposal)
                .await?
                .is_some()
            || agents::claims_held(&mut *read, &[worker.id])
                .await?
                .get(&worker.id)
                != Some(&1)
        {
            return Err(not_assigned().into());
        }
        let claim = reviews::unreleased_review_claim(&mut *read, proposal)
            .await?
            .filter(|claim| claim.worker.as_str() == agent.as_str() && claim.stale_at.is_none())
            .ok_or_else(not_assigned)?;
        let row = reviews::get_proposal(&mut *read, proposal)
            .await?
            .filter(|row| {
                row.state == ProposalState::Open
                    && row.latest_verdict.is_none()
                    && !row.checks_failed
            })
            .ok_or_else(not_assigned)?;
        read.commit().await.map_err(StoreError::from)?;
        if supervisor.live_generation(agent, pid) != Some(generation) {
            return Err(wrong_session().into());
        }
        if is_stale(claim.renewed_at, self.clock.now(), lease) {
            return Err(not_assigned().into());
        }
        if row.current_version != version {
            return Err(FoldError::new(
                codes::STALE_VERSION,
                "the assigned version is not current",
            )
            .with_hint("call send_message to ask the review lead about the current version")
            .into());
        }
        Ok((generation, claim.acquired_at))
    }
}
