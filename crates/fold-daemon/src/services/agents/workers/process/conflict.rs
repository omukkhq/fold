use std::collections::hash_map::Entry;
use std::sync::atomic::Ordering;

use fold_core::events::types;
use fold_core::{AgentName, CheckRunId, Event, EventActor, NewEvent, ProposalId, Role, codes};
use fold_store::agents::WorkerProcessRow;
use fold_store::reviews::{self, ProposalRow, ProposalState, checks};
use fold_store::{SqliteConnection, StoreError, agents, events};
use serde_json::{Value, json};

use super::own_work::OwnWork;
use super::resume::SessionStart;
use super::{Input, Supervisor, lock};
use crate::services::agents::AgentError;
use crate::services::agents::workers::{SESSION_LOST, is_paused_refusal, session_lost};
use crate::services::events::EventBuffer;
use crate::services::reviews::{
    Handed, Handoff, NoReviewer, handed, handoff_notice_in_tx, of_version, reviewer_turn,
};

/// A conflict, or failed integration checks of a lane member after its lane moved, that an event gives to the reviewer that approved the version.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) struct Owed {
    pub proposal: ProposalId,
    pub version: u32,
    /// The `seq` of the handoff event, which tells this handoff from a later one for the same version.
    pub seq: u64,
    pub agent: AgentName,
    /// The lane main moved in since the version's base, for the note of the turn.
    pub lane: Option<String>,
    /// The failed integration run of a lane member; `None` for a conflict.
    pub run: Option<CheckRunId>,
    /// The `refresh` of the lane that moved, which the reviewer redoes with the conflict.
    pub refresh: Option<String>,
    /// fold gave the conflict to `agent` already: it only matters again when `agent`'s session is found gone, so the review lead is told.
    pub taken: bool,
}

/// Whether `event` hands a version to a reviewer to fix on main: `integration.conflicted`, or a failed integration `checks.finished` with a `lane`.
fn is_handoff(event: &Event) -> bool {
    event.event_type == types::INTEGRATION_CONFLICTED
        || (event.event_type == types::CHECKS_FINISHED
            && event.data.get("lane").and_then(Value::as_str).is_some())
}

/// What a handoff event gives the reviewer it names as `fixer`; `None` for any other event and for a handoff that went to the review lead.
pub(super) fn conflict_fixer(event: &Event) -> Option<Owed> {
    if !is_handoff(event) {
        return None;
    }
    let version = event
        .data
        .get("version")
        .and_then(Value::as_u64)
        .and_then(|version| u32::try_from(version).ok())?;
    let agent = event
        .data
        .get("fixer")
        .and_then(Value::as_str)
        .and_then(|name| AgentName::parse(name).ok())?;
    let lane = event
        .data
        .get("lane")
        .and_then(Value::as_str)
        .map(str::to_owned);
    let refresh = event
        .data
        .get("refresh")
        .and_then(Value::as_str)
        .map(str::to_owned);
    let run = (event.event_type == types::CHECKS_FINISHED)
        .then(|| event.data.get("run").and_then(Value::as_str)?.parse().ok())
        .flatten();
    Some(Owed {
        proposal: event.proposal?,
        version,
        seq: event.seq,
        agent,
        lane,
        run,
        refresh,
        taken: false,
    })
}

/// [`owed_fixer`] over the stored events of `proposal`, read newest first until a page holds a handoff of `version`: nothing older than the newest handoff decides what is owed. It reads on `conn`, so a write transaction reads its own state.
async fn stored_owed_fixer(
    conn: &mut SqliteConnection,
    proposal: ProposalId,
    version: u32,
) -> Result<Option<Owed>, StoreError> {
    let decisive = [
        types::INTEGRATION_CONFLICTED,
        types::CHECKS_FINISHED,
        types::WORKER_RESUMED,
    ];
    let mut found = Vec::new();
    let mut before = None;
    loop {
        let page =
            events::newest_for_proposal(&mut *conn, proposal, &decisive, before, events::MAX_PAGE)
                .await?;
        let more = page.len() == events::MAX_PAGE
            && !page
                .iter()
                .any(|event| is_handoff(event) && of_version(event, version));
        before = page.last().map(|event| event.seq);
        found.extend(page);
        if !more {
            break;
        }
    }
    found.reverse();
    Ok(owed_fixer(&found, version))
}

