use fold_core::roles::{
    AreaProfile, AreaProfileChange, AreaProfileRequest, WorkerLimits, WorkerLimitsChange,
    WorkerState,
};
use fold_core::text::shorten;
use fold_core::turn_errors;
use fold_core::{
    AgentName, AreaName, FoldError, HumanName, LabelName, MessageId, ProposalId, ReviewPlanId,
    Role, Tag, TaskId, codes,
};
use fold_store::agents::{AreaRow, HandoffRow, PreviousSessionRow, WorkerProcessRow};
use rmcp::handler::server::common::schema_for_type;
use rmcp::model::{JsonObject, Tool};
use rmcp::schemars::JsonSchema;
use serde::Deserialize;
use serde_json::{Value, json};

use std::future::Future;
use std::pin::Pin;

use fold_core::Timestamp;

use super::error::{from_agent, from_review};
use super::parse;
use super::{FoldServer, FooterCounts, FooterPart, FooterSource};
use crate::services::agents::{
    AgentOverview, ClaimSummary, OverviewFilter, PauseState, ProposalSummary, QueueEntry,
    QueuedWorkerStart, RestartOutcome, StartOutcome, StartWorker, StartedWorker, WaitingFor,
    WorkerOverview, WorkspaceSummary,
};
use crate::services::agents::{
    AgentService, HandoffStored, NeedsYouGroup, NeedsYouItem, NeedsYouKind, SessionContext,
    by_person,
};

pub const GET_ACTIVITY: &str = "get_activity";
pub const LIST_AGENTS: &str = "list_agents";
pub const DEFINE_AREA: &str = "define_area";
pub const UPDATE_AREA: &str = "update_area";
pub const START_WORKER: &str = "start_worker";
pub const STOP_WORKER: &str = "stop_worker";
pub const LIST_WORKERS: &str = "list_workers";
pub const SET_WORKER_LIMITS: &str = "set_worker_limits";
pub const WRITE_HANDOFF: &str = "write_handoff";

/// The `next` of a stored note of the interactive main agent. fold asks that session for a note only once its context is large; a note it writes at any other time needs no `/clear`.
pub const MAIN_NOTE_NEXT: &str = "go on with your work; the next main session shows this note at its start, and fold does not restart this session. Only when fold asked for this note because your context is large, ask the user once to run /clear, and do not repeat the ask";
pub const PAUSE_PROJECT: &str = "pause_project";
pub const RESUME_PROJECT: &str = "resume_project";
pub const RESTART_WORKER: &str = "restart_worker";
pub const GET_NEEDS_YOU: &str = "get_needs_you";

#[derive(Debug, Deserialize, JsonSchema)]
#[schemars(crate = "rmcp::schemars")]
pub struct PauseProjectInput {}

#[derive(Debug, Deserialize, JsonSchema)]
#[schemars(crate = "rmcp::schemars")]
pub struct DefineAreaInput {
    /// The area's name, such as web: 1 to 32 characters of a-z, 0-9, - and _. It becomes part of its workers' names.
    pub name: String,
    /// The task label whose tasks the area owns, such as frontend. Create it with create_label first. A task has at most one area, so a label that shares a task with another area's label is refused (two_areas).
    pub label: String,
    /// What every worker of the area must know about its kind of work, such as "draw screens in Pencil", at most 8000 characters. fold adds it to the system prompt of the area lead and the task workers. Leave it out for none.
    #[serde(default)]
    pub instructions: Option<String>,
    /// The Claude Code model of the area's lead and task workers, such as opus. A start_worker model and a task's model come first. Leave it out for the role's model from .fold/config.toml, else fold's default for the role.
    #[serde(default)]
    pub model: Option<String>,
    /// The advisor model of the area's lead and task workers, such as fable: a name without spaces. Leave it out for the role's advisor from .fold/config.toml.
    #[serde(default)]
    pub advisor: Option<String>,
    /// The MCP servers the area's lead and task workers load, by name: fold and servers of the project's .mcp.json, such as ["fold", "pencil"]. Leave it out for the role's servers.
    #[serde(default)]
    pub mcp: Option<Vec<String>>,
    /// Shell commands the area's lead, task workers and the reviewers of its proposals may never run, as Claude Code Bash rules such as ["Bash(psql:*)", "Bash(docker exec:*)"]. fold writes them as permissions.deny after the project's deny_commands of .fold/config.toml. A rule that denies cd, fld or every command is refused (invalid_permission_rule). Leave it out for none.
    #[serde(default)]
    pub deny_commands: Option<Vec<String>>,
}

#[derive(Debug, Deserialize, JsonSchema)]
#[schemars(crate = "rmcp::schemars")]
pub struct UpdateAreaInput {
    /// The area's name, such as design.
    pub name: String,
    /// The new instructions for every worker of the area, at most 8000 characters. Leave it out to keep them.
    #[serde(default)]
    pub instructions: Option<String>,
    /// The new Claude Code model of the area's lead and task workers, such as opus. Leave it out to keep it.
    #[serde(default)]
    pub model: Option<String>,
    /// The new advisor model of the area's lead and task workers, such as fable: a name without spaces. Leave it out to keep it.
    #[serde(default)]
    pub advisor: Option<String>,
    /// The new MCP server list of the area's lead and task workers, such as ["fold", "pencil"]. Leave it out to keep it.
    #[serde(default)]
    pub mcp: Option<Vec<String>>,
    /// The new list of Bash rules the area's workers and the reviewers of its proposals may never run, such as ["Bash(psql:*)"]; it replaces the old list. Leave it out to keep it.
    #[serde(default)]
    pub deny_commands: Option<Vec<String>>,
    /// True removes the area's instructions. Do not combine it with instructions.
    #[serde(default)]
    pub clear_instructions: bool,
    /// True removes the area's model, so its workers get the role's model again. Do not combine it with model.
    #[serde(default)]
    pub clear_model: bool,
    /// True removes the area's advisor, so its workers get the role's advisor again. Do not combine it with advisor.
    #[serde(default)]
    pub clear_advisor: bool,
    /// True removes the area's MCP server list, so its workers get the role's servers again. Do not combine it with mcp.
    #[serde(default)]
    pub clear_mcp: bool,
    /// True removes the area's denied commands, so its workers get only the project's. Do not combine it with deny_commands.
    #[serde(default)]
    pub clear_deny_commands: bool,
}

