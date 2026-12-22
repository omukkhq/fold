use axum::Json;
use axum::extract::{Path, State};
use axum::http::StatusCode;
use axum::http::request::Parts;
use std::collections::BTreeMap;

use fold_core::accounts::{AccountName, SwitchOutcome, SwitchResult};
use fold_core::config::{RoleConfig, Runtime};
use fold_core::effort::Effort;
use fold_core::policy::TeamMode;
use fold_core::profiles::looks_like_credential;
use fold_core::roles::{
    AreaProfile, AreaProfileChange, AreaProfileRequest, WorkerLimits, WorkerLimitsChange,
};
use fold_core::{AgentName, AreaName, FoldError, LabelName, ProjectConfig, Role, Timestamp};
use fold_store::agents::{AreaRow, PreviousSessionRow, WorkerProcessRow};
use serde::{Deserialize, Serialize};
use utoipa::ToSchema;
use utoipa_axum::router::OpenApiRouter;
use utoipa_axum::routes;

use super::super::actor::Human;
use super::super::error::{ApiError, ApiJson, ErrorEnvelope, fold};
use super::super::{Project, Transport};
use crate::daemon::AppState;
use crate::services::agents::workers::account::{
    AccountChoice, EffortChange, LoginKind, ProviderAccounts, RoleChange, SettingsChange,
};
use crate::services::agents::{
    AccountSwitch, PauseState, ProjectAccount, QueueEntry, StartWorker, TeamModeState, WaitingFor,
    WorkerFacts, peers,
};
use crate::socket::SocketPeer;

pub fn routes() -> OpenApiRouter<AppState> {
    OpenApiRouter::new()
        .routes(routes!(list_workers, start_worker))
        .routes(routes!(stop_worker))
        .routes(routes!(restart_worker))
        .routes(routes!(continue_worker))
        .routes(routes!(define_area))
        .routes(routes!(update_area))
        .routes(routes!(set_worker_limits))
        .routes(routes!(pause_project))
        .routes(routes!(resume_project))
        .routes(routes!(set_team_mode))
        .routes(routes!(set_project_account))
        .routes(routes!(retry_account_switch))
        .routes(routes!(set_agent_settings))
        .routes(routes!(apply_role_settings))
        .routes(routes!(list_omp_models))
}

/// The areas and the workers the screens show.
#[derive(Debug, Serialize, ToSchema)]
pub struct WorkerList {
    /// In name order, without the built-in area Main, which has no lead and no profile.
    pub areas: Vec<AreaEntry>,
    /// The label of the built-in area Main: a task with it belongs to the main agent, which builds it itself, and a human approves its proposal.
    #[schema(example = "main")]
    pub main_label: String,
    /// Every worker that is not stopped and the 5 that stopped last, in start order.
    pub workers: Vec<WorkerEntry>,
    /// Settings for new assignments; empty when fold cannot read `.fold/config.toml`.
    pub roles: Vec<RoleEntry>,
    /// The current worker limits; null when fold cannot read `.fold/config.toml`.
    #[schema(required = true)]
    pub limits: Option<LimitsEntry>,
    pub pause: PauseEntry,
    pub team: TeamModeEntry,
    pub knowledge: crate::http::tasks::knowledge::KnowledgeSwitchEntry,
    /// Whether `supervised = true` under `[main]` has fold run the main agent as the worker of role `main`; false when fold cannot read `.fold/config.toml`. With it off, the main agent is the user's own `fld claude` session or `fld omp` window, and a row of role `main` is left from a time it was on.
    pub main_supervised: bool,
    pub account: ProjectAccountEntry,
    /// The selection of each provider the project or the host names, Anthropic first, with the logins a person can choose.
    pub providers: Vec<ProviderAccountsEntry>,
    /// Each runtime a role can use, and the provider its launches always use when the model does not decide it.
    pub runtimes: Vec<RuntimeEntry>,
    /// The task worker and reviewer starts that wait for a place, in the order fold runs them.
    pub queue: Option<Vec<QueuedStartEntry>>,
}

/// Why a waiting worker start has not started, as a pass of the queue finds it now:
/// - `next`: nothing holds it; the next pass starts it.
/// - `owed_resume`: a resume that fold owes the stopped worker `owed_agent` takes the free place first.
/// - `setup_of_main`: a task worker start waits while the setup preflight of main runs.
/// - `setup_of_main_failed`: the newest setup preflight of main failed, and no human let task worker starts continue.
/// - `role_limit`: the running workers fill the limit of the start's role.
/// - `area_limit`: the running workers fill the limit of the start's area.
/// - `project_paused`: the agents of the project are paused.
/// - `goal_paused`: a person paused the goal of one of its tasks; the starts of other goals go on.
/// - `drops`: its work is taken or has ended, the worker it restarts runs again, or its start refuses it for a cause of its own, such as a task on hold; the next pass drops it.
/// - `retry`: its last try failed for a cause that passes, or fold cannot read what decides it now, such as a `.fold/config.toml` that does not parse; a later pass tries it again.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, ToSchema)]
#[serde(rename_all = "snake_case")]
pub enum QueueWaitReason {
    Next,
    OwedResume,
    SetupOfMain,
    SetupOfMainFailed,
    RoleLimit,
    AreaLimit,
    ProjectPaused,
    GoalPaused,
    Drops,
    Retry,
}

impl From<&WaitingFor> for QueueWaitReason {
    fn from(reason: &WaitingFor) -> Self {
        match reason {
            WaitingFor::Next => Self::Next,
            WaitingFor::OwedResume { .. } => Self::OwedResume,
            WaitingFor::SetupOfMain => Self::SetupOfMain,
            WaitingFor::SetupOfMainFailed => Self::SetupOfMainFailed,
            WaitingFor::RoleLimit => Self::RoleLimit,
            WaitingFor::AreaLimit => Self::AreaLimit,
            WaitingFor::ProjectPaused => Self::ProjectPaused,
            WaitingFor::GoalPaused => Self::GoalPaused,
            WaitingFor::Drops => Self::Drops,
            WaitingFor::Retry => Self::Retry,
        }
    }
}

/// One worker start that waits for a place: a queued `start_worker`, or the queued `restart_worker` of the stopped worker `name`.
#[derive(Debug, Serialize, ToSchema)]
pub struct QueuedStartEntry {
    /// 1 runs first.
    pub position: usize,
    pub role: WorkerRole,
    pub area: Option<String>,
    /// The agent name the start asked for, or the worker a queued restart starts again.
    pub name: Option<String>,
    #[schema(example = json!(["T-12"]))]
    pub tasks: Vec<String>,
    #[schema(example = json!(["P-3"]))]
    pub proposals: Vec<String>,
    /// The review plan a reviewer starts for.
    pub plan: Option<String>,
    /// Whether it goes before every start without priority.
    pub priority: bool,
    /// Who queued it: an agent such as `web-lead`, or a human such as `human:tanim`.
    pub queued_by: String,
    /// UTC milliseconds of the queueing.
    #[schema(value_type = i64)]
    pub queued_at: Timestamp,
    /// Why it waits now.
    pub waiting_for: QueueWaitReason,
    /// The stopped worker whose owed resume goes first, with `waiting_for` `owed_resume`; else null.
    pub owed_agent: Option<String>,
}

impl From<QueueEntry> for QueuedStartEntry {
    fn from(entry: QueueEntry) -> Self {
        Self {
            position: entry.position,
            role: entry.role.into(),
            area: entry.area.map(|area| area.to_string()),
            name: entry.name.map(|name| name.to_string()),
            tasks: entry.tasks.iter().map(ToString::to_string).collect(),
            proposals: entry.proposals.iter().map(ToString::to_string).collect(),
            plan: entry.plan.map(|plan| plan.to_string()),
            priority: entry.priority,
            queued_by: entry.queued_by,
            queued_at: entry.queued_at,
            owed_agent: match &entry.waiting_for {
                WaitingFor::OwedResume { agent, .. } => Some(agent.to_string()),
                _ => None,
            },
            waiting_for: (&entry.waiting_for).into(),
        }
    }
}

/// The Claude account selected for future launches, not evidence that each worker has switched. The host offers account names, never credentials.
#[derive(Debug, Serialize, ToSchema)]
pub struct ProjectAccountEntry {
    /// The account that `.fold/config.toml` names; `default`, Claude Code's own login, when it names none, also when that login is gone from the host.
    #[schema(example = "work-a")]
    pub account: String,
    /// The accounts a person can choose: `default` first while Claude Code has its own login on the host, then the named accounts in name order.
    pub accounts: Vec<String>,
}

fn account_label(name: &AccountName) -> String {
    if looks_like_credential(name.as_str()) {
        "[redacted]".to_owned()
    } else {
        name.to_string()
    }
}

fn account_choices(accounts: Vec<AccountName>) -> Vec<String> {
    accounts
        .into_iter()
        .filter(|name| !looks_like_credential(name.as_str()))
        .map(|name| name.to_string())
        .collect()
}

impl From<ProjectAccount> for ProjectAccountEntry {
    fn from(view: ProjectAccount) -> Self {
        Self {
            account: account_label(&view.account),
            accounts: account_choices(view.accounts),
        }
    }
}

/// One login a person can select for a provider. The host offers account names, never credentials.
#[derive(Debug, Serialize, ToSchema)]
pub struct AccountChoiceEntry {
    #[schema(example = "work-a")]
    pub name: String,
    /// The harnesses this account holds a login of, Claude Code first: an Anthropic account can hold a Claude Code login and an omp login, an account of another provider only an omp login. Empty for `default`, which is the own login of whichever harness a role runs on.
    pub runtimes: Vec<WorkerRuntime>,
    /// Whether the account holds a login of every harness that a role whose model goes to this provider runs on, and none of them is draining or disabled. Each role uses the login of its own harness, never the other one.
    pub usable: bool,
    /// Each login of the account, in the order of `runtimes`; empty for `default`.
    pub logins: Vec<ChoiceLoginEntry>,
}

/// How fold holds a login:
/// - `setup_token`: a `claude setup-token` token that fold stores privately on the host and gives to workers in their environment.
/// - `native`: a Claude Code login in a private folder of its own, whose files stay with Claude Code.
/// - `omp`: a login in a private omp profile.
#[derive(Debug, Clone, Copy, Serialize, ToSchema)]
#[serde(rename_all = "snake_case")]
pub enum LoginKindEntry {
    SetupToken,
    Native,
    Omp,
}