/// What the reviewer still owes for `version`, from the handoff and `worker.resumed` events of one proposal in `seq` order: the newest handoff of that version, unless a `worker.resumed` of reason `conflict` for that version follows it. When the newest of those records a resume that ran, the conflict stays owed as `taken`, for the notice to the review lead if that reviewer's session is found gone; when it records the notice to the review lead (`resumed` false), nothing is owed.
pub(super) fn owed_fixer(events: &[Event], version: u32) -> Option<Owed> {
    let at = events
        .iter()
        .rposition(|event| is_handoff(event) && of_version(event, version))?;
    let owed = conflict_fixer(&events[at])?;
    match handed(events[at + 1..].iter().rev(), version) {
        None => Some(owed),
        Some(Handed::Reviewer) => Some(Owed {
            taken: true,
            ..owed
        }),
        Some(Handed::ReviewLead(_)) => None,
    }
}

/// The proposal and version whose conflict one pass at a time gives.
type GiveKey = (ProposalId, u32);

/// The keys of the gives that run, each with the request of the passes that found it taken: `Some(ended_only)`, `ended_only` only when every such pass asked for it.
type GiveKeys = std::collections::HashMap<GiveKey, Option<bool>>;

/// Takes `key`. A pass that finds it taken leaves its request on the key and ends: the holder gives again before it frees the key, so a decision the holder made before that pass's event, such as a start the worker limits refused before they were raised, does not decide for it.
fn take_key(keys: &mut GiveKeys, key: GiveKey, ended_only: bool) -> bool {
    match keys.entry(key) {
        Entry::Vacant(slot) => {
            slot.insert(None);
            true
        }
        Entry::Occupied(mut slot) => {
            let request = slot.get_mut();
            *request = Some(request.is_none_or(|earlier| earlier && ended_only));
            false
        }
    }
}

/// The request that passes left on `key` since the holder last looked, which the holder now answers.
fn take_request(keys: &mut GiveKeys, key: GiveKey) -> Option<bool> {
    keys.get_mut(&key).and_then(Option::take)
}

/// [`take_request`], or, when there is none, frees `key` in the same step, so a pass that comes next takes it and no request falls between the holder's last look and its release.
fn release_or_take_request(keys: &mut GiveKeys, key: GiveKey) -> Option<bool> {
    let request = take_request(keys, key);
    if request.is_none() {
        keys.remove(&key);
    }
    request
}

/// The worker row of `agent` when it is a reviewer that still holds the review claim of `proposal`.
async fn holding_reviewer(
    conn: &mut SqliteConnection,
    proposal: ProposalId,
    agent: &AgentName,
) -> Result<Option<WorkerProcessRow>, AgentError> {
    let holds = reviews::unreleased_review_claim(&mut *conn, proposal)
        .await?
        .is_some_and(|claim| claim.worker.agent() == *agent);
    Ok(agents::find_worker_process(conn, agent)
        .await?
        .filter(|worker| worker.role == Role::Reviewer && holds))
}

/// How the conflict reached the reviewer.
enum Given {
    /// The reviewer runs: the conflict is its next turn.
    Told,
    /// The resumed session runs its turn.
    Resumed,
    /// The reviewer cannot take it; `lost` is its worker row when its session is gone.
    Refused { lost: Option<i64> },
    /// fold stops the reviewer as a finished worker, so a turn sent now would be lost: the conflict goes to it once the stop has settled.
    AfterStop,
    /// The worker limits hold the resume back: the conflict stays owed, an owed resume ranked by its time, and a freed place gives it.
    Waits,
    /// Nothing to give now: the version moved on, was integrated or closed, its conflict is gone, or a pause holds the start back.
    Stale,
}

