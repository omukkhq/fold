use std::collections::BTreeSet;

use crate::agents::roles::{
    CLAUDE_NOT_FOUND, CLAUDE_PERMISSION_MODE, FLD_MISSING, MCP_UNAVAILABLE,
};
use crate::agents::{AgentName, AreaName};
use crate::events::{Event, types};
use crate::ids::{MessageId, ProposalId, RequestId, ReviewBatchId, TaskId};
use crate::reviews::plans::PlanCandidate;
use crate::tasks::requests::Requester;
use crate::tasks::status::TaskStatus;

/// The longest notice text, one line of ids and the next tool. A notice whose next tool is `get_inbox` carries the messages the agent has not seen yet in place of that call, up to [`crate::carry::MAX_CARRIED_LEN`]; see [`Notice::carrier_head`].
pub const MAX_NOTICE_LEN: usize = 200;

/// The longest notice of a new or escalated request, which also names its requester, its area and up to [`MAX_REQUEST_EXCERPT_CHARS`] characters of its body, so the lead can tell from the notice alone whether the request is its own.
pub const MAX_REQUEST_NOTICE_LEN: usize = 1024;

/// The most characters of a request's body that its notice repeats.
pub const MAX_REQUEST_EXCERPT_CHARS: usize = 200;

/// The next tool of a notice that the daemon sends with the unread messages in place of naming the tool.
pub const CARRIER_TOOL: &str = "get_inbox";

/// The facts about an event's task and proposal that decide who gets a notice. The daemon loads them from the read pool after the event commits.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct PushContext {
    /// Every agent that fold started as the review lead.
    pub review_leads: BTreeSet<AgentName>,
    /// The agent of the worker that authored the event's proposal.
    pub author: Option<AgentName>,
    /// The agent holding the unreleased review claim on the event's proposal.
    pub review_claim: Option<AgentName>,
    /// The agent holding the unreleased implementation claim on the event's task.
    pub implementation_claim: Option<AgentName>,
    /// The agents with a worker among the recipients of the event's message.
    pub recipients: BTreeSet<AgentName>,
    /// For an integrated proposal, the agent that reviewed it: the holder of the review claim the integration released, else the agent whose approval stands.
    pub reviewer: Option<AgentName>,
    /// The event's proposal is integrated or closed.
    pub retired: bool,
    /// The agent that decides on the event's request: the agent that created it, or its deputy once that agent's short-lived worker has stopped; `None` for a human.
    pub requester: Option<AgentName>,
    /// The agent of the worker drafting the event's request.
    pub drafter: Option<AgentName>,
    /// For a task that turned ready, the leads of the areas whose label it carries; for a new or escalated request, the lead of every area.
    pub area_leads: BTreeSet<AgentName>,
    /// For a new request in an area, the lead of that area; `None` while the area has no lead.
    pub request_area_lead: Option<AgentName>,
    /// For a task that turned ready, the areas whose label it carries, led or not; for `task.updated`, only the areas of the labels the edit added.
    pub areas: BTreeSet<AreaName>,
    /// Every agent tagged `main`.
    pub main_agents: BTreeSet<AgentName>,
    /// No agent can take the event's task now: it is a human task or on hold, or, for `task.hold_cleared` and `task.updated`, it is not an unclaimed Todo task.
    pub held_from_agents: bool,
    /// For `worker.failed` and `worker.model_unreachable`, the agent that started the worker; `None` for a human.
    pub starter: Option<AgentName>,
    /// The event's proposal belongs to a task of the area Main, which no review agent reviews.
    pub main_task: bool,
    /// For `worker.stopped` and `worker.failed` of a reviewer, the open proposals whose review claim it still holds, whose newest version has no verdict and for which fold owes it no resume; empty while the project is paused, because the resume of the pause runs the reviewer again. For `claim.released` of a review claim, the event's proposal when it is open and its newest version has no verdict.
    pub unreviewed: Vec<ProposalId>,
    /// For `worker.stopped` and `worker.failed` of a reviewer, the open review batches it holds that still have a member, which no reviewer sends now; empty while the project is paused, as `unreviewed` is.
    pub held_batches: Vec<ReviewBatchId>,
    /// For `proposal.opened`, `proposal.version_added`, `proposal.review_again_requested` and `claim.released`, the event's proposal waits in a review plan, whose own notices tell the review lead when to start its reviewer.
    pub planned: bool,
    /// For `proposal.opened`, and for `proposal.version_added` without a review claim, of a proposal that waits in no review plan: the related open proposals that can be reviewed with it and the related tasks that a plan for it can wait for, strongest link first; empty once the proposal has a verdict.
    pub plan_candidates: Vec<PlanCandidate>,
    /// For `message.sent` by a human, the open asks of agents to the humans that the message answers in their thread.
    pub answered_asks: Vec<MessageId>,
    /// For `review.submitted`, the event's task has the human review mark.
    pub human_review: bool,
    /// For `request.closed`, a draft of the request waited for its human requester.
    pub draft_waiting: bool,
    /// For `task.completed`, the event's task is a human task.
    pub human_task: bool,
}

/// One line for one agent's Claude Code session. `text` holds public ids and the next tool only.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Notice {
    pub agent: AgentName,
    pub text: String,
    pub next_tool: &'static str,
    /// Set by the rule that builds the notice, never read back from `text`: the notice reports something that needs no action from the agent. See [`needs_no_action`].
    pub needs_no_action: bool,
}

impl Notice {
    /// The notice's first sentence without `Call get_inbox.`, for a notice that carries the unread messages; `None` for any other notice.
    pub fn carrier_head(&self) -> Option<&str> {
        if self.next_tool != CARRIER_TOOL {
            return None;
        }
        self.text.strip_suffix(" Call get_inbox.")
    }
}

/// The event types a rule reads; the daemon loads no context for any other type.
pub fn is_pushed(event: &Event) -> bool {
    [
        types::PROPOSAL_OPENED,
        types::REVIEW_SUBMITTED,
        types::TASK_STATUS_CHANGED,
        types::TASK_UPDATED,
        types::MESSAGE_SENT,
        types::PROPOSAL_VERSION_ADDED,
        types::INTEGRATION_SUCCEEDED,
        types::REQUEST_CREATED,
        types::REQUEST_DRAFT_SUBMITTED,
        types::REQUEST_CHANGES_REQUESTED,
        types::REQUEST_APPROVED,
        types::TASK_REPORTED,
        types::TASK_SENT_BACK,
        types::PROJECT_PAUSED,
        types::PROJECT_RESUMED,
        types::TASK_HOLD_CLEARED,
        types::PROPOSAL_HUMAN_EDITED,
        types::PROPOSAL_REVIEW_AGAIN_REQUESTED,
        types::HUMAN_CHANGE_RECORDED,
        types::HUMAN_CHANGE_CONFLICTED,
        types::HUMAN_CHANGE_RESOLVED,
        types::HUMAN_CHANGE_WITHDRAWN,
        types::PROPOSAL_REVIEWER_FIXED,
        types::INTEGRATION_HELD,
        types::WORKER_STOPPED,
        types::WORKER_FAILED,
        types::WORKER_MODEL_UNREACHABLE,
        types::REVIEW_PLAN_CHANGED,
        types::REVIEW_PLAN_JOINED,
        types::REVIEW_PLAN_LEFT,
        types::REVIEW_PLAN_WAIT_ENDED,
        types::REVIEW_PLAN_ENDED,
        types::REVIEW_BATCH_WAITING,
        types::REVIEW_BATCH_WAIT_ENDED,
        types::REVIEW_BATCH_READY,
        types::FOLDER_AGENT_CHANGED,
        types::WORKER_STALLED,
        types::CLAIM_STALE,
        types::REQUEST_ESCALATED,
        types::REQUEST_CLOSED,
        types::MESSAGE_ASK_CLOSED,
        types::TASK_COMPLETED,
        types::CLAIM_RELEASED,
    ]
    .contains(&event.event_type)
}

/// The request a `request.*` event names in `data.request`.
pub fn request_of(event: &Event) -> Option<RequestId> {
    event
        .data
        .get("request")
        .and_then(serde_json::Value::as_str)?
        .parse()
        .ok()
}

/// The notices one committed event sends. An agent never hears about what its own workers did, and an event that misses an id its rule names sends nothing.
pub fn notice_for(event: &Event, ctx: &PushContext) -> Vec<Notice> {
    let rules = match human_change_rules(event, ctx)
        .or_else(|| agent_change_rules(event, ctx))
        .or_else(|| plan_rules(event, ctx))
        .or_else(|| review_rules(event, ctx))
    {
        Some(rules) => rules,
        None => rule(event, ctx).into_iter().collect(),
    };
    let settles =
        event.event_type == types::PROJECT_PAUSED || event.event_type == types::PROJECT_RESUMED;
    // The no_reply rule goes first: the first notice for an agent is the one it gets.
    let rules = no_reply_rule(event, ctx)
        .map(|rule| (rule, true))
        .into_iter()
        .chain(rules.into_iter().map(|rule| (rule, settles)))
        .chain(human_act_rule(event, ctx).map(|rule| (rule, true)));
    let own = event.actor.agent();
    let mut seen = BTreeSet::new();
    let mut notices = Vec::new();
    for ((agents, text, next_tool), needs_no_action) in rules {
        notices.extend(
            agents
                .into_iter()
                .filter(|agent| own != Some(agent.as_str()) && seen.insert(agent.clone()))
                .map(|agent| Notice {
                    agent,
                    text: format!("fold: {text}. Call {next_tool}."),
                    next_tool,
                    needs_no_action,
                }),
        );
    }
    notices
}

/// Whether a notice to a main agent needs no action, so it waits in the agent's digest: a human's act on an item that waited for the user outside the main agent's session, a message its sender marked `no_reply`, and a pause or resume of the agents. A notice that carries messages never does: the messages need an answer, and its post records them.
pub fn needs_no_action(event: &Event, notice: &Notice) -> bool {
    if notice.carrier_head().is_some() {
        return false;
    }
    let kind = event.event_type;
    kind == types::PROJECT_PAUSED || kind == types::PROJECT_RESUMED || notice.needs_no_action
}

/// A human who acts on an item that waits for them, outside the main agent's session, ends that item; the main agent hears of it so it stops telling the user that the item waits. A human's act in the main agent's session has the main agent as its actor and sends nothing, and so does a human's act on their own items: a reply that answers no agent's ask, the close of a request with no draft that waits, the review of a proposal without the human review mark and the completion of any task but a human task.
fn human_act_rule(
    event: &Event,
    ctx: &PushContext,
) -> Option<(Vec<AgentName>, String, &'static str)> {
    if !event.actor.is_human() || ctx.main_agents.is_empty() {
        return None;
    }
    let human = event.actor.as_str();
    let kind = event.event_type;
    let (act, tool) = if kind == types::MESSAGE_SENT {
        let message = event.data.get("message")?.as_str()?;
        let asks: Vec<String> = ctx.answered_asks.iter().map(ToString::to_string).collect();
        if asks.is_empty() {
            return None;
        }
        let spelled = listed(&asks, asks.len(), "ask", "asks", true);
        let text = act_text(human, &format!("answered {spelled} in {message}"));
        if format!("fold: {text}. Call get_thread.").len() <= MAX_NOTICE_LEN {
            return Some((
                ctx.main_agents.iter().cloned().collect(),
                text,
                "get_thread",
            ));
        }
        let counted = listed(&asks, asks.len(), "ask", "asks", false);
        (format!("answered {counted} in {message}"), "get_thread")
    } else if kind == types::MESSAGE_ASK_CLOSED {
        let ask = event.data.get("message")?.as_str()?;
        (format!("marked {ask} answered"), "get_thread")
    } else if kind == types::REQUEST_APPROVED {
        (
            format!("approved the draft of {}", request_of(event)?),
            "get_request",
        )
    } else if kind == types::REQUEST_CLOSED && ctx.draft_waiting {
        (
            format!("closed {} and its draft", request_of(event)?),
            "get_request",
        )
    } else if kind == types::REVIEW_SUBMITTED && ctx.human_review {
        let proposal = event.proposal?;
        let done = match verdict(event)? {
            "approve" => "approved",
            "request_changes" => "requested changes on",
            _ => "commented on",
        };
        let version = event
            .data
            .get("version")
            .and_then(serde_json::Value::as_u64)
            .map(|version| format!(" v{version}"))
            .unwrap_or_default();
        (format!("{done} {proposal}{version}"), "get_proposal")
    } else if kind == types::TASK_COMPLETED && ctx.human_task {
        (
            format!("marked the human task {} Done", event.task?),
            "get_task",
        )
    } else {
        return None;
    };
    Some((
        ctx.main_agents.iter().cloned().collect(),
        act_text(human, &act),
        tool,
    ))
}

fn act_text(human: &str, act: &str) -> String {
    format!("{human} {act} outside your session; it does not wait for the user now")
}

/// The longest file or task list a human-change notice spells out; a longer one is counted, so the notice stays within [`MAX_NOTICE_LEN`].
const MAX_LISTED_LEN: usize = 48;

/// A human change reaches the main agent, which tells the user about it in its own session: what was recorded as which revision, that it conflicts and main did not move, that an integration resolved the waiting change, or that the human took it back. The leads of the tasks whose open workspaces change the same files hear of a recorded change too, and the main agent's notice says they did. The daemon writes the files, the touched tasks and workspaces, and those leads into the event, so a notice tells what the record found.
fn human_change_rules(
    event: &Event,
    ctx: &PushContext,
) -> Option<Vec<(Vec<AgentName>, String, &'static str)>> {
    let kind = event.event_type;
    if ![
        types::HUMAN_CHANGE_RECORDED,
        types::HUMAN_CHANGE_CONFLICTED,
        types::HUMAN_CHANGE_RESOLVED,
        types::HUMAN_CHANGE_WITHDRAWN,
    ]
    .contains(&kind)
    {
        return None;
    }
    let main: Vec<AgentName> = ctx.main_agents.iter().cloned().collect();
    // A resolution is the act of the integration's actor, and a withdrawal that of the human who ran `fld record`, so their data names the human whose change it is.
    let human = match event.data.get("human").and_then(serde_json::Value::as_str) {
        Some(human)
            if kind == types::HUMAN_CHANGE_RESOLVED || kind == types::HUMAN_CHANGE_WITHDRAWN =>
        {
            human
        }
        _ => event.actor.as_str(),
    };
    let strings = |key: &str| -> Vec<String> {
        event
            .data
            .get(key)
            .and_then(serde_json::Value::as_array)
            .map(|items| {
                items
                    .iter()
                    .filter_map(|item| item.as_str().map(str::to_owned))
                    .collect()
            })
            .unwrap_or_default()
    };
    let count = |key: &str, listed: usize| {
        event
            .data
            .get(key)
            .and_then(serde_json::Value::as_u64)
            .and_then(|count| usize::try_from(count).ok())
            .unwrap_or(listed)
    };
    let files = strings("files");
    let file_count = count("file_count", files.len());
    let tasks = strings("tasks");
    let workspaces = strings("workspaces");
    // The lists are spelled out when the notice still fits; otherwise only counted.
    let fits =
        |text: &str, tool: &str| format!("fold: {text}. Call {tool}.").len() <= MAX_NOTICE_LEN;
    if kind == types::HUMAN_CHANGE_CONFLICTED {
        let paths = strings("conflicted");
        let conflicted = count("conflicted_count", paths.len());
        let compose = |spelled: bool| {
            let paths = listed(&paths, conflicted, "file", "files", spelled);
            let mut text =
                format!("{human}'s change conflicts with main in {paths}; main did not move");
            if let Some(tasks) = touched_text(&tasks, &workspaces, spelled) {
                text.push_str(&format!("; touches {tasks}"));
            }
            text.push_str("; explain it and prepare the merge");
            text
        };
        let tool = "open_main_workspace";
        let text = Some(compose(true))
            .filter(|text| fits(text, tool))
            .unwrap_or_else(|| compose(false));
        return Some(vec![(main, text, tool)]);
    }
    if kind == types::HUMAN_CHANGE_WITHDRAWN {
        // The folder holds none of the change any more, so a main workspace that holds its merge holds nothing to submit.
        let text = format!("{human} took back the waiting change; nothing is left to merge");
        let abandoned = event
            .data
            .get("workspace_abandoned")
            .and_then(serde_json::Value::as_bool)
            .unwrap_or(false);
        let rule = match event
            .data
            .get("workspace")
            .and_then(serde_json::Value::as_str)
        {
            // `fld reset` abandons the workspace itself in the same command.
            Some(workspace) if abandoned => (
                main,
                format!("{text}; fold abandoned {workspace}, which held its merge; tell the user"),
                "get_repository_state",
            ),
            Some(workspace) => (
                main,
                format!("{text}; abandon {workspace}, which holds its merge, and tell the user"),
                "abandon_workspace",
            ),
            None => (
                main,
                format!("{text}; tell the user"),
                "get_repository_state",
            ),
        };
        return Some(vec![rule]);
    }
    let revision = event.revision?;
    let leads: Vec<AgentName> = strings("leads")
        .iter()
        .filter_map(|lead| AgentName::parse(lead).ok())
        .filter(|lead| !ctx.main_agents.contains(lead))
        .collect();
    let lead_rule = || {
        let compose = |spelled: bool| {
            let listed_files = listed(&files, file_count, "file", "files", spelled);
            let touched = touched_text(&tasks, &workspaces, spelled).unwrap_or_default();
            format!(
                "{human} changed {listed_files} in main as {revision}, which {touched} also changes"
            )
        };
        let tool = "get_task";
        let text = Some(compose(true))
            .filter(|text| fits(text, tool))
            .unwrap_or_else(|| compose(false));
        (leads.clone(), text, tool)
    };
    if kind == types::HUMAN_CHANGE_RESOLVED {
        // An agent never hears of its own act, so the main agent hears of a resolution only when another integration brings the change onto main.
        let text = format!(
            "{human}'s waiting change is resolved: main holds it as {revision}; tell the user"
        );
        let mut rules = vec![(main, text, "compare_revisions")];
        if !tasks.is_empty() {
            rules.push(lead_rule());
        }
        return Some(rules);
    }
    let compose = |spelled: bool| {
        let listed_files = listed(&files, file_count, "file", "files", spelled);
        let mut text =
            format!("{human} recorded {revision} from the project folder: {listed_files}");
        match touched_text(&tasks, &workspaces, spelled) {
            Some(tasks) if leads.is_empty() => text.push_str(&format!("; touches {tasks}")),
            Some(tasks) => text.push_str(&format!("; touches {tasks}, whose leads were told")),
            None => text.push_str("; touches no open task"),
        }
        text.push_str("; tell the user");
        text
    };
    let tool = "compare_revisions";
    let text = Some(compose(true))
        .filter(|text| fits(text, tool))
        .unwrap_or_else(|| compose(false));
    let mut rules = vec![(main, text, tool)];
    if !tasks.is_empty() {
        rules.push(lead_rule());
    }
    Some(rules)
}