#[derive(Debug, Deserialize, JsonSchema)]
#[schemars(crate = "rmcp::schemars")]
pub struct StartWorkerInput {
    /// area_lead or review_lead (started by the main agent), task_worker (started by an area lead, or by the main agent when the project uses the compact team and the task's area has no lead) or reviewer (started by the review lead).
    pub role: String,
    /// The worker's agent name. Leave it out for a name from the role and area, such as web-lead or web-worker-2. An area keeps one lead and a project one review lead: when that lead exists and has stopped or failed, fold resumes it under its own name and does not use this name; the result then has resumed true and the unused name.
    #[serde(default)]
    pub name: Option<String>,
    /// The area of an area lead. A task worker takes its lead's area, or the area of its tasks' label when the main agent starts it; leave it out for the other roles.
    #[serde(default)]
    pub area: Option<String>,
    /// The tasks a task worker works on, such as T-12. Each must carry the area's label; fold gives the worker the claim on each.
    #[serde(default)]
    pub tasks: Vec<String>,
    /// The proposals a reviewer reviews, such as P-3: one proposal, or two or more related proposals, which fold makes into a review batch of the reviewer's.
    #[serde(default)]
    pub proposals: Vec<String>,
    /// For a reviewer, in place of proposals: the review plan whose open proposals it reviews, such as rp-2. Two or more become one batch; the tasks the plan still waits for leave it.
    #[serde(default)]
    pub plan: Option<String>,
    /// For a reviewer's revised proposals: the scope of the review you choose for some of them, each with its reason, when fold's suggested_scope from get_proposal_diff does not fit. The other proposals follow the suggestion, and the reviewer follows the scope it gets.
    #[serde(default)]
    pub scopes: Vec<super::reviews::ScopeChoiceInput>,
    /// The Claude Code model, such as sonnet, which the worker keeps through its restarts and resumes until a start_worker call names another. Leave it out to keep a resumed lead's earlier model, else for the model of its tasks (a task worker), else the area's model, else the role's model from .fold/config.toml, else fold's default for the role. Task workers whose tasks name different models are refused with task_models_differ.
    #[serde(default)]
    pub model: Option<String>,
    /// What the worker should know beyond its role and its tasks; fold adds it to the worker's first turn.
    #[serde(default)]
    pub instructions: Option<String>,
    /// Whether a task worker's or a reviewer's start waits for a place when the worker limits are full, instead of failing: fold stores the start and gives queued with its position, starts it when a place frees and the resumes fold owes went first, and sends you a notice when it starts or drops because its tasks were claimed, Done or archived meanwhile. A task worker's start that the setup of main refuses (setup_preflight_failed or setup_preflight_pending) waits the same way, until the setup passes or a human lets starts continue. Leave it out to queue a task worker's or a reviewer's start without scopes, except under a limit of 0, which refuses; pass false to be refused instead. True cannot go with scopes.
    #[serde(default)]
    pub queue: Option<bool>,
    /// True puts this start at the head of the queue, before every other waiting start and after the resumes fold owes, for urgent work such as a fix of a red check on main. Only for a start that queues; with queue false or for a lead it is refused with invalid_request.
    #[serde(default)]
    pub priority: bool,
}

#[derive(Debug, Deserialize, JsonSchema)]
#[schemars(crate = "rmcp::schemars")]
pub struct StopWorkerInput {
    /// The worker's agent name, such as web-worker.
    pub name: String,
    /// Park the worker instead of a plain stop, when it waits for your go: a few words on one line (at most 200 characters) on what it waits for, such as "my go after the T-288 migration". While you run, fold keeps its claims from going stale and every view shows it waiting for your go, never stalled; your send_message to it is the go, which resumes it in its own session. The stop is plain only when wait_for, wait_for_tasks and wait_for_ask are all left out; a plain stop of a parked worker ends its park and its waits.
    #[serde(default)]
    pub wait_for: Option<String>,
    /// Park the worker until each of these tasks is Done, such as ["T-12", "T-14"]: 1 to 100 task ids. fold then sends you one message that says so; your send_message to the worker is still the go. A task that is Done already counts at once, and an archived task counts as met. wait_for is optional with it. Leave it out, with wait_for and wait_for_ask, for a plain stop.
    #[serde(default)]
    pub wait_for_tasks: Option<Vec<String>>,
    /// Park the worker until this open ask to the humans is answered or closed, such as "m-50". fold then sends you one message that says so; your send_message to the worker is still the go. With wait_for_tasks, the message comes when both are met. wait_for is optional with it. Leave it out, with wait_for and wait_for_tasks, for a plain stop.
    #[serde(default)]
    pub wait_for_ask: Option<String>,
}

#[derive(Debug, Deserialize, JsonSchema)]
#[schemars(crate = "rmcp::schemars")]
pub struct RestartWorkerInput {
    /// The worker's agent name, such as web-lead. Any role: an area lead, the review lead, a task worker or a reviewer.
    pub name: String,
    /// What the user wants the worker to know in its new session; fold adds it to the first turn and never stores it, except while a queued restart waits.
    #[serde(default)]
    pub instructions: Option<String>,
    /// True lets the restart of a stopped task worker or reviewer wait for a place when the worker limits are full, instead of failing: fold stores it and gives queued with its position, restarts the worker when a place frees and the resumes fold owes went first, and sends you a notice when it restarts, or drops because the worker runs again or its tasks were claimed, Done or archived meanwhile.
    #[serde(default)]
    pub queue: bool,
    /// True puts a queued restart at the head of the queue, before every other waiting start and after the resumes fold owes. It needs queue true, else invalid_request.
    #[serde(default)]
    pub priority: bool,
}

#[derive(Debug, Deserialize, JsonSchema)]
#[schemars(crate = "rmcp::schemars")]
pub struct ListWorkersInput {
    /// True lists the stopped workers too. Leave it out to list only the workers that run or failed, with stopped_count, the number of stopped workers.
    #[serde(default)]
    pub include_stopped: bool,
    /// True gives each area's instructions. Leave it out to give only instructions_chars, their length.
    #[serde(default)]
    pub include_instructions: bool,
    /// True gives the start of each worker's newest hand-off note in handoff.text. Leave it out to give only the note's session, created_at and chars, its length.
    #[serde(default)]
    pub include_handoffs: bool,
    /// Only this area and its workers, such as web, with stopped_count counting its stopped workers. Leave it out for every area.
    #[serde(default)]
    pub area: Option<String>,
    /// Only the workers of this role: main, area_lead, review_lead, task_worker or reviewer, with stopped_count counting its stopped workers. The areas stay listed. Leave it out for every role.
    #[serde(default)]
    pub role: Option<String>,
}

#[derive(Debug, Deserialize, JsonSchema)]
#[schemars(crate = "rmcp::schemars")]
pub struct SetWorkerLimitsInput {
    /// The most task workers that run at once, a whole number with no upper bound; 0 lets none start. Leave it out to keep the limit.
    #[serde(default)]
    pub task_worker: Option<u64>,
    /// The most reviewers that run at once, a whole number with no upper bound; 0 lets none start. Leave it out to keep the limit.
    #[serde(default)]
    pub reviewer: Option<u64>,
    /// The most task workers that run at once in one area, a whole number with no upper bound; 0 lets none start. Leave it out to keep the limit.
    #[serde(default)]
    pub max_per_area: Option<u64>,
    /// True removes the limit of one area, so an area has no limit of its own. Do not combine it with max_per_area.
    #[serde(default)]
    pub clear_max_per_area: bool,
}

#[derive(Debug, Deserialize, JsonSchema)]
#[schemars(crate = "rmcp::schemars")]
pub struct ListAgentsInput {}

#[derive(Debug, Deserialize, JsonSchema)]
#[schemars(crate = "rmcp::schemars")]
pub struct GetActivityInput {
    /// Only the workers of this agent, such as backend. Leave it out for the workers of every agent.
    #[serde(default)]
    pub agent: Option<String>,
}

#[derive(Debug, Deserialize, JsonSchema)]
#[schemars(crate = "rmcp::schemars")]
pub struct WriteHandoffInput {
    /// The hand-off note for your next session, at most 8000 characters: what you are doing, your open decisions and what comes next. Tasks, proposals, reviews and messages stay in fold, so leave them out.
    #[serde(alias = "note")]
    pub text: String,
}

