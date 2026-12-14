use fold_core::checkpoint_policy::AutoReason;
use fold_core::claims::stale_cutoff;
use fold_core::events::types;
use fold_core::merge::ConflictReport;
use fold_core::object::ObjectHash;
use fold_core::policy::AgentStanding;
use fold_core::reviews::checks::Purpose;
use fold_core::reviews::{HumanReviewMark, ReviewFact, Verdict, human_approval_standing};
use fold_core::reviews::{MAX_REASON_CHARS, ProposalIntent, intent_coverage, proposal_intent};
use fold_core::status::ProposalFact;
use fold_core::tree::ChangeCounts;
use fold_core::{
    Actor, AgentActor, ChangesetId, CheckRunId, EventActor, FoldError, HumanName, IdKind, NewEvent,
    ProposalId, RevisionId, TaskId, TaskStatus, Timestamp, WorkerName, WorkspaceId, codes, policy,
};
use fold_store::reviews::{
    self, EndedProposalsPage, NewProposal, NewVersion, ProposalRow, ProposalState, RetiredState,
    VersionRow,
};
use fold_store::tasks::{TaskRow, claims};
use fold_store::workspaces::{self, WorkspaceRow, WorkspaceState};
use fold_store::{SqliteConnection, StoreError, WriteTx, agents, counters, tasks};
use fold_vcs::restore::differs_from_latest;
use serde_json::json;

use super::batches::close_batch_of;
use super::changes::ConflictOnly;
use super::checks::{GateDecision, Waiting};
use super::human_review::{
    awaiting_human_review_in, clear_since_last_proposal, tell_main_mark_cleared, waiting_for,
};
use super::{ReviewError, ReviewService};
use crate::services::events::EventBuffer;
use crate::services::messages::tell_main_in_tx;
use crate::services::page_limit;
use crate::services::tasks::{
    closed_refusal, proposal_kind_refusal, recompute, task_in_main_area, task_not_found, worker_row,
};
use crate::services::workspaces::{
    ArchiveReason, ProposalSnapshot, StateRef, archive_in_tx, auto_checkpoint_in_tx, file_path,
};

/// The longest proposal title, in characters.
const MAX_TITLE_CHARS: usize = 200;

/// The next step of `proposal_not_open` that every caller can take.
const SEE_STATE: &str = "call get_proposal to see its state";

/// Whose move it is on an open proposal. It follows the status rule, so a proposal `WithReviewer` is a task in Review.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Turn {
    WithReviewer,
    WithAuthor,
}

impl Turn {
    pub fn as_str(self) -> &'static str {
        match self {
            Turn::WithReviewer => "with_reviewer",
            Turn::WithAuthor => "with_author",
        }
    }

    /// `None` for a closed or integrated proposal.
    fn of(row: &ProposalRow) -> Option<Turn> {
        if row.state != ProposalState::Open {
            return None;
        }
        Some(
            // A conflict at integration waits for the reviewer that fixes it, not the author.
            match ProposalFact::open(row.changes_requested, row.checks_failed) {
                ProposalFact::WithAuthor => Turn::WithAuthor,
                ProposalFact::WithReviewer | ProposalFact::None => Turn::WithReviewer,
            },
        )
    }
}

/// Where a task's human review mark stands on a proposal's current version.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum HumanApproval {
    /// The task has no mark, so no human approval is asked for.
    NotRequired,
    /// The mark waits for an approval by a human it accepts.
    Waiting,
    /// A human the mark accepts approved, and no later `request_changes` withdrew it.
    Approved,
}

impl HumanApproval {
    /// `facts` are the reviews of the current version; `kept` is the human approval of an earlier version that stands on it because every version since only resolves an integration conflict.
    pub fn of(mark: Option<&HumanReviewMark>, facts: &[ReviewFact], kept: bool) -> Self {
        match mark {
            None => HumanApproval::NotRequired,
            Some(mark) if kept || human_approval_standing(Some(mark), facts, None) => {
                HumanApproval::Approved
            }
            Some(_) => HumanApproval::Waiting,
        }
    }

    pub fn as_str(self) -> &'static str {
        match self {
            HumanApproval::NotRequired => "not_required",
            HumanApproval::Waiting => "waiting",
            HumanApproval::Approved => "approved",
        }
    }
}

/// A proposal with public ids only.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ProposalSummary {
    pub id: ProposalId,
    pub task: TaskId,
    pub title: String,
    pub author: WorkerName,
    pub state: ProposalState,
    pub conflicted: bool,
    /// The integration checks of the current version failed, so the proposal is with its author until a new version.
    pub checks_failed: bool,
    /// A request to integrate the current version waits in the integration queue; it ends when fold integrates, refuses or sends the proposal back.
    pub integration_queued: bool,
    pub current_version: u32,
    pub review_claim: Option<WorkerName>,
    /// The task's human review mark as it stands now.
    pub human_review: Option<HumanReviewMark>,
    pub turn: Option<Turn>,
    /// The latest verdict on the current version; comments are not verdicts.
    pub latest_verdict: Option<Verdict>,
    /// Where the human review mark stands on the current version, as the integration gate reads it for an agent. It tells an agent's approval that still waits for a human from a full one.
    pub human_approval: HumanApproval,
    /// `human_approval` is `Approved` only because a human approval of an earlier version is kept on a conflict-only version: no human approved the current version itself.
    pub human_approval_kept: bool,
    /// The current version changes `fold-checks.toml` against its base, whether or not the task has a human review mark.
    pub changes_checks_file: bool,
    pub close_reason: Option<String>,
    pub created_at: Timestamp,
    pub updated_at: Timestamp,
    pub closed_at: Option<Timestamp>,
}

impl ProposalSummary {
    /// `facts` are the reviews of the current version and `kept` the kept human approval of [`HumanApproval::of`]; a row without a human review mark needs neither.
    fn new(row: ProposalRow, facts: &[ReviewFact], kept: bool) -> Self {
        let mark = row.human_review.as_ref();
        let human_approval = HumanApproval::of(mark, facts, kept);
        let human_approval_kept = human_approval == HumanApproval::Approved
            && !human_approval_standing(mark, facts, None);
        Self {
            turn: Turn::of(&row),
            latest_verdict: row.latest_verdict,
            human_approval,
            human_approval_kept,
            changes_checks_file: row.changes_checks_file,
            id: row.id,
            task: row.task,
            title: row.title,
            author: row.author,
            state: row.state,
            conflicted: row.conflicted,
            checks_failed: row.checks_failed,
            integration_queued: row.integration_queued,
            current_version: row.current_version,
            review_claim: row.review_claim,
            human_review: row.human_review,
            close_reason: row.close_reason,
            created_at: row.created_at,
            updated_at: row.updated_at,
            closed_at: row.closed_at,
        }
    }
}

