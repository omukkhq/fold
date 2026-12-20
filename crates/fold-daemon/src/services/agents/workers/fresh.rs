use std::collections::HashMap;

use fold_core::policy;
use fold_core::{Actor, AgentName, FoldError};
use fold_store::StoreError;
use fold_store::agents::{self, PreviousSessionRow, WorkerProcessRow};

use super::{AgentError, AgentService};

impl AgentService {
    /// Starts the worker again in a new Claude Code session; `Supervisor::restart_fresh` names the steps. A named human asks for it, the main agent for a stalled worker or else on the user's word, and the lead that started the worker. `instructions` are added to the first turn of the new session and stored only while a queued restart waits.
    pub async fn restart_worker(
        &self,
        actor: &Actor,
        agent: &AgentName,
        instructions: Option<&str>,
    ) -> Result<WorkerProcessRow, AgentError> {
        let supervisor = self.supervisor()?.clone();
        let starter = self.starter(actor).await?;
        let started_it = match actor {
            Actor::Agent(acting) => {
                let mut conn = self
                    .store
                    .read()
                    .acquire()
                    .await
                    .map_err(StoreError::from)?;
                agents::find_worker_process(&mut conn, agent)
                    .await?
                    .and_then(|row| crate::push::starter_agent(&row.started_by))
                    .is_some_and(|starter| starter == acting.agent)
            }
            Actor::Human { .. } | Actor::System => false,
        };
        policy::can_restart_worker(&starter, started_it).map_err(FoldError::from)?;
        {
            let mut conn = self
                .store
                .read()
                .acquire()
                .await
                .map_err(StoreError::from)?;
            if let Some(row) = agents::find_worker_process(&mut conn, agent).await? {
                super::refuse_while_goal_holds(&mut conn, actor, &row).await?;
            }
        }
        supervisor
            .restart_fresh(agent, &actor.event_actor(), instructions, None)
            .await?;
        self.get_worker(agent).await
    }

    /// Continues a worker whose newest turn stopped at a spend limit in its own session, once a person has raised the limit; `Supervisor::continue_capped` names the steps. Only a named human asks for it, since only a person knows that the limit changed.
    pub async fn continue_worker(
        &self,
        actor: &Actor,
        agent: &AgentName,
    ) -> Result<WorkerProcessRow, AgentError> {
        let supervisor = self.supervisor()?.clone();
        let starter = self.starter(actor).await?;
        policy::can_continue_worker(&starter).map_err(FoldError::from)?;
        supervisor.continue_capped(agent).await?;
        self.get_worker(agent).await
    }

    /// The sessions each worker had before its current one, oldest first, by agent name.
    pub async fn previous_sessions(
        &self,
    ) -> Result<HashMap<AgentName, Vec<PreviousSessionRow>>, AgentError> {
        Ok(agents::previous_sessions(self.store.read()).await?)
    }

    /// The previous sessions of the given workers only, oldest first, by agent name.
    pub async fn previous_sessions_of(
        &self,
        workers: &[WorkerProcessRow],
    ) -> Result<HashMap<AgentName, Vec<PreviousSessionRow>>, AgentError> {
        let ids: Vec<i64> = workers.iter().map(|worker| worker.id).collect();
        Ok(agents::previous_sessions_of(self.store.read(), &ids).await?)
    }
}
