use std::collections::BTreeMap;
use std::fmt::Write as _;
use std::sync::atomic::Ordering;

use fold_core::{AgentName, EventActor, Role, Sender, WorkerState, codes};
use fold_store::agents::{self, WorkerProcessRow};
use fold_store::messages::{OwedAskNotice, OwedMessage};
use fold_store::reviews::{self, ProposalState};
use fold_store::{StoreError, messages};

use super::resume::SessionStart;
use super::stop::Park;
use super::{Input, Supervisor, lock};
use crate::services::agents::AgentError;
use crate::services::agents::workers::is_paused_refusal;
use crate::services::messages::asked_proposals;
use crate::services::reviews::held_open_batches;

impl Supervisor {
    /// Parks a reviewer whose turn ended while it waits for a person: every bound open proposal without a verdict has an open ask of its own to the humans, and it holds no open batch with a member, has no unread message and no user turn waiting in its stdin. It parks itself, so only a person's message, the answer in the ask's thread among them, fold's notice that an ask had no answer in time (see [`Supervisor::resume_owed_ask_notices`]) and, after that notice or after fold sent a person's message to it on to the review lead, the review lead's message (see [`Supervisor::review_lead_go`]) resume it in its own session; meanwhile it never stalls and fold sends its review lead no notice of the versions it leaves.
    pub(super) async fn park_if_asking(&self, agent: &AgentName) {
        match self.asking_park(agent).await {
            Ok(Some((park, id))) => {
                // The stop waits for the exit that this process's reader records, so it runs in a task of its own.
                let supervisor = self.clone();
                let agent = agent.clone();
                tokio::spawn(async move {
                    // A turn that came since the row was read, such as the answer itself, keeps the reviewer running.
                    let still = |current: &WorkerProcessRow| {
                        current.id == id
                            && may_park(current)
                            && !supervisor.has_open_turn(&current.agent)
                    };
                    if let Err(error) = supervisor.stop_and_park_when(&agent, &park, still).await {
                        tracing::warn!(%agent, code = crate::services::agents::code_of(&error), "could not park a reviewer that waits for a person");
                    }
                });
            }
            Ok(None) => {}
            Err(error) => {
                tracing::warn!(%agent, code = error.log_code(), "could not check whether a reviewer waits for a person");
            }
        }
    }

    /// The park of [`Supervisor::park_if_asking`] for `agent`, with the row id it read, when it waits for a person.
    async fn asking_park(&self, agent: &AgentName) -> Result<Option<(Park, i64)>, StoreError> {
        if self.has_open_turn(agent) {
            return Ok(None);
        }
        let read = self.inner.store.read();
        let mut conn = read.acquire().await.map_err(StoreError::from)?;
        let Some(row) = agents::find_worker_process(&mut conn, agent).await? else {
            return Ok(None);
        };
        drop(conn);
        if !may_park(&row) || messages::undelivered_count(read, agent).await? > 0 {
            return Ok(None);
        }
        let mut waiting = Vec::new();
        for proposal in &row.proposals {
            let open = reviews::get_proposal(read, *proposal)
                .await?
                .is_some_and(|found| {
                    found.state == ProposalState::Open && found.latest_verdict.is_none()
                });
            if open {
                waiting.push(*proposal);
            }
        }
        if waiting.is_empty() {
            return Ok(None);
        }
        let asked = asked_proposals(&self.inner.store, agent).await?;
        if !waiting.iter().all(|proposal| asked.contains(proposal)) {
            return Ok(None);
        }
        let mut conn = read.acquire().await.map_err(StoreError::from)?;
        let holds_batch = held_open_batches(&mut conn)
            .await?
            .iter()
            .any(|batch| batch.holder.belongs_to(agent));
        if holds_batch {
            return Ok(None);
        }
        let listed = waiting
            .iter()
            .map(ToString::to_string)
            .collect::<Vec<_>>()
            .join(", ");
        Ok(Some((
            Park {
                actor: EventActor::fold(),
                by: agent.clone(),
                wait_for: format!(
                    "a person's answer to its question about {listed} or, after fold's notice that 30 minutes passed with no answer, the review lead's answer"
                ),
                tasks: Vec::new(),
                ask: None,
            },
            row.id,
        )))
    }