/// One version: what it was based on, the tree it proposes with the file counts of its head changeset, what it is for, and the author's evidence.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct VersionView {
    pub version: u32,
    pub base: RevisionId,
    pub tree: ObjectHash,
    pub changeset: ChangesetId,
    pub stats: ChangeCounts,
    pub evidence: Option<String>,
    /// How the change works in the code, part by part; `None` on a version made before intents existed.
    pub intent: Option<ProposalIntent>,
    pub created_by: String,
    pub created_at: Timestamp,
    /// A human made this version by editing the one before it in a human review, so it keeps that version's agent approvals until it is sent for review again.
    pub human_edit: bool,
    /// A human sent this version for review again, so the approvals it kept from the version before no longer count.
    pub review_again: bool,
    /// The review checkout in which the reviewer that holds the review claim fixed the version before; `created_by` is that reviewer. `None` for the author's versions and human edits.
    pub fixed_in_checkout: Option<WorkspaceId>,
    /// This version changes `fold-checks.toml` against its base; false for a version made before fold stored the flag.
    pub changes_checks_file: bool,
}

impl From<VersionRow> for VersionView {
    fn from(row: VersionRow) -> Self {
        Self {
            version: row.version,
            base: row.base,
            tree: row.tree,
            changeset: row.head_changeset,
            human_edit: is_human_edit(&row.created_by),
            stats: row.stats,
            evidence: row.evidence,
            intent: row.intent,
            created_by: row.created_by,
            created_at: row.created_at,
            review_again: row.review_again,
            fixed_in_checkout: row.fixed_in_checkout,
            changes_checks_file: row.changes_checks_file,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ProposalDetail {
    pub summary: ProposalSummary,
    /// Oldest first.
    pub versions: Vec<VersionView>,
    /// The version that was asked for, else the current one.
    pub selected: VersionView,
    /// The report of the latest conflicted integration of the selected version. A new version has none until an integration of it conflicts.
    pub conflict: Option<ConflictReport>,
    /// The status of the proposal's task as the board shows it.
    pub task_status: TaskStatus,
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct ProposalFilter {
    pub state: Option<ProposalState>,
    /// Only proposals that no reviewer holds: without an unreleased review claim, or with one whose lease has run out.
    pub unclaimed: bool,
    /// Only the newest this many, lowered to [`MAX_PROPOSAL_LIST`]; 0 is `invalid_request` and `None` lists all. With `open_and_page` it is the size of the page of proposals that are not open, and `None` is [`DEFAULT_PROPOSAL_LIST`].
    pub limit: Option<u32>,
    /// Reads in pages: the first page, with no `before`, holds every open proposal and the `limit` proposals that ended last, and a page with `before` holds the next older ended proposals, so a client that joins the pages sees each proposal once. The listing's `next_before` names the next page.
    pub open_and_page: bool,
    /// With `open_and_page`, only the proposals that ended before this ended proposal, by the time they ended and then their number; an open or unknown proposal is refused.
    pub before: Option<ProposalId>,
}

/// A proposal listing and the proposals that wait for one human's review.
#[derive(Debug, Clone)]
pub struct ProposalListing {
    pub proposals: Vec<ProposalSummary>,
    /// In number order.
    pub waiting_for_human: Vec<ProposalId>,
    /// With `open_and_page`, the `before` of the next page when older ended proposals remain: the one of the listing that ended first.
    pub next_before: Option<ProposalId>,
}

/// The most proposals one listing returns.
pub const MAX_PROPOSAL_LIST: u32 = 200;

/// The refusal of a cursor that is not an ended proposal: a cursor is the `next_cursor` of an earlier page, which only names an ended proposal.
fn cursor_refusal(code: &'static str, before: ProposalId, why: &str) -> ReviewError {
    FoldError::new(code, format!("cursor {before} {why}"))
        .with_details([("field", json!("cursor"))])
        .with_hint(
            "pass the next_cursor of the page before, or leave cursor out for the first page",
        )
        .into()
}

/// The cursor of the first read, the only one that the store can refuse: each later read starts after a row that the first returned.
fn named_cursor(filter: &ProposalFilter) -> Result<ProposalId, ReviewError> {
    filter
        .before
        .ok_or(StoreError::Corrupt("proposals.number"))
        .map_err(ReviewError::from)
}

/// The rows of one page of [`ProposalFilter::open_and_page`] in number order, with the `before` of the next page. The first page holds every open proposal and the newest ended ones; a later page holds the ended proposals that ended before the cursor proposal, in the order of [`reviews::list_ended_proposals_page`]. A proposal that ends after the first page is newer than every cursor, so it never comes again, and a client that joins the pages sees each proposal once. The ended proposals come from the keyset read, `size + 1` at a time, so the read holds the page and one row that tells whether an older page follows; the store read has no state filter, so a state filter keeps reading pages from the place the last one ended until it holds that many rows of the state or the ended proposals run out. An ended proposal holds no review claim, so `unclaimed_at` only narrows the open proposals.
async fn page_of_proposals(
    conn: &mut SqliteConnection,
    filter: &ProposalFilter,
    unclaimed_at: Option<Timestamp>,
    size: u32,
) -> Result<(Vec<ProposalRow>, Option<ProposalId>), ReviewError> {
    let mut rows = Vec::new();
    if filter.before.is_none() && matches!(filter.state, None | Some(ProposalState::Open)) {
        rows = reviews::list_proposals(&mut *conn, Some(ProposalState::Open), unclaimed_at).await?;
    }
    let wanted = |row: &ProposalRow| match filter.state {
        None => true,
        Some(state) => row.state == state,
    };
    let keep = usize::try_from(size).unwrap_or(usize::MAX);
    // An open filter takes no ended row, but the store read still refuses its cursor.
    let read = if filter.state == Some(ProposalState::Open) {
        0
    } else {
        size.saturating_add(1)
    };
    let mut ended: Vec<ProposalRow> = Vec::new();
    let mut cursor = filter.before;
    loop {
        let page = match reviews::list_ended_proposals_page(&mut *conn, read, cursor).await? {
            EndedProposalsPage::Page(page) => page,
            EndedProposalsPage::CursorMissing => {
                return Err(cursor_refusal(
                    codes::INVALID_ID,
                    named_cursor(filter)?,
                    "names no proposal",
                ));
            }
            EndedProposalsPage::CursorOpen => {
                return Err(cursor_refusal(
                    codes::INVALID_REQUEST,
                    named_cursor(filter)?,
                    "names an open proposal",
                ));
            }
        };
        let exhausted = page.len() <= keep;
        cursor = page.last().map(|row| row.id);
        ended.extend(page.into_iter().filter(&wanted));
        if exhausted || ended.len() > keep {
            break;
        }
    }
    let next_before = if ended.len() > keep {
        ended.truncate(keep);
        ended.last().map(|row| row.id)
    } else {
        None
    };
    rows.extend(ended);
    rows.sort_by_key(|row| row.id);
    Ok((rows, next_before))
}

/// The proposals an agent's listing returns when it names no limit.
pub const DEFAULT_PROPOSAL_LIST: u32 = 50;

/// How an open proposal ends. A closed or rejected proposal names why; an integrated one needs no reason.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Retirement<'a> {
    Closed { reason: &'a str },
    Rejected { reason: &'a str },
    Integrated,
}

impl<'a> Retirement<'a> {
    /// The text stored as the review claim's `release_reason`.
    pub fn as_str(self) -> &'static str {
        match self {
            Retirement::Closed { .. } => "closed",
            Retirement::Rejected { .. } => "rejected",
            Retirement::Integrated => "integrated",
        }
    }

    fn state(self) -> RetiredState {
        match self {
            Retirement::Closed { .. } | Retirement::Rejected { .. } => RetiredState::Closed,
            Retirement::Integrated => RetiredState::Integrated,
        }
    }

    fn close_reason(self) -> Option<&'a str> {
        match self {
            Retirement::Closed { reason } | Retirement::Rejected { reason } => Some(reason),
            Retirement::Integrated => None,
        }
    }

    fn archive_reason(self) -> ArchiveReason {
        match self {
            Retirement::Closed { .. } => ArchiveReason::ProposalClosed,
            Retirement::Rejected { .. } => ArchiveReason::ProposalRejected,
            Retirement::Integrated => ArchiveReason::Integrated,
        }
    }
}

/// What `create_proposal` and `update_proposal` did.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Proposed {
    /// The version exists: the tree had no proposal check to run, or a passed run of the same files on the same base stands.
    Made(Box<ProposalDetail>),
    /// fold runs the proposal checks in the background and makes the version only when they pass; the result comes as a message from fold.
    Checking {
        run: CheckRunId,
        task: TaskId,
        workspace: WorkspaceId,
    },
}

impl Proposed {
    /// The proposal, when the version was made at once.
    pub fn detail(self) -> Option<ProposalDetail> {
        match self {
            Proposed::Made(detail) => Some(*detail),
            Proposed::Checking { .. } => None,
        }
    }
}

/// The inputs of the version a proposal command makes once its checks allow it.
pub(super) struct VersionInput<'a> {
    pub actor: &'a Actor,
    pub snapped: &'a WorkspaceRow,
    pub recorded: &'a ProposalSnapshot,
    pub evidence: Option<&'a str>,
    /// The checked intent; `None` keeps the current version's, as for a run started before intents existed.
    pub intent: Option<&'a ProposalIntent>,
    /// The version adds, changes or removes the checks file, so it needs a human.
    pub checks_changed: bool,
    /// Whether a new version only resolves the integration conflict of the version before it, decided before the write; `None` for a first version.
    pub conflict_only: Option<ConflictOnly>,
    /// The snapshot's time, for the checkpoint, the changeset and the events.
    pub now: Timestamp,
}

impl ReviewService {
    /// Opens a proposal for `task` with version 1, by the worker that holds the task's implementation claim and owns its active task workspace. The workspace is snapshotted first, outside the transaction, so every object exists before a row names it; the snapshot follows the rules of `record_changes`, so a workspace with an unresolved conflict or a sync or restore that stopped part-way is refused, and a resolved conflict list is cleared with the proposal. When the snapshot's `fold-checks.toml` has a proposal check that runs for the change and no passed run of the same files on the same base stands, nothing more is written now: fold runs the checks in the background (`Proposed::Checking`) and makes the proposal only when they pass. Otherwise the first step of the transaction is an automatic `before_proposal` checkpoint of the snapshot, unless the latest checkpoint already holds it on the same base, so a checkpoint that cannot be taken refuses the proposal. When the snapshot differs from the workspace's latest changeset, a changeset with the title as its message is recorded with it. The task moves to Review. A version that adds, changes or removes the checks file gives the task the human review mark when it has none, and tells the main agent.
    pub async fn create_proposal(
        &self,
        actor: &Actor,
        task: TaskId,
        title: &str,
        intent: ProposalIntent,
        evidence: Option<&str>,
    ) -> Result<Proposed, ReviewError> {
        let title = check_title(title)?;
        let intent = proposal_intent(intent, "create_proposal")?;
        let evidence = check_evidence(evidence);
        let read = self.store.read();
        let facts = OpenFacts {
            standing: agents::standing_of(read, actor).await?,
            task: tasks::get_by_number(read, task).await?,
            holder: claims::unreleased_for_task(read, task).await?,
            open: reviews::open_for_task(read, task).await?,
            live: workspaces::live_task_workspace(read, task).await?,
        };
        let workspace = open_checks(actor, task, facts)?.1;
        let recorded = self.workspaces.snapshot_for_proposal(&workspace).await?;
        self.check_coverage(&intent, workspace.base, recorded.tree, "create_proposal")
            .await?;
        let gate = self.proposal_gate(&workspace, recorded.tree).await?;
        let checks_changed = match gate {
            GateDecision::Ready { checks_changed } => checks_changed,
            GateDecision::Run(job) => {
                let tree = recorded.tree;
                drop(recorded);
                let waiting = Waiting {
                    proposal: None,
                    title: Some(title),
                    evidence: evidence.as_deref(),
                    intent: Some(&intent),
                };
                return self
                    .start_gate(
                        actor,
                        &workspace,
                        tree,
                        Purpose::CreateProposal,
                        waiting,
                        job,
                    )
                    .await;
            }
        };
        let input = VersionInput {
            actor,
            snapped: &workspace,
            recorded: &recorded,
            evidence: evidence.as_deref(),
            intent: Some(&intent),
            checks_changed,
            conflict_only: None,
            now: recorded.taken_at,
        };
        let clock = &*self.clock;
        let mut buffer = EventBuffer::new();
        let id = self
            .store
            .write(async |tx| {
                let version_at = crate::services::start_ordered_now(tx, clock).await?;
                open_in_tx(tx, &mut buffer, task, title, &input, version_at).await
            })
            .await?;
        drop(recorded);
        self.bus.publish(buffer);
        self.workspaces
            .proposal_changed(workspace.id, Some(id))
            .await;
        Ok(Proposed::Made(Box::new(self.get_proposal(id, None).await?)))
    }