impl Supervisor {
    /// Gives the conflict of `version` to `agent`, the reviewer that approved it: a running reviewer gets the conflict report as its next turn, and a stopped or failed one is resumed in its own session with it, with `worker.resumed` of reason `conflict` once that session runs. A reviewer that fold stops as finished, as it does once the reviewer's approval is in, which is often just before the integration that approval started conflicts, gets the conflict once the stop has settled: resumed in its own session when it stopped, told when it kept running. A start that the worker limits refuse leaves the conflict owed, and the next freed place gives it (see [`Supervisor::give_owed_conflicts_to_ended`]). Only when the reviewer cannot take it, because it lost the review claim, it is parked by another agent, its session is gone or its process ends before it runs, does the review lead get the notice to start a reviewer for the conflict. A reviewer that took the conflict and whose session another resume then loses gets the same notice, once: a stored `taken` conflict is given again only when the session is gone. A version that moved on, or a proposal that left `open`, is left alone, and so is a start that a pause refuses: the resume of the pause gives the conflict.
    pub(super) async fn give_conflict_to_reviewer(self, owed: Owed) {
        self.give_conflict_once(owed, false).await;
    }

    /// Gives each conflict that [`Supervisor::give_owed_conflicts`] finds to its reviewer when that reviewer has stopped or failed, such as one whose start the worker limits refused; a running reviewer is left until it stops again. A retry that finds the reviewer cannot take the conflict, such as a resume whose process ends before its turn, a session another resume lost or a claim that moved, sends the review lead the notice, once for each version. The watcher runs it when a place may have freed: a worker stopped or failed, or the limits changed.
    pub(super) async fn give_owed_conflicts_to_ended(self) {
        self.give_owed(true).await;
    }

    async fn give_conflict_once(self, owed: Owed, ended_only: bool) {
        #[cfg(feature = "failpoints")]
        fail::fail_point!("conflict_give_owed_read");
        self.give_keyed(owed, ended_only).await;
        #[cfg(feature = "failpoints")]
        fail::fail_point!("conflict_give_ended");
    }

    /// A pass takes its resume place only for a conflict it can still act on, and acts on the owed state it reads once it holds the key: another pass may have given the conflict since `owed` was read, and the key lets one pass at a time read and act. The pass of a later handoff of the same version ends at once while the key is held, so the holder reads again after each give and gives a handoff it has not given yet; a handoff the pass was not started for is given as the handoff's own event gives it, also to a running reviewer.
    async fn give_keyed(&self, owed: Owed, ended_only: bool) {
        match self.taken_and_settled(&owed).await {
            Ok(false) => {}
            Ok(true) => return,
            Err(error) => {
                tracing::warn!(agent = %owed.agent, proposal = %owed.proposal, code = crate::services::agents::code_of(&error), "could not read the reviewer of a conflict");
                return;
            }
        }
        #[cfg(feature = "failpoints")]
        fail::fail_point!("conflict_give_ticket");
        if !self.start_ticket().await {
            return;
        }
        let key = (owed.proposal, owed.version);
        if !self.take_giving_key(key, ended_only) {
            return;
        }
        #[cfg(feature = "failpoints")]
        fail::fail_point!("conflict_give_keyed");
        let (mut given_seq, mut again, mut ended) = (None, false, ended_only);
        let given = loop {
            match self.give_round(&owed, ended, again, given_seq).await {
                Err(error) => {
                    lock(&self.inner.giving_conflicts).remove(&key);
                    break Err(error);
                }
                // The next round reads again, for a later handoff of the version, and for a pass that asked for another round meanwhile.
                Ok(Some(seq)) => {
                    given_seq = Some(seq);
                    let request = take_request(&mut lock(&self.inner.giving_conflicts), key);
                    (again, ended) = (request.is_some(), request.unwrap_or(ended));
                }
                // Nothing left to give: the key is freed in the step that finds no other request, so no request falls between the last read and the release.
                Ok(None) => {
                    let request =
                        release_or_take_request(&mut lock(&self.inner.giving_conflicts), key);
                    match request {
                        Some(request) => (again, ended) = (true, request),
                        None => break Ok(()),
                    }
                }
            }
        };
        if let Err(error) = given {
            tracing::warn!(agent = %owed.agent, proposal = %owed.proposal, code = crate::services::agents::code_of(&error), "could not give a conflict to its reviewer");
        }
    }

