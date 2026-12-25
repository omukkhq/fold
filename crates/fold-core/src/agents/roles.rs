use serde::{Deserialize, Serialize};

use crate::agents::{AgentName, AreaName};
use crate::error::{FoldError, codes};
use crate::ids::{ProposalId, RequestId, ReviewBatchId, ReviewPlanId, TaskId};
use crate::tasks::{LabelName, define_names};

mod answers;
mod deny;
mod handoff;
mod message_start;
mod model;
mod owed;
mod profile;
mod since_note;
mod update;

pub use answers::{
    PermissionAnswer, PermissionBehavior, ask_answer_turn, permission_answer_turn,
    permission_wait_over,
};
pub use deny::denied_command;
pub use handoff::{
    DEFAULT_HANDOFF_LARGE_PERCENT, DEFAULT_HANDOFF_LARGE_WINDOW, DEFAULT_HANDOFF_SMALL_PERCENT,
    HANDOFF_REQUEST, HANDOFF_TURNS, HandoffAt, HandoffChange, MAIN_HANDOFF_NOTE, MAX_HANDOFF_CHARS,
    RUNTIME_HANDOFF_REQUEST, RefreshFacts, SUMMARY_ITEMS, SummaryProposal, SummaryTask,
    UPGRADE_HANDOFF_REQUEST, check_handoff, default_handoff_percent, handoff_due, handoff_overdue,
    handoff_reask_due, refresh_turn,
};
pub use message_start::{BoundTask, MessageStart, MessageStartFacts, message_start};
pub use model::{
    DEFAULT_LEAD_MODEL, DEFAULT_TASK_WORKER_MODEL, default_model, model_of_tasks, resolve_model,
    same_model, task_models_differ,
};
pub use owed::{
    OWED_RESUME_AREA, OWED_RESUME_WAITS, OwedResume, check_owed_first, owed_ahead,
    owed_resume_area, owed_resume_hint, waits_for_place,
};
pub use profile::{
    AreaProfile, AreaProfileChange, AreaProfileRequest, FieldChange, MAX_AREA_INSTRUCTIONS_CHARS,
    MAX_DENY_RULE_CHARS, ServerGain, area_prompt, check_deny_rules, merged_deny_rules, server_gain,
};
pub use since_note::{
    MAX_SINCE_NOTE_MESSAGE_CHARS, MAX_SINCE_NOTE_MESSAGES_CHARS, SinceNote, SinceNoteChange,
    SinceNoteText, main_sees_change, since_note_text,
};
pub use update::{needs_update_note, reload_note, session_fingerprint, update_note};

define_names!(
    /// The kinds of worker agent fold starts and supervises. The main agent is usually the user's own interactive session, which has no role; a project whose `[main] supervised` setting is on has fold run it as the worker of role `main` instead, so it works with nobody at a terminal.
    #[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord, Serialize, Deserialize)]
    #[serde(rename_all = "snake_case")]
    pub enum Role {
        AreaLead = "area_lead",
        ReviewLead = "review_lead",
        TaskWorker = "task_worker",
        Reviewer = "reviewer",
        Main = "main",
    }
);

impl Role {
    /// A lead or the supervised main lives until someone stops it; a task worker or reviewer is bound to its work and stops when it is done or idle.
    pub fn is_long_lived(self) -> bool {
        matches!(self, Role::AreaLead | Role::ReviewLead | Role::Main)
    }

    /// Leads keep long gaps between turns, so their prompt cache lives an hour. A task worker and a reviewer each work in one short burst with no gap of five minutes, so the hour would cost more than it saves; a project whose checks run long can set `cache_ttl = "1h"` for its reviewers.
    pub fn default_cache_ttl(self) -> CacheTtl {
        match self {
            Role::TaskWorker | Role::Reviewer => CacheTtl::FiveMinutes,
            Role::AreaLead | Role::ReviewLead | Role::Main => CacheTtl::OneHour,
        }
    }

    /// The name of the skill that holds the steps of the role, which the role's prompt tells it to load. The supervised main loads the skill of the interactive main agent.
    pub fn skill(self) -> &'static str {
        match self {
            Role::AreaLead => "fold-area-lead",
            Role::ReviewLead => "fold-review-lead",
            Role::TaskWorker => "fold-task-worker",
            Role::Reviewer => "fold-reviewer",
            Role::Main => "fold-main",
        }
    }

    /// The prompt that ships with fold: the role's text followed by the shared rules and the practices. A project replaces the role's text with `.fold/roles/<role>.md`; [`with_shared_rules`] then adds the shared rules and the practices again.
    pub fn prompt(self) -> &'static str {
        match self {
            Role::AreaLead => concat!(
                include_str!("roles/area_lead.md"),
                "\n",
                include_str!("roles/shared.md"),
                "\n",
                include_str!("roles/practices.md")
            ),
            Role::ReviewLead => concat!(
                include_str!("roles/review_lead.md"),
                "\n",
                include_str!("roles/shared.md"),
                "\n",
                include_str!("roles/practices.md")
            ),
            Role::TaskWorker => concat!(
                include_str!("roles/task_worker.md"),
                "\n",
                include_str!("roles/shared.md"),
                "\n",
                include_str!("roles/practices.md")
            ),
            Role::Reviewer => concat!(
                include_str!("roles/reviewer.md"),
                "\n",
                include_str!("roles/shared.md"),
                "\n",
                include_str!("roles/practices.md")
            ),
            Role::Main => concat!(
                include_str!("roles/main.md"),
                "\n",
                include_str!("roles/main_supervised.md"),
                "\n",
                include_str!("roles/shared.md"),
                "\n",
                include_str!("roles/practices.md")
            ),
        }
    }

    /// The role text of a project's `.fold/roles/<role>.md` with what fold adds to it: the shared rules and the practices, and for the supervised main first the rules of a main agent without a terminal, which the project's `main.md` was written for an interactive session without.
    pub fn with_own_text(self, role_text: &str) -> String {
        match self {
            Role::Main => {
                let mut text = role_text.to_owned();
                if !text.ends_with('\n') {
                    text.push('\n');
                }
                text.push('\n');
                text.push_str(include_str!("roles/main_supervised.md"));
                with_shared_rules(&text)
            }
            Role::AreaLead | Role::ReviewLead | Role::TaskWorker | Role::Reviewer => {
                with_shared_rules(role_text)
            }
        }
    }
}

/// The prompt file a launch of `role` writes: the project's own role text with what fold adds to it when the project has `.fold/roles/<role>.md`, else the shipped prompt, then the instructions of the worker's area when it has some. `fld doctor context` measures the same text.
pub fn launch_prompt(
    role: Role,
    own_text: Option<&str>,
    area: Option<(&AreaName, &str)>,
) -> String {
    let role_prompt = match own_text {
        Some(text) => role.with_own_text(text),
        None => role.prompt().to_owned(),
    };
    match area {
        None => role_prompt,
        Some((area, instructions)) => area_prompt(&role_prompt, area, instructions),
    }
}

/// The authority and recovery rules followed by the default engineering practices, which every agent prompt ends with, the main agent's and the workers' alike, whether the role text ships with fold or comes from a project file.
pub fn shared_prompt() -> &'static str {
    concat!(
        include_str!("roles/shared.md"),
        "\n",
        include_str!("roles/practices.md")
    )
}

/// A project's own role text followed by the shared rules and the practices, so an override never drops them. The daemon (workers) and `fld claude` (main agent) both build their override prompts here.
pub fn with_shared_rules(role_text: &str) -> String {
    let mut prompt = role_text.to_owned();
    if !prompt.ends_with('\n') {
        prompt.push('\n');
    }
    prompt.push('\n');
    prompt.push_str(shared_prompt());
    prompt
}

/// The prompt that ships with fold for the main agent, which `fld claude` appends to the system prompt of the user's session; a project replaces the role text with `.fold/roles/main.md`, and the shared rules and the practices follow it either way. It stands apart from [`Role`] because fold neither starts nor supervises the interactive main agent; [`Role::Main`] is the supervised one.
pub fn main_prompt() -> &'static str {
    concat!(
        include_str!("roles/main.md"),
        "\n",
        include_str!("roles/shared.md"),
        "\n",
        include_str!("roles/practices.md")
    )
}

define_names!(
    /// The value of `CLAUDE_CODE_PROMPT_CACHE_TTL` and `CLAUDE_CODE_SUBAGENT_PROMPT_CACHE_TTL`. Claude Code writes the cache into the `ephemeral_1h` or `ephemeral_5m` bucket accordingly.
    #[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
    pub enum CacheTtl {
        #[serde(rename = "1h")]
        OneHour = "1h",
        #[serde(rename = "5m")]
        FiveMinutes = "5m",
    }
);

define_names!(
    /// The supervised process of a worker agent. `Starting` lasts until Claude Code reports its session; `Idle` is between turns; `Stopped` and `Failed` keep the session so the worker can be resumed.
    #[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
    pub enum WorkerState {
        Starting = "starting",
        Working = "working",
        Idle = "idle",
        Stopping = "stopping",
        Stopped = "stopped",
        Failed = "failed",
    }
);

impl WorkerState {
    /// A process exists or is about to: it counts against the worker limits.
    pub fn is_running(self) -> bool {
        !matches!(self, WorkerState::Stopped | WorkerState::Failed)
    }
}

/// The `worker.failed` reason of a worker whose fold MCP server did not connect, so its session has no fold tool.
pub const MCP_UNAVAILABLE: &str = "mcp_unavailable";

/// The `worker.failed` reason of a worker whose MCP configuration would start an fld binary that is not there.
pub const FLD_MISSING: &str = "fld_missing";

/// The `worker.failed` reason of a worker whose `claude` the daemon did not find on the `PATH` it gives workers. The daemon reads that `PATH` from the user's login shell once at its start, so a restart is what makes a newly installed Claude Code or a changed shell file count.
pub const CLAUDE_NOT_FOUND: &str = "claude_not_found";

/// The `worker.failed` reason of a Claude Code worker that reported another permission mode than the `auto` mode fold starts it with. In another mode each edit waits for a person, so fold stops the worker at its turn's start instead. Claude Code falls back so when it runs as the child of another Claude Code session, or when the user's settings or account turn auto mode off.
pub const CLAUDE_PERMISSION_MODE: &str = "claude_permission_mode";

/// The `worker.failed` reason of a worker whose files fold could not write because the disk or the user's quota is full. Any other write error of those files fails it with [`FILES`].
pub const DISK_FULL: &str = "disk_full";

/// The `worker.failed` reason of a worker whose files fold could not write for any cause but a full disk.
pub const FILES: &str = "files";

/// What a person does about a worker that failed with [`DISK_FULL`] or [`FILES`]; `None` for any other reason. fold keeps the start of a queued worker that failed so in the queue and tries it again once it can write a file in the workers' folder, until repeated failed launches stop the tries until a person starts or queues a worker. A worker that failed so outside the queue, such as a lead or a resume, starts again only through a restart.
pub fn files_hint(reason: &str) -> Option<&'static str> {
    match reason {
        DISK_FULL => Some(
            "the disk or the quota that holds the project is full: free space on the host. fold tries the queued worker starts again by itself once it can write their files, and after repeated failed launches only once a person starts or queues a worker; restart a worker that failed outside the queue",
        ),
        FILES => Some(
            "fold could not write the worker's files in .fold/workers: check that folder's permissions and free space on the host. fold tries the queued worker starts again by itself once it can write there, and after repeated failed launches only once a person starts or queues a worker; restart a worker that failed outside the queue",
        ),
        _ => None,
    }
}

