use axum::Json;
use axum::body::Bytes;
use axum::extract::{Path, State};
use axum::http::HeaderValue;
use axum::http::header::CONTENT_TYPE;
use axum::response::IntoResponse;
use fold_core::roles::PermissionBehavior;
use fold_core::{FoldError, PermissionQuestionId, codes};
use fold_store::agents::QuestionRow;
use serde::{Deserialize, Serialize};
use utoipa::ToSchema;
use utoipa_axum::router::OpenApiRouter;
use utoipa_axum::routes;

use super::super::Project;
use super::super::actor::Human;
use super::super::error::{ApiError, ApiJson, ErrorEnvelope};
use super::super::messages::MessageChoice;
use crate::daemon::AppState;
use crate::live::LiveActivity;
use crate::services::agents::{
    NeedsYouAction, NeedsYouItem, NeedsYouKind, PersonGroup, Screen, by_person,
};
use crate::services::reviews::BlockedReason;

pub fn routes() -> OpenApiRouter<AppState> {
    OpenApiRouter::new()
        .routes(routes!(list_worker_questions))
        .routes(routes!(answer_worker_question))
        .routes(routes!(list_needs_you))
}

/// A human's answer to a worker's permission question.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
#[serde(rename_all = "snake_case")]
pub enum Behavior {
    Allow,
    Deny,
}

impl From<Behavior> for PermissionBehavior {
    fn from(behavior: Behavior) -> Self {
        match behavior {
            Behavior::Allow => Self::Allow,
            Behavior::Deny => Self::Deny,
        }
    }
}

impl From<PermissionBehavior> for Behavior {
    fn from(behavior: PermissionBehavior) -> Self {
        match behavior {
            PermissionBehavior::Allow => Self::Allow,
            PermissionBehavior::Deny => Self::Deny,
        }
    }
}

/// The answer a question got.
#[derive(Debug, Serialize, ToSchema)]
pub struct QuestionAnswer {
    pub behavior: Behavior,
    /// `human:<name>`, or `fold` for a deny that fold gave once the project's `permission_wait_minutes` passed without a person's answer.
    #[schema(example = "human:tanim")]
    pub answered_by: String,
    /// The human's note to the worker, or the reason of fold's deny.
    #[schema(required = true)]
    pub message: Option<String>,
    /// UTC milliseconds.
    #[schema(value_type = i64)]
    pub answered_at: fold_core::Timestamp,
}

/// A tool call of a worker that a permission rule marks `ask` and Claude Code's auto mode would not decide. The worker waits until a human allows or denies it.
#[derive(Debug, Serialize, ToSchema)]
pub struct WorkerQuestionEntry {
    #[schema(example = "pq-3")]
    pub id: String,
    /// The worker's agent name.
    #[schema(example = "web-worker")]
    pub worker: String,
    #[schema(example = "Bash")]
    pub tool: String,
    /// The tool's input as Claude Code sent it, such as `{"command": "make deploy"}`. It is shown here and never logged.
    #[schema(value_type = Object)]
    pub input: serde_json::Value,
    /// UTC milliseconds.
    #[schema(value_type = i64)]
    pub asked_at: fold_core::Timestamp,
    /// Null while the question is open.
    #[schema(required = true)]
    pub answer: Option<QuestionAnswer>,
}

impl From<QuestionRow> for WorkerQuestionEntry {
    fn from(row: QuestionRow) -> Self {
        Self {
            id: row.number.map(|id| id.to_string()).unwrap_or_default(),
            worker: row.agent.to_string(),
            tool: row.tool,
            input: row.input,
            asked_at: row.created_at,
            answer: row.answer.map(|answer| QuestionAnswer {
                behavior: answer.behavior.into(),
                answered_by: answer.answered_by,
                message: answer.message,
                answered_at: answer.created_at,
            }),
        }
    }
}

/// The open permission questions, oldest first.
#[derive(Debug, Serialize, ToSchema)]
pub struct WorkerQuestionList {
    pub items: Vec<WorkerQuestionEntry>,
}

#[derive(Debug, Deserialize, ToSchema)]
pub struct AnswerWorkerQuestionBody {
    pub behavior: Behavior,
    /// A note for the worker: the tool error it gets with `deny`, or what it reads with the answer after a restart.
    #[serde(default)]
    pub message: Option<String>,
}