/// One login of an account choice.
#[derive(Debug, Serialize, ToSchema)]
pub struct ChoiceLoginEntry {
    pub runtime: WorkerRuntime,
    pub kind: LoginKindEntry,
    pub status: super::logins::LoginStatusEntry,
    /// Whether its check is one small paid model turn, which a person confirms; an omp check sends no prompt.
    pub paid_check: bool,
}

impl From<AccountChoice> for AccountChoiceEntry {
    fn from(choice: AccountChoice) -> Self {
        Self {
            name: account_label(&choice.name),
            runtimes: choice.runtimes.into_iter().map(Into::into).collect(),
            usable: choice.usable,
            logins: choice
                .logins
                .into_iter()
                .map(|login| ChoiceLoginEntry {
                    runtime: login.runtime.into(),
                    kind: match login.kind {
                        LoginKind::SetupToken => LoginKindEntry::SetupToken,
                        LoginKind::Native => LoginKindEntry::Native,
                        LoginKind::Omp => LoginKindEntry::Omp,
                    },
                    paid_check: login.runtime == Runtime::Claude,
                    status: login.status.into(),
                })
                .collect(),
        }
    }
}

/// The selection of one provider for future launches, not evidence that each worker has switched or that the provider will accept a turn.
#[derive(Debug, Serialize, ToSchema)]
pub struct ProviderAccountsEntry {
    /// The provider id as omp names it, such as `anthropic` or `openai-codex`.
    #[schema(example = "anthropic")]
    pub provider: String,
    /// The selected account; `default` when the project selects none, which is each harness's own login.
    #[schema(example = "default")]
    pub account: String,
    /// The logins a person can choose, `default` first.
    pub choices: Vec<AccountChoiceEntry>,
    /// The names of the usable `choices`, in the same order.
    pub accounts: Vec<String>,
    /// The runtimes of the roles whose model goes to this provider now.
    pub runtimes: Vec<WorkerRuntime>,
    /// What the latest selection a person saved for this provider achieved; left out without a saved selection, and when the project selects another account than the latest saved one, as after a hand edit of the config.
    #[serde(skip_serializing_if = "Option::is_none")]
    #[schema(required = false)]
    pub switch: Option<AccountSwitchEntry>,
}

/// Where one managed agent stands in the move to the selected account.
#[derive(Debug, Clone, Copy, Serialize, ToSchema)]
#[serde(rename_all = "snake_case")]
pub enum SwitchOutcomeEntry {
    /// Runs on another login and moves at its next safe boundary, or waits for a login it can bind.
    Pending,
    /// Moved: its latest launch bound the selected account. An idle lead with no work keeps no process until work comes.
    Applied,
    /// Failed after the selection before it moved: before a launch on the selected account, or on it before any turn succeeded, as a refused login does. A retry starts it again.
    Failed,
}

impl From<SwitchOutcome> for SwitchOutcomeEntry {
    fn from(outcome: SwitchOutcome) -> Self {
        match outcome {
            SwitchOutcome::Pending => Self::Pending,
            SwitchOutcome::Applied => Self::Applied,
            SwitchOutcome::Failed => Self::Failed,
        }
    }
}

/// What a selection achieved over every agent it concerns: `partially_applied` while some agents moved to it and some failed.
#[derive(Debug, Clone, Copy, Serialize, ToSchema)]
#[serde(rename_all = "snake_case")]
pub enum SwitchResultEntry {
    Pending,
    Applied,
    PartiallyApplied,
    Failed,
}

impl From<SwitchResult> for SwitchResultEntry {
    fn from(result: SwitchResult) -> Self {
        match result {
            SwitchResult::Pending => Self::Pending,
            SwitchResult::Applied => Self::Applied,
            SwitchResult::PartiallyApplied => Self::PartiallyApplied,
            SwitchResult::Failed => Self::Failed,
        }
    }
}

/// One managed agent whose model goes to the provider.
#[derive(Debug, Serialize, ToSchema)]
pub struct SwitchAgentEntry {
    #[schema(example = "web-worker")]
    pub name: String,
    pub outcome: SwitchOutcomeEntry,
    /// Why a failed agent failed, such as `spawn`, `account_not_found` or `exited`; null otherwise.
    #[schema(required = true)]
    pub reason: Option<String>,
}

/// The latest selection a person saved for a provider and where each agent on the provider stands. The selection is no proof that each agent moved: only an `applied` agent's latest launch bound it, and only a running process proves the login in use. An agent that failed after a turn succeeded on the selected login, or because its fold MCP server did not connect, moved and is left out.
#[derive(Debug, Serialize, ToSchema)]
pub struct AccountSwitchEntry {
    /// The account the selection replaced, which Switch back selects again; null when it was no account name.
    #[schema(required = true, example = "work-a")]
    pub previous: Option<String>,
    /// Who saved the selection, such as `human:ana`.
    pub by: String,
    /// UTC milliseconds of the selection.
    #[schema(value_type = i64)]
    pub selected_at: Timestamp,
    pub result: SwitchResultEntry,
    /// The managed agents on the provider in name order; a stopped agent, one that failed before the selection and one that failed after it moved are left out.
    pub agents: Vec<SwitchAgentEntry>,
}

impl From<AccountSwitch> for AccountSwitchEntry {
    fn from(switch: AccountSwitch) -> Self {
        Self {
            previous: switch
                .previous
                .filter(|name| !looks_like_credential(name.as_str()))
                .map(|name| name.to_string()),
            by: switch.by,
            selected_at: switch.selected_at,
            result: switch.result.into(),
            agents: switch
                .agents
                .into_iter()
                .map(|agent| SwitchAgentEntry {
                    name: agent.agent.to_string(),
                    outcome: agent.outcome.into(),
                    reason: agent.reason,
                })
                .collect(),
        }
    }
}

impl ProviderAccountsEntry {
    fn with_switch(view: ProviderAccounts, switches: &mut BTreeMap<String, AccountSwitch>) -> Self {
        let switch = switches.remove(&view.provider).map(Into::into);
        Self {
            switch,
            ..view.into()
        }
    }
}

impl From<ProviderAccounts> for ProviderAccountsEntry {
    fn from(view: ProviderAccounts) -> Self {
        Self {
            switch: None,
            provider: view.provider,
            account: account_label(&view.account),
            accounts: account_choices(
                view.choices
                    .iter()
                    .filter(|choice| choice.usable)
                    .map(|choice| choice.name.clone())
                    .collect(),
            ),
            choices: view
                .choices
                .into_iter()
                .filter(|choice| !looks_like_credential(choice.name.as_str()))
                .map(Into::into)
                .collect(),
            runtimes: view.runtimes.into_iter().map(Into::into).collect(),
        }
    }
}

/// A runtime and, for Claude Code, the one provider its launches use. An omp role's provider is the part of its model before the first `/`.
#[derive(Debug, Serialize, ToSchema)]
pub struct RuntimeEntry {
    pub runtime: WorkerRuntime,
    /// `anthropic` for Claude Code; null for omp, whose model names the provider.
    #[schema(required = true, example = "anthropic")]
    pub provider: Option<String>,
    /// A role on this runtime must name its model, because the runtime has no role default.
    pub requires_model: bool,
    /// The efforts a role on this runtime can set, lowest first. An omp model can list fewer; see the omp model list.
    pub efforts: Vec<WorkerEffort>,
}

fn runtime_entries() -> Vec<RuntimeEntry> {
    Runtime::ALL
        .into_iter()
        .map(|runtime| RuntimeEntry {
            runtime: runtime.into(),
            provider: (runtime == Runtime::Claude).then(|| fold_core::config::ANTHROPIC.to_owned()),
            requires_model: runtime
                .check_models(Role::Reviewer, None, std::iter::empty())
                .is_err(),
            efforts: Effort::for_runtime(runtime).map(Into::into).collect(),
        })
        .collect()
}

/// One chat model omp lists for a login on the host.
#[derive(Debug, Serialize, ToSchema)]
pub struct OmpModelEntry {
    /// The model as an omp role names it, `provider/id`.
    #[schema(example = "anthropic/claude-sonnet-5-5")]
    pub selector: String,
    #[schema(example = "anthropic")]
    pub provider: String,
    /// omp's display name of the model.
    #[schema(example = "Claude Sonnet 5.5")]
    pub name: String,
    /// Whether omp knows the model's price; without one, fold keeps the cost of its turns unknown.
    pub priced: bool,
    /// The efforts omp runs the model at, lowest first; an omp role's effort must be one of them.
    pub efforts: Vec<WorkerEffort>,
}

/// The models an omp role can name now.
#[derive(Debug, Serialize, ToSchema)]
pub struct OmpModelList {
    /// In selector order; empty when omp lists none or cannot be run.
    pub models: Vec<OmpModelEntry>,
    /// Why the list is empty or partial, such as omp missing from the host PATH; null when omp answered.
    #[schema(required = true)]
    pub problem: Option<String>,
}

fn default_provider() -> String {
    fold_core::config::ANTHROPIC.to_owned()
}

/// The account a person chooses for the project.
#[derive(Debug, Deserialize, ToSchema)]
#[serde(deny_unknown_fields)]
pub struct SetProjectAccountBody {
    /// The provider id as omp names it; defaults to `anthropic` for existing clients.
    #[serde(default = "default_provider")]
    #[schema(required = false, example = "openai-codex")]
    pub provider: String,
    /// A named login. Null, `default` and `system-default` select the own login of whichever harness a role runs on.
    #[serde(deserialize_with = "Option::deserialize")]
    #[schema(required = true, example = "work-a")]
    pub account: Option<String>,
    /// The provider's selection the person saw. While the project selects another account, a change to a third one is refused with `stale_version`; a request for the account already selected changes nothing. An empty string stands for `default`. Clients that leave it out are not checked.
    #[serde(default)]
    pub expected_account: Option<String>,
}

