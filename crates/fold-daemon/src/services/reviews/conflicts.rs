use std::fmt::Write as _;

use fold_core::events::types;
use fold_core::merge::{Conflict, ConflictReport, ReportTrees};
use fold_core::reviews::{Approver, Verdict};
use fold_core::{
    Actor, AgentName, CheckRunId, Event, HumanName, IdKind, IntegrationId, NewEvent, ProposalId,
    RevisionId, Role, TaskId, Timestamp, WorkerName,
};
use fold_store::reviews::{self, IntegrationSubject, NewIntegration};
use fold_store::{
    SqliteConnection, StoreError, WriteTx, agents, counters, events, tasks, workspaces,
};
use serde_json::{Value, json};

use super::integrate::{caller_facts, decide};
use super::lanes::lane_moved_note;
use super::{ReviewError, ReviewService};
use crate::services::agents::session_lost;
use crate::services::events::EventBuffer;
use crate::services::messages::tell_review_decider_in_tx;
use crate::services::tasks::recompute;

/// A conflicting merge of the current version of a proposal onto main, as the integration procedure found it.
pub(super) struct FoundConflict<'a> {
    pub proposal: ProposalId,
    pub task: TaskId,
    pub version: u32,
    /// The head the merge ran onto.
    pub main: RevisionId,
    pub trees: ReportTrees,
    pub conflicts: &'a [Conflict],
    /// The version the caller asked to integrate, and whether the daemon integrates on its own: the gates read both again.
    pub expected_version: Option<u32>,
    pub automatic: bool,
    /// fold test-merged the version after another integration moved main, before the version's own turn.
    pub before_turn: bool,
}

impl ReviewService {
    /// Step 4 of the integration procedure, under the integration mutex, and the record of a conflict that the test-merge after another integration found before the version's turn, whose event has `before_turn` true. One write transaction records the `conflicted` integration with its report and `integration.conflicted`, whose `lane` names the lane of a member that main moved in since the version's base, sets the proposal's conflict flag and recalculates the task, which stays in Review while the proposal stays open. The conflict goes to the reviewer agent that approved the version and still holds its review claim: the event names it as `fixer`, and the worker supervisor gives it the conflict report. Without one, because a human or an agent that is not a reviewer approved the version or the reviewer lost its claim, the same transaction sends the review lead a message from `fold` to start a reviewer for the conflict. The author gets no conflict notice. Nothing is published: no revision, no move of main, no completion. False, with nothing written, when main moved, the proposal left that version or the gates refuse the caller, so the procedure starts again and its gate step reports why. True with nothing written when a conflict of the version on the same main is already recorded.
    pub(super) async fn record_conflict(
        &self,
        actor: &Actor,
        found: FoundConflict<'_>,
    ) -> Result<bool, ReviewError> {
        let FoundConflict {
            proposal,
            task,
            version,
            main,
            trees,
            conflicts,
            expected_version,
            automatic,
            before_turn,
        } = found;
        let moved = self.moved_lane_with_refresh(proposal, trees.main).await?;
        let lane = moved.as_ref().map(|moved| moved.lane.clone());
        let refresh = moved.and_then(|moved| moved.refresh);
        let label = actor.event_actor();
        let clock = &*self.clock;
        let mut buffer = EventBuffer::new();
        let recorded = self
            .store
            .write(async |tx| {
                let now = crate::services::start_ordered_now(tx, clock).await?;
                if workspaces::main_head(tx.conn()).await? != Some(main) {
                    return Ok(None);
                }
                let Some(row) = reviews::get_proposal(tx.conn(), proposal).await? else {
                    return Ok(None);
                };
                if row.current_version != version {
                    return Ok(None);
                }
                // The gates again, as the clean path reads them before it publishes: a conflict recorded for a caller the gates refuse would message the author for nothing.
                let Some(facts) = reviews::integration_facts(tx.conn(), proposal).await? else {
                    return Ok(None);
                };
                let standing = agents::standing_of(tx.conn(), actor).await?;
                let caller = caller_facts(actor, standing, automatic)?;
                if decide(&facts, &caller, expected_version).is_err() {
                    return Ok(None);
                }
                // The test-merge after an integration and the version's own turn can find the same conflict on the same main: the first record stands for both.
                if row.conflicted
                    && reviews::conflict_report(tx.conn(), proposal, version)
                        .await?
                        .is_some_and(|report| report.main_revision == main)
                {
                    return Ok(Some(None));
                }
                if !reviews::mark_conflicted(tx, proposal, now).await? {
                    return Ok(None);
                }
                let base_revision = reviews::list_versions(tx.conn(), proposal)
                    .await?
                    .into_iter()
                    .find(|row| row.version == version)
                    .ok_or(StoreError::Corrupt("proposal_versions.version"))?
                    .base;
                let report =
                    ConflictReport::new(proposal, version, base_revision, main, trees, conflicts);
                let number = counters::allocate(tx, IdKind::Integration).await?;
                let integration = IntegrationId::from_number(number)
                    .ok_or(StoreError::Corrupt("counters.next"))?;
                let new = NewIntegration {
                    number: integration,
                    subject: IntegrationSubject::Proposal {
                        proposal,
                        version,
                        remote_commit: None,
                        batch: None,
                    },
                    actor: label.as_str(),
                    created_at: now,
                };
                reviews::insert_conflicted(tx, &new, &report).await?;
                let fixer = conflict_fixer(tx, actor, proposal, version).await?;
                let fixer_name = match &fixer {
                    Fixer::Reviewer(agent) => Some(agent.as_str()),
                    Fixer::ReviewLead(_) => None,
                };
                let event = NewEvent::new(types::INTEGRATION_CONFLICTED, label.clone())?
                    .task(task)
                    .proposal(proposal)
                    .revision(main)
                    .data(json!({
                        "integration": integration.to_string(),
                        "proposal": proposal.to_string(),
                        "version": version,
                        "main_revision": main.to_string(),
                        "files": report.files.len(),
                        "fixer": fixer_name,
                        "lane": lane,
                        "refresh": refresh,
                        "before_turn": before_turn,
                    }))?;
                buffer.append(tx, &event, now).await?;
                if let Fixer::ReviewLead(why) = &fixer {
                    let handoff = Handoff::of_conflict(&report, refresh.as_deref());
                    handoff_notice_in_tx(
                        tx,
                        &mut buffer,
                        &handoff,
                        task,
                        why,
                        lane.as_deref(),
                        now,
                    )
                    .await?;
                }
                buffer.extend(recompute(tx, &[task], now).await?.events);
                Ok::<_, ReviewError>(Some(Some((integration, report.files.len()))))
            })
            .await?;
        let Some(recorded) = recorded else {
            return Ok(false);
        };
        if let Some((integration, files)) = recorded {
            self.bus.publish(buffer);
            if files == 0 {
                tracing::info!(proposal = %proposal, version, revision = %main, integration = %integration, before_turn, "the proposal's lane moved; it went to its reviewer for the lane's refresh");
            } else {
                tracing::info!(proposal = %proposal, version, revision = %main, integration = %integration, files, before_turn, "proposal conflicts with main");
            }
        }
        Ok(true)
    }
}

