use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet};

use fold_core::events::types;
use fold_core::object::ObjectHash;
use fold_core::policy::{CallerFacts, GateRefusal};
use fold_core::reviews::batches::{
    BatchMark, BatchMemberFacts, BatchOutcome, BatchReadiness, MemberStanding, StandingFacts,
    batch_readiness, batch_wait_cutoff, member_standing, waits_on_comment,
};
use fold_core::reviews::checks::RunReason;
use fold_core::reviews::lanes::{LanePlace, group_held};
use fold_core::revision::{Revision, StoredRevision};
use fold_core::{
    Actor, CheckRunId, EventActor, FoldError, IdKind, IntegrationId, NewEvent, ProposalId,
    ReviewBatchId, RevisionId, TaskId, Timestamp, WorkspaceId, codes, policy,
};
use fold_store::reviews::batches::{self, BatchRevisionRow, BatchState, MemberRelease};
use fold_store::reviews::{self, IntegrationFacts, ProposalState, checks};
use fold_store::{SqliteConnection, StoreError, WriteTx, agents, counters, workspaces};
use fold_vcs::integrate::MergeOutcome;
use serde_json::{Value, json};

use super::batches::batch_not_found;
use super::checks::{
    Checked, Integrating, IntegrationChecks, PassedRun, VersionRun, fold_failed_refusal,
    next_version_run, setup_failed_refusal,
};
use super::integrate::{
    ATTEMPTS, Commit, HumanResolution, Integrated, IntegrationOutcome, IntegrationRequest, Plan,
    Step, Subject, caller_facts, decide, held_refusal, queued_actor, refusal_of, refusal_text,
};
use super::lanes::lane_held_refusal;
use super::queue::{BlockedReason, BlockedRun};
use super::verdicts::update_refusal;
use super::views::integration_conflicted;
use super::{ReviewError, ReviewService};
use crate::services::events::EventBuffer;
#[cfg(feature = "failpoints")]
use crate::services::fired;

/// What one member's integration did in a batch's turn.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MemberIntegration {
    pub proposal: ProposalId,
    pub outcome: IntegrationOutcome,
}

/// A member that integrates on its own in a batch's turn and that fold refused to integrate: it stays open for its own rules.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MemberRefusal {
    pub proposal: ProposalId,
    /// The refusal's stable code, or `internal_error` for a fault of fold's own without one.
    pub code: &'static str,
    /// The refusal's `details.reason`, when it has one.
    pub reason: Option<String>,
    /// What a queued caller reads: the refusal and what to do about it.
    text: String,
}

impl MemberRefusal {
    pub(crate) fn new(proposal: ProposalId, error: &ReviewError) -> Self {
        Self {
            proposal,
            code: error.log_code(),
            reason: refusal_of(error)
                .and_then(FoldError::details)
                .and_then(|details| details.get("reason"))
                .and_then(Value::as_str)
                .map(str::to_owned),
            text: refusal_text(error),
        }
    }
}

/// What a batch's integration turn did.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum BatchIntegration {
    /// The ready members merged and passed one check run together and were published in one transaction, one revision each, in merge order. A member that conflicted was taken out of the merge and integrated on its own after it, which gave its conflict report to the reviewer that approved it; those follow in `members` with their own outcomes.
    Together {
        members: Vec<MemberIntegration>,
        /// The members taken out of the merge whose own integration fold refused; they are not in `members`.
        refused: Vec<MemberRefusal>,
    },
    /// The one check run of the members together failed, so fold integrated them one at a time in merge order, each with its own run; a member whose run failed went back to its author, and a member that needs one that did not integrate was left for its own rules.
    OneAtATime {
        run: CheckRunId,
        members: Vec<MemberIntegration>,
        /// The members whose own integration fold refused; they are not in `members`.
        refused: Vec<MemberRefusal>,
    },
    /// No member was ready to integrate with the batch; each integrates on its own rules.
    Nothing,
    /// The project has integration checks, so the batch waits its turn in the integration queue; fold tells how it went by messages.
    Queued,
}

impl BatchIntegration {
    /// Each member's integration in the order it ran.
    pub fn into_members(self) -> Vec<MemberIntegration> {
        match self {
            BatchIntegration::Together { members, .. }
            | BatchIntegration::OneAtATime { members, .. } => members,
            BatchIntegration::Nothing | BatchIntegration::Queued => Vec::new(),
        }
    }
}

/// Where one batch stands for integration, as one read sees it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct BatchStanding {
    pub batch: ReviewBatchId,
    pub state: BatchState,
    pub members: Vec<BatchMemberFacts>,
    /// `None` for an open or closed batch, and for a submitted batch whose turn ended.
    pub readiness: Option<BatchReadiness>,
    pub ended: Option<batches::BatchIntegrationRow>,
    /// A request to integrate the batch waits in the queue.
    pub queued: bool,
    /// The members whose author's update or reviewer's fix runs the checks of their next version, in member order, with that run.
    pub updating: Vec<(ProposalId, VersionRun)>,
}

/// The batch's integration as a view shows it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum BatchIntegrationView {
    /// The batch is open or closed: its members are not integrated together.
    NotSubmitted,
    /// Members without a final state hold the approved ones back.
    Waiting { pending: Vec<ProposalId> },
    /// Every member has its final state; `members` integrate together in this order, none when it is empty. While a member of `updating` runs the checks of its next version, the batch waits for that run to end.
    Ready {
        members: Vec<ProposalId>,
        queued: bool,
        updating: Vec<(ProposalId, VersionRun)>,
    },
    /// The batch's turn ended; `revisions` are the members it published together.
    Ended {
        outcome: BatchOutcome,
        run: Option<CheckRunId>,
        revisions: Vec<BatchRevisionRow>,
    },
}

impl BatchStanding {
    /// The members of `members` whose next version runs its checks, with that run.
    fn updating_among(&self, members: &[ProposalId]) -> Vec<(ProposalId, VersionRun)> {
        self.updating
            .iter()
            .filter(|(proposal, _)| members.contains(proposal))
            .copied()
            .collect()
    }

