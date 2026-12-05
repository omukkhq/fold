use fold_core::events::types;
use fold_core::{EventActor, MessageId, TaskId, WorkerName};
use fold_store::agents::{self, MetPark};
use tokio::sync::broadcast::{self, error::RecvError, error::TryRecvError};

use super::{AgentError, AgentService, code_of};
use crate::services::events::{BusMessage, EventBuffer, EventBus};
use crate::services::messages::tell_actor_in_tx;

/// The most tasks one park waits for, as many as one task watch.
pub const MAX_PARK_TASKS: usize = 100;

/// How many waited tasks the default `wait_for` names before it counts the rest, so the text stays under [`super::WAIT_FOR_MAX`].
const NAMED_TASKS: usize = 5;

fn listed(tasks: &[TaskId]) -> String {
    tasks
        .iter()
        .map(ToString::to_string)
        .collect::<Vec<_>>()
        .join(", ")
}

/// The `wait_for` of a park that names its waits but no words: the tasks and the ask, such as `T-3, T-4 Done and the answer to m-50`. `None` for a park without waits.
pub(super) fn default_wait_for(tasks: &[TaskId], ask: Option<MessageId>) -> Option<String> {
    let tasks = match tasks.len() {
        0 => None,
        count if count <= NAMED_TASKS => Some(format!("{} Done", listed(tasks))),
        count => Some(format!(
            "{} and {} more tasks Done",
            listed(&tasks[..NAMED_TASKS]),
            count - NAMED_TASKS
        )),
    };
    let ask = ask.map(|ask| format!("the answer to {ask}"));
    match (tasks, ask) {
        (Some(tasks), Some(ask)) => Some(format!("{tasks} and {ask}")),
        (one, other) => one.or(other),
    }
}

fn are(tasks: &[TaskId], state: &str) -> String {
    let verb = if tasks.len() == 1 { "is" } else { "are" };
    format!("{} {verb} {state}", listed(tasks))
}

/// The message to the parker of a met park: `<cause>: resume <worker> with send_message.`
fn notice_text(park: &MetPark) -> String {
    let mut causes = Vec::new();
    if !park.done.is_empty() {
        causes.push(are(&park.done, "Done"));
    }
    if !park.archived.is_empty() {
        causes.push(are(&park.archived, "archived"));
    }
    if let Some(ask) = park.ask {
        causes.push(format!("{ask} is answered or closed"));
    }
    if park.done.is_empty() && park.archived.is_empty() && park.ask.is_none() {
        causes.push("every task it waited for is deleted".to_owned());
    }
    format!(
        "{}: resume {} with send_message.",
        causes.join(", and "),
        park.agent
    )
}

impl AgentService {
    /// Tells the parker of each park whose waits are all met (see [`agents::met_park_waits`]) with one message from fold, and deletes those waits in the same write, so each park is told once. The worker stays parked until the parker's go. Returns how many parkers it told.
    pub async fn tell_met_parks(&self) -> Result<usize, AgentError> {
        let now = self.clock.now();
        let mut buffer = EventBuffer::new();
        let told = self
            .store
            .write(async |tx| {
                let met = agents::met_park_waits(tx.conn()).await?;
                for park in &met {
                    let parker = EventActor::worker(&WorkerName::main(&park.by));
                    let task = park.done.first().or(park.archived.first()).copied();
                    tell_actor_in_tx(tx, &mut buffer, &parker, task, None, notice_text(park), now)
                        .await?;
                    agents::clear_park_waits(tx, park.id).await?;
                }
                Ok::<_, AgentError>(met.len())
            })
            .await?;
        self.bus.publish(buffer);
        Ok(told)
    }
}

/// Whether `event` can meet the waits of a park: a task that becomes Done, is archived or is deleted, an ask that a human answers or someone closes, or a park whose task is Done already.
fn can_meet_waits(event: &fold_core::Event) -> bool {
    [
        types::TASK_STATUS_CHANGED,
        types::TASK_COMPLETED,
        types::TASK_ARCHIVED,
        types::TASK_DELETED,
        types::MESSAGE_ASK_CLOSED,
        types::WORKER_PARKED,
    ]
    .contains(&event.event_type)
        || (event.event_type == types::MESSAGE_SENT && event.actor.as_str() != EventActor::FOLD)
}

/// Tells the parkers of met parks once at the open, for the waits a stopped daemon left, and after each commit that can meet a wait, and after the bus dropped events. It ends when the project closes.
pub async fn follow_park_waits(
    service: AgentService,
    bus: EventBus,
    mut events: broadcast::Receiver<BusMessage>,
) {
    let mut closing = bus.closing();
    let mut due = true;
    loop {
        if due {
            // Everything sent so far was committed before it was sent, so the pass below covers it.
            while !matches!(
                events.try_recv(),
                Err(TryRecvError::Empty | TryRecvError::Closed)
            ) {}
            if let Err(error) = service.tell_met_parks().await {
                tracing::warn!(
                    code = code_of(&error),
                    "the met park waits were not told; the next task or ask change tells them"
                );
            }
        }
        due = tokio::select! {
            biased;
            _ = closing.wait_for(|closed| *closed) => return,
            received = events.recv() => match received {
                Ok(BusMessage::Durable(event)) => can_meet_waits(&event),
                Ok(BusMessage::Live(_)) => false,
                Err(RecvError::Lagged(_)) => true,
                Err(RecvError::Closed) => return,
            },
        };
    }
}

#[cfg(test)]
mod tests {
    use fold_core::AgentName;

    use super::*;

    fn task(number: u32) -> TaskId {
        TaskId::from_number(number).unwrap()
    }

    fn met(done: &[u32], archived: &[u32], ask: Option<u32>) -> MetPark {
        MetPark {
            id: 1,
            agent: AgentName::parse("web-worker").unwrap(),
            by: AgentName::parse("web-lead").unwrap(),
            done: done.iter().map(|number| task(*number)).collect(),
            archived: archived.iter().map(|number| task(*number)).collect(),
            ask: ask.map(|number| MessageId::from_number(number).unwrap()),
        }
    }

    #[test]
    fn the_default_wait_for_names_the_tasks_and_the_ask_and_counts_the_rest() {
        assert_eq!(default_wait_for(&[], None), None);
        assert_eq!(
            default_wait_for(&[task(3), task(4)], None).as_deref(),
            Some("T-3, T-4 Done")
        );
        assert_eq!(
            default_wait_for(&[], MessageId::from_number(50)).as_deref(),
            Some("the answer to m-50")
        );
        let many: Vec<TaskId> = (1..=u32::try_from(MAX_PARK_TASKS).unwrap())
            .map(task)
            .collect();
        let text = default_wait_for(&many, MessageId::from_number(50)).unwrap();
        assert_eq!(
            text,
            "T-1, T-2, T-3, T-4, T-5 and 95 more tasks Done and the answer to m-50"
        );
        assert!(text.chars().count() <= super::super::WAIT_FOR_MAX);
    }

    #[test]
    fn the_notice_names_each_cause_and_the_worker() {
        assert_eq!(
            notice_text(&met(&[3], &[], None)),
            "T-3 is Done: resume web-worker with send_message."
        );
        assert_eq!(
            notice_text(&met(&[3, 4], &[7], Some(50))),
            "T-3, T-4 are Done, and T-7 is archived, and m-50 is answered or closed: resume web-worker with send_message."
        );
        assert_eq!(
            notice_text(&met(&[], &[], None)),
            "every task it waited for is deleted: resume web-worker with send_message."
        );
    }
}
