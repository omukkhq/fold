use fold_core::{
    Actor, AddressedAs, AgentName, EventActor, HumanName, MessageBody, Recipient, RequestId, Role,
    Sender, Target, TaskId, Timestamp, WorkerName,
};
use fold_store::agents::WorkerProcessRow;
use fold_store::messages::{self, OwedMessage};
use fold_store::{StoreError, WriteTx, agents, tasks};

use super::{Draft, MessageError, write_message};
use crate::services::events::EventBuffer;

/// Sends `owed.message` on, because its recipient, the stopped worker of `worker`, cannot start to answer it: a task worker's message goes to the lead of the area of the message's task, else of the worker's area, a reviewer's to the review lead, and a lead's, or one that finds no lead, to the main agent. The lead gets a row of the message, the worker's row records the forward, and fold says so in the thread to the sender and the lead. When the sender is that lead, the message only goes back to it. With nobody to take it, the worker's row records that and fold tells the sender. Returns the lead's worker. The caller publishes the buffer after the commit.
pub(crate) async fn forward_in_tx(
    tx: &mut WriteTx,
    buffer: &mut EventBuffer,
    owed: &OwedMessage,
    worker: &WorkerProcessRow,
    now: Timestamp,
) -> Result<Option<WorkerName>, MessageError> {
    let (sender, sender_agent) = match &owed.sender {
        Sender::Human(name) => (
            Recipient {
                target: Target::Human(name.clone()),
                addressed_as: AddressedAs::Human,
            },
            None,
        ),
        Sender::Worker(sender) => (
            Recipient {
                target: Target::Worker(sender.clone()),
                addressed_as: AddressedAs::Worker,
            },
            Some(sender.agent()),
        ),
        Sender::Fold => return Ok(None),
    };
    let head = messages::find(tx.conn(), owed.message)
        .await?
        .ok_or(StoreError::Corrupt("messages.number"))?;
    let recipient = messages::get(tx.conn(), owed.message)
        .await?
        .and_then(|row| {
            row.recipients
                .into_iter()
                .find_map(|recipient| match recipient.target {
                    Target::Worker(worker) if worker.agent() == owed.agent => Some(worker),
                    _ => None,
                })
        })
        .unwrap_or_else(|| WorkerName::main(&owed.agent));
    let lead = lead_of(tx, owed.task, worker)
        .await?
        .filter(|lead| *lead != owed.agent)
        .map(|lead| WorkerName::main(&lead));
    let mut recipients = vec![sender];
    let text = match &lead {
        None => format!(
            "@{recipient} cannot start now to answer {}, and no lead can take it, so it stays unread.",
            owed.message
        ),
        Some(lead) if sender_agent.as_ref() == Some(&lead.agent()) => format!(
            "@{recipient} cannot start now to answer {}, so it stays unread. Answer it yourself or start the worker again.",
            owed.message
        ),
        Some(lead) => {
            let to_lead = Recipient {
                target: Target::Worker(lead.clone()),
                addressed_as: AddressedAs::Agent,
            };
            if !messages::is_recipient(tx.conn(), owed.message, lead).await? {
                messages::insert_recipient(tx, owed.message, &to_lead).await?;
            }
            recipients.push(to_lead);
            format!(
                "@{recipient} cannot start now, so fold sent {} on to @{lead}.",
                owed.message
            )
        }
    };
    messages::mark_forwarded(tx, owed.message, &owed.agent, lead.as_ref(), now).await?;
    let body = MessageBody::parse(text)?;
    write_message(
        tx,
        buffer,
        Draft {
            actor: &Actor::System,
            sender: &Sender::Fold,
            task: head.task,
            proposal: head.proposal,
            request: head.request,
            join: None,
            parent: Some(head),
            body: &body,
            choices: None,
            questions: None,
            asks_human: false,
            no_reply: false,
            lines: None,
            answers: None,
            relay: None,
            recipients,
            now,
        },
    )
    .await?;
    Ok(lead)
}