/// Why an item waits for a human.
#[derive(Debug, Clone, Copy, Serialize, ToSchema)]
#[serde(rename_all = "snake_case")]
pub enum NeedsYouItemKind {
    /// An open ask from an agent to a human: a message the agent marked as asking, a question with choices, or a worker's `AskUserQuestion` call, with no human reply in its thread and no closure. A report to the humans is not an item.
    Question,
    /// A worker's permission question; `title` holds the call. fold denies it once the project's `permission_wait_minutes` passed without an answer, which ends the item.
    Permission,
    /// A proposal of a marked task that waits for a human approval.
    HumanReview,
    /// A card draft that waits for its human requester, whom `human` names, or for the main agent or a human because its agent requester has stopped: `agent` then names that requester and `reason` says who decides.
    RequestDraft,
    /// A human task in Todo: every prerequisite is Done and a person does the work, then marks it Done.
    HumanTask,
    /// A task on hold, which waits until a human takes the hold off; `reason` says why. The wire value stays `blocker`, which the web app and stored notices read.
    #[serde(rename = "blocker")]
    Hold,
    /// A human change from the project folder that conflicts with main: main did not move, and the main agent explains the conflict in its conversation and prepares the merge for the human's OK. `commit` is the human's Git commit, null for a change `fld record` read from the folder, and `paths` the conflicting files.
    HumanChange,
    /// The project folder's Git branch or HEAD shows a change fold did not make, such as another branch checked out, a reset or a stash, so fold does not update the folder; `reason` is the command that brings the branch back.
    HeadMoved,
    /// Paths main changed hold changes of the human's that no revision records, so fold does not update the project folder until the human records them with `fld record` or takes them back; `paths` names them and `reason` the command.
    FolderHeld,
    /// `fld unstash` wrote conflict markers into the files `paths` names and kept the stash entry, so fold does not update the project folder until the human fixes the files and records them with `fld record`; `reason` says so.
    UnstashConflicted,
    /// The checks file on main is not valid, so fold holds the integrations of proposals until a revision of main fixes it; `title` states the file, the line and the problem, and `paths` names the file.
    ChecksFileInvalidOnMain,
    /// The newest setup preflight of main failed and no human let task workers start anyway, so fold refuses task worker starts: `title` names the revision and the exit code, `log` holds the end of the setup's log, `paths` names the checks file, `reason` what the human does and `actions` `run_setup_again` and `let_starts_continue`. A preflight that passes, a checks file without `[setup]` on main or the override ends the item.
    SetupPreflightFailed,
    /// The `[cleanup]` of a closed task workspace or review checkout, or of fold's check folder after a check run, failed or ran out of time, and no later run of it passed: `folder` names the workspace or `checks`, `code` is `workspace_cleanup_failed` or `workspace_cleanup_timed_out`, `title` names the folder and the exit code, `log` holds the end of the cleanup's log, `paths` names the checks file and `reason` what the human does. The workspace closed all the same. `fld gc` runs the same command again, and a pass ends the item.
    CleanupFailed,
    /// The worker `agent` failed because it cannot reach fold: its fold MCP server did not connect, or the fld binary it would start is gone. Starting it again fails the same way until the daemon runs the installed fld; `reason` says what the human does. A daemon start resumes the worker once fld is there. The item ends when the worker runs again, through that resume or through `resume_worker`. The same kind holds a worker that could not start because the project's account is missing or its token cannot be read; `reason` says to add the account or choose another, then to message the worker, which resumes it.
    WorkerUnreachable,
    /// The worker `agent`, which a person moved to another runtime, failed to start on it: `runtime` names that runtime, `from_runtime` and `from_model` the ones it ran before, `title` the failure's code and `reason` what the human does. fold kept its claims, tasks and proposals and never moves it back by itself; its `switch_back` action does on a person's word. The failure's own item, such as a `worker_unreachable`, can wait next to it. The item ends when the worker runs again.
    RuntimeMoveFailed,
    /// The worker `agent` repeatedly failed before reaching the model; `title` holds its error and `reason` what to check. With a null `agent`, `agents` names the workers waiting for the same provider and account to answer.
    WorkerModelUnreachable,
    /// The worker `agent` failed because the daemon found no `claude` on the `PATH` it gives workers, which it reads from the user's login shell at its start. `reason` says what the human does; a daemon start resumes the worker, and the item ends when the worker runs again.
    ClaudeNotFound,
    /// fold turned the notice target `target` off: its receiver answered 410 Gone, a send failed every try of its retry schedule (about 8.6 hours), or 20 tries in a row failed. `title` is its name and `reason` says why and what the human does. A test send that gets through turns it on again and ends the item.
    NotifyTargetOff,
    /// Files of the project folder changed during the tool calls of supervised workers, so fold does not offer them as the human's change: `agents` names the workers' agents and `agent` the first, `paths` the files and `reason` the choices. The human records them with `record_agent_changes`, puts them aside with `restore_agent_changes` or takes them as their own with `ignore_agent_changes`; the item ends when every path is settled.
    AgentChange,
    /// Shared reference files changed during a tool call of the supervised worker `agent`: `paths` names the files and `reason` what the human does, check the files and run `fld share --dismiss`, which ends the item. Workers read shared files through links into the project folder, where a write has no history to undo it.
    SharedChanged,
    /// The worker `agent` on `task` stalled, fold told its lead, or else the main agent, and one more stall window passed without a fix, or no agent can act on it: `activity` says what fold saw and `reason` what the human does. The web's Restart worker calls `restart_worker`. The item ends when the worker works again. fold keeps it in memory, so after a daemon start it counts from that start.
    WorkerStalled,
    /// The workers in `agents` reached `limit` on one provider and account. The newest message supplies the reset wording and instant, when known, and `reset_seen_at` the time fold read it; when neither is known, the reset time is unknown and fold tries one turn again with a growing wait. fold retries their turns after the reset.
    UsageLimit,
    /// The claim of the worker `agent` on `task`, or its review claim on `proposal`, went stale: it made no fold call for the lease, fold told its lead, or else the main agent, and one more stall window passed without a renewal, or no agent can act on it. `action` and `reason` say what the human does. The item ends when the worker renews the claim with any fold call, or when the claim is released or taken over.
    StaleClaim,
    /// The provider refused the login of `account` for the workers in `agents`. `reason` describes the fix. `actions` offers a pause and eligible switches on that provider only.
    LoginRefused,
    /// The idle workers in `agents` on one runtime, provider and account stopped at a spend limit or cost cap, such as omp's `cost_cap` or Claude Code's monthly spend limit. It is no usage limit: fold runs no turn again by itself, and a message to such a worker waits. `title` holds the newest error, `reason` what the human does and `actions` a pause; the web's Continue calls `continue_worker` for each worker in `agents`, and its Restart worker `restart_worker`. The item ends when a turn of each worker ends another way, or a person continues or restarts it.
    CostCap,
    /// The context of the idle worker `agent` no longer fits its model's context window, so the same session fails again. `title` holds the error and `reason` says to restart the worker in a new session, which keeps its claims, tasks and proposals; the web's Restart worker calls `restart_worker`. The item ends when a turn of the worker ends another way.
    ContextExhausted,
    /// The automatic integration skips the approved open `proposal` of `task` because fold's own step failed its integration run `run` of `version`: `integration_reason` `fold_failed` when fold could not run the checks, `check_dir_setup` when their setup failed the first time for the version in fold's check directory. With `batch`, the run is the review batch's own `fold_failed` run, which holds every member: `proposal`, `task`, `version` and `title` are then those of the member the run is stored on, the last one that merged. `title` is the proposal title and `reason` what to do: read the run's log, then integrate the proposal or the batch again after the fault is fixed, or clean the check directory on the user's word. Under the automatic integration, fold told the review lead and the main agent once for the run. The item ends when the proposal or the batch integrates, a member's newer version or a new integration run comes, main moves past a `fold_failed` run, or a clean of the check directory follows a `check_dir_setup` run.
    IntegrationBlocked,
    /// A project rule an agent proposed waits for a person: `knowledge` names the entry and `title` its title. It binds no agent until a person verifies it in Requests → Knowledge; a decision on it, or its correction, ends the item.
    KnowledgeRule,
    /// A goal version waits for a person's approval: `goal` and `version` name the latest version of a goal that is not cancelled, submitted and not decided, `title` is its outcome and `reason` names the active version an approval replaces. An approval, a return or a newer version ends the item.
    GoalApproval,
    /// A person paused `goal`: new starts of its work wait until a person resumes it. `version` is the paused active version, `title` its outcome and `reason` the pause's reason; `since` is the pause. A resume or a cancellation ends the item.
    GoalPaused,
    /// `goal` is cancelled and its tasks still have open proposals or unreleased implementation claims for a person to dispose of: `version` is the cancelled version and `title` its outcome; `since` is the cancellation. The item ends when the last such proposal closes and the last claim is released.
    GoalCancelled,
}

