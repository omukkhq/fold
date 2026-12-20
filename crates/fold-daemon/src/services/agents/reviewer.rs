use std::sync::Arc;

use fold_core::claims::is_stale;
use fold_core::config::Runtime;
use fold_core::{
    Actor, AgentName, Clock, FoldError, ProposalId, Role, TaskStatus, WorkerState, codes,
};
use fold_store::agents::{self, WorkerRow};
use fold_store::reviews::{self, ProposalState};
use fold_store::{SqliteConnection, StoreError, tasks};

use super::{AgentError, AgentService, SessionContext, Supervisor, peers};
use crate::services::tasks::task_in_main_area;

/// The refusal of a connection that is not the running session of the agent it acts as, of any role and runtime. Every refused caller has the same step: the fold tools of its own session.
pub(crate) fn wrong_session() -> FoldError {
    FoldError::new(
        codes::WORKER_PEER_REFUSED,
        "this connection is not the running session of that agent",
    )
    .with_hint("use the fold tools in your own session's tool list")
}

fn not_assigned() -> FoldError {
    FoldError::new(
        codes::REVIEW_CLAIM_REQUIRED,
        "this session does not hold a single pending review of that proposal",
    )
    .with_hint("ask the review lead to check the review assignment")
}

/// Captured when the adapter connects, never inferred again from a reused pid or session UUID.
#[derive(Clone, Copy)]
pub(crate) struct ReviewPeer {
    pid: u32,
    generation: u64,
    /// The worker's live process is an omp adapter, whose one private `fld mcp` child is its only tool transport.
    pub(crate) omp: bool,
    /// That adapter serves a review pin: the session takes only the review tools of its assignment.
    pub(crate) review: bool,
}

impl ReviewPeer {
    /// A check command can also be attributed to this worker by the handshake.
    /// Require the direct private fld mcp child, not omp, a grandchild, or a check.
    pub(super) async fn check_adapter(self, adapter: i64) -> Result<(), FoldError> {
        let adapter = u32::try_from(adapter).map_err(|_| wrong_session())?;
        let pid = self.pid;
        if !self.omp && adapter == pid {
            return Ok(());
        }
        let allowed = tokio::task::spawn_blocking(move || {
            peers::process_chain(adapter).is_some_and(|chain| {
                if self.omp {
                    chain.get(1) == Some(&pid) && private_adapter(adapter, pid)
                } else {
                    chain.contains(&pid)
                }
            })
        })
        .await
        .map_err(|_| wrong_session())?;
        if !allowed {
            return Err(wrong_session());
        }
        Ok(())
    }
}

/// The authenticated adapter, process and assignment of one tool invocation. Never supplied by a model.
pub(crate) struct ReviewGuard {
    supervisor: Supervisor,
    clock: Arc<dyn Clock>,
    lease: u64,
    peer: ReviewPeer,
    agent: AgentName,
    adapter: i64,
    session: String,
    worker: i64,
    proposal: ProposalId,
    version: u32,
    claim: i64,
}

impl AgentService {
    pub(crate) fn review_peer(&self, context: &SessionContext) -> Option<ReviewPeer> {
        let agent = context.peer.worker()?;
        let supervisor = self.workers.as_ref()?;
        let pid = supervisor.pid(agent)?;
        Some(ReviewPeer {
            pid,
            generation: supervisor.live_generation(agent, pid)?,
            omp: supervisor.omp_live(agent, pid),
            review: supervisor.omp_review(agent, pid).is_some(),
        })
    }

    /// Whether the session is an omp reviewer's, which takes only the review tools of its assignment. Check the persisted route too: a session may predate the worker's assignment. An omp task worker's session takes the tools of its role, as a Claude Code worker's does.
    pub(crate) async fn omp_session(
        &self,
        context: &SessionContext,
        peer: Option<ReviewPeer>,
    ) -> Result<bool, AgentError> {
        if peer.is_some_and(|peer| peer.review) {
            return Ok(true);
        }
        let Some(agent) = context.agent.as_ref().or_else(|| context.peer.worker()) else {
            return Ok(false);
        };
        let mut conn = self
            .store
            .read()
            .acquire()
            .await
            .map_err(StoreError::from)?;
        Ok(agents::routes::is_omp_reviewer(&mut conn, agent).await?)
    }