impl ReviewService {
    /// The refresh of a version whose merge onto main was clean, `found` with no conflicts: when its lane moved since the version's base and names a `refresh`, [`ReviewService::record_conflict`] records it with an empty report and the lane's text, so it goes to its approving reviewer the way a conflict does and no integration run starts. `None` when no refresh is due; otherwise what the record returned.
    pub(super) async fn record_refresh_if_due(
        &self,
        actor: &Actor,
        found: FoundConflict<'_>,
    ) -> Result<Option<bool>, ReviewError> {
        if self
            .refresh_due(found.proposal, found.trees.main)
            .await?
            .is_none()
        {
            return Ok(None);
        }
        Ok(Some(self.record_conflict(actor, found).await?))
    }
}

/// Who fixes a conflict of an approved version at integration.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) enum Fixer {
    /// The reviewer agent that approved the version and holds the proposal's review claim.
    Reviewer(AgentName),
    /// No reviewer agent takes it on its own, for this reason; the review lead starts one.
    ReviewLead(NoReviewer),
}

/// Why no reviewer agent takes a conflict on its own.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum NoReviewer {
    /// A human approved the version.
    Human(HumanName),
    /// An agent that is not a reviewer, such as the main agent, approved the version.
    Agent(AgentName),
    /// The reviewer that approved the version no longer holds the review claim.
    ClaimGone,
    /// The reviewer that approved the version could not be resumed in its session.
    NotResumed(AgentName),
}

/// The fixer of a conflict of `version`: the newest approval of the version by a reviewer worker whose agent holds the unreleased review claim, else the review lead with the reason of the newest approval. A human who integrates approves in the same action, so without a stored approval the integrating human is the approver.
pub(super) async fn conflict_fixer(
    tx: &mut WriteTx,
    actor: &Actor,
    proposal: ProposalId,
    version: u32,
) -> Result<Fixer, StoreError> {
    Ok(
        match approving_holder(tx.conn(), proposal, version).await? {
            Ok(agent) => Fixer::Reviewer(agent),
            Err(why) => Fixer::ReviewLead(why.unwrap_or_else(|| match actor {
                Actor::Human { name } => NoReviewer::Human(name.clone()),
                Actor::Agent(_) | Actor::System => NoReviewer::ClaimGone,
            })),
        },
    )
}

/// The reviewer worker's agent that approved `version` and holds the unreleased review claim of `proposal`; else why no such reviewer takes a handoff of the version, from its newest approval, or `None` when nobody approved it.
async fn approving_holder(
    conn: &mut SqliteConnection,
    proposal: ProposalId,
    version: u32,
) -> Result<Result<AgentName, Option<NoReviewer>>, StoreError> {
    let facts = reviews::review_facts(&mut *conn, proposal, version).await?;
    let holder = reviews::unreleased_review_claim(&mut *conn, proposal)
        .await?
        .map(|claim| claim.worker.agent());
    let mut fallback = None;
    for fact in facts
        .iter()
        .rev()
        .filter(|fact| fact.verdict == Verdict::Approve)
    {
        let why = match &fact.approver {
            Approver::Human(name) => NoReviewer::Human(name.clone()),
            Approver::DecidingAgent | Approver::OtherAgent => {
                let Some(agent) = fact
                    .reviewer
                    .agent()
                    .and_then(|name| AgentName::parse(name).ok())
                else {
                    continue;
                };
                let role = agents::find_worker_process(&mut *conn, &agent)
                    .await?
                    .map(|row| row.role);
                if role != Some(Role::Reviewer) {
                    NoReviewer::Agent(agent)
                } else if holder.as_ref() == Some(&agent) {
                    return Ok(Ok(agent));
                } else {
                    NoReviewer::ClaimGone
                }
            }
        };
        fallback.get_or_insert(why);
    }
    Ok(Err(fallback))
}