    /// Adds the next version to an open proposal, by the author's worker: the task workspace is snapshotted as `create_proposal` does, and the version takes the workspace's current base; its automatic checkpoint has the reason `before_proposal_update`. `intent` is the new version's own intent, checked as for `create_proposal`. `evidence` replaces the current version's evidence; `None` keeps it. A version whose base, tree, intent and evidence all equal the current one is refused with `version_unchanged`. The proposal checks gate the version as they gate `create_proposal`. The conflict flag is cleared and the task returns to Review; earlier versions, their reviews and their approvals stay as they are.
    pub async fn update_proposal(
        &self,
        actor: &Actor,
        proposal: ProposalId,
        intent: ProposalIntent,
        evidence: Option<&str>,
    ) -> Result<Proposed, ReviewError> {
        let intent = proposal_intent(intent, "update_proposal")?;
        let evidence = check_evidence(evidence);
        let read = self.store.read();
        let row = update_checks(
            actor,
            proposal,
            reviews::get_proposal(read, proposal).await?,
        )?;
        let live = workspaces::live_task_workspace(read, row.task).await?;
        let workspace = usable_workspace(live, row.task, &row.author)?;
        let recorded = self.workspaces.snapshot_for_proposal(&workspace).await?;
        self.check_coverage(&intent, workspace.base, recorded.tree, "update_proposal")
            .await?;
        let current = reviews::list_versions(read, proposal)
            .await?
            .pop()
            .ok_or(StoreError::Corrupt("proposal_versions.version"))?;
        unchanged_refusal(
            proposal,
            &current,
            workspace.base,
            recorded.tree,
            evidence.clone().or(current.evidence.clone()).as_deref(),
            Some(&intent),
        )?;
        let gate = self.proposal_gate(&workspace, recorded.tree).await?;
        let checks_changed = match gate {
            GateDecision::Ready { checks_changed } => checks_changed,
            GateDecision::Run(job) => {
                let tree = recorded.tree;
                drop(recorded);
                let waiting = Waiting {
                    proposal: Some(proposal),
                    title: None,
                    evidence: evidence.as_deref(),
                    intent: Some(&intent),
                };
                return self
                    .start_gate(
                        actor,
                        &workspace,
                        tree,
                        Purpose::UpdateProposal,
                        waiting,
                        job,
                    )
                    .await;
            }
        };
        let conflict_only = self
            .conflict_only_version(proposal, &current, workspace.base, recorded.tree)
            .await?;
        let input = VersionInput {
            actor,
            snapped: &workspace,
            recorded: &recorded,
            evidence: evidence.as_deref(),
            intent: Some(&intent),
            checks_changed,
            conflict_only: Some(conflict_only),
            now: recorded.taken_at,
        };
        let clock = &*self.clock;
        let mut buffer = EventBuffer::new();
        self.store
            .write(async |tx| {
                let version_at = crate::services::start_ordered_now(tx, clock).await?;
                add_version_in_tx(tx, &mut buffer, proposal, &input, version_at).await
            })
            .await?;
        drop(recorded);
        self.bus.publish(buffer);
        self.workspaces
            .proposal_changed(workspace.id, Some(proposal))
            .await;
        Ok(Proposed::Made(Box::new(
            self.get_proposal(proposal, None).await?,
        )))
    }