    fn take_giving_key(&self, key: GiveKey, ended_only: bool) -> bool {
        take_key(&mut lock(&self.inner.giving_conflicts), key, ended_only)
    }

    /// One read of the owed state and, when something is owed that this pass has not given (or `again`), one give of it; the `seq` of what it gave.
    async fn give_round(
        &self,
        owed: &Owed,
        ended: bool,
        again: bool,
        given_seq: Option<u64>,
    ) -> Result<Option<u64>, AgentError> {
        let fresh = self.read_stored_owed(owed.proposal, owed.version).await?;
        let Some(fresh) = fresh.filter(|fresh| again || Some(fresh.seq) != given_seq) else {
            return Ok(None);
        };
        let ended_only = ended && fresh.seq == owed.seq;
        self.give_conflict(&fresh, ended_only).await?;
        Ok(Some(fresh.seq))
    }

    /// Whether `owed` is a conflict that its reviewer took and whose session is intact: nothing is left to give, because a taken conflict matters again only when the reviewer's session is found gone (see [`Supervisor::offer`]).
    async fn taken_and_settled(&self, owed: &Owed) -> Result<bool, AgentError> {
        if !owed.taken {
            return Ok(false);
        }
        let mut conn = self
            .inner
            .store
            .read()
            .acquire()
            .await
            .map_err(StoreError::from)?;
        let reviewer = holding_reviewer(&mut conn, owed.proposal, &owed.agent).await?;
        Ok(!reviewer.is_some_and(|worker| session_lost(&worker)))
    }

    /// The owed state of `version` as it is stored now: `None` when nothing is owed, such as when the review lead was told.
    async fn read_stored_owed(
        &self,
        proposal: ProposalId,
        version: u32,
    ) -> Result<Option<Owed>, StoreError> {
        let mut conn = self.inner.store.read().acquire().await?;
        stored_owed_fixer(&mut conn, proposal, version).await
    }

    /// Gives each conflict that its reviewer has not taken, from the stored state: an open proposal flagged with a conflict and no requested changes, whose current version's newest `integration.conflicted` names a fixer that no `worker.resumed` of reason `conflict` answered (see [`owed_fixer`]). The watcher runs it after it fell behind the bus and a daemon start runs it, because the live event that gives a conflict can be lost; a reviewer that ran when fold told it of the conflict hears of it again then. A read that fails is logged and the rest is served.
    pub(super) async fn give_owed_conflicts(self) {
        self.give_owed(false).await;
    }

    async fn give_owed(self, ended_only: bool) {
        let read = self.inner.store.read();
        let open = match reviews::list_proposals(read, Some(ProposalState::Open), None).await {
            Ok(open) => open,
            Err(error) => {
                tracing::warn!(
                    code = error.log_code(),
                    "could not read the open proposals for owed conflicts"
                );
                return;
            }
        };
        for row in open
            .into_iter()
            .filter(|row| row.conflicted && !row.changes_requested)
        {
            let owed = match self.read_stored_owed(row.id, row.current_version).await {
                Ok(owed) => owed,
                Err(error) => {
                    tracing::warn!(proposal = %row.id, code = error.log_code(), "could not read the events of a conflicted proposal");
                    continue;
                }
            };
            if let Some(owed) = owed {
                self.clone().give_conflict_once(owed, ended_only).await;
            }
        }
    }