/// The `worker.failed` reason of an omp reviewer whose `omp --version` is not a release at or above the oldest omp fold supports.
pub const OMP_UNSUPPORTED: &str = "omp_unsupported";

/// The `worker.failed` reason of an omp worker whose adapter refused what omp sent, or could not answer it. The row's last error names the last frame and its tool, and omp's own error output is in `omp-stderr.log` in the worker's folder.
pub const OMP_PROTOCOL: &str = "omp_protocol";

/// A worker that failed for `reason` cannot reach fold, cannot run Claude Code or cannot run it in auto mode, and starting it again fails the same way until the daemon starts again. Such a worker keeps its claims, as in a pause, and a daemon start resumes it in its own session: its cause lies outside the agent, and a start of the installed fld, which reads the shell's `PATH` again, removes it.
pub fn needs_restart(reason: &str) -> bool {
    reason == MCP_UNAVAILABLE
        || reason == FLD_MISSING
        || reason == CLAUDE_NOT_FOUND
        || reason == CLAUDE_PERMISSION_MODE
}

/// What a human does about a failure that [`needs_restart`] accepts, or about a worker that could not start with the project's account; `None` for any other reason.
pub fn restart_hint(reason: &str) -> Option<&'static str> {
    match reason {
        codes::ACCOUNT_NOT_FOUND | codes::ACCOUNTS_IO => Some(
            "the project's account is missing or its token cannot be read: run `fld account add <name>` (or `fld account update <name>`) with the token on stdin, or choose another account with `fld account use <name>` or in the project's Settings, or sign in with `claude login` and run `fld account use default`, then message the worker to resume it in its session",
        ),
        codes::ACCOUNT_RUNTIME_MISMATCH => Some(
            "the project's account for the role's provider has no login of the role's harness: add that login to the account on the host (`fld account login <name>` for Claude Code, with `--provider <provider> --runtime omp` for omp) or select default (the harness's own login) in Settings → Accounts, then message the worker to resume it",
        ),
        codes::OMP_ROUTE_CHANGED => Some(
            "omp now sends this assignment's model to another API or address than at its first launch: check omp's login and model for the provider; when the new destination is expected, stop this worker so that its lead starts a new one, which records the new destination",
        ),
        codes::OMP_MODEL_NOT_LISTED => Some(
            "omp lists no such model for the selected login: choose a model that `omp models` lists in Settings → Agents, then message the worker to resume it",
        ),
        codes::OMP_EFFORT_NOT_LISTED => Some(
            "omp does not run the role's model at the role's effort for the selected login: choose an effort that `omp models` lists for the model, or another model, in Settings → Agents, then message the worker to resume it",
        ),
        OMP_PROTOCOL => Some(
            "fold's omp adapter refused what omp sent: read the worker's last error and omp-stderr.log in its folder, then message the worker to resume it in its session, or restart it in a new session",
        ),
        OMP_UNSUPPORTED => Some(
            "install omp 19.8.2 or later on the host PATH, then message the worker to resume it",
        ),
        MCP_UNAVAILABLE => Some("run `fld restart`; the daemon then resumes the worker"),
        FLD_MISSING => Some(
            "install fld and run `fld restart`; the daemon then resumes the worker, or an agent resumes it with `resume_worker`",
        ),
        CLAUDE_PERMISSION_MODE => Some(
            "Claude Code did not run the worker in auto mode: check that `claude --permission-mode auto` works for the host's login and that no Claude Code setting turns auto mode off, then run `fld restart` from a terminal outside any Claude Code session; the daemon then resumes the worker",
        ),
        CLAUDE_NOT_FOUND => Some(
            "install Claude Code or add its folder to PATH in your shell's startup files, then run `fld restart`; the daemon then resumes the worker, and `fld doctor` shows where it looks for claude",
        ),
        _ => None,
    }
}

/// A model or MCP server name goes on Claude Code's command line or into its configuration, so it cannot look like an option or hold a control character or a space.
pub fn is_command_word(text: &str) -> bool {
    !text.is_empty()
        && text.len() <= 128
        && !text.starts_with('-')
        && !text.chars().any(|c| c.is_control() || c.is_whitespace())
}

/// Refuses a model name that [`is_command_word`] refuses.
pub fn check_model(model: &str) -> Result<(), FoldError> {
    if is_command_word(model) {
        Ok(())
    } else {
        Err(FoldError::new(
            codes::INVALID_REQUEST,
            "a model is a Claude Code model name or alias without spaces, such as sonnet",
        )
        .with_hint("pass a model such as sonnet or opus, or leave it out"))
    }
}

/// The `[workers]` limits of a project, counted over the short-lived workers whose process is running. The long-lived leads are outside them, so a full limit never holds back the plan of an area or the review of the project.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct WorkerLimits {
    pub task_worker: u64,
    pub reviewer: u64,
    /// `None`: an area has no limit of its own.
    pub max_per_area: Option<u64>,
}

impl WorkerLimits {
    /// The limit of `role`, `None` for a long-lived role: the leads and the supervised main.
    pub fn of(self, role: Role) -> Option<u64> {
        match role {
            Role::TaskWorker => Some(self.task_worker),
            Role::Reviewer => Some(self.reviewer),
            Role::AreaLead | Role::ReviewLead | Role::Main => None,
        }
    }
}

/// What a change does to `max_per_area`.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub enum AreaLimitChange {
    #[default]
    Keep,
    Set(u64),
    Clear,
}

/// A request to change the `[workers]` limits: a limit left out stays as it is.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct WorkerLimitsChange {
    pub task_worker: Option<u64>,
    pub reviewer: Option<u64>,
    pub max_per_area: AreaLimitChange,
}

impl WorkerLimitsChange {
    /// The change a request asks for; a value together with a clear of the same limit is refused.
    pub fn from_request(
        task_worker: Option<u64>,
        reviewer: Option<u64>,
        max_per_area: Option<u64>,
        clear_max_per_area: bool,
    ) -> Result<Self, FoldError> {
        let max_per_area = match (max_per_area, clear_max_per_area) {
            (Some(_), true) => {
                return Err(FoldError::new(
                    codes::INVALID_REQUEST,
                    "max_per_area and clear_max_per_area cannot be combined",
                )
                .with_hint(
                    "pass max_per_area to set the limit, or clear_max_per_area to remove it",
                ));
            }
            (Some(limit), false) => AreaLimitChange::Set(limit),
            (None, true) => AreaLimitChange::Clear,
            (None, false) => AreaLimitChange::Keep,
        };
        Ok(Self {
            task_worker,
            reviewer,
            max_per_area,
        })
    }

    /// Refuses a change that sets nothing. A limit has no upper bound, because how many workers a machine and a token budget carry is the user's choice, and a limit of 0 lets no worker of that role start.
    pub fn check(&self) -> Result<(), FoldError> {
        if self.task_worker.is_none()
            && self.reviewer.is_none()
            && self.max_per_area == AreaLimitChange::Keep
        {
            return Err(FoldError::new(
                codes::INVALID_REQUEST,
                "set_worker_limits needs at least one limit",
            )
            .with_hint("pass task_worker, reviewer, max_per_area or clear_max_per_area"));
        }
        Ok(())
    }

    /// The limits after the change.
    pub fn apply(&self, limits: WorkerLimits) -> WorkerLimits {
        WorkerLimits {
            task_worker: self.task_worker.unwrap_or(limits.task_worker),
            reviewer: self.reviewer.unwrap_or(limits.reviewer),
            max_per_area: match self.max_per_area {
                AreaLimitChange::Keep => limits.max_per_area,
                AreaLimitChange::Set(value) => Some(value),
                AreaLimitChange::Clear => None,
            },
        }
    }
}

/// Whether a limit of 0 applies to a start: `max`, the limit of its role, or the area limit for a start with an area. No stop frees a place under it.
fn zero_limit_applies(limits: WorkerLimits, max: u64, in_area: Option<(&AreaName, u64)>) -> bool {
    max == 0 || (in_area.is_some() && limits.max_per_area == Some(0))
}

/// Refuses one more running worker of `role` when its role or its area is full. `running` counts the running workers of `role`, and `in_area` is the worker's area with the running workers of `role` in it, `None` for a worker without an area. A lead is never refused. When both are full the refusal names the role limit, except that a limit of 0 comes before a limit that is only full, because no stop frees a place under it.
pub fn check_limits(
    limits: WorkerLimits,
    role: Role,
    running: u64,
    in_area: Option<(&AreaName, u64)>,
) -> Result<(), FoldError> {
    let Some(max) = limits.of(role) else {
        return Ok(());
    };
    let area = in_area.zip(limits.max_per_area);
    if running >= max && (max == 0 || !zero_limit_applies(limits, max, in_area)) {
        // A limit of 0 frees no place when a worker stops, so only raising it helps.
        let (message, hint) = if max == 0 {
            (
                format!("the {role} limit is 0, so no worker of role {role} starts"),
                format!(
                    "ask the main agent or a human to raise the {role} limit with set_worker_limits"
                ),
            )
        } else {
            (
                format!("the project already runs {running} workers of role {role}, its limit"),
                format!(
                    "the {role} limit is {max}: wait until a {role} stops, stop one with stop_worker, or ask the main agent or a human to raise it with set_worker_limits"
                ),
            )
        };
        return Err(FoldError::new(codes::WORKER_LIMIT_REACHED, message)
            .with_details([
                ("role", serde_json::json!(role.as_str())),
                ("max", serde_json::json!(max)),
            ])
            .with_hint(hint));
    }
    if let Some(((area, count), max)) = area
        && count >= max
    {
        let (message, hint) = if max == 0 {
            (
                format!("the limit of area {area} is 0, so no worker of role {role} starts there"),
                "ask the main agent or a human to raise max_per_area with set_worker_limits"
                    .to_owned(),
            )
        } else {
            (
                format!("area {area} already runs {count} workers of role {role}, its limit"),
                format!(
                    "the limit of area {area} is {max}: wait until a {role} of the area stops, stop one with stop_worker, or ask the main agent or a human to raise it with set_worker_limits"
                ),
            )
        };
        return Err(FoldError::new(codes::WORKER_LIMIT_REACHED, message)
            .with_details([
                ("role", serde_json::json!(role.as_str())),
                ("area", serde_json::json!(area.as_str())),
                ("max_per_area", serde_json::json!(max)),
            ])
            .with_hint(hint));
    }
    Ok(())
}

/// The first task of `tasks` that does not carry `label`, each task given with its labels.
pub fn outside_area(label: &LabelName, tasks: &[(TaskId, Vec<LabelName>)]) -> Option<TaskId> {
    tasks
        .iter()
        .find(|(_, labels)| !labels.contains(label))
        .map(|(task, _)| *task)
}