/// Why fold's own step holds an `integration_blocked` item: the same value as `details.reason` of the refusal of `integrate_proposal`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, ToSchema)]
#[serde(rename_all = "snake_case")]
pub enum IntegrationBlockedReason {
    /// fold could not run the integration checks on this version and main.
    FoldFailed,
    /// The setup of the integration checks failed the first time for this version in fold's check directory, and no clean of the directory came after.
    CheckDirSetup,
}

impl From<BlockedReason> for IntegrationBlockedReason {
    fn from(reason: BlockedReason) -> Self {
        match reason {
            BlockedReason::FoldFailed => Self::FoldFailed,
            BlockedReason::CheckDirSetup => Self::CheckDirSetup,
        }
    }
}

/// A usage limit of Claude Code: `session`, `weekly`, `opus`, `sonnet`, or `usage` for the older message that names no kind.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, ToSchema)]
#[serde(rename_all = "snake_case")]
pub enum UsageLimitKind {
    Session,
    Weekly,
    Opus,
    Sonnet,
    Usage,
}

impl From<fold_core::turn_waits::LimitKind> for UsageLimitKind {
    fn from(kind: fold_core::turn_waits::LimitKind) -> Self {
        use fold_core::turn_waits::LimitKind;
        match kind {
            LimitKind::Session => Self::Session,
            LimitKind::Weekly => Self::Weekly,
            LimitKind::Opus => Self::Opus,
            LimitKind::Sonnet => Self::Sonnet,
            LimitKind::Usage => Self::Usage,
        }
    }
}

/// What a human can do from an item.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, ToSchema)]
#[serde(rename_all = "snake_case")]
pub enum NeedsYouActionKind {
    /// Pause every agent of the project, as `pause_project` does.
    Pause,
    /// Select `account` for the item's provider with `PUT /api/v1/projects/{slug}/account`, using the item's `selected_account` as `expected_account`.
    SwitchAccount,
    /// Run the setup preflight of main again, as `POST /api/v1/projects/{slug}/setup-preflight/runs` does.
    RunSetupAgain,
    /// Let task workers start despite the failed setup preflight, as `POST /api/v1/projects/{slug}/setup-preflight/override` does.
    LetStartsContinue,
    /// Set the role of the worker `agent` back to `from_runtime` and `from_model` with `PUT /api/v1/projects/{slug}/agent-settings`, continue the worker with them through `POST /api/v1/projects/{slug}/workers/{name}/apply-settings`, then start it again with `POST /api/v1/projects/{slug}/workers/{name}/restart`.
    SwitchBack,
}