    pub fn view(&self, revisions: Vec<BatchRevisionRow>) -> BatchIntegrationView {
        if let Some(ended) = &self.ended {
            return BatchIntegrationView::Ended {
                outcome: ended.outcome,
                run: ended.run,
                revisions,
            };
        }
        match &self.readiness {
            None => BatchIntegrationView::NotSubmitted,
            Some(BatchReadiness::Waiting { pending }) => BatchIntegrationView::Waiting {
                pending: pending.clone(),
            },
            Some(BatchReadiness::Final { members }) => BatchIntegrationView::Ready {
                members: members.clone(),
                queued: self.queued,
                updating: self.updating_among(members),
            },
        }
    }
}

/// The proposals the batches hold back from integrating on their own, and the submitted batches whose members can take their turn.
#[derive(Debug, Default)]
pub(super) struct BatchHolds {
    pub held: HashSet<ProposalId>,
    /// In number order.
    pub ready: Vec<ReviewBatchId>,
    /// The batch that holds each member of `held` that a batch holds.
    pub by_batch: HashMap<ProposalId, ReviewBatchId>,
    /// Each submitted batch whose own newest run fold could not complete on main's head, which keeps it out of `ready`, with the member the run is stored on and the run.
    pub blocked: BTreeMap<ReviewBatchId, (ProposalId, BlockedRun)>,
}

/// One member as the batch's procedure merges and publishes it.
struct MemberPlan {
    proposal: ProposalId,
    task: TaskId,
    version: u32,
    version_id: i64,
    base_tree: ObjectHash,
    tree: ObjectHash,
    workspace: Option<WorkspaceId>,
    /// The prerequisites that are not Done; each is the task of an earlier member.
    waits_for: Vec<TaskId>,
}

impl MemberPlan {
    fn plan(&self, automatic: bool) -> Plan {
        Plan {
            base_tree: self.base_tree,
            other_tree: self.tree,
            workspace: self.workspace,
            subject: Subject::Proposal {
                proposal: self.proposal,
                task: self.task,
                version: self.version,
                version_id: self.version_id,
                expected_version: None,
                automatic,
            },
        }
    }
}

/// What one attempt of a batch's procedure ended with, before the members it took out run on their own.
enum Attempted {
    Nothing,
    /// main's own checks file is not valid; nothing ran or was published.
    Held,
    Published {
        revisions: Vec<MemberIntegration>,
        set_aside: Vec<MemberPlan>,
    },
    ChecksFailed {
        run: CheckRunId,
        members: Vec<MemberPlan>,
    },
}

/// A member's standing with the facts its integration needs.
struct ReadMember {
    standing: BatchMemberFacts,
    facts: Option<IntegrationFacts>,
}

/// Every member of the batch with its standing, read on one connection.
async fn read_members(
    conn: &mut SqliteConnection,
    batch: ReviewBatchId,
) -> Result<Vec<ReadMember>, ReviewError> {
    let mut read = Vec::new();
    for member in batches::members(&mut *conn, batch).await? {
        let facts = reviews::integration_facts(&mut *conn, member.proposal).await?;
        let standing = match &facts {
            None => MemberStanding::Out,
            Some(facts) => {
                let row = &facts.proposal;
                member_standing(&StandingFacts {
                    removed: matches!(
                        member.release,
                        Some(MemberRelease::Removed | MemberRelease::ReviewedAlone)
                    ),
                    ended: row.state != ProposalState::Open,
                    flagged: row.conflicted || row.checks_failed,
                    sent_back: batches::changes_requested_since(
                        &mut *conn,
                        member.proposal,
                        member.version,
                    )
                    .await?,
                    gates: decide(facts, &CallerFacts::Automatic, None),
                })
            }
        };
        read.push(ReadMember {
            standing: BatchMemberFacts {
                proposal: member.proposal,
                task: member.task,
                standing,
            },
            facts,
        });
    }
    Ok(read)
}

/// The run of each member whose author's update or reviewer's fix runs the checks of its next version, in member order.
async fn next_version_runs(
    conn: &mut SqliteConnection,
    members: &[ReadMember],
) -> Result<Vec<(ProposalId, VersionRun)>, ReviewError> {
    let mut found = Vec::new();
    for member in members {
        let (proposal, task) = (member.standing.proposal, member.standing.task);
        if let Some(run) = next_version_run(&mut *conn, task, proposal).await? {
            found.push((proposal, run));
        }
    }
    Ok(found)
}

async fn standing_on(
    conn: &mut SqliteConnection,
    batch: ReviewBatchId,
) -> Result<(BatchStanding, Vec<ReadMember>), ReviewError> {
    let row = batches::get_batch(&mut *conn, batch)
        .await?
        .ok_or_else(|| batch_not_found(batch))?;
    let members = read_members(conn, batch).await?;
    let ended = batches::batch_integration(&mut *conn, batch).await?;
    let queued = batches::batch_request_waiting(&mut *conn, batch).await?;
    let wait_ended = batches::has_mark(&mut *conn, batch, BatchMark::WaitEnded).await?;
    let facts: Vec<BatchMemberFacts> = members.iter().map(|m| m.standing.clone()).collect();
    let readiness = (row.state == BatchState::Submitted && ended.is_none())
        .then(|| batch_readiness(&facts, wait_ended));
    let updating = next_version_runs(conn, &members).await?;
    Ok((
        BatchStanding {
            batch,
            state: row.state,
            members: facts,
            readiness,
            ended,
            queued,
            updating,
        },
        members,
    ))
}

/// Records, in the write that submits the batch's review, that the holder knows the batch is ready when some members integrate together right away, so fold tells the review lead and the holder only of a batch that becomes ready later.
pub(super) async fn mark_ready_at_submission(
    tx: &mut WriteTx,
    batch: ReviewBatchId,
    now: Timestamp,
) -> Result<(), ReviewError> {
    let (standing, _) = standing_on(tx.conn(), batch).await?;
    if let Some(BatchReadiness::Final { members }) = &standing.readiness
        && !members.is_empty()
    {
        batches::add_mark(tx, batch, BatchMark::Ready, now).await?;
    }
    Ok(())
}