    async fn give_conflict(&self, owed: &Owed, ended_only: bool) -> Result<(), AgentError> {
        let read = self.inner.store.read();
        let Some(row) = reviews::get_proposal(read, owed.proposal).await? else {
            return Ok(());
        };
        let report;
        let handoff = match owed.run {
            Some(run) => {
                let Some(run_row) = checks::get_run(read, run).await? else {
                    return Ok(());
                };
                Handoff::LaneChecks {
                    proposal: owed.proposal,
                    version: owed.version,
                    run,
                    main: run_row.base,
                }
            }
            None => {
                let Some(found) =
                    reviews::conflict_report(read, owed.proposal, owed.version).await?
                else {
                    return Ok(());
                };
                report = found;
                Handoff::of_conflict(&report, owed.refresh.as_deref())
            }
        };
        let lane = owed.lane.as_deref();
        let mut given = self.offer(&row, owed, &handoff, ended_only).await?;
        if matches!(given, Given::AfterStop) && self.until_stop_settled(&owed.agent).await {
            given = self.offer(&row, owed, &handoff, ended_only).await?;
        }
        match given {
            // A stop that has not settled in time ends with `worker.stopped`, whose freed place gives the conflict.
            Given::Told | Given::Stale | Given::Waits | Given::AfterStop => Ok(()),
            Given::Resumed => {
                self.record_conflict_resumed(&row, owed.version, &owed.agent)
                    .await
            }
            Given::Refused { lost } => {
                let why = NoReviewer::NotResumed(owed.agent.clone());
                self.conflict_to_review_lead(&row, owed, &handoff, &why, lost, lane)
                    .await
            }
        }
    }

    async fn offer(
        &self,
        row: &ProposalRow,
        owed: &Owed,
        handoff: &Handoff<'_>,
        ended_only: bool,
    ) -> Result<Given, AgentError> {
        let (agent, version) = (&owed.agent, owed.version);
        let lane = owed.lane.as_deref();
        // The proposal, the claim and the row are read under the lock, so a second start of the reviewer finds it running.
        let resuming = self.inner.resuming.lock().await;
        let mut conn = self
            .inner
            .store
            .read()
            .acquire()
            .await
            .map_err(StoreError::from)?;
        let Some(current) = reviews::get_proposal(&mut *conn, row.id).await? else {
            return Ok(Given::Stale);
        };
        if current.state != ProposalState::Open
            || current.current_version != version
            || !current.conflicted
        {
            return Ok(Given::Stale);
        }
        let Some(worker) = holding_reviewer(&mut conn, row.id, agent).await? else {
            return Ok(if owed.taken {
                Given::Stale
            } else {
                Given::Refused { lost: None }
            });
        };
        drop(conn);
        // A session that another resume lost, such as one for a message, cannot take the conflict either, also after fold gave it.
        if session_lost(&worker) {
            return Ok(Given::Refused { lost: None });
        }
        // A conflict that fold gave to a reviewer whose session is intact is that reviewer's to fix.
        if owed.taken {
            return Ok(Given::Stale);
        }
        // A retry leaves a running reviewer alone: it was told, or it runs for other work and gets the conflict once it stops again.
        if ended_only && worker.state.is_running() {
            return Ok(Given::Stale);
        }
        if self.is_stopping(agent).await? {
            return Ok(Given::AfterStop);
        }
        let turn = reviewer_turn(handoff, row.task, lane);
        if worker.state.is_running() {
            return Ok(if self.tell_running(agent, turn) {
                Given::Told
            } else {
                Given::Refused { lost: None }
            });
        }
        // A parked reviewer waits for its go, so its review lead gives the conflict to another reviewer.
        if self.held_by_park(&worker).await? {
            return Ok(Given::Refused { lost: None });
        }
        let turn = format!("fold resumed you because {turn}");
        let watch = match self
            .resume(agent, turn.clone(), &[], &OwnWork::default())
            .await
        {
            Ok(watch) => watch,
            Err(AgentError::Fold(error)) if error.code() == codes::WORKER_EXISTS => {
                return Ok(if self.tell_running(agent, turn) {
                    Given::Told
                } else {
                    Given::Refused { lost: None }
                });
            }
            // The conflict stays owed, and the resume of the pause gives it.
            Err(error) if is_paused_refusal(&error) => return Ok(Given::Stale),
            Err(AgentError::Fold(error)) if error.code() == codes::WORKER_LIMIT_REACHED => {
                return Ok(Given::Waits);
            }
            Err(error) => return Err(error),
        };
        drop(resuming);
        let outcome = match watch {
            Some(watch) => watch.outcome().await,
            None => SessionStart::Ended,
        };
        Ok(match outcome {
            SessionStart::Went => Given::Resumed,
            SessionStart::Lost => Given::Refused {
                lost: Some(worker.id),
            },
            // A pause that ended the process leaves the conflict owed for its resume.
            SessionStart::Ended if self.is_paused().await? => Given::Stale,
            SessionStart::Ended => Given::Refused { lost: None },
        })
    }

