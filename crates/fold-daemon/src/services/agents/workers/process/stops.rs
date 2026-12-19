use std::collections::BTreeSet;
use std::fmt::Write as _;
use std::sync::atomic::Ordering;

use fold_core::recovery::TurnStop;
use fold_core::{AgentName, FoldError, Role, WorkerState, codes};
use fold_store::agents;
use fold_store::{StoreError, messages};
use serde_json::json;

use super::message::owed_list;
use super::own_work::OwnWork;
use super::{Asker, HeldTurn, Input, Process, Supervisor, lock};
use crate::push::Receipt;
use crate::services::agents::AgentError;
use crate::services::agents::workers::{not_supervised, refuse_while_paused_on};

/// What a worker that a person continues after a spend limit is told first.
const CONTINUE_TURN: &str = "A person raised the spend limit and asked fold to continue your session. Go on with your work where your last turn stopped.";

/// The line that tells a worker that messages wait in its inbox.
pub(super) const MESSAGES_WAIT: &str = "Messages wait for you: read them with get_inbox.";

/// How many messages the first turn after a stop names by id; it counts the rest.
const STOPPED_MESSAGES_NAMED: usize = 20;

fn changed(agent: &AgentName) -> AgentError {
    FoldError::new(
        codes::WORKER_BUSY,
        format!("worker {agent} changed while fold continued it"),
    )
    .with_details([("agent", json!(agent.as_str()))])
    .with_hint("look at the worker in Agents, then continue it again")
    .into()
}

impl Supervisor {
    /// Puts the spend limit stop of `row` back, with the notices `held` for it and their receipts ahead of any that came since, when a person's continue ended the stop and then ran no turn: the person sees the stop again and can try again, and nothing that waited for it is lost.
    async fn keep_stop(&self, row: &agents::WorkerProcessRow, held: Vec<HeldTurn>) {
        let restored = self
            .inner
            .store
            .write(async |tx| {
                agents::restore_turn_stop(tx, row.id, &row.session_id, TurnStop::CostCap).await
            })
            .await;
        if let Err(error) = restored {
            tracing::warn!(agent = %row.agent, code = error.log_code(), "could not keep the stop of a worker that did not continue");
        }
        let mut stops = lock(&self.inner.stop_turns);
        let kept = stops.entry(row.agent.clone()).or_default();
        let since = std::mem::replace(kept, held);
        kept.extend(since);
    }

    /// The line that names the messages that reached `row`'s worker since its stop, other than those `waited` tells, for the first turn after the stop: a daemon restart loses the notices held for the stop, a held notice that carried a message marked it read, so `get_inbox` alone may not show it, and the notices held since may name only the newer messages. `None` when no such message came. `text` is the turn so far, so [`MESSAGES_WAIT`] comes once.
    pub(super) async fn stopped_messages(
        &self,
        row: &agents::WorkerProcessRow,
        waited: &[messages::OwedMessage],
        text: &str,
    ) -> Result<Option<String>, AgentError> {
        let Some(since) = row.last_error_at.filter(|_| row.stop.is_some()) else {
            return Ok(None);
        };
        let came: Vec<String> =
            messages::received_since(self.inner.store.read(), &row.agent, since)
                .await?
                .into_iter()
                .filter(|message| !waited.iter().any(|owed| owed.message == *message))
                .map(|message| message.to_string())
                .collect();
        if came.is_empty() {
            return Ok(None);
        }
        let mut line = String::new();
        if !text.contains(MESSAGES_WAIT) {
            line.push_str(MESSAGES_WAIT);
            line.push(' ');
        }
        let named = came.len().min(STOPPED_MESSAGES_NAMED);
        let _ = write!(
            line,
            "These came while your turn was stopped: {}",
            came[..named].join(", ")
        );
        if came.len() > named {
            let _ = write!(line, " and {} more", came.len() - named);
        }
        line.push_str(". Read one that get_inbox no longer shows with get_thread.");
        Ok(Some(line))
    }