/// The agents a person starts again after they failed on the provider's selected account.
#[derive(Debug, Deserialize, ToSchema)]
#[serde(deny_unknown_fields)]
pub struct RetryAccountSwitchBody {
    /// The provider id as omp names it.
    #[schema(example = "anthropic")]
    pub provider: String,
    /// The provider's selection the person saw; a different selection now refuses the retry with `stale_version`. An empty string stands for `default`.
    #[schema(example = "work-b")]
    pub expected_account: String,
    /// The failed agents to start again. An agent that is no longer failed, as after a retry whose answer was lost, is left as it is.
    #[schema(example = json!(["web-worker"]))]
    pub agents: Vec<String>,
}

/// Whether the project's agents are paused. While paused, fold runs no worker process; a worker that was working, idle or starting keeps that state and runs again in its own session at the resume.
#[derive(Debug, Serialize, ToSchema)]
pub struct PauseEntry {
    /// UTC milliseconds of the pause; null while the agents are not paused.
    #[schema(value_type = Option<i64>, required = true)]
    pub paused_since: Option<Timestamp>,
    /// Who paused the agents, such as `human:ana` or the main agent's name; null while they are not paused.
    #[schema(required = true)]
    pub paused_by: Option<String>,
}

impl From<PauseState> for PauseEntry {
    fn from(state: PauseState) -> Self {
        Self {
            paused_since: state.paused_since,
            paused_by: state.paused_by,
        }
    }
}

/// Who starts the task workers of the project:
/// - `standard`: only an area lead starts a task worker; the mode of a project that never chose one.
/// - `compact`: the main agent also starts the task worker of a task whose area has no lead. Review stays with the review lead and its reviewers.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
#[serde(rename_all = "snake_case")]
pub enum TeamModeName {
    Standard,
    Compact,
}

impl From<TeamMode> for TeamModeName {
    fn from(mode: TeamMode) -> Self {
        match mode {
            TeamMode::Standard => Self::Standard,
            TeamMode::Compact => Self::Compact,
        }
    }
}

impl From<TeamModeName> for TeamMode {
    fn from(mode: TeamModeName) -> Self {
        match mode {
            TeamModeName::Standard => Self::Standard,
            TeamModeName::Compact => Self::Compact,
        }
    }
}

/// The project's team mode and the newest choice of it.
#[derive(Debug, Serialize, ToSchema)]
pub struct TeamModeEntry {
    pub mode: TeamModeName,
    /// Who chose the mode, such as `human:ana`; null for a project that never chose.
    #[schema(required = true)]
    pub set_by: Option<String>,
    /// UTC milliseconds of the choice; null for a project that never chose.
    #[schema(value_type = Option<i64>, required = true)]
    pub set_at: Option<Timestamp>,
}

impl From<TeamModeState> for TeamModeEntry {
    fn from(state: TeamModeState) -> Self {
        let (set_by, set_at) = state.set.unzip();
        Self {
            mode: state.mode.into(),
            set_by,
            set_at,
        }
    }
}

#[derive(Debug, Deserialize, ToSchema)]
#[serde(deny_unknown_fields)]
pub struct TeamModeBody {
    pub mode: TeamModeName,
}

/// The `[workers]` limits: how many short-lived workers run at once.
#[derive(Debug, Serialize, ToSchema)]
pub struct LimitsEntry {
    /// The most task workers that run at once.
    #[schema(example = 4)]
    pub task_worker: u64,
    /// The most reviewers that run at once.
    #[schema(example = 3)]
    pub reviewer: u64,
    /// The most task workers that run at once in one area; null when an area has no limit of its own.
    #[schema(required = true, example = 2)]
    pub max_per_area: Option<u64>,
}

impl From<WorkerLimits> for LimitsEntry {
    fn from(limits: WorkerLimits) -> Self {
        Self {
            task_worker: limits.task_worker,
            reviewer: limits.reviewer,
            max_per_area: limits.max_per_area,
        }
    }
}

/// A change of the worker limits; a limit left out stays as it is.
#[derive(Debug, Deserialize, ToSchema)]
pub struct SetWorkerLimitsBody {
    /// The most task workers that run at once, a whole number with no upper bound; 0 lets none start.
    #[serde(default)]
    pub task_worker: Option<u64>,
    /// The most reviewers that run at once, a whole number with no upper bound; 0 lets none start.
    #[serde(default)]
    pub reviewer: Option<u64>,
    /// The most task workers that run at once in one area, a whole number with no upper bound; 0 lets none start.
    #[serde(default)]
    pub max_per_area: Option<u64>,
    /// True removes the limit of one area.
    #[serde(default)]
    pub clear_max_per_area: bool,
}

/// A worker role's settings from `.fold/config.toml`.
#[derive(Debug, Serialize, ToSchema)]
pub struct RoleEntry {
    pub role: WorkerRole,
    pub runtime: WorkerRuntime,
    /// The runtimes a person can choose for the role, from fold's support of each runtime for it; a saved runtime outside them is still `runtime`.
    pub runtime_choices: Vec<WorkerRuntime>,
    /// A conflicting setting of the role that must be resolved before enabling omp.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub omp_blocked: Option<&'static str>,
    /// An unsupported legacy model is not disclosed or editable here.
    #[serde(skip_serializing_if = "std::ops::Not::not")]
    #[schema(required = false)]
    pub model_unavailable: bool,
    /// The prompt cache time of the role's workers, `1h` or `5m`.
    #[schema(example = "1h")]
    pub cache_ttl: String,
    /// The model of the role's workers from `[roles.<role>] model`; null when the role sets none, so fold's default for the role applies, and for the main agent Claude Code's own choice.
    #[schema(required = true, example = "sonnet")]
    pub model: Option<String>,
    /// The effort fold passes at each launch of the role's workers, from `[roles.<role>] effort`; null when the role sets none, so its workers run at fold's default, medium, and an omp model that lists no medium at omp's own default.
    #[schema(required = true)]
    pub effort: Option<WorkerEffort>,
}

fn role_entries(config: &ProjectConfig) -> Vec<RoleEntry> {
    Role::ALL
        .into_iter()
        .map(|role| {
            let section = config.roles.get(role.as_str());
            let runtime = section
                .and_then(|section| section.runtime)
                .unwrap_or_default();
            let model = section.and_then(|section| section.model.as_deref());
            let model_unavailable = model.is_some_and(|model| !runtime.admits_model(model));
            let cache_ttl = section
                .and_then(|section| section.cache_ttl)
                .unwrap_or_else(|| role.default_cache_ttl());
            RoleEntry {
                role: role.into(),
                runtime: runtime.into(),
                runtime_choices: Runtime::ALL
                    .into_iter()
                    .filter(|choice| choice.supports(role))
                    .map(Into::into)
                    .collect(),
                cache_ttl: cache_ttl.as_str().to_owned(),
                model: model.filter(|_| !model_unavailable).map(str::to_owned),
                model_unavailable,
                effort: section.and_then(|section| section.effort).map(Into::into),
                omp_blocked: if Runtime::Omp.supports(role) {
                    section.and_then(RoleConfig::omp_blocked)
                } else {
                    None
                },
            }
        })
        .collect()
}

/// Only explicitly changed role rows are saved.
#[derive(Debug, Deserialize, ToSchema)]
#[serde(deny_unknown_fields)]
pub struct SetAgentSettingsBody {
    pub roles: Vec<RoleSettingsChange>,
    /// Required for a new data destination, in either direction.
    pub confirm_provider_change: bool,
}

#[derive(Debug, Deserialize, ToSchema)]
#[serde(deny_unknown_fields)]
pub struct RoleSettingsChange {
    pub role: WorkerRole,
    pub runtime: WorkerRuntime,
    /// Null clears the role's model rather than pinning a specific model.
    #[serde(deserialize_with = "Option::deserialize")]
    #[schema(required = true)]
    pub model: Option<String>,
    /// Null sets no effort for the role, so its workers run at fold's default, medium, and an omp model that lists no medium at omp's own default. Left out together with `expected_effort`, the role keeps the effort the file has.
    #[serde(default, deserialize_with = "present")]
    #[schema(value_type = Option<WorkerEffort>, required = false)]
    pub effort: Option<Option<WorkerEffort>>,
    pub expected_runtime: WorkerRuntime,
    #[serde(deserialize_with = "Option::deserialize")]
    #[schema(required = true)]
    pub expected_model: Option<String>,
    /// The role's effort when the change was previewed; a save refuses with `stale_version` when the file holds another. Required with `effort`, and left out only with it.
    #[serde(default, deserialize_with = "present")]
    #[schema(value_type = Option<WorkerEffort>, required = false)]
    pub expected_effort: Option<Option<WorkerEffort>>,
    /// The selected account of the destination provider when the change was previewed. Required for a provider change, including `default` for Claude Code's own login.
    #[serde(default)]
    pub expected_account: Option<String>,
}

/// A field that is there, null included, as `Some`; a missing one stays `None` through `#[serde(default)]`.
fn present<'de, D, T>(deserializer: D) -> Result<Option<Option<T>>, D::Error>
where
    D: serde::Deserializer<'de>,
    T: Deserialize<'de>,
{
    Option::<T>::deserialize(deserializer).map(Some)
}

/// Explicit consent to move one assignment, not a bulk change to running work.
#[derive(Debug, Deserialize, ToSchema)]
#[serde(deny_unknown_fields)]
pub struct ApplyRoleSettingsBody {
    /// The current session of the assignment.
    pub expected_session: String,
    /// The destination runtime, model and account the operator confirmed.
    pub expected_runtime: WorkerRuntime,
    #[serde(deserialize_with = "Option::deserialize")]
    #[schema(required = true)]
    pub expected_model: Option<String>,
    pub expected_account: String,
}

/// A part of the project that one area lead owns through one task label.
#[derive(Debug, Serialize, ToSchema)]
pub struct AreaEntry {
    #[schema(example = "web")]
    pub name: String,
    #[schema(example = "frontend")]
    pub label: String,
    /// The area lead's agent name; null until the first lead starts.
    #[schema(required = true, example = "web-lead")]
    pub lead: Option<String>,
    /// The instructions every worker of the area starts with; null for none.
    #[schema(required = true, example = "Draw the screens in Pencil.")]
    pub instructions: Option<String>,
    /// The model of the area's lead and task workers; null when the role's model applies.
    #[schema(required = true, example = "opus")]
    pub model: Option<String>,
    /// The MCP servers the area's lead and task workers load; null when the role's servers apply.
    #[schema(required = true, example = json!(["fold", "pencil"]))]
    pub mcp: Option<Vec<String>>,
    /// The Claude Code Bash rules the area's workers and the reviewers of its proposals get as `permissions.deny`, after the project's; null for none.
    #[schema(required = true, example = json!(["Bash(psql:*)"]))]
    pub deny_commands: Option<Vec<String>>,
}