    /// Sends `turn` to the running process of `agent`; false when it has none that fold still reads.
    fn tell_running(&self, agent: &AgentName, turn: String) -> bool {
        let input = lock(&self.inner.running)
            .get(agent)
            .filter(|run| !run.detached.load(Ordering::SeqCst))
            .map(|run| run.input.clone());
        input.is_some_and(|input| input.send(Input::Turn(turn)).is_ok())
    }

    async fn record_conflict_resumed(
        &self,
        row: &ProposalRow,
        version: u32,
        agent: &AgentName,
    ) -> Result<(), AgentError> {
        let event = NewEvent::new(types::WORKER_RESUMED, EventActor::fold())?
            .task(row.task)
            .proposal(row.id)
            .data(json!({
                "agent": agent.as_str(),
                "proposal": row.id.to_string(),
                "version": version,
                "reason": "conflict",
                "resumed": true,
            }))?;
        let now = self.inner.clock.now();
        let mut buffer = EventBuffer::new();
        self.inner
            .store
            .write(async |tx| {
                buffer.append(tx, &event, now).await?;
                Ok::<_, AgentError>(())
            })
            .await?;
        self.inner.bus.publish(buffer);
        Ok(())
    }

    /// The notice for a conflict its reviewer could not take, to the review lead or, for a task of main, the main agent; `lost` is the worker row whose session is gone, recorded so a later start begins a new session. The same write appends `worker.resumed` of reason `conflict` with `resumed` false for the version: [`owed_fixer`] counts the conflict as handed on, so no retry or daemon start sends the notice again, and [`crate::services::reviews::handed`] makes `waits_for` and `conflicted_reason` name the review lead. The write reads the owed state of the version first, and writes nothing, not even `lost`, when it is not the state `owed` came from: the review lead was told, the reviewer took the conflict or a later handoff replaced it.
    async fn conflict_to_review_lead(
        &self,
        row: &ProposalRow,
        owed: &Owed,
        handoff: &Handoff<'_>,
        why: &NoReviewer,
        lost: Option<i64>,
        lane: Option<&str>,
    ) -> Result<(), AgentError> {
        let now = self.inner.clock.now();
        let mut buffer = EventBuffer::new();
        self.inner
            .store
            .write(async |tx| {
                // The state `owed` was read in can have moved while the pass ran: the review lead was told, the reviewer took the conflict, or a later handoff replaced it. The write then does nothing.
                let still_owed = stored_owed_fixer(tx.conn(), row.id, owed.version)
                    .await?
                    .is_some_and(|stored| stored.seq == owed.seq && stored.taken == owed.taken);
                if !still_owed {
                    return Ok::<_, AgentError>(());
                }
                if let Some(id) = lost {
                    agents::mark_session_lost(tx, id, SESSION_LOST).await?;
                }
                handoff_notice_in_tx(tx, &mut buffer, handoff, row.task, why, lane, now)
                    .await
                    .map_err(AgentError::from)?;
                let handed = NewEvent::new(types::WORKER_RESUMED, EventActor::fold())?
                    .task(row.task)
                    .proposal(row.id)
                    .data(json!({
                        "agent": owed.agent.as_str(),
                        "proposal": row.id.to_string(),
                        "version": owed.version,
                        "reason": "conflict",
                        "resumed": false,
                    }))?;
                buffer.append(tx, &handed, now).await?;
                Ok::<_, AgentError>(())
            })
            .await?;
        self.inner.bus.publish(buffer);
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use fold_core::Timestamp;

    fn event(kind: fold_core::events::EventType, data: Value) -> Event {
        Event {
            seq: 1,
            event_type: kind,
            actor: EventActor::fold(),
            task: None,
            proposal: ProposalId::from_number(4),
            workspace: None,
            revision: None,
            data,
            created_at: Timestamp::from_millis(0).unwrap(),
        }
    }

    #[test]
    fn a_conflict_is_owed_until_the_review_lead_is_told_and_after_a_resume_only_for_a_lost_session()
    {
        let conflicted = |version: u32, fixer: Value| {
            event(
                types::INTEGRATION_CONFLICTED,
                json!({"version": version, "fixer": fixer}),
            )
        };
        let resumed = |version: u32, reason: &str, ran: bool| {
            event(
                types::WORKER_RESUMED,
                json!({"agent": "reviewer-3", "version": version, "reason": reason, "resumed": ran}),
            )
        };
        let owed = |events: &[Event]| {
            owed_fixer(events, 2).map(|owed| (owed.agent.as_str().to_owned(), owed.taken))
        };
        let reviewer = |taken: bool| Some(("reviewer-3".to_owned(), taken));
        assert_eq!(owed(&[conflicted(2, json!("reviewer-3"))]), reviewer(false));
        assert_eq!(
            owed(&[
                conflicted(2, json!("reviewer-3")),
                resumed(2, "new_version", true)
            ]),
            reviewer(false)
        );
        assert_eq!(
            owed(&[
                conflicted(2, json!("reviewer-3")),
                resumed(1, "conflict", true)
            ]),
            reviewer(false)
        );
        assert_eq!(
            owed(&[
                conflicted(2, json!("reviewer-3")),
                resumed(2, "conflict", true)
            ]),
            reviewer(true),
            "a resume that ran leaves the conflict owed for a lost session"
        );
        assert_eq!(
            owed(&[
                conflicted(2, json!("reviewer-3")),
                resumed(2, "conflict", false)
            ]),
            None,
            "the review lead was told"
        );
        assert_eq!(
            owed(&[
                conflicted(2, json!("reviewer-3")),
                resumed(2, "conflict", true),
                resumed(2, "conflict", false)
            ]),
            None,
            "the newest record decides"
        );
        assert_eq!(
            owed(&[
                resumed(2, "conflict", false),
                conflicted(2, json!("reviewer-3"))
            ]),
            reviewer(false)
        );
        assert_eq!(owed(&[conflicted(2, json!(null))]), None);
        assert_eq!(owed(&[conflicted(1, json!("reviewer-3"))]), None);
        assert_eq!(owed(&[]), None);
    }

    #[test]
    fn only_a_conflict_with_a_fixer_names_its_reviewer() {
        let given = event(
            types::INTEGRATION_CONFLICTED,
            json!({"version": 2, "fixer": "reviewer-3"}),
        );
        let owed = conflict_fixer(&given).unwrap();
        assert_eq!(owed.proposal.to_string(), "P-4");
        assert_eq!(owed.version, 2);
        assert!(!owed.taken);
        assert_eq!(owed.agent.as_str(), "reviewer-3");
        assert_eq!((owed.lane, owed.run, owed.refresh), (None, None, None));
        let refresh = event(
            types::INTEGRATION_CONFLICTED,
            json!({"version": 2, "fixer": "reviewer-3", "lane": "m", "refresh": "regenerate it", "files": 0}),
        );
        let owed = conflict_fixer(&refresh).unwrap();
        assert_eq!(owed.lane.as_deref(), Some("m"));
        assert_eq!(owed.refresh.as_deref(), Some("regenerate it"));
        let lane_checks = event(
            types::CHECKS_FINISHED,
            json!({"version": 2, "fixer": "reviewer-3", "lane": "migrations", "run": "cr-9", "stage": "integration", "state": "failed"}),
        );
        let owed = conflict_fixer(&lane_checks).unwrap();
        assert_eq!(owed.lane.as_deref(), Some("migrations"));
        assert_eq!(owed.run.map(|run| run.to_string()).as_deref(), Some("cr-9"));
        let plain_checks = event(
            types::CHECKS_FINISHED,
            json!({"version": 2, "fixer": "reviewer-3", "run": "cr-9"}),
        );
        assert!(
            conflict_fixer(&plain_checks).is_none(),
            "only a lane failure is a handoff"
        );
        let to_lead = event(
            types::INTEGRATION_CONFLICTED,
            json!({"version": 2, "fixer": null}),
        );
        assert!(conflict_fixer(&to_lead).is_none());
        let other = event(
            types::PROPOSAL_OPENED,
            json!({"version": 2, "fixer": "reviewer-3"}),
        );
        assert!(conflict_fixer(&other).is_none());
    }

    #[test]
    fn a_lane_failure_is_owed_like_a_conflict() {
        let lane_checks = |version: u32| {
            event(
                types::CHECKS_FINISHED,
                json!({"version": version, "fixer": "reviewer-3", "lane": "m", "run": "cr-2"}),
            )
        };
        let resumed = event(
            types::WORKER_RESUMED,
            json!({"agent": "reviewer-3", "version": 2, "reason": "conflict", "resumed": false}),
        );
        let plain = event(types::CHECKS_FINISHED, json!({"version": 2, "run": "cr-3"}));
        let owed = owed_fixer(&[lane_checks(2), plain.clone()], 2).unwrap();
        assert_eq!(owed.run.map(|run| run.to_string()).as_deref(), Some("cr-2"));
        assert!(owed_fixer(&[lane_checks(2), resumed], 2).is_none());
        assert!(owed_fixer(&[plain], 2).is_none());
    }

    #[test]
    fn a_pass_that_finds_the_key_taken_leaves_a_request_the_holder_answers_before_it_frees_the_key()
    {
        let key = (ProposalId::from_number(4).unwrap(), 2);
        let mut keys = GiveKeys::new();
        assert!(take_key(&mut keys, key, true));
        assert_eq!(take_request(&mut keys, key), None);

        assert!(!take_key(&mut keys, key, true));
        assert!(!take_key(&mut keys, key, false));
        assert_eq!(
            take_request(&mut keys, key),
            Some(false),
            "a request for a give that is not only for ended reviewers wins"
        );
        assert_eq!(
            take_request(&mut keys, key),
            None,
            "a request is answered once"
        );

        assert!(!take_key(&mut keys, key, true));
        assert_eq!(release_or_take_request(&mut keys, key), Some(true));
        assert!(!take_key(&mut keys, key, true), "the key is still held");
        assert_eq!(release_or_take_request(&mut keys, key), Some(true));
        assert_eq!(release_or_take_request(&mut keys, key), None);
        assert!(keys.is_empty());
        assert!(take_key(&mut keys, key, false), "the key is free again");
        let other = (key.0, 3);
        assert!(take_key(&mut keys, other, false), "keys are by version");
    }
}