pub fn tools() -> Vec<Tool> {
    vec![
        Tool::new(
            GET_ACTIVITY,
            "Show what each worker is doing: its claims, its live workspaces with their changed files and newest checkpoint, and its open proposals. Give agent to see one agent's workers.",
            schema_for_type::<GetActivityInput>(),
        ),
        Tool::new(
            LIST_AGENTS,
            "List every agent of the project in registration order with its tags, presence (active, idle or offline) and workers, each with its last call, claims and live workspaces.",
            schema_for_type::<ListAgentsInput>(),
        ),
        Tool::new(
            DEFINE_AREA,
            "As the main agent, define an area: a part of the project that one area lead owns through one task label. Give it a profile for its kind of work: instructions, a model, an advisor and MCP servers that its area lead and task workers start with.",
            schema_for_type::<DefineAreaInput>(),
        ),
        Tool::new(
            UPDATE_AREA,
            "As the main agent, change the profile of an area: its instructions, model, advisor and MCP servers. The next start, restart or resume of the area's lead or task workers gets the new profile; a running worker keeps what it started with.",
            schema_for_type::<UpdateAreaInput>(),
        ),
        Tool::new(
            START_WORKER,
            "Start a worker agent that fold runs and supervises: the main agent starts an area lead or the review lead, an area lead starts a task worker for tasks of its area (in the compact team, which list_workers shows as team_mode compact, the main agent also starts the task worker of a task whose area has no lead; review stays with the review lead), the review lead starts a reviewer for one proposal or a group of related proposals. fold gives the new worker its claims in the same step: the implementation claim on each task, or the review claim on the one proposal, or a review batch of two or more. A task or proposal that another running worker holds refuses the start with already_claimed; a stale claim, a claim of a worker that has ended and a task claim of your own agent move to the new worker. A group with a proposal whose task has the human review mark is refused with invalid_request: give that proposal to a reviewer alone. Refused over the worker limits with worker_limit_reached, also with details.reason owed_resume_waits when the free place goes first to a stopped worker that fold resumes for owed work, which details.agent names. A task worker's or reviewer's start waits in the queue instead by default (pass queue false to be refused; a limit of 0 always refuses a start that leaves queue out) and gives queued with its position, and fold starts it when a place frees and tells you; priority true puts it at the head of the queue, after the resumes fold owes. fold runs the [setup] of main's fold-checks.toml before task workers start: while its result is not there yet, a task worker's start with queue false is refused at once with setup_preflight_pending, and while it failed, with setup_preflight_failed until a human runs the setup again with a pass or lets starts continue; a start that queues waits for that instead. An area has one lead and the project one review lead: while it runs, a start is refused with area_has_lead or worker_exists; once it has stopped or failed, a start resumes that lead under its own name, ignores name, runs it with model (or with its earlier requested model when model is left out), and says resumed with its session. A running worker keeps its model until its next restart.",
            schema_for_type::<StartWorkerInput>(),
        ),
        Tool::new(
            STOP_WORKER,
            "Stop a worker that fold runs: its turn is interrupted and its process ends. It keeps its session and its claims, so fold can resume it later. When the worker waits for your go, such as a migration queue you run in order, pass wait_for to park it: fold keeps its claims from going stale while you run, shows it as waiting for your go, and your send_message to it resumes it in its session. Add wait_for_tasks or wait_for_ask, or pass them alone, and fold sends you one message when every named task is Done (or archived) and the ask is answered or closed: then resume the worker with send_message. A resume, a new park or a plain stop drops the waits, and a plain stop (no wait_for, wait_for_tasks or wait_for_ask) of a parked worker also ends its park: the result then has park_ended true. Refused with task_not_found, task_closed (archived, not Done), message_not_found or ask_not_open. These fields also park a worker that has stopped already.",
            schema_for_type::<StopWorkerInput>(),
        ),
        Tool::new(
            LIST_WORKERS,
            "List the areas with their leads, models, advisors and MCP servers, and the workers that run or failed, each with its role, state, bound tasks or proposals, turns, cost, context size, newest hand-off note (its session, time and length; pass include_handoffs true for the start of its text) and, for a worker that had earlier sessions, the newest three of them and their count. A worker whose turns fail also has last_error, Claude Code's error text, and failed_turns, the turns in a row that reached no model; one that cannot reach the model has a hint for the human. A worker whose last turn ended because Claude Code could not reach the model or reached a usage limit, or whose login the API refused, has waits_for, network, usage_limit or login: fold runs that turn again in its session once the cause has passed (for login, once a person gives the account a working token or switches the account), so do not restart or replace it. team_mode is standard (only an area lead starts a task worker) or compact (the main agent may also start the task worker of a task whose area has no lead), which only a human changes in Settings → Agents. knowledge is on when a person turned Knowledge on there, so search_knowledge, record_observation and propose_project_rule work, else off. stopped_count counts the stopped workers; pass include_stopped true to list them, such as to read a finished worker's sessions, and include_instructions true for each area's instructions. queue lists the worker starts that wait for a place, in the order fold runs them, each with waiting_for, why it waits now: next (nothing holds it; the next pass starts it), owed_resume (a resume fold owes the stopped worker owed_agent takes the free place first), setup_of_main (the setup preflight of main runs), setup_of_main_failed (it failed and no human let starts continue), role_limit, area_limit, project_paused, goal_paused (a person paused the goal of one of its tasks; it waits for the goal's resume), drops (its work is taken or has ended, or its start refuses it for a cause of its own such as a task on hold; the next pass drops it), or retry (its last try failed for a cause that passes, or fold cannot read .fold/config.toml; a later pass tries it again). A reviewer that fixes a member of a serial lane on main, after a conflict or failed integration checks once the lane moved, has lane_fix: each proposal with its lane name, position and held reason.",
            schema_for_type::<ListWorkersInput>(),
        ),
        Tool::new(
            SET_WORKER_LIMITS,
            "As the main agent, change how many task workers and reviewers run at once, for example when the user asks for more or fewer agents. Each limit is a whole number with no upper bound, and 0 lets no worker of that role start. The new limits apply to the next start; a running worker is never stopped by a lower limit. Say the new numbers back to the user.",
            schema_for_type::<SetWorkerLimitsInput>(),
        ),
        Tool::new(
            PAUSE_PROJECT,
            "As the main agent, and only when the user asks, pause every agent of the project, for example before the user sleeps or loses power or internet. fold interrupts and stops each worker, keeps its session, starts no worker until resume_project, and freezes the claim leases; approved proposals still integrate and push. Start no work yourself while paused.",
            schema_for_type::<PauseProjectInput>(),
        ),
        Tool::new(
            RESUME_PROJECT,
            "As the main agent, and only when the user asks, end a pause: every unreleased claim gets a full lease, each worker the pause stopped runs again in its own session, and the starts the pause held back run.",
            schema_for_type::<PauseProjectInput>(),
        ),
        Tool::new(
            WRITE_HANDOFF,
            "Store your hand-off note when fold asks for it. As an area lead, the review lead or the supervised main, fold then starts you again with a fresh context whose first turn holds the note and the current fold state. As the main agent of the user's own session, fold restarts nothing: the next main session shows the note at its start, and fold keeps a copy in .fold/main-handoff.md.",
            schema_for_type::<WriteHandoffInput>(),
        ),
        Tool::new(
            RESTART_WORKER,
            "Start a worker again in a new Claude Code session, for example when its session is broken or fold says it stalled: the main agent for a worker of any role, when fold tells it that the worker stalled and otherwise only when the user asks, and a lead for a worker it started (an area lead's task workers, the review lead's reviewers); any other caller is refused with main_agent_required. fold stops a running worker first. The worker keeps its name, claims, tasks, proposals and workers; list_workers shows its newest old session ids in previous_sessions with previous_session_count, and the new session gets the role's first turn. Refused with project_paused while paused and over the worker limits, also when the free place goes first to a worker that fold resumes for owed work (worker_limit_reached with details.reason owed_resume_waits); with queue true the restart of a task worker or reviewer waits instead and gives queued with its position, and fold restarts it when a place frees and tells you; priority true puts that queued restart at the head of the queue, after the resumes fold owes.",
            schema_for_type::<RestartWorkerInput>(),
        ),
        Tool::new(
            GET_NEEDS_YOU,
            "Main agent only: list every item that waits for the user, oldest first, the same items as Needs you in the web app: open asks, permission questions, human reviews, request drafts, ready human tasks, holds, stalls, stale claims, worker and folder problems, project rules that agents proposed and no person decided yet (knowledge_rule, with id K-n: show the user the rule; the user decides it in Requests → Knowledge), goals (id G-n with version: goal_approval, a submitted version that waits for the user's approval in Goals; goal_paused, a goal the user paused, which waits for a person's resume and counts as held; goal_cancelled, a cancelled goal whose open proposals or claims the user still disposes of), and approved proposals or review batches whose integration fold's own step blocks (integration_blocked, with version, run, blocked: fold_failed or check_dir_setup, and batch for a review batch's own run, where id is the member the run is stored on). Each item has its kind, its id, its agent, its age and one line. Call it before you list open items for the user; never repeat such a list from memory.",
            schema_for_type::<GetNeedsYouInput>(),
        ),
    ]
}