    pub(crate) async fn bind_review(
        &self,
        context: &SessionContext,
        peer: Option<ReviewPeer>,
        worker: &WorkerRow,
        session: &str,
        proposal: ProposalId,
        version: u32,
    ) -> Result<ReviewGuard, AgentError> {
        let agent = context.peer.worker().ok_or_else(wrong_session)?;
        if context.agent.as_ref() != Some(agent) || worker.name.as_str() != agent.as_str() {
            return Err(wrong_session().into());
        }
        let peer = peer.ok_or_else(wrong_session)?;
        let supervisor = self.workers.as_ref().ok_or_else(wrong_session)?;
        if supervisor.live_generation(agent, peer.pid) != Some(peer.generation) {
            return Err(wrong_session().into());
        }
        let lease = self.lease.minutes().await?;
        let mut read = self.store.read().begin().await.map_err(StoreError::from)?;
        let claim = reviews::unreleased_review_claim(&mut *read, proposal)
            .await?
            .ok_or_else(not_assigned)?;
        let guard = ReviewGuard {
            supervisor: supervisor.clone(),
            clock: Arc::clone(&self.clock),
            lease,
            peer,
            agent: agent.clone(),
            adapter: context.session_id,
            session: session.to_owned(),
            worker: worker.id,
            proposal,
            version,
            claim: claim.id,
        };
        guard.check_assignment(&mut read, &claim, true).await?;
        read.commit().await.map_err(StoreError::from)?;
        Ok(guard)
    }

    pub(crate) async fn recheck_review(&self, guard: &ReviewGuard) -> Result<(), AgentError> {
        let mut read = self.store.read().begin().await.map_err(StoreError::from)?;
        guard.check(&mut read, true).await?;
        read.commit().await.map_err(StoreError::from)?;
        Ok(())
    }
}

#[cfg(target_os = "linux")]
fn private_adapter(adapter: u32, pid: u32) -> bool {
    use std::os::unix::fs::MetadataExt;
    let executable = |pid| std::fs::metadata(format!("/proc/{pid}/exe"));
    matches!((executable(adapter), executable(pid)), (Ok(child), Ok(parent))
        if child.dev() == parent.dev() && child.ino() == parent.ino())
}

#[cfg(not(target_os = "linux"))]
fn private_adapter(_: u32, _: u32) -> bool {
    false
}

impl ReviewGuard {
    pub(crate) fn proposal(&self) -> ProposalId {
        self.proposal
    }

    pub(crate) async fn check_decision(
        &self,
        conn: &mut SqliteConnection,
        actor: &Actor,
        proposal: ProposalId,
        version: u32,
    ) -> Result<(), FoldError> {
        if (proposal, version) != (self.proposal, self.version) {
            return Err(not_assigned());
        }
        self.check_actor(conn, actor).await
    }

    pub(crate) async fn check_actor(
        &self,
        conn: &mut SqliteConnection,
        actor: &Actor,
    ) -> Result<(), FoldError> {
        if !matches!(actor, Actor::Agent(agent) if agent.agent == self.agent && agent.worker.as_str() == self.agent.as_str())
        {
            return Err(wrong_session());
        }
        self.check(conn, true).await.map_err(FoldError::from)
    }

    /// A process may receive a new version while an earlier turn is finishing. A fresh
    /// assignment of the same version to the same worker is a different claim too.
    pub(crate) fn check_live(&self) -> Result<(), FoldError> {
        if self.supervisor.live_generation(&self.agent, self.peer.pid) != Some(self.peer.generation)
        {
            return Err(wrong_session());
        }
        if self.peer.review
            && self.supervisor.omp_review(&self.agent, self.peer.pid)
                != Some((self.proposal, self.version, self.claim))
        {
            return Err(not_assigned());
        }
        Ok(())
    }