/// A change a supervised worker made in the project folder during one of its tool calls reaches the main agent, which tells the user, because no task or review covers it and only the user knows whether to keep it. The daemon writes the agents, the first paths and their count into the event.
fn agent_change_rules(
    event: &Event,
    ctx: &PushContext,
) -> Option<Vec<(Vec<AgentName>, String, &'static str)>> {
    if event.event_type != types::FOLDER_AGENT_CHANGED {
        return None;
    }
    let strings = |key: &str| -> Vec<String> {
        event
            .data
            .get(key)
            .and_then(serde_json::Value::as_array)
            .map(|items| {
                items
                    .iter()
                    .filter_map(|item| item.as_str().map(str::to_owned))
                    .collect()
            })
            .unwrap_or_default()
    };
    let agents = strings("agents");
    let paths = strings("paths");
    let count = event
        .data
        .get("path_count")
        .and_then(serde_json::Value::as_u64)
        .and_then(|count| usize::try_from(count).ok())
        .unwrap_or(paths.len());
    let tool = "settle_agent_changes";
    let compose = |spelled: bool| {
        let who = listed(&agents, agents.len(), "agent", "agents", spelled);
        let files = listed(&paths, count, "file", "files", spelled);
        format!(
            "the project folder changed while {who} worked: {files}; ask the user to record, restore or ignore it"
        )
    };
    let text = Some(compose(true))
        .filter(|text| format!("fold: {text}. Call {tool}.").len() <= MAX_NOTICE_LEN)
        .unwrap_or_else(|| compose(false));
    let main: Vec<AgentName> = ctx.main_agents.iter().cloned().collect();
    Some(vec![(main, text, tool)])
}

/// `T-4 (ws-7)`, one task per workspace in the order the daemon wrote them, or a count when `spelled` is false or the list is long; `None` when no open workspace is touched.
fn touched_text(tasks: &[String], workspaces: &[String], spelled: bool) -> Option<String> {
    if tasks.is_empty() {
        return None;
    }
    let pairs: Vec<String> = tasks
        .iter()
        .zip(workspaces.iter().map(Some).chain(std::iter::repeat(None)))
        .map(|(task, workspace)| match workspace {
            Some(workspace) => format!("{task} ({workspace})"),
            None => task.clone(),
        })
        .collect();
    Some(listed(&pairs, pairs.len(), "task", "tasks", spelled))
}

/// The items joined with commas, or `<count> <noun>` when `spelled` is false, when they are fewer than `count` or when they are too long to list.
fn listed(items: &[String], count: usize, one: &str, many: &str, spelled: bool) -> String {
    let joined = items.join(", ");
    if spelled && !items.is_empty() && items.len() == count && joined.len() <= MAX_LISTED_LEN {
        joined
    } else if count == 1 {
        format!("1 {one}")
    } else {
        format!("{count} {many}")
    }
}

fn rule(event: &Event, ctx: &PushContext) -> Option<(Vec<AgentName>, String, &'static str)> {
    let kind = event.event_type;
    // A submitted batch holds its approved members while a member's current version has only comments; the daemon writes the event once per member and version.
    if kind == types::REVIEW_BATCH_WAITING {
        let proposal = event.proposal?;
        let batch = event.data.get("batch")?.as_str()?;
        let version = event.data.get("version")?.as_u64()?;
        return Some((
            ctx.review_leads.iter().cloned().collect(),
            format!(
                "{batch} waits for a verdict on {proposal} v{version}: its reviewer must approve or request changes"
            ),
            "get_review_batch",
        ));
    }
    // An hour after the review, members without a final verdict leave the batch's turn; the daemon writes the event once per batch.
    if kind == types::REVIEW_BATCH_WAIT_ENDED {
        let batch = event.data.get("batch")?.as_str()?;
        let left: Vec<&str> = event
            .data
            .get("left")?
            .as_array()?
            .iter()
            .filter_map(serde_json::Value::as_str)
            .collect();
        if left.is_empty() {
            return None;
        }
        return Some((
            ctx.review_leads.iter().cloned().collect(),
            format!(
                "the wait of {batch} ended: its approved members integrate together, and {} left the batch to be reviewed alone",
                left.join(", ")
            ),
            "get_review_batch",
        ));
    }
    // In a project that does not integrate automatically, a batch that waited at its submission and became ready later needs someone to integrate it; the daemon writes the event once per batch.
    if kind == types::REVIEW_BATCH_READY {
        let batch = event.data.get("batch")?.as_str()?;
        let members: Vec<&str> = event
            .data
            .get("members")?
            .as_array()?
            .iter()
            .filter_map(serde_json::Value::as_str)
            .collect();
        let mut agents = ctx.review_leads.clone();
        if let Some(holder) = event
            .data
            .get("holder")
            .and_then(serde_json::Value::as_str)
            .and_then(|name| crate::agents::WorkerName::parse(name).ok())
        {
            agents.insert(holder.agent());
        }
        return Some((
            agents.into_iter().collect(),
            format!(
                "{batch} is ready: {} integrate together",
                members.join(", ")
            ),
            "integrate_review_batch",
        ));
    }
    if kind == types::PROPOSAL_HUMAN_EDITED {
        let proposal = event.proposal?;
        let version = event.data.get("version")?.as_u64()?;
        return Some((
            ctx.author.iter().cloned().collect(),
            format!(
                "a human edited {proposal} as version {version}; sync your workspace before you work in it"
            ),
            "sync_workspace",
        ));
    }
    if kind == types::PROPOSAL_REVIEWER_FIXED {
        let proposal = event.proposal?;
        let version = event.data.get("version")?.as_u64()?;
        return Some((
            ctx.author.iter().cloned().collect(),
            format!(
                "the reviewer fixed {proposal} as version {version}; sync your workspace before you work in it"
            ),
            "sync_workspace",
        ));
    }
    if kind == types::INTEGRATION_SUCCEEDED {
        let proposal = event.proposal?;
        let agents = ctx.author.iter().chain(&ctx.reviewer).cloned().collect();
        let with = event
            .data
            .get("batch")
            .and_then(serde_json::Value::as_str)
            .map(|batch| format!(" with batch {batch}"))
            .unwrap_or_default();
        let text = match event.revision {
            Some(revision) => format!("{proposal} integrated{with} as {revision}"),
            None => format!("{proposal} integrated{with}"),
        };
        return Some((agents, text, "get_inbox"));
    }
    if kind == types::REVIEW_SUBMITTED {
        let proposal = event.proposal?;
        return match verdict(event)? {
            "request_changes" => Some((
                ctx.author.iter().cloned().collect(),
                format!("{proposal} changes requested"),
                "get_review_comments",
            )),
            "approve" if event.actor.is_human() && !ctx.retired => Some((
                ctx.review_claim.iter().cloned().collect(),
                format!("{proposal} approved by a human"),
                "integrate_proposal",
            )),
            _ => None,
        };
    }
    if kind == types::TASK_STATUS_CHANGED {
        let task = event.task?;
        let to = event.data.get("to").and_then(serde_json::Value::as_str)?;
        if to != TaskStatus::Todo.as_str() {
            return None;
        }
        if ctx.held_from_agents {
            return None;
        }
        if let Some(holder) = &ctx.implementation_claim {
            return Some((
                vec![holder.clone()],
                format!("{task} is ready"),
                "create_workspace",
            ));
        }
        return Some(ready_route(task, ctx));
    }
    if kind == types::TASK_UPDATED {
        let task = event.task?;
        // Only a label that joins a ready task to an area is news; any other edit sends nothing.
        let added = event
            .data
            .get("labels_added")
            .and_then(serde_json::Value::as_array)
            .is_some_and(|labels| !labels.is_empty());
        if !added || ctx.held_from_agents || ctx.areas.is_empty() {
            return None;
        }
        return Some(ready_route(task, ctx));
    }
    if kind == types::TASK_HOLD_CLEARED {
        let task = event.task?;
        if ctx.held_from_agents {
            return None;
        }
        return Some(ready_route(task, ctx));
    }
    if kind == types::TASK_REPORTED {
        let task = event.task?;
        let checkers = if ctx.area_leads.is_empty() {
            &ctx.main_agents
        } else {
            &ctx.area_leads
        };
        return Some((
            checkers.iter().cloned().collect(),
            format!("{task} is reported finished and waits for your check"),
            "get_task",
        ));
    }
    if kind == types::TASK_SENT_BACK {
        let task = event.task?;
        return Some((
            ctx.implementation_claim.iter().cloned().collect(),
            format!("{task} was sent back"),
            "get_task",
        ));
    }
    if kind == types::INTEGRATION_HELD {
        let head = event
            .revision
            .map_or_else(|| "main".to_owned(), |revision| format!("main {revision}"));
        return Some((
            ctx.main_agents.iter().cloned().collect(),
            format!(
                "fold-checks.toml on {head} is not valid; fold holds the integrations of proposals until it is fixed on main"
            ),
            "open_main_workspace",
        ));
    }
    if kind == types::PROJECT_PAUSED {
        if event.actor.is_human() {
            return None;
        }
        return Some((
            ctx.main_agents.iter().cloned().collect(),
            "the agents are paused: every worker is stopped; start no work until a resume; pass include_stopped true to see the stopped workers"
                .to_owned(),
            "list_workers",
        ));
    }
    if kind == types::PROJECT_RESUMED {
        return Some((
            ctx.main_agents.iter().cloned().collect(),
            "the agents are resumed: the paused workers run again".to_owned(),
            "list_workers",
        ));
    }
    if kind == types::WORKER_FAILED {
        return unreachable_worker_rule(event, ctx).or_else(|| ended_reviewer_rule(event, ctx));
    }
    if kind == types::WORKER_STOPPED {
        return ended_reviewer_rule(event, ctx);
    }
    if kind == types::WORKER_MODEL_UNREACHABLE {
        return model_unreachable_rule(event, ctx);
    }
    if kind == types::WORKER_STALLED {
        return stall_rule(event);
    }
    if kind == types::CLAIM_STALE {
        return stale_claim_rule(event);
    }
    if let Some(rule) = request_rule(event, ctx) {
        return Some(rule);
    }
    if kind == types::MESSAGE_SENT {
        let message = event
            .data
            .get("message")
            .and_then(serde_json::Value::as_str)?
            .parse::<MessageId>()
            .ok()?;
        return Some((
            ctx.recipients.iter().cloned().collect(),
            format!("message {message} arrived"),
            "get_inbox",
        ));
    }
    None
}

/// A worker that failed because it cannot reach fold reaches the main agent and the agent that started it, so they tell the human what brings it back instead of waiting for the worker; the worker keeps its claims until then. Any other failure sends nothing: a new start fixes it.
fn unreachable_worker_rule(
    event: &Event,
    ctx: &PushContext,
) -> Option<(Vec<AgentName>, String, &'static str)> {
    let reason = event
        .data
        .get("reason")
        .and_then(serde_json::Value::as_str)?;
    let agent = event
        .data
        .get("agent")
        .and_then(serde_json::Value::as_str)?;
    let text = match reason {
        MCP_UNAVAILABLE => format!(
            "worker {agent} failed: its fold MCP server did not connect; ask the human to run `fld restart`, which resumes it"
        ),
        FLD_MISSING => format!(
            "worker {agent} failed: its fld is gone; ask the human to install fld and run `fld restart`, which resumes it, or call resume_worker once fld is back"
        ),
        CLAUDE_NOT_FOUND => format!(
            "worker {agent} failed: the daemon finds no claude; ask the human to install Claude Code or fix PATH, then run `fld restart`, which resumes it"
        ),
        CLAUDE_PERMISSION_MODE => format!(
            "worker {agent} failed: it ran outside auto mode; ask the human to fix auto mode and run `fld restart` outside Claude Code, which resumes it"
        ),
        _ => return None,
    };
    let agents = ctx
        .main_agents
        .iter()
        .chain(&ctx.starter)
        .filter(|starter| starter.as_str() != agent)
        .cloned()
        .collect();
    Some((agents, text, "list_workers"))
}

/// A reviewer that ended with versions that have no verdict, which fold does not resume it for, or with open batches that still have members, reaches the review lead: fold resumes a reviewer once for each version, the claim it keeps hides the versions from the review lead's notices, and nobody sends the review of its batches. `start_worker` takes over the claim of a reviewer that has ended, and takes each proposal it names out of the ended reviewer's batch.
fn ended_reviewer_rule(
    event: &Event,
    ctx: &PushContext,
) -> Option<(Vec<AgentName>, String, &'static str)> {
    if ctx.unreviewed.is_empty() && ctx.held_batches.is_empty() {
        return None;
    }
    let agent = event
        .data
        .get("agent")
        .and_then(serde_json::Value::as_str)?;
    let proposals: Vec<String> = ctx.unreviewed.iter().map(ToString::to_string).collect();
    let batches: Vec<String> = ctx.held_batches.iter().map(ToString::to_string).collect();
    let compose = |spelled: bool| {
        let unreviewed = format!(
            "with no verdict on {}",
            listed(
                &proposals,
                proposals.len(),
                "proposal",
                "proposals",
                spelled
            )
        );
        let list = listed(
            &batches,
            batches.len(),
            "open batch",
            "open batches",
            spelled,
        );
        let held = if list != batches.join(", ") {
            format!("holding {list}")
        } else if batches.len() == 1 {
            format!("holding the open batch {list}")
        } else {
            format!("holding open batches {list}")
        };
        match (proposals.is_empty(), batches.is_empty()) {
            (_, true) => {
                format!("{agent} ended {unreviewed}; a reviewer you start takes over its claim")
            }
            (true, false) => format!(
                "{agent} ended {held}; a reviewer you start with its members takes them over"
            ),
            (false, false) => format!(
                "{agent} ended {held} and {unreviewed}; a reviewer you start takes over its claims and members"
            ),
        }
    };
    // "fold: " and ". Call start_worker." frame the text.
    let budget = MAX_NOTICE_LEN - "fold: . Call start_worker.".len();
    let text = Some(compose(true))
        .filter(|text| text.len() <= budget)
        .unwrap_or_else(|| compose(false));
    let leads = ctx
        .review_leads
        .iter()
        .filter(|lead| lead.as_str() != agent)
        .cloned()
        .collect();
    Some((leads, text, "start_worker"))
}

/// A worker whose turns keep failing before any token reached the model reaches the main agent and the agent that started it, so they ask the human to fix what Claude Code needs instead of sending the worker more work. Its error is on its row, which `list_workers` shows; the notice holds only the hint.
fn model_unreachable_rule(
    event: &Event,
    ctx: &PushContext,
) -> Option<(Vec<AgentName>, String, &'static str)> {
    let agent = event
        .data
        .get("agent")
        .and_then(serde_json::Value::as_str)?;
    let text = format!(
        "worker {agent} cannot reach the model; ask the human to {}",
        crate::agents::turn_errors::MODEL_UNREACHABLE_HINT
    );
    let agents = ctx
        .main_agents
        .iter()
        .chain(&ctx.starter)
        .filter(|starter| starter.as_str() != agent)
        .cloned()
        .collect();
    Some((agents, text, "list_workers"))
}

/// A stall reaches the agents the daemon told in `data.told`, the worker's lead or else the main agents, with what fold saw and the next tool: `restart_worker` ends the worker's process and starts it again in a new session, which the lead that started the worker and the main agent may call; a message wakes an idle worker or resumes a failed one in its own session. Needs you shows the stall only when it lasts one more stall window after this notice.
fn stall_rule(event: &Event) -> Option<(Vec<AgentName>, String, &'static str)> {
    let data = &event.data;
    let agent = data.get("agent")?.as_str()?;
    let task = event.task?;
    let minutes = data
        .get("minutes")
        .and_then(serde_json::Value::as_u64)
        .unwrap_or(0);
    let told: Vec<AgentName> = data
        .get("told")?
        .as_array()?
        .iter()
        .filter_map(|name| AgentName::parse(name.as_str()?).ok())
        .collect();
    let restart = "restart_worker starts it again in a new session";
    let (text, next) = match data.get("reason")?.as_str()? {
        "silent" => (
            format!(
                "{agent} shows no activity on {task} for {minutes} min; {restart}, or send_message wakes it"
            ),
            "restart_worker",
        ),
        "long_call" => {
            let call = match data.get("call").and_then(serde_json::Value::as_str) {
                Some("command") => "a command",
                Some("subagent") => "a subagent",
                _ => "a tool call",
            };
            (
                format!("{call} of {agent} on {task} has run for {minutes} min; {restart}"),
                "restart_worker",
            )
        }
        "failed" => (
            format!(
                "{agent} failed on {task} without a report; {restart}, or send_message resumes it in its session"
            ),
            "restart_worker",
        ),
        _ => return None,
    };
    Some((told, text, next))
}

/// A claim that went stale goes to the agents fold names in `told`, the holder's lead or else the main agents, as a stall does: they get one stall window to wake, resume, restart or park the holder before a person hears of it.
fn stale_claim_rule(event: &Event) -> Option<(Vec<AgentName>, String, &'static str)> {
    let data = &event.data;
    let worker = data.get("worker")?.as_str()?;
    let task = event.task?;
    let told: Vec<AgentName> = data
        .get("told")?
        .as_array()?
        .iter()
        .filter_map(|name| AgentName::parse(name.as_str()?).ok())
        .collect();
    let claim = match event.proposal {
        Some(proposal)
            if data.get("kind").and_then(serde_json::Value::as_str) == Some("review") =>
        {
            format!("the review claim of {worker} on {proposal}")
        }
        _ => format!("the claim of {worker} on {task}"),
    };
    let text = format!(
        "{claim} went stale; send_message resumes it, restart_worker starts it anew, or stop_worker with wait_for parks it"
    );
    Some((told, text, "send_message"))
}