/// One action of an item.
#[derive(Debug, Clone, Serialize, ToSchema)]
pub struct NeedsYouActionEntry {
    pub action: NeedsYouActionKind,
    /// The account of a `switch_account`, by name; absent for every other action.
    #[serde(skip_serializing_if = "Option::is_none")]
    #[schema(example = "work-b")]
    pub account: Option<String>,
}

impl From<NeedsYouAction> for NeedsYouActionEntry {
    fn from(action: NeedsYouAction) -> Self {
        match action {
            NeedsYouAction::Pause => Self {
                action: NeedsYouActionKind::Pause,
                account: None,
            },
            NeedsYouAction::SwitchAccount(name) => Self {
                action: NeedsYouActionKind::SwitchAccount,
                account: Some(name.as_str().to_owned()),
            },
            NeedsYouAction::RunSetupAgain => Self {
                action: NeedsYouActionKind::RunSetupAgain,
                account: None,
            },
            NeedsYouAction::LetStartsContinue => Self {
                action: NeedsYouActionKind::LetStartsContinue,
                account: None,
            },
            NeedsYouAction::SwitchBack => Self {
                action: NeedsYouActionKind::SwitchBack,
                account: None,
            },
        }
    }
}

/// The screen that answers an item: `messages` opens the thread, `worker` the asking worker, `proposal` the proposal, `request` the request, `task` the task, `repository` the history of main, `settings` the project's notice targets, `knowledge` the project's knowledge entries and `goal` the goal, at the exact version of a `goal_approval`.
#[derive(Debug, Clone, Copy, Serialize, ToSchema)]
#[serde(rename_all = "snake_case")]
pub enum NeedsYouScreen {
    Messages,
    Worker,
    Proposal,
    Request,
    Task,
    Repository,
    Settings,
    Knowledge,
    Goal,
}