/// What became of a handoff after fold recorded it, from the newest `worker.resumed` of reason `conflict` for its version that follows it. The notice and the names of the acting agent ([`acting_fixer`], [`conflicted_reason`]) read this one fact.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Handed {
    /// The reviewer that approved the version took it: fold resumed it, or it ran for the handoff.
    Reviewer,
    /// The reviewer could not take it, and the notice went to the review lead (or the main agent) at this time.
    ReviewLead(Timestamp),
}

/// Whether `event` is for `version` of its proposal.
pub(crate) fn of_version(event: &Event, version: u32) -> bool {
    event.data.get("version").and_then(Value::as_u64) == Some(u64::from(version))
}

/// What became of the handoff of `version` that precedes `after_handoff`, the events that follow it, newest first; `None` when fold has done nothing with it yet.
pub(crate) fn handed<'a>(
    after_handoff: impl IntoIterator<Item = &'a Event>,
    version: u32,
) -> Option<Handed> {
    after_handoff.into_iter().find_map(|event| {
        let conflict = event.event_type == types::WORKER_RESUMED
            && of_version(event, version)
            && event.data.get("reason").and_then(Value::as_str) == Some("conflict");
        conflict.then(|| {
            if event.data.get("resumed").and_then(Value::as_bool) == Some(false) {
                Handed::ReviewLead(event.created_at)
            } else {
                Handed::Reviewer
            }
        })
    })
}

/// [`handed`] over the stored events of `proposal` that follow the handoff event `handoff_seq`.
async fn stored_handed(
    conn: &mut SqliteConnection,
    proposal: ProposalId,
    version: u32,
    handoff_seq: u64,
) -> Result<Option<Handed>, StoreError> {
    let mut before = None;
    loop {
        let page = events::newest_for_proposal(
            &mut *conn,
            proposal,
            &[types::WORKER_RESUMED],
            before,
            events::MAX_PAGE,
        )
        .await?;
        let after: Vec<&Event> = page
            .iter()
            .take_while(|event| event.seq > handoff_seq)
            .collect();
        if let Some(found) = handed(after.iter().copied(), version) {
            return Ok(Some(found));
        }
        match page.last() {
            Some(last) if after.len() == page.len() && page.len() == events::MAX_PAGE => {
                before = Some(last.seq);
            }
            _ => return Ok(None),
        }
    }
}

/// The agent that acts on the handoff of `version` that fold recorded as the event `handed_seq` at `handed_at`: the holder of the review claim of `proposal` when the handoff went to it, as the reviewer that approved the version, or when it took the claim at or after the handoff, such as a reviewer that the review lead started for it. A holder whose session fold found gone acts on nothing, and neither does the approving reviewer that fold could not give the handoff to: the notice went to the review lead then, and only a reviewer that took the claim at or after that notice acts. `None` when the review lead acts. The handoff's own `fixer` is not read, because it is written once and the claim moves after it.
async fn acting_fixer(
    conn: &mut SqliteConnection,
    proposal: ProposalId,
    version: u32,
    handed_seq: u64,
    handed_at: Timestamp,
) -> Result<Option<AgentName>, StoreError> {
    let Some(claim) = reviews::unreleased_review_claim(&mut *conn, proposal).await? else {
        return Ok(None);
    };
    let holder = claim.worker.agent();
    let lost = agents::find_worker_process(&mut *conn, &holder)
        .await?
        .is_some_and(|worker| session_lost(&worker));
    if lost {
        return Ok(None);
    }
    if let Some(Handed::ReviewLead(told_at)) =
        stored_handed(conn, proposal, version, handed_seq).await?
    {
        return Ok((claim.acquired_at >= told_at).then_some(holder));
    }
    if claim.acquired_at >= handed_at {
        return Ok(Some(holder));
    }
    Ok(approving_holder(conn, proposal, version).await?.ok())
}

/// The conflicting paths of `report`, the first few by name and the count of the rest.
fn conflict_paths(report: &ConflictReport) -> String {
    const NAMED: usize = 5;
    let named: Vec<&str> = report
        .files
        .iter()
        .take(NAMED)
        .map(|file| file.path.as_str())
        .collect();
    let mut text = format!(
        "Conflicting paths ({}): {}",
        report.files.len(),
        named.join(", ")
    );
    let rest = report.files.len().saturating_sub(NAMED);
    if rest > 0 {
        let _ = write!(text, " and {rest} more");
    }
    text.push('.');
    text
}

/// How a reviewer fixes a conflict: the same for the reviewer that approved the version and for one the review lead starts.
fn fix_steps(report: &ConflictReport) -> String {
    let (proposal, version) = (report.proposal, report.version);
    format!(
        "Call create_review_checkout for {proposal}: the checkout holds v{version} merged onto the current main, with conflict markers in each conflicted text file and main's side of each other conflict beside it as <path>.fold-main. Resolve each conflicted path, remove each .fold-main file, run the checks, send the fix with submit_review_fix, then approve the new version with submit_review, and fold integrates it. When the conflict needs the author's decision, call submit_review with the verdict request_changes instead."
    )
}

