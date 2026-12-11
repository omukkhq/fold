use std::collections::HashMap;

use fold_core::policy::{SessionPeer, Starter};
use fold_core::roles::check_handoff;
use fold_core::{Actor, AgentName, FoldError, WorkerState, codes, policy};
use fold_store::agents::{self, HandoffRow};

use serde_json::json;

use crate::services::agents::{AgentError, AgentService, HandoffStored, SessionContext};

impl AgentService {
    /// Stores the acting agent's hand-off note for its current session. The interactive main agent, the user's own session, keeps the note for the next main session, which shows it at its start: fold neither refreshes nor restarts that session, and keeps a copy in `.fold/main-handoff.md`. A lead or the supervised main has its note read by the session fold starts again with a fresh context: at once when it is idle, else when its turn ends. The note is content and goes into no log, event or error.
    pub async fn write_handoff(
        &self,
        actor: &Actor,
        ctx: &SessionContext,
        body: &str,
    ) -> Result<HandoffStored, AgentError> {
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
        if starter == Starter::MainAgent && ctx.peer == SessionPeer::Unsupervised {
            self.store_main_handoff(ctx, body).await?;
            return Ok(HandoffStored::MainNote);
        }
        let supervisor = self.supervisor()?.clone();
        let agent = &agent.agent;
        let now = self.clock.now();
        let row = self
            .store
            .write(async |tx| {
                let row = agents::find_worker_process(tx.conn(), agent)
                    .await?
                    .ok_or_else(|| {
                        FoldError::new(
                            codes::WORKER_PROCESS_NOT_FOUND,
                            format!("fold runs no worker named {agent}, so it has no session to store the note for"),
                        )
                        .with_details([("agent", json!(agent.as_str()))])
                        .with_hint("call write_handoff from the session of the main agent or of a lead that fold started")
                    })?;
                agents::insert_handoff(tx, row.agent_id, &row.session_id, body, now).await?;
                Ok::<_, AgentError>(row)
            })
            .await?;
        if row.state == WorkerState::Idle {
            supervisor.refresh_soon(agent);
        }
        Ok(HandoffStored::Refresh)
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