    /// Closes an open proposal, by the author's agent, an agent that decides reviews (the main agent, the review lead or a reviewer) or a human. Its review claim is released and its review checkouts are archived; the task returns to In Progress because its workspace stays active. Closing is what allows `abandon_workspace` afterwards. `reason` is the closer's short explanation, which `proposal.closed` carries.
    pub async fn close_proposal(
        &self,
        actor: &Actor,
        proposal: ProposalId,
        reason: &str,
    ) -> Result<ProposalDetail, ReviewError> {
        let reason = reason.trim();
        if reason.is_empty() || reason.chars().count() > MAX_REASON_CHARS {
            return Err(FoldError::new(
                codes::INVALID_REQUEST,
                format!("the reason must be 1 to {MAX_REASON_CHARS} characters"),
            )
            .with_details([("field", json!("reason"))])
            .with_hint("call close_proposal again with a short reason")
            .into());
        }
        let now = self.clock.now();
        let mut buffer = EventBuffer::new();
        let task = self
            .store
            .write(async |tx| {
                let row =
                    require_open(reviews::get_proposal(tx.conn(), proposal).await?, proposal)?;
                let standing = agents::standing_of(tx.conn(), actor).await?;
                if let Err(denied) = policy::can_close_proposal(actor, standing, &row.author) {
                    return Err(FoldError::from(denied)
                        .with_details([
                            ("proposal", json!(proposal.to_string())),
                            ("author", json!(row.author.as_str())),
                        ])
                        .into());
                }
                let closer = actor.event_actor();
                let task = retire_proposal(
                    tx,
                    &mut buffer,
                    &closer,
                    proposal,
                    Retirement::Closed { reason },
                    now,
                )
                .await?;
                let event = NewEvent::new(types::PROPOSAL_CLOSED, closer)?
                    .task(task)
                    .proposal(proposal)
                    .data(json!({"reason": reason}))?;
                buffer.append(tx, &event, now).await?;
                buffer.extend(recompute(tx, &[task], now).await?.events);
                Ok::<_, ReviewError>(task)
            })
            .await?;
        self.bus.publish(buffer);
        if let Some(live) = workspaces::live_task_workspace(self.store.read(), task).await? {
            self.workspaces.proposal_changed(live.id, None).await;
        }
        self.get_proposal(proposal, None).await
    }