impl ReviewService {
    /// In a project that does not integrate automatically, where no batch takes its turn by itself: tells the review lead and the batch's holder once, with `review.batch_ready` by fold, when a submitted batch that was not ready at its submission becomes ready, so one of them calls `integrate_review_batch`, and ends the turn of a batch with no member left to integrate together as `none`, which leaves its members to their own rules. Returns how many batches it told or ended.
    pub async fn settle_batches_by_hand(&self) -> Result<usize, ReviewError> {
        let mut ready = Vec::new();
        let mut empty = Vec::new();
        let mut read = self.store.read().begin().await.map_err(StoreError::from)?;
        for batch in batches::undecided_batches(&mut *read).await? {
            let (standing, _) = standing_on(&mut read, batch).await?;
            let Some(BatchReadiness::Final { members }) = standing.readiness else {
                continue;
            };
            if members.is_empty() {
                empty.push(batch);
            } else if !batches::has_mark(&mut *read, batch, BatchMark::Ready).await? {
                let holder = batches::get_batch(&mut *read, batch)
                    .await?
                    .ok_or_else(|| batch_not_found(batch))?
                    .holder;
                ready.push((batch, members, holder));
            }
        }
        read.commit().await.map_err(StoreError::from)?;
        let mut settled = 0;
        for batch in empty {
            self.end_turn(&Actor::System, batch, BatchOutcome::Nothing, None, &[])
                .await?;
            settled += 1;
        }
        for (batch, members, holder) in ready {
            let now = self.clock.now();
            let mut buffer = EventBuffer::new();
            let told = self
                .store
                .write(async |tx| {
                    if !batches::add_mark(tx, batch, BatchMark::Ready, now).await? {
                        return Ok::<_, ReviewError>(false);
                    }
                    let members: Vec<String> = members.iter().map(ToString::to_string).collect();
                    let event = NewEvent::new(types::REVIEW_BATCH_READY, EventActor::fold())?
                        .data(json!({
                            "batch": batch.to_string(),
                            "members": members,
                            "holder": holder.as_str(),
                        }))?;
                    buffer.append(tx, &event, now).await?;
                    Ok(true)
                })
                .await?;
            if told {
                self.bus.publish(buffer);
                settled += 1;
            }
        }
        Ok(settled)
    }

    /// Where the batch stands for integration. It reads only.
    pub async fn batch_standing(&self, batch: ReviewBatchId) -> Result<BatchStanding, ReviewError> {
        let mut read = self.store.read().begin().await.map_err(StoreError::from)?;
        let (standing, _) = standing_on(&mut read, batch).await?;
        read.commit().await.map_err(StoreError::from)?;
        Ok(standing)
    }

    /// The batch's integration with the revisions it published, for a view. It reads only.
    pub async fn batch_integration_view(
        &self,
        batch: ReviewBatchId,
    ) -> Result<BatchIntegrationView, ReviewError> {
        let standing = self.batch_standing(batch).await?;
        let revisions = batches::batch_revisions(self.store.read(), batch).await?;
        Ok(standing.view(revisions))
    }

    /// The proposals that batches and lanes hold back from integrating on their own: every member of a lane behind its front, every member of an open batch, whose review is not submitted yet, and every member of a submitted batch whose turn has not ended that waits for the others or integrates with them. A submitted batch whose members all have their final state is ready for its turn, unless a member of a lane ahead of a ready member is outside the batch, or fold failed to run its checks on the same version and main, which only a caller's integrate or a move of main tries again, or the author's update or a reviewer's fix of a member that integrates runs the checks of its next version, whose end tries again.
    pub(super) async fn batch_holds(&self) -> Result<BatchHolds, ReviewError> {
        self.batch_holds_in(&self.lane_places().await?).await
    }

    /// [`ReviewService::batch_holds`] for a caller that has read the lanes as `places`.
    pub(super) async fn batch_holds_in(
        &self,
        places: &[LanePlace],
    ) -> Result<BatchHolds, ReviewError> {
        let head = workspaces::head(self.store.read())
            .await?
            .ok_or(StoreError::Corrupt("refs.main"))?
            .number;
        let mut holds = BatchHolds::default();
        holds.held.extend(
            places
                .iter()
                .filter(|place| place.held())
                .map(|place| place.proposal),
        );
        let mut read = self.store.read().begin().await.map_err(StoreError::from)?;
        for open in batches::list_batches(&mut *read, true).await? {
            for member in batches::members(&mut *read, open.id).await? {
                if member.is_open() {
                    holds.held.insert(member.proposal);
                    holds.by_batch.insert(member.proposal, open.id);
                }
            }
        }
        for batch in batches::undecided_batches(&mut *read).await? {
            let (standing, members) = standing_on(&mut read, batch).await?;
            let Some(readiness) = &standing.readiness else {
                continue;
            };
            for member in &standing.members {
                if readiness.holds(&standing.members, member.proposal) {
                    holds.held.insert(member.proposal);
                    holds.by_batch.insert(member.proposal, batch);
                }
            }
            let BatchReadiness::Final { members: ready } = readiness else {
                continue;
            };
            // Members of one lane integrate together in one batch; a member ahead of them outside the batch goes first.
            if group_held(places, ready) {
                continue;
            }
            // A ready member whose update or reviewer's fix runs its checks would end that run as workspace_changed; the batch takes its turn once the run ends.
            if !standing.updating_among(ready).is_empty() {
                continue;
            }
            // The run is stored on the last member that merged, which is not the last ready member when that one conflicts, so the batch's own newest run decides.
            if let Some(newest) = checks::newest_batch_run(&mut *read, batch).await?
                && newest.reason == Some(RunReason::FoldFailed)
                && newest.base == head
            {
                let current: HashSet<i64> = members
                    .iter()
                    .filter(|member| ready.contains(&member.standing.proposal))
                    .filter_map(|member| member.facts.as_ref())
                    .map(|facts| facts.target.version_id)
                    .collect();
                let checked = checks::run_member_versions(&mut *read, newest.id).await?;
                if checked.iter().all(|version| current.contains(version)) {
                    if let Some(proposal) = newest.proposal {
                        let run = BlockedRun::of(&newest, BlockedReason::FoldFailed);
                        holds.blocked.insert(batch, (proposal, run));
                    }
                    continue;
                }
            }
            holds.ready.push(batch);
        }
        read.commit().await.map_err(StoreError::from)?;
        Ok(holds)
    }