/// One item that waits for a human. Only the ids its kind has are set.
#[derive(Debug, Serialize, ToSchema)]
pub struct NeedsYouEntry {
    pub kind: NeedsYouItemKind,
    pub screen: NeedsYouScreen,
    /// UTC milliseconds since the item waits.
    #[schema(value_type = i64)]
    pub since: fold_core::Timestamp,
    /// The question message of a `question`.
    #[schema(required = true, example = "m-31")]
    pub message: Option<String>,
    /// The thread of a `question`.
    #[schema(required = true, example = "m-31")]
    pub thread: Option<String>,
    /// The permission question of a `permission`.
    #[schema(required = true, example = "pq-3")]
    pub question: Option<String>,
    /// The agent that asks; for a `request_draft`, its requester whose worker has stopped.
    #[schema(required = true, example = "web-worker")]
    pub agent: Option<String>,
    /// The tool of a `permission`.
    #[schema(required = true, example = "Bash")]
    pub tool: Option<String>,
    #[schema(required = true, example = "T-12")]
    pub task: Option<String>,
    #[schema(required = true, example = "P-3")]
    pub proposal: Option<String>,
    #[schema(required = true, example = "RQ-4")]
    pub request: Option<String>,
    /// The human a `human_review` or a `request_draft` waits for, or whose change a `human_change` is; null when any human may answer.
    #[schema(required = true, example = "tanim")]
    pub human: Option<String>,
    /// The humans a `question` names, in name order, when none of its recipients is `humans`: it waits for each of them, as their Messages count does. Empty when any human may answer, and for every other kind.
    #[schema(example = json!(["ana", "bob"]))]
    pub humans: Vec<String>,
    /// The options of a `question` with choices; empty otherwise.
    pub choices: Vec<MessageChoice>,
    /// The short header of a `question`, such as `Chart library`.
    #[schema(required = true, example = "Chart library")]
    pub header: Option<String>,
    /// How many questions a `question` asks as one set, which a human answers together in one reply; 0 for every other kind.
    pub questions: usize,
    /// The call of a `permission`, the Bash command or else the tool's input, on one line and shortened; the second line of a `human_review` (the proposal title) and of a `request_draft` (the request title, which the claim gave it); the task title of a `human_task` or a `blocker`; the file, line and problem of a `checks_file_invalid_on_main`; the revision and exit code of a `setup_preflight_failed`; the proposal title of an `integration_blocked`; the entry title of a `knowledge_rule`; the goal version's outcome of a `goal_approval`, a `goal_paused` or a `goal_cancelled`; Claude Code's error of a `worker_model_unreachable`, and its newest message of the waits of a `usage_limit` or a `login_refused`; what fold saw of a `worker_stalled` at the read, such as `No activity from @web-worker for 12 min`, in the words of the board's chip.
    #[schema(required = true, example = "Database schema for reports")]
    pub title: Option<String>,
    /// The reason of a `blocker`; the command that brings the Git branch back for `head_moved`, records the folder's changes for `folder_held`, ends the conflict for `unstash_conflicted`, or lets the worker of a `worker_unreachable` reach fold again; what to check for a `worker_model_unreachable`; what fold does about a `usage_limit`; the fix of the refused account of a `login_refused`, `fld account update <account>` with a new token or `claude login` for `default`; the next steps of an `integration_blocked`; who decides a `request_draft` whose agent requester has stopped; the active version a `goal_approval` replaces, such as `it replaces the active v2`; the person's reason of a `goal_paused`.
    #[schema(required = true, example = "Wait until the design is signed off")]
    pub reason: Option<String>,
    /// The human's Git commit of a `human_change`.
    #[schema(required = true, example = "9f2c4e1a7b3d5f6e8a0c2b4d6f8e0a1c3b5d7f9e")]
    pub commit: Option<String>,
    /// The files of a `human_change` that conflict with main, those of a `folder_held` that keep the project folder where it is, those of an `unstash_conflicted` that hold the conflict, or those of an `agent_change` that a worker changed, in path order; empty otherwise.
    pub paths: Vec<String>,
    /// The notice target of a `notify_target_off`.
    #[schema(required = true, example = "nt-3")]
    pub target: Option<String>,
    /// The agents of an `agent_change`, and the workers whose turn waits of a `worker_model_unreachable` for the network, a `usage_limit` or a `login_refused`, in name order; empty for every other kind.
    #[schema(example = json!(["reviewer-35"]))]
    pub agents: Vec<String>,
    /// What fold saw of the worker of a `worker_stalled`; null for every other kind.
    #[schema(required = true)]
    pub activity: Option<LiveActivity>,
    /// The limit of a `usage_limit`; null for every other kind.
    #[schema(required = true)]
    pub limit: Option<UsageLimitKind>,
    /// Claude Code's wording of the reset of a `usage_limit`, such as `1:50am (Asia/Tokyo)` or `Mon 12:00am`, a local time without a date; null when its message gives none, and for every other kind.
    #[schema(required = true, example = "1:50am (Asia/Tokyo)")]
    pub reset: Option<String>,
    /// UTC milliseconds of the reset of a `usage_limit`, when the runtime's message gives the instant or a delay; null otherwise.
    #[schema(value_type = Option<i64>, required = true)]
    pub resets_at: Option<fold_core::Timestamp>,
    /// UTC milliseconds when fold read the message that `reset` and `resets_at` come from, the newest of the item's turns; null for every other kind.
    #[schema(value_type = Option<i64>, required = true)]
    pub reset_seen_at: Option<fold_core::Timestamp>,
    /// What the human can do from the item, such as `pause` for a `usage_limit` or a `login_refused`; empty for most kinds.
    pub actions: Vec<NeedsYouActionEntry>,
    /// What the human does about the worker of a `worker_stalled` or a `stale_claim`; null for every other kind.
    #[schema(required = true)]
    pub action: Option<crate::http::tasks::PersonAction>,
    /// The provider of a worker's model failure or wait, as omp names it, such as `anthropic` or `openai-codex`. A switch never crosses providers.
    #[serde(skip_serializing_if = "Option::is_none")]
    #[schema(example = "anthropic")]
    pub provider: Option<String>,
    /// The harness of a worker's model failure or wait. A named Anthropic account can hold a Claude Code login and an omp login, so a `login_refused` names the harness whose login was refused.
    #[serde(skip_serializing_if = "Option::is_none")]
    #[schema(example = "omp")]
    pub runtime: Option<super::workers::WorkerRuntime>,
    /// The runtime a `runtime_move_failed` worker ran before the move; absent for every other kind.
    #[serde(skip_serializing_if = "Option::is_none")]
    #[schema(example = "claude")]
    pub from_runtime: Option<super::workers::WorkerRuntime>,
    /// The model a `runtime_move_failed` worker ran before the move, absent for its role default and for every other kind.
    #[serde(skip_serializing_if = "Option::is_none")]
    #[schema(example = "sonnet")]
    pub from_model: Option<String>,
    /// The current project selection for this provider, empty if none. Sent for `usage_limit` and `login_refused`.
    #[serde(skip_serializing_if = "Option::is_none")]
    #[schema(example = "work-b")]
    pub selected_account: Option<String>,
    /// The account of a waiting turn, even after a switch; `default` for Claude Code's own login. Null when not known.
    #[schema(required = true, example = "work-a")]
    pub account: Option<String>,
    /// The end of the setup's log of a `setup_preflight_failed`, or of the cleanup's log of a `cleanup_failed`, at most 30 lines; absent for every other kind.
    #[serde(skip_serializing_if = "Option::is_none")]
    #[schema(example = "error: .env not found")]
    pub log: Option<String>,
    /// The folder of a `cleanup_failed`: a workspace id, or `checks` for fold's check folder; absent for every other kind.
    #[serde(skip_serializing_if = "Option::is_none")]
    #[schema(example = "ws-12")]
    pub folder: Option<String>,
    /// The stable code of a `cleanup_failed`: `workspace_cleanup_failed` or `workspace_cleanup_timed_out`; of a `login_refused` that fold holds because the host disabled or drains the login: `account_disabled` or `account_draining`; absent for every other kind.
    #[serde(skip_serializing_if = "Option::is_none")]
    #[schema(example = "workspace_cleanup_failed")]
    pub code: Option<String>,
    /// The proposal version of an `integration_blocked`, or the goal version of a `goal_approval`, a `goal_paused` or a `goal_cancelled`; absent for every other kind.
    #[serde(skip_serializing_if = "Option::is_none")]
    #[schema(example = 4)]
    pub version: Option<u32>,
    /// The review batch of an `integration_blocked` whose own run holds all its members; absent for one proposal's run and for every other kind.
    #[serde(skip_serializing_if = "Option::is_none")]
    #[schema(example = "rb-3")]
    pub batch: Option<String>,
    /// The integration run of an `integration_blocked`; absent for every other kind.
    #[serde(skip_serializing_if = "Option::is_none")]
    #[schema(example = "cr-12")]
    pub run: Option<String>,
    /// The proposed rule of a `knowledge_rule`; absent for every other kind.
    #[serde(skip_serializing_if = "Option::is_none")]
    #[schema(example = "K-3")]
    pub knowledge: Option<String>,
    /// The goal of a `goal_approval`, a `goal_paused` or a `goal_cancelled`; absent for every other kind.
    #[serde(skip_serializing_if = "Option::is_none")]
    #[schema(example = "G-2")]
    pub goal: Option<String>,
    /// Why fold's own step holds an `integration_blocked`; absent for every other kind.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub integration_reason: Option<IntegrationBlockedReason>,
    /// The current version of the proposal of a `human_review` changes `fold-checks.toml` against its base, whether or not the task had a human review mark before. Always sent; false for every other kind.
    #[schema(required = false)]
    pub changes_checks_file: bool,
    /// The later open asks of a `question`'s agent in the same thread to the same people that a human's reply in the thread ends with this one, such as `m-44`, in number order; absent when there are none. They are no items of their own, but each is still an open ask of its thread. Only asks without choices or a question set fold: an answer to this ask, or its closure, ends only it, and the next ask then shows as its own item.
    #[serde(skip_serializing_if = "Vec::is_empty")]
    #[schema(required = false)]
    pub later_asks: Vec<String>,
}