    /// Proposals in number order, filtered by state and by whether a reviewer holds them. A review claim whose lease has run out counts as unclaimed, since `claim_review` takes it over.
    pub async fn list_proposals(
        &self,
        filter: ProposalFilter,
    ) -> Result<Vec<ProposalSummary>, ReviewError> {
        Ok(self.list_proposals_for(filter, None).await?.proposals)
    }

    /// [`ReviewService::list_proposals`], with the open proposals of the whole project whatever the filter that wait for `human`'s review, read in the same read transaction so both agree. None wait when `human` is `None`.
    pub async fn list_proposals_for(
        &self,
        filter: ProposalFilter,
        human: Option<&HumanName>,
    ) -> Result<ProposalListing, ReviewError> {
        let limit = page_limit(filter.limit, MAX_PROPOSAL_LIST)?;
        let unclaimed_at = if filter.unclaimed {
            Some(stale_cutoff(self.clock.now(), self.lease_minutes().await?))
        } else {
            None
        };
        let mut tx = self.store.read().begin().await.map_err(StoreError::from)?;
        let mut next_before = None;
        let rows = if filter.open_and_page {
            let size = limit.unwrap_or(DEFAULT_PROPOSAL_LIST);
            let (rows, next) = page_of_proposals(&mut tx, &filter, unclaimed_at, size).await?;
            next_before = next;
            rows
        } else {
            let mut rows = reviews::list_proposals(&mut *tx, filter.state, unclaimed_at).await?;
            if let Some(limit) = limit {
                let keep = usize::try_from(limit).unwrap_or(usize::MAX);
                rows.drain(..rows.len().saturating_sub(keep));
            }
            rows
        };
        let mut marked = Vec::new();
        let mut targets = Vec::new();
        for row in &rows {
            if let Some(mark) = &row.human_review {
                marked.push((row.id, mark));
                targets.push((row.id, row.current_version));
            }
        }
        let mut facts = reviews::review_facts_of(&mut *tx, &targets).await?;
        let kept = reviews::human_approvals_kept(&mut tx, &marked).await?;
        let proposals = rows
            .into_iter()
            .map(|row| {
                let facts = facts
                    .remove(&(row.id, row.current_version))
                    .unwrap_or_default();
                let kept = kept.get(&row.id).copied().unwrap_or(false);
                ProposalSummary::new(row, &facts, kept)
            })
            .collect();
        let waiting_for_human = match human {
            Some(human) => waiting_for(&awaiting_human_review_in(&mut tx).await?, human),
            None => Vec::new(),
        };
        tx.commit().await.map_err(StoreError::from)?;
        Ok(ProposalListing {
            proposals,
            waiting_for_human,
            next_before,
        })
    }