    /// Keeps `text`, a notice for the process of `process`, with its `receipt` when the worker's newest turn stopped at a spend limit or a full context: the same turn would stop again, so the notice waits for a person's continue or restart, which gives it with its receipt, or for the next turn that ends well (see [`Supervisor::release_stop_turns`]). When the process ends first, the receipt ends untaken (see [`Supervisor::drop_stop_turns`]). Gives the notice back for any other row, and when the row cannot be read, so a read error never swallows a notice.
    pub(super) async fn holds_for_stop(
        &self,
        process: &Process,
        text: String,
        receipt: Option<Receipt>,
    ) -> Option<HeldTurn> {
        let stopped = async {
            let mut conn = self
                .inner
                .store
                .read()
                .acquire()
                .await
                .map_err(StoreError::from)?;
            let row = agents::find_worker_process(&mut conn, &process.agent).await?;
            Ok::<_, StoreError>(row.is_some_and(|row| row.id == process.id && row.stop.is_some()))
        }
        .await;
        match stopped {
            Ok(true) => {
                lock(&self.inner.stop_turns)
                    .entry(process.agent.clone())
                    .or_default()
                    .push((text, receipt));
                None
            }
            Ok(false) => Some((text, receipt)),
            Err(error) => {
                tracing::warn!(agent = %process.agent, code = error.log_code(), "could not read whether a worker's turn stopped");
                Some((text, receipt))
            }
        }
    }

    /// Gives the notices held for the stop of `agent` to its running process, after a turn of that process ended well and so ended the stop.
    pub(super) fn release_stop_turns(&self, process: &Process) {
        let held = lock(&self.inner.stop_turns)
            .remove(&process.agent)
            .unwrap_or_default();
        if held.is_empty() {
            return;
        }
        let input = lock(&self.inner.running)
            .get(&process.agent)
            .filter(|run| {
                run.generation == process.generation && !run.detached.load(Ordering::SeqCst)
            })
            .map(|run| run.input.clone());
        let Some(input) = input else {
            lock(&self.inner.stop_turns).insert(process.agent.clone(), held);
            return;
        };
        for (text, receipt) in held {
            let _ = input.send(Input::Notice(text, receipt));
        }
    }

    pub(in crate::services::agents::workers) fn held_for_stop(&self, agent: &AgentName) -> usize {
        lock(&self.inner.stop_turns).get(agent).map_or(0, Vec::len)
    }

    /// Ends the notices held for the stop of `agent`, whose process ended: their receipts end untaken, so their messages become owed again and the start of the stopped worker tells them, or, for a process the daemon's own stop let go of, keep their marks for the next start, which names the messages that came since the stop.
    pub(super) async fn drop_stop_turns(&self, agent: &AgentName, detached: bool) {
        let held = lock(&self.inner.stop_turns)
            .remove(agent)
            .unwrap_or_default();
        let receipts = held.into_iter().filter_map(|(_, receipt)| receipt);
        if detached {
            receipts.for_each(Receipt::forget);
        } else {
            self.drop_receipts(receipts).await;
        }
    }

    /// Takes the notices held for the stop of `agent`, with their receipts, for the turn that a person's continue or restart sends first.
    pub(super) fn take_stop_turns(&self, agent: &AgentName) -> Vec<HeldTurn> {
        lock(&self.inner.stop_turns)
            .remove(agent)
            .unwrap_or_default()
    }