    /// Ends the wait of every submitted batch whose review was submitted [`BATCH_WAIT`] ago or longer by the clock's time, each in its own transaction: from then on its members without a final state are out of its turn, so the approved members integrate together and the others later on their own rules. Each gets `review.batch_wait_ended` by fold, whose `left` names the members that waited and tells the review lead about them; it is empty for a batch that does not wait now, whose end keeps a member that waits later from holding it. Returns how many batches let members go.
    ///
    /// [`BATCH_WAIT`]: fold_core::reviews::batches::BATCH_WAIT
    pub async fn end_due_batch_waits(&self) -> Result<usize, ReviewError> {
        let now = self.clock.now();
        let Some(cutoff) = batch_wait_cutoff(now) else {
            return Ok(0);
        };
        let mut ended = 0;
        for batch in batches::due_batch_waits(self.store.read(), cutoff).await? {
            let mut buffer = EventBuffer::new();
            let left = self
                .store
                .write(async |tx| {
                    let (standing, _) = standing_on(tx.conn(), batch).await?;
                    let left = match standing.readiness {
                        Some(BatchReadiness::Waiting { pending }) => pending,
                        Some(BatchReadiness::Final { .. }) => Vec::new(),
                        None => return Ok::<_, ReviewError>(false),
                    };
                    if !batches::add_mark(tx, batch, BatchMark::WaitEnded, now).await? {
                        return Ok(false);
                    }
                    let names: Vec<String> = left.iter().map(ToString::to_string).collect();
                    let event = NewEvent::new(types::REVIEW_BATCH_WAIT_ENDED, EventActor::fold())?
                        .data(json!({"batch": batch.to_string(), "left": names}))?;
                    buffer.append(tx, &event, now).await?;
                    Ok(!left.is_empty())
                })
                .await?;
            self.bus.publish(buffer);
            if left {
                tracing::info!(batch = %batch, "the wait of a review batch ended; its members without a final state left its turn");
                ended += 1;
            }
        }
        Ok(ended)
    }

    /// Tells the review lead, with `review.batch_waiting` by fold, about each member of a submitted batch whose current version has only comments while the batch waits: its reviewer must approve or request changes before the approved members integrate. Each member version is told once, so a pass over the batches that finds nothing new writes nothing. Returns how many it told.
    pub async fn note_batch_waits(&self) -> Result<usize, ReviewError> {
        let mut waits = Vec::new();
        let mut read = self.store.read().begin().await.map_err(StoreError::from)?;
        for batch in batches::undecided_batches(&mut *read).await? {
            let (standing, members) = standing_on(&mut read, batch).await?;
            if !matches!(standing.readiness, Some(BatchReadiness::Waiting { .. })) {
                continue;
            }
            for member in members {
                let Some(facts) = member.facts else {
                    continue;
                };
                let verdicts: Vec<_> = facts.reviews.iter().map(|review| review.verdict).collect();
                if waits_on_comment(&member.standing.standing, &verdicts) {
                    waits.push((batch, facts));
                }
            }
        }
        read.commit().await.map_err(StoreError::from)?;
        let mut told = 0;
        for (batch, facts) in waits {
            let now = self.clock.now();
            let mut buffer = EventBuffer::new();
            let noted = self
                .store
                .write(async |tx| {
                    if !batches::note_batch_wait(tx, batch, facts.target.version_id, now).await? {
                        return Ok(false);
                    }
                    let event = NewEvent::new(types::REVIEW_BATCH_WAITING, EventActor::fold())?
                        .task(facts.proposal.task)
                        .proposal(facts.proposal.id)
                        .data(json!({
                            "batch": batch.to_string(),
                            "version": facts.target.version,
                        }))?;
                    buffer.append(tx, &event, now).await?;
                    Ok::<_, ReviewError>(true)
                })
                .await?;
            if noted {
                self.bus.publish(buffer);
                told += 1;
            }
        }
        Ok(told)
    }

    /// Integrates the approved members of a submitted batch together, by an agent that decides reviews or a named human, once every member has its final state for the batch. A member that went back to its author, was taken out, ended, or waits for a human or for a member that is not in the integration is left out and integrates later on its own rules. The integration is one turn of the project's integration mutex: the members merge onto main in dependency order, the integration checks run once on the whole merge, and on a pass one transaction publishes one revision per member and completes each task. A member that conflicts, or whose `[[serial]]` lane names a `refresh` and moved since its base on main or through an earlier member, integrates on its own after the others, which gives its conflict or the lane's refresh alone to the reviewer that approved it; a failed check run integrates the members one at a time, each with its own run. A member whose own integration fold refuses is named in the answer's `refused`, and the others integrate. When the project has integration checks, the batch waits in the integration queue and the answer is `Queued`; one message from fold then tells the caller every member that was refused or conflicts. Integrating one member alone with `integrate_proposal` stays possible.
    ///
    /// Refusals: `review_batch_not_found`; `invalid_request` with the reason `batch_not_submitted` for an open or closed batch, `batch_waiting` while a member has no final state (details list them), `batch_integrated` once the batch's turn ended, and `integration_queued` while a request of the batch waits; `update_checks_running` while the author's update or a reviewer's fix of a member that integrates runs the checks of its next version; and the caller gates of `integrate_proposal` for each member, such as `author_cannot_integrate` for the agent that wrote a member's current version.
    pub async fn integrate_review_batch(
        &self,
        actor: &Actor,
        batch: ReviewBatchId,
    ) -> Result<BatchIntegration, ReviewError> {
        let members = self.batch_plan(actor, batch, false).await?;
        if self.batch_checks_may_run(&members).await? {
            self.queue_batch(actor, batch).await?;
            return Ok(BatchIntegration::Queued);
        }
        let _serial = self.integration.lock().await;
        self.batch_turn_locked(actor, batch, false)
            .await?
            .ok_or_else(|| held_batch_refusal(batch).into())
    }

    /// The automatic turn of a ready batch, as fold. `None` when main's invalid checks file holds it; main's next revision is an event that tries again.
    pub(super) async fn integrate_batch_automatically(
        &self,
        batch: ReviewBatchId,
    ) -> Result<Option<BatchIntegration>, ReviewError> {
        let _serial = self.integration.lock().await;
        self.batch_turn_locked(&Actor::System, batch, true).await
    }