/// The kinds of worker fold runs.
#[derive(Debug, Clone, Copy, Serialize, Deserialize, ToSchema)]
#[serde(rename_all = "snake_case")]
pub enum WorkerRole {
    AreaLead,
    ReviewLead,
    TaskWorker,
    Reviewer,
    /// The supervised main agent, which fold runs when the project's `[main] supervised` setting is on; nobody starts it.
    Main,
}

impl From<Role> for WorkerRole {
    fn from(role: Role) -> Self {
        match role {
            Role::AreaLead => Self::AreaLead,
            Role::ReviewLead => Self::ReviewLead,
            Role::TaskWorker => Self::TaskWorker,
            Role::Reviewer => Self::Reviewer,
            Role::Main => Self::Main,
        }
    }
}

impl From<WorkerRole> for Role {
    fn from(role: WorkerRole) -> Self {
        match role {
            WorkerRole::AreaLead => Self::AreaLead,
            WorkerRole::ReviewLead => Self::ReviewLead,
            WorkerRole::TaskWorker => Self::TaskWorker,
            WorkerRole::Reviewer => Self::Reviewer,
            WorkerRole::Main => Self::Main,
        }
    }
}

/// `starting` until the runtime reports its session, `working` during a turn, `idle` between turns, `stopping` while fold ends the process, then `stopped` or `failed`.
#[derive(Debug, Clone, Copy, Serialize, ToSchema)]
#[serde(rename_all = "snake_case")]
pub enum WorkerProcessState {
    Starting,
    Working,
    Idle,
    Stopping,
    Stopped,
    Failed,
}

impl From<fold_core::WorkerState> for WorkerProcessState {
    fn from(state: fold_core::WorkerState) -> Self {
        use fold_core::WorkerState as S;
        match state {
            S::Starting => Self::Starting,
            S::Working => Self::Working,
            S::Idle => Self::Idle,
            S::Stopping => Self::Stopping,
            S::Stopped => Self::Stopped,
            S::Failed => Self::Failed,
        }
    }
}

/// The cause outside a worker that its last turn waits for.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, ToSchema)]
#[serde(rename_all = "snake_case")]
pub enum TurnWaitReason {
    Network,
    UsageLimit,
    Login,
}

impl From<fold_core::turn_waits::WaitReason> for TurnWaitReason {
    fn from(reason: fold_core::turn_waits::WaitReason) -> Self {
        match reason {
            fold_core::turn_waits::WaitReason::Network => Self::Network,
            fold_core::turn_waits::WaitReason::UsageLimit => Self::UsageLimit,
            fold_core::turn_waits::WaitReason::Login => Self::Login,
        }
    }
}

#[derive(Debug, Clone, Copy, Deserialize, Serialize, ToSchema)]
#[serde(rename_all = "snake_case")]
pub enum WorkerRuntime {
    Claude,
    Omp,
}

impl From<Runtime> for WorkerRuntime {
    fn from(runtime: Runtime) -> Self {
        match runtime {
            Runtime::Claude => Self::Claude,
            Runtime::Omp => Self::Omp,
        }
    }
}

impl From<WorkerRuntime> for Runtime {
    fn from(runtime: WorkerRuntime) -> Self {
        match runtime {
            WorkerRuntime::Claude => Self::Claude,
            WorkerRuntime::Omp => Self::Omp,
        }
    }
}

/// A reasoning effort fold passes at launch: Claude Code's `--effort` (every level but `minimal`) or omp's `--thinking`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize, Serialize, ToSchema)]
#[serde(rename_all = "snake_case")]
pub enum WorkerEffort {
    Minimal,
    Low,
    Medium,
    High,
    Xhigh,
    Max,
}

impl From<Effort> for WorkerEffort {
    fn from(effort: Effort) -> Self {
        match effort {
            Effort::Minimal => Self::Minimal,
            Effort::Low => Self::Low,
            Effort::Medium => Self::Medium,
            Effort::High => Self::High,
            Effort::Xhigh => Self::Xhigh,
            Effort::Max => Self::Max,
        }
    }
}

impl From<WorkerEffort> for Effort {
    fn from(effort: WorkerEffort) -> Self {
        match effort {
            WorkerEffort::Minimal => Self::Minimal,
            WorkerEffort::Low => Self::Low,
            WorkerEffort::Medium => Self::Medium,
            WorkerEffort::High => Self::High,
            WorkerEffort::Xhigh => Self::Xhigh,
            WorkerEffort::Max => Self::Max,
        }
    }
}

/// The settings fold supplied at the latest launch of this session. They do not verify the provider's identity, the model used for a turn or the account billed.
#[derive(Debug, Serialize, ToSchema)]
pub struct WorkerRouteEntry {
    pub runtime: WorkerRuntime,
    /// The account name at launch. A worker can finish a turn on a different account from the project's selection.
    pub account: String,
    /// Whether this launch used a named native login binding.
    pub native: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub model: Option<String>,
    /// The effort fold passed at this launch, its default medium included; absent when it passed none, so the runtime's own default applied, which no runtime reports: an omp model that lists no medium, or a Claude Code too old for `--effort`.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub effort: Option<WorkerEffort>,
    /// True only while the supervisor still has this process attached. False describes a past launch, not a pending selection.
    pub running: bool,
}

/// One worker agent and its supervised process. The totals add up over every process of the worker.
///
/// The agents route has its own `WorkerEntry`, so the schema takes another name: two schemas of one name leave only one in the OpenAPI document.
#[derive(Debug, Serialize, ToSchema)]
#[schema(as = WorkerProcessEntry)]
pub struct WorkerEntry {
    /// The worker's agent name.
    #[schema(example = "web-worker")]
    pub name: String,
    pub role: WorkerRole,
    /// Null for the review lead and reviewers.
    #[schema(required = true, example = "web")]
    pub area: Option<String>,
    pub state: WorkerProcessState,
    /// Absent if fold has no launch record for this session.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub route: Option<WorkerRouteEntry>,
    /// Runtime pinned to this assignment, independent of later project settings.
    pub planned_runtime: WorkerRuntime,
    /// Role model pinned to this assignment, absent for the role default.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub planned_model: Option<String>,
    /// The role settings a person moved this running assignment to, which fold applies at its next safe boundary: once its turn ends and nothing waits in it, and for a lead or the supervised main that changes runtime once the turn after fold asked for its hand-off note ends. Absent when no move waits.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub pending_move: Option<PendingMoveEntry>,
    /// Where omp sends this assignment's model requests, as omp reported it at the assignment's first launch; a later launch that reports another one fails with `omp_route_changed`. Absent before that launch and for Claude Code.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub planned_destination: Option<WorkerDestinationEntry>,
    /// The model reported at the newest turn start, or before the first turn the one fold asked for; null when fold asked for none.
    #[schema(required = true)]
    pub model: Option<String>,
    /// The model of the latest `start_worker` call that named one, which each later start, restart and resume of the worker runs; left out when the worker follows the model of its tasks, area, role and fold's default.
    #[serde(skip_serializing_if = "Option::is_none")]
    #[schema(required = false, example = "opus")]
    pub requested_model: Option<String>,
    /// The tasks a task worker is bound to.
    pub tasks: Vec<String>,
    /// The proposals a reviewer is bound to.
    pub proposals: Vec<String>,
    /// The actor that started the worker, such as `human:tanim` or `main`.
    pub started_by: String,
    /// UTC milliseconds of the newest process start.
    #[schema(value_type = i64)]
    pub started_at: fold_core::Timestamp,
    /// UTC milliseconds; null while the process runs.
    #[schema(value_type = Option<i64>, required = true)]
    pub stopped_at: Option<fold_core::Timestamp>,
    /// Finished turns.
    pub turns: u64,
    /// Reported cost in millionths of a US dollar. Unreported usage is not included.
    pub cost_micro_usd: u64,
    pub cache_read_tokens: u64,
    pub cache_write_tokens: u64,
    /// The tokens of the newest request: the size of the worker's context.
    pub context_tokens: u64,
    /// The exit code of the last process; a signal counts as 128 plus its number.
    #[schema(required = true)]
    pub exit_code: Option<i64>,
    /// Why the worker's latest process failed, such as `exited`, `spawn`, `mcp_unavailable` (its fold MCP server did not connect), `fld_missing` (the fld binary of that server is gone) or `claude_not_found` (the daemon found no `claude` on the `PATH` it gives workers); null unless `state` is `failed`, and for a worker that failed before fold stored the reason.
    #[schema(required = true, example = "mcp_unavailable")]
    pub failed_reason: Option<String>,
    /// The runtime error of the latest failed turn, or the last stderr lines of its latest process that exited with an error, at most 1000 characters; null once a turn ends without an error.
    #[schema(required = true, example = "Invalid API key · Please run /login")]
    pub last_error: Option<String>,
    /// UTC milliseconds of `last_error`; null without one.
    #[schema(value_type = Option<i64>, required = true)]
    pub last_error_at: Option<fold_core::Timestamp>,
    /// The turns in a row that failed before any token reached the model.
    pub failed_turns: u64,
    /// The worker's turns repeatedly failed before reaching the model and require human attention.
    pub model_unreachable: bool,
    /// The worker failed, and its work went on without it: each bound task is Done, archived or claimed by another agent, and each bound proposal is no longer open or under another agent's review. The screens show it as ended, not failed, and offer no restart.
    pub work_moved_on: bool,
    /// What the idle worker's last turn waits for: `network`, `usage_limit` or `login`; null when it waits for nothing.
    #[schema(required = true)]
    pub waits_for: Option<TurnWaitReason>,
    /// The reset of a `usage_limit` wait in the runtime's own words, such as `Mon 12:00am`; null for every other worker and when no message gave one.
    #[schema(required = true, example = "Mon 12:00am")]
    pub wait_reset: Option<String>,
    /// UTC milliseconds of the reset of a `usage_limit` wait; null for every other worker and when no message gave one. With `wait_reset` also null, the reset time is unknown.
    #[schema(required = true, value_type = Option<i64>)]
    pub wait_resets_at: Option<fold_core::Timestamp>,
    /// What the human checks for a worker that cannot reach the model; null otherwise.
    #[schema(
        required = true,
        example = "check the Claude Code sign-in, model and usage limit, or run `fld doctor`"
    )]
    pub hint: Option<String>,
    /// Claude Code prompt cache time of the role, `1h` or `5m`; null for omp or an unreadable config.
    #[schema(required = true, example = "5m")]
    pub cache_ttl: Option<String>,
    /// The worker's current session. A session is private to its runtime.
    pub session_id: String,
    /// The sessions the worker had before its current one, oldest first.
    pub previous_sessions: Vec<PreviousSessionEntry>,
    /// The path of the current session's transcript file; fold never reads its contents. Null when fold cannot locate it. A named native login's private path is available only to `fld transcript` through the host owner's socket, outside worker and check processes.
    #[schema(
        required = true,
        example = "/home/tanim/.claude/projects/-home-tanim-ledger/0f8e2c1a-5b7d-4c3e-9a1f-2d4b6c8e0a13.jsonl"
    )]
    pub transcript: Option<String>,
    /// The worker is idle or working in a session that last read other skill text than the fld that runs the daemon writes for its role. Its next turn starts with a note to load its role skill again, and once fold writes that turn this is false; false for a worker that is starting or stopping or does not run.
    pub older_fold: bool,
    /// The agent that stopped the worker to wait for its go, with what it waits for; null for a worker nobody parked. The agent's message resumes it in its session, and every start ends the park.
    #[schema(required = true)]
    pub parked: Option<WorkerParkEntry>,
}