    /// Use the writer's snapshot for every mutation, including delivery and lease
    /// renewal. Only the activity stamp after a committed verdict may be non-pending.
    pub(crate) async fn check(
        &self,
        conn: &mut SqliteConnection,
        pending: bool,
    ) -> Result<(), AgentError> {
        let claim = reviews::unreleased_review_claim(&mut *conn, self.proposal)
            .await?
            .filter(|claim| claim.id == self.claim)
            .ok_or_else(not_assigned)?;
        self.check_assignment(conn, &claim, pending).await
    }

    async fn check_assignment(
        &self,
        conn: &mut SqliteConnection,
        claim: &reviews::ReviewClaimRow,
        pending: bool,
    ) -> Result<(), AgentError> {
        let session = agents::find_session(&mut *conn, self.adapter)
            .await?
            .filter(|row| row.ended_at.is_none())
            .ok_or_else(wrong_session)?;
        let worker = agents::find_worker_process(conn, &self.agent)
            .await?
            .filter(|row| {
                session.agent_id == Some(row.agent_id)
                    && row.role == Role::Reviewer
                    && row.session_id == self.session
                    && row.pid == Some(i64::from(self.peer.pid))
                    && (row.planned_runtime == Runtime::Omp) == self.peer.omp
                    && matches!(
                        row.state,
                        WorkerState::Starting | WorkerState::Working | WorkerState::Idle
                    )
            })
            .ok_or_else(wrong_session)?;
        self.peer.check_adapter(session.pid).await?;
        if agents::pause_state(&mut *conn).await?.is_paused() {
            return Err(FoldError::new(
                codes::PROJECT_PAUSED,
                "the agents of this project are paused",
            )
            .with_hint("wait for the user to resume the project")
            .into());
        }
        let proposal = self.proposal;
        if worker.proposals != [proposal]
            || !worker.tasks.is_empty()
            || claim.worker_id != self.worker
            || claim.stale_at.is_some()
            || reviews::batches::open_batch_of(&mut *conn, proposal)
                .await?
                .is_some()
            || agents::claims_held(&mut *conn, &[worker.id])
                .await?
                .get(&worker.id)
                != Some(&1)
        {
            return Err(not_assigned().into());
        }
        let version = if pending {
            pending_version(conn, proposal, &self.agent).await?
        } else {
            reviews::get_proposal(&mut *conn, proposal)
                .await?
                .filter(|row| row.state == ProposalState::Open)
                .ok_or_else(not_assigned)?
                .current_version
        };
        if version != self.version {
            return Err(FoldError::new(
                codes::STALE_VERSION,
                "the assigned version is not current",
            )
            .with_hint("ask the review lead about the current version")
            .into());
        }
        if is_stale(claim.renewed_at, self.clock.now(), self.lease) {
            return Err(not_assigned().into());
        }
        self.check_live()?;
        Ok(())
    }
}

/// A plain review turn, not a conflict, an update in flight, or a decision
/// already made. Launch, context delivery and the write all use the same test.
pub(super) async fn pending_version(
    conn: &mut SqliteConnection,
    proposal: ProposalId,
    agent: &AgentName,
) -> Result<u32, AgentError> {
    let row = reviews::get_proposal(&mut *conn, proposal)
        .await?
        .ok_or_else(not_assigned)?;
    if row.state != ProposalState::Open
        || row.latest_verdict.is_some()
        || row.checks_failed
        || row.conflicted
        || row.integration_queued
        || row.author.belongs_to(agent)
        || task_in_main_area(conn, row.task).await?
        || !tasks::fetch(conn, row.task)
            .await?
            .is_some_and(|task| task.status == TaskStatus::Review && task.archived_at.is_none())
        || reviews::checks::running_version_run(&mut *conn, row.task, proposal)
            .await?
            .is_some()
        || reviews::pending_fixes::get(&mut *conn, proposal)
            .await?
            .is_some()
    {
        return Err(not_assigned().into());
    }
    Ok(row.current_version)
}