/// How the author fixes a conflict in its own task workspace; `send` is the step that records and sends the fix.
fn author_fix_steps(task: TaskId, send: &str) -> String {
    format!(
        "Call sync_workspace for the task workspace of {task}: it merges the current main into it, with conflict markers in each conflicted text file and main's side of each other conflict beside it as <path>.fold-main. Resolve each conflicted path, remove each .fold-main file, run the checks, {send}."
    )
}

/// What a reviewer fixes on the current main: a conflict, or the integration checks a lane member failed on its merge with main after the lane moved.
pub(crate) enum Handoff<'a> {
    Conflict(&'a ConflictReport),
    /// The version's lane moved and names a `refresh`: the reviewer redoes that step on the new main. `report` holds the conflicting files, none when the merge itself was clean.
    Refresh {
        report: &'a ConflictReport,
        refresh: &'a str,
    },
    LaneChecks {
        proposal: ProposalId,
        version: u32,
        run: CheckRunId,
        main: RevisionId,
    },
}

impl<'a> Handoff<'a> {
    /// The handoff of a recorded conflict report, with the refresh of the lane that moved when it names one.
    pub(crate) fn of_conflict(report: &'a ConflictReport, refresh: Option<&'a str>) -> Self {
        match refresh {
            Some(refresh) => Handoff::Refresh { report, refresh },
            None => Handoff::Conflict(report),
        }
    }

    fn version(&self) -> (ProposalId, u32) {
        match self {
            Handoff::Conflict(report) | Handoff::Refresh { report, .. } => {
                (report.proposal, report.version)
            }
            Handoff::LaneChecks {
                proposal, version, ..
            } => (*proposal, *version),
        }
    }

    /// What happened, as the first sentence of a turn or a notice says it after the version and the task.
    fn what(&self) -> String {
        match self {
            Handoff::Conflict(report) => format!(
                "conflicts with main at {} and was not integrated",
                report.main_revision
            ),
            Handoff::Refresh { report, .. } if report.files.is_empty() => format!(
                "needs its lane's refresh on main at {} and was not integrated",
                report.main_revision
            ),
            Handoff::Refresh { report, .. } => format!(
                "conflicts with main at {} and needs its lane's refresh, so it was not integrated",
                report.main_revision
            ),
            Handoff::LaneChecks { run, main, .. } => format!(
                "failed its integration checks ({run}) on its merge with main {main} and was not integrated"
            ),
        }
    }

    /// The facts after the first sentence: the conflicting paths, or where the logs are.
    fn facts(&self) -> String {
        match self {
            Handoff::Conflict(report) => conflict_paths(report),
            Handoff::Refresh { report, refresh } if report.files.is_empty() => {
                format!("The lane asks for a refresh: {refresh}")
            }
            Handoff::Refresh { report, refresh } => format!(
                "The lane asks for a refresh: {refresh}\n{}",
                conflict_paths(report)
            ),
            Handoff::LaneChecks { run, .. } => {
                format!("Call get_check_run with {run} for the failed checks and their logs.")
            }
        }
    }

    fn steps(&self) -> String {
        match self {
            Handoff::Conflict(report) => fix_steps(report),
            Handoff::Refresh { report, .. } if report.files.is_empty() => {
                let (proposal, version) = (report.proposal, report.version);
                format!(
                    "Call create_review_checkout for {proposal}: the checkout holds v{version} merged onto the current main. Do the lane's refresh there, run the checks, send the fix with submit_review_fix, then approve the new version with submit_review, and fold integrates it in its turn in the lane. When the refresh needs the author's decision, call submit_review with the verdict request_changes instead."
                )
            }
            Handoff::Refresh { report, .. } => format!(
                "{} Do the lane's refresh in the same fix.",
                fix_steps(report)
            ),
            Handoff::LaneChecks {
                proposal, version, ..
            } => format!(
                "Call create_review_checkout for {proposal}: the checkout holds v{version} merged onto the current main. Fix the failure there, run the checks, send the fix with submit_review_fix, then approve the new version with submit_review, and fold integrates it in its turn in the lane. When the fix needs the author's decision, call submit_review with the verdict request_changes instead."
            ),
        }
    }

    /// How the author of a task of the area main fixes the handoff in its own task workspace, since nobody holds the review claim of such a proposal. The new version starts without an approval that integration counts: a human approval that a conflict-only version keeps answers only the human review gate, and the main agent approves its own proposal only with the user's word for an unmarked task.
    fn author_steps(&self, task: TaskId) -> String {
        let (proposal, _) = self.version();
        let send = format!(
            "call record_changes, then send the result with update_proposal for {proposal}"
        );
        let fix = match self {
            Handoff::Conflict(_) => author_fix_steps(task, &send),
            Handoff::Refresh { report, .. } if report.files.is_empty() => format!(
                "Call sync_workspace for the task workspace of {task}: it merges the current main into it. Do the lane's refresh there, {send}."
            ),
            Handoff::Refresh { .. } => format!(
                "{} Do the lane's refresh in the same version.",
                author_fix_steps(task, &send)
            ),
            Handoff::LaneChecks { .. } => format!(
                "Call sync_workspace for the task workspace of {task}: it merges the current main into it. Fix the failure there, run the checks, {send}."
            ),
        };
        format!(
            "{fix} fold integrates the new version only after an approval of that version: a human approves it, or you approve it with submit_review only when the user said so for {task} and {task} has no human review mark."
        )
    }

