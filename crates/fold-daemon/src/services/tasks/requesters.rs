use fold_core::policy::RequesterStanding;
use fold_core::requests::{RequestState, Requester, deputy};
use fold_core::roles::{WorkerState, needs_restart};
use fold_core::{AgentName, RequestId, Sender, Timestamp};
use fold_store::agents::WorkerProcessRow;
use fold_store::tasks::requests::{self, RequestFilter, RequestRow};
use fold_store::{SqliteConnection, StoreError, WriteTx, agents, messages};

use crate::services::events::EventBuffer;
use crate::services::messages::{MessageError, tell_deputy_and_main_about_request_in_tx};

/// Who decides on a request's drafts beside its requester.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct RequesterFacts {
    /// The deputy of an agent requester that fold supervises, from its worker process (see [`deputy`]).
    pub deputy: Option<Requester>,
    pub standing: RequesterStanding,
}

/// The facts of `requester` as the stored worker process and sessions show them now. A human, and an agent that fold does not supervise, are [`RequesterStanding::Active`].
pub(crate) async fn requester_facts(
    conn: &mut SqliteConnection,
    requester: &Requester,
) -> Result<RequesterFacts, StoreError> {
    let Requester::Agent(agent) = requester else {
        return Ok(RequesterFacts {
            deputy: None,
            standing: RequesterStanding::Active,
        });
    };
    let Some(process) = agents::find_worker_process(&mut *conn, agent).await? else {
        return Ok(RequesterFacts {
            deputy: None,
            standing: RequesterStanding::Active,
        });
    };
    let (open_session, _) = agents::agent_activity(&mut *conn, process.agent_id).await?;
    Ok(RequesterFacts {
        deputy: deputy(process.role, &process.started_by),
        standing: process_standing(&process, open_session),
    })
}

/// A worker has ended when it has no process and no open session, and nothing brings it back by itself: a parked worker waits for its go, and one that failed for a cause outside it resumes at the next daemon start, so both still speak for their requests.
fn process_standing(process: &WorkerProcessRow, open_session: bool) -> RequesterStanding {
    let returns = process.state.is_running()
        || process.park.is_some()
        || (process.state == WorkerState::Failed
            && process.failed_reason.as_deref().is_some_and(needs_restart));
    if returns || open_session {
        RequesterStanding::Active
    } else {
        RequesterStanding::Ended
    }
}

/// The first words of fold's notice about version `version` of `request`'s draft. No column records that the notice went, so [`notify_ended_requester_draft_in_tx`] finds it by this prefix among fold's own messages in the request's thread: the notice text must keep starting with it.
fn notice_head(request: RequestId, version: u32) -> String {
    format!("{request} draft v{version} is ready")
}

fn notice_text(row: &RequestRow, version: u32, requester: &AgentName) -> String {
    let head = notice_head(row.id, version);
    let title = row
        .title
        .as_deref()
        .map(|title| format!(" ({title})"))
        .unwrap_or_default();
    format!(
        "{head}{title}, and its requester {requester} has stopped. Read it with get_request, then decide with approve_request_draft, request_draft_changes or close_request."
    )
}

/// Tells the deputy and the main agent once that the latest draft of `row` waits while its agent requester has ended, in the caller's write. It sends nothing unless the request is `draft_ready` and the requester has [ended](RequesterStanding::Ended), or when the request's thread already holds fold's notice for that version, so a requester that ends again, or a second trigger, sends no copy. Returns whether it sent.
pub(crate) async fn notify_ended_requester_draft_in_tx(
    tx: &mut WriteTx,
    buffer: &mut EventBuffer,
    row: &RequestRow,
    now: Timestamp,
) -> Result<bool, MessageError> {
    let (Requester::Agent(agent), RequestState::DraftReady, Some(version)) =
        (&row.requester, row.state, row.latest_version)
    else {
        return Ok(false);
    };
    let facts = requester_facts(tx.conn(), &row.requester).await?;
    if facts.standing != RequesterStanding::Ended {
        return Ok(false);
    }
    let head = notice_head(row.id, version);
    if let Some(thread) = messages::request_thread(tx.conn(), row.id).await? {
        let sent = messages::thread(tx.conn(), thread)
            .await?
            .iter()
            .any(|message| message.sender == Sender::Fold && message.body.starts_with(&head));
        if sent {
            return Ok(false);
        }
    }
    let deputy = match facts.deputy {
        Some(Requester::Agent(deputy)) => Some(deputy),
        Some(Requester::Human(_)) | None => None,
    };
    let text = notice_text(row, version, agent);
    let told =
        tell_deputy_and_main_about_request_in_tx(tx, buffer, deputy, row.id, text, now).await?;
    Ok(!told.is_empty())
}

