use fold_core::{
    Actor, AddressedAs, AgentName, FoldError, HumanName, MessageBody, MessageId, Recipient, Role,
    Sender, Target, WorkerName, WorkerState, codes, policy,
};
use fold_store::agents::{self, WorkerProcessRow};
use fold_store::{SqliteConnection, StoreError, messages};
use serde::Serialize;
use utoipa::ToSchema;

use super::{
    Draft, MessageError, MessageService, MessageView, message_not_found, message_view,
    write_with_receipt,
};
use crate::services::agents::{AgentError, Supervisor};
use crate::services::events::EventBuffer;

#[derive(Debug, Serialize, ToSchema)]
#[serde(rename_all = "snake_case")]
pub enum MainState {
    Unavailable,
    Saved,
    Running,
    Queued,
    Paused,
    Stopped,
    Failed,
}

/// The project's controller, not an assurance that any particular turn was answered.
#[derive(Debug, Serialize, ToSchema)]
pub struct MainStatus {
    pub state: MainState,
    #[schema(required = true)]
    pub agent: Option<String>,
    #[schema(required = true)]
    pub reason: Option<String>,
    /// Number of direct sends still without a reply to the sender from main.
    pub pending: u64,
}

impl From<AgentError> for MessageError {
    fn from(error: AgentError) -> Self {
        match error {
            AgentError::Fold(error) => Self::Fold(error),
            AgentError::Store(error) => Self::Store(error),
            AgentError::Event(error) => Self::Event(error),
        }
    }
}

fn unavailable(reason: &str) -> MessageError {
    FoldError::new(codes::MAIN_UNAVAILABLE, reason)
        .with_hint("use task feedback or contact the project owner about supervised main")
        .into()
}

/// Validate the same identity that a first launch would use, on the connection
/// which will store the receipt. Never promote an unrelated agent named main.
async fn controller(
    conn: &mut SqliteConnection,
    supervisor: &Supervisor,
    supervised: bool,
) -> Result<(AgentName, Option<WorkerProcessRow>), MessageError> {
    if !supervised {
        return Err(unavailable("This project uses a personal main session."));
    }
    if supervisor.has_interactive_main() {
        return Err(unavailable("Main is running in an interactive session."));
    }
    let (name, tagged) = Supervisor::main_agent_in(conn).await?;
    let process = agents::find_worker_process(conn, &name).await?;
    if process.as_ref().is_some_and(|row| row.role != Role::Main) {
        return Err(unavailable(
            "The main name belongs to a worker of another role.",
        ));
    }
    if let Some(agent) = agents::find_agent(&mut *conn, &name).await? {
        if !tagged || agents::main_worker(&mut *conn, agent.id).await?.is_none() {
            return Err(unavailable(
                "The project's main identity cannot receive messages.",
            ));
        }
        if process.is_none()
            && !agents::open_session_calls(&mut *conn, agent.id)
                .await?
                .is_empty()
        {
            return Err(unavailable("Main has a connected personal session."));
        }
    }
    Ok((name, process))
}

impl MessageService {
    pub(crate) async fn main_status(
        &self,
        supervisor: &Supervisor,
    ) -> Result<MainStatus, MessageError> {
        let supervised = supervisor.supervises_main().await?;
        let mut tx = self.store.read().begin().await.map_err(StoreError::from)?;
        let pending = messages::pending_main_count(&mut *tx).await?;
        let (agent, process) = match controller(&mut tx, supervisor, supervised).await {
            Ok(found) => found,
            Err(MessageError::Fold(error)) if error.code() == codes::MAIN_UNAVAILABLE => {
                return Ok(MainStatus {
                    state: MainState::Unavailable,
                    agent: None,
                    reason: Some(error.message().to_owned()),
                    pending,
                });
            }
            Err(error) => return Err(error),
        };
        let (state, reason) = if agents::pause_state(&mut *tx).await?.is_paused() {
            (MainState::Paused, None)
        } else if let Some(row) = process {
            if agents::worker_held(&mut *tx, row.id).await? {
                (MainState::Stopped, None)
            } else if let Some(wait) = row.wait {
                (MainState::Failed, Some(wait.reason.as_str().to_owned()))
            } else if row.state == WorkerState::Failed {
                (MainState::Failed, row.failed_reason)
            } else if let Some(id) = supervisor.failed_main_message(&agent)
                && messages::main_message_pending(&mut *tx, id).await?
            {
                (
                    MainState::Failed,
                    Some(format!(
                        "Main failed to answer {id}. Check the worker error in Agents and restart Main to retry the saved messages."
                    )),
                )
            } else if row.last_error.is_some() && row.state == WorkerState::Idle {
                // Raw provider output can contain private text. Keep it out of the conversation.
                (
                    MainState::Failed,
                    Some("The last turn failed. Check Main in Agents.".to_owned()),
                )
            } else if supervisor.is_running(&agent)
                && matches!(row.state, WorkerState::Idle | WorkerState::Working)
            {
                (
                    if pending == 0 {
                        MainState::Running
                    } else {
                        MainState::Queued
                    },
                    None,
                )
            } else {
                (MainState::Saved, None)
            }
        } else {
            (MainState::Saved, None)
        };
        tx.commit().await.map_err(StoreError::from)?;
        Ok(MainStatus {
            state,
            agent: Some(agent.to_string()),
            reason,
            pending,
        })
    }