    /// Whether the messages `owed` to the parked worker of `row` hold the review lead's go: the reviewer parked itself to wait for a person, one of the messages is from the project's review lead, and either fold's notice told the reviewer that one of its open asks had no answer in time, or fold sent a person's message to the parked reviewer on to the review lead because the reviewer could not start to answer it. That message was the go the reviewer waited for, so the review lead now holds it.
    pub(super) async fn review_lead_go(
        &self,
        row: &WorkerProcessRow,
        owed: &[OwedMessage],
    ) -> Result<bool, StoreError> {
        let self_parked = row.park.as_ref().is_some_and(|park| park.by == row.agent);
        if row.role != Role::Reviewer || !self_parked {
            return Ok(false);
        }
        let read = self.inner.store.read();
        let Some(lead) = agents::review_lead(read).await? else {
            return Ok(false);
        };
        let from_lead = owed
            .iter()
            .any(|owed| matches!(&owed.sender, Sender::Worker(worker) if worker.agent() == lead));
        if !from_lead {
            return Ok(false);
        }
        let mut conn = read.acquire().await.map_err(StoreError::from)?;
        if !messages::noticed_open_asks(&mut conn, &row.agent)
            .await?
            .is_empty()
        {
            return Ok(true);
        }
        let parked_at = row.park.as_ref().map_or(row.started_at, |park| park.at);
        messages::person_message_sent_on_to(&mut conn, &row.agent, &lead, parked_at).await
    }

    /// Resumes each reviewer that parked itself to wait for a person and has fold's notice of an unanswered ask that nothing told it yet (see [`messages::ask_notices_owed_to_parked`]), in its own session with a turn that names the notices. A resume that a pause or the worker limits refuse leaves the notices owed, and the resume of the pause or the next stopped worker serves them. A reviewer whose session is gone starts in a new one with the same turn.
    pub(super) async fn resume_owed_ask_notices(self) {
        #[cfg(feature = "failpoints")]
        fail::fail_point!("ask_notice_resume", |_| ());
        let owed = match messages::ask_notices_owed_to_parked(self.inner.store.read()).await {
            Ok(owed) => owed,
            Err(error) => {
                tracing::warn!(
                    code = error.log_code(),
                    "could not read the ask notices owed to parked reviewers"
                );
                return;
            }
        };
        let mut by_agent: BTreeMap<AgentName, Vec<OwedAskNotice>> = BTreeMap::new();
        for notice in owed {
            by_agent
                .entry(notice.agent.clone())
                .or_default()
                .push(notice);
        }
        for agent in by_agent.into_keys() {
            if let Err(error) = self.resume_for_notices(&agent).await {
                tracing::warn!(%agent, code = crate::services::agents::code_of(&error), "could not resume a reviewer for the notice of an unanswered ask");
            }
        }
    }