    fn noun(&self) -> &'static str {
        match self {
            Handoff::Conflict(_) => "conflict",
            Handoff::Refresh { report, .. } if report.files.is_empty() => "refresh",
            Handoff::Refresh { .. } => "conflict",
            Handoff::LaneChecks { .. } => "failure",
        }
    }
}

/// The lane note after the first sentence, with its leading space; empty outside a moved lane.
fn lane_note(lane: Option<&str>) -> String {
    lane.map(|lane| format!(" {}", lane_moved_note(lane)))
        .unwrap_or_default()
}

/// The turn of the reviewer that approved the version of `handoff` and fixes it; `lane` names the lane that moved.
pub(crate) fn reviewer_turn(handoff: &Handoff<'_>, task: TaskId, lane: Option<&str>) -> String {
    let (proposal, version) = handoff.version();
    let noun = handoff.noun();
    format!(
        "{proposal} v{version} for {task}, which you approved, {}.{} You fix the {noun}, not the author: the task stays in Review and the author gets no {noun} notice.\n{}\n{}",
        handoff.what(),
        lane_note(lane),
        handoff.facts(),
        handoff.steps()
    )
}

/// Sends the notice of a handoff that no reviewer agent takes on its own, in the caller's write: to the main agent for a task of the area main, else to the review lead, with the note of the lane that moved.
pub(crate) async fn handoff_notice_in_tx(
    tx: &mut WriteTx,
    buffer: &mut EventBuffer,
    handoff: &Handoff<'_>,
    task: TaskId,
    why: &NoReviewer,
    lane: Option<&str>,
    now: fold_core::Timestamp,
) -> Result<(), ReviewError> {
    let main_task = tasks::labels_for_conn(tx.conn(), task)
        .await?
        .iter()
        .any(|label| label.name.is_main());
    let (proposal, _) = handoff.version();
    let text = if main_task {
        let author = reviews::get_proposal(tx.conn(), proposal)
            .await?
            .ok_or(StoreError::Corrupt("proposals.number"))?
            .author;
        let own = agents::standing(tx.conn(), &author.agent())
            .await?
            .is_main_agent();
        let author = if own {
            MainAuthor::You
        } else {
            MainAuthor::Other(&author)
        };
        main_notice(handoff, task, why, lane, author)
    } else {
        review_lead_notice(handoff, task, why, lane)
    };
    tell_review_decider_in_tx(tx, buffer, task, proposal, text, main_task, now).await?;
    Ok(())
}

/// Why no reviewer agent takes the conflict, as the first sentence of a notice.
fn no_reviewer_reason(proposal: ProposalId, version: u32, why: &NoReviewer) -> String {
    match why {
        NoReviewer::Human(name) => format!("The human @{name} approved v{version}"),
        NoReviewer::Agent(agent) => format!("@{agent} approved v{version} and is not a reviewer"),
        NoReviewer::ClaimGone => {
            format!("No reviewer that approved v{version} holds the review claim of {proposal}")
        }
        NoReviewer::NotResumed(agent) => {
            format!("@{agent} approved v{version}, but fold could not resume it")
        }
    }
}

/// Who built the proposal of a task of the area main, as the main agent that gets the notice sees it.
enum MainAuthor<'a> {
    /// The main agent itself, which fixes its own proposal in its task workspace.
    You,
    /// Another worker, such as the task worker of a task that came into main with its proposal open.
    Other(&'a WorkerName),
}

/// The notice to the main agent for a task of the area main, whose reviews only it or a human decides, so no reviewer is started for it and nobody holds its review claim. The main agent fixes its own proposal as the author, with `sync_workspace` and `update_proposal`; another author's proposal it sends back with `request_changes`, which goes to that author.
fn main_notice(
    handoff: &Handoff<'_>,
    task: TaskId,
    why: &NoReviewer,
    lane: Option<&str>,
    author: MainAuthor<'_>,
) -> String {
    let (proposal, version) = handoff.version();
    let noun = handoff.noun();
    let head = format!(
        "{proposal} v{version} for {task} {}.{} {}. {task} is a task of main, so no reviewer takes the {noun}.",
        handoff.what(),
        lane_note(lane),
        no_reviewer_reason(proposal, version, why),
    );
    match author {
        MainAuthor::You => format!(
            "{head} You built {proposal}, so you fix the {noun} as its author; when it needs a person's decision, ask the humans. The task stays in Review.\n{}\nYour steps: {}",
            handoff.facts(),
            handoff.author_steps(task)
        ),
        MainAuthor::Other(author) => format!(
            "{head} {author} built {proposal}, so the author fixes it: call submit_review for {proposal} with the verdict request_changes and a note of the {noun}, and fold sends it to the author. When the {noun} needs a person's decision, ask the humans. The task stays in Review.\n{}",
            handoff.facts()
        ),
    }
}