/// The destination omp reported for an assignment's model.
#[derive(Debug, Serialize, ToSchema)]
pub struct WorkerDestinationEntry {
    /// The wire API omp speaks to the provider.
    #[schema(example = "openai-codex-responses")]
    pub api: String,
    /// The base URL of the provider's endpoint, as omp reported it.
    pub base_url: String,
}

/// A park of a worker: an agent stopped it with `stop_worker`'s `wait_for`.
#[derive(Debug, Serialize, ToSchema)]
pub struct WorkerParkEntry {
    /// The agent whose go the worker waits for.
    #[schema(example = "web-lead")]
    pub by: String,
    /// What the worker waits for, in that agent's words.
    #[schema(example = "my go after the T-288 migration")]
    pub wait_for: String,
    /// UTC milliseconds of the park.
    #[schema(value_type = i64)]
    pub since: fold_core::Timestamp,
}

/// The runtime and model a running assignment moves to at its next safe boundary.
#[derive(Debug, Serialize, ToSchema)]
pub struct PendingMoveEntry {
    pub runtime: WorkerRuntime,
    /// The model of the move, absent for the role default.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub model: Option<String>,
}

/// Why a worker left a session: a hand-off, lost session, explicit restart, change of login or a person's move to another runtime.
#[derive(Debug, Clone, Copy, Serialize, ToSchema)]
#[serde(rename_all = "snake_case")]
pub enum SessionEndReason {
    Handoff,
    Lost,
    Requested,
    AccountChanged,
    RuntimeChanged,
}

impl From<fold_store::agents::SessionEnd> for SessionEndReason {
    fn from(end: fold_store::agents::SessionEnd) -> Self {
        use fold_store::agents::SessionEnd as E;
        match end {
            E::Handoff => Self::Handoff,
            E::Lost => Self::Lost,
            E::Requested => Self::Requested,
            E::AccountChanged => Self::AccountChanged,
            E::RuntimeChanged => Self::RuntimeChanged,
        }
    }
}

/// A session a worker had before its current one.
#[derive(Debug, Serialize, ToSchema)]
pub struct PreviousSessionEntry {
    pub session_id: String,
    /// The runtime of this session, absent when there is no launch record.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub runtime: Option<WorkerRuntime>,
    /// The account at the last launch of this session, absent when there is no launch record.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub account: Option<String>,
    pub reason: SessionEndReason,
    /// UTC milliseconds of the change to the next session.
    #[schema(value_type = i64)]
    pub ended_at: fold_core::Timestamp,
}

impl From<(PreviousSessionRow, Option<(Runtime, AccountName)>)> for PreviousSessionEntry {
    fn from((row, route): (PreviousSessionRow, Option<(Runtime, AccountName)>)) -> Self {
        Self {
            session_id: row.session_id,
            runtime: route.as_ref().map(|(runtime, _)| (*runtime).into()),
            account: route.map(|(_, name)| account_label(&name)),
            reason: row.reason.into(),
            ended_at: row.ended_at,
        }
    }
}

impl WorkerEntry {
    fn new(
        row: WorkerProcessRow,
        config: Option<&ProjectConfig>,
        facts: &mut WorkerFacts<'_>,
        transcript: Option<String>,
        older_fold: bool,
    ) -> Self {
        let omp = row.planned_runtime == Runtime::Omp;
        let cache_ttl = config.filter(|_| !omp).map(|config| {
            config
                .roles
                .get(row.role.as_str())
                .and_then(|section| section.cache_ttl)
                .unwrap_or_else(|| row.role.default_cache_ttl())
                .as_str()
                .to_owned()
        });
        let model_unreachable =
            fold_core::turn_errors::model_unreachable(row.failed_turns, row.state);
        let waits_for = crate::services::agents::waits_for(&row).map(Into::into);
        let shown_wait = row
            .wait
            .as_ref()
            .filter(|_| fold_core::turn_waits::shows_wait(row.state));
        let wait_reset = shown_wait.and_then(|wait| wait.reset.clone());
        let wait_resets_at = shown_wait.and_then(|wait| wait.resets_at);
        let route = facts
            .take_route(&row)
            .map(|(route, running)| WorkerRouteEntry {
                runtime: route.runtime.into(),
                account: account_label(&route.account),
                native: route.native,
                model: route.model,
                effort: route.effort.map(Into::into),
                running,
            });
        let previous_sessions = facts.take_previous(&row).map(Into::into).collect();
        let pending_move = facts.pending_move(&row).map(|found| PendingMoveEntry {
            runtime: found.runtime.into(),
            model: found.model.clone(),
        });
        Self {
            name: row.agent.to_string(),
            role: row.role.into(),
            area: row.area.map(|area| area.to_string()),
            state: row.state.into(),
            route,
            planned_runtime: row.planned_runtime.into(),
            planned_model: row
                .planned_model
                .filter(|name| row.planned_runtime.admits_model(name)),
            pending_move,
            planned_destination: row
                .planned_destination
                .filter(|_| omp)
                .map(|(api, base_url)| WorkerDestinationEntry { api, base_url }),
            model: row.model,
            requested_model: row.requested_model,
            tasks: row.tasks.iter().map(ToString::to_string).collect(),
            proposals: row.proposals.iter().map(ToString::to_string).collect(),
            started_by: row.started_by,
            started_at: row.started_at,
            stopped_at: row.stopped_at,
            turns: row.turns,
            cost_micro_usd: row.cost_micro_usd,
            cache_read_tokens: row.cache_read_tokens,
            cache_write_tokens: row.cache_write_tokens,
            context_tokens: row.context_tokens,
            exit_code: row.exit_code,
            failed_reason: row.failed_reason,
            last_error: row.last_error,
            last_error_at: row.last_error_at,
            failed_turns: row.failed_turns,
            model_unreachable,
            work_moved_on: row.work_moved_on,
            waits_for,
            wait_reset,
            wait_resets_at,
            hint: model_unreachable.then(|| {
                if omp {
                    "check the omp login selected in Settings, the omp installation and access to the role's model".to_owned()
                } else {
                    fold_core::turn_errors::MODEL_UNREACHABLE_HINT.to_owned()
                }
            }),
            cache_ttl,
            session_id: row.session_id,
            previous_sessions,
            transcript: transcript.filter(|_| !omp),
            older_fold: !omp && older_fold,
            parked: row.park.map(|park| WorkerParkEntry {
                by: park.by.to_string(),
                wait_for: park.wait_for,
                since: park.at,
            }),
        }
    }
}

impl From<AreaRow> for AreaEntry {
    fn from(area: AreaRow) -> Self {
        Self {
            name: area.name.to_string(),
            label: area.label.to_string(),
            lead: area.lead.map(|lead| lead.to_string()),
            instructions: area.profile.instructions,
            model: area.profile.model,
            mcp: area.profile.mcp,
            deny_commands: area.profile.deny_commands,
        }
    }
}

/// A human starts a lead: `area_lead` with its area, or `review_lead`.
#[derive(Debug, Deserialize, ToSchema)]
pub struct StartWorkerBody {
    pub role: WorkerRole,
    /// Leave it out for a name from the role and area, such as `web-lead`.
    #[serde(default)]
    pub name: Option<String>,
    /// The area of an area lead.
    #[serde(default)]
    pub area: Option<String>,
    /// The Claude Code model, which the worker keeps through its restarts and resumes until a start names another; leave it out to keep a resumed lead's earlier model, else for the area's model, else the role's model from `.fold/config.toml`, else fold's default for the role.
    #[serde(default)]
    pub model: Option<String>,
    /// Added to the worker's first turn.
    #[serde(default)]
    pub instructions: Option<String>,
}

#[derive(Debug, Deserialize, ToSchema)]
pub struct DefineAreaBody {
    #[schema(example = "web")]
    pub name: String,
    /// The task label whose tasks the area owns.
    #[schema(example = "frontend")]
    pub label: String,
    /// What every worker of the area must know about its kind of work, at most 8000 characters.
    #[serde(default)]
    pub instructions: Option<String>,
    /// The model of the area's lead and task workers; leave it out for the role's model.
    #[serde(default)]
    pub model: Option<String>,
    /// The MCP servers of the area's lead and task workers, by name; leave it out for the role's servers.
    #[serde(default)]
    pub mcp: Option<Vec<String>>,
    /// Claude Code Bash rules, such as `Bash(psql:*)`, that the area's workers may never run; leave it out for none.
    #[serde(default)]
    pub deny_commands: Option<Vec<String>>,
}