    /// Whether the integration checks can run for the members: the checks file of a member's version or of main names an integration check.
    async fn batch_checks_may_run(&self, members: &[MemberPlan]) -> Result<bool, ReviewError> {
        for member in members {
            if self.integration_checks_may_run(member.proposal).await? {
                return Ok(true);
            }
        }
        Ok(false)
    }

    /// The members that integrate together, in merge order, read and checked on one read: the batch must be submitted, with its turn not ended and every member's final state known, and every member must pass the caller gates for `actor`. Empty when no member is ready.
    async fn batch_plan(
        &self,
        actor: &Actor,
        batch: ReviewBatchId,
        automatic: bool,
    ) -> Result<Vec<MemberPlan>, ReviewError> {
        let mut read = self.store.read().begin().await.map_err(StoreError::from)?;
        let standing = agents::standing_of(&mut *read, actor).await?;
        let caller = caller_facts(actor, standing, automatic)?;
        let (standing, mut members) = standing_on(&mut read, batch).await?;
        read.commit().await.map_err(StoreError::from)?;
        if let Some(ended) = &standing.ended {
            return Err(FoldError::new(
                codes::INVALID_REQUEST,
                format!("the integration of {batch} ended already"),
            )
            .with_details([
                ("reason", json!("batch_integrated")),
                ("batch", json!(batch.to_string())),
                ("outcome", json!(ended.outcome.as_str())),
            ])
            .with_hint("integrate a member that is left with integrate_proposal")
            .into());
        }
        let order = match standing.readiness {
            None => {
                return Err(FoldError::new(
                    codes::INVALID_REQUEST,
                    format!("{batch} is {}, not submitted", standing.state.as_str()),
                )
                .with_details([
                    ("reason", json!("batch_not_submitted")),
                    ("batch", json!(batch.to_string())),
                ])
                .with_hint("a batch integrates once its review is submitted with submit_batch_review; integrate a member alone with integrate_proposal")
                .into());
            }
            Some(BatchReadiness::Waiting { pending }) => {
                let pending: Vec<String> = pending.iter().map(ToString::to_string).collect();
                return Err(FoldError::new(
                    codes::INVALID_REQUEST,
                    format!("members of {batch} have no final state yet"),
                )
                .with_details([
                    ("reason", json!("batch_waiting")),
                    ("batch", json!(batch.to_string())),
                    ("pending", json!(pending)),
                ])
                .with_hint("each pending member needs its verdict; integrate a member alone with integrate_proposal")
                .into());
            }
            Some(BatchReadiness::Final { members }) => members,
        };
        let mut plans = Vec::with_capacity(order.len());
        for proposal in order {
            let Some(index) = members
                .iter()
                .position(|member| member.standing.proposal == proposal)
            else {
                continue;
            };
            let member = members.swap_remove(index);
            let (Some(facts), MemberStanding::Approved { waits_for }) =
                (member.facts, member.standing.standing)
            else {
                continue;
            };
            match decide(&facts, &caller, None) {
                Ok(()) | Err(GateRefusal::PrerequisitesNotDone { .. }) => {}
                Err(refusal) => {
                    return Err(FoldError::from(refusal)
                        .with_details([
                            ("batch", json!(batch.to_string())),
                            ("proposal", json!(proposal.to_string())),
                        ])
                        .into());
                }
            }
            let update = standing
                .updating
                .iter()
                .find(|(member, _)| *member == proposal)
                .map(|(_, run)| *run);
            policy::can_integrate_while_updating(update.is_some())
                .map_err(|denied| update_refusal(denied, proposal, facts.target.version, update))?;
            plans.push(MemberPlan {
                proposal,
                task: facts.proposal.task,
                version: facts.target.version,
                version_id: facts.target.version_id,
                base_tree: facts.target.base_tree,
                tree: facts.target.tree,
                workspace: facts.live_workspace,
                waits_for,
            });
        }
        let places = self.lane_places().await?;
        let members: Vec<ProposalId> = plans.iter().map(|plan| plan.proposal).collect();
        if group_held(&places, &members)
            && let Some(place) = places
                .iter()
                .find(|place| members.contains(&place.proposal) && place.held())
        {
            return Err(lane_held_refusal(place).into());
        }
        Ok(plans)
    }

    /// One turn of the batch under the integration mutex, which the caller holds: the attempts of the members together, then the members it took out on their own. `None` when main's invalid checks file holds the batch.
    async fn batch_turn_locked(
        &self,
        actor: &Actor,
        batch: ReviewBatchId,
        automatic: bool,
    ) -> Result<Option<BatchIntegration>, ReviewError> {
        let mut carried = None;
        for _ in 0..ATTEMPTS {
            let attempt = self
                .batch_attempt(actor, batch, automatic, &mut carried)
                .await;
            if !matches!(attempt, Err(Step::Retry)) {
                self.end_carried(&mut carried).await?;
            }
            match attempt {
                Ok(done) => return self.after_attempt(actor, batch, automatic, done).await,
                Err(Step::Retry) => continue,
                Err(Step::Failed(error)) => return Err(error),
            }
        }
        self.end_carried(&mut carried).await?;
        Err(FoldError::new(
            codes::HEAD_MOVED,
            format!("main moved during each of {ATTEMPTS} integration attempts of {batch}"),
        )
        .with_hint("call integrate_review_batch again")
        .into())
    }