/// A ready task nobody claimed goes to whoever starts its builder. A task of Main goes to the main agent, which claims and builds it itself; the lead of any other area starts a task worker; while the area has no lead, the main agent starts one; a task in no area waits for the main agent to give it an area label. Both an approved request card and a dependent of an integrated task turn ready through `task.status_changed`, so this one rule routes them.
fn ready_route(task: TaskId, ctx: &PushContext) -> (Vec<AgentName>, String, &'static str) {
    let main = || ctx.main_agents.iter().cloned().collect();
    if ctx.areas.iter().any(AreaName::is_main) {
        return (
            main(),
            format!("{task} is ready in area main, for you to build"),
            "claim_task",
        );
    }
    if !ctx.area_leads.is_empty() {
        return (
            ctx.area_leads.iter().cloned().collect(),
            format!("{task} is ready in your area"),
            "start_worker",
        );
    }
    if let Some(area) = ctx.areas.first() {
        return (
            main(),
            format!("{task} is ready in area {area}, which has no lead"),
            "start_worker",
        );
    }
    (
        main(),
        format!("{task} is ready and has no area"),
        "update_task",
    )
}

/// A new request in an area asks only that area's lead to claim it, so the other agents do not wake for work that is not theirs. A request in no area, one whose area has no lead or whose lead made it, and an escalated one, which nobody claimed in time, ask the main agent and every area lead, so whoever finds it relevant drafts it. Each later step goes to whoever acts next: the requester's agent reads a draft, the drafter's agent revises it or starts the approved tasks. A human requester reads the web, so nothing is pushed to one.
fn request_rule(
    event: &Event,
    ctx: &PushContext,
) -> Option<(Vec<AgentName>, String, &'static str)> {
    let kind = event.event_type;
    if ![
        types::REQUEST_CREATED,
        types::REQUEST_ESCALATED,
        types::REQUEST_DRAFT_SUBMITTED,
        types::REQUEST_CHANGES_REQUESTED,
        types::REQUEST_APPROVED,
    ]
    .contains(&kind)
    {
        return None;
    }
    let request = request_of(event)?;
    let drafter = || ctx.drafter.iter().cloned().collect();
    if kind == types::REQUEST_CREATED || kind == types::REQUEST_ESCALATED {
        let area = event
            .data
            .get("area")
            .and_then(serde_json::Value::as_str)
            .and_then(|area| AreaName::parse(area).ok());
        let agents = match (&area, &ctx.request_area_lead) {
            (Some(_), Some(lead))
                if kind == types::REQUEST_CREATED && event.actor.agent() != Some(lead.as_str()) =>
            {
                vec![lead.clone()]
            }
            _ => ctx.main_agents.union(&ctx.area_leads).cloned().collect(),
        };
        let head = if kind == types::REQUEST_CREATED {
            format!("{request} created")
        } else {
            format!("{request} escalated (nobody claimed it in time)")
        };
        return Some((
            agents,
            request_text(head, event, area.as_ref()),
            "claim_request",
        ));
    }
    if kind == types::REQUEST_DRAFT_SUBMITTED {
        let role = event.data.get("role").and_then(serde_json::Value::as_str)?;
        if role != "drafter" {
            return None;
        }
        let text = match event
            .data
            .get("version")
            .and_then(serde_json::Value::as_u64)
        {
            Some(version) => format!("{request} draft v{version} ready"),
            None => format!("{request} draft ready"),
        };
        return Some((ctx.requester.iter().cloned().collect(), text, "get_request"));
    }
    if kind == types::REQUEST_CHANGES_REQUESTED {
        return Some((
            drafter(),
            format!("{request} changes requested"),
            "get_request",
        ));
    }
    let tasks: Vec<TaskId> = event
        .data
        .get("tasks")
        .and_then(serde_json::Value::as_array)
        .map(|tasks| {
            tasks
                .iter()
                .filter_map(|task| task.as_str()?.parse().ok())
                .collect()
        })
        .unwrap_or_default();
    Some((drafter(), approved_text(request, &tasks), "get_ready_tasks"))
}

/// The notice text of a new or escalated request: `head`, then the requester, the area and the body excerpt that the daemon wrote into the event, each only when present. The excerpt is one line without its closing full stops, which the notice adds, of at most [`MAX_REQUEST_EXCERPT_CHARS`] characters, cut shorter when the whole notice would pass [`MAX_REQUEST_NOTICE_LEN`].
fn request_text(head: String, event: &Event, area: Option<&AreaName>) -> String {
    let mut text = head;
    if let Some(requester) = event
        .data
        .get("requester")
        .and_then(serde_json::Value::as_str)
        .and_then(Requester::parse)
    {
        text.push_str(&format!(" by {}", requester.label()));
    }
    if let Some(area) = area {
        text.push_str(&format!(" in area {area}"));
    }
    let Some(excerpt) = event
        .data
        .get("excerpt")
        .and_then(serde_json::Value::as_str)
        .map(|excerpt| one_line(excerpt).trim_end_matches('.').to_owned())
        .filter(|excerpt| !excerpt.is_empty())
    else {
        return text;
    };
    // "fold: ", ": ", "…" and ". Call claim_request." around the text and the excerpt.
    let room =
        MAX_REQUEST_NOTICE_LEN.saturating_sub(text.len() + "fold: : …. Call claim_request.".len());
    text.push_str(": ");
    text.push_str(&clipped(&excerpt, room));
    text
}

/// `excerpt` cut to at most [`MAX_REQUEST_EXCERPT_CHARS`] characters and `room` bytes, with `…` after a cut.
fn clipped(excerpt: &str, room: usize) -> String {
    let mut clipped = String::new();
    for (taken, ch) in excerpt.chars().enumerate() {
        if taken == MAX_REQUEST_EXCERPT_CHARS || clipped.len() + ch.len_utf8() > room {
            clipped.push('…');
            break;
        }
        clipped.push(ch);
    }
    clipped
}

/// A message its sender marked `no_reply` reaches each main agent among its recipients as an item of its digest of notices that need no action, with its id, its sender and the first line of its body, which the daemon wrote into the event's copy as `excerpt`. The other recipients get the message's usual notice.
fn no_reply_rule(
    event: &Event,
    ctx: &PushContext,
) -> Option<(Vec<AgentName>, String, &'static str)> {
    if event.event_type != types::MESSAGE_SENT
        || event
            .data
            .get("no_reply")
            .and_then(serde_json::Value::as_bool)
            != Some(true)
    {
        return None;
    }
    let main: Vec<AgentName> = ctx
        .recipients
        .intersection(&ctx.main_agents)
        .cloned()
        .collect();
    if main.is_empty() {
        return None;
    }
    let message = event
        .data
        .get("message")
        .and_then(serde_json::Value::as_str)?
        .parse::<MessageId>()
        .ok()?;
    let mut text = format!("{message} from {} needs no reply", event.actor.as_str());
    let line = event
        .data
        .get("excerpt")
        .and_then(serde_json::Value::as_str)
        .and_then(|body| body.lines().map(one_line).find(|line| !line.is_empty()))
        .map(|line| line.trim_end_matches('.').to_owned())
        .filter(|line| !line.is_empty());
    if let Some(line) = line {
        // "fold: ", ": ", "…" and ". Call get_thread." around the text and the line.
        let room = MAX_NOTICE_LEN.saturating_sub(text.len() + "fold: : …. Call get_thread.".len());
        text.push_str(": ");
        text.push_str(&clipped(&line, room));
    }
    Some((main, text, "get_thread"))
}

/// `text` as one line that a session push can post: each run of control characters and spaces becomes one space, and a cross-session envelope tag loses its opening bracket.
fn one_line(text: &str) -> String {
    text.split(|ch: char| ch.is_control() || ch.is_whitespace())
        .filter(|word| !word.is_empty())
        .collect::<Vec<_>>()
        .join(" ")
        .replace("</cross-session-message", "‹/cross-session-message")
        .replace("<cross-session-message", "‹cross-session-message")
}

/// The longest task list an approval notice spells out; a longer draft is counted instead, so the notice stays within [`MAX_NOTICE_LEN`].
const MAX_LISTED_TASKS_LEN: usize = 120;

fn approved_text(request: RequestId, tasks: &[TaskId]) -> String {
    let listed = tasks
        .iter()
        .map(ToString::to_string)
        .collect::<Vec<_>>()
        .join(", ");
    if tasks.is_empty() {
        format!("{request} approved")
    } else if listed.len() <= MAX_LISTED_TASKS_LEN {
        format!("{request} approved as {listed}")
    } else {
        format!("{request} approved as {} tasks", tasks.len())
    }
}

/// A proposal that needs a review reaches the review lead, which gives the review to a reviewer with `start_worker`, and the holder of its review claim, which checks out the version to review. A new version, or one a human sent for review again, reaches the review lead only while nobody holds the claim and the proposal waits in no review plan: fold resumes a holder that has ended for that version, and the plan's start gives the proposal to a reviewer. A review lead that holds the claim cannot check the version out, so it is told to release the claim and give the review to a reviewer. A review claim released with no verdict on the current version of an open proposal that nobody claimed again and that waits in no plan reaches the review lead as an opened proposal does, unless the main agent released it. No review lead hears of a proposal of a task of Main or of its own proposal.
fn review_rules(
    event: &Event,
    ctx: &PushContext,
) -> Option<Vec<(Vec<AgentName>, String, &'static str)>> {
    let kind = event.event_type;
    let proposal = event.proposal?;
    let mut lead_text = None;
    let (text, leads_too) = if kind == types::PROPOSAL_OPENED {
        let text = match event.task {
            Some(task) => format!("{proposal} opened for {task}"),
            None => format!("{proposal} opened"),
        };
        if !ctx.planned && !ctx.plan_candidates.is_empty() {
            lead_text = Some(plan_notice(&text, proposal, &ctx.plan_candidates));
        }
        (text, !ctx.planned)
    } else if kind == types::PROPOSAL_VERSION_ADDED {
        let text = match event
            .data
            .get("version")
            .and_then(serde_json::Value::as_u64)
        {
            Some(version) => format!("{proposal} has version {version}"),
            None => format!("{proposal} has a new version"),
        };
        let leads_too = ctx.review_claim.is_none() && !ctx.planned;
        if leads_too && !ctx.plan_candidates.is_empty() {
            lead_text = Some(plan_notice(&text, proposal, &ctx.plan_candidates));
        }
        (text, leads_too)
    } else if kind == types::PROPOSAL_REVIEW_AGAIN_REQUESTED {
        let version = event.data.get("version")?.as_u64()?;
        let text = format!("a human sent {proposal} version {version} for review again");
        (text, ctx.review_claim.is_none() && !ctx.planned)
    } else if kind == types::CLAIM_RELEASED {
        let review = event.data.get("kind").and_then(serde_json::Value::as_str) == Some("review");
        let by_main = event
            .actor
            .agent()
            .is_some_and(|agent| ctx.main_agents.iter().any(|main| main.as_str() == agent));
        if !review
            || by_main
            || ctx.retired
            || ctx.review_claim.is_some()
            || ctx.planned
            || !ctx.unreviewed.contains(&proposal)
        {
            return None;
        }
        let text = match event.task {
            Some(task) => format!(
                "{proposal} for {task} has no reviewer: its review claim was released with no verdict"
            ),
            None => {
                format!("{proposal} has no reviewer: its review claim was released with no verdict")
            }
        };
        (text, true)
    } else {
        return None;
    };
    let leads = ctx
        .review_leads
        .iter()
        .filter(|_| leads_too && !ctx.main_task)
        .filter(|agent| ctx.author.as_ref() != Some(*agent))
        .cloned()
        .collect();
    let holder = ctx.review_claim.iter().cloned().collect();
    let held_by_lead = ctx
        .review_claim
        .as_ref()
        .is_some_and(|agent| ctx.review_leads.contains(agent));
    let held = if held_by_lead {
        (
            holder,
            format!(
                "{text}; release your review claim with release_review, then give it to a reviewer"
            ),
            "start_worker",
        )
    } else {
        (holder, text.clone(), "create_review_checkout")
    };
    let leads = match lead_text {
        Some((hint, tool)) => (leads, hint, tool),
        None => (leads, text, "start_worker"),
    };
    Some(vec![leads, held])
}

/// The review lead's notice of a new proposal, or of a new version that nobody reviewed or claimed yet, that related open proposals or tasks can be reviewed with: a proposal reviewed alone can integrate before its sibling opens, and one review of several proposals costs less than several reviews, so the notice names the call that groups them. The proposals and tasks are spelled out with their task or status when the line fits, else by id alone, else counted, with `get_proposal` naming them.
fn plan_notice(
    opened: &str,
    proposal: ProposalId,
    candidates: &[PlanCandidate],
) -> (String, &'static str) {
    let (call, tool) = crate::reviews::plans::plan_hint(proposal, candidates);
    let open: Vec<&PlanCandidate> = candidates
        .iter()
        .filter(|candidate| candidate.proposal.is_some())
        .collect();
    let awaited: Vec<&PlanCandidate> = candidates
        .iter()
        .filter(|candidate| candidate.proposal.is_none())
        .collect();
    let listed = |detailed: bool| {
        let mut parts = Vec::new();
        if !open.is_empty() {
            let ids: Vec<String> = open
                .iter()
                .filter_map(|candidate| {
                    let id = candidate.proposal?;
                    Some(if detailed {
                        format!("{id} ({})", candidate.task)
                    } else {
                        id.to_string()
                    })
                })
                .collect();
            let wait = if open.len() == 1 { "waits" } else { "wait" };
            parts.push(format!("{} {wait} for a review", ids.join(", ")));
        }
        if !awaited.is_empty() {
            let ids: Vec<String> = awaited
                .iter()
                .map(|candidate| {
                    if detailed {
                        format!("{} ({})", candidate.task, candidate.status)
                    } else {
                        candidate.task.to_string()
                    }
                })
                .collect();
            let proposals = if awaited.len() == 1 {
                "a proposal"
            } else {
                "proposals"
            };
            parts.push(format!("{} can still open {proposals}", ids.join(", ")));
        }
        parts.join(", and ")
    };
    for detailed in [true, false] {
        let text = format!("{opened}; related {}: {call}", listed(detailed));
        if format!("fold: {text}. Call {tool}.").len() <= MAX_NOTICE_LEN {
            return (text, tool);
        }
    }
    (
        format!(
            "{opened}; {} related proposals or tasks can be reviewed with it: get_proposal names them and the {tool} call that groups them",
            candidates.len()
        ),
        "get_proposal",
    )
}

/// A review plan reaches the review lead when it changes without the lead: an awaited task opened its proposal and joined, or stopped being eligible and left; the main agent took members out or closed it; the wait ended at the deadline; or the plan ended because no member is left. Once no task is awaited, the notice names the proposals to give one reviewer with the plan. The daemon writes the plan's open proposals and awaited tasks after the change into the event.
fn plan_rules(
    event: &Event,
    ctx: &PushContext,
) -> Option<Vec<(Vec<AgentName>, String, &'static str)>> {
    let kind = event.event_type;
    if ![
        types::REVIEW_PLAN_CHANGED,
        types::REVIEW_PLAN_JOINED,
        types::REVIEW_PLAN_LEFT,
        types::REVIEW_PLAN_WAIT_ENDED,
        types::REVIEW_PLAN_ENDED,
    ]
    .contains(&kind)
    {
        return None;
    }
    let leads: Vec<AgentName> = ctx.review_leads.iter().cloned().collect();
    let text = |key: &str| event.data.get(key).and_then(serde_json::Value::as_str);
    let strings = |key: &str| -> Vec<String> {
        event
            .data
            .get(key)
            .and_then(serde_json::Value::as_array)
            .map(|items| {
                items
                    .iter()
                    .filter_map(|item| item.as_str().map(str::to_owned))
                    .collect()
            })
            .unwrap_or_default()
    };
    let plan = text("plan")?;
    let proposals = strings("proposals");
    let awaited = strings("awaited");
    let start = |proposals: &[String]| match proposals {
        [one] => format!("start a reviewer for {one} with plan {plan}"),
        many => format!(
            "start one reviewer for {} with plan {plan}",
            many.join(", ")
        ),
    };
    let (body, tool) = if kind == types::REVIEW_PLAN_WAIT_ENDED {
        let left = strings("left");
        let left = if left.is_empty() {
            String::new()
        } else {
            format!("; {} left it", left.join(", "))
        };
        (
            format!("the wait of {plan} ended{left}; {}", start(&proposals)),
            "start_worker",
        )
    } else if kind == types::REVIEW_PLAN_ENDED {
        let body = if text("reason") == Some("closed") {
            format!("{plan} was closed: give its open proposals to reviewers")
        } else {
            format!("{plan} ended: no member is left to review")
        };
        (body, "list_proposals")
    } else if kind == types::REVIEW_PLAN_CHANGED {
        let removed = strings("removed");
        let closed = event
            .data
            .get("closed")
            .and_then(serde_json::Value::as_bool)
            .unwrap_or(false);
        if closed || removed.is_empty() {
            // A closed plan ends in the same write, and its own notice follows.
            return Some(Vec::new());
        }
        (
            format!(
                "{} left {plan}: give their open proposals to reviewers",
                removed.join(", ")
            ),
            "get_review_plan",
        )
    } else {
        let task = text("task")?;
        let change = if kind == types::REVIEW_PLAN_JOINED {
            format!("{} of {task} joined {plan}", text("proposal")?)
        } else {
            format!("{task} left {plan} ({})", text("reason")?)
        };
        if !awaited.is_empty() {
            (
                format!("{change}; it still waits for {}", awaited.join(", ")),
                "get_review_plan",
            )
        } else if !proposals.is_empty() {
            (
                format!("{change}; no task is awaited now, so {}", start(&proposals)),
                "start_worker",
            )
        } else {
            // The plan has no member left and ends in the same write; its own notice follows.
            return Some(Vec::new());
        }
    };
    Some(vec![(leads, body, tool)])
}

