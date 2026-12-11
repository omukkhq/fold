use std::collections::HashMap;

use fold_core::roles::check_handoff;
use fold_core::{Actor, AgentName, FoldError, WorkerState, codes, policy};
use fold_store::agents::{self, HandoffRow};

use serde_json::json;

use crate::services::agents::{AgentError, AgentService};

/// The refusal of a note by an agent that fold runs no worker process for. The main agent in the user's own session is the agent that reaches it, so the hint names the note it can keep without a stored hand-off.
fn no_handoff_session(agent: &AgentName) -> AgentError {
    FoldError::new(
        codes::WORKER_PROCESS_NOT_FOUND,
        format!("fold runs no worker named {agent}, so it has no session to store the note for"),
    )
    .with_details([("agent", json!(agent.as_str()))])
    .with_hint("send yourself the note with send_message, then ask the user to run /clear")
    .into()
}

impl AgentService {
    /// Stores the acting lead's or supervised main's hand-off note for its current session. fold then starts it again with a fresh session that reads the note: at once when it is idle, else when its turn ends. The note is content and goes into no log, event or error. An agent without a worker process, such as the interactive main agent, passes the rules and is refused with `worker_process_not_found`, because the note is stored against the worker process's session; its hint names the message to itself that keeps the note.
    pub async fn write_handoff(&self, actor: &Actor, body: &str) -> Result<(), AgentError> {
        let supervisor = self.supervisor()?.clone();
        let starter = self.starter(actor).await?;
        policy::can_write_handoff(&starter).map_err(FoldError::from)?;
        let body = check_handoff(body)?;
        let Actor::Agent(agent) = actor else {
            return Err(FoldError::new(
                codes::HANDOFF_DENIED,
                "only an area lead, the review lead or the main agent writes a hand-off note",
            )
            .with_hint("ask the main agent or a lead to write it with write_handoff")
            .into());
        };
        let agent = &agent.agent;
        let now = self.clock.now();
        let row = self
            .store
            .write(async |tx| {
                let row = agents::find_worker_process(tx.conn(), agent)
                    .await?
                    .ok_or_else(|| no_handoff_session(agent))?;
                agents::insert_handoff(tx, row.agent_id, &row.session_id, body, now).await?;
                Ok::<_, AgentError>(row)
            })
            .await?;
        if row.state == WorkerState::Idle {
            supervisor.refresh_soon(agent);
        }
        Ok(())
    }

    /// The hand-off request that a returning `wait_for_events` of `agent` carries: `Some` for a supervised lead or review lead past its role's `handoff_at` whose session wrote no note yet. A service without worker processes asks nothing.
    pub async fn wait_handoff(
        &self,
        agent: &AgentName,
    ) -> Result<Option<&'static str>, AgentError> {
        match &self.workers {
            Some(supervisor) => supervisor.wait_handoff(agent).await,
            None => Ok(None),
        }
    }

    /// The newest hand-off note of every agent that wrote one, for `list_workers`.
    pub async fn latest_handoffs(&self) -> Result<HashMap<AgentName, HandoffRow>, AgentError> {
        Ok(agents::latest_handoffs(self.store.read())
            .await?
            .into_iter()
            .collect())
    }
}