    async fn batch_attempt(
        &self,
        actor: &Actor,
        batch: ReviewBatchId,
        automatic: bool,
        carried: &mut Option<PassedRun>,
    ) -> Result<Attempted, Step> {
        let head = workspaces::head(self.store.read())
            .await?
            .ok_or(StoreError::Corrupt("refs.main"))?;
        let members = self.batch_plan(actor, batch, automatic).await?;
        if members.is_empty() {
            return Ok(Attempted::Nothing);
        }
        let locks = self
            .workspaces
            .lock_for_batch_integration(members.iter().filter_map(|m| m.workspace).collect())
            .await;
        let mut tree = head.tree_hash;
        let mut merged: Vec<(MemberPlan, ObjectHash)> = Vec::new();
        let mut set_aside: Vec<MemberPlan> = Vec::new();
        let mut aside: BTreeSet<TaskId> = BTreeSet::new();
        for member in members {
            if member.waits_for.iter().any(|task| aside.contains(task)) {
                aside.insert(member.task);
                set_aside.push(member);
                continue;
            }
            // `tree` holds main and the members merged before this one, so a lane that either moved since the member's base is due; the member's own turn records the refresh.
            if self.refresh_due(member.proposal, tree).await?.is_some() {
                aside.insert(member.task);
                set_aside.push(member);
                continue;
            }
            match self
                .workspaces
                .merge_for_integration(&locks, member.base_tree, tree, member.tree)
                .await
                .map_err(ReviewError::from)?
            {
                MergeOutcome::Merged { tree_hash } => {
                    tree = tree_hash;
                    merged.push((member, tree_hash));
                }
                MergeOutcome::Conflicted(_) => {
                    aside.insert(member.task);
                    set_aside.push(member);
                }
            }
        }
        let Some((last, _)) = merged.last() else {
            return Ok(Attempted::Published {
                revisions: Vec::new(),
                set_aside,
            });
        };
        let versions: Vec<i64> = merged.iter().map(|(member, _)| member.version_id).collect();
        let at = Integrating {
            proposal: last.proposal,
            task: last.task,
            version: last.version,
            head: head.number,
            head_tree: head.tree_hash,
            merged: tree,
            batch: Some(batch),
            members: &versions,
        };
        match self
            .integration_checks(actor, Checked::Proposal(at), carried)
            .await?
        {
            IntegrationChecks::None | IntegrationChecks::Passed => {}
            IntegrationChecks::Failed(run) => {
                let mut members: Vec<MemberPlan> = merged.into_iter().map(|(m, _)| m).collect();
                members.extend(set_aside);
                return Ok(Attempted::ChecksFailed { run, members });
            }
            IntegrationChecks::FoldFailed(run) => {
                return Err(Step::Failed(fold_failed_refusal(at, run).into()));
            }
            IntegrationChecks::SetupFailed(run) => {
                return Err(Step::Failed(setup_failed_refusal(at, run).into()));
            }
            IntegrationChecks::Held => return Ok(Attempted::Held),
        }
        // Allocated in their own write, so a failed attempt never gives its numbers to a later one.
        let count = merged.len();
        let numbers = self
            .store
            .write(async |tx| {
                let mut numbers = Vec::with_capacity(count);
                for _ in 0..count {
                    numbers.push(counters::allocate(tx, IdKind::Integration).await?);
                }
                Ok::<_, StoreError>(numbers)
            })
            .await?;
        let now = self.clock.now();
        let mut parent = head.hash;
        let mut previous = head.number;
        let mut written: Vec<(IntegrationId, RevisionId, StoredRevision)> = Vec::new();
        for ((_, tree), number) in merged.iter().zip(numbers) {
            let integration =
                IntegrationId::from_number(number).ok_or(StoreError::Corrupt("counters.next"))?;
            let next = RevisionId::from_number(previous.number().saturating_add(1))
                .ok_or(StoreError::Corrupt("revisions.number"))?;
            let revision = Revision {
                tree: *tree,
                parent: Some(parent),
                number: next,
                integration: Some(integration),
                created_at: now,
            };
            let stored = self
                .workspaces
                .write_integration_revision(&locks, revision)
                .await
                .map_err(ReviewError::from)?;
            parent = stored.hash();
            written.push((integration, previous, stored));
            previous = next;
        }
        #[cfg(feature = "failpoints")]
        fail::fail_point!("batch_integration_after_objects", |_| Err(Step::from(
            fired("batch_integration_after_objects")
        )));
        let plans: Vec<Plan> = merged.iter().map(|(m, _)| m.plan(automatic)).collect();
        let mut human: Option<(usize, HumanResolution)> = None;
        for (index, (plan, (_, tree))) in plans.iter().zip(&merged).enumerate() {
            if let Some(found) = self.human_resolution(plan, *tree).await? {
                human = Some((index, found));
                break;
            }
        }
        let run = carried.as_ref().map(|passed| passed.run.id);
        let commits: Vec<Commit<'_>> = plans
            .iter()
            .zip(&written)
            .enumerate()
            .map(|(index, (plan, (integration, before, stored)))| Commit {
                actor,
                plan,
                head: *before,
                stored,
                integration: *integration,
                now,
                human: human
                    .as_ref()
                    .filter(|(at, _)| *at == index)
                    .map(|(_, found)| found),
                checks: if index == 0 { carried.as_ref() } else { None },
                batch: Some(batch),
            })
            .collect();
        let published: Vec<Value> = merged
            .iter()
            .zip(&written)
            .map(|((member, _), (integration, _, stored))| {
                json!({
                    "proposal": member.proposal.to_string(),
                    "task": member.task.to_string(),
                    "version": member.version,
                    "integration": integration.to_string(),
                    "revision": stored.revision().number.to_string(),
                })
            })
            .collect();
        let label = actor.event_actor();
        let mut buffer = EventBuffer::new();
        let archived = self
            .store
            .write(async |tx| {
                let mut archived = Vec::new();
                for (index, commit) in commits.iter().enumerate() {
                    if index == 1 {
                        #[cfg(feature = "failpoints")]
                        fail::fail_point!("batch_integration_in_transaction", |_| Err(Step::from(
                            fired("batch_integration_in_transaction")
                        )));
                    }
                    archived.extend(commit.run(tx, &mut buffer).await?);
                }
                if !batches::end_batch_integration(tx, batch, BatchOutcome::Together, run, now)
                    .await?
                {
                    return Err(Step::Retry);
                }
                let event = turn_event(&label, batch, BatchOutcome::Together, run, &published)?;
                buffer.append(tx, &event, now).await?;
                Ok::<_, Step>(archived)
            })
            .await?;
        drop(commits);
        drop(locks);
        self.bus.publish(buffer);
        for workspace in archived {
            self.workspaces.detach_live(workspace).await;
        }
        self.follow_main_in_check_dir(tree);
        for held in self.checks.take_held() {
            self.serve_queued(
                held.id,
                held.actor,
                held.proposal,
                held.version,
                held.expected_version,
            );
        }
        let revisions = merged
            .iter()
            .zip(&written)
            .map(|((member, _), (_, _, stored))| MemberIntegration {
                proposal: member.proposal,
                outcome: IntegrationOutcome::Succeeded {
                    revision: stored.revision().number,
                },
            })
            .collect::<Vec<_>>();
        self.find_queue_conflicts_later(previous);
        tracing::info!(batch = %batch, members = revisions.len(), revision = %previous, "review batch integrated");
        Ok(Attempted::Published {
            revisions,
            set_aside,
        })
    }

