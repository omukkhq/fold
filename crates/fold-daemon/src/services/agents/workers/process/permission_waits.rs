use std::time::Duration;

use fold_core::events::types;
use fold_core::roles::{PermissionBehavior, permission_wait_over};
use fold_core::{EventActor, NewEvent};
use fold_store::StoreError;
use fold_store::agents::{self, AnswerWrite, QuestionRow};
use serde_json::json;

use super::Supervisor;
use crate::services::agents::AgentError;
use crate::services::agents::needs_you::permission_command;
use crate::services::events::EventBuffer;
use crate::services::messages::tell_lead_in_tx;
use crate::services::projects::load_config;

/// The tool error of a call whose permission question nobody answered in time: it names the plain forms that need no person.
fn waited_out(minutes: u64) -> String {
    format!(
        "nobody answered this permission question within {minutes} min, so fold denied the call. Do not ask again for the same call: run one command in each Bash call, as `cd '<absolute path of your workspace>' && <one command>` with no other &&, ;, |, $( ) or redirect, and read or search files with Read or Grep instead of cat, head or grep"
    )
}

/// The message to the lead of a worker whose permission question fold denied.
fn lead_text(question: &QuestionRow, minutes: u64) -> String {
    let id = question
        .number
        .map_or_else(String::new, |number| format!(" ({number})"));
    format!(
        "@{agent} asked to use {tool}{id}: `{command}`. Nobody answered within {minutes} min, so fold denied it and told the worker to use one plain command, Read or Grep instead. Check that the worker can go on without it.",
        agent = question.agent,
        tool = question.tool,
        command = permission_command(&question.tool, &question.input),
    )
}

impl Supervisor {
    /// Denies each open `tool` question whose wait for a person, the project's `permission_wait_minutes`, ran out by [`permission_wait_over`], counted from the later of the question's time and the project's latest resume, so a pause never uses up a person's wait. Each deny is an answer by `fold` with `worker.permission_answered` (`timed_out` true) and a message to the worker's lead in one transaction; a person's answer that came first wins and fold writes nothing. After the commit the deny goes to the worker as any answer does. Nothing happens while the project's agents are paused. Returns how many questions fold denied.
    pub async fn deny_waited_questions(&self) -> Result<usize, AgentError> {
        let minutes = load_config(&self.inner.paths)
            .await?
            .permission_wait_minutes;
        let now = self.inner.clock.now();
        let Some(cutoff) = now.checked_sub(Duration::from_secs(minutes.saturating_mul(60))) else {
            return Ok(0);
        };
        let pause = agents::pause_state(self.inner.store.read()).await?;
        if pause.is_paused() {
            return Ok(0);
        }
        let due: Vec<QuestionRow> = agents::overdue_tool_questions(self.inner.store.read(), cutoff)
            .await?
            .into_iter()
            .filter(|question| {
                let start = pause.resumed_at.map_or(question.created_at, |resumed| {
                    resumed.max(question.created_at)
                });
                permission_wait_over(start, now, minutes)
            })
            .collect();
        let reason = waited_out(minutes);
        let mut denied = 0;
        for question in due {
            let mut buffer = EventBuffer::new();
            let answered = self
                .inner
                .store
                .write(async |tx| {
                    if agents::pause_state(tx.conn()).await?.is_paused() {
                        return Ok::<_, AgentError>(None);
                    }
                    // A worker that fold stopped since the read closed its questions.
                    let open = agents::question_by_id(tx.conn(), question.id)
                        .await?
                        .is_some_and(|row| row.is_open());
                    if !open {
                        return Ok(None);
                    }
                    let written = agents::insert_answer(
                        tx,
                        question.id,
                        PermissionBehavior::Deny,
                        &EventActor::fold(),
                        Some(&reason),
                        now,
                    )
                    .await?;
                    if written == AnswerWrite::AlreadyAnswered {
                        return Ok(None);
                    }
                    let number = question
                        .number
                        .ok_or(StoreError::Corrupt("worker_permission_questions.number"))?;
                    let event =
                        NewEvent::new(types::WORKER_PERMISSION_ANSWERED, EventActor::fold())?
                            .data(json!({
                                "question": number.to_string(),
                                "agent": question.agent.as_str(),
                                "tool": question.tool,
                                "behavior": PermissionBehavior::Deny.as_str(),
                                "timed_out": true,
                            }))?;
                    buffer.append(tx, &event, now).await?;
                    if let Some(worker) =
                        agents::find_worker_process(tx.conn(), &question.agent).await?
                    {
                        let task = worker.tasks.first().copied();
                        tell_lead_in_tx(
                            tx,
                            &mut buffer,
                            &worker,
                            task,
                            None,
                            lead_text(&question, minutes),
                            now,
                        )
                        .await?;
                    }
                    Ok(agents::question_by_id(tx.conn(), question.id).await?)
                })
                .await?;
            self.inner.bus.publish(buffer);
            if let Some(answered) = answered {
                denied += 1;
                if let Err(error) = self.deliver(&answered).await {
                    tracing::warn!(agent = %answered.agent, code = super::super::code_of(&error), "could not send fold's deny to a worker");
                }
            }
        }
        Ok(denied)
    }
}