    async fn resume_for_notices(&self, agent: &AgentName) -> Result<(), AgentError> {
        if !self.start_ticket().await {
            return Ok(());
        }
        // The notices are read again under the lock, so a second event finds them told or the reviewer running.
        let resuming = self.inner.resuming.lock().await;
        let notices: Vec<OwedAskNotice> =
            messages::ask_notices_owed_to_parked(self.inner.store.read())
                .await?
                .into_iter()
                .filter(|notice| notice.agent == *agent)
                .collect();
        if notices.is_empty() {
            return Ok(());
        }
        let turn = notice_turn(&notices);
        let watch = match self
            .resume_as(agent, turn.clone(), "resume_worker", super::Asker::Fold)
            .await
        {
            Ok(watch) => watch,
            // The notices stay owed, and the resume of the pause or the next stopped worker serves them.
            Err(error) if is_paused_refusal(&error) => return Ok(()),
            Err(AgentError::Fold(error)) if error.code() == codes::WORKER_LIMIT_REACHED => {
                return Ok(());
            }
            Err(AgentError::Fold(error)) if error.code() == codes::WORKER_EXISTS => {
                let input = lock(&self.inner.running)
                    .get(agent)
                    .filter(|run| !run.detached.load(Ordering::SeqCst))
                    .map(|run| run.input.clone());
                if let Some(input) = input
                    && input.send(Input::Turn(turn)).is_ok()
                {
                    drop(resuming);
                    self.record_notices_told(agent, &notices).await;
                }
                return Ok(());
            }
            Err(error) => return Err(error),
        };
        drop(resuming);
        let outcome = match watch {
            Some(watch) => watch.outcome().await,
            None => SessionStart::Ended,
        };
        match outcome {
            SessionStart::Went => self.record_notices_told(agent, &notices).await,
            // A new session gets the same turn, so the notices are told there.
            SessionStart::Lost => {
                self.clone().start_lost(agent.clone(), Some(turn)).await;
                self.record_notices_told(agent, &notices).await;
            }
            // The start cleared the park, so the notices of a process that ended before it ran are owed no more: they wait unread in the reviewer's inbox for its next start.
            SessionStart::Ended => {}
        }
        Ok(())
    }

    async fn record_notices_told(&self, agent: &AgentName, notices: &[OwedAskNotice]) {
        for notice in notices {
            let owed = OwedMessage {
                agent: agent.clone(),
                message: notice.notice,
                thread: notice.notice,
                task: None,
                sender: Sender::Fold,
            };
            self.record_told(agent, &owed).await;
        }
    }

    /// Whether a user turn written to the agent's stdin has no result yet.
    fn has_open_turn(&self, agent: &AgentName) -> bool {
        lock(&self.inner.running)
            .get(agent)
            .is_some_and(|run| run.turns.is_open())
    }
}

/// The turn of a reviewer that fold resumed for its notices of unanswered asks.
fn notice_turn(notices: &[OwedAskNotice]) -> String {
    let mut text = String::from(
        "fold resumed you because an ask of yours to the humans had no human answer for 30 minutes:",
    );
    for notice in notices {
        let _ = write!(text, "\n- {} about your ask {}", notice.notice, notice.ask);
        if let Some(proposal) = notice.proposal {
            let _ = write!(text, " on {proposal}");
        }
    }
    text.push_str(
        "\n\nRead the notice with get_inbox. You may now ask the review lead with send_message. If you then end your turn to wait, the review lead's answer resumes you, and so does a person's answer.",
    );
    text
}

/// A reviewer that is idle, with no turn that waits for a cause outside it and no park yet.
fn may_park(row: &WorkerProcessRow) -> bool {
    row.role == Role::Reviewer
        && row.state == WorkerState::Idle
        && row.wait.is_none()
        && row.park.is_none()
}

#[cfg(test)]
mod tests {
    use super::*;
    use fold_core::{MessageId, ProposalId};

    #[test]
    fn the_notice_turn_names_each_notice_its_ask_and_proposal_and_the_review_lead() {
        let notice = |number, ask, proposal: Option<u32>| OwedAskNotice {
            agent: AgentName::parse("reviewer-7").unwrap(),
            notice: MessageId::from_number(number).unwrap(),
            ask: MessageId::from_number(ask).unwrap(),
            proposal: proposal.and_then(ProposalId::from_number),
        };
        let turn = notice_turn(&[notice(30, 12, Some(4)), notice(31, 14, None)]);
        assert!(
            turn.starts_with(
                "fold resumed you because an ask of yours to the humans had no human answer for 30 minutes:\n- m-30 about your ask m-12 on P-4\n- m-31 about your ask m-14\n\n"
            ),
            "{turn}"
        );
        assert!(
            turn.contains("ask the review lead with send_message"),
            "{turn}"
        );
    }
}