    /// One writer arbitrates both identity creation and key reuse. The only
    /// wake is the committed message.sent event, never a request-side launch.
    pub(crate) async fn send_main(
        &self,
        supervisor: &Supervisor,
        name: &HumanName,
        submission_id: &str,
        body: MessageBody,
        reply_to: Option<MessageId>,
    ) -> Result<(MessageView, bool), MessageError> {
        if !(1..=128).contains(&submission_id.len())
            || !submission_id
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'.' | b'_' | b':' | b'-'))
        {
            return Err(FoldError::new(
                codes::INVALID_REQUEST,
                "submission_id must be 1–128 ASCII letters, digits or ._:-",
            )
            .into());
        }
        let actor = Actor::human(name.clone());
        policy::can_send_feedback(&actor).map_err(FoldError::from)?;
        let sender = Sender::of(&actor);
        let supervised = supervisor.supervises_main().await;
        let mut buffer = EventBuffer::new();
        let result = self.store.write(async |tx| {
            if let Some(receipt) = messages::main_receipt(tx.conn(), name, submission_id).await? {
                if receipt.body != body.as_str() || receipt.reply_to != reply_to {
                    return Err(FoldError::new(codes::MAIN_MESSAGE_CONFLICT, "this submission_id belongs to a different message")
                        .with_hint("retry the original send or use a new submission_id for a different message").into());
                }
                // The original send receipt predates delivery. Current read and
                // delivery marks belong to the thread view, not to this retry.
                let mut original = message_view(receipt);
                for recipient in &mut original.recipients {
                    recipient.acknowledged_at = None;
                    recipient.delivered_at = None;
                    recipient.pushed_at = None;
                }
                return Ok::<_, MessageError>((original, false));
            }
            let (agent, process) = controller(tx.conn(), supervisor, supervised?).await?;
            let parent = match reply_to {
                None => None,
                Some(id) => {
                    let head = messages::find(tx.conn(), id).await?.ok_or_else(|| message_not_found(id))?;
                    if !messages::main_thread(tx.conn(), head.thread).await? {
                        return Err(FoldError::new(codes::INVALID_REQUEST, "reply_to is not in a direct conversation with main")
                            .with_hint("reply to a message in Main, or use feedback for other threads").into());
                    }
                    Some(head)
                }
            };
            let now = self.clock.now();
            if process.is_none() {
                Supervisor::register_main_in(tx, &mut buffer, &agent, now).await?;
            }
            let draft = Draft {
                actor: &actor,
                sender: &sender,
                task: None,
                proposal: None,
                request: None,
                join: None,
                parent,
                body: &body,
                choices: None,
                questions: None,
                asks_human: false,
                no_reply: false,
                lines: None,
                answers: None,
                relay: None,
                recipients: vec![Recipient {
                    target: Target::Worker(WorkerName::main(&agent)),
                    addressed_as: AddressedAs::Agent,
                }],
                now,
            };
            let message = write_with_receipt(tx, &mut buffer, draft, Some((name, submission_id))).await?;
            #[cfg(feature = "failpoints")]
            fail::fail_point!("main_message_in_transaction", |_| Err(super::fired(
                "main_message_in_transaction"
            ).into()));
            Ok((message, true))
        }).await?;
        #[cfg(feature = "failpoints")]
        fail::fail_point!("main_message_after_commit", |_| Err(super::fired(
            "main_message_after_commit"
        )
        .into()));
        self.bus.publish(buffer);
        Ok(result)
    }
}