    /// What follows an attempt in the same turn: the members it took out integrate on their own, a failed run integrates every member one at a time, and the turn's end is recorded when its transaction did not record it.
    async fn after_attempt(
        &self,
        actor: &Actor,
        batch: ReviewBatchId,
        automatic: bool,
        attempted: Attempted,
    ) -> Result<Option<BatchIntegration>, ReviewError> {
        match attempted {
            Attempted::Held => Ok(None),
            Attempted::Nothing => {
                self.end_turn(actor, batch, BatchOutcome::Nothing, None, &[])
                    .await?;
                Ok(Some(BatchIntegration::Nothing))
            }
            Attempted::Published {
                mut revisions,
                set_aside,
            } => {
                let together = !revisions.is_empty();
                let (alone, refused) = self.one_at_a_time(actor, automatic, set_aside).await;
                if !together {
                    self.end_turn(actor, batch, BatchOutcome::Nothing, None, &alone)
                        .await?;
                }
                revisions.extend(alone);
                Ok(Some(BatchIntegration::Together {
                    members: revisions,
                    refused,
                }))
            }
            Attempted::ChecksFailed { run, members } => {
                tracing::info!(batch = %batch, run = %run, "the integration checks of a batch failed; its members integrate one at a time");
                let (alone, refused) = self.one_at_a_time(actor, automatic, members).await;
                self.end_turn(actor, batch, BatchOutcome::OneAtATime, Some(run), &alone)
                    .await?;
                Ok(Some(BatchIntegration::OneAtATime {
                    run,
                    members: alone,
                    refused,
                }))
            }
        }
    }

    /// Integrates each member on its own, in order, under the mutex the caller holds; a member that needs one that did not integrate is left for its own rules. A member fold refuses is collected, not told: the batch's caller hears of every one together.
    async fn one_at_a_time(
        &self,
        actor: &Actor,
        automatic: bool,
        members: Vec<MemberPlan>,
    ) -> (Vec<MemberIntegration>, Vec<MemberRefusal>) {
        let mut left: BTreeSet<TaskId> = BTreeSet::new();
        let mut done = Vec::new();
        let mut refused = Vec::new();
        for member in members {
            if member.waits_for.iter().any(|task| left.contains(task)) {
                left.insert(member.task);
                continue;
            }
            let request = IntegrationRequest::Proposal {
                proposal: member.proposal,
                expected_version: Some(member.version),
                automatic,
            };
            let integrated = match self.integrate_locked(actor, request).await {
                Ok(Integrated::Succeeded(revision)) => {
                    Ok(IntegrationOutcome::Succeeded { revision })
                }
                Ok(Integrated::Conflicted(conflicts)) => {
                    Ok(IntegrationOutcome::Conflicted(conflicts))
                }
                Ok(Integrated::ChecksFailed(run)) => Ok(IntegrationOutcome::ChecksFailed { run }),
                Ok(Integrated::Held) => Err(held_refusal(member.proposal).into()),
                Err(error) => Err(error),
            };
            if !matches!(integrated, Ok(IntegrationOutcome::Succeeded { .. })) {
                left.insert(member.task);
            }
            match integrated {
                Ok(outcome) => done.push(MemberIntegration {
                    proposal: member.proposal,
                    outcome,
                }),
                Err(error) => {
                    tracing::warn!(proposal = %member.proposal, code = error.log_code(), "a member of a batch did not integrate on its own");
                    refused.push(MemberRefusal::new(member.proposal, &error));
                }
            }
        }
        (done, refused)
    }

    /// Records the end of a batch's turn that published nothing together, with `review.batch_integrated` naming the members that integrated on their own.
    async fn end_turn(
        &self,
        actor: &Actor,
        batch: ReviewBatchId,
        outcome: BatchOutcome,
        run: Option<CheckRunId>,
        members: &[MemberIntegration],
    ) -> Result<(), ReviewError> {
        let published: Vec<Value> = members
            .iter()
            .filter_map(|member| match member.outcome {
                IntegrationOutcome::Succeeded { revision } => Some(json!({
                    "proposal": member.proposal.to_string(),
                    "revision": revision.to_string(),
                })),
                _ => None,
            })
            .collect();
        let label = actor.event_actor();
        let now = self.clock.now();
        let mut buffer = EventBuffer::new();
        self.store
            .write(async |tx| {
                if batches::end_batch_integration(tx, batch, outcome, run, now).await? {
                    let event = turn_event(&label, batch, outcome, run, &published)?;
                    buffer.append(tx, &event, now).await?;
                }
                Ok::<_, ReviewError>(())
            })
            .await?;
        self.bus.publish(buffer);
        Ok(())
    }

    /// Stores the request of the batch with `integration.queued`, then runs the batch's turn in the background after the integrations ahead of it. A second request while one waits is refused at once.
    async fn queue_batch(&self, actor: &Actor, batch: ReviewBatchId) -> Result<(), ReviewError> {
        let now = self.clock.now();
        let label = actor.event_actor();
        let mut buffer = EventBuffer::new();
        let id = self
            .store
            .write(async |tx| {
                if batches::batch_request_waiting(tx.conn(), batch).await? {
                    return Err(already_queued_batch(batch).into());
                }
                let id = batches::insert_batch_request(tx, batch, label.as_str(), now).await?;
                let event = NewEvent::new(types::INTEGRATION_QUEUED, label.clone())?
                    .data(json!({"batch": batch.to_string()}))?;
                buffer.append(tx, &event, now).await?;
                Ok::<_, ReviewError>(id)
            })
            .await?;
        self.bus.publish(buffer);
        self.serve_batch_request(id, actor.clone(), batch);
        Ok(())
    }