/// A change of an area's profile; a field left out and not cleared stays as it is.
#[derive(Debug, Deserialize, ToSchema)]
pub struct UpdateAreaBody {
    #[serde(default)]
    pub instructions: Option<String>,
    #[serde(default)]
    pub model: Option<String>,
    #[serde(default)]
    pub mcp: Option<Vec<String>>,
    /// The new denied commands; they replace the old list.
    #[serde(default)]
    pub deny_commands: Option<Vec<String>>,
    /// True removes the instructions.
    #[serde(default)]
    pub clear_instructions: bool,
    /// True gives the area's workers the role's model again.
    #[serde(default)]
    pub clear_model: bool,
    /// True gives the area's workers the role's MCP servers again.
    #[serde(default)]
    pub clear_mcp: bool,
    /// True removes the area's denied commands.
    #[serde(default)]
    pub clear_deny_commands: bool,
}

/// The areas and the workers the screens show: every worker that is not stopped and the 5 that stopped last.
#[utoipa::path(
    get,
    path = "/api/v1/projects/{slug}/workers",
    operation_id = "list_workers",
    params(("slug" = String, Path, description = "The project slug")),
    responses(
        (status = 200, description = "The areas and the workers that are not stopped or stopped last", body = WorkerList),
        (status = 404, description = "`project_not_found`", body = ErrorEnvelope),
        (status = 503, description = "`project_unavailable`", body = ErrorEnvelope),
        (status = 500, description = "Internal error", body = ErrorEnvelope),
    )
)]
pub async fn list_workers(
    State(state): State<AppState>,
    project: Project,
    parts: Parts,
) -> Result<Json<WorkerList>, ApiError> {
    let agents = project.0.agents();
    let areas = agents.list_areas().await?;
    let workers = agents.list_current_workers().await?;
    let mut facts = agents.worker_facts(&workers).await?;
    let config = agents.worker_config().await;
    let roles = config.as_ref().map_or_else(Vec::new, role_entries);
    let (account, providers) = tokio::join!(
        agents.project_account_for(config.as_ref()),
        agents.provider_accounts(config.as_ref()),
    );
    let native_paths = if parts.extensions.get::<Transport>() == Some(&Transport::Socket)
        && let Some(pid) = parts
            .extensions
            .get::<SocketPeer>()
            .and_then(|peer| peer.pid)
        && facts.has_native(&workers)
    {
        peers::peer_worker(&state.projects, Some(pid))
            .await?
            .is_none()
    } else {
        false
    };
    let transcripts = facts.transcripts(&workers, native_paths).await;
    let mut switches = match &config {
        Some(config) => agents.switches_of(config, &workers, &facts).await?,
        None => BTreeMap::new(),
    };
    Ok(Json(WorkerList {
        areas: areas.into_iter().map(AreaEntry::from).collect(),
        main_label: fold_core::MAIN_AREA.to_owned(),
        workers: workers
            .into_iter()
            .zip(transcripts)
            .map(|(row, transcript)| {
                let older_fold = agents.on_older_fold(&row);
                WorkerEntry::new(row, config.as_ref(), &mut facts, transcript, older_fold)
            })
            .collect(),
        roles,
        limits: config.as_ref().map(|config| config.workers.limits().into()),
        pause: agents.pause_state().await?.into(),
        team: agents.team_mode().await?.into(),
        knowledge: project.0.tasks.knowledge_switch().await?.into(),
        main_supervised: config.as_ref().is_some_and(|config| config.main.supervised),
        account: account.into(),
        providers: providers
            .into_iter()
            .map(|view| ProviderAccountsEntry::with_switch(view, &mut switches))
            .collect(),
        runtimes: runtime_entries(),
        queue: Some(
            agents
                .queued_starts()
                .await?
                .into_iter()
                .map(QueuedStartEntry::from)
                .collect(),
        ),
    }))
}

/// A named human starts an area lead or the review lead, which fold then runs and supervises.
#[utoipa::path(
    post,
    path = "/api/v1/projects/{slug}/workers",
    operation_id = "start_worker",
    params(("slug" = String, Path, description = "The project slug")),
    request_body = StartWorkerBody,
    responses(
        (status = 201, description = "The started worker", body = WorkerEntry),
        (status = 400, description = "`invalid_request` or `invalid_name`", body = ErrorEnvelope),
        (status = 401, description = "`human_name_required`", body = ErrorEnvelope),
        (status = 403, description = "`worker_start_denied`: a human starts only leads; `main_area`: the area main has no lead", body = ErrorEnvelope),
        (status = 404, description = "`area_not_found` or `project_not_found`", body = ErrorEnvelope),
        (status = 409, description = "`area_has_lead`, `worker_exists`, `worker_limit_reached`, `project_paused`, `account_runtime_mismatch` when the project's Anthropic account has no Claude Code login, or `invalid_config`", body = ErrorEnvelope),
        (status = 503, description = "`project_unavailable`", body = ErrorEnvelope),
        (status = 500, description = "Internal error", body = ErrorEnvelope),
    )
)]
pub async fn start_worker(
    human: Human,
    project: Project,
    ApiJson(body): ApiJson<StartWorkerBody>,
) -> Result<(StatusCode, Json<WorkerEntry>), ApiError> {
    let request = StartWorker {
        role: Some(body.role.into()),
        name: body
            .name
            .as_deref()
            .map(AgentName::parse)
            .transpose()
            .map_err(FoldError::from)?,
        area: body
            .area
            .as_deref()
            .map(AreaName::parse)
            .transpose()
            .map_err(FoldError::from)?,
        model: body.model,
        instructions: body.instructions,
        ..StartWorker::default()
    };
    let agents = project.0.agents();
    let worker = agents.start_worker(&human.actor(), request).await?.worker;
    Ok((StatusCode::CREATED, Json(entry(&agents, worker).await?)))
}

/// A named human stops a worker. Its turn is interrupted and its process ends; it keeps its session. The supervised main stays stopped: fold starts it for no message, request, task or review until a human starts it again with a new session.
#[utoipa::path(
    post,
    path = "/api/v1/projects/{slug}/workers/{name}/stop",
    operation_id = "stop_worker",
    params(
        ("slug" = String, Path, description = "The project slug"),
        ("name" = String, Path, description = "The worker's agent name"),
    ),
    responses(
        (status = 200, description = "The worker after the stop", body = WorkerEntry),
        (status = 400, description = "`invalid_name`", body = ErrorEnvelope),
        (status = 401, description = "`human_name_required`", body = ErrorEnvelope),
        (status = 404, description = "`worker_process_not_found` or `project_not_found`", body = ErrorEnvelope),
        (status = 503, description = "`project_unavailable`", body = ErrorEnvelope),
        (status = 500, description = "Internal error", body = ErrorEnvelope),
    )
)]
pub async fn stop_worker(
    human: Human,
    project: Project,
    Path((_slug, name)): Path<(String, String)>,
) -> Result<Json<WorkerEntry>, ApiError> {
    let name = fold(AgentName::parse(&name))?;
    let agents = project.0.agents();
    let stopped = agents.stop_worker(&human.actor(), &name).await?;
    Ok(Json(entry(&agents, stopped.worker).await?))
}

/// The answer for one worker, with its previous sessions and its transcript path.
async fn entry(
    agents: &crate::services::agents::AgentService,
    worker: WorkerProcessRow,
) -> Result<WorkerEntry, ApiError> {
    let rows = std::slice::from_ref(&worker);
    let mut facts = agents.worker_facts(rows).await?;
    let config = agents.worker_config().await;
    let transcript = facts.transcripts(rows, false).await.pop().flatten();
    let older_fold = agents.on_older_fold(&worker);
    Ok(WorkerEntry::new(
        worker,
        config.as_ref(),
        &mut facts,
        transcript,
        older_fold,
    ))
}

/// What a human adds to the first turn of a worker's new session.
#[derive(Debug, Default, Deserialize, ToSchema)]
pub struct RestartWorkerBody {
    /// Added to the first turn of the new session; it is never stored.
    #[serde(default)]
    pub instructions: Option<String>,
}

/// A named human restarts a worker in a new session on its assigned runtime. A running worker's process ends first. The worker keeps its name, claims, bound tasks and proposals; the prior session stays in `previous_sessions`.
#[utoipa::path(
    post,
    path = "/api/v1/projects/{slug}/workers/{name}/restart",
    operation_id = "restart_worker",
    params(
        ("slug" = String, Path, description = "The project slug"),
        ("name" = String, Path, description = "The worker's agent name"),
    ),
    request_body = RestartWorkerBody,
    responses(
        (status = 200, description = "The worker in its new session", body = WorkerEntry),
        (status = 400, description = "`invalid_request` or `invalid_name`", body = ErrorEnvelope),
        (status = 401, description = "`human_name_required`", body = ErrorEnvelope),
        (status = 404, description = "`worker_process_not_found` or `project_not_found`", body = ErrorEnvelope),
        (status = 409, description = "`worker_exists`, `worker_busy` (a stop came first), `worker_limit_reached`, `project_paused`, `invalid_config`, or for the supervised main `main_interactive` or `main_not_supervised`", body = ErrorEnvelope),
        (status = 503, description = "`project_unavailable`", body = ErrorEnvelope),
        (status = 500, description = "Internal error", body = ErrorEnvelope),
    )
)]
pub async fn restart_worker(
    human: Human,
    project: Project,
    Path((_slug, name)): Path<(String, String)>,
    ApiJson(body): ApiJson<RestartWorkerBody>,
) -> Result<Json<WorkerEntry>, ApiError> {
    let name = fold(AgentName::parse(&name))?;
    let agents = project.0.agents();
    let worker = agents
        .restart_worker(&human.actor(), &name, body.instructions.as_deref())
        .await?;
    Ok(Json(entry(&agents, worker).await?))
}