fn area_json(area: &AreaRow) -> Value {
    json!({
        "name": area.name.as_str(),
        "label": area.label.as_str(),
        "lead": area.lead.as_ref().map(AgentName::as_str),
        "instructions": area.profile.instructions,
        "model": area.profile.model,
        "advisor": area.profile.advisor,
        "mcp": area.profile.mcp,
        "deny_commands": area.profile.deny_commands,
    })
}

/// `model` is the model the worker last ran with, and `requested_model`, only when set, the model of the latest `start_worker` call that named one, which its next start or resume runs with. A failed worker also names why it failed, and a worker whose turns fail names Claude Code's error.
fn worker_process_json(row: &WorkerProcessRow) -> Value {
    let mut value = json!({
        "name": row.agent.as_str(),
        "role": row.role.as_str(),
        "area": row.area.as_ref().map(AreaName::as_str),
        "state": row.state.as_str(),
        "started_by": row.started_by,
        "model": row.model,
        "tasks": row.tasks.iter().map(ToString::to_string).collect::<Vec<_>>(),
        "proposals": row.proposals.iter().map(ToString::to_string).collect::<Vec<_>>(),
        "turns": row.turns,
        "cost_micro_usd": row.cost_micro_usd,
        "context_tokens": row.context_tokens,
    });
    if let Some(requested) = &row.requested_model {
        value["requested_model"] = json!(requested);
    }
    if let Some(reason) = &row.failed_reason {
        value["failed_reason"] = json!(reason);
    }
    if let Some(error) = &row.last_error {
        value["last_error"] = json!(error);
    }
    if row.failed_turns > 0 {
        value["failed_turns"] = json!(row.failed_turns);
    }
    if turn_errors::model_unreachable(row.failed_turns, row.state) {
        value["hint"] = json!(turn_errors::MODEL_UNREACHABLE_HINT);
    }
    if let Some(reason) = crate::services::agents::waits_for(row) {
        value["waits_for"] = json!(reason.as_str());
    }
    if let Some(park) = &row.park {
        value["parked"] = json!({
            "by": park.by.as_str(),
            "wait_for": park.wait_for,
            "hint": format!("waits for the go of {}: its send_message resumes it in its session", park.by),
        });
        if !park.tasks.is_empty() {
            value["parked"]["wait_for_tasks"] = json!(park.tasks);
        }
        if let Some(ask) = park.ask {
            value["parked"]["wait_for_ask"] = json!(ask);
        }
    }
    value
}

fn ids<T: std::str::FromStr>(texts: &[String], what: &str) -> Result<Vec<T>, FoldError> {
    texts
        .iter()
        .map(|text| {
            text.parse().map_err(|_| {
                FoldError::new(codes::INVALID_ID, format!("{text:?} is not a {what} id"))
            })
        })
        .collect()
}

pub async fn define_area(server: &FoldServer, arguments: &JsonObject) -> Result<Value, FoldError> {
    let input: DefineAreaInput = parse(arguments)?;
    let name = AreaName::parse(&input.name)?;
    let label = LabelName::parse(&input.label)?;
    let profile = AreaProfile::from_request_with_advisor(
        input.instructions,
        input.model,
        input.advisor,
        input.mcp,
        input.deny_commands,
    )?;
    let actor = server.actor().await?;
    let area = server
        .agents
        .define_area(&actor, &name, &label, &profile)
        .await
        .map_err(from_agent)?;
    Ok(json!({ "area": area_json(&area) }))
}

pub async fn update_area(server: &FoldServer, arguments: &JsonObject) -> Result<Value, FoldError> {
    let input: UpdateAreaInput = parse(arguments)?;
    let name = AreaName::parse(&input.name)?;
    let change = AreaProfileChange::from_request_with_advisor(
        AreaProfileRequest {
            instructions: input.instructions,
            model: input.model,
            mcp: input.mcp,
            deny_commands: input.deny_commands,
            clear_instructions: input.clear_instructions,
            clear_model: input.clear_model,
            clear_mcp: input.clear_mcp,
            clear_deny_commands: input.clear_deny_commands,
        },
        input.advisor,
        input.clear_advisor,
    )?;
    let actor = server.actor().await?;
    let area = server
        .agents
        .update_area(&actor, &name, &change)
        .await
        .map_err(from_agent)?;
    Ok(json!({
        "area": area_json(&area),
        "next": "the next start or resume of the area's lead, task workers or the reviewers of its proposals gets this profile; running workers keep theirs",
    }))
}

pub async fn start_worker(server: &FoldServer, arguments: &JsonObject) -> Result<Value, FoldError> {
    let input: StartWorkerInput = parse(arguments)?;
    let role = Role::parse(&input.role).ok_or_else(|| {
        FoldError::new(codes::INVALID_REQUEST, "role is not a worker role")
            .with_hint("pass area_lead, review_lead, task_worker or reviewer")
    })?;
    let request = StartWorker {
        role: Some(role),
        name: input.name.as_deref().map(AgentName::parse).transpose()?,
        area: input.area.as_deref().map(AreaName::parse).transpose()?,
        tasks: ids::<TaskId>(&input.tasks, "task")?,
        proposals: ids::<ProposalId>(&input.proposals, "proposal")?,
        plan: ids::<ReviewPlanId>(input.plan.as_slice(), "review plan")?
            .first()
            .copied(),
        scopes: super::reviews::scope_choices(&input.scopes)?,
        model: input.model,
        instructions: input.instructions,
    };
    let actor = server.actor().await?;
    let assigned = (role == Role::TaskWorker).then(|| request.tasks.clone());
    let outcome = server
        .agents
        .start_or_queue_worker(&actor, request, input.queue, input.priority)
        .await
        .map_err(from_agent)?;
    let mut value = match outcome {
        StartOutcome::Started(started) => started_json(&started),
        StartOutcome::Queued(queued) => queued_json(&queued),
    };
    if let Some(assigned) = assigned.filter(|tasks| !tasks.is_empty()) {
        // The start is done; a failed read of the warning must not report it as refused.
        match server.tasks.overlap_warnings(&assigned).await {
            Ok(warnings) if !warnings.is_empty() => {
                value["overlap"] = super::tasks::overlap_json(&warnings);
                value["overlap_hint"] = json!(super::tasks::OVERLAP_HINT);
            }
            Ok(_) => {}
            Err(error) => tracing::warn!(
                code = super::error::from_task(error).code(),
                "could not read the overlap of a task worker start"
            ),
        }
    }
    Ok(value)
}