    /// Continues the worker of `agent`, whose newest turn stopped at a spend limit, in its own session: the stop ends, one turn tells it that a person raised the limit and the messages that waited for it while it was stopped, and the notices fold held for it follow as a turn with their receipts. An idle process takes the turns; an idle row that a daemon start or a pause's resume kept without a process runs again in its session with them, a lead with the work that waits for it; a stopped or failed worker starts again with `--resume` for it, under the worker limits as a person's resume. When no turn runs, the stop and the held notices stay, so the person can try again. A worker without that stop is refused with `invalid_request` and the step its stop needs, and one whose turn runs with `worker_busy`.
    pub(in crate::services::agents::workers) async fn continue_capped(
        &self,
        agent: &AgentName,
    ) -> Result<(), AgentError> {
        let row = {
            let mut conn = self
                .inner
                .store
                .read()
                .acquire()
                .await
                .map_err(StoreError::from)?;
            agents::find_worker_process(&mut conn, agent)
                .await?
                .ok_or_else(|| not_supervised(agent))?
        };
        if row.stop != Some(TurnStop::CostCap) {
            let hint = match row.stop {
                Some(TurnStop::ContextExhausted) => {
                    "restart the worker in a new session: its context no longer fits the model"
                }
                _ => {
                    "only a worker that stopped at a spend limit continues; send it a message or restart it"
                }
            };
            return Err(FoldError::new(
                codes::INVALID_REQUEST,
                format!("worker {agent} did not stop at a spend limit"),
            )
            .with_details([("agent", json!(agent.as_str()))])
            .with_hint(hint)
            .into());
        }
        let running = row.state.is_running();
        // An idle row that a daemon start or a pause's resume kept without a process, because its turn stopped, has no process to take the turn. The lock keeps a wake of a lead from running it between this check and the relaunch.
        let resuming = if row.state == WorkerState::Idle && !self.is_running(agent) {
            Some(self.inner.resuming.lock().await)
        } else {
            None
        };
        let dormant = resuming.is_some() && !self.is_running(agent);
        let _resuming = resuming.filter(|_| dormant);
        if dormant {
            let mut conn = self
                .inner
                .store
                .read()
                .acquire()
                .await
                .map_err(StoreError::from)?;
            refuse_while_paused_on(&mut conn).await?;
        }
        let input = if running && !dormant {
            let input = lock(&self.inner.running)
                .get(agent)
                .filter(|run| !run.detached.load(Ordering::SeqCst))
                .map(|run| run.input.clone());
            match (row.state, input) {
                (WorkerState::Idle, Some(input)) => Some(input),
                _ => {
                    return Err(FoldError::new(
                        codes::WORKER_BUSY,
                        format!("worker {agent} is not idle"),
                    )
                    .with_details([("agent", json!(agent.as_str()))])
                    .with_hint("wait until its turn ends, then continue it again")
                    .into());
                }
            }
        } else {
            None
        };
        let waited = if running {
            Vec::new()
        } else {
            messages::owed_to_stopped(self.inner.store.read(), Some(agent)).await?
        };
        let cleared = self
            .inner
            .store
            .write(async |tx| {
                let still = agents::find_worker_process(tx.conn(), agent)
                    .await?
                    .is_some_and(|current| {
                        current.id == row.id
                            && current.session_id == row.session_id
                            && current.state == row.state
                            && current.stop == Some(TurnStop::CostCap)
                    });
                if still {
                    agents::clear_turn_stop(tx, row.id).await?;
                }
                Ok::<_, AgentError>(still)
            })
            .await?;
        if !cleared {
            return Err(changed(agent));
        }
        let held = self.take_stop_turns(agent);
        let mut text = CONTINUE_TURN.to_owned();
        if !waited.is_empty() {
            let _ = write!(
                text,
                "\n\n{}\n\nRead them with get_inbox and answer them.",
                owed_list(&waited)
            );
        }
        if dormant
            && matches!(row.role, Role::AreaLead | Role::ReviewLead)
            && let Some(work) = self.lead_owed_turn(&row, &BTreeSet::new()).await
        {
            let _ = write!(text, "\n\n{work}");
        }
        if let Some(line) = self.stopped_messages(&row, &waited, &text).await? {
            let _ = write!(text, "\n\n{line}");
        }
        // The held notices follow as a turn of their own with their receipts, so the model's answer to it marks their messages read.
        if dormant {
            let lead = self.is_dormant(agent);
            lock(&self.inner.dormant).remove(agent);
            let launched = self
                .relaunch(&row, Some(text), None, &OwnWork::default())
                .await;
            if launched.is_ok() && self.is_running(agent) {
                self.send_held(agent, held);
                return Ok(());
            }
            self.keep_stop(&row, held).await;
            if lead {
                lock(&self.inner.dormant).insert(agent.clone());
            }
            return Err(launched.err().unwrap_or_else(|| changed(agent)));
        }
        if let Some(input) = input {
            if input.send(Input::Turn(text)).is_ok() {
                self.send_held(agent, held);
                return Ok(());
            }
            self.keep_stop(&row, held).await;
            return Err(changed(agent));
        }
        let watch = match self
            .resume_as(agent, text, "continue_worker", Asker::Person)
            .await
        {
            Ok(watch) => watch,
            Err(error) => {
                self.keep_stop(&row, held).await;
                return Err(error);
            }
        };
        self.send_held(agent, held);
        for owed in &waited {
            self.record_told(agent, owed).await;
        }
        if let Some(watch) = watch {
            tokio::spawn(self.clone().restart_lost(agent.clone(), watch, None));
        }
        Ok(())
    }
}