    /// Serves one stored batch request in its turn and ends it with `integration.unqueued`. A refusal the turn meets goes to the caller as a message from fold, and so does one message that names every member that was refused or conflicts; a success and failed checks of a member send their own messages.
    fn serve_batch_request(&self, id: i64, actor: Actor, batch: ReviewBatchId) {
        let service = self.clone();
        let ticket = self.checks.ticket();
        self.checks.spawn(async move {
            ticket.turn().await;
            let turn = {
                let _serial = service.integration.lock().await;
                service.batch_turn_locked(&actor, batch, false).await
            };
            let untold = match turn {
                Ok(Some(done)) => member_refusals_text(batch, done),
                Ok(None) => Some(batch_refusal_text(batch, &held_batch_refusal(batch).into())),
                Err(error) => {
                    tracing::info!(batch = %batch, code = error.log_code(), "a queued batch integration was refused");
                    Some(batch_refusal_text(batch, &error))
                }
            };
            if let Some(text) = untold
                && let Err(failed) = service.tell_batch_caller(&actor, batch, text).await
            {
                tracing::warn!(batch = %batch, code = failed.log_code(), "the refusal of a queued batch integration could not be told");
            }
            if let Err(error) = service.end_batch_request(id, batch).await {
                tracing::warn!(batch = %batch, code = error.log_code(), "a queued batch integration could not end; the next daemon start serves it again");
            }
            drop(ticket);
        });
    }

    async fn end_batch_request(&self, id: i64, batch: ReviewBatchId) -> Result<(), ReviewError> {
        let now = self.clock.now();
        let mut buffer = EventBuffer::new();
        self.store
            .write(async |tx| {
                if !batches::end_batch_request(tx, id, now).await? {
                    return Ok(());
                }
                let event = NewEvent::new(types::INTEGRATION_UNQUEUED, EventActor::fold())?
                    .data(json!({"batch": batch.to_string()}))?;
                buffer.append(tx, &event, now).await?;
                Ok::<_, ReviewError>(())
            })
            .await?;
        self.bus.publish(buffer);
        Ok(())
    }

    /// Queues again, in their order, the batch integrations a stopped daemon left waiting. Returns how many were queued.
    pub(super) async fn requeue_batch_requests(&self) -> Result<usize, ReviewError> {
        let mut queued = 0;
        for request in batches::waiting_batch_requests(self.store.read()).await? {
            let Some(actor) = queued_actor(&request.actor) else {
                self.end_batch_request(request.id, request.batch).await?;
                continue;
            };
            self.serve_batch_request(request.id, actor, request.batch);
            queued += 1;
        }
        Ok(queued)
    }

    /// Sends `text` to the agent or the human that queued the batch's integration, linked to the task of the batch's first member.
    async fn tell_batch_caller(
        &self,
        actor: &Actor,
        batch: ReviewBatchId,
        text: String,
    ) -> Result<(), ReviewError> {
        let Some(first) = batches::members(self.store.read(), batch)
            .await?
            .into_iter()
            .next()
        else {
            return Ok(());
        };
        self.tell_queued_caller(actor, (first.task, None), text)
            .await
    }
}

/// `review.batch_integrated`: how the batch's turn ended and the members it published, each with its revision.
fn turn_event(
    label: &EventActor,
    batch: ReviewBatchId,
    outcome: BatchOutcome,
    run: Option<CheckRunId>,
    members: &[Value],
) -> Result<NewEvent, fold_core::EventError> {
    NewEvent::new(types::REVIEW_BATCH_INTEGRATED, label.clone())?.data(json!({
        "batch": batch.to_string(),
        "outcome": outcome.as_str(),
        "run": run.map(|run| run.to_string()),
        "members": members,
    }))
}

/// The answer to a batch's integration that main's invalid checks file holds.
fn held_batch_refusal(batch: ReviewBatchId) -> FoldError {
    FoldError::new(
        codes::CHECKS_FILE_INVALID,
        format!("fold-checks.toml on main is not valid, so fold did not integrate {batch}"),
    )
    .with_details([
        ("reason", json!("main")),
        ("batch", json!(batch.to_string())),
    ])
    .with_hint("integrate the batch again once fold-checks.toml is fixed on main; Needs you shows the file and the line")
}

/// The refusal of a second request to integrate a batch whose integration waits in the queue already.
fn already_queued_batch(batch: ReviewBatchId) -> FoldError {
    FoldError::new(
        codes::INVALID_REQUEST,
        format!("an integration of {batch} is already queued"),
    )
    .with_details([
        ("reason", json!("integration_queued")),
        ("batch", json!(batch.to_string())),
    ])
    .with_hint("fold integrates it in its turn and sends each member's result as a message")
}

/// The message of a queued batch integration that did not happen.
fn batch_refusal_text(batch: ReviewBatchId, error: &ReviewError) -> String {
    format!("fold did not integrate {batch}: {}", refusal_text(error))
}

/// The message of a queued batch integration whose turn left members that fold refused or that conflict with main, a line for each; `None` when there is none.
fn member_refusals_text(batch: ReviewBatchId, done: BatchIntegration) -> Option<String> {
    let (members, refused) = match done {
        BatchIntegration::Together { members, refused }
        | BatchIntegration::OneAtATime {
            members, refused, ..
        } => (members, refused),
        BatchIntegration::Nothing | BatchIntegration::Queued => return None,
    };
    let conflicted = members.iter().filter_map(|member| match &member.outcome {
        IntegrationOutcome::Conflicted(conflicts) => Some(MemberRefusal::new(
            member.proposal,
            &integration_conflicted(member.proposal, conflicts).into(),
        )),
        _ => None,
    });
    let lines: Vec<String> = conflicted
        .chain(refused)
        .map(|member| {
            let reason = member
                .reason
                .map(|reason| format!(", {reason}"))
                .unwrap_or_default();
            format!(
                "{} ({}{reason}): {}",
                member.proposal, member.code, member.text
            )
        })
        .collect();
    (!lines.is_empty()).then(|| {
        format!(
            "fold did not integrate every member of {batch}:\n{}",
            lines.join("\n")
        )
    })
}