    /// A proposal with every version and the conflict report of the selected one. `version` selects one of them, else the current one is selected.
    pub async fn get_proposal(
        &self,
        proposal: ProposalId,
        version: Option<u32>,
    ) -> Result<ProposalDetail, ReviewError> {
        let mut read = self.store.read().begin().await.map_err(StoreError::from)?;
        let detail = proposal_detail(&mut read, proposal, version).await?;
        read.commit().await.map_err(StoreError::from)?;
        Ok(detail)
    }
}

/// The writes of a new proposal in the caller's transaction: the refusals of `create_proposal` again, the automatic checkpoint and changeset, the proposal with version 1, `proposal.opened`, the mark and the message to the main agent for a changed checks file, and the recalculated status. `version_at`, read on the writer, dates the proposal and its version; the snapshot's time dates the rest.
pub(super) async fn open_in_tx(
    tx: &mut WriteTx,
    buffer: &mut EventBuffer,
    task: TaskId,
    title: &str,
    input: &VersionInput<'_>,
    version_at: Timestamp,
) -> Result<ProposalId, ReviewError> {
    let (actor, recorded, now) = (input.actor, input.recorded, input.now);
    let facts = OpenFacts {
        standing: agents::standing_of(tx.conn(), actor).await?,
        task: tasks::fetch(tx.conn(), task).await?,
        holder: claims::unreleased_for_task(tx.conn(), task).await?,
        open: reviews::open_for_task(tx.conn(), task).await?,
        live: workspaces::live_task_workspace(tx.conn(), task).await?,
    };
    let unmarked_main = match &facts.task {
        Some(row) if row.human_review.is_none() => task_in_main_area(tx.conn(), task).await?,
        _ => false,
    };
    let (author, live) = open_checks(actor, task, facts)?;
    same_workspace(input.snapped, &live)?;
    let worker = worker_row(tx, author).await?;
    let head = record_in_tx(
        tx,
        buffer,
        actor,
        &live,
        recorded,
        AutoReason::BeforeProposal,
        title,
        now,
    )
    .await?;
    let number = counters::allocate(tx, IdKind::Proposal).await?;
    let id = ProposalId::from_number(number).ok_or(StoreError::Corrupt("counters.next"))?;
    let new = NewProposal {
        id,
        task,
        author_worker_id: worker.id,
        title,
    };
    let first = NewVersion {
        base: live.base,
        tree: recorded.tree,
        head_changeset: head,
        evidence: input.evidence,
        intent: input.intent,
        created_by: worker.name.as_str(),
        fixed_in_checkout: None,
        conflict_only: false,
        changes_checks_file: input.checks_changed,
    };
    match reviews::open_proposal(tx, &new, &first, version_at).await {
        Ok(()) => {}
        Err(error) if error.unique_violation() => {
            return match reviews::open_for_task(tx.conn(), task).await? {
                Some(open) => Err(proposal_exists(task, open)),
                None => Err(error.into()),
            };
        }
        Err(error) => return Err(error.into()),
    }
    let cleared_by = if unmarked_main {
        clear_since_last_proposal(tx.conn(), task).await?
    } else {
        None
    };
    let event = NewEvent::new(types::PROPOSAL_OPENED, EventActor::worker(&worker.name))?
        .task(task)
        .proposal(id)
        .workspace(live.id)
        .revision(live.base)
        .data(json!({
            "version": 1,
            "changeset": head.to_string(),
            "author": worker.name.as_str(),
        }))?;
    buffer.append(tx, &event, now).await?;
    mark_checks_change(tx, buffer, task, (id, 1), input.checks_changed, now).await?;
    if let Some(human) = cleared_by
        && !input.checks_changed
    {
        tell_main_mark_cleared(tx, buffer, task, id, &human, now).await?;
    }
    buffer.extend(recompute(tx, &[task], now).await?.events);
    Ok(id)
}

/// The writes of a new version in the caller's transaction: the refusals of `update_proposal` again, `version_unchanged` against the current version, the automatic checkpoint and changeset, the version, `proposal.version_added`, the mark and the message to the main agent for a changed checks file, and the recalculated status. Returns the new version's number. `version_at`, read on the writer, dates the version; the snapshot's time dates the rest.
pub(super) async fn add_version_in_tx(
    tx: &mut WriteTx,
    buffer: &mut EventBuffer,
    proposal: ProposalId,
    input: &VersionInput<'_>,
    version_at: Timestamp,
) -> Result<u32, ReviewError> {
    let (actor, recorded, now) = (input.actor, input.recorded, input.now);
    let found = reviews::get_proposal(tx.conn(), proposal).await?;
    let row = update_checks(actor, proposal, found)?;
    let live = workspaces::live_task_workspace(tx.conn(), row.task).await?;
    let live = usable_workspace(live, row.task, &row.author)?;
    let current = reviews::list_versions(tx.conn(), proposal)
        .await?
        .pop()
        .ok_or(StoreError::Corrupt("proposal_versions.version"))?;
    same_workspace(input.snapped, &live)?;
    let evidence = input
        .evidence
        .map(str::to_owned)
        .or(current.evidence.clone());
    let intent = input.intent.cloned().or(current.intent.clone());
    unchanged_refusal(
        proposal,
        &current,
        live.base,
        recorded.tree,
        evidence.as_deref(),
        intent.as_ref(),
    )?;
    let author = row.author.clone();
    let head = record_in_tx(
        tx,
        buffer,
        actor,
        &live,
        recorded,
        AutoReason::BeforeProposalUpdate,
        &row.title,
        now,
    )
    .await?;
    let version = current.version.saturating_add(1);
    let new = NewVersion {
        base: live.base,
        tree: recorded.tree,
        head_changeset: head,
        evidence: evidence.as_deref(),
        intent: intent.as_ref(),
        created_by: author.as_str(),
        fixed_in_checkout: None,
        conflict_only: input
            .conflict_only
            .is_some_and(|decided| decided.holds(current.version, live.base, recorded.tree)),
        changes_checks_file: input.checks_changed,
    };
    reviews::add_version(tx, proposal, version, &new, version_at).await?;
    super::pending_fixes::drop_in_tx(
        tx,
        buffer,
        proposal,
        super::pending_fixes::DropReason::NewVersion,
        now,
    )
    .await?;
    let event = NewEvent::new(types::PROPOSAL_VERSION_ADDED, EventActor::worker(&author))?
        .task(row.task)
        .proposal(proposal)
        .workspace(live.id)
        .revision(live.base)
        .data(json!({"version": version, "changeset": head.to_string()}))?;
    buffer.append(tx, &event, now).await?;
    mark_checks_change(
        tx,
        buffer,
        row.task,
        (proposal, version),
        input.checks_changed,
        now,
    )
    .await?;
    buffer.extend(recompute(tx, &[row.task], now).await?.events);
    Ok(version)
}

/// `version_unchanged` when a new version would hold the current one's base, tree, evidence and intent.
fn unchanged_refusal(
    proposal: ProposalId,
    current: &VersionRow,
    base: RevisionId,
    tree: ObjectHash,
    evidence: Option<&str>,
    intent: Option<&ProposalIntent>,
) -> Result<(), ReviewError> {
    if current.base != base
        || current.tree != tree
        || current.evidence.as_deref() != evidence
        || current.intent.as_ref() != intent
    {
        return Ok(());
    }
    Err(FoldError::new(
        codes::VERSION_UNCHANGED,
        format!("v{} of {proposal} already holds this work", current.version),
    )
    .with_details([
        ("proposal", json!(proposal.to_string())),
        ("version", json!(current.version)),
    ])
    .with_hint("change the workspace, the intent or the evidence, then call update_proposal")
    .into())
}

impl ReviewService {
    /// Refuses with `invalid_intent` unless the parts of the checked `intent` cover the files that `tree` changes against `base`, as the Changes tab lists them (a rename by its new path), by [`intent_coverage`]. A part's path that is not a relative, normalised path inside the project is `invalid_path`. `again` names the call that sends the intent again.
    pub(super) async fn check_coverage(
        &self,
        intent: &ProposalIntent,
        base: RevisionId,
        tree: ObjectHash,
        again: &str,
    ) -> Result<(), ReviewError> {
        for path in intent.files() {
            file_path(path)?;
        }
        let changed: Vec<String> = self
            .workspaces
            .compare_states(StateRef::Revision(base), StateRef::Tree(tree))
            .await?
            .files
            .iter()
            .map(|file| file.path.to_string())
            .collect();
        Ok(intent_coverage(intent, &changed, again)?)
    }
}

/// What a version that changes the checks file causes in its own transaction: the human review mark fold sets, with `task.human_review_set`, when the task has none, and one message from fold to the main agent naming the proposal and version, whether or not the task already had a mark. A version that leaves the file alone causes neither.
pub(super) async fn mark_checks_change(
    tx: &mut WriteTx,
    buffer: &mut EventBuffer,
    task: TaskId,
    version: (ProposalId, u32),
    checks_changed: bool,
    now: Timestamp,
) -> Result<(), ReviewError> {
    if !checks_changed {
        return Ok(());
    }
    let current = tasks::fetch(tx.conn(), task)
        .await?
        .ok_or_else(|| task_not_found(task))?
        .human_review;
    if let Some(mark) = policy::checks_file_mark(current.as_ref(), checks_changed) {
        tasks::set_human_review(tx, task, &mark, now).await?;
        let event = NewEvent::new(types::TASK_HUMAN_REVIEW_SET, mark.set_by.clone())?
            .task(task)
            .data(json!({
                "reviewer": null,
                "reason": mark.reason,
                "set_by": mark.set_by.as_str(),
            }))?;
        buffer.append(tx, &event, now).await?;
    }
    let (proposal, number) = version;
    let text = format!("v{number} of #{proposal} (#{task}) changes fold-checks.toml");
    tell_main_in_tx(tx, buffer, None, task, proposal, text, now).await?;
    Ok(())
}

/// A version a human wrote is a human edit: only a human edit names a human as its author.
pub(crate) fn is_human_edit(created_by: &str) -> bool {
    EventActor::parse(created_by).is_ok_and(|author| author.is_human())
}

/// [`ReviewService::get_proposal`] on `conn`, so a caller reads it in the same snapshot as the rest of its view.
pub(super) async fn proposal_detail(
    conn: &mut SqliteConnection,
    proposal: ProposalId,
    version: Option<u32>,
) -> Result<ProposalDetail, ReviewError> {
    let row = reviews::get_proposal(&mut *conn, proposal)
        .await?
        .ok_or_else(|| proposal_not_found(proposal))?;
    let versions: Vec<VersionView> = reviews::list_versions(&mut *conn, proposal)
        .await?
        .into_iter()
        .map(VersionView::from)
        .collect();
    let wanted = version.unwrap_or(row.current_version);
    let selected = versions
        .iter()
        .find(|view| view.version == wanted)
        .cloned()
        .ok_or_else(|| version_not_found(proposal, wanted, row.current_version))?;
    let conflict = reviews::conflict_report(&mut *conn, proposal, selected.version).await?;
    let task_status = tasks::fetch(&mut *conn, row.task)
        .await?
        .ok_or(StoreError::Corrupt("proposals.task_id"))?
        .status;
    let (facts, kept) = match &row.human_review {
        Some(mark) => (
            reviews::review_facts(&mut *conn, row.id, row.current_version).await?,
            reviews::human_approval_kept(&mut *conn, row.id, Some(mark)).await?,
        ),
        None => (Vec::new(), false),
    };
    let summary = ProposalSummary::new(row, &facts, kept);
    Ok(ProposalDetail {
        summary,
        versions,
        selected,
        conflict,
        task_status,
    })
}

/// Ends an open proposal inside the caller's transaction: sets its state, close reason and `closed_at`, releases its review claim with the outcome as `release_reason` (`claim.released`), and archives every live review checkout of the proposal (`workspace.archived`), whose directories fold removes after the commit. Close, reject and integration share it; the caller appends its own `proposal.*` event and runs `recompute` for the returned task.
pub async fn retire_proposal(
    tx: &mut WriteTx,
    buffer: &mut EventBuffer,
    actor: &EventActor,
    proposal: ProposalId,
    outcome: Retirement<'_>,
    now: Timestamp,
) -> Result<TaskId, ReviewError> {
    let row = require_open(reviews::get_proposal(tx.conn(), proposal).await?, proposal)?;
    if !reviews::retire(tx, proposal, outcome.state(), outcome.close_reason(), now).await? {
        return Err(not_open(&row, SEE_STATE));
    }
    if let Some(holder) = reviews::release_review_claim(tx, proposal, outcome.as_str(), now).await?
    {
        let event = NewEvent::new(types::CLAIM_RELEASED, actor.clone())?
            .task(row.task)
            .proposal(proposal)
            .data(json!({
                "kind": "review",
                "proposal": proposal.to_string(),
                "worker": holder.as_str(),
                "reason": outcome.as_str(),
            }))?;
        buffer.append(tx, &event, now).await?;
    }
    for workspace in reviews::live_review_workspaces(tx.conn(), proposal).await? {
        archive_in_tx::<ReviewError>(tx, buffer, actor, workspace, outcome.archive_reason(), now)
            .await?;
    }
    close_batch_of(tx, buffer, actor, proposal, now).await?;
    Ok(row.task)
}

/// What decides whether a worker may open a proposal for a task, with the actor's standing for the hint of a refusal, read on the read pool before the snapshot and again in the transaction.
struct OpenFacts {
    standing: AgentStanding,
    task: Option<TaskRow>,
    holder: Option<claims::ClaimRow>,
    open: Option<ProposalId>,
    live: Option<WorkspaceRow>,
}

/// The refusals of `create_proposal` that need no files: the task is open, the actor's worker holds the implementation claim, the task has no open proposal, and the worker owns the task's active workspace. The conflict and unfinished-write refusals come with the snapshot.
fn open_checks(
    actor: &Actor,
    task: TaskId,
    facts: OpenFacts,
) -> Result<(&AgentActor, WorkspaceRow), ReviewError> {
    let row = facts.task.ok_or_else(|| task_not_found(task))?;
    if let Some(refusal) = closed_refusal(&row).or_else(|| proposal_kind_refusal(&row)) {
        return Err(refusal.into());
    }
    let holder = facts.holder.map(|claim| claim.worker);
    let author =
        policy::can_open_proposal(actor, facts.standing, holder.as_ref()).map_err(|denied| {
            FoldError::from(denied).with_details([
                ("task", json!(task.to_string())),
                ("holder", json!(holder.as_ref().map(WorkerName::as_str))),
            ])
        })?;
    if let Some(open) = facts.open {
        return Err(proposal_exists(task, open));
    }
    let workspace = usable_workspace(facts.live, task, &author.worker)?;
    Ok((author, workspace))
}

/// The refusals of `update_proposal` about the proposal itself: it exists, it is open, and the actor is its author's worker. Only the author of a closed proposal is told to open a new one: an integration completes the task, which then takes no proposal.
fn update_checks(
    actor: &Actor,
    proposal: ProposalId,
    found: Option<ProposalRow>,
) -> Result<ProposalRow, ReviewError> {
    let opens_anew = found.as_ref().is_some_and(|row| {
        row.state == ProposalState::Closed
            && policy::can_update_proposal(actor, &row.author).is_ok()
    });
    let next_step = if opens_anew {
        "call create_proposal to open a new proposal for the task"
    } else {
        SEE_STATE
    };
    let row = require_open_or(found, proposal, next_step)?;
    if let Err(denied) = policy::can_update_proposal(actor, &row.author) {
        return Err(FoldError::from(denied)
            .with_details([
                ("proposal", json!(proposal.to_string())),
                ("author", json!(row.author.as_str())),
            ])
            .into());
    }
    Ok(row)
}

pub(super) fn usable_workspace(
    live: Option<WorkspaceRow>,
    task: TaskId,
    worker: &WorkerName,
) -> Result<WorkspaceRow, ReviewError> {
    let Some(live) = live else {
        return Err(no_task_workspace(task));
    };
    if live.state != WorkspaceState::Active {
        return Err(FoldError::new(
            codes::WORKSPACE_NOT_ACTIVE,
            format!("{} is {}", live.id, live.state.as_str()),
        )
        .with_details([
            ("workspace", json!(live.id.to_string())),
            ("state", json!(live.state.as_str())),
        ])
        .with_hint("the workspace directory is missing; call get_workspace to see its state")
        .into());
    }
    if live.worker.as_ref() != Some(worker) {
        return Err(FoldError::new(
            codes::NOT_WORKSPACE_OWNER,
            format!("{} belongs to another worker", live.id),
        )
        .with_details([
            ("workspace", json!(live.id.to_string())),
            ("owner", json!(live.worker.as_ref().map(WorkerName::as_str))),
        ])
        .with_hint("call get_workspace to see the owner")
        .into());
    }
    Ok(live)
}

/// The refusal of a task without an active task workspace.
pub(super) fn no_task_workspace(task: TaskId) -> ReviewError {
    FoldError::new(
        codes::WORKSPACE_NOT_ACTIVE,
        format!("{task} has no active task workspace"),
    )
    .with_details([("task", json!(task.to_string()))])
    .with_hint("call create_workspace, do the work there, then try again")
    .into()
}

/// The snapshot was taken of `snapped`; the transaction refuses to record it when the task's workspace was replaced or synced to another base meanwhile.
pub(super) fn same_workspace(
    snapped: &WorkspaceRow,
    live: &WorkspaceRow,
) -> Result<(), ReviewError> {
    if snapped.id == live.id && snapped.base == live.base {
        return Ok(());
    }
    Err(FoldError::new(
        codes::INVALID_REQUEST,
        format!("{} changed while it was recorded", snapped.id),
    )
    .with_details([
        ("reason", json!("workspace_changed")),
        ("workspace", json!(live.id.to_string())),
    ])
    .with_hint("call the command again")
    .into())
}

/// Takes the automatic checkpoint of the snapshot with `reason`, then records the snapshot as the workspace's newest changeset when it differs from the latest one, and returns the head changeset the version names.
#[expect(
    clippy::too_many_arguments,
    reason = "the step of a command, with the inputs its earlier steps produced"
)]
async fn record_in_tx(
    tx: &mut WriteTx,
    buffer: &mut EventBuffer,
    actor: &Actor,
    workspace: &WorkspaceRow,
    recorded: &ProposalSnapshot,
    reason: AutoReason,
    message: &str,
    now: Timestamp,
) -> Result<ChangesetId, ReviewError> {
    auto_checkpoint_in_tx(
        tx,
        buffer,
        actor,
        workspace,
        recorded.tree,
        reason,
        recorded.auto_kept,
        now,
    )
    .await?;
    workspaces::set_conflicts(tx, workspace.id, &[]).await?;
    let latest = workspaces::latest_changeset(tx.conn(), workspace.id).await?;
    if let Some(latest) = &latest
        && !differs_from_latest(Some(&latest.tree), &recorded.tree)
    {
        return Ok(latest.id);
    }
    let created_by = actor.event_actor();
    let changeset = workspaces::insert_changeset(
        tx,
        workspace.id,
        workspace.task,
        workspace.base,
        recorded.tree,
        message,
        recorded.stats,
        created_by.as_str(),
        now,
    )
    .await?;
    let stats = recorded.stats;
    let files = stats
        .files_added
        .saturating_add(stats.files_modified)
        .saturating_add(stats.files_deleted);
    let event = NewEvent::new(types::CHANGESET_RECORDED, created_by)?
        .task(workspace.task)
        .workspace(workspace.id)
        .revision(workspace.base)
        .data(json!({"changeset": changeset.id.to_string(), "files": files}))?;
    buffer.append(tx, &event, now).await?;
    Ok(changeset.id)
}