/// The notice to the review lead for a handoff that no reviewer agent takes on its own.
fn review_lead_notice(
    handoff: &Handoff<'_>,
    task: TaskId,
    why: &NoReviewer,
    lane: Option<&str>,
) -> String {
    let (proposal, version) = handoff.version();
    let noun = handoff.noun();
    let reason = no_reviewer_reason(proposal, version, why);
    format!(
        "{proposal} v{version} for {task} {}.{} {reason}, so the {noun} waits for a reviewer: start one for {proposal} with start_worker. The task stays in Review and its author gets no {noun} notice.\n{}\nThe reviewer's steps: {}",
        handoff.what(),
        lane_note(lane),
        handoff.facts(),
        handoff.steps()
    )
}

#[cfg(test)]
mod tests {
    use fold_core::merge::{ReportFile, ReportKind};
    use fold_core::object::{ObjectKind, hash_object};

    use super::*;

    fn report(paths: &[&str]) -> ConflictReport {
        let hash = |text: &str| hash_object(ObjectKind::Tree, text.as_bytes());
        ConflictReport {
            proposal: ProposalId::from_number(2).unwrap(),
            version: 3,
            base_revision: RevisionId::from_number(1).unwrap(),
            main_revision: RevisionId::from_number(4).unwrap(),
            trees: ReportTrees {
                base: hash("base"),
                main: hash("main"),
                version: hash("version"),
            },
            files: paths
                .iter()
                .map(|path| ReportFile {
                    path: (*path).to_owned(),
                    kind: ReportKind::Text,
                    base: None,
                    main: None,
                    version: None,
                    hunks: Vec::new(),
                })
                .collect(),
        }
    }

    #[test]
    fn a_lane_failure_turn_names_the_run_the_lane_and_the_steps() {
        let task = TaskId::from_number(7).unwrap();
        let handoff = Handoff::LaneChecks {
            proposal: ProposalId::from_number(2).unwrap(),
            version: 3,
            run: CheckRunId::from_number(11).unwrap(),
            main: RevisionId::from_number(8).unwrap(),
        };
        let turn = reviewer_turn(&handoff, task, Some("migrations"));
        for wanted in [
            "P-2 v3 for T-7, which you approved, failed its integration checks (cr-11) on its merge with main r8 and was not integrated. Lane migrations moved",
            "You fix the failure, not the author",
            "get_check_run with cr-11",
            "merged onto the current main",
            "submit_review_fix",
        ] {
            assert!(turn.contains(wanted), "{wanted}: {turn}");
        }
        let why = NoReviewer::ClaimGone;
        let lead = review_lead_notice(&handoff, task, &why, Some("migrations"));
        assert!(lead.contains("Lane migrations moved"));
        assert!(lead.contains("so the failure waits for a reviewer"));
        let main = main_notice(&handoff, task, &why, None, MainAuthor::You);
        for wanted in [
            "so no reviewer takes the failure",
            "you fix the failure as its author",
            "get_check_run with cr-11",
            "Call sync_workspace for the task workspace of T-7",
            "update_proposal for P-2",
            "fold integrates the new version only after an approval of that version: a human approves it, or you approve it with submit_review only when the user said so for T-7 and T-7 has no human review mark",
        ] {
            assert!(main.contains(wanted), "{wanted}: {main}");
        }
        assert!(!main.contains("Lane "));
        let conflict = reviewer_turn(&Handoff::Conflict(&report(&["a.rs"])), task, Some("m"));
        assert!(conflict.contains("was not integrated. Lane m moved"));
    }

    #[test]
    fn a_refresh_turn_names_the_lane_text_with_or_without_conflicting_files() {
        let task = TaskId::from_number(7).unwrap();
        let clean = report(&[]);
        let turn = reviewer_turn(
            &Handoff::of_conflict(&clean, Some("redo it")),
            task,
            Some("m"),
        );
        for wanted in [
            "P-2 v3 for T-7, which you approved, needs its lane's refresh on main at r4 and was not integrated. Lane m moved",
            "You fix the refresh, not the author",
            "The lane asks for a refresh: redo it",
            "Do the lane's refresh there",
            "submit_review_fix",
        ] {
            assert!(turn.contains(wanted), "{wanted}: {turn}");
        }
        assert!(!turn.contains("Conflicting paths"), "{turn}");
        let both = report(&["a.rs"]);
        let turn = reviewer_turn(
            &Handoff::of_conflict(&both, Some("redo it")),
            task,
            Some("m"),
        );
        for wanted in [
            "conflicts with main at r4 and needs its lane's refresh",
            "You fix the conflict, not the author",
            "The lane asks for a refresh: redo it\nConflicting paths (1): a.rs.",
            "Do the lane's refresh in the same fix.",
        ] {
            assert!(turn.contains(wanted), "{wanted}: {turn}");
        }
        let lead = review_lead_notice(
            &Handoff::of_conflict(&clean, Some("redo it")),
            task,
            &NoReviewer::ClaimGone,
            Some("m"),
        );
        assert!(
            lead.contains("so the refresh waits for a reviewer"),
            "{lead}"
        );
        assert!(matches!(
            Handoff::of_conflict(&clean, None),
            Handoff::Conflict(_)
        ));
    }