/// Tells the lead of the worker of `worker`, the one [`forward_in_tx`] sends its messages to, with `text` from fold about the work that waits because the worker cannot start, such as a lost session whose new one the worker limits refuse. `task` and `proposal` name the work. Returns the lead's agent; `None`, and nothing is sent, when no lead or main agent can take it. The caller publishes the buffer after the commit.
pub(crate) async fn tell_lead_in_tx(
    tx: &mut WriteTx,
    buffer: &mut EventBuffer,
    worker: &WorkerProcessRow,
    task: Option<TaskId>,
    proposal: Option<fold_core::ProposalId>,
    text: String,
    now: Timestamp,
) -> Result<Option<AgentName>, MessageError> {
    let Some(lead) = lead_of(tx, task, worker)
        .await?
        .filter(|lead| *lead != worker.agent)
    else {
        return Ok(None);
    };
    let body = MessageBody::parse(text)?;
    write_message(
        tx,
        buffer,
        Draft {
            actor: &Actor::System,
            sender: &Sender::Fold,
            task,
            proposal,
            request: None,
            join: None,
            parent: None,
            body: &body,
            choices: None,
            questions: None,
            lines: None,
            answers: None,
            relay: None,
            asks_human: false,
            no_reply: false,
            recipients: vec![Recipient {
                target: Target::Worker(WorkerName::main(&lead)),
                addressed_as: AddressedAs::Agent,
            }],
            now,
        },
    )
    .await?;
    Ok(Some(lead))
}

/// Tells the lead of the area that `task` belongs to, else the main agent, `text` from fold about `task`, such as that it is ready again. Returns the agent told; `None`, and nothing is sent, when neither exists. The caller publishes the buffer after the commit.
pub(crate) async fn tell_task_area_lead_in_tx(
    tx: &mut WriteTx,
    buffer: &mut EventBuffer,
    task: TaskId,
    text: String,
    now: Timestamp,
) -> Result<Option<AgentName>, MessageError> {
    let lead = match area_lead(tx, Some(task), None).await? {
        Some(lead) => Some(lead),
        None => main_agent(tx).await?,
    };
    let Some(lead) = lead else {
        return Ok(None);
    };
    let body = MessageBody::parse(text)?;
    let to = Recipient {
        target: Target::Worker(WorkerName::main(&lead)),
        addressed_as: AddressedAs::Agent,
    };
    super::send_from_fold_in_tx(tx, buffer, vec![to], (task, None), &body, now).await?;
    Ok(Some(lead))
}

/// Tells the agent that decides who reviews `proposal` with `text` from fold, such as about its conflict that waits for a reviewer or a cleared human review mark: the main agent for a task of the area main (`main_task`), whose reviews only it or a human decides, else the review lead, else the main agent. Returns the agent told; `None`, and nothing is sent, when none exists. The caller publishes the buffer after the commit.
pub(crate) async fn tell_review_decider_in_tx(
    tx: &mut WriteTx,
    buffer: &mut EventBuffer,
    task: TaskId,
    proposal: fold_core::ProposalId,
    text: String,
    main_task: bool,
    now: Timestamp,
) -> Result<Option<AgentName>, MessageError> {
    let lead = match agents::review_lead(tx.conn()).await? {
        Some(lead) if !main_task => Some(lead),
        _ => main_agent(tx).await?,
    };
    let Some(lead) = lead else {
        return Ok(None);
    };
    tell_agent_in_tx(tx, buffer, lead, task, proposal, text, now)
        .await
        .map(Some)
}

/// Tells the main agent `text` from fold about `proposal` of `task`, unless the main agent is `except`, such as the caller whose own answer says it already. Returns the agent told; `None`, and nothing is sent, when no agent holds the main tag or it is `except`. The caller publishes the buffer after the commit.
pub(crate) async fn tell_main_in_tx(
    tx: &mut WriteTx,
    buffer: &mut EventBuffer,
    except: Option<&AgentName>,
    task: TaskId,
    proposal: fold_core::ProposalId,
    text: String,
    now: Timestamp,
) -> Result<Option<AgentName>, MessageError> {
    let Some(main) = main_agent(tx).await?.filter(|main| Some(main) != except) else {
        return Ok(None);
    };
    tell_agent_in_tx(tx, buffer, main, task, proposal, text, now)
        .await
        .map(Some)
}