/// [`notify_ended_requester_draft_in_tx`] for every `draft_ready` request of `agent`, in the write that ended its worker's process or its last session.
pub(crate) async fn notify_ended_requester_in_tx(
    tx: &mut WriteTx,
    buffer: &mut EventBuffer,
    agent: &AgentName,
    now: Timestamp,
) -> Result<(), MessageError> {
    let waiting = requests::list(
        tx.conn(),
        &RequestFilter {
            state: Some(RequestState::DraftReady),
            requester: Some(Requester::Agent(agent.clone())),
            ..RequestFilter::default()
        },
    )
    .await?;
    for row in &waiting {
        notify_ended_requester_draft_in_tx(tx, buffer, row, now).await?;
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use fold_core::roles::{CLAUDE_NOT_FOUND, FLD_MISSING, MCP_UNAVAILABLE, Role};

    fn process(state: WorkerState) -> WorkerProcessRow {
        WorkerProcessRow {
            id: 1,
            agent_id: 1,
            agent: AgentName::parse("reviewer-1").unwrap(),
            role: Role::Reviewer,
            area_id: None,
            area: None,
            model: None,
            requested_model: None,
            planned_runtime: fold_core::config::Runtime::Claude,
            planned_model: None,
            planned_destination: None,
            omp_registered_session: None,
            session_id: "s".to_owned(),
            pid: None,
            state,
            started_by: "review-lead".to_owned(),
            started_at: Timestamp::from_millis(1).unwrap(),
            stopped_at: None,
            idle_since: None,
            turns: 0,
            cost_micro_usd: 0,
            cache_read_tokens: 0,
            cache_write_tokens: 0,
            context_tokens: 0,
            exit_code: None,
            failed_reason: None,
            last_error: None,
            last_error_at: None,
            failed_turns: 0,
            fold_fingerprint: None,
            wait: None,
            stop: None,
            park: None,
            tasks: Vec::new(),
            proposals: Vec::new(),
            work_moved_on: false,
        }
    }

    #[test]
    fn a_stopped_or_failed_worker_without_a_session_has_ended() {
        for state in [WorkerState::Stopped, WorkerState::Failed] {
            assert_eq!(
                process_standing(&process(state), false),
                RequesterStanding::Ended,
                "{state:?}"
            );
        }
        let mut exited = process(WorkerState::Failed);
        exited.failed_reason = Some("exited".to_owned());
        assert_eq!(process_standing(&exited, false), RequesterStanding::Ended);
    }

    #[test]
    fn a_running_process_or_an_open_session_keeps_the_requester_active() {
        for state in [
            WorkerState::Starting,
            WorkerState::Working,
            WorkerState::Idle,
            WorkerState::Stopping,
        ] {
            assert_eq!(
                process_standing(&process(state), false),
                RequesterStanding::Active,
                "{state:?}"
            );
        }
        for state in [WorkerState::Stopped, WorkerState::Failed] {
            assert_eq!(
                process_standing(&process(state), true),
                RequesterStanding::Active,
                "{state:?}"
            );
        }
    }

    #[test]
    fn a_parked_worker_stays_active() {
        let mut parked = process(WorkerState::Stopped);
        parked.park = Some(agents::WorkerPark {
            by: AgentName::parse("review-lead").unwrap(),
            wait_for: "the design".to_owned(),
            at: Timestamp::from_millis(2).unwrap(),
            tasks: Vec::new(),
            ask: None,
        });
        assert_eq!(process_standing(&parked, false), RequesterStanding::Active);
    }

    #[test]
    fn a_worker_failed_for_an_outside_cause_stays_active() {
        for reason in [MCP_UNAVAILABLE, FLD_MISSING, CLAUDE_NOT_FOUND] {
            let mut failed = process(WorkerState::Failed);
            failed.failed_reason = Some(reason.to_owned());
            assert_eq!(
                process_standing(&failed, false),
                RequesterStanding::Active,
                "{reason}"
            );
        }
    }

    #[test]
    fn the_head_of_one_version_never_starts_the_head_of_another() {
        let request = RequestId::from_number(4).unwrap();
        assert_eq!(notice_head(request, 2), "RQ-4 draft v2 is ready");
        assert!(!notice_head(request, 12).starts_with(&notice_head(request, 1)));
    }
}