    #[test]
    fn a_conflicted_event_with_a_refresh_and_no_file_reads_as_a_lane_refresh() {
        let event = |data: Value| Event {
            seq: 1,
            event_type: types::INTEGRATION_CONFLICTED,
            actor: fold_core::EventActor::fold(),
            task: None,
            proposal: ProposalId::from_number(2),
            workspace: None,
            revision: None,
            data,
            created_at: fold_core::Timestamp::from_millis(0).unwrap(),
        };
        let refresh = event(
            json!({"version": 3, "fixer": "reviewer-2", "lane": "m", "refresh": "redo it", "files": 0, "before_turn": true}),
        );
        assert_eq!(
            handoff_reason(&refresh, 3),
            Some(ConflictedReason::LaneRefresh {
                lane: "m".to_owned(),
                refresh: "redo it".to_owned(),
                fixer: None,
                before_turn: true,
            })
        );
        let with_files = event(
            json!({"version": 3, "fixer": null, "lane": "m", "refresh": "redo it", "files": 1}),
        );
        assert_eq!(
            handoff_reason(&with_files, 3),
            Some(ConflictedReason::MergeConflict {
                fixer: None,
                before_turn: false
            })
        );
        let plain = event(json!({"version": 3, "lane": "m", "refresh": null, "files": 0}));
        assert!(matches!(
            handoff_reason(&plain, 3),
            Some(ConflictedReason::MergeConflict { .. })
        ));
    }

    #[test]
    fn the_reviewer_turn_says_who_fixes_the_conflict_and_how() {
        let task = TaskId::from_number(7).unwrap();
        let turn = reviewer_turn(&Handoff::Conflict(&report(&["a.rs"])), task, None);
        for wanted in [
            "P-2 v3 for T-7, which you approved, conflicts with main at r4",
            "You fix the conflict, not the author",
            "Conflicting paths (1): a.rs.",
            "create_review_checkout for P-2",
            "submit_review_fix",
            "request_changes",
        ] {
            assert!(turn.contains(wanted), "{wanted}: {turn}");
        }
    }

    #[test]
    fn a_conflict_of_a_main_task_asks_the_main_agent_and_starts_no_reviewer() {
        let task = TaskId::from_number(7).unwrap();
        let why = NoReviewer::Agent(AgentName::parse("main").unwrap());
        let report = report(&["a.rs"]);
        let own = main_notice(
            &Handoff::Conflict(&report),
            task,
            &why,
            None,
            MainAuthor::You,
        );
        for wanted in [
            "P-2 v3 for T-7 conflicts with main at r4",
            "@main approved v3 and is not a reviewer",
            "T-7 is a task of main, so no reviewer takes the conflict",
            "You built P-2, so you fix the conflict as its author",
            "Conflicting paths (1): a.rs.",
            "Call sync_workspace for the task workspace of T-7",
            "remove each .fold-main file",
            "update_proposal for P-2",
            "fold integrates the new version only after an approval of that version: a human approves it, or you approve it with submit_review only when the user said so for T-7 and T-7 has no human review mark",
        ] {
            assert!(own.contains(wanted), "{wanted}: {own}");
        }
        let author = WorkerName::parse("backend-worker-3").unwrap();
        let other = main_notice(
            &Handoff::Conflict(&report),
            task,
            &why,
            None,
            MainAuthor::Other(&author),
        );
        for wanted in [
            "backend-worker-3 built P-2, so the author fixes it",
            "submit_review for P-2 with the verdict request_changes",
            "Conflicting paths (1): a.rs.",
        ] {
            assert!(other.contains(wanted), "{wanted}: {other}");
        }
        for notice in [&own, &other] {
            for refused in [
                "claim_review",
                "create_review_checkout",
                "submit_review_fix",
                "start_worker",
            ] {
                assert!(!notice.contains(refused), "{refused}: {notice}");
            }
        }
    }

    #[test]
    fn the_main_author_redoes_a_lane_refresh_in_its_task_workspace() {
        let task = TaskId::from_number(7).unwrap();
        let why = NoReviewer::ClaimGone;
        let clean = report(&[]);
        let refresh = main_notice(
            &Handoff::of_conflict(&clean, Some("redo it")),
            task,
            &why,
            Some("m"),
            MainAuthor::You,
        );
        for wanted in [
            "needs its lane's refresh on main at r4",
            "Lane m moved",
            "The lane asks for a refresh: redo it",
            "Do the lane's refresh there",
            "update_proposal for P-2",
            "fold integrates the new version only after an approval of that version: a human approves it, or you approve it with submit_review only when the user said so for T-7 and T-7 has no human review mark",
        ] {
            assert!(refresh.contains(wanted), "{wanted}: {refresh}");
        }
        let conflicting = report(&["a.rs"]);
        let both = main_notice(
            &Handoff::of_conflict(&conflicting, Some("redo it")),
            task,
            &why,
            Some("m"),
            MainAuthor::You,
        );
        assert!(both.contains("remove each .fold-main file"), "{both}");
        assert!(
            both.contains("Do the lane's refresh in the same version."),
            "{both}"
        );
        for notice in [&refresh, &both] {
            assert!(!notice.contains("create_review_checkout"), "{notice}");
        }
    }