/// Tells the project's review lead and the main agent `text` from fold about `proposal` of `task` in one message, leaving out `except`, such as the caller whose own answer says it already. Returns the agents told, review lead first; empty, and nothing is sent, when neither exists or each is `except`. The caller publishes the buffer after the commit.
pub(crate) async fn tell_review_lead_and_main_in_tx(
    tx: &mut WriteTx,
    buffer: &mut EventBuffer,
    except: Option<&AgentName>,
    task: TaskId,
    proposal: fold_core::ProposalId,
    text: String,
    now: Timestamp,
) -> Result<Vec<AgentName>, MessageError> {
    let mut told = Vec::new();
    for agent in [agents::review_lead(tx.conn()).await?, main_agent(tx).await?]
        .into_iter()
        .flatten()
    {
        if Some(&agent) != except && !told.contains(&agent) {
            told.push(agent);
        }
    }
    if told.is_empty() {
        return Ok(told);
    }
    tell_agents_in_tx(tx, buffer, &told, task, proposal, text, now).await?;
    Ok(told)
}

/// Tells `deputy` and the main agent `text` from fold about `request` in one message, which joins the request's clarification thread. A deputy comes from a worker's stored starter, so one that is not a registered agent is left out. Returns the agents told, the deputy first; empty, and nothing is sent, when neither exists. The caller knows the request exists and publishes the buffer after the commit.
pub(crate) async fn tell_deputy_and_main_about_request_in_tx(
    tx: &mut WriteTx,
    buffer: &mut EventBuffer,
    deputy: Option<AgentName>,
    request: RequestId,
    text: String,
    now: Timestamp,
) -> Result<Vec<AgentName>, MessageError> {
    let agents = messages::directory(tx.conn(), Vec::new()).await?.agents;
    let mut told: Vec<AgentName> = deputy
        .filter(|deputy| agents.iter().any(|agent| agent.name == *deputy))
        .into_iter()
        .collect();
    if let Some(main) = main_agent(tx).await?
        && !told.contains(&main)
    {
        told.push(main);
    }
    if told.is_empty() {
        return Ok(told);
    }
    let body = MessageBody::parse(text)?;
    let join = messages::request_thread(tx.conn(), request).await?;
    write_message(
        tx,
        buffer,
        Draft {
            actor: &Actor::System,
            sender: &Sender::Fold,
            task: None,
            proposal: None,
            request: Some(request),
            join,
            parent: None,
            body: &body,
            choices: None,
            questions: None,
            lines: None,
            answers: None,
            relay: None,
            asks_human: false,
            no_reply: false,
            recipients: told
                .iter()
                .map(|agent| Recipient {
                    target: Target::Worker(WorkerName::main(agent)),
                    addressed_as: AddressedAs::Agent,
                })
                .collect(),
            now,
        },
    )
    .await?;
    Ok(told)
}

/// Sends `text` from fold to the main worker of `agent`, linked to `task` and `proposal`.
async fn tell_agent_in_tx(
    tx: &mut WriteTx,
    buffer: &mut EventBuffer,
    agent: AgentName,
    task: TaskId,
    proposal: fold_core::ProposalId,
    text: String,
    now: Timestamp,
) -> Result<AgentName, MessageError> {
    tell_agents_in_tx(
        tx,
        buffer,
        std::slice::from_ref(&agent),
        task,
        proposal,
        text,
        now,
    )
    .await?;
    Ok(agent)
}

/// Sends `text` from fold in one message to the main worker of each of `agents`, linked to `task` and `proposal`.
async fn tell_agents_in_tx(
    tx: &mut WriteTx,
    buffer: &mut EventBuffer,
    agents: &[AgentName],
    task: TaskId,
    proposal: fold_core::ProposalId,
    text: String,
    now: Timestamp,
) -> Result<(), MessageError> {
    let body = MessageBody::parse(text)?;
    write_message(
        tx,
        buffer,
        Draft {
            actor: &Actor::System,
            sender: &Sender::Fold,
            task: Some(task),
            proposal: Some(proposal),
            request: None,
            join: None,
            parent: None,
            body: &body,
            choices: None,
            questions: None,
            lines: None,
            answers: None,
            relay: None,
            asks_human: false,
            no_reply: false,
            recipients: agents
                .iter()
                .map(|agent| Recipient {
                    target: Target::Worker(WorkerName::main(agent)),
                    addressed_as: AddressedAs::Agent,
                })
                .collect(),
            now,
        },
    )
    .await?;
    Ok(())
}