/// The name fold gives a worker started without one: `<area>-lead`, `review-lead`, `<area>-worker` or `reviewer`, with `-<n>` from the second name on. The area part is shortened so the name fits the agent name limit.
pub fn default_worker_name(role: Role, area: Option<&AreaName>, attempt: u32) -> Option<AgentName> {
    let suffix = match attempt {
        0 | 1 => String::new(),
        n => format!("-{n}"),
    };
    let (prefix, base) = match (role, area) {
        (Role::AreaLead, Some(area)) => (Some(area.as_str()), "lead"),
        (Role::TaskWorker, Some(area)) => (Some(area.as_str()), "worker"),
        (Role::AreaLead, None) => (None, "area-lead"),
        (Role::TaskWorker, None) => (None, "task-worker"),
        (Role::ReviewLead, _) => (None, "review-lead"),
        (Role::Reviewer, _) => (None, "reviewer"),
        (Role::Main, _) => (None, crate::agents::MAIN_TAG),
    };
    let tail = format!("{base}{suffix}");
    let name = match prefix {
        Some(prefix) => {
            let room = crate::agents::MAX_NAME_LEN.saturating_sub(tail.len() + 1);
            let prefix: String = prefix.chars().take(room).collect();
            let prefix = prefix.trim_end_matches(['-', '_']);
            format!("{prefix}-{tail}")
        }
        None => tail,
    };
    AgentName::parse(&name).ok()
}

/// A version 4 UUID from 16 random bytes, the `--session-id` fold gives Claude Code. The daemon draws the bytes, so this stays pure.
pub fn session_uuid(mut bytes: [u8; 16]) -> String {
    bytes[6] = (bytes[6] & 0x0f) | 0x40;
    bytes[8] = (bytes[8] & 0x3f) | 0x80;
    let hex: String = bytes.iter().map(|byte| format!("{byte:02x}")).collect();
    format!(
        "{}-{}-{}-{}-{}",
        &hex[0..8],
        &hex[8..12],
        &hex[12..16],
        &hex[16..20],
        &hex[20..32]
    )
}

/// What a worker is bound to when it starts, for its first turn.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct StartFacts<'a> {
    pub role: Role,
    pub name: &'a AgentName,
    pub area: Option<(&'a AreaName, &'a LabelName)>,
    pub tasks: &'a [TaskId],
    pub proposals: &'a [ProposalId],
    /// The batch fold made of a reviewer's proposals when the lead gave it two or more.
    pub batch: Option<ReviewBatchId>,
    /// The agent a task worker reports to when its area has no lead: the main agent that started it in the compact team.
    pub coordinator: Option<&'a AgentName>,
    /// The project has knowledge on, so the worker reads how to search and record it.
    pub knowledge: bool,
    pub instructions: Option<&'a str>,
}

/// The first user turn fold sends a worker: the role's start line, then the starter's instructions.
pub fn first_turn(facts: &StartFacts<'_>) -> String {
    let ids = |ids: Vec<String>| ids.join(", ");
    let line = match (facts.role, facts.area) {
        (Role::AreaLead, Some((area, label))) => format!(
            "fold started you as {}, the area lead of area {area}, which owns the tasks labelled {label}. Read your tasks with get_task_graph, split them where needed and start task workers for ready tasks with start_worker.",
            facts.name
        ),
        (Role::AreaLead, None) => format!("fold started you as {}, an area lead.", facts.name),
        (Role::ReviewLead, _) => format!(
            "fold started you as {}, the review lead. Give each open proposal its own reviewer with start_worker. Put proposals in one group, and so in one batch, only when they cannot work without each other; when a task that a proposal cannot work without can still open its proposal, make a review plan with create_review_plan first; you never review a proposal yourself.",
            facts.name
        ),
        (Role::TaskWorker, _) => {
            let line = format!(
                "fold started you as {}, a task worker for {}, and gave you the claim on each of them. Read each task with get_task and reuse its workspace when present. For a proposal task, work only in its task workspace and send create_proposal or update_proposal with an intent: a summary of how the change works in the code and parts that cover every changed file, with contracts, decisions and not_changed only when they apply. For a no_proposal task, create no workspace and send report_task with verifiable evidence.",
                facts.name,
                ids(facts.tasks.iter().map(ToString::to_string).collect())
            );
            match facts.coordinator {
                Some(lead) => format!(
                    "{line} Your area has no lead: {lead} started you in the compact team, so send {lead} with send_message what your steps send your area lead. Review stays independent: the review lead gives your proposal to a reviewer."
                ),
                None => line,
            }
        }
        (Role::Main, _) => format!(
            "fold started you as {}, the main agent of this project, as a supervised worker without a terminal. Read the project first, then handle what waits for you, one item per turn.",
            facts.name
        ),
        (Role::Reviewer, _) => {
            let proposals = ids(facts.proposals.iter().map(ToString::to_string).collect());
            match facts.batch {
                Some(batch) => format!(
                    "fold started you as {}, a reviewer for {proposals}, and gave you their review claims in batch {batch}. Review only these proposals: check out the batch with create_batch_checkout, check each diff against its version's intent part by part and submit each verdict with submit_batch_review. Read current versions before starting.",
                    facts.name
                ),
                None => format!(
                    "fold started you as {}, a reviewer for {proposals}, and gave you its review claim. Review only this proposal: check it out with create_review_checkout, check the diff against the version's intent part by part and submit its verdict with submit_review. Read its current version before starting.",
                    facts.name
                ),
            }
        }
    };
    let line = if facts.knowledge {
        format!("{line} {KNOWLEDGE_ON}")
    } else {
        line
    };
    match facts
        .instructions
        .map(str::trim)
        .filter(|text| !text.is_empty())
    {
        Some(instructions) => format!("{line}\n\n{instructions}"),
        None => line,
    }
}

/// The line of a first turn while the project has knowledge on.
pub const KNOWLEDGE_ON: &str =
    "Knowledge is on in this project: read KNOWLEDGE.md, next to the fold skill, and follow it.";

/// What waits for a lead whose process starts again in its own session: for an area lead the ready tasks of its area in the ready order, for the review lead the open proposals that have no verdict on their current version and that no reviewer works on. A claim hides its task or proposal only while its worker runs or the same start runs it again, because a start moves the claim of a worker that has ended; a review claim also hides its proposal while fold owes its ended reviewer a resume for the newest version, since that reviewer gets the version.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CatchUpFacts<'a> {
    pub role: Role,
    pub area: Option<&'a AreaName>,
    pub tasks: &'a [TaskId],
    pub proposals: &'a [ProposalId],
    /// The open review plans of the review lead; their proposals are not in `proposals`.
    pub plans: &'a [ReviewPlanId],
}

/// The part of a restarted lead's turn that names the work waiting for it, at most [`SUMMARY_ITEMS`] ids. fold stores no push notice, so the lead may never have heard of this work. `None` for the other roles and when nothing waits, so a lead with nothing to do stays idle.
pub fn catch_up_turn(facts: &CatchUpFacts<'_>) -> Option<String> {
    match facts.role {
        Role::AreaLead if !facts.tasks.is_empty() => {
            let area = facts
                .area
                .map(|area| format!(" of area {area}"))
                .unwrap_or_default();
            Some(format!(
                "These tasks{area} are ready and wait for a task worker: {}. fold may not have told you of each one. Read each with get_task, find the others with get_ready_tasks, and start task workers for them with start_worker, which also moves the claim of a worker that has ended.",
                listed(facts.tasks.iter().map(ToString::to_string).collect())
            ))
        }
        Role::ReviewLead if !facts.proposals.is_empty() || !facts.plans.is_empty() => {
            let mut parts = Vec::new();
            if !facts.proposals.is_empty() {
                parts.push(format!(
                    "These open proposals wait for a review and no reviewer works on them: {}. fold may not have told you of each one. Read each with get_proposal, find the others with list_proposals, and give them to reviewers with start_worker, which also moves the claim of a reviewer that has ended; give each proposal its own reviewer, and put proposals in one group only when they cannot work without each other; when get_proposal names related_tasks, decide that with its plan_hint before any reviewer starts. Leave a proposal to a reviewer that runs or that fold resumes for a new version.",
                    listed(facts.proposals.iter().map(ToString::to_string).collect())
                ));
            }
            if !facts.plans.is_empty() {
                parts.push(format!(
                    "These review plans of yours are open: {}. Read each with get_review_plan; when it waits for no task, or its wait ended, start one reviewer for it with start_worker and plan.",
                    listed(facts.plans.iter().map(ToString::to_string).collect())
                ));
            }
            Some(parts.join(" "))
        }
        Role::AreaLead | Role::ReviewLead | Role::TaskWorker | Role::Reviewer | Role::Main => None,
    }
}

/// What waits for the supervised main when fold starts it for its own reasons, such as the start of the daemon or the resume of a pause, at which it may have missed the notices of that work: the ready tasks of the area Main that no running worker holds, the open requests that nobody drafts, and how many messages to it are unread.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MainCatchUp<'a> {
    pub tasks: &'a [TaskId],
    pub requests: &'a [RequestId],
    pub unread: u64,
}

/// The turn that names the work waiting for the supervised main, at most [`SUMMARY_ITEMS`] ids of each kind; `None` when nothing waits.
pub fn main_catch_up_turn(facts: &MainCatchUp<'_>) -> Option<String> {
    let mut parts = Vec::new();
    if !facts.tasks.is_empty() {
        parts.push(format!(
            "These tasks of main are ready for you: {}. Read each with get_task.",
            listed(facts.tasks.iter().map(ToString::to_string).collect())
        ));
    }
    if !facts.requests.is_empty() {
        parts.push(format!(
            "These open requests wait for a drafter: {}. Read each with get_request.",
            listed(facts.requests.iter().map(ToString::to_string).collect())
        ));
    }
    if facts.unread > 0 {
        parts.push(format!(
            "Unread messages to you: {}. Call get_inbox.",
            facts.unread
        ));
    }
    if parts.is_empty() {
        return None;
    }
    Some(format!(
        "fold may not have told you of all the work that waits for you. {} Handle one item per turn.",
        parts.join(" ")
    ))
}