/// A named human continues a worker that stopped at a spend limit in its own session, after raising the limit: its first turn tells it the messages and notices that waited. An idle worker takes the turn in its process; a stopped one starts again with `--resume` under the worker limits.
#[utoipa::path(
    post,
    path = "/api/v1/projects/{slug}/workers/{name}/continue",
    operation_id = "continue_worker",
    params(
        ("slug" = String, Path, description = "The project slug"),
        ("name" = String, Path, description = "The worker's agent name"),
    ),
    responses(
        (status = 200, description = "The worker, continuing in its own session", body = WorkerEntry),
        (status = 400, description = "`invalid_request` (the worker did not stop at a spend limit; the hint names its step) or `invalid_name`", body = ErrorEnvelope),
        (status = 401, description = "`human_name_required`", body = ErrorEnvelope),
        (status = 404, description = "`worker_process_not_found` or `project_not_found`", body = ErrorEnvelope),
        (status = 409, description = "`worker_busy` (its turn runs, or it changed meanwhile), `worker_limit_reached`, `project_paused` or `goal_paused`", body = ErrorEnvelope),
        (status = 503, description = "`project_unavailable`", body = ErrorEnvelope),
        (status = 500, description = "Internal error", body = ErrorEnvelope),
    )
)]
pub async fn continue_worker(
    human: Human,
    project: Project,
    Path((_slug, name)): Path<(String, String)>,
) -> Result<Json<WorkerEntry>, ApiError> {
    let name = fold(AgentName::parse(&name))?;
    let agents = project.0.agents();
    let worker = agents.continue_worker(&human.actor(), &name).await?;
    Ok(Json(entry(&agents, worker).await?))
}

/// A named human defines an area over the tasks of one label.
#[utoipa::path(
    post,
    path = "/api/v1/projects/{slug}/areas",
    operation_id = "define_area",
    params(("slug" = String, Path, description = "The project slug")),
    request_body = DefineAreaBody,
    responses(
        (status = 201, description = "The new area", body = AreaEntry),
        (status = 400, description = "`invalid_request` (also with `details.reason` `two_areas` when the label shares a task with another area's label, named in `details.tasks`), `invalid_name`, `invalid_label_name` or `invalid_permission_rule`", body = ErrorEnvelope),
        (status = 401, description = "`human_name_required`", body = ErrorEnvelope),
        (status = 404, description = "`label_not_found` or `project_not_found`", body = ErrorEnvelope),
        (status = 409, description = "`area_exists`", body = ErrorEnvelope),
        (status = 503, description = "`project_unavailable`", body = ErrorEnvelope),
        (status = 500, description = "Internal error", body = ErrorEnvelope),
    )
)]
pub async fn define_area(
    human: Human,
    project: Project,
    ApiJson(body): ApiJson<DefineAreaBody>,
) -> Result<(StatusCode, Json<AreaEntry>), ApiError> {
    let name = fold(AreaName::parse(&body.name))?;
    let label = fold(LabelName::parse(&body.label))?;
    let profile = fold(AreaProfile::from_request(
        body.instructions,
        body.model,
        body.mcp,
        body.deny_commands,
    ))?;
    let area = project
        .0
        .agents()
        .define_area(&human.actor(), &name, &label, &profile)
        .await?;
    Ok((StatusCode::CREATED, Json(area.into())))
}

/// A named human changes an area's profile. The next start of the area's lead or task workers gets it; running workers keep theirs.
#[utoipa::path(
    patch,
    path = "/api/v1/projects/{slug}/areas/{name}",
    operation_id = "update_area",
    params(
        ("slug" = String, Path, description = "The project slug"),
        ("name" = String, Path, description = "The area's name"),
    ),
    request_body = UpdateAreaBody,
    responses(
        (status = 200, description = "The area after the change", body = AreaEntry),
        (status = 400, description = "`invalid_request`, `invalid_name` or `invalid_permission_rule`", body = ErrorEnvelope),
        (status = 401, description = "`human_name_required`", body = ErrorEnvelope),
        (status = 403, description = "`main_area`: the area main has no profile", body = ErrorEnvelope),
        (status = 404, description = "`area_not_found` or `project_not_found`", body = ErrorEnvelope),
        (status = 503, description = "`project_unavailable`", body = ErrorEnvelope),
        (status = 500, description = "Internal error", body = ErrorEnvelope),
    )
)]
pub async fn update_area(
    human: Human,
    project: Project,
    Path((_slug, name)): Path<(String, String)>,
    ApiJson(body): ApiJson<UpdateAreaBody>,
) -> Result<Json<AreaEntry>, ApiError> {
    let name = fold(AreaName::parse(&name))?;
    let change = fold(AreaProfileChange::from_request(AreaProfileRequest {
        instructions: body.instructions,
        model: body.model,
        mcp: body.mcp,
        deny_commands: body.deny_commands,
        clear_instructions: body.clear_instructions,
        clear_model: body.clear_model,
        clear_mcp: body.clear_mcp,
        clear_deny_commands: body.clear_deny_commands,
    }))?;
    let area = project
        .0
        .agents()
        .update_area(&human.actor(), &name, &change)
        .await?;
    Ok(Json(area.into()))
}

/// A named human changes the worker limits. The new limits apply to the next start; running workers keep running.
#[utoipa::path(
    patch,
    path = "/api/v1/projects/{slug}/worker-limits",
    operation_id = "set_worker_limits",
    params(("slug" = String, Path, description = "The project slug")),
    request_body = SetWorkerLimitsBody,
    responses(
        (status = 200, description = "The limits after the change", body = LimitsEntry),
        (status = 400, description = "`invalid_request`: no limit, or a limit together with its clear", body = ErrorEnvelope),
        (status = 401, description = "`human_name_required`", body = ErrorEnvelope),
        (status = 404, description = "`project_not_found`", body = ErrorEnvelope),
        (status = 409, description = "`invalid_config`", body = ErrorEnvelope),
        (status = 503, description = "`project_unavailable`", body = ErrorEnvelope),
        (status = 500, description = "Internal error", body = ErrorEnvelope),
    )
)]
pub async fn set_worker_limits(
    human: Human,
    project: Project,
    ApiJson(body): ApiJson<SetWorkerLimitsBody>,
) -> Result<Json<LimitsEntry>, ApiError> {
    let change = fold(WorkerLimitsChange::from_request(
        body.task_worker,
        body.reviewer,
        body.max_per_area,
        body.clear_max_per_area,
    ))?;
    let changed = project
        .0
        .agents()
        .set_worker_limits(&human.actor(), change)
        .await?;
    Ok(Json(changed.new.into()))
}

/// A named human pauses every agent of the project: each worker's turn is interrupted and its process ends, it keeps its session, and fold starts no worker until the resume. Claims keep their leases; approved proposals still integrate and push. Pausing a paused project changes nothing.
#[utoipa::path(
    post,
    path = "/api/v1/projects/{slug}/pause",
    operation_id = "pause_project",
    params(("slug" = String, Path, description = "The project slug")),
    responses(
        (status = 200, description = "The pause state after the pause", body = PauseEntry),
        (status = 401, description = "`human_name_required`", body = ErrorEnvelope),
        (status = 404, description = "`project_not_found`", body = ErrorEnvelope),
        (status = 503, description = "`project_unavailable`", body = ErrorEnvelope),
        (status = 500, description = "Internal error", body = ErrorEnvelope),
    )
)]
pub async fn pause_project(human: Human, project: Project) -> Result<Json<PauseEntry>, ApiError> {
    let state = project.0.agents().pause_project(&human.actor()).await?;
    Ok(Json(state.into()))
}

/// A named human ends the pause: every unreleased claim gets a full lease, each worker the pause stopped runs again in its own session, and the starts the pause held back run. Resuming a project that is not paused changes nothing.
#[utoipa::path(
    post,
    path = "/api/v1/projects/{slug}/resume",
    operation_id = "resume_project",
    params(("slug" = String, Path, description = "The project slug")),
    responses(
        (status = 200, description = "The pause state after the resume", body = PauseEntry),
        (status = 401, description = "`human_name_required`", body = ErrorEnvelope),
        (status = 404, description = "`project_not_found`", body = ErrorEnvelope),
        (status = 503, description = "`project_unavailable`", body = ErrorEnvelope),
        (status = 500, description = "Internal error", body = ErrorEnvelope),
    )
)]
pub async fn resume_project(human: Human, project: Project) -> Result<Json<PauseEntry>, ApiError> {
    let state = project.0.agents().resume_project(&human.actor()).await?;
    Ok(Json(state.into()))
}

/// A named human chooses who starts the task workers. A running worker keeps running when the mode changes; a waiting start that the new mode refuses drops at the queue's next pass. Choosing the mode the project has already changes nothing.
#[utoipa::path(
    put,
    path = "/api/v1/projects/{slug}/team-mode",
    operation_id = "set_team_mode",
    params(("slug" = String, Path, description = "The project slug")),
    request_body = TeamModeBody,
    responses(
        (status = 200, description = "The team mode after the choice", body = TeamModeEntry),
        (status = 400, description = "`invalid_request`", body = ErrorEnvelope),
        (status = 401, description = "`human_name_required`", body = ErrorEnvelope),
        (status = 404, description = "`project_not_found`", body = ErrorEnvelope),
        (status = 503, description = "`project_unavailable`", body = ErrorEnvelope),
        (status = 500, description = "Internal error", body = ErrorEnvelope),
    )
)]
pub async fn set_team_mode(
    human: Human,
    project: Project,
    ApiJson(body): ApiJson<TeamModeBody>,
) -> Result<Json<TeamModeEntry>, ApiError> {
    let state = project
        .0
        .agents()
        .set_team_mode(&human.actor(), body.mode.into())
        .await?;
    Ok(Json(state.into()))
}

/// Select a login for one provider. Managed assignments on that provider switch at safe turn boundaries, with a new session if necessary. Personal terminals stay as they are. The answer confirms selection, not activation.
#[utoipa::path(
    put,
    path = "/api/v1/projects/{slug}/account",
    operation_id = "set_project_account",
    params(("slug" = String, Path, description = "The project slug")),
    request_body = SetProjectAccountBody,
    responses(
        (status = 200, description = "The project's account for this provider after the change", body = ProviderAccountsEntry),
        (status = 400, description = "`invalid_account_name` or `invalid_request`", body = ErrorEnvelope),
        (status = 401, description = "`human_name_required`", body = ErrorEnvelope),
        (status = 404, description = "`project_not_found` or `account_not_found`", body = ErrorEnvelope),
        (status = 409, description = "`stale_version`, `account_runtime_mismatch`, `omp_model_not_listed` or `invalid_config`", body = ErrorEnvelope),
        (status = 503, description = "`project_unavailable`", body = ErrorEnvelope),
        (status = 500, description = "`accounts_io` or internal error", body = ErrorEnvelope),
    )
)]
pub async fn set_project_account(
    human: Human,
    project: Project,
    ApiJson(body): ApiJson<SetProjectAccountBody>,
) -> Result<Json<ProviderAccountsEntry>, ApiError> {
    let account = fold(body.account.as_deref().map(AccountName::parse).transpose())?
        .and_then(AccountName::stored);
    let agents = project.0.agents();
    let config = agents
        .save_settings(
            &human.actor(),
            SettingsChange::Account {
                provider: body.provider.clone(),
                account,
                expected_account: body.expected_account,
            },
        )
        .await?;
    Ok(Json(selection_of(&agents, &config, &body.provider).await?))
}