/// Sends fold's `text` to `to`, the stored label of an agent's worker or a human; a label of fold itself, or one that names neither, gets nothing and returns false. The caller publishes the buffer after the commit.
pub(crate) async fn tell_actor_in_tx(
    tx: &mut WriteTx,
    buffer: &mut EventBuffer,
    to: &EventActor,
    task: Option<TaskId>,
    proposal: Option<fold_core::ProposalId>,
    text: String,
    now: Timestamp,
) -> Result<bool, MessageError> {
    let recipient = if let Some(name) = to.human_name() {
        let Ok(name) = HumanName::parse(name) else {
            return Ok(false);
        };
        Recipient {
            target: Target::Human(name),
            addressed_as: AddressedAs::Human,
        }
    } else {
        let Ok(worker) = WorkerName::parse(to.as_str()) else {
            return Ok(false);
        };
        Recipient {
            target: Target::Worker(worker),
            addressed_as: AddressedAs::Agent,
        }
    };
    let body = MessageBody::parse(text)?;
    write_message(
        tx,
        buffer,
        Draft {
            actor: &Actor::System,
            sender: &Sender::Fold,
            task,
            proposal,
            request: None,
            join: None,
            parent: None,
            body: &body,
            choices: None,
            questions: None,
            lines: None,
            answers: None,
            relay: None,
            asks_human: false,
            no_reply: false,
            recipients: vec![recipient],
            now,
        },
    )
    .await?;
    Ok(true)
}

/// The lead that takes a message to the stopped worker of `worker`; see [`forward_in_tx`].
async fn lead_of(
    tx: &mut WriteTx,
    task: Option<TaskId>,
    worker: &WorkerProcessRow,
) -> Result<Option<AgentName>, StoreError> {
    let lead = match worker.role {
        Role::TaskWorker => area_lead(tx, task, Some(worker)).await?,
        Role::Reviewer => agents::review_lead(tx.conn()).await?,
        Role::AreaLead | Role::ReviewLead | Role::Main => None,
    };
    match lead {
        Some(lead) => Ok(Some(lead)),
        None => main_agent(tx).await,
    }
}

/// The lead of the area that `task` belongs to by its labels, else of the `worker`'s own area; `None` for a task of the area Main and when no area names a lead.
async fn area_lead(
    tx: &mut WriteTx,
    task: Option<TaskId>,
    worker: Option<&WorkerProcessRow>,
) -> Result<Option<AgentName>, StoreError> {
    let labels = match task {
        Some(task) => tasks::labels_for_conn(tx.conn(), task).await?,
        None => Vec::new(),
    };
    if labels.iter().any(|label| label.name.is_main()) {
        return Ok(None);
    }
    let of_task = agents::list_areas(tx.conn())
        .await?
        .into_iter()
        .find(|row| labels.iter().any(|label| label.name == row.label))
        .and_then(|row| row.lead);
    if of_task.is_some() {
        return Ok(of_task);
    }
    match worker
        .and_then(|worker| worker.area.as_ref())
        .filter(|area| !area.is_main())
    {
        Some(area) => Ok(agents::find_area(tx.conn(), area)
            .await?
            .and_then(|row| row.lead)),
        None => Ok(None),
    }
}

/// The agent that holds the main tag.
async fn main_agent(tx: &mut WriteTx) -> Result<Option<AgentName>, StoreError> {
    Ok(messages::directory(tx.conn(), Vec::new())
        .await?
        .agents
        .into_iter()
        .find(|agent| agent.tags.iter().any(fold_core::Tag::is_main))
        .map(|agent| agent.name))
}