/// `review.submitted` names its verdict in `data.verdict`, with the values of `reviews.verdict`.
fn verdict(event: &Event) -> Option<&str> {
    event
        .data
        .get("verdict")
        .and_then(serde_json::Value::as_str)
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::*;
    use crate::events::EventActor;
    use crate::ids::{ProposalId, RevisionId};
    use crate::time::Timestamp;

    fn name(text: &str) -> AgentName {
        AgentName::parse(text).unwrap()
    }

    fn event(event_type: crate::events::EventType, actor: &str) -> Event {
        Event {
            seq: 7,
            event_type,
            actor: EventActor::parse(actor).unwrap(),
            task: Some(TaskId::from_number(12).unwrap()),
            proposal: Some(ProposalId::from_number(3).unwrap()),
            workspace: None,
            revision: None,
            data: json!({}),
            created_at: Timestamp::from_millis(0).unwrap(),
        }
    }

    fn with_data(event: Event, data: serde_json::Value) -> Event {
        Event { data, ..event }
    }

    fn ctx() -> PushContext {
        PushContext {
            review_leads: [name("lead"), name("review"), name("frontend")]
                .into_iter()
                .collect(),
            author: Some(name("frontend")),
            review_claim: Some(name("review")),
            implementation_claim: Some(name("backend")),
            recipients: [name("backend"), name("docs")].into_iter().collect(),
            reviewer: Some(name("review")),
            retired: false,
            requester: Some(name("frontend")),
            drafter: Some(name("backend")),
            area_leads: BTreeSet::new(),
            request_area_lead: None,
            areas: BTreeSet::new(),
            main_agents: BTreeSet::new(),
            held_from_agents: false,
            starter: None,
            main_task: false,
            unreviewed: Vec::new(),
            held_batches: Vec::new(),
            planned: false,
            plan_candidates: Vec::new(),
            answered_asks: Vec::new(),
            human_review: false,
            draft_waiting: false,
            human_task: false,
        }
    }

    fn sent(notices: &[Notice]) -> Vec<(String, String, &'static str)> {
        notices
            .iter()
            .map(|notice| {
                (
                    notice.agent.to_string(),
                    notice.text.clone(),
                    notice.next_tool,
                )
            })
            .collect()
    }

    fn row(agent: &str, text: &str, tool: &'static str) -> (String, String, &'static str) {
        (agent.to_owned(), text.to_owned(), tool)
    }

    #[test]
    fn an_opened_proposal_reaches_every_review_lead_but_the_authors_agent() {
        let notices = notice_for(&event(types::PROPOSAL_OPENED, "frontend/ui"), &ctx());
        assert_eq!(
            sent(&notices),
            vec![
                row(
                    "lead",
                    "fold: P-3 opened for T-12. Call start_worker.",
                    "start_worker"
                ),
                row(
                    "review",
                    "fold: P-3 opened for T-12. Call start_worker.",
                    "start_worker"
                ),
            ]
        );
    }

    #[test]
    fn an_opened_proposal_with_related_tasks_to_come_names_the_plan_that_waits_for_them() {
        use crate::reviews::plans::Relation;
        let awaited = |number, status| PlanCandidate {
            task: TaskId::from_number(number).unwrap(),
            relation: Relation::SameRequest,
            status,
            proposal: None,
        };
        let related = |candidates: Vec<PlanCandidate>| PushContext {
            review_claim: None,
            plan_candidates: candidates,
            ..ctx()
        };
        let opened = event(types::PROPOSAL_OPENED, "frontend/ui");
        let two = related(vec![
            awaited(13, TaskStatus::InProgress),
            awaited(14, TaskStatus::Todo),
        ]);
        let text = "fold: P-3 opened for T-12; related T-13 (in_progress), T-14 (todo) can still open proposals: create_review_plan(proposals[P-3], tasks[T-13, T-14]) waits for them. Call create_review_plan.";
        assert_eq!(
            sent(&notice_for(&opened, &two)),
            vec![
                row("lead", text, "create_review_plan"),
                row("review", text, "create_review_plan"),
            ]
        );
        let one = related(vec![awaited(13, TaskStatus::Todo)]);
        assert_eq!(
            notice_for(&opened, &one)[0].text,
            "fold: P-3 opened for T-12; related T-13 (todo) can still open a proposal: create_review_plan(proposals[P-3], tasks[T-13]) waits for it. Call create_review_plan."
        );
        // Four tasks with their status make the line too long, so they go by id alone.
        let four = related(
            (13..17)
                .map(|number| awaited(number, TaskStatus::InProgress))
                .collect(),
        );
        assert_eq!(
            notice_for(&opened, &four)[0].text,
            "fold: P-3 opened for T-12; related T-13, T-14, T-15, T-16 can still open proposals: create_review_plan(proposals[P-3], tasks[T-13, T-14, T-15, T-16]) waits for them. Call create_review_plan."
        );
        let long = related(
            (10_013..10_017)
                .map(|number| awaited(number, TaskStatus::Todo))
                .collect(),
        );
        assert_eq!(
            notice_for(&opened, &long)[0].text,
            "fold: P-3 opened for T-12; 4 related proposals or tasks can be reviewed with it: get_proposal names them and the create_review_plan call that groups them. Call get_proposal."
        );
        for ctx in [&two, &one, &four, &long] {
            let notices = notice_for(&opened, ctx);
            assert!(
                notices
                    .iter()
                    .all(|notice| notice.text.len() <= MAX_NOTICE_LEN)
            );
        }
        // A proposal that already waits in a plan never names a plan to make.
        let planned = PushContext {
            planned: true,
            ..two.clone()
        };
        assert!(notice_for(&opened, &planned).is_empty());
        // A new version that nobody reviewed or claimed yet can still wait in a plan.
        let version = with_data(
            event(types::PROPOSAL_VERSION_ADDED, "frontend/ui"),
            json!({"version": 2}),
        );
        assert_eq!(
            notice_for(&version, &one)[0].text,
            "fold: P-3 has version 2; related T-13 (todo) can still open a proposal: create_review_plan(proposals[P-3], tasks[T-13]) waits for it. Call create_review_plan."
        );
        let claimed = PushContext {
            review_claim: Some(name("review")),
            ..one.clone()
        };
        assert!(
            notice_for(&version, &claimed)
                .iter()
                .all(|notice| notice.next_tool != "create_review_plan")
        );
    }

    #[test]
    fn related_open_proposals_go_into_the_plan_or_to_one_reviewer() {
        use crate::reviews::plans::Relation;
        let open = |task, proposal, relation| PlanCandidate {
            task: TaskId::from_number(task).unwrap(),
            relation,
            status: TaskStatus::Review,
            proposal: Some(ProposalId::from_number(proposal).unwrap()),
        };
        let with = |candidates: Vec<PlanCandidate>| PushContext {
            review_claim: None,
            plan_candidates: candidates,
            ..ctx()
        };
        let opened = event(types::PROPOSAL_OPENED, "frontend/ui");
        // A sibling proposal opened before and nobody reviewed it: one reviewer gets both, since no task is left to wait for.
        assert_eq!(
            sent(&notice_for(
                &opened,
                &with(vec![open(14, 4, Relation::SameRequest)])
            ))[0],
            row(
                "lead",
                "fold: P-3 opened for T-12; related P-4 (T-14) waits for a review: start_worker(role reviewer, proposals[P-3, P-4]) gives them to one reviewer. Call start_worker.",
                "start_worker"
            )
        );
        // With a task still to come, the open proposal goes into the plan's proposals.
        let mixed = with(vec![
            open(14, 4, Relation::SameRequest),
            PlanCandidate {
                task: TaskId::from_number(15).unwrap(),
                relation: Relation::SameRequest,
                status: TaskStatus::Todo,
                proposal: None,
            },
        ]);
        let notice = &notice_for(&opened, &mixed)[0];
        assert_eq!(
            (notice.text.as_str(), notice.next_tool),
            (
                "fold: P-3 opened for T-12; related P-4 (T-14) waits for a review, and T-15 (todo) can still open a proposal: create_review_plan(proposals[P-3, P-4], tasks[T-15]) waits for it. Call create_review_plan.",
                "create_review_plan"
            )
        );
        assert!(notice.text.len() <= MAX_NOTICE_LEN);
        // Proposals of the same area are named the same way, by id alone when the line is long.
        let area = with(
            (14..17)
                .map(|number| open(number, number - 10, Relation::SameArea))
                .collect(),
        );
        assert_eq!(
            notice_for(&opened, &area)[0].text,
            "fold: P-3 opened for T-12; related P-4 (T-14), P-5 (T-15), P-6 (T-16) wait for a review: start_worker(role reviewer, proposals[P-3, P-4, P-5, P-6]) gives them to one reviewer. Call start_worker."
        );
    }

    #[test]
    fn a_proposal_that_joins_a_plan_reaches_the_review_lead_only_through_the_plan() {
        // A proposal that waits in a plan has no review claim.
        let planned = PushContext {
            planned: true,
            review_claim: None,
            ..ctx()
        };
        let notices = notice_for(&event(types::PROPOSAL_OPENED, "frontend/ui"), &planned);
        assert!(
            sent(&notices)
                .iter()
                .all(|(_, _, tool)| *tool != "start_worker")
        );
        let version = with_data(
            event(types::PROPOSAL_VERSION_ADDED, "frontend/ui"),
            json!({"version": 2}),
        );
        let again = with_data(
            event(types::PROPOSAL_REVIEW_AGAIN_REQUESTED, "frontend/ui"),
            json!({"version": 3}),
        );
        for event in [&version, &again] {
            assert!(
                sent(&notice_for(event, &planned)).is_empty(),
                "{:?}",
                event.event_type
            );
            assert!(
                sent(&notice_for(
                    event,
                    &PushContext {
                        review_claim: None,
                        ..ctx()
                    }
                ))
                .iter()
                .any(|(_, _, tool)| *tool == "start_worker"),
                "{:?}",
                event.event_type
            );
        }
        let joined = with_data(
            event(types::REVIEW_PLAN_JOINED, "fold"),
            json!({"plan": "rp-1", "task": "T-12", "proposal": "P-3", "proposals": ["P-2", "P-3"], "awaited": ["T-14"]}),
        );
        assert_eq!(
            sent(&notice_for(&joined, &ctx()))[2],
            row(
                "review",
                "fold: P-3 of T-12 joined rp-1; it still waits for T-14. Call get_review_plan.",
                "get_review_plan"
            )
        );
        let last = with_data(
            event(types::REVIEW_PLAN_JOINED, "fold"),
            json!({"plan": "rp-1", "task": "T-12", "proposal": "P-3", "proposals": ["P-2", "P-3"], "awaited": []}),
        );
        assert_eq!(
            sent(&notice_for(&last, &ctx()))[2],
            row(
                "review",
                "fold: P-3 of T-12 joined rp-1; no task is awaited now, so start one reviewer for P-2, P-3 with plan rp-1. Call start_worker.",
                "start_worker"
            )
        );
    }

    #[test]
    fn a_plan_tells_its_review_lead_of_a_leave_the_deadline_and_its_end() {
        let left = with_data(
            event(types::REVIEW_PLAN_LEFT, "fold"),
            json!({"plan": "rp-1", "task": "T-14", "reason": "blocker", "proposals": ["P-3"], "awaited": []}),
        );
        assert_eq!(
            sent(&notice_for(&left, &ctx()))[2],
            row(
                "review",
                "fold: T-14 left rp-1 (blocker); no task is awaited now, so start a reviewer for P-3 with plan rp-1. Call start_worker.",
                "start_worker"
            )
        );
        let emptied = with_data(
            event(types::REVIEW_PLAN_LEFT, "fold"),
            json!({"plan": "rp-1", "task": "T-14", "reason": "archived", "proposals": [], "awaited": []}),
        );
        assert!(notice_for(&emptied, &ctx()).is_empty());
        let still = with_data(
            event(types::REVIEW_PLAN_LEFT, "fold"),
            json!({"plan": "rp-1", "task": "T-14", "reason": "backlog", "proposals": ["P-3"], "awaited": ["T-15"]}),
        );
        assert_eq!(sent(&notice_for(&still, &ctx()))[1].2, "get_review_plan");
        let mut ended = event(types::REVIEW_PLAN_WAIT_ENDED, "fold");
        ended.task = None;
        ended.proposal = None;
        let ended = with_data(
            ended,
            json!({"plan": "rp-1", "proposals": ["P-3", "P-4", "P-5", "P-6", "P-7"], "left": ["T-15"]}),
        );
        let notices = notice_for(&ended, &ctx());
        assert_eq!(notices.len(), 3, "every review lead");
        assert_eq!(
            notices[0].text,
            "fold: the wait of rp-1 ended; T-15 left it; start one reviewer for P-3, P-4, P-5, P-6, P-7 with plan rp-1. Call start_worker."
        );
        assert!(notices[0].text.len() <= MAX_NOTICE_LEN);
        let gone = with_data(
            event(types::REVIEW_PLAN_ENDED, "fold"),
            json!({"plan": "rp-1", "reason": "no_member"}),
        );
        assert_eq!(
            sent(&notice_for(&gone, &ctx()))[0].1,
            "fold: rp-1 ended: no member is left to review. Call list_proposals."
        );
        let closed = with_data(
            event(types::REVIEW_PLAN_ENDED, "frontend"),
            json!({"plan": "rp-1", "reason": "closed"}),
        );
        assert_eq!(
            sent(&notice_for(&closed, &ctx()))[0].1,
            "fold: rp-1 was closed: give its open proposals to reviewers. Call list_proposals."
        );
        let removed = with_data(
            event(types::REVIEW_PLAN_CHANGED, "frontend"),
            json!({"plan": "rp-1", "added_proposals": [], "added_tasks": [], "removed": ["T-14"], "closed": false}),
        );
        assert_eq!(
            sent(&notice_for(&removed, &ctx()))[0].1,
            "fold: T-14 left rp-1: give their open proposals to reviewers. Call get_review_plan."
        );
        let closing = with_data(
            event(types::REVIEW_PLAN_CHANGED, "frontend"),
            json!({"plan": "rp-1", "removed": ["T-14"], "closed": true}),
        );
        assert!(notice_for(&closing, &ctx()).is_empty());
        let by_lead = with_data(
            event(types::REVIEW_PLAN_ENDED, "review"),
            json!({"plan": "rp-1", "reason": "removed"}),
        );
        assert!(
            sent(&notice_for(&by_lead, &ctx()))
                .iter()
                .all(|(agent, _, _)| agent != "review")
        );
    }

    #[test]
    fn no_review_lead_hears_of_a_proposal_of_a_task_of_main() {
        let main_task = PushContext {
            main_task: true,
            review_claim: None,
            ..ctx()
        };
        for kind in [types::PROPOSAL_OPENED, types::PROPOSAL_VERSION_ADDED] {
            let event = with_data(event(kind, "main"), json!({"version": 2}));
            assert!(notice_for(&event, &main_task).is_empty(), "{kind}");
        }
        let again = with_data(
            event(types::PROPOSAL_REVIEW_AGAIN_REQUESTED, "frontend/ui"),
            json!({"version": 2}),
        );
        assert!(notice_for(&again, &main_task).is_empty());
    }

    #[test]
    fn a_ready_task_of_main_goes_to_the_main_agent_to_build() {
        let status = with_data(
            event(types::TASK_STATUS_CHANGED, "fold"),
            json!({"from": "backlog", "to": "todo"}),
        );
        let main_ready = ready(None, &[], &["main"]);
        let expected = vec![row(
            "lead",
            "fold: T-12 is ready in area main, for you to build. Call claim_task.",
            "claim_task",
        )];
        assert_eq!(sent(&notice_for(&status, &main_ready)), expected);
        assert_eq!(
            sent(&notice_for(&label_added(&["main"]), &main_ready)),
            expected
        );
        assert_eq!(
            sent(&notice_for(
                &event(types::TASK_HOLD_CLEARED, "human:ana"),
                &main_ready
            )),
            expected
        );
    }

    #[test]
    fn a_report_reaches_the_area_lead_or_else_the_main_agent() {
        let event = event(types::TASK_REPORTED, "backend");
        let mut ctx = ctx();
        ctx.area_leads = [name("web-lead")].into_iter().collect();
        ctx.main_agents = [name("main")].into_iter().collect();
        assert_eq!(
            sent(&notice_for(&event, &ctx)),
            vec![row(
                "web-lead",
                "fold: T-12 is reported finished and waits for your check. Call get_task.",
                "get_task"
            )]
        );
        ctx.area_leads.clear();
        assert_eq!(
            sent(&notice_for(&event, &ctx)),
            vec![row(
                "main",
                "fold: T-12 is reported finished and waits for your check. Call get_task.",
                "get_task"
            )]
        );
    }

    #[test]
    fn a_send_back_reaches_the_claim_holder() {
        let event = event(types::TASK_SENT_BACK, "web-lead");
        assert_eq!(
            sent(&notice_for(&event, &ctx())),
            vec![row(
                "backend",
                "fold: T-12 was sent back. Call get_task.",
                "get_task"
            )]
        );
        let mut nobody = ctx();
        nobody.implementation_claim = None;
        assert!(notice_for(&event, &nobody).is_empty());
    }

    #[test]
    fn requested_changes_reach_the_author() {
        let event = with_data(
            event(types::REVIEW_SUBMITTED, "review"),
            json!({"verdict": "request_changes"}),
        );
        assert_eq!(
            sent(&notice_for(&event, &ctx())),
            vec![row(
                "frontend",
                "fold: P-3 changes requested. Call get_review_comments.",
                "get_review_comments"
            )]
        );
    }

    #[test]
    fn a_conflict_pushes_nothing_to_the_author() {
        let event = event(types::INTEGRATION_CONFLICTED, "lead");
        assert!(!is_pushed(&event));
        assert!(notice_for(&event, &ctx()).is_empty());
    }

    #[test]
    fn a_task_turning_todo_reaches_its_claim_holder() {
        let event = with_data(
            event(types::TASK_STATUS_CHANGED, "fold"),
            json!({"from": "backlog", "to": "todo"}),
        );
        assert_eq!(
            sent(&notice_for(&event, &ctx())),
            vec![row(
                "backend",
                "fold: T-12 is ready. Call create_workspace.",
                "create_workspace"
            )]
        );
        let elsewhere = with_data(event.clone(), json!({"from": "todo", "to": "in_progress"}));
        assert!(notice_for(&elsewhere, &ctx()).is_empty());
        let unclaimed = PushContext {
            implementation_claim: None,
            ..ctx()
        };
        assert!(notice_for(&event, &unclaimed).is_empty());
    }

    fn ready(implementation_claim: Option<&str>, leads: &[&str], areas: &[&str]) -> PushContext {
        PushContext {
            implementation_claim: implementation_claim.map(name),
            area_leads: leads.iter().map(|lead| name(lead)).collect(),
            areas: areas
                .iter()
                .map(|area| AreaName::parse(area).unwrap())
                .collect(),
            main_agents: [name("lead")].into_iter().collect(),
            ..ctx()
        }
    }

    #[test]
    fn a_ready_task_nobody_claimed_goes_to_the_lead_of_its_area() {
        let event = with_data(
            event(types::TASK_STATUS_CHANGED, "fold"),
            json!({"from": "backlog", "to": "todo"}),
        );
        assert_eq!(
            sent(&notice_for(
                &event,
                &ready(None, &["backend-lead"], &["backend"])
            )),
            vec![row(
                "backend-lead",
                "fold: T-12 is ready in your area. Call start_worker.",
                "start_worker"
            )]
        );
        assert_eq!(
            sent(&notice_for(
                &event,
                &ready(Some("backend-worker"), &["backend-lead"], &["backend"])
            )),
            vec![row(
                "backend-worker",
                "fold: T-12 is ready. Call create_workspace.",
                "create_workspace"
            )],
            "the claim holder builds it, so its lead hears nothing"
        );
    }

    #[test]
    fn a_human_task_or_a_task_on_hold_is_offered_to_no_agent() {
        let event = with_data(
            event(types::TASK_STATUS_CHANGED, "fold"),
            json!({"from": "backlog", "to": "todo"}),
        );
        let held = PushContext {
            held_from_agents: true,
            ..ready(None, &["backend-lead"], &["backend"])
        };
        assert!(notice_for(&event, &held).is_empty());
    }

    #[test]
    fn a_cleared_hold_offers_the_ready_task_to_its_lead() {
        let event = event(types::TASK_HOLD_CLEARED, "human:ana");
        let open = ready(None, &["backend-lead"], &["backend"]);
        assert_eq!(
            sent(&notice_for(&event, &open)),
            vec![row(
                "backend-lead",
                "fold: T-12 is ready in your area. Call start_worker.",
                "start_worker"
            )]
        );
        let not_ready = PushContext {
            held_from_agents: true,
            ..open
        };
        assert!(notice_for(&event, &not_ready).is_empty());
    }

    #[test]
    fn a_held_task_turning_todo_sends_its_holder_nothing() {
        let status = with_data(
            event(types::TASK_STATUS_CHANGED, "fold"),
            json!({"from": "backlog", "to": "todo"}),
        );
        let held = PushContext {
            held_from_agents: true,
            ..ready(Some("frontend"), &["backend-lead"], &["backend"])
        };
        assert!(notice_for(&status, &held).is_empty());
    }

    #[test]
    fn a_ready_task_without_a_led_area_goes_to_the_main_agent() {
        let event = with_data(
            event(types::TASK_STATUS_CHANGED, "fold"),
            json!({"from": "backlog", "to": "todo"}),
        );
        assert_eq!(
            sent(&notice_for(&event, &ready(None, &[], &["backend"]))),
            vec![row(
                "lead",
                "fold: T-12 is ready in area backend, which has no lead. Call start_worker.",
                "start_worker"
            )]
        );
        assert_eq!(
            sent(&notice_for(&event, &ready(None, &[], &[]))),
            vec![row(
                "lead",
                "fold: T-12 is ready and has no area. Call update_task.",
                "update_task"
            )]
        );
        let no_main = PushContext {
            main_agents: BTreeSet::new(),
            ..ready(None, &[], &[])
        };
        assert!(notice_for(&event, &no_main).is_empty());
    }

    fn label_added(labels: &[&str]) -> Event {
        with_data(
            event(types::TASK_UPDATED, "frontend"),
            json!({"fields": ["labels"], "labels_added": labels}),
        )
    }

    #[test]
    fn an_area_label_added_to_a_ready_task_goes_to_the_lead_of_that_area() {
        assert!(is_pushed(&label_added(&["ui"])));
        assert_eq!(
            sent(&notice_for(
                &label_added(&["ui"]),
                &ready(None, &["web-lead"], &["web"])
            )),
            vec![row(
                "web-lead",
                "fold: T-12 is ready in your area. Call start_worker.",
                "start_worker"
            )]
        );
    }

    #[test]
    fn an_added_label_of_an_area_without_a_lead_goes_to_the_main_agent() {
        assert_eq!(
            sent(&notice_for(
                &label_added(&["ui"]),
                &ready(None, &[], &["web"])
            )),
            vec![row(
                "lead",
                "fold: T-12 is ready in area web, which has no lead. Call start_worker.",
                "start_worker"
            )]
        );
    }

    #[test]
    fn an_added_label_on_a_task_no_agent_can_take_sends_nothing() {
        let held = PushContext {
            held_from_agents: true,
            ..ready(None, &["web-lead"], &["web"])
        };
        assert!(notice_for(&label_added(&["ui"]), &held).is_empty());
    }

    #[test]
    fn an_edit_that_adds_no_area_label_sends_nothing() {
        let plain = with_data(
            event(types::TASK_UPDATED, "frontend"),
            json!({"fields": ["title"], "labels_added": []}),
        );
        assert!(notice_for(&plain, &ready(None, &["web-lead"], &["web"])).is_empty());
        let no_area = ready(None, &[], &[]);
        assert!(notice_for(&label_added(&["chore"]), &no_area).is_empty());
    }

    #[test]
    fn a_message_reaches_each_recipient_agent() {
        let event = with_data(
            event(types::MESSAGE_SENT, "human:ana"),
            json!({"message": "m-4", "recipients": ["backend", "tag:docs"]}),
        );
        let text = "fold: message m-4 arrived. Call get_inbox.";
        assert_eq!(
            sent(&notice_for(&event, &ctx())),
            vec![
                row("backend", text, "get_inbox"),
                row("docs", text, "get_inbox"),
            ]
        );
        let notices = notice_for(&event, &ctx());
        assert_eq!(
            notices[0].carrier_head(),
            Some("fold: message m-4 arrived.")
        );
    }

    #[test]
    fn a_human_approval_reaches_the_review_claim_holder() {
        let event = with_data(
            event(types::REVIEW_SUBMITTED, "human:ana"),
            json!({"verdict": "approve"}),
        );
        let text = "fold: P-3 approved by a human. Call integrate_proposal.";
        assert_eq!(
            sent(&notice_for(&event, &ctx())),
            vec![row("review", text, "integrate_proposal")]
        );
        // Without a claim holder nobody is told: the automatic integration counts the human's approval, and the author's agent never integrates.
        let unclaimed = PushContext {
            review_claim: None,
            ..ctx()
        };
        assert!(notice_for(&event, &unclaimed).is_empty());
    }

    #[test]
    fn an_agents_approval_and_a_comment_send_nothing() {
        let by_agent = with_data(
            event(types::REVIEW_SUBMITTED, "review"),
            json!({"verdict": "approve"}),
        );
        assert!(notice_for(&by_agent, &ctx()).is_empty());
        let comment = with_data(
            event(types::REVIEW_SUBMITTED, "human:ana"),
            json!({"verdict": "comment"}),
        );
        assert!(notice_for(&comment, &ctx()).is_empty());
        let none = event(types::REVIEW_SUBMITTED, "human:ana");
        assert!(notice_for(&none, &ctx()).is_empty());
    }

    #[test]
    fn the_actors_own_agent_never_hears_its_own_event() {
        let own_message = with_data(
            event(types::MESSAGE_SENT, "backend/api"),
            json!({"message": "m-4"}),
        );
        assert_eq!(
            sent(&notice_for(&own_message, &ctx())),
            vec![row(
                "docs",
                "fold: message m-4 arrived. Call get_inbox.",
                "get_inbox"
            )]
        );
        let own_conflict = event(types::INTEGRATION_CONFLICTED, "frontend");
        assert!(notice_for(&own_conflict, &ctx()).is_empty());
        let own_opened = PushContext {
            author: None,
            ..ctx()
        };
        let notices = notice_for(&event(types::PROPOSAL_OPENED, "lead"), &own_opened);
        assert_eq!(
            notices
                .iter()
                .map(|notice| notice.agent.as_str())
                .collect::<Vec<_>>(),
            vec!["frontend", "review"]
        );
    }

    #[test]
    fn a_pause_by_an_agent_and_a_resume_reach_the_main_agent_but_not_the_one_who_acted() {
        let mut ctx = ctx();
        ctx.main_agents = [name("main"), name("second")].into_iter().collect();
        let paused = event(types::PROJECT_PAUSED, "second");
        assert!(is_pushed(&paused));
        assert_eq!(
            sent(&notice_for(&paused, &ctx)),
            vec![row(
                "main",
                "fold: the agents are paused: every worker is stopped; start no work until a resume; pass include_stopped true to see the stopped workers. Call list_workers.",
                "list_workers"
            )]
        );
        let resumed = event(types::PROJECT_RESUMED, "human:rafeed");
        assert_eq!(
            sent(&notice_for(&resumed, &ctx)),
            vec![
                row(
                    "main",
                    "fold: the agents are resumed: the paused workers run again. Call list_workers.",
                    "list_workers"
                ),
                row(
                    "second",
                    "fold: the agents are resumed: the paused workers run again. Call list_workers.",
                    "list_workers"
                )
            ]
        );
    }

    #[test]
    fn a_pause_by_a_human_gives_no_notice() {
        let mut ctx = ctx();
        ctx.main_agents = [name("main")].into_iter().collect();
        let paused = event(types::PROJECT_PAUSED, "human:rafeed");
        assert!(notice_for(&paused, &ctx).is_empty());
    }

    #[test]
    fn integrations_held_by_main_tell_the_main_agent() {
        let mut ctx = ctx();
        ctx.main_agents = [name("main")].into_iter().collect();
        let mut held = event(types::INTEGRATION_HELD, "fold");
        assert!(is_pushed(&held));
        held.revision = RevisionId::from_number(7);
        assert_eq!(
            sent(&notice_for(&held, &ctx)),
            vec![row(
                "main",
                "fold: fold-checks.toml on main r7 is not valid; fold holds the integrations of proposals until it is fixed on main. Call open_main_workspace.",
                "open_main_workspace"
            )]
        );
    }

    #[test]
    fn a_stall_tells_the_agents_the_daemon_named_with_the_tool_that_starts_the_worker_again() {
        let stalled =
            |data: serde_json::Value| with_data(event(types::WORKER_STALLED, "fold"), data);
        let silent = stalled(
            json!({"agent": "web-worker", "reason": "silent", "minutes": 12, "told": ["web-lead"]}),
        );
        assert!(is_pushed(&silent));
        assert_eq!(
            sent(&notice_for(&silent, &ctx())),
            vec![row(
                "web-lead",
                "fold: web-worker shows no activity on T-12 for 12 min; restart_worker starts it again in a new session, or send_message wakes it. Call restart_worker.",
                "restart_worker"
            )]
        );
        let long = stalled(
            json!({"agent": "web-worker", "reason": "long_call", "call": "command", "minutes": 25, "told": ["main"]}),
        );
        assert_eq!(
            sent(&notice_for(&long, &ctx())),
            vec![row(
                "main",
                "fold: a command of web-worker on T-12 has run for 25 min; restart_worker starts it again in a new session. Call restart_worker.",
                "restart_worker"
            )]
        );
        let subagent = stalled(
            json!({"agent": "web-worker", "reason": "long_call", "call": "subagent", "minutes": 21, "told": ["main"]}),
        );
        assert!(
            notice_for(&subagent, &ctx())[0]
                .text
                .starts_with("fold: a subagent of web-worker")
        );
        let tool = stalled(
            json!({"agent": "web-worker", "reason": "long_call", "call": "tool", "minutes": 21, "told": ["main"]}),
        );
        assert!(
            notice_for(&tool, &ctx())[0]
                .text
                .starts_with("fold: a tool call of web-worker")
        );
        let failed = stalled(
            json!({"agent": "web-worker", "reason": "failed", "minutes": 0, "told": ["web-lead", "main"]}),
        );
        assert_eq!(
            sent(&notice_for(&failed, &ctx())),
            vec![
                row(
                    "web-lead",
                    "fold: web-worker failed on T-12 without a report; restart_worker starts it again in a new session, or send_message resumes it in its session. Call restart_worker.",
                    "restart_worker"
                ),
                row(
                    "main",
                    "fold: web-worker failed on T-12 without a report; restart_worker starts it again in a new session, or send_message resumes it in its session. Call restart_worker.",
                    "restart_worker"
                ),
            ]
        );
        let nobody =
            stalled(json!({"agent": "web-worker", "reason": "silent", "minutes": 5, "told": []}));
        assert!(notice_for(&nobody, &ctx()).is_empty());
        let unknown = stalled(
            json!({"agent": "web-worker", "reason": "dozing", "minutes": 5, "told": ["main"]}),
        );
        assert!(notice_for(&unknown, &ctx()).is_empty());
        let longest = "w".repeat(32);
        let widest = with_data(
            Event {
                task: Some(TaskId::from_number(99_999).unwrap()),
                ..event(types::WORKER_STALLED, "fold")
            },
            json!({"agent": longest, "reason": "silent", "minutes": 9_999, "told": ["main"]}),
        );
        assert!(notice_for(&widest, &ctx())[0].text.len() <= MAX_NOTICE_LEN);
    }

    #[test]
    fn a_stale_claim_tells_the_agents_the_daemon_named_first() {
        let stale = |data: serde_json::Value| with_data(event(types::CLAIM_STALE, "fold"), data);
        let implementation = stale(
            json!({"kind": "implementation", "worker": "web-worker", "renewed_at": 0, "told": ["web-lead"]}),
        );
        assert!(is_pushed(&implementation));
        assert_eq!(
            sent(&notice_for(&implementation, &ctx())),
            vec![row(
                "web-lead",
                "fold: the claim of web-worker on T-12 went stale; send_message resumes it, restart_worker starts it anew, or stop_worker with wait_for parks it. Call send_message.",
                "send_message"
            )]
        );
        let review = with_data(
            Event {
                proposal: Some(ProposalId::from_number(4).unwrap()),
                ..event(types::CLAIM_STALE, "fold")
            },
            json!({"kind": "review", "proposal": "P-4", "worker": "review-4", "renewed_at": 0, "told": ["main"]}),
        );
        assert!(
            notice_for(&review, &ctx())[0]
                .text
                .starts_with("fold: the review claim of review-4 on P-4 went stale")
        );
        let nobody = stale(json!({"kind": "implementation", "worker": "web-worker", "told": []}));
        assert!(notice_for(&nobody, &ctx()).is_empty());
        let longest = with_data(
            Event {
                task: Some(TaskId::from_number(99_999).unwrap()),
                proposal: Some(ProposalId::from_number(99_999).unwrap()),
                ..event(types::CLAIM_STALE, "fold")
            },
            json!({"kind": "review", "worker": "w".repeat(32), "told": ["main"]}),
        );
        assert!(notice_for(&longest, &ctx())[0].text.len() <= MAX_NOTICE_LEN);
    }

    #[test]
    fn a_worker_that_cannot_reach_fold_tells_the_main_agent_and_its_starter() {
        let mut ctx = ctx();
        ctx.main_agents = [name("main")].into_iter().collect();
        ctx.starter = Some(name("backend-lead"));
        let failed = |reason: &str| {
            with_data(
                event(types::WORKER_FAILED, "fold"),
                serde_json::json!({"agent": "backend-worker", "reason": reason}),
            )
        };
        assert!(is_pushed(&failed("exited")));
        let text = "fold: worker backend-worker failed: its fold MCP server did not connect; ask the human to run `fld restart`, which resumes it. Call list_workers.";
        assert_eq!(
            sent(&notice_for(&failed(MCP_UNAVAILABLE), &ctx)),
            vec![
                row("main", text, "list_workers"),
                row("backend-lead", text, "list_workers"),
            ]
        );
        let missing = notice_for(&failed(FLD_MISSING), &ctx);
        assert_eq!(missing.len(), 2);
        assert_eq!(
            missing[0].text,
            "fold: worker backend-worker failed: its fld is gone; ask the human to install fld and run `fld restart`, which resumes it, or call resume_worker once fld is back. Call list_workers."
        );
        let no_claude = notice_for(&failed(CLAUDE_NOT_FOUND), &ctx);
        assert_eq!(no_claude.len(), 2);
        assert_eq!(
            no_claude[0].text,
            "fold: worker backend-worker failed: the daemon finds no claude; ask the human to install Claude Code or fix PATH, then run `fld restart`, which resumes it. Call list_workers."
        );
        let longest = "w".repeat(32);
        for reason in [
            MCP_UNAVAILABLE,
            FLD_MISSING,
            CLAUDE_NOT_FOUND,
            CLAUDE_PERMISSION_MODE,
        ] {
            let event = with_data(
                event(types::WORKER_FAILED, "fold"),
                serde_json::json!({"agent": longest, "reason": reason}),
            );
            assert!(
                notice_for(&event, &ctx)
                    .iter()
                    .all(|notice| notice.text.len() <= MAX_NOTICE_LEN),
                "{reason}"
            );
        }
        assert!(notice_for(&failed("exited"), &ctx).is_empty());
        let lead = with_data(
            event(types::WORKER_FAILED, "fold"),
            serde_json::json!({"agent": "backend-lead", "reason": MCP_UNAVAILABLE}),
        );
        assert_eq!(
            sent(&notice_for(&lead, &ctx))
                .into_iter()
                .map(|(agent, _, _)| agent)
                .collect::<Vec<_>>(),
            ["main"]
        );
        let bare = event(types::WORKER_FAILED, "fold");
        assert!(notice_for(&bare, &ctx).is_empty());
    }

    #[test]
    fn a_reviewer_that_ends_with_versions_nobody_reviews_tells_the_review_leads() {
        let ended = PushContext {
            unreviewed: vec![
                ProposalId::from_number(3).unwrap(),
                ProposalId::from_number(5).unwrap(),
            ],
            ..ctx()
        };
        let text = "fold: reviewer-1 ended with no verdict on P-3, P-5; a reviewer you start takes over its claim. Call start_worker.";
        for kind in [types::WORKER_STOPPED, types::WORKER_FAILED] {
            let event = with_data(event(kind, "fold"), json!({"agent": "reviewer-1"}));
            assert!(is_pushed(&event), "{kind}");
            assert_eq!(
                sent(&notice_for(&event, &ended)),
                vec![
                    row("frontend", text, "start_worker"),
                    row("lead", text, "start_worker"),
                    row("review", text, "start_worker"),
                ],
                "{kind}"
            );
            // A reviewer that left every version with a verdict, or that fold resumes, tells nobody.
            assert!(notice_for(&event, &ctx()).is_empty(), "{kind}");
        }
        // A failure that needs a restart says what brings the reviewer back instead.
        let unreachable = with_data(
            event(types::WORKER_FAILED, "fold"),
            json!({"agent": "reviewer-1", "reason": MCP_UNAVAILABLE}),
        );
        let notices = notice_for(
            &unreachable,
            &PushContext {
                starter: Some(name("review")),
                ..ended
            },
        );
        assert_eq!(notices.len(), 1);
        assert_eq!(notices[0].next_tool, "list_workers");
    }

    #[test]
    fn a_reviewer_that_ends_holding_an_open_batch_tells_the_review_leads() {
        let batch = |number| ReviewBatchId::from_number(number).unwrap();
        let holding = PushContext {
            held_batches: vec![batch(2)],
            ..ctx()
        };
        let text = "fold: reviewer-1 ended holding the open batch rb-2; a reviewer you start with its members takes them over. Call start_worker.";
        for kind in [types::WORKER_STOPPED, types::WORKER_FAILED] {
            let event = with_data(event(kind, "fold"), json!({"agent": "reviewer-1"}));
            assert_eq!(
                sent(&notice_for(&event, &holding)),
                vec![
                    row("frontend", text, "start_worker"),
                    row("lead", text, "start_worker"),
                    row("review", text, "start_worker"),
                ],
                "{kind}"
            );
        }
        // A reviewer that holds no open batch and left no version without a verdict tells nobody.
        let stopped = with_data(
            event(types::WORKER_STOPPED, "fold"),
            json!({"agent": "reviewer-1"}),
        );
        assert!(notice_for(&stopped, &ctx()).is_empty());
        // The holder that ends is never told of itself.
        let lead_stops = with_data(
            event(types::WORKER_STOPPED, "fold"),
            json!({"agent": "lead"}),
        );
        assert!(
            sent(&notice_for(&lead_stops, &holding))
                .iter()
                .all(|(agent, _, _)| agent != "lead")
        );
    }

    #[test]
    fn an_ended_batch_holder_with_unreviewed_proposals_gets_one_joined_notice() {
        let batch = |number| ReviewBatchId::from_number(number).unwrap();
        let proposal = |number| ProposalId::from_number(number).unwrap();
        let both = PushContext {
            review_leads: [name("lead")].into_iter().collect(),
            unreviewed: vec![proposal(3), proposal(5)],
            held_batches: vec![batch(2), batch(4)],
            ..ctx()
        };
        let stopped = with_data(
            event(types::WORKER_STOPPED, "fold"),
            json!({"agent": "reviewer-1"}),
        );
        assert_eq!(
            sent(&notice_for(&stopped, &both)),
            vec![row(
                "lead",
                "fold: reviewer-1 ended holding open batches rb-2, rb-4 and with no verdict on P-3, P-5; a reviewer you start takes over its claims and members. Call start_worker.",
                "start_worker"
            )]
        );
        // Long names and lists fall back to counts, so the notice stays one short line.
        let long = PushContext {
            review_leads: [name("lead")].into_iter().collect(),
            unreviewed: (0..12).map(|n| proposal(u32::MAX - n)).collect(),
            held_batches: (0..12).map(|n| batch(u32::MAX - n)).collect(),
            ..ctx()
        };
        let agent = "r".repeat(32);
        let stopped = with_data(
            event(types::WORKER_STOPPED, "fold"),
            json!({"agent": agent}),
        );
        let notices = notice_for(&stopped, &long);
        assert_eq!(notices.len(), 1);
        assert!(
            notices[0].text.len() <= MAX_NOTICE_LEN,
            "{}",
            notices[0].text
        );
        assert!(
            notices[0]
                .text
                .contains("holding 12 open batches and with no verdict on 12 proposals")
        );
        let one = PushContext {
            unreviewed: Vec::new(),
            held_batches: vec![batch(u32::MAX)],
            ..long
        };
        let longest = with_data(
            event(types::WORKER_STOPPED, "fold"),
            json!({"agent": "r".repeat(32)}),
        );
        let notices = notice_for(&longest, &one);
        assert!(notices[0].text.len() <= MAX_NOTICE_LEN);
    }

    #[test]
    fn a_worker_that_cannot_reach_the_model_tells_the_main_agent_and_its_starter() {
        let mut ctx = ctx();
        ctx.main_agents = [name("main")].into_iter().collect();
        ctx.starter = Some(name("backend-lead"));
        let unreachable = |agent: &str| {
            with_data(
                event(types::WORKER_MODEL_UNREACHABLE, "fold"),
                serde_json::json!({"agent": agent, "turns": 3}),
            )
        };
        assert!(is_pushed(&unreachable("backend-worker")));
        let text = "fold: worker backend-worker cannot reach the model; ask the human to check the Claude Code sign-in, model and usage limit, or run `fld doctor`. Call list_workers.";
        assert_eq!(
            sent(&notice_for(&unreachable("backend-worker"), &ctx)),
            vec![
                row("main", text, "list_workers"),
                row("backend-lead", text, "list_workers"),
            ]
        );
        assert_eq!(
            sent(&notice_for(&unreachable("backend-lead"), &ctx))
                .into_iter()
                .map(|(agent, _, _)| agent)
                .collect::<Vec<_>>(),
            ["main"]
        );
        let longest = "w".repeat(32);
        assert!(
            notice_for(&unreachable(&longest), &ctx)
                .iter()
                .all(|notice| notice.text.len() <= MAX_NOTICE_LEN)
        );
        let bare = event(types::WORKER_MODEL_UNREACHABLE, "fold");
        assert!(notice_for(&bare, &ctx).is_empty());
    }

    #[test]
    fn an_unrelated_event_sends_nothing() {
        for kind in [
            types::TASK_CREATED,
            types::MAIN_ADVANCED,
            types::MESSAGE_ACKNOWLEDGED,
            types::PROPOSAL_CLOSED,
            types::CLAIM_ACQUIRED,
        ] {
            let event = event(kind, "fold");
            assert!(!is_pushed(&event));
            assert!(notice_for(&event, &ctx()).is_empty(), "{kind}");
        }
        assert!(is_pushed(&event(types::MESSAGE_SENT, "fold")));
        assert!(notice_for(&event(types::TASK_STATUS_CHANGED, "fold"), &ctx()).is_empty());
    }

    #[test]
    fn an_event_without_its_id_sends_nothing() {
        let bare = |kind| Event {
            task: None,
            proposal: None,
            ..event(kind, "fold")
        };
        assert!(notice_for(&bare(types::PROPOSAL_OPENED), &ctx()).is_empty());
        assert!(notice_for(&bare(types::INTEGRATION_CONFLICTED), &ctx()).is_empty());
        assert!(
            notice_for(
                &with_data(bare(types::REVIEW_SUBMITTED), json!({"verdict": "approve"})),
                &ctx()
            )
            .is_empty()
        );
        assert!(
            notice_for(
                &with_data(bare(types::TASK_STATUS_CHANGED), json!({"to": "todo"})),
                &ctx()
            )
            .is_empty()
        );
        let unnamed = with_data(event(types::MESSAGE_SENT, "fold"), json!({"message": "x"}));
        assert!(notice_for(&unnamed, &ctx()).is_empty());
        let taskless = Event {
            task: None,
            ..event(types::PROPOSAL_OPENED, "fold")
        };
        assert_eq!(
            notice_for(&taskless, &ctx())[0].text,
            "fold: P-3 opened. Call start_worker."
        );
    }

    #[test]
    fn every_notice_is_one_short_line() {
        let large = |kind| Event {
            task: Some(TaskId::from_number(u32::MAX).unwrap()),
            proposal: Some(ProposalId::from_number(u32::MAX).unwrap()),
            data: json!({
                "to": "todo",
                "verdict": "request_changes",
                "message": format!("m-{}", u32::MAX),
                "request": format!("RQ-{}", u32::MAX),
                "role": "drafter",
                "version": u32::MAX,
                "tasks": (0..20).map(|n| format!("T-{}", u32::MAX - n)).collect::<Vec<_>>(),
            }),
            ..event(kind, "fold")
        };
        for kind in [
            types::PROPOSAL_OPENED,
            types::REVIEW_SUBMITTED,
            types::TASK_STATUS_CHANGED,
            types::MESSAGE_SENT,
            types::PROPOSAL_VERSION_ADDED,
            types::INTEGRATION_SUCCEEDED,
            types::REQUEST_CREATED,
            types::REQUEST_DRAFT_SUBMITTED,
            types::REQUEST_CHANGES_REQUESTED,
            types::REQUEST_APPROVED,
            types::PROPOSAL_HUMAN_EDITED,
            types::PROPOSAL_REVIEW_AGAIN_REQUESTED,
            types::PROPOSAL_REVIEWER_FIXED,
        ] {
            let long = AreaName::parse(&"a".repeat(32)).unwrap();
            let unled = PushContext {
                implementation_claim: None,
                areas: [long].into_iter().collect(),
                main_agents: [name("lead")].into_iter().collect(),
                ..ctx()
            };
            let notices: Vec<Notice> = notice_for(&large(kind), &ctx())
                .into_iter()
                .chain(notice_for(&large(kind), &unled))
                .collect();
            assert!(!notices.is_empty(), "{kind}");
            for notice in notices {
                assert!(notice.text.len() <= MAX_NOTICE_LEN);
                assert!(!notice.text.contains('\n'));
                assert!(
                    notice
                        .text
                        .ends_with(&format!("Call {}.", notice.next_tool))
                );
                assert_eq!(
                    notice.carrier_head().is_some(),
                    notice.next_tool == CARRIER_TOOL
                );
            }
        }
    }

    #[test]
    fn a_claim_holder_hears_of_an_opened_proposal_even_if_it_leads_no_review() {
        let ctx = PushContext {
            review_leads: [name("lead")].into_iter().collect(),
            review_claim: Some(name("docs")),
            ..ctx()
        };
        let notices = notice_for(&event(types::PROPOSAL_OPENED, "frontend"), &ctx);
        let agents: Vec<&str> = notices.iter().map(|n| n.agent.as_str()).collect();
        assert_eq!(agents, ["lead", "docs"]);
    }

    /// A `claim.released` of the review claim of `P-3` by `actor`, with the context of an open proposal that nobody holds and whose newest version has no verdict.
    fn released(actor: &str) -> (Event, PushContext) {
        let event = with_data(
            event(types::CLAIM_RELEASED, actor),
            json!({"kind": "review", "proposal": "P-3", "worker": actor, "reason": "released"}),
        );
        let ctx = PushContext {
            review_claim: None,
            unreviewed: vec![ProposalId::from_number(3).unwrap()],
            ..ctx()
        };
        (event, ctx)
    }

    const RELEASED: &str = "fold: P-3 for T-12 has no reviewer: its review claim was released with no verdict. Call start_worker.";

    #[test]
    fn a_review_claim_released_with_no_verdict_reaches_the_review_leads_but_the_authors_agent() {
        let (event, ctx) = released("backend/reviewer");
        assert!(is_pushed(&event));
        assert_eq!(
            sent(&notice_for(&event, &ctx)),
            vec![
                row("lead", RELEASED, "start_worker"),
                row("review", RELEASED, "start_worker"),
            ]
        );
        let untasked = Event {
            task: None,
            ..event
        };
        assert_eq!(
            sent(&notice_for(&untasked, &ctx))[0].1,
            "fold: P-3 has no reviewer: its review claim was released with no verdict. Call start_worker."
        );
    }

    #[test]
    fn a_review_leads_own_release_reaches_only_the_other_review_leads() {
        let (event, ctx) = released("review/lead");
        assert_eq!(
            sent(&notice_for(&event, &ctx)),
            vec![row("lead", RELEASED, "start_worker")]
        );
    }

    #[test]
    fn a_released_review_claim_that_leaves_nothing_to_the_review_lead_sends_nothing() {
        let (event, open) = released("backend/reviewer");
        let main: BTreeSet<AgentName> = [name("backend")].into_iter().collect();
        for ctx in [
            PushContext {
                retired: true,
                ..open.clone()
            },
            PushContext {
                review_claim: Some(name("docs")),
                ..open.clone()
            },
            PushContext {
                unreviewed: Vec::new(),
                ..open.clone()
            },
            PushContext {
                planned: true,
                ..open.clone()
            },
            PushContext {
                main_task: true,
                ..open.clone()
            },
            PushContext {
                main_agents: main,
                ..open.clone()
            },
        ] {
            assert_eq!(sent(&notice_for(&event, &ctx)), Vec::new(), "{ctx:?}");
        }
    }

    #[test]
    fn a_released_implementation_claim_sends_nothing() {
        let event = with_data(
            Event {
                proposal: None,
                ..event(types::CLAIM_RELEASED, "backend/worker")
            },
            json!({"kind": "implementation", "worker": "backend/worker", "reason": "released"}),
        );
        let ctx = PushContext {
            review_claim: None,
            implementation_claim: None,
            unreviewed: vec![ProposalId::from_number(3).unwrap()],
            main_agents: [name("main")].into_iter().collect(),
            area_leads: [name("web")].into_iter().collect(),
            ..ctx()
        };
        assert!(is_pushed(&event));
        assert_eq!(sent(&notice_for(&event, &ctx)), Vec::new());
        let with_proposal = Event {
            proposal: Some(ProposalId::from_number(3).unwrap()),
            ..event
        };
        assert_eq!(sent(&notice_for(&with_proposal, &ctx)), Vec::new());
    }

    #[test]
    fn a_new_version_reaches_the_claim_holder_or_without_one_the_review_leads() {
        let event = with_data(
            event(types::PROPOSAL_VERSION_ADDED, "frontend/ui"),
            json!({"version": 2, "changeset": "C-4"}),
        );
        let claimed = PushContext {
            review_claim: Some(name("reviewer-1")),
            ..ctx()
        };
        let text = "fold: P-3 has version 2. Call create_review_checkout.";
        assert_eq!(
            sent(&notice_for(&event, &claimed)),
            vec![row("reviewer-1", text, "create_review_checkout")]
        );
        // A review lead that still holds a claim it took itself gives it up first.
        assert_eq!(
            sent(&notice_for(&event, &ctx())),
            vec![row(
                "review",
                "fold: P-3 has version 2; release your review claim with release_review, then give it to a reviewer. Call start_worker.",
                "start_worker"
            )]
        );
        let unclaimed = PushContext {
            review_claim: None,
            ..ctx()
        };
        let text = "fold: P-3 has version 2. Call start_worker.";
        assert_eq!(
            sent(&notice_for(&event, &unclaimed)),
            vec![
                row("lead", text, "start_worker"),
                row("review", text, "start_worker"),
            ]
        );
        let bare = with_data(event.clone(), json!({}));
        assert_eq!(
            notice_for(&bare, &claimed)[0].text,
            "fold: P-3 has a new version. Call create_review_checkout."
        );
    }

    #[test]
    fn a_human_edit_reaches_only_the_author_and_a_review_again_the_reviewers() {
        let edited = with_data(
            event(types::PROPOSAL_HUMAN_EDITED, "human:tanim"),
            json!({"version": 4, "from_version": 3}),
        );
        assert_eq!(
            sent(&notice_for(&edited, &ctx())),
            vec![row(
                "frontend",
                "fold: a human edited P-3 as version 4; sync your workspace before you work in it. Call sync_workspace.",
                "sync_workspace"
            )]
        );
        let again = with_data(
            event(types::PROPOSAL_REVIEW_AGAIN_REQUESTED, "human:tanim"),
            json!({"version": 4}),
        );
        let claimed = PushContext {
            review_claim: Some(name("reviewer-1")),
            ..ctx()
        };
        let text =
            "fold: a human sent P-3 version 4 for review again. Call create_review_checkout.";
        assert_eq!(
            sent(&notice_for(&again, &claimed)),
            vec![row("reviewer-1", text, "create_review_checkout")]
        );
        let held = notice_for(&again, &ctx());
        assert_eq!(held[0].next_tool, "start_worker");
        assert!(held[0].text.contains("release_review"), "{}", held[0].text);
        assert!(held[0].text.len() <= MAX_NOTICE_LEN);
        let unclaimed = PushContext {
            review_claim: None,
            ..ctx()
        };
        let text = "fold: a human sent P-3 version 4 for review again. Call start_worker.";
        assert_eq!(
            sent(&notice_for(&again, &unclaimed)),
            vec![
                row("lead", text, "start_worker"),
                row("review", text, "start_worker"),
            ]
        );
        for kind in [
            types::PROPOSAL_HUMAN_EDITED,
            types::PROPOSAL_REVIEW_AGAIN_REQUESTED,
        ] {
            assert!(is_pushed(&event(kind, "human:tanim")));
            assert!(notice_for(&event(kind, "human:tanim"), &ctx()).is_empty());
        }
    }

    #[test]
    fn a_reviewer_fix_reaches_only_the_author() {
        let fixed = with_data(
            event(types::PROPOSAL_REVIEWER_FIXED, "review"),
            json!({"version": 3, "from_version": 2}),
        );
        assert!(is_pushed(&fixed));
        assert_eq!(
            sent(&notice_for(&fixed, &ctx())),
            vec![row(
                "frontend",
                "fold: the reviewer fixed P-3 as version 3; sync your workspace before you work in it. Call sync_workspace.",
                "sync_workspace"
            )]
        );
        assert!(notice_for(&with_data(fixed, json!({})), &ctx()).is_empty());
    }

    #[test]
    fn a_batch_that_waits_on_a_comment_reaches_the_review_leads() {
        let waiting = Event {
            data: json!({"batch": "rb-2", "version": 3}),
            ..event(types::REVIEW_BATCH_WAITING, "fold")
        };
        assert!(is_pushed(&waiting));
        let text = "fold: rb-2 waits for a verdict on P-3 v3: its reviewer must approve or request changes. Call get_review_batch.";
        assert!(text.len() <= MAX_NOTICE_LEN);
        assert_eq!(
            sent(&notice_for(&waiting, &ctx())),
            vec![
                row("frontend", text, "get_review_batch"),
                row("lead", text, "get_review_batch"),
                row("review", text, "get_review_batch"),
            ]
        );
        let bare = Event {
            data: json!({}),
            ..event(types::REVIEW_BATCH_WAITING, "fold")
        };
        assert!(notice_for(&bare, &ctx()).is_empty());
    }

    #[test]
    fn the_end_of_a_batch_wait_reaches_the_review_leads_when_members_left() {
        let ended = Event {
            data: json!({"batch": "rb-2", "left": ["P-4"]}),
            ..event(types::REVIEW_BATCH_WAIT_ENDED, "fold")
        };
        assert!(is_pushed(&ended));
        let text = "fold: the wait of rb-2 ended: its approved members integrate together, and P-4 left the batch to be reviewed alone. Call get_review_batch.";
        assert!(text.len() <= MAX_NOTICE_LEN);
        assert_eq!(
            sent(&notice_for(&ended, &ctx())),
            vec![
                row("frontend", text, "get_review_batch"),
                row("lead", text, "get_review_batch"),
                row("review", text, "get_review_batch"),
            ]
        );
        let nobody_left = Event {
            data: json!({"batch": "rb-2", "left": []}),
            ..event(types::REVIEW_BATCH_WAIT_ENDED, "fold")
        };
        assert!(notice_for(&nobody_left, &ctx()).is_empty());
    }

    #[test]
    fn a_batch_that_became_ready_reaches_the_review_leads_and_its_holder() {
        let ready = Event {
            data: json!({"batch": "rb-2", "members": ["P-3", "P-5"], "holder": "backend"}),
            ..event(types::REVIEW_BATCH_READY, "fold")
        };
        assert!(is_pushed(&ready));
        let text = "fold: rb-2 is ready: P-3, P-5 integrate together. Call integrate_review_batch.";
        assert_eq!(
            sent(&notice_for(&ready, &ctx())),
            vec![
                row("backend", text, "integrate_review_batch"),
                row("frontend", text, "integrate_review_batch"),
                row("lead", text, "integrate_review_batch"),
                row("review", text, "integrate_review_batch"),
            ]
        );
        let bare = Event {
            data: json!({"batch": "rb-2"}),
            ..event(types::REVIEW_BATCH_READY, "fold")
        };
        assert!(notice_for(&bare, &ctx()).is_empty());
    }

    #[test]
    fn an_integration_reaches_the_author_and_the_reviewer() {
        let integrated = Event {
            revision: Some(crate::ids::RevisionId::from_number(5).unwrap()),
            ..event(types::INTEGRATION_SUCCEEDED, "lead")
        };
        let text = "fold: P-3 integrated as r5. Call get_inbox.";
        assert_eq!(
            sent(&notice_for(&integrated, &ctx())),
            vec![
                row("frontend", text, "get_inbox"),
                row("review", text, "get_inbox"),
            ]
        );
        // The reviewer who integrates does not hear of it; a pull has no proposal and reaches nobody.
        let own = event(types::INTEGRATION_SUCCEEDED, "review");
        assert_eq!(
            sent(&notice_for(&own, &ctx())),
            vec![row(
                "frontend",
                "fold: P-3 integrated. Call get_inbox.",
                "get_inbox"
            )]
        );
        let pull = Event {
            task: None,
            proposal: None,
            ..event(types::INTEGRATION_SUCCEEDED, "human:ana")
        };
        assert!(is_pushed(&pull));
        assert!(notice_for(&pull, &ctx()).is_empty());
        let batched = Event {
            revision: Some(crate::ids::RevisionId::from_number(6).unwrap()),
            data: json!({"batch": "rb-2"}),
            ..event(types::INTEGRATION_SUCCEEDED, "fold")
        };
        assert_eq!(
            sent(&notice_for(&batched, &ctx()))[0].1,
            "fold: P-3 integrated with batch rb-2 as r6. Call get_inbox."
        );
    }

    #[test]
    fn a_human_approval_of_a_retired_proposal_sends_nothing() {
        let event = with_data(
            event(types::REVIEW_SUBMITTED, "human:ana"),
            json!({"verdict": "approve"}),
        );
        let retired = PushContext {
            retired: true,
            ..ctx()
        };
        assert!(notice_for(&event, &retired).is_empty());
    }

    fn request_event(
        kind: crate::events::EventType,
        actor: &str,
        data: serde_json::Value,
    ) -> Event {
        Event {
            task: None,
            proposal: None,
            ..with_data(event(kind, actor), data)
        }
    }

    #[test]
    fn a_new_request_reaches_the_main_agent_and_every_area_lead() {
        let leads = PushContext {
            main_agents: [name("lead")].into_iter().collect(),
            area_leads: [name("api-lead"), name("web-lead")].into_iter().collect(),
            ..ctx()
        };
        let text = "fold: RQ-4 created. Call claim_request.";
        let by_human = request_event(
            types::REQUEST_CREATED,
            "human:ana",
            json!({"request": "RQ-4", "attachments": 0}),
        );
        assert_eq!(
            sent(&notice_for(&by_human, &leads)),
            vec![
                row("api-lead", text, "claim_request"),
                row("lead", text, "claim_request"),
                row("web-lead", text, "claim_request"),
            ]
        );
        let by_lead = request_event(
            types::REQUEST_CREATED,
            "web-lead",
            json!({"request": "RQ-4"}),
        );
        assert_eq!(
            notice_for(&by_lead, &leads).len(),
            2,
            "never the requester's own agent"
        );
        assert!(
            notice_for(&by_human, &ctx()).is_empty(),
            "without a main agent or an area lead nobody is asked"
        );
    }

    fn area_request_ctx(lead: Option<&str>) -> PushContext {
        PushContext {
            main_agents: [name("main")].into_iter().collect(),
            area_leads: [name("api-lead"), name("web-lead")].into_iter().collect(),
            request_area_lead: lead.map(name),
            ..ctx()
        }
    }

    #[test]
    fn a_new_request_in_an_area_reaches_only_that_areas_lead() {
        let created = request_event(
            types::REQUEST_CREATED,
            "web-worker",
            json!({"request": "RQ-4", "requester": "web-worker", "area": "web", "excerpt": "The board\nflickers."}),
        );
        assert_eq!(
            sent(&notice_for(&created, &area_request_ctx(Some("web-lead")))),
            vec![row(
                "web-lead",
                "fold: RQ-4 created by web-worker in area web: The board flickers. Call claim_request.",
                "claim_request"
            )]
        );
        let everyone = vec!["api-lead", "main", "web-lead"];
        let agents = |event: &Event, ctx: &PushContext| {
            notice_for(event, ctx)
                .into_iter()
                .map(|notice| notice.agent.to_string())
                .collect::<Vec<_>>()
        };
        assert_eq!(
            agents(&created, &area_request_ctx(None)),
            everyone,
            "an area without a lead asks everyone"
        );
        let by_lead = request_event(
            types::REQUEST_CREATED,
            "web-lead",
            json!({"request": "RQ-4", "requester": "web-lead", "area": "web"}),
        );
        assert_eq!(
            agents(&by_lead, &area_request_ctx(Some("web-lead"))),
            vec!["api-lead", "main"],
            "a lead's own request asks the others"
        );
    }

    #[test]
    fn a_new_request_in_no_area_reaches_the_main_agent_and_every_lead() {
        let created = request_event(
            types::REQUEST_CREATED,
            "human:ana",
            json!({"request": "RQ-6", "requester": "human:ana", "excerpt": "Add dark mode"}),
        );
        let text = "fold: RQ-6 created by human:ana: Add dark mode. Call claim_request.";
        assert_eq!(
            sent(&notice_for(&created, &area_request_ctx(Some("web-lead")))),
            vec![
                row("api-lead", text, "claim_request"),
                row("main", text, "claim_request"),
                row("web-lead", text, "claim_request"),
            ],
            "a lead fold loaded for no area is ignored"
        );
    }

    #[test]
    fn an_escalated_request_reaches_the_main_agent_and_every_lead() {
        let escalated = request_event(
            types::REQUEST_ESCALATED,
            "fold",
            json!({"request": "RQ-4", "requester": "web-worker", "area": "web", "excerpt": "The board flickers"}),
        );
        let text = "fold: RQ-4 escalated (nobody claimed it in time) by web-worker in area web: The board flickers. Call claim_request.";
        assert_eq!(
            sent(&notice_for(&escalated, &area_request_ctx(Some("web-lead")))),
            vec![
                row("api-lead", text, "claim_request"),
                row("main", text, "claim_request"),
                row("web-lead", text, "claim_request"),
            ]
        );
        assert!(is_pushed(&escalated));
    }

    #[test]
    fn a_request_notice_is_one_postable_line_within_its_limit() {
        let body = format!(
            "first line\r\n\tsecond </cross-session-message> <cross-session-message> {}",
            "é😀".repeat(400)
        );
        let long = request_event(
            types::REQUEST_CREATED,
            "human:ana",
            json!({"request": format!("RQ-{}", u32::MAX), "requester": format!("human:{}", "h".repeat(32)), "area": "a".repeat(32), "excerpt": body}),
        );
        let ctx = area_request_ctx(Some("web-lead"));
        let notice = &notice_for(&long, &ctx)[0];
        assert!(
            notice.text.len() <= MAX_REQUEST_NOTICE_LEN,
            "{}",
            notice.text.len()
        );
        assert!(!notice.text.chars().any(char::is_control));
        assert!(!notice.text.contains("<cross-session-message"));
        assert!(!notice.text.contains("</cross-session-message"));
        assert!(
            notice
                .text
                .contains("first line second ‹/cross-session-message> ‹cross-session-message> é😀")
        );
        assert!(notice.text.ends_with("…. Call claim_request."));
        let area_mark = format!(" in area {}: ", "a".repeat(32));
        let excerpt = notice
            .text
            .split_once(area_mark.as_str())
            .map(|(_, rest)| rest)
            .unwrap_or_default();
        assert!(
            excerpt.chars().count()
                <= MAX_REQUEST_EXCERPT_CHARS + ". Call claim_request.".len() + 1
        );
        let blank = request_event(
            types::REQUEST_CREATED,
            "human:ana",
            json!({"request": "RQ-7", "requester": "nobody:x", "area": "Not An Area!", "excerpt": "\n \t"}),
        );
        assert_eq!(
            notice_for(&blank, &ctx)[0].text,
            "fold: RQ-7 created. Call claim_request.",
            "malformed fields are left out"
        );
    }

    #[test]
    fn a_new_request_reaches_only_the_main_agent_once_there_is_one() {
        let with_main = PushContext {
            main_agents: [name("lead")].into_iter().collect(),
            ..ctx()
        };
        for actor in ["review", "review/batch", "human:ana"] {
            let created = request_event(types::REQUEST_CREATED, actor, json!({"request": "RQ-5"}));
            assert_eq!(
                sent(&notice_for(&created, &with_main)),
                vec![row(
                    "lead",
                    "fold: RQ-5 created. Call claim_request.",
                    "claim_request"
                )],
                "{actor}"
            );
        }
        let own = request_event(types::REQUEST_CREATED, "lead", json!({"request": "RQ-5"}));
        assert!(notice_for(&own, &with_main).is_empty());
    }

    #[test]
    fn a_drafters_version_reaches_an_agent_requester_only() {
        let event = request_event(
            types::REQUEST_DRAFT_SUBMITTED,
            "backend",
            json!({"request": "RQ-4", "version": 2, "role": "drafter"}),
        );
        assert_eq!(
            sent(&notice_for(&event, &ctx())),
            vec![row(
                "frontend",
                "fold: RQ-4 draft v2 ready. Call get_request.",
                "get_request"
            )]
        );
        let human_requester = PushContext {
            requester: None,
            ..ctx()
        };
        assert!(notice_for(&event, &human_requester).is_empty());
        let edit = request_event(
            types::REQUEST_DRAFT_SUBMITTED,
            "frontend",
            json!({"request": "RQ-4", "version": 3, "role": "requester"}),
        );
        assert!(notice_for(&edit, &ctx()).is_empty());
        let unversioned = request_event(
            types::REQUEST_DRAFT_SUBMITTED,
            "backend",
            json!({"request": "RQ-4", "role": "drafter"}),
        );
        assert_eq!(
            notice_for(&unversioned, &ctx())[0].text,
            "fold: RQ-4 draft ready. Call get_request."
        );
    }

    #[test]
    fn requested_changes_and_an_approval_reach_the_drafter() {
        let changes = request_event(
            types::REQUEST_CHANGES_REQUESTED,
            "human:ana",
            json!({"request": "RQ-4", "version": 1}),
        );
        assert_eq!(
            sent(&notice_for(&changes, &ctx())),
            vec![row(
                "backend",
                "fold: RQ-4 changes requested. Call get_request.",
                "get_request"
            )]
        );
        let approved = request_event(
            types::REQUEST_APPROVED,
            "human:ana",
            json!({"request": "RQ-4", "version": 2, "tasks": ["T-12", "T-13"]}),
        );
        assert_eq!(
            sent(&notice_for(&approved, &ctx())),
            vec![row(
                "backend",
                "fold: RQ-4 approved as T-12, T-13. Call get_ready_tasks.",
                "get_ready_tasks"
            )]
        );
        let undrafted = PushContext {
            drafter: None,
            ..ctx()
        };
        assert!(notice_for(&approved, &undrafted).is_empty());
    }

    #[test]
    fn a_long_approval_counts_its_tasks() {
        let tasks: Vec<TaskId> = (1000..1020)
            .map(|n| TaskId::from_number(n).unwrap())
            .collect();
        let request = RequestId::from_number(4).unwrap();
        assert_eq!(approved_text(request, &tasks), "RQ-4 approved as 20 tasks");
        assert_eq!(approved_text(request, &[]), "RQ-4 approved");
    }

    #[test]
    fn a_request_event_without_its_request_sends_nothing() {
        for kind in [
            types::REQUEST_CREATED,
            types::REQUEST_CHANGES_REQUESTED,
            types::REQUEST_APPROVED,
        ] {
            let event = request_event(kind, "human:ana", json!({"request": "T-4"}));
            assert!(notice_for(&event, &ctx()).is_empty(), "{kind}");
        }
        let claimed = request_event(
            types::REQUEST_CLAIMED,
            "backend",
            json!({"request": "RQ-4"}),
        );
        assert!(!is_pushed(&claimed));
        assert!(notice_for(&claimed, &ctx()).is_empty());
    }

    fn human_change(kind: crate::events::EventType, data: serde_json::Value) -> Event {
        Event {
            task: None,
            proposal: None,
            revision: Some(RevisionId::from_number(14).unwrap()),
            ..with_data(event(kind, "human:ana"), data)
        }
    }

    fn main_ctx() -> PushContext {
        PushContext {
            main_agents: [name("main")].into_iter().collect(),
            ..PushContext::default()
        }
    }

    #[test]
    fn a_recorded_human_change_reaches_the_main_agent_and_the_leads_of_touched_tasks() {
        let event = human_change(
            types::HUMAN_CHANGE_RECORDED,
            json!({
                "files": ["README.md", "src/lib.rs"], "file_count": 2,
                "tasks": ["T-4"], "workspaces": ["ws-7"], "leads": ["backend", "main"],
            }),
        );
        assert!(is_pushed(&event));
        assert_eq!(
            sent(&notice_for(&event, &main_ctx())),
            vec![
                row(
                    "main",
                    "fold: human:ana recorded r14 from the project folder: README.md, src/lib.rs; touches T-4 (ws-7), whose leads were told; tell the user. Call compare_revisions.",
                    "compare_revisions"
                ),
                row(
                    "backend",
                    "fold: human:ana changed README.md, src/lib.rs in main as r14, which T-4 (ws-7) also changes. Call get_task.",
                    "get_task"
                ),
            ]
        );
        let alone = human_change(
            types::HUMAN_CHANGE_RECORDED,
            json!({"files": ["a.txt"], "file_count": 1, "tasks": [], "workspaces": [], "leads": []}),
        );
        assert_eq!(
            sent(&notice_for(&alone, &main_ctx())),
            vec![row(
                "main",
                "fold: human:ana recorded r14 from the project folder: a.txt; touches no open task; tell the user. Call compare_revisions.",
                "compare_revisions"
            )]
        );
        let unled = human_change(
            types::HUMAN_CHANGE_RECORDED,
            json!({"files": ["a.txt"], "file_count": 1, "tasks": ["T-4"], "workspaces": ["ws-7"], "leads": []}),
        );
        assert_eq!(
            sent(&notice_for(&unled, &main_ctx()))[0].1,
            "fold: human:ana recorded r14 from the project folder: a.txt; touches T-4 (ws-7); tell the user. Call compare_revisions."
        );
        let mut no_revision = alone;
        no_revision.revision = None;
        assert!(notice_for(&no_revision, &main_ctx()).is_empty());
    }

    #[test]
    fn a_resolved_human_change_reaches_the_main_agent_that_did_not_resolve_it_and_the_leads() {
        let data = json!({
            "human": "human:ana", "commit": "c1", "integration": "i-3",
            "files": ["README.md"], "file_count": 1,
            "tasks": ["T-4"], "workspaces": ["ws-7"], "leads": ["backend", "main"],
        });
        let mut event = human_change(types::HUMAN_CHANGE_RESOLVED, data.clone());
        event.actor = EventActor::parse("main").unwrap();
        assert!(is_pushed(&event));
        let to_lead = row(
            "backend",
            "fold: human:ana changed README.md in main as r14, which T-4 (ws-7) also changes. Call get_task.",
            "get_task",
        );
        assert_eq!(
            sent(&notice_for(&event, &main_ctx())),
            vec![to_lead.clone()]
        );
        let to_main = row(
            "main",
            "fold: human:ana's waiting change is resolved: main holds it as r14; tell the user. Call compare_revisions.",
            "compare_revisions",
        );
        let mut by_review = human_change(types::HUMAN_CHANGE_RESOLVED, data);
        by_review.actor = EventActor::parse("review").unwrap();
        assert_eq!(
            sent(&notice_for(&by_review, &main_ctx())),
            vec![to_main.clone(), to_lead]
        );
        let untouched = human_change(
            types::HUMAN_CHANGE_RESOLVED,
            json!({"human": "human:ana", "files": ["a.txt"], "file_count": 1, "tasks": [], "workspaces": [], "leads": []}),
        );
        assert_eq!(sent(&notice_for(&untouched, &main_ctx())), vec![to_main]);
        let mut no_revision = untouched;
        no_revision.revision = None;
        assert!(notice_for(&no_revision, &main_ctx()).is_empty());
    }

    #[test]
    fn a_change_a_worker_made_in_the_project_folder_reaches_the_main_agent() {
        let changed = with_data(
            event(types::FOLDER_AGENT_CHANGED, "fold"),
            json!({"agents": ["reviewer-35"], "paths": ["plan.md", "x"], "path_count": 2}),
        );
        assert!(is_pushed(&changed));
        assert_eq!(
            sent(&notice_for(&changed, &main_ctx())),
            vec![row(
                "main",
                "fold: the project folder changed while reviewer-35 worked: plan.md, x; ask the user to record, restore or ignore it. Call settle_agent_changes.",
                "settle_agent_changes"
            )]
        );
        let many = with_data(
            event(types::FOLDER_AGENT_CHANGED, "fold"),
            json!({"agents": ["reviewer-35"], "paths": ["plan.md"], "path_count": 27}),
        );
        let text = &notice_for(&many, &main_ctx())[0].text;
        assert!(text.contains("reviewer-35 worked: 27 files;"), "{text}");
        assert!(notice_for(&changed, &PushContext::default()).is_empty());
    }

    #[test]
    fn a_withdrawn_human_change_tells_the_main_agent_to_drop_its_merge() {
        let mut event = human_change(
            types::HUMAN_CHANGE_WITHDRAWN,
            json!({
                "human": "human:ana", "commit": null, "conflicted": ["a.txt"], "conflicted_count": 1,
                "workspace": "ws-9",
            }),
        );
        event.revision = None;
        event.actor = EventActor::parse("human:bo").unwrap();
        assert!(is_pushed(&event));
        assert_eq!(
            sent(&notice_for(&event, &main_ctx())),
            vec![row(
                "main",
                "fold: human:ana took back the waiting change; nothing is left to merge; abandon ws-9, which holds its merge, and tell the user. Call abandon_workspace.",
                "abandon_workspace"
            )]
        );
        event.data["workspace"] = json!(null);
        assert_eq!(
            sent(&notice_for(&event, &main_ctx())),
            vec![row(
                "main",
                "fold: human:ana took back the waiting change; nothing is left to merge; tell the user. Call get_repository_state.",
                "get_repository_state"
            )]
        );
        event.data["workspace"] = json!("ws-9");
        event.data["workspace_abandoned"] = json!(true);
        assert_eq!(
            sent(&notice_for(&event, &main_ctx())),
            vec![row(
                "main",
                "fold: human:ana took back the waiting change; nothing is left to merge; fold abandoned ws-9, which held its merge; tell the user. Call get_repository_state.",
                "get_repository_state"
            )]
        );
    }

    #[test]
    fn a_conflicted_human_change_asks_the_main_agent_to_prepare_the_merge() {
        let event = human_change(
            types::HUMAN_CHANGE_CONFLICTED,
            json!({
                "files": ["a.txt", "b.txt"], "file_count": 2,
                "conflicted": ["a.txt"], "conflicted_count": 1,
                "tasks": [], "workspaces": [], "leads": [],
            }),
        );
        assert!(is_pushed(&event));
        assert_eq!(
            sent(&notice_for(&event, &main_ctx())),
            vec![row(
                "main",
                "fold: human:ana's change conflicts with main in a.txt; main did not move; explain it and prepare the merge. Call open_main_workspace.",
                "open_main_workspace"
            )]
        );
    }

    #[test]
    fn a_long_human_change_counts_its_files_and_tasks_and_stays_one_short_line() {
        let many = |prefix: &str, n: u32| -> Vec<String> {
            (1..=n).map(|i| format!("{prefix}{i}")).collect()
        };
        let human = format!("human:{}", "a".repeat(32));
        let recorded = Event {
            actor: crate::events::EventActor::parse(&human).unwrap(),
            ..human_change(
                types::HUMAN_CHANGE_RECORDED,
                json!({
                    "files": many("docs/a-rather-long-file-name-", 40), "file_count": 400,
                    "tasks": many("T-", 30), "workspaces": many("ws-", 30), "leads": ["backend"],
                }),
            )
        };
        let conflicted = Event {
            event_type: types::HUMAN_CHANGE_CONFLICTED,
            data: json!({
                "files": many("f", 3), "file_count": 3,
                "conflicted": many("docs/a-rather-long-file-name-", 9), "conflicted_count": 9,
                "tasks": many("T-", 30), "workspaces": many("ws-", 30), "leads": [],
            }),
            ..recorded.clone()
        };
        let notices: Vec<Notice> = [recorded, conflicted]
            .iter()
            .flat_map(|event| notice_for(event, &main_ctx()))
            .collect();
        assert_eq!(notices.len(), 3);
        for notice in &notices {
            assert!(notice.text.len() <= MAX_NOTICE_LEN, "{}", notice.text);
            assert!(!notice.text.contains('\n'));
        }
        assert!(notices[0].text.contains(": 400 files; touches 30 tasks"));
        assert!(notices[2].text.contains("in 9 files"));
    }

    fn to_main(notices: &[Notice]) -> Vec<(String, String, &'static str)> {
        sent(notices)
            .into_iter()
            .filter(|(agent, _, _)| agent == "main")
            .collect()
    }

    fn ask(number: u32) -> MessageId {
        MessageId::from_number(number).unwrap()
    }

    #[test]
    fn a_human_answer_to_an_agents_ask_tells_the_main_agent() {
        let ctx = PushContext {
            answered_asks: vec![ask(30)],
            ..main_ctx()
        };
        let event = with_data(
            event(types::MESSAGE_SENT, "human:ana"),
            json!({"message": "m-31", "reply_to": "m-30"}),
        );
        assert_eq!(
            to_main(&notice_for(&event, &ctx)),
            vec![row(
                "main",
                "fold: human:ana answered m-30 in m-31 outside your session; it does not wait for the user now. Call get_thread.",
                "get_thread"
            )]
        );
    }

    #[test]
    fn a_human_marking_an_ask_answered_tells_the_main_agent() {
        let event = with_data(
            event(types::MESSAGE_ASK_CLOSED, "human:ana"),
            json!({"message": "m-30", "thread": "m-30", "reason": "dismissed"}),
        );
        assert_eq!(
            sent(&notice_for(&event, &main_ctx())),
            vec![row(
                "main",
                "fold: human:ana marked m-30 answered outside your session; it does not wait for the user now. Call get_thread.",
                "get_thread"
            )]
        );
    }

    #[test]
    fn a_human_approving_or_closing_a_request_draft_tells_the_main_agent() {
        let approved = with_data(
            event(types::REQUEST_APPROVED, "human:ana"),
            json!({"request": "RQ-4", "version": 2, "tasks": ["T-40"]}),
        );
        assert_eq!(
            sent(&notice_for(&approved, &main_ctx())),
            vec![row(
                "main",
                "fold: human:ana approved the draft of RQ-4 outside your session; it does not wait for the user now. Call get_request.",
                "get_request"
            )]
        );
        let closed = with_data(
            event(types::REQUEST_CLOSED, "human:ana"),
            json!({"request": "RQ-4"}),
        );
        let waiting = PushContext {
            draft_waiting: true,
            ..main_ctx()
        };
        assert_eq!(
            sent(&notice_for(&closed, &waiting)),
            vec![row(
                "main",
                "fold: human:ana closed RQ-4 and its draft outside your session; it does not wait for the user now. Call get_request.",
                "get_request"
            )]
        );
    }

    #[test]
    fn a_human_review_of_a_marked_proposal_tells_the_main_agent() {
        let marked = PushContext {
            human_review: true,
            ..main_ctx()
        };
        for (verdict, done) in [
            ("approve", "approved"),
            ("request_changes", "requested changes on"),
            ("comment", "commented on"),
        ] {
            let event = with_data(
                event(types::REVIEW_SUBMITTED, "human:ana"),
                json!({"verdict": verdict, "version": 2}),
            );
            assert_eq!(
                to_main(&notice_for(&event, &marked)),
                vec![row(
                    "main",
                    &format!(
                        "fold: human:ana {done} P-3 v2 outside your session; it does not wait for the user now. Call get_proposal."
                    ),
                    "get_proposal"
                )]
            );
        }
    }

    #[test]
    fn a_human_completing_a_human_task_tells_the_main_agent() {
        let ctx = PushContext {
            human_task: true,
            ..main_ctx()
        };
        let event = with_data(
            event(types::TASK_COMPLETED, "human:ana"),
            json!({"kind": "human"}),
        );
        assert_eq!(
            sent(&notice_for(&event, &ctx)),
            vec![row(
                "main",
                "fold: human:ana marked the human task T-12 Done outside your session; it does not wait for the user now. Call get_task.",
                "get_task"
            )]
        );
    }

    #[test]
    fn the_main_agents_own_act_for_the_human_sends_no_notice() {
        let ctx = PushContext {
            answered_asks: vec![ask(30)],
            human_review: true,
            draft_waiting: true,
            human_task: true,
            ..main_ctx()
        };
        for (kind, data) in [
            (types::MESSAGE_SENT, json!({"message": "m-31"})),
            (types::MESSAGE_ASK_CLOSED, json!({"message": "m-30"})),
            (types::REQUEST_APPROVED, json!({"request": "RQ-4"})),
            (types::REQUEST_CLOSED, json!({"request": "RQ-4"})),
            (types::REVIEW_SUBMITTED, json!({"verdict": "approve"})),
            (types::TASK_COMPLETED, json!({"kind": "human"})),
        ] {
            for actor in ["main", "main/session"] {
                let notices = notice_for(&with_data(event(kind, actor), data.clone()), &ctx);
                assert!(to_main(&notices).is_empty(), "{kind:?} by {actor}");
            }
        }
    }

    #[test]
    fn a_humans_act_on_their_own_items_sends_no_notice() {
        let ctx = main_ctx();
        for (kind, data) in [
            (types::MESSAGE_SENT, json!({"message": "m-31"})),
            (types::REQUEST_CLOSED, json!({"request": "RQ-4"})),
            (types::REVIEW_SUBMITTED, json!({"verdict": "approve"})),
            (types::TASK_COMPLETED, json!({"kind": "check"})),
        ] {
            let notices = notice_for(&with_data(event(kind, "human:ana"), data), &ctx);
            assert!(to_main(&notices).is_empty(), "{kind:?}");
        }
    }

    #[test]
    fn a_long_human_act_notice_counts_the_asks_to_fit() {
        let human = format!("human:{}", "a".repeat(58));
        let ctx = PushContext {
            answered_asks: (100_001..100_008).map(ask).collect(),
            ..main_ctx()
        };
        let answer = with_data(
            event(types::MESSAGE_SENT, &human),
            json!({"message": "m-100009"}),
        );
        let notices = notice_for(&answer, &ctx);
        assert_eq!(notices.len(), 1);
        assert!(notices[0].text.contains("answered 7 asks in m-100009"));
        assert!(notices[0].text.len() <= MAX_NOTICE_LEN);
        for kind in [types::MESSAGE_ASK_CLOSED, types::REQUEST_APPROVED] {
            let act = with_data(
                event(kind, &human),
                json!({"message": "m-100009", "request": "RQ-100009"}),
            );
            let notices = notice_for(&act, &ctx);
            assert!(notices[0].text.len() <= MAX_NOTICE_LEN, "{kind:?}");
        }
    }

    fn human_answer_notice() -> (Event, Notice) {
        let ctx = PushContext {
            answered_asks: vec![ask(30)],
            ..main_ctx()
        };
        let event = with_data(
            event(types::MESSAGE_SENT, "human:ana"),
            json!({"message": "m-31", "reply_to": "m-30"}),
        );
        let notice = notice_for(&event, &ctx).remove(0);
        (event, notice)
    }

    #[test]
    fn a_human_act_notice_needs_no_action() {
        let (answer, notice) = human_answer_notice();
        assert!(notice.needs_no_action);
        assert!(needs_no_action(&answer, &notice));
        let ctx = main_ctx();
        for (kind, data) in [
            (types::MESSAGE_ASK_CLOSED, json!({"message": "m-30"})),
            (types::REQUEST_APPROVED, json!({"request": "RQ-4"})),
        ] {
            let act = with_data(event(kind, "human:ana"), data);
            let notice = notice_for(&act, &ctx).remove(0);
            assert!(needs_no_action(&act, &notice), "{kind:?}");
        }
    }

    #[test]
    fn a_pause_and_a_resume_need_no_action() {
        let mut ctx = ctx();
        ctx.main_agents = [name("main")].into_iter().collect();
        for kind in [types::PROJECT_PAUSED, types::PROJECT_RESUMED] {
            let event = event(kind, "second");
            let notice = notice_for(&event, &ctx).remove(0);
            assert!(notice.needs_no_action, "{kind:?}");
            assert!(needs_no_action(&event, &notice), "{kind:?}");
            let unmarked = Notice {
                needs_no_action: false,
                ..notice
            };
            assert!(needs_no_action(&event, &unmarked), "{kind:?}");
        }
    }

    #[test]
    fn a_notice_that_carries_messages_never_needs_no_action() {
        let event = with_data(
            event(types::MESSAGE_SENT, "human:ana"),
            json!({"message": "m-4", "recipients": ["backend"]}),
        );
        let mut notice = notice_for(&event, &ctx()).remove(0);
        assert!(notice.carrier_head().is_some());
        assert!(!notice.needs_no_action);
        assert!(!needs_no_action(&event, &notice));
        notice.needs_no_action = true;
        assert!(!needs_no_action(&event, &notice));
    }

    #[test]
    fn any_other_notice_needs_action() {
        let event = event(types::PROPOSAL_OPENED, "backend");
        let notices = notice_for(&event, &ctx());
        assert!(!notices.is_empty());
        for notice in notices {
            assert!(!notice.needs_no_action);
            assert!(!needs_no_action(&event, &notice));
        }
    }

    #[test]
    fn the_mark_comes_from_the_rule_and_not_from_the_text() {
        let (answer, notice) = human_answer_notice();
        let reworded = Notice {
            text: act_text("human:ana", "answered m-30")
                .replace("outside your session", "elsewhere"),
            ..notice.clone()
        };
        assert!(needs_no_action(&answer, &reworded));
        let unmarked = Notice {
            needs_no_action: false,
            ..notice
        };
        assert!(!needs_no_action(&answer, &unmarked));
        assert!(unmarked.text.contains("it does not wait for the user now"));
    }

    fn no_reply_message(excerpt: &str) -> (Event, PushContext) {
        let event = with_data(
            event(types::MESSAGE_SENT, "backend/api"),
            json!({"message": "m-40", "thread": "m-40", "no_reply": true, "excerpt": excerpt}),
        );
        let ctx = PushContext {
            recipients: [name("main"), name("lead")].into_iter().collect(),
            main_agents: [name("main")].into_iter().collect(),
            ..PushContext::default()
        };
        (event, ctx)
    }

    #[test]
    fn a_no_reply_message_reaches_the_main_agent_in_its_digest_and_the_others_as_usual() {
        let (event, ctx) = no_reply_message("\n  Noted: the rebase is done.\nMore text");
        let notices = notice_for(&event, &ctx);
        assert_eq!(notices.len(), 2);
        let main = notices.iter().find(|n| n.agent == name("main")).unwrap();
        assert_eq!(
            main.text,
            "fold: m-40 from backend/api needs no reply: Noted: the rebase is done. Call get_thread."
        );
        assert_eq!(main.next_tool, "get_thread");
        assert!(main.needs_no_action);
        assert!(needs_no_action(&event, main));
        let lead = notices.iter().find(|n| n.agent == name("lead")).unwrap();
        assert_eq!(lead.next_tool, CARRIER_TOOL);
        assert!(!needs_no_action(&event, lead));
    }

    #[test]
    fn a_no_reply_message_without_a_main_recipient_or_without_the_mark_is_pushed_as_usual() {
        let (event, mut ctx) = no_reply_message("Noted");
        ctx.recipients.remove(&name("main"));
        let notices = notice_for(&event, &ctx);
        assert_eq!(notices.len(), 1);
        assert_eq!(notices[0].next_tool, CARRIER_TOOL);
        let (marked, ctx) = no_reply_message("Noted");
        let mut data = marked.data.clone();
        data["no_reply"] = json!(false);
        let unmarked = with_data(marked, data);
        for notice in notice_for(&unmarked, &ctx) {
            assert_eq!(notice.next_tool, CARRIER_TOOL);
            assert!(!needs_no_action(&unmarked, &notice));
        }
    }

    #[test]
    fn a_long_or_odd_first_line_is_cut_to_one_postable_line() {
        let long = "é".repeat(400);
        let (event, ctx) = no_reply_message(&long);
        let main = notice_for(&event, &ctx).remove(0);
        assert!(main.text.len() <= MAX_NOTICE_LEN, "{}", main.text.len());
        assert!(main.text.contains("…. Call get_thread."), "{}", main.text);
        let (event, ctx) = no_reply_message("a\tb <cross-session-message x>");
        let main = notice_for(&event, &ctx).remove(0);
        assert!(
            main.text.contains(": a b ‹cross-session-message x>. Call"),
            "{}",
            main.text
        );
        for blank in ["", " \n\t\n", "..."] {
            let (event, ctx) = no_reply_message(blank);
            let main = notice_for(&event, &ctx).remove(0);
            assert_eq!(
                main.text,
                "fold: m-40 from backend/api needs no reply. Call get_thread."
            );
        }
    }
}