/// A start or restart that waits for a place: where it waits, and what comes next.
fn queued_json(queued: &QueuedWorkerStart) -> Value {
    let mut value = json!({
        "queued": true,
        "position": queued.position,
        "role": queued.role.as_str(),
        "area": queued.area.as_ref().map(AreaName::as_str),
        "name": queued.name.as_ref().map(AgentName::as_str),
        "priority": queued.priority,
        "hint": "fold runs it when a place frees, after the resumes it owes, and sends you a notice when it starts or drops; list_workers shows the queue",
    });
    if queued.merged {
        value["merged"] = json!(true);
        value["hint"] = json!(
            "this start joined the waiting start of the same work, which keeps its place and its starter's notices; list_workers shows the queue"
        );
    }
    value
}

fn queue_entry_json(entry: &QueueEntry) -> Value {
    json!({
        "position": entry.position,
        "role": entry.role.as_str(),
        "area": entry.area.as_ref().map(AreaName::as_str),
        "name": entry.name.as_ref().map(AgentName::as_str),
        "tasks": entry.tasks.iter().map(ToString::to_string).collect::<Vec<_>>(),
        "proposals": entry.proposals.iter().map(ToString::to_string).collect::<Vec<_>>(),
        "plan": entry.plan.map(|plan| plan.to_string()),
        "priority": entry.priority,
        "queued_by": entry.queued_by,
        "queued_at": entry.queued_at,
        "waiting_for": entry.waiting_for.as_str(),
        "owed_agent": match &entry.waiting_for {
            WaitingFor::OwedResume { agent, .. } => Some(agent.as_str()),
            _ => None,
        },
    })
}

/// A start that resumed the existing lead says so, with the session fold resumes and the turns the lead has had, because the caller may have asked for a new agent. fold learns only after the result whether that session is gone, so the hint names both outcomes.
fn started_json(started: &StartedWorker) -> Value {
    let worker = &started.worker;
    let mut value = json!({ "worker": worker_process_json(worker) });
    if !started.resumed {
        return value;
    }
    value["resumed"] = json!(true);
    value["session"] = json!(worker.session_id);
    let mut unused = String::new();
    if let Some(name) = &started.unused_name {
        value["unused_name"] = json!(name.as_str());
        unused = format!(", and did not use the name {name}");
    }
    let hint = format!(
        "fold resumed {}, the existing lead (turns so far: {}), in its session, or in a new session with its hand-off note when that session is gone{unused}; message it with send_message or read it with list_workers",
        worker.agent, worker.turns
    );
    value["hint"] = json!(hint);
    value
}

pub async fn restart_worker(
    server: &FoldServer,
    arguments: &JsonObject,
) -> Result<Value, FoldError> {
    let input: RestartWorkerInput = parse(arguments)?;
    let name = AgentName::parse(&input.name)?;
    let actor = server.actor().await?;
    let outcome = server
        .agents
        .restart_or_queue_worker(
            &actor,
            &name,
            input.instructions.as_deref(),
            input.queue,
            input.priority,
        )
        .await
        .map_err(from_agent)?;
    let worker = match outcome {
        RestartOutcome::Restarted(worker) => *worker,
        RestartOutcome::Queued(queued) => return Ok(queued_json(&queued)),
    };
    let mut value = worker_process_json(&worker);
    let previous = server
        .agents
        .previous_sessions()
        .await
        .map_err(from_agent)?
        .remove(&worker.agent)
        .unwrap_or_default();
    add_previous_sessions(&mut value, &previous);
    Ok(json!({ "worker": value }))
}

pub async fn stop_worker(server: &FoldServer, arguments: &JsonObject) -> Result<Value, FoldError> {
    let input: StopWorkerInput = parse(arguments)?;
    let name = AgentName::parse(&input.name)?;
    let actor = server.actor().await?;
    let tasks: Option<Vec<TaskId>> = input
        .wait_for_tasks
        .as_deref()
        .map(|tasks| ids(tasks, "task"))
        .transpose()?;
    let ask: Option<MessageId> = input
        .wait_for_ask
        .as_deref()
        .map(|ask| {
            ask.parse().map_err(|_| {
                FoldError::new(codes::INVALID_ID, format!("{ask:?} is not a message id"))
            })
        })
        .transpose()?;
    if input.wait_for.is_none() && tasks.is_none() && ask.is_none() {
        let stopped = server
            .agents
            .stop_worker(&actor, &name)
            .await
            .map_err(from_agent)?;
        let mut result = json!({ "worker": worker_process_json(&stopped.worker) });
        if stopped.park_ended {
            result["park_ended"] = json!(true);
        }
        return Ok(result);
    }
    let worker = server
        .agents
        .park_worker(
            &actor,
            &name,
            input.wait_for.as_deref(),
            tasks.as_deref(),
            ask,
        )
        .await
        .map_err(from_agent)?;
    Ok(json!({ "worker": worker_process_json(&worker) }))
}

fn limits_json(limits: WorkerLimits) -> Value {
    json!({
        "task_worker": limits.task_worker,
        "reviewer": limits.reviewer,
        "max_per_area": limits.max_per_area,
    })
}

pub async fn set_worker_limits(
    server: &FoldServer,
    arguments: &JsonObject,
) -> Result<Value, FoldError> {
    let input: SetWorkerLimitsInput = parse(arguments)?;
    let change = WorkerLimitsChange::from_request(
        input.task_worker,
        input.reviewer,
        input.max_per_area,
        input.clear_max_per_area,
    )?;
    let actor = server.actor().await?;
    let changed = server
        .agents
        .set_worker_limits(&actor, change)
        .await
        .map_err(from_agent)?;
    Ok(json!({ "limits": limits_json(changed.new), "previous": limits_json(changed.old) }))
}

fn pause_json(state: &PauseState) -> Value {
    json!({
        "paused": state.paused_since.is_some(),
        "paused_since": state.paused_since.map(|at| at.as_millis()),
        "paused_by": state.paused_by,
    })
}

pub async fn pause_project(
    server: &FoldServer,
    arguments: &JsonObject,
) -> Result<Value, FoldError> {
    let _: PauseProjectInput = parse(arguments)?;
    let actor = server.actor().await?;
    let state = server
        .agents
        .pause_project(&actor)
        .await
        .map_err(from_agent)?;
    Ok(pause_json(&state))
}

pub async fn resume_project(
    server: &FoldServer,
    arguments: &JsonObject,
) -> Result<Value, FoldError> {
    let _: PauseProjectInput = parse(arguments)?;
    let actor = server.actor().await?;
    let state = server
        .agents
        .resume_project(&actor)
        .await
        .map_err(from_agent)?;
    Ok(pause_json(&state))
}