impl From<NeedsYouItem> for NeedsYouEntry {
    fn from(item: NeedsYouItem) -> Self {
        let kind = match item.kind {
            NeedsYouKind::Question => NeedsYouItemKind::Question,
            NeedsYouKind::Permission => NeedsYouItemKind::Permission,
            NeedsYouKind::HumanReview => NeedsYouItemKind::HumanReview,
            NeedsYouKind::RequestDraft => NeedsYouItemKind::RequestDraft,
            NeedsYouKind::HumanTask => NeedsYouItemKind::HumanTask,
            NeedsYouKind::Hold => NeedsYouItemKind::Hold,
            NeedsYouKind::HumanChange => NeedsYouItemKind::HumanChange,
            NeedsYouKind::HeadMoved => NeedsYouItemKind::HeadMoved,
            NeedsYouKind::FolderHeld => NeedsYouItemKind::FolderHeld,
            NeedsYouKind::UnstashConflicted => NeedsYouItemKind::UnstashConflicted,
            NeedsYouKind::ChecksFileInvalidOnMain => NeedsYouItemKind::ChecksFileInvalidOnMain,
            NeedsYouKind::SetupPreflightFailed => NeedsYouItemKind::SetupPreflightFailed,
            NeedsYouKind::CleanupFailed => NeedsYouItemKind::CleanupFailed,
            NeedsYouKind::WorkerUnreachable => NeedsYouItemKind::WorkerUnreachable,
            NeedsYouKind::RuntimeMoveFailed => NeedsYouItemKind::RuntimeMoveFailed,
            NeedsYouKind::WorkerModelUnreachable => NeedsYouItemKind::WorkerModelUnreachable,
            NeedsYouKind::ClaudeNotFound => NeedsYouItemKind::ClaudeNotFound,
            NeedsYouKind::NotifyTargetOff => NeedsYouItemKind::NotifyTargetOff,
            NeedsYouKind::AgentChange => NeedsYouItemKind::AgentChange,
            NeedsYouKind::SharedChanged => NeedsYouItemKind::SharedChanged,
            NeedsYouKind::WorkerStalled => NeedsYouItemKind::WorkerStalled,
            NeedsYouKind::UsageLimit => NeedsYouItemKind::UsageLimit,
            NeedsYouKind::StaleClaim => NeedsYouItemKind::StaleClaim,
            NeedsYouKind::LoginRefused => NeedsYouItemKind::LoginRefused,
            NeedsYouKind::IntegrationBlocked => NeedsYouItemKind::IntegrationBlocked,
            NeedsYouKind::CostCap => NeedsYouItemKind::CostCap,
            NeedsYouKind::ContextExhausted => NeedsYouItemKind::ContextExhausted,
            NeedsYouKind::KnowledgeRule => NeedsYouItemKind::KnowledgeRule,
            NeedsYouKind::GoalApproval => NeedsYouItemKind::GoalApproval,
            NeedsYouKind::GoalPaused => NeedsYouItemKind::GoalPaused,
            NeedsYouKind::GoalCancelled => NeedsYouItemKind::GoalCancelled,
        };
        let screen = match item.kind.screen() {
            Screen::Messages => NeedsYouScreen::Messages,
            Screen::Worker => NeedsYouScreen::Worker,
            Screen::Proposal => NeedsYouScreen::Proposal,
            Screen::Request => NeedsYouScreen::Request,
            Screen::Task => NeedsYouScreen::Task,
            Screen::Repository => NeedsYouScreen::Repository,
            Screen::Settings => NeedsYouScreen::Settings,
            Screen::Knowledge => NeedsYouScreen::Knowledge,
            Screen::Goal => NeedsYouScreen::Goal,
        };
        Self {
            kind,
            screen,
            since: item.since,
            message: item.message.map(|(message, _)| message.to_string()),
            thread: item.message.map(|(_, thread)| thread.to_string()),
            question: item.question.map(|id| id.to_string()),
            agent: item.agent.map(|agent| agent.to_string()),
            tool: item.tool,
            task: item.task.map(|id| id.to_string()),
            proposal: item.proposal.map(|id| id.to_string()),
            request: item.request.map(|id| id.to_string()),
            human: item.human.map(|human| human.to_string()),
            humans: item.humans.iter().map(ToString::to_string).collect(),
            choices: item.choices.into_iter().map(MessageChoice::from).collect(),
            header: item.header,
            questions: item.questions,
            title: item.title,
            reason: item.reason,
            commit: item.commit,
            paths: item.paths,
            target: item.target.map(|target| target.to_string()),
            agents: item.agents.iter().map(ToString::to_string).collect(),
            activity: item.activity,
            limit: item.limit.map(UsageLimitKind::from),
            reset: item.reset,
            resets_at: item.resets_at,
            reset_seen_at: item.reset_seen_at,
            actions: item.actions.into_iter().map(Into::into).collect(),
            action: item.action.map(crate::http::tasks::PersonAction::from),
            provider: item.provider,
            runtime: item.runtime.map(Into::into),
            from_runtime: item.from_runtime.map(Into::into),
            from_model: item.from_model,
            selected_account: matches!(
                item.kind,
                NeedsYouKind::LoginRefused | NeedsYouKind::UsageLimit
            )
            .then(|| {
                item.selected_account
                    .map_or_else(String::new, |name| name.to_string())
            }),
            account: item.account.map(|name| name.as_str().to_owned()),
            log: item.log,
            folder: item.folder,
            code: item.code.map(str::to_owned),
            version: item.version,
            batch: item.batch.map(|batch| batch.to_string()),
            run: item.run.map(|run| run.to_string()),
            knowledge: item.knowledge.map(|entry| entry.to_string()),
            goal: item.goal.map(|goal| goal.to_string()),
            integration_reason: item.blocked.map(IntegrationBlockedReason::from),
            changes_checks_file: item.changes_checks_file,
            later_asks: item.later_asks.iter().map(ToString::to_string).collect(),
        }
    }
}