fn check_title(title: &str) -> Result<&str, ReviewError> {
    fold_core::text::one_line(title, MAX_TITLE_CHARS).map_err(|_| {
        FoldError::new(
            codes::INVALID_REQUEST,
            format!("the title must be one line of 1 to {MAX_TITLE_CHARS} characters"),
        )
        .with_details([("field", json!("title"))])
        .with_hint("call create_proposal again with a short one-line title")
        .into()
    })
}

/// Evidence with no visible text is no evidence.
fn check_evidence(evidence: Option<&str>) -> Option<String> {
    evidence
        .map(str::trim)
        .filter(|text| !text.is_empty())
        .map(str::to_owned)
}

pub(super) fn require_open(
    row: Option<ProposalRow>,
    proposal: ProposalId,
) -> Result<ProposalRow, ReviewError> {
    require_open_or(row, proposal, SEE_STATE)
}

/// [`require_open`] for a caller with a `next_step` of its own.
pub(super) fn require_open_or(
    row: Option<ProposalRow>,
    proposal: ProposalId,
    next_step: &str,
) -> Result<ProposalRow, ReviewError> {
    let row = row.ok_or_else(|| proposal_not_found(proposal))?;
    if row.state == ProposalState::Open {
        Ok(row)
    } else {
        Err(not_open(&row, next_step))
    }
}