    #[test]
    fn the_review_lead_notice_names_why_no_reviewer_takes_the_conflict() {
        let task = TaskId::from_number(7).unwrap();
        let many = report(&["a", "b", "c", "d", "e", "f", "g"]);
        let agent = AgentName::parse("reviewer-2").unwrap();
        for (why, wanted) in [
            (
                NoReviewer::Human(HumanName::parse("ana").unwrap()),
                "The human @ana approved v3",
            ),
            (
                NoReviewer::Agent(AgentName::parse("main").unwrap()),
                "@main approved v3 and is not a reviewer",
            ),
            (
                NoReviewer::ClaimGone,
                "No reviewer that approved v3 holds the review claim of P-2",
            ),
            (
                NoReviewer::NotResumed(agent.clone()),
                "@reviewer-2 approved v3, but fold could not resume it",
            ),
        ] {
            let notice = review_lead_notice(&Handoff::Conflict(&many), task, &why, None);
            assert!(notice.contains(wanted), "{wanted}: {notice}");
            assert!(
                notice.contains("Conflicting paths (7): a, b, c, d, e and 2 more."),
                "{notice}"
            );
            assert!(
                notice.contains("start one for P-2 with start_worker"),
                "{notice}"
            );
        }
    }
}

/// Why an open proposal is flagged `conflicted`, from the newest handoff event of its current version, so it reads the same after a daemon restart, with the agent that acts on the handoff now.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ConflictedReason {
    /// The merge with main conflicted: the conflict report holds the files.
    MergeConflict {
        /// The agent that fixes it now (see [`acting_fixer`]); `None` when the review lead acts.
        fixer: Option<AgentName>,
        /// fold found the conflict by its test-merge after another integration moved main, before the version's own turn.
        before_turn: bool,
    },
    /// The version's lane moved since its base and names a `refresh`, and the merge with main was clean: the reviewer redoes the lane's step on the new main.
    LaneRefresh {
        lane: String,
        /// The lane's `refresh` text.
        refresh: String,
        /// The agent that redoes it now (see [`acting_fixer`]); `None` when the review lead acts.
        fixer: Option<AgentName>,
        /// fold found it by its test-merge after another integration moved main, before the version's own turn.
        before_turn: bool,
    },
    /// The integration checks failed on the merge with main after another member of the lane integrated.
    LaneChecksFailed {
        lane: String,
        run: CheckRunId,
        /// The agent that fixes it now (see [`acting_fixer`]); `None` when the review lead acts.
        fixer: Option<AgentName>,
    },
}

impl ConflictedReason {
    /// The agent that acts on the handoff now; `None` when the review lead acts.
    pub fn fixer(&self) -> Option<&AgentName> {
        match self {
            Self::MergeConflict { fixer, .. }
            | Self::LaneRefresh { fixer, .. }
            | Self::LaneChecksFailed { fixer, .. } => fixer.as_ref(),
        }
    }

    fn fixer_mut(&mut self) -> &mut Option<AgentName> {
        match self {
            Self::MergeConflict { fixer, .. }
            | Self::LaneRefresh { fixer, .. }
            | Self::LaneChecksFailed { fixer, .. } => fixer,
        }
    }
}

/// The reason of a handoff event of `version`, without its fixer: `integration.conflicted`, or a failed integration `checks.finished` with a `lane`; `None` for any other event.
fn handoff_reason(event: &Event, version: u32) -> Option<ConflictedReason> {
    let data = &event.data;
    if data.get("version").and_then(Value::as_u64) != Some(u64::from(version)) {
        return None;
    }
    if event.event_type == types::INTEGRATION_CONFLICTED {
        let before_turn = data
            .get("before_turn")
            .and_then(Value::as_bool)
            .unwrap_or(false);
        let refresh = data.get("refresh").and_then(Value::as_str);
        let lane = data.get("lane").and_then(Value::as_str);
        let files = data.get("files").and_then(Value::as_u64);
        if let (Some(refresh), Some(lane), Some(0)) = (refresh, lane, files) {
            return Some(ConflictedReason::LaneRefresh {
                lane: lane.to_owned(),
                refresh: refresh.to_owned(),
                fixer: None,
                before_turn,
            });
        }
        return Some(ConflictedReason::MergeConflict {
            fixer: None,
            before_turn,
        });
    }
    if event.event_type != types::CHECKS_FINISHED {
        return None;
    }
    let lane = data.get("lane").and_then(Value::as_str)?;
    let run = data.get("run").and_then(Value::as_str)?.parse().ok()?;
    Some(ConflictedReason::LaneChecksFailed {
        lane: lane.to_owned(),
        run,
        fixer: None,
    })
}

/// The reason `proposal` is flagged for `version`, from its newest handoff event of that version, with the agent that acts on it now from [`acting_fixer`]; `None` when it has none. It pages the proposal's own events newest first and stops at the first handoff.
pub(crate) async fn conflicted_reason(
    conn: &mut SqliteConnection,
    proposal: ProposalId,
    version: u32,
) -> Result<Option<ConflictedReason>, StoreError> {
    let handoffs = [types::INTEGRATION_CONFLICTED, types::CHECKS_FINISHED];
    let mut before = None;
    loop {
        let page =
            events::newest_for_proposal(&mut *conn, proposal, &handoffs, before, events::MAX_PAGE)
                .await?;
        let found = page
            .iter()
            .find_map(|event| Some((event, handoff_reason(event, version)?)));
        if let Some((event, mut reason)) = found {
            *reason.fixer_mut() =
                acting_fixer(conn, proposal, version, event.seq, event.created_at).await?;
            return Ok(Some(reason));
        }
        match page.last() {
            Some(last) if page.len() == events::MAX_PAGE => before = Some(last.seq),
            _ => return Ok(None),
        }
    }
}