/// Every item that waits for a human, oldest first.
#[derive(Debug, Serialize, ToSchema)]
pub struct NeedsYouList {
    pub items: Vec<NeedsYouEntry>,
    /// The items by the person responsible, named people by name and then the items any human may answer; absent when there are no items.
    #[serde(skip_serializing_if = "Vec::is_empty")]
    #[schema(required = false)]
    pub people: Vec<NeedsYouPerson>,
}

/// The items one person is responsible for: the human an item waits for, or each human a `question` names.
#[derive(Debug, Serialize, ToSchema)]
pub struct NeedsYouPerson {
    /// Null for the items any human may answer.
    #[schema(required = true, example = "ana")]
    pub human: Option<String>,
    pub items: usize,
    /// Of `items`, those that started to wait in the last 24 hours.
    pub new: usize,
    /// UTC milliseconds since the oldest item waits.
    #[schema(value_type = i64)]
    pub oldest: fold_core::Timestamp,
}

impl From<PersonGroup> for NeedsYouPerson {
    fn from(group: PersonGroup) -> Self {
        Self {
            human: group.human.map(|human| human.to_string()),
            items: group.items,
            new: group.new,
            oldest: group.oldest,
        }
    }
}

/// The open permission questions of the project's workers, oldest first. A worker's `AskUserQuestion` call is not among them: it is a question message.
#[utoipa::path(
    get,
    path = "/api/v1/projects/{slug}/worker-questions",
    operation_id = "list_worker_questions",
    params(("slug" = String, Path, description = "The project slug")),
    responses(
        (status = 200, description = "The open questions", body = WorkerQuestionList),
        (status = 404, description = "`project_not_found`", body = ErrorEnvelope),
        (status = 503, description = "`project_unavailable`", body = ErrorEnvelope),
        (status = 500, description = "Internal error", body = ErrorEnvelope),
    )
)]
pub async fn list_worker_questions(project: Project) -> Result<Json<WorkerQuestionList>, ApiError> {
    let questions = project.0.agents().open_permission_questions().await?;
    Ok(Json(WorkerQuestionList {
        items: questions.into_iter().map(Into::into).collect(),
    }))
}