pub async fn list_workers(server: &FoldServer, arguments: &JsonObject) -> Result<Value, FoldError> {
    let input: ListWorkersInput = parse(arguments)?;
    let area = input.area.as_deref().map(AreaName::parse).transpose()?;
    let role = input
        .role
        .as_deref()
        .map(|role| {
            Role::parse(role).ok_or_else(|| {
                FoldError::new(codes::INVALID_REQUEST, "role is not a worker role")
                    .with_details([("field", json!("role"))])
                    .with_hint("call list_workers with role main, area_lead, review_lead, task_worker or reviewer, or leave role out")
            })
        })
        .transpose()?;
    let areas = server
        .agents
        .list_areas_in(area.as_ref())
        .await
        .map_err(from_agent)?;
    let workers = server
        .agents
        .list_workers_in(area.as_ref(), role)
        .await
        .map_err(from_agent)?;
    let mut notes = server.agents.latest_handoffs().await.map_err(from_agent)?;
    let mut previous = server
        .agents
        .previous_sessions()
        .await
        .map_err(from_agent)?;
    let config = server.agents.worker_config().await;
    let pause = server.agents.pause_state().await.map_err(from_agent)?;
    let team_mode = server.agents.team_mode().await.map_err(from_agent)?;
    let knowledge = server
        .tasks
        .knowledge_switch()
        .await
        .map_err(super::error::from_task)?;
    let queue = server.agents.queued_starts().await.map_err(from_agent)?;
    let lane_fixes = match &server.reviews {
        Some(reviews) => reviews.lane_fixes().await.map_err(from_review)?,
        None => Vec::new(),
    };
    let mut listed = Vec::with_capacity(workers.len());
    let mut stopped_count = 0;
    for worker in &workers {
        if worker.state == WorkerState::Stopped {
            stopped_count += 1;
            if !input.include_stopped {
                continue;
            }
        }
        let mut value = worker_process_json(worker);
        value["cache_ttl"] = config.as_ref().map_or(Value::Null, |config| {
            json!(config.role(worker.role).cache_ttl.as_str())
        });
        value["handoff"] = notes.remove(&worker.agent).map_or(Value::Null, |note| {
            handoff_json(&note, input.include_handoffs)
        });
        if let Some(sessions) = previous.remove(&worker.agent) {
            add_previous_sessions(&mut value, &sessions);
        }
        if worker.role == Role::Reviewer {
            let fixes: Vec<Value> = lane_fixes
                .iter()
                .filter(|place| worker.proposals.contains(&place.proposal))
                .map(|place| {
                    let mut fix = super::reviews::lane_json(place);
                    fix["proposal"] = json!(place.proposal);
                    fix
                })
                .collect();
            if !fixes.is_empty() {
                value["lane_fix"] = json!(fixes);
            }
        }
        listed.push(value);
    }
    Ok(json!({
        "areas": areas.iter().map(|area| {
            let mut value = area_json(area);
            if !input.include_instructions {
                value["instructions_chars"] = json!(area.profile.instructions.as_deref().map_or(0, |text| text.chars().count()));
                if let Some(fields) = value.as_object_mut() {
                    fields.remove("instructions");
                }
            }
            value
        }).collect::<Vec<_>>(),
        "workers": listed,
        "stopped_count": stopped_count,
        "limits": config.as_ref().map_or(Value::Null, |config| limits_json(config.workers.limits())),
        "pause": pause_json(&pause),
        "team_mode": team_mode.mode.as_str(),
        "knowledge": if knowledge.enabled { "on" } else { "off" },
        "queue": queue.iter().map(queue_entry_json).collect::<Vec<_>>(),
    }))
}

/// How many of a worker's previous sessions an agent sees. Each hand-off refresh adds one, so a long-lived lead gathers many; the HTTP route and the web app list them all.
const PREVIOUS_SESSIONS_SHOWN: usize = 3;

/// Adds the newest [`PREVIOUS_SESSIONS_SHOWN`] sessions the worker left, oldest first, each id naming a Claude Code transcript, and the count of all of them.
fn add_previous_sessions(value: &mut Value, sessions: &[PreviousSessionRow]) {
    let shown = &sessions[sessions.len().saturating_sub(PREVIOUS_SESSIONS_SHOWN)..];
    value["previous_sessions"] = shown
        .iter()
        .map(|session| {
            json!({
                "session": session.session_id,
                "reason": session.reason.as_str(),
                "ended_at": session.ended_at,
            })
        })
        .collect();
    value["previous_session_count"] = json!(sessions.len());
}

/// How much of a hand-off note `list_workers` shows. The whole note goes to the lead's next session; the list only lets the main agent see what each lead was doing.
const HANDOFF_PREVIEW_CHARS: usize = 300;

fn handoff_json(note: &HandoffRow, with_text: bool) -> Value {
    let mut value = json!({
        "session": note.session_id,
        "created_at": note.created_at,
        "chars": note.body.chars().count(),
    });
    if with_text {
        value["text"] = json!(shorten(&note.body, HANDOFF_PREVIEW_CHARS));
    }
    value
}

fn claim_json(claim: &ClaimSummary) -> Value {
    json!({
        "task": claim.task.to_string(),
        "kind": claim.kind.as_str(),
        "acquired_at": claim.acquired_at,
        "renewed_at": claim.renewed_at,
        "stale": claim.stale,
    })
}

fn workspace_json(workspace: &WorkspaceSummary) -> Value {
    json!({
        "ws": workspace.ws.to_string(),
        "task": workspace.task.to_string(),
        "state": workspace.state.as_str(),
        "base": workspace.base.to_string(),
        "changed_files": workspace.changed_files,
        "last_activity_at": workspace.last_activity_at,
        "latest_checkpoint": workspace.latest_checkpoint.map(|id| id.to_string()),
    })
}

fn proposal_json(proposal: &ProposalSummary) -> Value {
    json!({
        "id": proposal.id.to_string(),
        "task": proposal.task.to_string(),
        "title": proposal.title,
        "conflicted": proposal.conflicted,
    })
}

fn worker_json(worker: &WorkerOverview) -> Value {
    json!({
        "name": worker.name.as_str(),
        "last_call_at": worker.last_call_at,
        "activity": worker.activity,
        "claims": worker.claims.iter().map(claim_json).collect::<Vec<_>>(),
        "workspaces": worker.workspaces.iter().map(workspace_json).collect::<Vec<_>>(),
    })
}

fn agent_json(agent: &AgentOverview) -> Value {
    json!({
        "name": agent.name.as_str(),
        "tags": agent.tags.iter().map(Tag::as_str).collect::<Vec<_>>(),
        "presence": agent.presence.as_str(),
        "last_call_at": agent.last_call_at,
        "workers": agent.workers.iter().map(worker_json).collect::<Vec<_>>(),
    })
}

fn activity_json(worker: &WorkerOverview) -> Value {
    json!({
        "worker": worker.name.as_str(),
        "claims": worker.claims.iter().map(claim_json).collect::<Vec<_>>(),
        "workspaces": worker.workspaces.iter().map(workspace_json).collect::<Vec<_>>(),
        "proposals": worker.proposals.iter().map(proposal_json).collect::<Vec<_>>(),
    })
}

pub async fn list_agents(server: &FoldServer, arguments: &JsonObject) -> Result<Value, FoldError> {
    let _: ListAgentsInput = parse(arguments)?;
    let agents = server
        .agents
        .overview(&OverviewFilter::default())
        .await
        .map_err(from_agent)?;
    Ok(json!({ "agents": agents.iter().map(agent_json).collect::<Vec<_>>() }))
}

pub async fn get_activity(server: &FoldServer, arguments: &JsonObject) -> Result<Value, FoldError> {
    let input: GetActivityInput = parse(arguments)?;
    let filter = OverviewFilter {
        agent: input.agent.as_deref().map(AgentName::parse).transpose()?,
        ..OverviewFilter::default()
    };
    let agents = server.agents.overview(&filter).await.map_err(from_agent)?;
    let workers: Vec<Value> = agents
        .iter()
        .flat_map(|agent| agent.workers.iter().map(activity_json))
        .collect();
    Ok(json!({ "workers": workers }))
}

