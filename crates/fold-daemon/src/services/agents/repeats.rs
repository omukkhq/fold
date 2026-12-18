use fold_core::events::types;
use fold_core::policy::{self, Escalation};
use fold_core::{Actor, EventActor, MessageBody, NewEvent, TaskId};
use fold_store::StoreError;
use serde_json::json;

use super::{AgentError, AgentService, SessionContext, starter_in};
use crate::services::events::EventBuffer;
use crate::services::messages::send_from_fold_in_tx;
use crate::services::workspaces::{stall_receivers_in, told_recipients};

/// A refused tool call that its session repeated: the tool, the refusal's code and the escalation the session's refusal streak gave.
#[derive(Debug, Clone, Copy)]
pub struct RepeatedCall<'a> {
    pub tool: &'a str,
    pub code: &'a str,
    pub escalation: Escalation,
}

impl AgentService {
    /// The escalation hint for the session's agent, which repeated a refused call: the hint of its standing from [`policy::repeat_escalation_hint`], or `None` for an actor fold never refuses for repeating. The first escalation of a call appends `worker.repeating` with the agent, tool, code and count, in its own write, and tells the agents [`stall_receivers_in`] names with a message from fold. fold refuses the call and tells; it never parks or stops the worker, and a message changes no task state.
    pub async fn repeated_call(
        &self,
        session: &SessionContext,
        call: RepeatedCall<'_>,
    ) -> Result<Option<&'static str>, AgentError> {
        let actor = self.actor(session).await?;
        let mut conn = self
            .store
            .read()
            .acquire()
            .await
            .map_err(StoreError::from)?;
        let starter = starter_in(&mut conn, &actor).await?;
        drop(conn);
        let Some(hint) = policy::repeat_escalation_hint(&starter) else {
            return Ok(None);
        };
        let agent = match &actor {
            Actor::Agent(agent) if call.escalation.tell => agent.agent.clone(),
            _ => return Ok(Some(hint)),
        };
        let RepeatedCall {
            tool,
            code,
            escalation,
        } = call;
        let now = self.clock.now();
        let mut buffer = EventBuffer::new();
        self.store
            .write(async |tx| {
                let receivers = stall_receivers_in(tx.conn(), &agent).await?;
                let event = NewEvent::new(types::WORKER_REPEATING, EventActor::fold())?.data(
                    json!({
                        "agent": agent.as_str(),
                        "tool": tool,
                        "code": code,
                        "count": escalation.count,
                    }),
                )?;
                buffer.append(tx, &event, now).await?;
                if receivers.is_empty() {
                    return Ok(());
                }
                let body = MessageBody::parse(format!(
                    "@{agent} sent the same {tool} call {} times in a row, and fold refused it each time with {code}. fold told @{agent} to stop repeating it. Help @{agent} with the cause, or tell a human.",
                    escalation.count
                ))?;
                send_from_fold_in_tx(
                    tx,
                    &mut buffer,
                    told_recipients(&receivers),
                    (None::<TaskId>, None),
                    &body,
                    now,
                )
                .await?;
                Ok::<_, AgentError>(())
            })
            .await?;
        self.bus.publish(buffer);
        Ok(Some(hint))
    }
}