/// A named human allows or denies a worker's tool call. The answer reaches the waiting worker at once, or as the first turn of its session when fold resumes it after a restart.
#[utoipa::path(
    post,
    path = "/api/v1/projects/{slug}/worker-questions/{id}/answer",
    operation_id = "answer_worker_question",
    params(
        ("slug" = String, Path, description = "The project slug"),
        ("id" = String, Path, description = "The question, such as `pq-3`"),
    ),
    request_body = AnswerWorkerQuestionBody,
    responses(
        (status = 200, description = "The answered question", body = WorkerQuestionEntry),
        (status = 400, description = "`invalid_request` or `invalid_id`", body = ErrorEnvelope),
        (status = 401, description = "`human_name_required`", body = ErrorEnvelope),
        (status = 404, description = "`permission_question_not_found` or `project_not_found`", body = ErrorEnvelope),
        (status = 409, description = "`permission_question_closed`: the question has its answer, or fold stopped its worker", body = ErrorEnvelope),
        (status = 503, description = "`project_unavailable`", body = ErrorEnvelope),
        (status = 500, description = "Internal error", body = ErrorEnvelope),
    )
)]
pub async fn answer_worker_question(
    human: Human,
    project: Project,
    Path((_slug, id)): Path<(String, String)>,
    ApiJson(body): ApiJson<AnswerWorkerQuestionBody>,
) -> Result<Json<WorkerQuestionEntry>, ApiError> {
    let id = id
        .parse::<PermissionQuestionId>()
        .map_err(FoldError::from)?;
    let answered = project
        .0
        .agents()
        .answer_worker_permission(&human.actor(), id, body.behavior.into(), body.message)
        .await?;
    Ok(Json(answered.into()))
}

/// Every item that waits for a human, oldest first: open asks from agents to a human (messages marked as asking, questions with choices and `AskUserQuestion` calls), workers' permission questions, proposals waiting for a human approval, card drafts waiting for their human requester, a Git branch of the project folder that fold did not move, a project folder that waits on changes of the human's that no revision records, which a waiting conflicted human change stands for while it waits, an unstash whose conflict markers wait in the folder, which stands for the folder too, a worker that failed because it cannot reach fold, a worker whose turns fail before they reach the model, the turns that could not reach the model at all and those that reached a usage limit, which fold runs again, a notice target fold turned off, which a person's change of the target or a test send that gets through ends, and the files that changed in the project folder during supervised workers' tool calls, whose paths leave the waiting folder's item, stale claims whose holder's lead did not act or that no agent can act on, and approved proposals that the automatic integration skips because fold's own step failed their integration run. Each item names the screen that answers it. The list changes with the stored events `message.sent`, `message.ask_closed`, `message.ask_reopened`, `worker.permission_asked`, `worker.permission_answered`, `worker.stopped`, `worker.failed`, `review.submitted`, `task.human_review_set`, `task.human_review_cleared`, `proposal.*`, `request.*`, `git.head_moved`, `git.uncommitted_changes`, `git.attention_cleared`, `stash.conflicted`, `stash.dropped`, `stash.discarded`, `worker.started`, `worker.resumed`, `worker.refreshed` and `worker.model_unreachable`, `notify.target_changed`, `folder.agent_changed`, `folder.agent_change_cleared`, `worker.waiting`, `worker.wait_ended`, `claim.*`, `checks.started`, `checks.finished`, `checks.dir_cleaned` and `main.advanced`, and with the live `worker.output` steps `result` and `result_error`, which end a turn, and with the live `workspace.changed` whose `stalled` changed, which starts or ends a `worker_stalled` item.
#[utoipa::path(
    get,
    path = "/api/v1/projects/{slug}/needs-you",
    operation_id = "list_needs_you",
    params(("slug" = String, Path, description = "The project slug")),
    responses(
        (status = 200, description = "The items", body = NeedsYouList),
        (status = 404, description = "`project_not_found`", body = ErrorEnvelope),
        (status = 503, description = "`project_unavailable`", body = ErrorEnvelope),
        (status = 500, description = "Internal error", body = ErrorEnvelope),
    )
)]
pub async fn list_needs_you(
    State(state): State<AppState>,
    project: Project,
) -> Result<impl IntoResponse, ApiError> {
    let read = project.0.needs_you(state.projects.notify()).await?;
    let body = read
        .body
        .get_or_try_init(async || needs_you_body(&read.items, project.0.clock.now()))
        .await?;
    Ok((
        [(CONTENT_TYPE, HeaderValue::from_static("application/json"))],
        body.clone(),
    ))
}

fn needs_you_body(items: &[NeedsYouItem], now: fold_core::Timestamp) -> Result<Bytes, FoldError> {
    serde_json::to_vec(&NeedsYouList {
        items: items.iter().cloned().map(Into::into).collect(),
        people: by_person(items, now).into_iter().map(Into::into).collect(),
    })
    .map(Bytes::from)
    .map_err(|_| {
        FoldError::new(
            codes::INTERNAL_ERROR,
            "the Needs you list did not serialise",
        )
    })
}