/// At most [`SUMMARY_ITEMS`] of `ids`, then how many more there are.
fn listed(ids: Vec<String>) -> String {
    let more = ids.len().saturating_sub(SUMMARY_ITEMS);
    let named = ids
        .into_iter()
        .take(SUMMARY_ITEMS)
        .collect::<Vec<_>>()
        .join(", ");
    if more == 0 {
        named
    } else {
        format!("{named} and {more} more")
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn area(name: &str) -> AreaName {
        AreaName::parse(name).unwrap()
    }

    #[test]
    fn only_a_worker_that_cannot_reach_fold_waits_for_a_restart() {
        assert!(needs_restart(MCP_UNAVAILABLE));
        assert!(needs_restart(FLD_MISSING));
        assert!(needs_restart(CLAUDE_NOT_FOUND));
        assert!(needs_restart(CLAUDE_PERMISSION_MODE));
        assert!(!needs_restart(OMP_PROTOCOL));
        assert!(
            restart_hint(OMP_PROTOCOL).is_some_and(|hint| hint.contains("omp-stderr.log")
                && hint.contains("message the worker to resume it in its session")
                && !hint.contains("login"))
        );
        assert!(
            restart_hint(CLAUDE_PERMISSION_MODE)
                .is_some_and(|hint| hint.contains("auto mode") && hint.contains("fld restart"))
        );
        for reason in ["exited", "spawn", "daemon_restart"] {
            assert!(!needs_restart(reason), "{reason}");
        }
        assert_eq!(
            restart_hint(MCP_UNAVAILABLE),
            Some("run `fld restart`; the daemon then resumes the worker")
        );
        assert_eq!(
            restart_hint(FLD_MISSING),
            Some(
                "install fld and run `fld restart`; the daemon then resumes the worker, or an agent resumes it with `resume_worker`"
            )
        );
        assert!(
            restart_hint(CLAUDE_NOT_FOUND)
                .is_some_and(|hint| hint.contains("fld restart") && hint.contains("fld doctor"))
        );
        assert_eq!(restart_hint("exited"), None);
        for reason in [codes::OMP_MODEL_NOT_LISTED, codes::OMP_EFFORT_NOT_LISTED] {
            assert!(
                restart_hint(reason).is_some_and(|hint| hint.contains("Settings → Agents")),
                "{reason}"
            );
        }
        assert!(
            restart_hint(codes::ACCOUNT_RUNTIME_MISMATCH).is_some_and(|hint| hint.starts_with(
                "the project's account for the role's provider has no login of the role's harness"
            ))
        );
        for reason in [codes::ACCOUNT_NOT_FOUND, codes::ACCOUNTS_IO] {
            assert!(!needs_restart(reason), "{reason}");
            assert!(
                restart_hint(reason)
                    .unwrap()
                    .contains("fld account add <name>")
            );
        }
    }

    #[test]
    fn a_limits_change_takes_any_number_and_needs_a_limit() {
        let set = |task_worker| WorkerLimitsChange {
            task_worker: Some(task_worker),
            ..WorkerLimitsChange::default()
        };
        for value in [0, 1, 50, u64::from(u32::MAX)] {
            assert!(set(value).check().is_ok(), "{value}");
        }
        let area = WorkerLimitsChange {
            max_per_area: AreaLimitChange::Set(0),
            ..WorkerLimitsChange::default()
        };
        assert!(area.check().is_ok());
        let none = WorkerLimits {
            task_worker: 0,
            reviewer: 50,
            max_per_area: None,
        };
        let zero = check_limits(none, Role::TaskWorker, 0, None).unwrap_err();
        assert_eq!(zero.code(), codes::WORKER_LIMIT_REACHED);
        assert_eq!(
            zero.hint(),
            Some(
                "ask the main agent or a human to raise the task_worker limit with set_worker_limits"
            )
        );
        assert!(check_limits(none, Role::Reviewer, 49, None).is_ok());
        let web = AreaName::parse("web").unwrap();
        let closed = WorkerLimits {
            task_worker: 4,
            max_per_area: Some(0),
            ..none
        };
        let zero = check_limits(closed, Role::TaskWorker, 0, Some((&web, 0))).unwrap_err();
        assert_eq!(zero.code(), codes::WORKER_LIMIT_REACHED);
        assert_eq!(
            zero.hint(),
            Some("ask the main agent or a human to raise max_per_area with set_worker_limits")
        );
        assert_eq!(
            WorkerLimitsChange::default().check().unwrap_err().code(),
            codes::INVALID_REQUEST
        );
        let clear = WorkerLimitsChange::from_request(None, None, None, true).unwrap();
        assert!(clear.check().is_ok());
        assert_eq!(
            WorkerLimitsChange::from_request(None, None, Some(2), true)
                .unwrap_err()
                .code(),
            codes::INVALID_REQUEST
        );
    }

    #[test]
    fn a_limits_change_keeps_what_it_leaves_out() {
        let limits = WorkerLimits {
            task_worker: 4,
            reviewer: 3,
            max_per_area: Some(2),
        };
        let change = WorkerLimitsChange::from_request(Some(9), None, None, false).unwrap();
        assert_eq!(
            change.apply(limits),
            WorkerLimits {
                task_worker: 9,
                ..limits
            }
        );
        let change = WorkerLimitsChange::from_request(None, Some(5), None, true).unwrap();
        assert_eq!(
            change.apply(limits),
            WorkerLimits {
                reviewer: 5,
                max_per_area: None,
                ..limits
            }
        );
        let change = WorkerLimitsChange::from_request(None, None, Some(6), false).unwrap();
        assert_eq!(change.apply(limits).max_per_area, Some(6));
    }

    #[test]
    fn roles_and_states_round_trip_their_names() {
        for role in Role::ALL {
            assert_eq!(Role::parse(role.as_str()), Some(role));
            assert_eq!(role.to_string(), role.as_str());
            assert!(!role.prompt().is_empty());
        }
        assert_eq!(Role::parse("main"), Some(Role::Main));
        assert_eq!(Role::parse("boss"), None);
        for state in WorkerState::ALL {
            assert_eq!(WorkerState::parse(state.as_str()), Some(state));
            assert_eq!(state.to_string(), state.as_str());
        }
        assert_eq!(WorkerState::parse("gone"), None);
        assert!(WorkerState::Idle.is_running());
        assert!(!WorkerState::Stopped.is_running());
        assert!(!WorkerState::Failed.is_running());
        assert_eq!(CacheTtl::parse("1h"), Some(CacheTtl::OneHour));
        assert_eq!(CacheTtl::parse("5m"), Some(CacheTtl::FiveMinutes));
        assert_eq!(CacheTtl::parse("2h"), None);
    }

    #[test]
    fn a_model_is_one_plain_word() {
        assert!(check_model("claude-sonnet-5").is_ok());
        for bad in ["", "-x", "a b", "a\nb"] {
            assert_eq!(check_model(bad).unwrap_err().code(), codes::INVALID_REQUEST);
        }
        assert!(!is_command_word(&"a".repeat(129)));
    }

    #[test]
    fn leads_cache_for_an_hour_and_task_workers_and_reviewers_for_five_minutes() {
        assert_eq!(Role::AreaLead.default_cache_ttl(), CacheTtl::OneHour);
        assert_eq!(Role::ReviewLead.default_cache_ttl(), CacheTtl::OneHour);
        assert_eq!(Role::Reviewer.default_cache_ttl(), CacheTtl::FiveMinutes);
        assert_eq!(Role::TaskWorker.default_cache_ttl(), CacheTtl::FiveMinutes);
        assert!(Role::AreaLead.is_long_lived() && Role::ReviewLead.is_long_lived());
        assert!(!Role::TaskWorker.is_long_lived() && !Role::Reviewer.is_long_lived());
    }

    #[test]
    fn every_role_prompt_says_that_only_the_main_agent_pauses() {
        for role in Role::ALL.into_iter().filter(|role| *role != Role::Main) {
            let prompt = role.prompt();
            assert!(prompt.contains("resumed you after a pause"), "{role}");
            assert!(prompt.contains("only the main agent does"), "{role}");
        }
    }

    #[test]
    fn every_role_prompt_keeps_the_worker_in_its_workspace() {
        for role in Role::ALL.into_iter().filter(|role| *role != Role::Main) {
            let prompt = role.prompt();
            assert!(prompt.contains("own workspace"), "{role}");
            assert!(
                prompt.contains("never edit the project's main files"),
                "{role}"
            );
        }
    }

    #[test]
    fn the_main_prompt_puts_more_than_100_tasks_into_a_draft_plan() {
        let prompt = main_prompt();
        assert!(!prompt.contains("dependency groups"));
        assert!(prompt.contains("Before creating any work, show"));
        let item = prompt
            .lines()
            .find(|line| line.contains("For more than 100 tasks"))
            .expect("the main prompt says how to publish more than 100 tasks");
        let at = |text: &str| item.find(text).unwrap_or_else(|| panic!("no {text:?}"));
        assert!(at("a draft plan, which is no work yet,") < at("before you show the plan"));
        assert!(at("before you show the plan") < at("`create_task_plan` with `draft`"));
        assert!(at("`create_task_plan` with `draft`") < at("up to 100 tasks"));
        assert!(at("up to 100 tasks") < at("`publish_task_plan` with dry_run true"));
        assert!(at("`publish_task_plan` with dry_run true") < at("after the OK"));
        assert!(at("after the OK") < at("`summary` and the user's words as `approval`"));
    }

    #[test]
    fn the_main_prompt_asks_and_waits_for_an_ok_before_it_creates_anything() {
        let prompt = main_prompt();
        assert!(prompt.starts_with("# Main agent\n"));
        assert!(prompt.contains("`AskUserQuestion`"));
        assert!(prompt.contains("explicit OK"));
        assert!(prompt.contains("Never build a task of another area yourself"));
        assert!(prompt.contains("Build the tasks of `main` yourself"));
        assert!(prompt.contains("only when the user said so for that task"));
        assert!(prompt.contains("Wait for the user's explicit OK to that diff"));
        assert!(prompt.contains("call `submit_main_change`"));
        assert!(prompt.contains("`<address>/p/<slug>/diff?to=main-change`"));
        assert!(!prompt.contains("from=<base>"));
        assert!(prompt.contains("in `replaces`, the one it replaces"));
        assert!(prompt.contains("`fld status` names `<address>` and `<slug>`"));
        assert!(prompt.contains("Give the user the Checks tab and, from `list_check_runs(changeset=C-n)`, its run address `<address>/p/<slug>/runs/<run id>` once it has a run"));
        assert!(prompt.contains("Delegate whenever a task fits"));
        assert!(prompt.contains("Never use a back door"));
        assert!(prompt.contains("map the code first"));
        assert!(prompt.contains("names the folders the area owns"));
        assert!(prompt.contains("`pause_project` or `resume_project` only when the user asks"));
        assert!(prompt.contains("`start_worker` fails with `project_paused`"));
        assert!(prompt.contains("Restart stalled workers with `restart_worker`; otherwise call it or `set_worker_limits` only when the user asks"));
        assert!(prompt.contains("only when the user tells you in this conversation"));
        assert!(
            prompt.contains(
                "or claim a review or a task outside `main`, only when the user tells you"
            )
        );
        assert!(
            prompt
                .replace(include_str!("roles/practices.md"), "")
                .split_whitespace()
                .count()
                < 2765,
            "the prompt stays in context every turn"
        );
    }

    #[test]
    fn agents_build_and_review_with_the_abuse_case_and_keep_weaknesses_out_of_titles() {
        let practices = include_str!("roles/practices.md");
        for wanted in [
            "**Never check a path, then open it again.** Open it once without following links, and use the handle.",
            "**Check the same right on every path to one effect** (batch, retry, import, export), and take the actor from the session, never the request body.",
        ] {
            assert!(practices.contains(wanted), "{wanted}");
        }
        let worker = Role::TaskWorker.prompt();
        for wanted in [
            "For code at a trust boundary, read `.claude/skills/fold/SECURITY.md` first. Name who could misuse the code and how, and write that abuse case as a test before the code.",
            "When a task reports a finding, first show it with a test that fails on the old code. Skip an item that does not hold, and name it with the reason in the evidence.",
            "When no item of the task holds, change no file: tell your lead with `send_message` what you tried and why the finding does not hold, and wait for its answer.",
            "When your lead agrees, write `False positive: <reason>. By: <lead>. Source: #m-<id>` in the task's `Decisions` with `update_task`, then call `archive_task`.",
            "When the task title is neutral, such as `Security fix S-3 (backend)`, keep the proposal title and the changeset message neutral until the fix is integrated. Put the detail in the intent and the evidence.",
        ] {
            assert!(worker.contains(wanted), "{wanted}");
        }
        let lead = Role::AreaLead.prompt();
        for wanted in [
            "When you split or plan a task at a trust boundary, its Acceptance names the abuse case and a test that fails on the old code. A fix task from an audit keeps its `Verify first` section and its neutral title.",
            "When a task worker reports that no item of its task holds, read its report. When you agree, tell the worker to close the task; otherwise, tell it what it missed.",
            "After the worker archives the task, send the main agent one `no_reply` message with the task id and the reason; your role allows this message to the main agent.",
        ] {
            assert!(lead.contains(wanted), "{wanted}");
        }
        assert!(shared_prompt().contains(
            "Send it no message for information only, thanks, status or a decision that the task already records, unless your role names that message."
        ));
        let reviewer = Role::Reviewer.prompt();
        for wanted in [
            "6. Docs and comments: each one matches the code. 7. Security, when the diff touches rights, paths, sessions, secrets, process execution or text that agents read: read `.claude/skills/fold/SECURITY.md`, apply its gate, and give each concern one of its outcomes: Blocking, Not verified or Dropped.",
            "Send a Not verified concern, which one outside fact decides, to `create_request` or the review lead, not to the humans.",
            "Write a concern about an unfixed weakness in the review text, never in a title.",
        ] {
            assert!(reviewer.contains(wanted), "{wanted}");
        }
        let main = main_prompt();
        for wanted in [
            "When the user asks for a code review or an audit, read `.claude/skills/fold/AUDIT.md` first.",
            "When a lead tells you that a task closed as a false positive, tell the user in your next report.",
            "Name a task, a proposal or a request about an unfixed security weakness without the weakness, its class or its file, such as `Security fix S-3 (backend)`: notices to Slack, Discord and webhooks carry titles.",
        ] {
            assert!(main.contains(wanted), "{wanted}");
        }
    }

    #[test]
    fn a_shared_file_is_changed_by_the_main_agent_and_asked_for_by_the_others() {
        assert!(main_prompt().contains(
            "When the user, a worker or a lead asks to change a shared file, call `change_shared_file` with `path` and `content` or `edits`"
        ));
        assert!(main_prompt().contains(
            "For a worker's ask, change the file only when the path and the change fit its task; for a lead's ask, only when they fit the open task it names: of its area, or of a proposal for the review lead. Otherwise refuse. Tell the user each change you make. A tracked file takes a direct change."
        ));
        for role in [Role::TaskWorker, Role::Reviewer] {
            assert!(
                role.prompt().contains(
                    "A path that `get_task` lists in `shared` is read only, and fold refuses an edit through its link. To change it, call `send_message` to the main agent with the path and the change"
                ),
                "{role:?}"
            );
        }
        for (role, ask) in [
            (
                Role::AreaLead,
                "When an open task of your area needs a change to it, call `send_message` to the main agent with the task, the path and the change; your role allows this message to the main agent.",
            ),
            (
                Role::ReviewLead,
                "When a proposal needs a change to it, call `send_message` to the main agent with the task of that proposal, the path and the change; your role allows this message to the main agent.",
            ),
        ] {
            let prompt = role.prompt();
            assert!(
                prompt.contains("A path that `get_task` lists in `shared` is read only."),
                "{role:?}"
            );
            assert!(prompt.contains(ask), "{role:?}");
            assert!(!prompt.contains("change_shared_file"), "{role:?}");
        }
    }

    #[test]
    fn every_agent_asks_only_what_no_rule_settles_and_builds_no_pick_meanwhile() {
        let shared = shared_prompt();
        for wanted in [
            "each choice with its effect, your pick and why, what you build meanwhile and what waits for the answer; code terms and paths come last",
            "While a product decision's ask is open, never build your own pick.",
            "Before an ask, a request, a request draft or a published task, and when code, description and request disagree, search the spec, the threads of the task or proposal and the decisions of related tasks with `list_decisions(query, area)`.",
            "Ask the humans exactly what none of these settles and no open ask covers, say in the ask why the closest rule does not apply, and never pick the older value.",
            "\"If there are industry standards and leads can deduce that, they do it. Otherwise they ask me.\" Name the standard in the intent's `decisions`.",
        ] {
            assert!(shared.contains(wanted), "{wanted}");
        }
        for role in Role::ALL {
            assert!(
                role.prompt().contains("`list_decisions(query, area)`"),
                "{role}"
            );
        }
        assert!(main_prompt().contains("`list_decisions(query, area)`"));
        assert!(!shared.contains("what happens if nobody answers"));
        for role in [Role::TaskWorker, Role::Reviewer] {
            assert!(
                role.prompt().contains(
                    "Before `create_request` for a failed check outside your change, read `list_flaky_checks` and `list_requests`."
                ),
                "{role}"
            );
        }
        assert!(Role::Reviewer.prompt().contains(
            "If no human answers within 30 minutes, also send the question to the review lead with `send_message`, which answers only with a human's recorded decision"
        ));
        let lead = Role::ReviewLead.prompt();
        for wanted in [
            "Never ask the humans for a reviewer, and never tell a reviewer to report a product question to you.",
            "answer only when a recorded decision of a human settles the point, quoting it with its source",
            "otherwise tell the reviewer to keep waiting for the humans",
        ] {
            assert!(lead.contains(wanted), "{wanted}");
        }
        assert!(!lead.contains("when a reviewer reports that the work needs a product decision"));
    }

    #[test]
    fn request_makers_close_a_duplicate_request_and_read_flaky_checks_after_create_request() {
        for role in [Role::TaskWorker, Role::Reviewer, Role::AreaLead] {
            let prompt = role.prompt();
            assert!(
                prompt.contains(
                    "After `create_request`, read `similar` and `flaky` when its result has them: when an item in `similar` names the same work, close your new request with `close_request` and the reason that it duplicates that item, and send what is new with `send_message` on that task or request; when `flaky` names the check, read `list_flaky_checks` before you act on the failure."
                ),
                "{role}"
            );
            assert_eq!(
                prompt.matches("read `similar` and `flaky`").count(),
                1,
                "{role}"
            );
        }
        assert!(!shared_prompt().contains("`similar`"));
        assert!(!main_prompt().contains("`similar`"));
    }

    #[test]
    fn workers_read_with_tools_run_one_shell_command_and_keep_the_intent_limits() {
        use crate::reviews::{
            MAX_ENTRY_CHARS, MAX_PART_CHARS, MAX_REASON_CHARS, MAX_SUMMARY_CHARS,
        };
        for role in [
            Role::TaskWorker,
            Role::AreaLead,
            Role::Reviewer,
            Role::ReviewLead,
        ] {
            let prompt = role.prompt();
            for wanted in [
                "Read and search project files with the Read, Grep and Glob tools by absolute path in your workspace; a session without Grep or Glob runs one `grep` or `find` as below.",
                "as `cd '<absolute path of your workspace>' && <one command>`; never chain more commands with `&&`, `;` or `|`.",
                "never use a path with `..`",
                "zsh, which does not split an unquoted `$var` and opens a file for every word of an unquoted redirect target: quote every path",
            ] {
                assert!(prompt.contains(wanted), "{role}: {wanted}");
            }
            assert!(!prompt.contains("&& <command>`"), "{role}");
        }
        let limits = format!(
            "The summary has at most {MAX_SUMMARY_CHARS} characters, each part's `does` {MAX_PART_CHARS}, and each entry of contracts, decisions and not_changed is one line of at most {MAX_ENTRY_CHARS}."
        );
        for role in [Role::TaskWorker, Role::Reviewer] {
            assert!(role.prompt().contains(&limits), "{role}");
        }
        assert!(Role::Reviewer.prompt().contains(&format!(
            "its reason (one line of at most {MAX_REASON_CHARS} characters)"
        )));
        assert!(Role::TaskWorker.prompt().contains(
            "update that document in the same proposal; never ask the main agent for a docs change your task can carry."
        ));
        let lead = Role::AreaLead.prompt();
        for wanted in [
            "put that update into the task that carries the decision, so its worker changes the document in the same proposal",
            "Before `start_worker`, check that each route, field, type or command a task uses from another area is on main or comes from a prerequisite of the task. If not, call `add_dependency` and tell that area's lead",
        ] {
            assert!(lead.contains(wanted), "{wanted}");
        }
    }

    #[test]
    fn the_main_prompt_acts_only_on_the_users_own_words() {
        let main = main_prompt();
        for wanted in [
            "Answer or `mark_answered` an ask only with the user's own words for it from this conversation, quoted; a complaint, silence, \"unless you object\" or an earlier general remark is no delegation.",
            "an answer decides only its label and the user's words",
            "Never classify a question for the user or widen the user's words into a project rule, area profile or AGENTS.md text; show the exact text first.",
            "When a fold message or digest starts your turn, act on it.",
            "never retell a message, a human's board answer or a decision the board shows",
            "run one gap pass",
            "never an \"ask the humans before you start\" line",
            "Every code task of a new project needs the `main` task that adds `fold-checks.toml`.",
            "Submit the plan's direct change to specs (section 9), then start each missing lead",
            "run each step your own account can run (build, install, restart, read)",
            "check each path with `realpath`",
            "Steps the user must do later go into a human task by default.",
            "add a `[[serial]]` lane for its migrations folder before migration tasks run",
            "Use `watch_tasks` only for the few tasks the user waits for now, never for a whole plan.",
            "Clear a human review mark only when the user names the tasks in this conversation; never on your own inference or because a lead asks.",
            "or a human cleared its mark; when fold tells you of that clear, approve.",
            "Name another task of the same plan as `#<key>`.",
        ] {
            assert!(main.contains(wanted), "{wanted}");
        }
        assert!(
            !main
                .to_lowercase()
                .contains("never clear the human review mark")
        );
        assert!(
            include_str!("roles/main_supervised.md")
                .contains("read a human's message in a fold thread, quoted with `#m-<id>`")
        );
    }

    #[test]
    fn a_granted_delegation_stands_for_the_plan_ok_and_each_role_knows_when_to_stop() {
        assert!(main_prompt().contains(
            "Then wait for an explicit OK to that version, or a granted delegation covering it."
        ));
        assert!(include_str!("roles/main_supervised.md").contains(
            "Unless a person's grant of the goal version's delegation covers the plan and fold publishes it at once, wait for a human to approve and publish that exact version in Plan reviews."
        ));
        assert!(Role::TaskWorker.prompt().contains(
            "When your approach fails, try another approach that the task allows. Stop for a human's authority or a real dependency, not for routine local verification."
        ));
        assert!(Role::Reviewer.prompt().contains(
            "Each finding names a reproducible defect or a concrete code path; the author's agreement with your reading does not prove the code correct."
        ));
        assert!(Role::AreaLead.prompt().contains(
            "While such a decision is pending, start no work that depends on it, and end your turn once no other work of your area can go on."
        ));
    }

    #[test]
    fn the_main_prompt_plans_features_tests_their_flow_reopens_and_hands_off() {
        let main = main_prompt();
        for wanted in [
            "When fold asks for a hand-off note, call `write_handoff` with the open decisions, the plan state and what waits, in at most 8,000 characters, then follow the `next` step it returns. Never send yourself a message as a hand-off. Ask the user to run `/clear` only when fold's note asks for it, and only once; never tell the user about a note you write for another reason.",
            "give each feature a parent task with `feature` true whose acceptance is the whole user flow, with its work as children. Put the local preview stack, the `[preview]` section of `fold-checks.toml`, early in the plan.",
            "When fold says a feature is ready to test, run the test through a subagent or yourself, never a fold worker: it starts the stack from `[preview]`, tests the whole user flow once with headless Playwright, and reports. Record its result with `record_flow_test`.",
            "After a failed test, create fix tasks under the parent, or reopen the task at fault with the user's words",
            "Reopen a Done code task only with the user's words: call `reopen_task` with `user_words`, the defect, how it was found, the evidence and `description`, the whole corrected text with a new dated Decisions entry with By and Source. A human task takes only `user_words`. A Done parent and its linked children do not reopen: create a new task for the missing work. While the parent is open, reopen the child at fault.",
            "Never write text in `start_worker` instructions, an area profile or a task description that tells a lead or a worker not to ask the humans, or to ask you instead.",
            "\"run the app\" means a local `docker compose up` with seed data on the dev machine. Plan servers, backups, TLS and other production work only when the user asks for them.",
            "Start no lead until the docs, the plan and the checks are complete: the plan is published, and its docs and `fold-checks.toml` are on main.",
        ] {
            assert!(main.contains(wanted), "{wanted}");
        }
    }

    #[test]
    fn main_and_area_leads_give_a_task_a_model_only_when_its_complexity_needs_one() {
        let model =
            "Give a task a `model` only when its complexity needs one other than the area's";
        assert!(main_prompt().contains(model));
        let lead = Role::AreaLead.prompt();
        assert!(lead.contains(model));
        assert!(lead.contains("and a worker only tasks of one model"));
        assert!(lead.contains("A `start_worker` model lasts until the next call with a model."));
    }

    #[test]
    fn every_bullet_of_a_role_text_starts_its_own_line() {
        for prompt in Role::ALL
            .into_iter()
            .map(Role::prompt)
            .chain([main_prompt()])
        {
            assert!(!prompt.contains(".- "), "a bullet runs on after a sentence");
        }
    }

    #[test]
    fn main_and_area_leads_read_waits_for_when_a_task_does_not_move() {
        let waits = "read its `get_task` `waits_for` first and act when `next` names you.";
        assert!(main_prompt().contains(waits));
        assert!(Role::AreaLead.prompt().contains(waits));
    }

    #[test]
    fn the_shared_rules_leave_the_version_argument_forms_to_the_tool_schemas() {
        assert!(!shared_prompt().contains("version arguments take"));
    }

    #[test]
    fn the_supervised_main_keeps_the_main_rules_and_talks_only_through_fold() {
        let prompt = Role::Main.prompt();
        let supervised = include_str!("roles/main_supervised.md");
        assert!(prompt.starts_with(include_str!("roles/main.md")));
        assert_eq!(prompt.matches(supervised).count(), 1);
        assert!(!main_prompt().contains(supervised));
        for wanted in [
            "No person reads your terminal",
            "`AskUserQuestion`",
            "`asks_human` true",
            "approve and publish that exact version",
            "An ordinary message or approval text cannot publish work",
            "Handle one item per turn",
            "Call `write_handoff`",
            "fold starts your next session only with that note",
            "resumed you after a pause",
        ] {
            assert!(prompt.contains(wanted), "{wanted}");
        }
        let own = Role::Main.with_own_text("Our main.");
        assert!(own.starts_with("Our main.\n\n## Supervised main"));
        assert!(own.ends_with(shared_prompt()));
        assert_eq!(
            Role::AreaLead.with_own_text("Our lead."),
            with_shared_rules("Our lead.")
        );
        assert_eq!(Role::Main.default_cache_ttl(), CacheTtl::OneHour);
        assert!(Role::Main.is_long_lived());
        let limits = WorkerLimits {
            task_worker: 0,
            reviewer: 0,
            max_per_area: Some(0),
        };
        assert_eq!(limits.of(Role::Main), None);
        assert!(check_limits(limits, Role::Main, 9, None).is_ok());
        assert_eq!(
            default_worker_name(Role::Main, None, 1).unwrap().as_str(),
            "main"
        );
    }

    #[test]
    fn the_supervised_main_hears_of_the_work_that_waits_for_it() {
        let main = AgentName::parse("main").unwrap();
        let first = first_turn(&StartFacts {
            role: Role::Main,
            name: &main,
            area: None,
            tasks: &[],
            proposals: &[],
            batch: None,
            coordinator: None,
            knowledge: false,
            instructions: None,
        });
        assert!(
            first.starts_with("fold started you as main, the main agent"),
            "{first}"
        );
        assert!(first.contains("without a terminal"), "{first}");
        let none = MainCatchUp {
            tasks: &[],
            requests: &[],
            unread: 0,
        };
        assert_eq!(main_catch_up_turn(&none), None);
        let tasks: Vec<TaskId> = (1..=22).filter_map(TaskId::from_number).collect();
        let requests = [RequestId::from_number(3).unwrap()];
        let turn = main_catch_up_turn(&MainCatchUp {
            tasks: &tasks,
            requests: &requests,
            unread: 2,
        })
        .unwrap();
        assert!(turn.contains("T-20 and 2 more."), "{turn}");
        assert!(turn.contains("wait for a drafter: RQ-3."), "{turn}");
        assert!(
            turn.contains("Unread messages to you: 2. Call get_inbox."),
            "{turn}"
        );
        assert!(turn.ends_with("Handle one item per turn."), "{turn}");
        let only = main_catch_up_turn(&MainCatchUp { unread: 1, ..none }).unwrap();
        assert!(!only.contains("get_task"), "{only}");
        assert_eq!(
            catch_up_turn(&CatchUpFacts {
                role: Role::Main,
                area: None,
                tasks: &tasks,
                proposals: &[],
                plans: &[],
            }),
            None
        );
    }

    #[test]
    fn workers_ask_the_humans_directly_and_main_gets_only_plan_boundaries() {
        for role in Role::ALL {
            let prompt = role.prompt();
            assert!(
                prompt.to_lowercase().contains("ask the humans directly"),
                "{role}"
            );
            assert!(prompt.contains("`asks_human` true"), "{role}");
            assert!(
                prompt.contains("the answer comes to you in the same thread"),
                "{role}"
            );
            assert!(!prompt.contains("bring it to the main agent"), "{role}");
        }
        for role in Role::ALL {
            let prompt = role.prompt();
            assert!(!prompt.contains("short line"), "{role}");
            assert!(!prompt.contains("with the thread id"), "{role}");
            assert!(
                prompt.contains("Message the main agent only to ask for an action or a decision that is the main agent's to make"),
                "{role}"
            );
            assert!(
                prompt.contains("A task worker messages its own lead, and a reviewer messages the review lead, never the main agent, except where its role allows a message to the main agent."),
                "{role}"
            );
            assert!(
                !prompt.contains("names the main agent for an area"),
                "{role}"
            );
        }
        for role in [Role::ReviewLead, Role::Reviewer] {
            assert!(
                role.prompt().contains(
                    "work that this task still misses, such as an unticked checklist step or an acceptance criterion with no work, back with `request_changes`"
                ),
                "{role}"
            );
            assert!(
                role.prompt().contains(
                    "new work outside the task, such as a feature the task did not ask for, with `create_request`; the proposal can still be approved. Ask the humans"
                ),
                "{role}"
            );
        }
        assert!(
            Role::AreaLead
                .prompt()
                .contains("call `mark_answered` on that ask when the task is Done")
        );
        assert!(
            Role::AreaLead
                .prompt()
                .contains("Ask the main agent only about a change to those boundaries")
        );
        assert!(
            !Role::ReviewLead
                .prompt()
                .contains("ask the main agent with")
        );
        assert!(!Role::Reviewer.prompt().contains("ask the review lead with"));
        let main = main_prompt();
        assert!(main.contains(
            "about changes to the approved plan's boundaries (section 8), repeated failures, worker limits, holds, human tasks and requests"
        ));
        assert!(main.contains("never relay their questions"));
        assert!(main.contains(
            "Ask the user yourself about your own responsibilities: the plan and its boundaries, project-wide settings, and project checks"
        ));
        assert!(main.contains(
            "Bring pending tool permissions, human reviews, request drafts, ready human tasks and holds to the user, with each item id"
        ));
        assert!(shared_prompt().contains(
            "Ask the humans directly about your own work; the main agent asks the user about the plan"
        ));
        assert!(main.contains(
            "When the user answers a lead's ask here, reply to the asker in its thread, then call `mark_answered`"
        ));
        assert!(main.contains("tell the user only how many `get_needs_you` lists"));
        assert!(!main.contains("Bring human questions"));
        for role in [
            Role::AreaLead,
            Role::ReviewLead,
            Role::TaskWorker,
            Role::Reviewer,
        ] {
            assert!(
                role.prompt().contains(
                    "Ask everything you need now as one set with `questions`, up to 4 with their `choices`, and wait for its answer before you send another set."
                ),
                "{role}"
            );
        }
    }

    #[test]
    fn the_main_agent_and_the_leads_are_pointed_to_the_reference() {
        assert!(main_prompt().contains(
            "Read the `fold` skill's `REFERENCE.md` before you plan checks, config or areas, or tell the user a command."
        ));
        for role in [Role::ReviewLead, Role::AreaLead] {
            assert!(
                role.prompt()
                    .contains("Checks section of the `fold` skill's `REFERENCE.md`"),
                "{role}"
            );
        }
    }

    #[test]
    fn every_prompt_loads_the_skill_of_its_role_once() {
        for (prompt, skill) in Role::ALL
            .into_iter()
            .map(|role| (role.prompt(), role.skill()))
            .chain([(main_prompt(), Role::Main.skill())])
        {
            let load = format!("Load the `{skill}` skill, the steps of your role.");
            assert_eq!(prompt.matches(&load).count(), 1, "{skill}");
            assert!(!prompt.contains("Load the `fold` skill"), "{skill}");
            assert!(!prompt.contains("Orchestrating section"), "{skill}");
        }
    }

    #[test]
    fn shipped_prompts_include_shared_authority_and_recovery_rules() {
        for prompt in Role::ALL
            .into_iter()
            .map(Role::prompt)
            .chain([main_prompt()])
        {
            assert_eq!(prompt.matches(include_str!("roles/shared.md")).count(), 1);
        }
    }

    #[test]
    fn every_prompt_ends_with_the_practices_once_after_the_shared_rules() {
        let practices = include_str!("roles/practices.md");
        let shared = include_str!("roles/shared.md");
        let overridden = with_shared_rules("Our own prompt.\n");
        for prompt in Role::ALL
            .into_iter()
            .map(|role| role.prompt().to_owned())
            .chain([main_prompt().to_owned(), overridden])
        {
            assert_eq!(prompt.matches(practices).count(), 1);
            assert!(prompt.find(shared).unwrap() < prompt.find(practices).unwrap());
            assert!(prompt.ends_with(practices));
        }
    }

    #[test]
    fn the_practices_yield_to_the_project_and_default_to_a_static_web_app() {
        let practices = include_str!("roles/practices.md");
        assert!(
            practices.contains(
                "The project's own AGENTS.md (or CLAUDE.md) and the user's word come first"
            )
        );
        assert!(practices.contains("Keep the web app static"));
        assert!(
            practices.split_whitespace().count() < 1600,
            "the practices stay in context every turn"
        );
    }

    #[test]
    fn an_override_is_followed_by_the_shared_rules() {
        let prompt = with_shared_rules("Our own prompt.\n");
        assert!(prompt.starts_with("Our own prompt.\n\n"));
        assert!(prompt.ends_with(shared_prompt()));
        assert_eq!(
            with_shared_rules("No newline"),
            "No newline\n\n".to_owned() + shared_prompt()
        );
    }

    #[test]
    fn reviewer_prompts_require_current_evidence_and_handle_omitted_verdicts() {
        {
            let prompt = Role::Reviewer.prompt();
            assert!(prompt.contains("acceptance criteria"));
            assert!(prompt.contains("`submit_review_fix`"));
            assert!(prompt.contains("The kind of fix decides, not its size."));
            assert!(prompt.contains("never resolve it yourself"));
            assert!(prompt.contains("Edit files only in your own review checkout of one proposal"));
            assert!(prompt.contains("Never edit a batch checkout."));
            assert!(prompt.contains("still waits for the human after your approval"));
            assert!(prompt.contains(
                "do not send the fix again (fold refuses it with `worker_busy`, `details.reason` `fix_pending`) and do not approve the current version; end your turn."
            ));
            assert!(prompt.contains(
                "When fold's message says `fold applied your review fix`, review and approve the new version with `submit_review`; when it says `fold dropped your review fix`, read the current version and fix it again if it still needs the fix."
            ));
            assert!(prompt.contains("a pending fix waits for fold's message first, as above"));
            assert!(prompt.contains(
                "Once the fix is a new version, `submit_batch_review` leaves that member out"
            ));
            assert!(prompt.contains("stale_version"));
            assert!(prompt.contains("left_out"));
            assert!(prompt.contains("`suggested_scope`"));
            assert!(prompt.contains("`base_conflicts`"));
            assert!(prompt.contains("do not run the same checks again"));
            assert!(prompt.contains("`get_check_run`"));
            assert!(
                prompt
                    .contains("public API, a schema, a migration, or security or permission code")
            );
            assert!(!prompt.contains("Change review:"));
            assert!(!prompt.contains("Full review:"));
        }
        assert!(
            Role::Reviewer
                .prompt()
                .contains("check them against the version's intent part by part")
        );
        let worker = Role::TaskWorker.prompt();
        assert!(worker.contains("call `run_checks` for the task before `create_proposal`"));
        assert!(worker.contains("so every changed file is in exactly one part"));
        assert!(
            Role::AreaLead
                .prompt()
                .contains("parts that cover every changed file")
        );
        assert!(worker.contains("Wait for `checks.finished` with `wait_for_events`"));
        assert!(worker.contains(
            "do not edit the workspace files meanwhile: the first edit of a tracked file stops the run with the reason files_changed"
        ));
        assert!(worker.contains("fold ends a `wait_for_events` after at most 270 s"));
        assert!(
            Role::Reviewer
                .prompt()
                .contains("fold ends a `wait_for_events` after at most 270 s")
        );
        for lead in [Role::AreaLead.prompt(), Role::ReviewLead.prompt()] {
            assert!(lead.contains("End your turn when no action is due."));
            assert!(lead.contains("always with a `task`, `proposal` or `area` filter"));
            assert!(!lead.contains("call it again"));
        }
        let lead = Role::ReviewLead.prompt();
        assert!(lead.contains("You decide the scope when you assign the review"));
        assert!(lead.contains("never resolve it yourself"));
        assert!(lead.contains("`base_conflicts`"));
        assert!(lead.contains("public API, a schema, a migration, or security or permission code"));
        assert!(lead.contains("`set_review_scope`"));
        assert!(
            Role::Reviewer
                .prompt()
                .contains("Follow the scope you get.")
        );
        assert!(lead.contains("makes a batch of the group for it, in the same step"));
    }

    #[test]
    fn the_leads_leave_a_start_over_the_limits_in_the_queue() {
        for role in Role::ALL {
            assert!(!role.prompt().contains("`queue: true`"), "{role}");
        }
        assert!(!main_prompt().contains("`queue: true`"));
        for lead in [Role::AreaLead.prompt(), Role::ReviewLead.prompt()] {
            assert!(lead.contains("waits in the queue by default"));
            assert!(lead.contains("Pass `priority: true` only for urgent work"));
            assert!(lead.contains("A limit of 0 does not queue"));
        }
        let review = Role::ReviewLead.prompt();
        assert!(review.contains("A start with `scopes` does not queue and takes no `priority`"));
    }

    #[test]
    fn leads_and_reviewers_find_a_run_with_list_check_runs_before_they_ask_for_its_id() {
        for role in [Role::AreaLead, Role::ReviewLead, Role::Reviewer] {
            let prompt = role.prompt();
            assert!(
                prompt.contains("`list_check_runs` before you ask for a run id"),
                "{role:?}"
            );
        }
    }

    #[test]
    fn the_review_lead_gives_every_review_to_a_reviewer() {
        let lead = Role::ReviewLead.prompt();
        assert!(lead.contains("`review_lead_delegates`"));
        assert!(lead.contains("You never review a proposal yourself"));
        assert!(lead.contains("start a new reviewer for them"));
        assert!(lead.contains("fold resumes the reviewer that holds its review claim"));
        for tool in ["`create_batch_checkout`", "`submit_review_fix`"] {
            assert!(lead.contains(tool), "{tool}");
        }
        for self_review in [
            "self-review",
            "Approve only",
            "Never edit a batch checkout.",
        ] {
            assert!(!lead.contains(self_review), "{self_review}");
        }
        assert!(
            Role::Reviewer
                .prompt()
                .contains("fold resumes you in the same session for that version")
        );
        let turn = first_turn(&StartFacts {
            role: Role::ReviewLead,
            name: &AgentName::parse("review").unwrap(),
            area: None,
            tasks: &[],
            proposals: &[],
            batch: None,
            coordinator: None,
            knowledge: false,
            instructions: None,
        });
        assert!(turn.contains("you never review a proposal yourself"));
    }

    #[test]
    fn the_review_lead_groups_only_proposals_that_need_each_other_before_any_review_starts() {
        let lead = Role::ReviewLead.prompt();
        for wanted in [
            "Put proposals in one group, and so in one batch for one reviewer, only when they cannot work without each other; every other proposal gets its own review",
            "leaves the batch with the reason `reviewed_alone` and integrates on its own",
            "One feature or one area alone is not a reason to group",
            "the same request (`RQ-n`), have the same parent task or a dependency between them",
            "code and its tests, or the backend and the screen of one change",
            "shared files are one sign, not the test",
            "Before a review start that is not a plan's, read `needs` and `needed_by` of each proposal with `get_proposal` and the running reviewers with `list_workers(role: \"reviewer\")`, and the full graph with `get_task_graph` only when those do not settle the grouping; never start such a reviewer without that read",
            "in its notice and in `related_tasks` (an open one with its `proposal`) and `plan_hint` of `get_proposal`",
            "call `create_review_plan` at once, before any reviewer starts",
            "a proposal reviewed alone can integrate minutes before its related proposal opens",
            "Start a review alone at once only when no related proposal waits for a review and no related task can still open a proposal",
            "never make a plan wait for a To do or In progress task only because it shares the area",
            "make the plan with the related tasks that are To do or In progress, or start the review alone when none is left",
        ] {
            assert!(lead.contains(wanted), "{wanted}");
        }
        assert!(!lead.contains("the same files or code"));
        // The rule comes right after the skill, ahead of every other step.
        let bullets: Vec<&str> = lead.lines().filter(|line| line.starts_with("- ")).collect();
        assert!(bullets[1].starts_with("- Put proposals in one group"));
        assert!(!lead.contains("then the open proposals of the same area"));
        let turn = first_turn(&StartFacts {
            role: Role::ReviewLead,
            name: &AgentName::parse("review").unwrap(),
            area: None,
            tasks: &[],
            proposals: &[],
            batch: None,
            coordinator: None,
            knowledge: false,
            instructions: None,
        });
        assert!(turn.contains("make a review plan with create_review_plan first"));
        assert!(
            turn.contains("Give each open proposal its own reviewer with start_worker")
                && turn.contains("only when they cannot work without each other"),
            "{turn}"
        );
        assert!(
            !turn.contains("feature") && !turn.contains("area"),
            "{turn}"
        );
    }

    #[test]
    fn first_turns_ask_for_an_intent_and_a_review_against_it() {
        let name = AgentName::parse("backend").unwrap();
        let tasks = [TaskId::from_number(4).unwrap()];
        let proposals = [ProposalId::from_number(2).unwrap()];
        let facts = |role, batch| StartFacts {
            role,
            name: &name,
            area: None,
            tasks: &tasks,
            proposals: &proposals,
            batch,
            coordinator: None,
            knowledge: false,
            instructions: None,
        };
        let worker = first_turn(&facts(Role::TaskWorker, None));
        assert!(
            worker.contains("update_proposal with an intent: a summary of how the change works in the code and parts that cover every changed file"),
            "{worker}"
        );
        for batch in [None, ReviewBatchId::from_number(1)] {
            let reviewer = first_turn(&facts(Role::Reviewer, batch));
            assert!(reviewer.contains("intent"), "{reviewer}");
        }
    }

    #[test]
    fn workers_get_their_claims_from_their_lead_and_never_claim() {
        for role in [Role::TaskWorker, Role::Reviewer] {
            let prompt = role.prompt();
            assert!(prompt.contains("`worker_claim_denied`"), "{role:?}");
            assert!(prompt.contains("gave you"), "{role:?}");
        }
        assert!(!Role::TaskWorker.prompt().contains("Claim each task"));
        assert!(!Role::Reviewer.prompt().contains("make a batch with"));
        assert!(Role::TaskWorker.prompt().contains("When your task is Done"));
        assert!(
            Role::AreaLead
                .prompt()
                .contains("Do not call `claim_task` yourself")
        );
    }

    #[test]
    fn an_area_lead_and_a_task_worker_leave_reviews_to_the_review_lead() {
        for role in [Role::AreaLead, Role::TaskWorker] {
            let prompt = role.prompt();
            assert!(
                prompt.contains("Do not claim or review proposals"),
                "{role:?}"
            );
            assert!(
                prompt.contains("tell the review lead with `send_message`"),
                "{role:?}"
            );
        }
    }

    #[test]
    fn a_task_worker_syncs_to_continue_from_a_reviewer_version() {
        let prompt = Role::TaskWorker.prompt();
        assert!(prompt.contains("A reviewer may fix your proposal itself"));
        assert!(prompt.contains(
            "Before you work in the workspace again, call `sync_workspace`: it writes that version into your files"
        ));
        assert!(prompt.contains(
            "until then `record_changes` and `update_proposal` fail with `workspace_write_unfinished`"
        ));
    }

    #[test]
    fn limits_count_each_short_lived_role_and_never_a_lead() {
        let limits = WorkerLimits {
            task_worker: 4,
            reviewer: 3,
            max_per_area: None,
        };
        let web = area("web");
        assert!(check_limits(limits, Role::TaskWorker, 3, Some((&web, 3))).is_ok());
        let full = check_limits(limits, Role::TaskWorker, 4, Some((&web, 4))).unwrap_err();
        assert_eq!(full.code(), codes::WORKER_LIMIT_REACHED);
        assert_eq!(
            full.details().unwrap()["role"],
            serde_json::json!("task_worker")
        );
        assert_eq!(full.details().unwrap()["max"], serde_json::json!(4));
        assert!(full.hint().unwrap().contains("task_worker limit is 4"));
        assert!(full.hint().unwrap().contains("set_worker_limits"));
        assert!(check_limits(limits, Role::Reviewer, 2, None).is_ok());
        let reviewers = check_limits(limits, Role::Reviewer, 3, None).unwrap_err();
        assert!(reviewers.hint().unwrap().contains("reviewer limit is 3"));
        for lead in [Role::AreaLead, Role::ReviewLead] {
            assert!(check_limits(limits, lead, 100, Some((&web, 100))).is_ok());
        }

        let per_area = WorkerLimits {
            max_per_area: Some(2),
            ..limits
        };
        assert!(check_limits(per_area, Role::TaskWorker, 3, Some((&web, 1))).is_ok());
        assert!(check_limits(per_area, Role::TaskWorker, 3, None).is_ok());
        let area_full = check_limits(per_area, Role::TaskWorker, 2, Some((&web, 2))).unwrap_err();
        assert_eq!(area_full.code(), codes::WORKER_LIMIT_REACHED);
        assert_eq!(
            area_full.details().unwrap()["area"],
            serde_json::json!("web")
        );
        assert!(area_full.hint().unwrap().contains("limit of area web is 2"));
        assert!(area_full.hint().unwrap().contains("set_worker_limits"));
    }

    #[test]
    fn a_limit_of_zero_is_reported_before_a_full_limit() {
        let web = area("web");
        let refused = |task_worker, max_per_area, running, in_area: Option<u64>| {
            let limits = WorkerLimits {
                task_worker,
                reviewer: 3,
                max_per_area: Some(max_per_area),
            };
            let in_area = in_area.map(|count| (&web, count));
            check_limits(limits, Role::TaskWorker, running, in_area).unwrap_err()
        };
        let details = |error: &FoldError| serde_json::json!(error.details());
        let role = |max: u64| serde_json::json!({ "role": "task_worker", "max": max });
        let per_area = |max: u64| serde_json::json!({ "role": "task_worker", "area": "web", "max_per_area": max });

        let area_zero = refused(2, 0, 2, Some(0));
        assert_eq!(details(&area_zero), per_area(0));
        assert_eq!(
            area_zero.hint(),
            Some("ask the main agent or a human to raise max_per_area with set_worker_limits")
        );
        assert_eq!(details(&refused(0, 2, 0, Some(2))), role(0));
        assert_eq!(details(&refused(0, 0, 0, Some(0))), role(0));
        assert_eq!(details(&refused(2, 2, 2, Some(2))), role(2));
        assert_eq!(details(&refused(2, 0, 2, None)), role(2));
    }

    #[test]
    fn a_task_without_the_area_label_is_outside() {
        let web = LabelName::parse("web").unwrap();
        let api = LabelName::parse("api").unwrap();
        let one = TaskId::from_number(1).unwrap();
        let two = TaskId::from_number(2).unwrap();
        let tasks = vec![(one, vec![web.clone()]), (two, vec![api])];
        assert_eq!(outside_area(&web, &tasks), Some(two));
        assert_eq!(outside_area(&web, &tasks[..1]), None);
    }

    #[test]
    fn default_names_follow_the_role_and_fit_the_limit() {
        let web = area("web");
        let name = |role, area, n| default_worker_name(role, area, n).unwrap().to_string();
        assert_eq!(name(Role::AreaLead, Some(&web), 1), "web-lead");
        assert_eq!(name(Role::TaskWorker, Some(&web), 2), "web-worker-2");
        assert_eq!(name(Role::ReviewLead, None, 1), "review-lead");
        assert_eq!(name(Role::Reviewer, None, 3), "reviewer-3");
        assert_eq!(name(Role::AreaLead, None, 0), "area-lead");
        assert_eq!(name(Role::TaskWorker, None, 0), "task-worker");
        let long = area(&"a".repeat(32));
        let task_worker = name(Role::TaskWorker, Some(&long), 12);
        assert!(
            task_worker.len() <= 32 && task_worker.ends_with("-worker-12"),
            "{task_worker}"
        );
    }

    #[test]
    fn session_ids_are_version_4_uuids() {
        let id = session_uuid([0xff; 16]);
        assert_eq!(id, "ffffffff-ffff-4fff-bfff-ffffffffffff");
        assert_eq!(
            session_uuid([0; 16]),
            "00000000-0000-4000-8000-000000000000"
        );
    }

    #[test]
    fn the_first_turn_names_the_role_the_binding_and_the_instructions() {
        let web = area("web");
        let label = LabelName::parse("frontend").unwrap();
        let lead = AgentName::parse("web-lead").unwrap();
        let task_worker = AgentName::parse("web-worker").unwrap();
        let task = TaskId::from_number(4).unwrap();
        let proposal = ProposalId::from_number(2).unwrap();
        let lead_turn = first_turn(&StartFacts {
            role: Role::AreaLead,
            name: &lead,
            area: Some((&web, &label)),
            tasks: &[],
            proposals: &[],
            batch: None,
            coordinator: None,
            knowledge: false,
            instructions: Some("  Start with the board.  "),
        });
        assert!(lead_turn.contains("area lead of area web"));
        assert!(lead_turn.contains("labelled frontend"));
        assert!(lead_turn.ends_with("\n\nStart with the board."));
        let task_worker_turn = first_turn(&StartFacts {
            role: Role::TaskWorker,
            name: &task_worker,
            area: Some((&web, &label)),
            tasks: &[task],
            proposals: &[],
            batch: None,
            coordinator: None,
            knowledge: false,
            instructions: Some(" "),
        });
        assert!(task_worker_turn.contains("task worker for T-4"));
        assert!(!task_worker_turn.contains("\n\n"));
        assert!(!task_worker_turn.contains("compact team"));
        let main = AgentName::parse("main").unwrap();
        let direct_turn = first_turn(&StartFacts {
            role: Role::TaskWorker,
            name: &task_worker,
            area: Some((&web, &label)),
            tasks: &[task],
            proposals: &[],
            batch: None,
            coordinator: Some(&main),
            knowledge: false,
            instructions: None,
        });
        assert!(
            direct_turn.contains("main started you in the compact team, so send main with send_message what your steps send your area lead"),
            "{direct_turn}"
        );
        assert!(direct_turn.contains("the review lead gives your proposal to a reviewer"));
        assert!(!direct_turn.contains(KNOWLEDGE_ON));
        let knowing = first_turn(&StartFacts {
            role: Role::TaskWorker,
            name: &task_worker,
            area: Some((&web, &label)),
            tasks: &[task],
            proposals: &[],
            batch: None,
            coordinator: None,
            knowledge: true,
            instructions: Some("Start with the board."),
        });
        assert!(
            knowing.contains(&format!("{KNOWLEDGE_ON}\n\nStart with the board.")),
            "{knowing}"
        );
        let reviewer_turn = first_turn(&StartFacts {
            role: Role::Reviewer,
            name: &task_worker,
            area: None,
            tasks: &[],
            proposals: &[proposal],
            batch: None,
            coordinator: None,
            knowledge: false,
            instructions: None,
        });
        assert!(reviewer_turn.contains("reviewer for P-2"));
        assert!(reviewer_turn.contains("create_review_checkout"));
        let other = ProposalId::from_number(3).unwrap();
        let batch_turn = first_turn(&StartFacts {
            role: Role::Reviewer,
            name: &task_worker,
            area: None,
            tasks: &[],
            proposals: &[proposal, other],
            batch: ReviewBatchId::from_number(7),
            coordinator: None,
            knowledge: false,
            instructions: None,
        });
        assert!(batch_turn.contains("reviewer for P-2, P-3"));
        assert!(batch_turn.contains("in batch rb-7"));
        assert!(!batch_turn.contains("create_review_batch"));
        assert!(task_worker_turn.contains("gave you the claim"));
        assert!(!task_worker_turn.contains("claim_task"));
        for role in [Role::ReviewLead, Role::AreaLead] {
            let turn = first_turn(&StartFacts {
                role,
                name: &lead,
                area: None,
                tasks: &[],
                proposals: &[],
                batch: None,
                coordinator: None,
                knowledge: false,
                instructions: None,
            });
            assert!(turn.starts_with("fold started you as web-lead"));
        }
    }

    #[test]
    fn a_catch_up_names_what_waits_for_the_lead_and_nothing_when_nothing_waits() {
        let web = area("web");
        let tasks: Vec<TaskId> = (1..=3).filter_map(TaskId::from_number).collect();
        let proposals = [ProposalId::from_number(4).unwrap()];
        let facts = |role, tasks, proposals| CatchUpFacts {
            role,
            area: Some(&web),
            tasks,
            proposals,
            plans: &[],
        };
        let lead = catch_up_turn(&facts(Role::AreaLead, &tasks, &[])).unwrap();
        assert!(
            lead.starts_with(
                "These tasks of area web are ready and wait for a task worker: T-1, T-2, T-3."
            ),
            "{lead}"
        );
        assert!(
            lead.contains("get_ready_tasks") && lead.contains("start_worker"),
            "{lead}"
        );
        let review = catch_up_turn(&CatchUpFacts {
            area: None,
            ..facts(Role::ReviewLead, &[], &proposals)
        })
        .unwrap();
        assert!(
            review.contains("no reviewer works on them: P-4."),
            "{review}"
        );
        assert!(!review.contains("yourself"), "{review}");
        assert!(
            review.contains("list_proposals")
                && review.contains("start_worker")
                && review.contains(
                    "give each proposal its own reviewer, and put proposals in one group only when they cannot work without each other"
                ),
            "{review}"
        );
        assert!(
            !review.contains("feature") && !review.contains("area"),
            "{review}"
        );
        let plans = [ReviewPlanId::from_number(2).unwrap()];
        let planned = catch_up_turn(&CatchUpFacts {
            area: None,
            plans: &plans,
            ..facts(Role::ReviewLead, &[], &[])
        })
        .unwrap();
        assert!(
            planned.starts_with("These review plans of yours are open: rp-2.")
                && planned.contains("get_review_plan")
                && planned.contains("start_worker"),
            "{planned}"
        );
        assert_eq!(catch_up_turn(&facts(Role::AreaLead, &[], &proposals)), None);
        assert_eq!(catch_up_turn(&facts(Role::ReviewLead, &tasks, &[])), None);
        for role in [Role::TaskWorker, Role::Reviewer] {
            assert_eq!(catch_up_turn(&facts(role, &tasks, &proposals)), None);
        }
        let many: Vec<TaskId> = (1..=25).filter_map(TaskId::from_number).collect();
        let long = catch_up_turn(&facts(Role::AreaLead, &many, &[])).unwrap();
        assert!(long.contains("T-20 and 5 more."), "{long}");
        assert!(!long.contains("T-21"), "{long}");
    }
}