/// Start again, each in its own session, the agents that failed after the provider's latest saved selection. The other agents keep their processes. The answer confirms the starts, not that the agents now run on the account.
#[utoipa::path(
    post,
    path = "/api/v1/projects/{slug}/account/retry",
    operation_id = "retry_account_switch",
    params(("slug" = String, Path, description = "The project slug")),
    request_body = RetryAccountSwitchBody,
    responses(
        (status = 200, description = "The provider's selection and what it achieved after the starts", body = ProviderAccountsEntry),
        (status = 400, description = "`invalid_request` when no saved selection of the provider is in force, or `invalid_name`", body = ErrorEnvelope),
        (status = 401, description = "`human_name_required`", body = ErrorEnvelope),
        (status = 404, description = "`project_not_found`", body = ErrorEnvelope),
        (status = 409, description = "`stale_version` when the provider's selection changed, or the refusal of a start, such as `worker_limit_reached`", body = ErrorEnvelope),
        (status = 503, description = "`project_unavailable`", body = ErrorEnvelope),
        (status = 500, description = "Internal error", body = ErrorEnvelope),
    )
)]
pub async fn retry_account_switch(
    human: Human,
    project: Project,
    ApiJson(body): ApiJson<RetryAccountSwitchBody>,
) -> Result<Json<ProviderAccountsEntry>, ApiError> {
    let names = body
        .agents
        .iter()
        .map(|name| fold(AgentName::parse(name)))
        .collect::<Result<Vec<_>, _>>()?;
    let agents = project.0.agents();
    let config = agents
        .retry_switch(
            &human.actor(),
            &body.provider,
            &body.expected_account,
            &names,
        )
        .await?;
    Ok(Json(selection_of(&agents, &config, &body.provider).await?))
}

/// The provider's selection under `config`, with what the latest saved selection achieved so far.
async fn selection_of(
    agents: &crate::services::agents::AgentService,
    config: &ProjectConfig,
    provider: &str,
) -> Result<ProviderAccountsEntry, ApiError> {
    let selected = agents
        .provider_accounts_with(Some(config), Some(provider))
        .await
        .into_iter()
        .find(|view| view.provider == provider)
        .ok_or_else(|| {
            FoldError::new(
                fold_core::codes::INTERNAL_ERROR,
                "the provider's selection is gone",
            )
        })?;
    let mut switches = agents.current_switches(config).await?;
    Ok(ProviderAccountsEntry::with_switch(selected, &mut switches))
}

/// The chat models omp lists for its own login and for each omp login registered on the host, which an omp role can name. Read offline from omp's own catalog and kept for a few minutes.
#[utoipa::path(
    get,
    path = "/api/v1/projects/{slug}/omp-models",
    operation_id = "list_omp_models",
    params(("slug" = String, Path, description = "The project slug")),
    responses(
        (status = 200, description = "The models omp lists", body = OmpModelList),
        (status = 401, description = "`human_name_required`", body = ErrorEnvelope),
        (status = 404, description = "`project_not_found`", body = ErrorEnvelope),
        (status = 503, description = "`project_unavailable`", body = ErrorEnvelope),
    )
)]
pub async fn list_omp_models(_human: Human, project: Project) -> Json<OmpModelList> {
    match project.0.agents().omp_models().await {
        Ok(models) => Json(OmpModelList {
            models: models
                .into_iter()
                .map(|model| OmpModelEntry {
                    priced: model.priced(),
                    efforts: Effort::ALL
                        .into_iter()
                        .filter(|effort| effort.listed(&model.thinking))
                        .map(Into::into)
                        .collect(),
                    selector: model.selector,
                    provider: model.provider,
                    name: model.name,
                })
                .collect(),
            problem: None,
        }),
        Err(error) => Json(OmpModelList {
            models: Vec::new(),
            problem: Some(error.message().to_owned()),
        }),
    }
}

/// Save role defaults for new assignments together. Existing work keeps its current settings.
#[utoipa::path(
    put,
    path = "/api/v1/projects/{slug}/agent-settings",
    operation_id = "set_agent_settings",
    params(("slug" = String, Path, description = "The project slug")),
    request_body = SetAgentSettingsBody,
    responses(
        (status = 200, description = "All roles after saving the changed rows", body = Vec<RoleEntry>),
        (status = 400, description = "`invalid_request`, including unconfirmed provider changes", body = ErrorEnvelope),
        (status = 401, description = "`human_name_required`", body = ErrorEnvelope),
        (status = 404, description = "`project_not_found` or `account_not_found`", body = ErrorEnvelope),
        (status = 409, description = "`stale_version`, `invalid_config`, `main_not_supervised`, `account_runtime_mismatch` when a role's selected account has no login of its harness, or `omp_model_not_listed` when omp lists no such model for an omp role's login, or `omp_effort_not_listed` when that model does not list the role's effort", body = ErrorEnvelope),
        (status = 503, description = "`project_unavailable`", body = ErrorEnvelope),
        (status = 500, description = "`accounts_io` or internal error", body = ErrorEnvelope),
    )
)]
pub async fn set_agent_settings(
    human: Human,
    project: Project,
    ApiJson(body): ApiJson<SetAgentSettingsBody>,
) -> Result<Json<Vec<RoleEntry>>, ApiError> {
    let roles = body
        .roles
        .into_iter()
        .map(|row| {
            let effort = match (row.effort, row.expected_effort) {
                (None, None) => None,
                (Some(effort), Some(expected)) => Some(EffortChange {
                    effort: effort.map(Into::into),
                    expected: expected.map(Into::into),
                }),
                _ => {
                    return Err(ApiError::invalid_request(
                        "effort and expected_effort go together: give both, or leave both out to keep the role's effort",
                    ));
                }
            };
            Ok(RoleChange {
                role: row.role.into(),
                runtime: row.runtime.into(),
                model: row.model,
                effort,
                expected_runtime: row.expected_runtime.into(),
                expected_model: row.expected_model,
                expected_account: row.expected_account,
            })
        })
        .collect::<Result<_, _>>()?;
    let change = SettingsChange::Roles {
        roles,
        confirm_provider_change: body.confirm_provider_change,
    };
    let config = project
        .0
        .agents()
        .save_settings(&human.actor(), change)
        .await?;
    Ok(Json(role_entries(&config)))
}

/// Explicitly continue one assignment with the role settings a human confirmed. An idle worker moves at once, in a new session when its runtime or login changes. A working one moves once its turn ends and nothing waits in it, and a lead or the supervised main that changes runtime once the turn after fold asked it for its hand-off note ends, so its new session starts with that note; until then `pending_move` shows the move. A stopped or failed one, or an idle one without a process, keeps no process: the settings apply at its next start.
#[utoipa::path(
    post,
    path = "/api/v1/projects/{slug}/workers/{name}/apply-settings",
    operation_id = "apply_role_settings",
    params(
        ("slug" = String, Path, description = "The project slug"),
        ("name" = String, Path, description = "The worker's agent name"),
    ),
    request_body = ApplyRoleSettingsBody,
    responses(
        (status = 204, description = "The assignment accepted the settings"),
        (status = 400, description = "`invalid_request` or `invalid_name`", body = ErrorEnvelope),
        (status = 401, description = "`human_name_required`", body = ErrorEnvelope),
        (status = 404, description = "`project_not_found`, `worker_process_not_found` or `account_not_found`", body = ErrorEnvelope),
        (status = 409, description = "`worker_busy` when the assignment, selection or pause changed or the worker is starting or stopping, `review_claim_required` when an omp reviewer holds no single pending review, `account_runtime_mismatch` when the selected account has no login of the new settings' harness, or `invalid_config`", body = ErrorEnvelope),
        (status = 503, description = "`project_unavailable`", body = ErrorEnvelope),
        (status = 500, description = "`accounts_io` or internal error", body = ErrorEnvelope),
    )
)]
pub async fn apply_role_settings(
    human: Human,
    project: Project,
    Path((_slug, name)): Path<(String, String)>,
    ApiJson(body): ApiJson<ApplyRoleSettingsBody>,
) -> Result<StatusCode, ApiError> {
    let name = fold(AgentName::parse(&name))?;
    project
        .0
        .agents()
        .apply_role_settings(
            &human.actor(),
            &name,
            &body.expected_session,
            Runtime::from(body.expected_runtime).as_str(),
            body.expected_model.as_deref(),
            &body.expected_account,
        )
        .await?;
    Ok(StatusCode::NO_CONTENT)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn roles_and_states_keep_their_wire_names() {
        for role in Role::ALL {
            let wire = WorkerRole::from(role);
            assert_eq!(serde_json::to_value(wire).unwrap(), role.as_str());
            assert_eq!(Role::from(wire), role);
        }
        for state in fold_core::WorkerState::ALL {
            let wire = WorkerProcessState::from(state);
            assert_eq!(serde_json::to_value(wire).unwrap(), state.as_str());
        }
    }

    #[test]
    fn each_runtime_names_the_provider_and_the_model_need_of_fold_core() {
        for runtime in Runtime::ALL {
            assert_eq!(
                serde_json::to_value(WorkerRuntime::from(runtime)).unwrap(),
                runtime.as_str()
            );
        }
        let entries = serde_json::to_value(runtime_entries()).unwrap();
        assert_eq!(entries[0]["requires_model"], false, "{entries}");
        assert_eq!(entries[0]["provider"], "anthropic", "{entries}");
        assert_eq!(entries[1]["requires_model"], true, "{entries}");
        assert!(entries[1]["provider"].is_null(), "{entries}");
    }
}