pub(super) fn version_not_found(proposal: ProposalId, wanted: u32, current: u32) -> ReviewError {
    FoldError::new(
        codes::PROPOSAL_NOT_FOUND,
        format!("{proposal} has no v{wanted}"),
    )
    .with_details([
        ("proposal", json!(proposal.to_string())),
        ("version", json!(wanted)),
        ("current_version", json!(current)),
    ])
    .with_hint("call get_proposal without a version to see every version")
    .into()
}

pub(super) fn proposal_not_found(proposal: ProposalId) -> ReviewError {
    proposal_missing(proposal).into()
}

/// The refusal of an unknown proposal, the same in every domain.
pub(crate) fn proposal_missing(proposal: ProposalId) -> FoldError {
    FoldError::new(
        codes::PROPOSAL_NOT_FOUND,
        format!("{proposal} does not exist"),
    )
    .with_details([("proposal", json!(proposal.to_string()))])
    .with_hint("call list_proposals to see the proposals")
}

fn not_open(row: &ProposalRow, next_step: &str) -> ReviewError {
    FoldError::new(
        codes::PROPOSAL_NOT_OPEN,
        format!("{} is {}", row.id, row.state.as_str()),
    )
    .with_details([
        ("proposal", json!(row.id.to_string())),
        ("state", json!(row.state.as_str())),
    ])
    .with_hint(next_step)
    .into()
}

fn proposal_exists(task: TaskId, open: ProposalId) -> ReviewError {
    FoldError::new(
        codes::PROPOSAL_EXISTS,
        format!("{task} already has the open proposal {open}"),
    )
    .with_details([
        ("task", json!(task.to_string())),
        ("proposal", json!(open.to_string())),
    ])
    .with_hint("call update_proposal to add a version to the open proposal")
    .into()
}