pub async fn write_handoff(
    server: &FoldServer,
    arguments: &JsonObject,
) -> Result<Value, FoldError> {
    let input: WriteHandoffInput = parse(arguments)?;
    let actor = server.actor().await?;
    let session = server.session().await;
    let stored = server
        .agents
        .write_handoff(&actor, &session, &input.text)
        .await
        .map_err(from_agent)?;
    Ok(json!({
        "stored": true,
        "next": match stored {
            HandoffStored::MainNote => MAIN_NOTE_NEXT,
            HandoffStored::Refresh => "end your turn; fold starts you again with a fresh context that reads this note",
        },
    }))
}

#[cfg(test)]
mod tests {
    use fold_core::Timestamp;

    use super::*;

    #[test]
    fn a_usage_limit_line_says_once_that_its_reset_is_unknown() {
        let since = Timestamp::from_millis(5).unwrap();
        let mut item = NeedsYouItem::new(NeedsYouKind::UsageLimit, since);
        item.title =
            Some("The omp login of the model's provider reached a usage limit.".to_owned());
        item.reason = Some(fold_core::turn_waits::limit_wait_hint(false).to_owned());
        assert_eq!(
            needs_you_line(&item).unwrap(),
            format!(
                "The omp login of the model's provider reached a usage limit.: Reset time unknown: {}",
                fold_core::turn_waits::LIMIT_UNKNOWN_RESET_HINT
            )
        );
        item.resets_at = Some(Timestamp::from_millis(9_000).unwrap());
        item.reason = Some(fold_core::turn_waits::limit_wait_hint(true).to_owned());
        assert!(
            !needs_you_line(&item)
                .unwrap()
                .contains("Reset time unknown"),
            "a known reset"
        );
    }

    #[test]
    fn a_human_review_item_names_a_changed_checks_file_only_when_it_changes() {
        let since = Timestamp::from_millis(5).unwrap();
        let mut item = NeedsYouItem::new(NeedsYouKind::HumanReview, since);
        item.proposal = Some(fold_core::ProposalId::from_number(3).unwrap());
        assert!(
            needs_you_json(&item, since)
                .get("changes_checks_file")
                .is_none()
        );
        item.changes_checks_file = true;
        assert_eq!(needs_you_json(&item, since)["changes_checks_file"], true);
    }

    #[test]
    fn a_listed_hand_off_note_shows_its_start_and_its_length() {
        let note = HandoffRow {
            session_id: "s1".to_owned(),
            body: "é".repeat(HANDOFF_PREVIEW_CHARS + 50),
            created_at: Timestamp::from_millis(5).unwrap(),
        };
        let shown = handoff_json(&note, true);
        let text = shown["text"].as_str().unwrap();
        assert_eq!(text.chars().count(), HANDOFF_PREVIEW_CHARS);
        assert!(text.ends_with('…'));
        assert_eq!(shown["chars"], HANDOFF_PREVIEW_CHARS + 50);
        assert_eq!(shown["session"], "s1");
        let short = handoff_json(&note, false);
        assert!(short.get("text").is_none(), "{short}");
        assert_eq!(short["chars"], HANDOFF_PREVIEW_CHARS + 50);
        assert_eq!(short["session"], "s1");
    }

    #[test]
    fn a_blocked_integration_shows_its_version_run_and_reason_and_other_kinds_do_not() {
        use crate::services::reviews::{BlockedIntegration, BlockedReason, BlockedRun};
        let item = NeedsYouItem::integration_blocked(BlockedIntegration {
            proposal: fold_core::ProposalId::from_number(61).unwrap(),
            task: fold_core::TaskId::from_number(9).unwrap(),
            version: 4,
            title: "Migrate the schema".to_owned(),
            batch: None,
            blocked: BlockedRun {
                run: fold_core::CheckRunId::from_number(12).unwrap(),
                reason: BlockedReason::FoldFailed,
                since: Timestamp::from_millis(1_000).unwrap(),
            },
        });
        let shown = needs_you_json(&item, Timestamp::from_millis(31_000).unwrap());
        assert_eq!(shown["kind"], "integration_blocked");
        assert_eq!(shown["id"], "P-61");
        assert_eq!(shown["task"], "T-9");
        assert_eq!(shown["version"], 4);
        assert_eq!(shown["run"], "cr-12");
        assert_eq!(shown["blocked"], "fold_failed");
        assert_eq!(shown["age"], "30s");
        assert!(
            shown["line"]
                .as_str()
                .unwrap()
                .starts_with("Migrate the schema: fold could not run"),
            "{shown}"
        );

        assert!(shown.get("batch").is_none(), "{shown}");
        let of_batch = NeedsYouItem::integration_blocked(BlockedIntegration {
            proposal: fold_core::ProposalId::from_number(62).unwrap(),
            task: fold_core::TaskId::from_number(10).unwrap(),
            version: 2,
            title: "Add the index".to_owned(),
            batch: Some(fold_core::ReviewBatchId::from_number(3).unwrap()),
            blocked: BlockedRun {
                run: fold_core::CheckRunId::from_number(13).unwrap(),
                reason: BlockedReason::FoldFailed,
                since: Timestamp::from_millis(1_000).unwrap(),
            },
        });
        let shown = needs_you_json(&of_batch, Timestamp::from_millis(31_000).unwrap());
        assert_eq!(shown["id"], "P-62");
        assert_eq!(shown["batch"], "rb-3");
        assert_eq!(shown["run"], "cr-13");
        assert!(
            shown["line"]
                .as_str()
                .unwrap()
                .contains("of the review batch"),
            "{shown}"
        );
        let other = NeedsYouItem::new(NeedsYouKind::Hold, Timestamp::from_millis(1_000).unwrap());
        let shown = needs_you_json(&other, Timestamp::from_millis(31_000).unwrap());
        for field in ["version", "batch", "run", "blocked"] {
            assert!(shown.get(field).is_none(), "{field}: {shown}");
        }
    }

    #[test]
    fn a_goal_item_names_the_goal_and_its_version() {
        let mut item = NeedsYouItem::new(
            NeedsYouKind::GoalApproval,
            Timestamp::from_millis(1_000).unwrap(),
        );
        item.goal = "G-2".parse().ok();
        item.version = Some(3);
        item.title = Some("Reports load in a second".to_owned());
        item.reason = Some("it replaces the active v2".to_owned());
        let shown = needs_you_json(&item, Timestamp::from_millis(61_000).unwrap());
        assert_eq!(
            shown,
            json!({
                "kind": "goal_approval",
                "id": "G-2",
                "version": 3,
                "age": "1m",
                "line": "Reports load in a second: it replaces the active v2",
            })
        );
    }
}

#[derive(Debug, Deserialize, JsonSchema)]
#[schemars(crate = "rmcp::schemars")]
pub struct GetNeedsYouInput {}

pub async fn get_needs_you(
    server: &FoldServer,
    arguments: &JsonObject,
) -> Result<Value, FoldError> {
    let _: GetNeedsYouInput = parse(arguments)?;
    let actor = server.actor().await?;
    let project = server.project()?;
    let items = project
        .needs_you_for(&actor, server.notify.as_ref())
        .await?;
    let now = project.clock.now();
    let people: Vec<Value> = by_person(&items, now)
        .iter()
        .map(|group| {
            json!({
                "human": group.human.as_ref().map_or("anyone", HumanName::as_str),
                "items": group.items,
                "new": group.new,
                "oldest": age(group.oldest, now),
            })
        })
        .collect();
    Ok(json!({
        "items": items.iter().map(|item| needs_you_json(item, now)).collect::<Vec<_>>(),
        "people": people,
    }))
}

/// The longest `line` of a Needs you item in the main agent's list.
const NEEDS_YOU_LINE: usize = 120;

/// One item, compact: its kind, the public id a person answers it by, the agent it is about, the version, batch, run and reason of a blocked integration, the folder and code of a failed cleanup, its age and one line; a field the item does not have is left out.
fn needs_you_json(item: &NeedsYouItem, now: Timestamp) -> Value {
    let mut object = serde_json::Map::new();
    object.insert("kind".into(), json!(item.kind.as_str()));
    if let Some(provider) = &item.provider {
        object.insert("provider".into(), json!(provider));
    }
    if let Some(id) = needs_you_id(item) {
        object.insert("id".into(), json!(id));
    }
    if let Some((message, thread)) = item.message
        && message != thread
    {
        object.insert("thread".into(), json!(thread.to_string()));
    }
    if !item.later_asks.is_empty() {
        let later: Vec<String> = item.later_asks.iter().map(ToString::to_string).collect();
        object.insert("later_asks".into(), json!(later));
    }
    match (&item.human, item.humans.as_slice()) {
        (Some(human), _) => {
            object.insert("for".into(), json!([human.as_str()]));
        }
        (None, []) => {}
        (None, humans) => {
            let names: Vec<&str> = humans.iter().map(HumanName::as_str).collect();
            object.insert("for".into(), json!(names));
        }
    }
    if let Some(agent) = item.agent.as_ref().or(item.agents.first()) {
        object.insert("agent".into(), json!(agent.as_str()));
    }
    if item.agents.len() > 1 {
        let agents: Vec<&str> = item.agents.iter().map(AgentName::as_str).collect();
        object.insert("agents".into(), json!(agents));
    }
    if let (Some(task), true) = (
        item.task,
        needs_you_id(item) != item.task.map(|t| t.to_string()),
    ) {
        object.insert("task".into(), json!(task.to_string()));
    }
    if let Some(version) = item.version {
        object.insert("version".into(), json!(version));
    }
    if let Some(batch) = item.batch {
        object.insert("batch".into(), json!(batch.to_string()));
    }
    if let Some(run) = item.run {
        object.insert("run".into(), json!(run.to_string()));
    }
    if let Some(blocked) = item.blocked {
        object.insert("blocked".into(), json!(blocked.as_str()));
    }
    if let Some(folder) = &item.folder {
        object.insert("folder".into(), json!(folder));
    }
    if let Some(code) = item.code {
        object.insert("code".into(), json!(code));
    }
    object.insert("age".into(), json!(age(item.since, now)));
    if item.changes_checks_file {
        object.insert("changes_checks_file".into(), json!(true));
    }
    if let Some(line) = needs_you_line(item) {
        object.insert("line".into(), json!(shorten(&line, NEEDS_YOU_LINE)));
    }
    Value::Object(object)
}

/// The id a person answers the item by: the ask's message, the permission question, the proposal of a review, the request of a draft, the proposed rule, the goal, else the task.
fn needs_you_id(item: &NeedsYouItem) -> Option<String> {
    if let Some((message, _)) = item.message {
        return Some(message.to_string());
    }
    if let Some(question) = item.question {
        return Some(question.to_string());
    }
    if let Some(proposal) = item.proposal {
        return Some(proposal.to_string());
    }
    if let Some(request) = item.request {
        return Some(request.to_string());
    }
    if let Some(entry) = item.knowledge {
        return Some(entry.to_string());
    }
    if let Some(goal) = item.goal {
        return Some(goal.to_string());
    }
    item.task.map(|task| task.to_string())
}

fn needs_you_line(item: &NeedsYouItem) -> Option<String> {
    if let Some(line) = &item.first_line {
        return Some(line.clone());
    }
    if let Some(tool) = &item.tool {
        return Some(match &item.title {
            Some(call) => format!("asks to use {tool}: {call}"),
            None => format!("asks to use {tool}"),
        });
    }
    // The hint of a usage limit without a reset leaves the words out, so a line that also shows the limit says them once.
    let unknown_reset;
    let reason = match &item.reason {
        Some(reason)
            if item.kind == NeedsYouKind::UsageLimit
                && item.reset.is_none()
                && item.resets_at.is_none() =>
        {
            unknown_reset = format!("{}: {reason}", fold_core::recovery::RESET_UNKNOWN);
            Some(&unknown_reset)
        }
        reason => reason.as_ref(),
    };
    match (&item.title, reason) {
        (Some(title), Some(reason)) => Some(format!("{title}: {reason}")),
        (Some(line), None) | (None, Some(line)) => Some(line.clone()),
        (None, None) => (!item.paths.is_empty()).then(|| item.paths.join(", ")),
    }
}

/// How long an item has waited: seconds under a minute, minutes under an hour, hours under two days, else days, such as `40s`, `12m`, `30h` or `2d`.
fn age(since: Timestamp, now: Timestamp) -> String {
    let seconds = (now.as_millis() - since.as_millis()).max(0) / 1000;
    match seconds {
        0..60 => format!("{seconds}s"),
        60..3600 => format!("{}m", seconds / 60),
        3600..172_800 => format!("{}h", seconds / 3600),
        _ => format!("{}d", seconds / 86_400),
    }
}

/// The parts of the main agent's footer that count the items of [`get_needs_you`] from one read of the list: `questions for the user`, `wait for the user` for the other items and `held` for the holds. Every other agent counts none, without reading the list.
pub struct NeedsYouFooter {
    agents: AgentService,
    project: std::sync::Weak<crate::projects::ProjectHandle>,
    notify: Option<crate::services::projects::notify::NotifySettings>,
}

impl NeedsYouFooter {
    pub fn new(
        agents: AgentService,
        project: std::sync::Weak<crate::projects::ProjectHandle>,
        notify: Option<crate::services::projects::notify::NotifySettings>,
    ) -> Self {
        Self {
            agents,
            project,
            notify,
        }
    }

    async fn waiting(&self, session: &SessionContext) -> Result<FooterCounts, FoldError> {
        let Some(project) = self.project.upgrade() else {
            return Ok(FooterCounts::default());
        };
        let actor = self.agents.actor(session).await.map_err(from_agent)?;
        let standing = fold_store::agents::standing_of(project.store.read(), &actor)
            .await
            .map_err(crate::services::error::from_store)?;
        if !standing.is_main_agent() {
            return Ok(FooterCounts::default());
        }
        let items = project.needs_you_for(&actor, self.notify.as_ref()).await?;
        Ok(needs_you_counts(&items))
    }
}

/// The footer counts of the main agent's items, one part for each [`NeedsYouGroup`].
fn needs_you_counts(items: &[NeedsYouItem]) -> FooterCounts {
    let count = |group: NeedsYouGroup| {
        let n = items
            .iter()
            .filter(|item| item.kind.group() == group)
            .count();
        u64::try_from(n).unwrap_or(u64::MAX)
    };
    FooterCounts::default()
        .with(FooterPart::QuestionsForUser, count(NeedsYouGroup::Question))
        .with(FooterPart::WaitForUser, count(NeedsYouGroup::Waiting))
        .with(FooterPart::Held, count(NeedsYouGroup::Held))
}

impl FooterSource for NeedsYouFooter {
    fn count<'a>(
        &'a self,
        session: &'a SessionContext,
    ) -> Pin<Box<dyn Future<Output = FooterCounts> + Send + 'a>> {
        Box::pin(async move {
            if session.agent.is_none() {
                return FooterCounts::default();
            }
            match self.waiting(session).await {
                Ok(counts) => counts,
                Err(error) => {
                    tracing::warn!(
                        code = error.code(),
                        "could not count the items that wait for the user"
                    );
                    FooterCounts::default()
                }
            }
        })
    }
}
