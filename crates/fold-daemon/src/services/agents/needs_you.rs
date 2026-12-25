use std::collections::{BTreeMap, BTreeSet, HashMap};

use fold_core::accounts::AccountName;
use fold_core::config::Runtime;
use fold_core::policy::RequesterStanding;
use fold_core::recovery::TurnStop;
use fold_core::requests::{RequestState, Requester};
use fold_core::reviews::checks::CHECKS_FILE;
use fold_core::roles::{CLAUDE_NOT_FOUND, files_hint, restart_hint};
use fold_core::turn_errors::{MODEL_UNREACHABLE_HINT, model_unreachable};
use fold_core::turn_waits::{
    LIMIT_WAIT_HINT, LimitKind, NETWORK_WAIT_HINT, WaitReason, limit_wait_hint, login_wait_hint,
    shows_wait,
};
use fold_core::{
    AddressedAs, AgentName, CheckRunId, Choice, FoldError, GoalId, HumanName, KnowledgeId,
    MessageId, PermissionQuestionId, ProposalId, RequestId, ReviewBatchId, Sender, Target, TaskId,
    Timestamp, WorkerState, codes,
};
use fold_store::agents::{self, QuestionKind};
use fold_store::reviews;
use fold_store::tasks;
use fold_store::tasks::requests::{self, RequestFilter};
use fold_store::{Store, StoreError, messages};

use crate::live::{LiveActivity, LiveState};
use crate::services::reviews::{
    BlockedIntegration, BlockedReason, awaiting_human_review, awaiting_main_approval,
    next_main_approval_due,
};
use crate::services::tasks::PersonAction;
use crate::services::tasks::requester_facts;
use fold_store::tasks::claims::{self, ClaimForPerson, ClaimTarget};

/// What waits for a human.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum NeedsYouKind {
    /// An open ask from an agent to a human: a message the agent marked as asking, a question with choices, or a worker's `AskUserQuestion` call, with no human reply in its thread and no closure. A report to the humans is not an item. The board's `question` mark and the Messages count read the same asks.
    Question,
    /// A worker's tool call that auto mode would not decide.
    Permission,
    /// A proposal of a marked task that waits for a human approval, or an open proposal of a task of Main without the mark that no counted approval stands on: `reason` then says that the main agent approves it, or any human.
    HumanReview,
    /// A card draft that waits for its human requester, whom `human` names, or for a decision instead of its agent requester whose worker has ended: `agent` then names that requester and `reason` says that the main agent or a human decides.
    RequestDraft,
    /// A human task in Todo: every prerequisite is Done and a person does the work.
    HumanTask,
    /// A task on hold, which waits until a human takes the hold off.
    Hold,
    /// A human change from the project folder that conflicts with main. Main did not move; the main agent explains the conflict in its conversation and prepares the merge for the human's OK.
    HumanChange,
    /// The project folder's Git branch or `HEAD` shows a change fold did not make, so fold does not update the folder until the human brings the branch back; `reason` holds the command that does it.
    HeadMoved,
    /// Paths main changed hold changes of the human's that no revision records, so fold does not update the project folder until the human records them with `fld record` or takes them back; `paths` names them.
    FolderHeld,
    /// `fld unstash` wrote conflict markers into the files `paths` names and kept the stash entry, so fold does not update the project folder until the human fixes the files and records them with `fld record`.
    UnstashConflicted,
    /// The checks file on main is not valid, so fold holds the integrations of proposals until a revision of main fixes it; `title` states the file, the line and the problem, and `paths` names the file.
    ChecksFileInvalidOnMain,
    /// The newest setup preflight of main failed and no human let task workers start anyway, so fold refuses task worker starts: `title` names the revision and the exit code, `log` holds the end of the setup's log, `paths` names the checks file, `reason` what the human does and `actions` the run again and the override. A preflight that passes, a checks file without `[setup]` on main or the override ends the item.
    SetupPreflightFailed,
    /// The `[cleanup]` of a closed task workspace or review checkout, or of fold's check folder after a check run, failed or ran out of time, and no later run of it passed: `folder` names the workspace or `checks`, `code` is `workspace_cleanup_failed` or `workspace_cleanup_timed_out`, `title` names the folder and the exit code, `log` holds the end of the cleanup's log, `paths` names the checks file and `reason` what the human does. The workspace closed all the same. `fld gc` runs the same command again, and a pass ends the item.
    CleanupFailed,
    /// A worker failed because it cannot reach fold: its fold MCP server did not connect, or the fld binary it would start is gone. A new start fails the same way until the daemon runs the installed fld, so `reason` names `fld restart`, after which the daemon start resumes the worker once fld is there; the item ends when the worker runs again, through that resume or through `resume_worker`. The same kind holds a worker that could not start because the project's account is missing or its token cannot be read: `reason` names `fld account add` or another account, then a message that resumes the worker. It also holds the newest worker whose launch failed because fold could not write its files, such as on a full disk: `reason` names the fix on the host, the queue tries its start again by itself, and the item ends once another worker took the work on (see [`fold_store::agents::WorkerProcessRow::work_moved_on`]).
    WorkerUnreachable,
    /// A worker that a person moved to another runtime failed to start on it: `agent` names it, `runtime` the runtime it was moved to, `from_runtime` and `from_model` the ones it ran before, `title` the failure's code and `reason` what the human does. fold kept its claims, tasks and proposals and never moves it back by itself; the `SwitchBack` action does on the person's word. The item ends when the worker runs again.
    RuntimeMoveFailed,
    /// A worker failed several turns before any token reached the model. Without an `agent`, this groups the workers waiting for the same provider and account to answer.
    WorkerModelUnreachable,
    /// A worker failed because the daemon found no `claude` on the `PATH` it gives workers. The daemon reads that `PATH` from the user's login shell at its start, so `reason` names `fld restart`, after which the daemon start resumes the worker; the item ends when the worker runs again.
    ClaudeNotFound,
    /// fold turned a notice target off: its receiver answered 410 Gone, a send failed every try of its retry schedule, or [`fold_core::projects::notify::OFF_AFTER_FAILURES`] tries failed in a row. `title` holds the target's name, `target` its id and `reason` what the human does. A successful test send turns it on again and ends the item.
    NotifyTargetOff,
    /// Paths of the project folder changed during the tool calls of supervised workers, so fold does not offer them as the human's change: `agents` names the workers' agents, `agent` the first of them, `paths` the files and `reason` the choices, record, restore or ignore. The item ends when every path is settled.
    AgentChange,
    /// Shared reference files changed during a supervised worker's tool call.
    SharedChanged,
    /// A worker's stall that fold told its lead, or else the main agent, of and that lasted one more stall window, or that no agent can act on: `agent` names the worker, `task` its task, `activity` what fold saw and `reason` what the human does. It lives in memory, as the stall does, and ends when the worker works again.
    WorkerStalled,
    /// The workers on one provider and account that reached the usage limit `limit`. The newest message supplies the reset wording and instant, when known.
    UsageLimit,
    /// A claim went stale: its holder made no fold call for the lease, fold told the holder's lead, or else the main agent, and one more stall window passed without a renewal, or no agent can act on it. `agent` names the holder, `task` its task, `proposal` the proposal of a review claim, `action` and `reason` what the human does. The item ends when the holder renews the claim, which any of its fold calls does, or when the claim is released or taken over.
    StaleClaim,
    /// The automatic integration skips an approved open proposal because fold's own step failed its integration run: fold could not run the checks (`fold_failed`), or their setup failed the first time for the version in fold's check directory (`check_dir_setup`). `proposal`, `task`, `version` and `run` name it, `blocked` holds the reason, `title` the proposal title and `reason` the next steps. fold told the review lead and the main agent once for the run. The item ends when the proposal integrates, a newer version or a new integration run comes, main moves past a `fold_failed` run, or a clean of the check directory follows a `check_dir_setup` run.
    IntegrationBlocked,
    /// One provider refused an account's login. The item names the failed binding even after the project switches accounts.
    LoginRefused,
    /// The idle workers on one runtime, provider and account whose newest turn stopped at a spend limit or cost cap, and the stopped ones that a message waits for. No timed retry passes it, so fold runs no turn again and a message waits; `reason` says what the human does. The item ends when a turn of each worker ends another way, or a person continues it in its own session or restarts it in a new one.
    CostCap,
    /// An idle worker whose newest turn no longer fits the model's context window, or a stopped one that a message waits for. A retry in the same session fails the same way, so fold runs no turn again and a message waits; `reason` says to restart the worker in a new session. The item ends when a turn of the worker ends another way or a restart starts it in a new session.
    ContextExhausted,
    /// A project rule an agent proposed, which binds no agent until a person verifies it: `knowledge` names the entry and `title` its title. A person's decision on it, or its correction, ends the item.
    KnowledgeRule,
    /// A goal version that waits for a person's approval: the latest version of a goal that is not cancelled, submitted and not decided. `goal` and `version` name it, `title` is its outcome and `reason` names the active version an approval replaces. A person's approval or return, or a newer version, ends the item.
    GoalApproval,
    /// A goal a person paused: new starts of its work wait until a person resumes it. `goal` and `version` name the paused active version, `title` is its outcome and `reason` the pause's reason. A resume or a cancellation ends the item.
    GoalPaused,
    /// A cancelled goal whose tasks still have open proposals or unreleased implementation claims, which a person disposes of. `goal` and `version` name the cancelled version and `title` its outcome. The item ends when the last such proposal closes and the last claim is released.
    GoalCancelled,
}

/// What a human can do about an item from the item itself.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum NeedsYouAction {
    /// Pause every agent of the project.
    Pause,
    /// Make another of the host's accounts the project's, which runs the waiting turns again on it.
    SwitchAccount(fold_core::accounts::AccountName),
    /// Run the setup preflight of main again.
    RunSetupAgain,
    /// Let task workers start despite the failed setup preflight.
    LetStartsContinue,
    /// Set the role of a worker whose start failed on the runtime a person moved it to back to the runtime and model it ran before, then continue and restart the worker on them.
    SwitchBack,
}

/// The screen on which a human answers an item.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Screen {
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

impl NeedsYouKind {
    /// The kind's wire name, as the Needs you list and the notices name it.
    pub fn as_str(self) -> &'static str {
        match self {
            NeedsYouKind::Question => "question",
            NeedsYouKind::Permission => "permission",
            NeedsYouKind::HumanReview => "human_review",
            NeedsYouKind::RequestDraft => "request_draft",
            NeedsYouKind::HumanTask => "human_task",
            // A stored value (notify_needs_you.kind and its keys) and a wire value of the HTTP API, so it stays "blocker".
            NeedsYouKind::Hold => "blocker",
            NeedsYouKind::HumanChange => "human_change",
            NeedsYouKind::HeadMoved => "head_moved",
            NeedsYouKind::FolderHeld => "folder_held",
            NeedsYouKind::UnstashConflicted => "unstash_conflicted",
            NeedsYouKind::ChecksFileInvalidOnMain => "checks_file_invalid_on_main",
            NeedsYouKind::SetupPreflightFailed => "setup_preflight_failed",
            NeedsYouKind::CleanupFailed => "cleanup_failed",
            NeedsYouKind::WorkerUnreachable => "worker_unreachable",
            NeedsYouKind::RuntimeMoveFailed => "runtime_move_failed",
            NeedsYouKind::WorkerModelUnreachable => "worker_model_unreachable",
            NeedsYouKind::ClaudeNotFound => "claude_not_found",
            NeedsYouKind::NotifyTargetOff => "notify_target_off",
            NeedsYouKind::AgentChange => "agent_change",
            NeedsYouKind::SharedChanged => "shared_changed",
            NeedsYouKind::WorkerStalled => "worker_stalled",
            NeedsYouKind::UsageLimit => "usage_limit",
            NeedsYouKind::StaleClaim => "stale_claim",
            NeedsYouKind::LoginRefused => "login_refused",
            NeedsYouKind::KnowledgeRule => "knowledge_rule",
            NeedsYouKind::IntegrationBlocked => "integration_blocked",
            NeedsYouKind::CostCap => "cost_cap",
            NeedsYouKind::ContextExhausted => "context_exhausted",
            NeedsYouKind::GoalApproval => "goal_approval",
            NeedsYouKind::GoalPaused => "goal_paused",
            NeedsYouKind::GoalCancelled => "goal_cancelled",
        }
    }

    pub fn screen(self) -> Screen {
        match self {
            NeedsYouKind::Question => Screen::Messages,
            NeedsYouKind::Permission => Screen::Worker,
            NeedsYouKind::HumanReview | NeedsYouKind::IntegrationBlocked => Screen::Proposal,
            NeedsYouKind::RequestDraft => Screen::Request,
            NeedsYouKind::HumanTask
            | NeedsYouKind::Hold
            | NeedsYouKind::WorkerStalled
            | NeedsYouKind::StaleClaim => Screen::Task,
            NeedsYouKind::HumanChange
            | NeedsYouKind::HeadMoved
            | NeedsYouKind::FolderHeld
            | NeedsYouKind::UnstashConflicted
            | NeedsYouKind::ChecksFileInvalidOnMain
            | NeedsYouKind::SetupPreflightFailed
            | NeedsYouKind::CleanupFailed
            | NeedsYouKind::AgentChange
            | NeedsYouKind::SharedChanged => Screen::Repository,
            NeedsYouKind::WorkerUnreachable
            | NeedsYouKind::RuntimeMoveFailed
            | NeedsYouKind::WorkerModelUnreachable
            | NeedsYouKind::ClaudeNotFound
            | NeedsYouKind::UsageLimit
            | NeedsYouKind::LoginRefused
            | NeedsYouKind::CostCap
            | NeedsYouKind::ContextExhausted => Screen::Worker,
            NeedsYouKind::NotifyTargetOff => Screen::Settings,
            NeedsYouKind::KnowledgeRule => Screen::Knowledge,
            NeedsYouKind::GoalApproval | NeedsYouKind::GoalPaused | NeedsYouKind::GoalCancelled => {
                Screen::Goal
            }
        }
    }
}

/// How the main agent counts and orders an item: an open question first, a task's hold and a goal's pause apart from the rest, because each waits until a human takes it off and not for an answer.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub enum NeedsYouGroup {
    Question,
    Waiting,
    Held,
}

impl NeedsYouKind {
    pub fn group(self) -> NeedsYouGroup {
        match self {
            NeedsYouKind::Question => NeedsYouGroup::Question,
            NeedsYouKind::Hold | NeedsYouKind::GoalPaused => NeedsYouGroup::Held,
            NeedsYouKind::Permission
            | NeedsYouKind::HumanReview
            | NeedsYouKind::RequestDraft
            | NeedsYouKind::HumanTask
            | NeedsYouKind::HumanChange
            | NeedsYouKind::HeadMoved
            | NeedsYouKind::FolderHeld
            | NeedsYouKind::UnstashConflicted
            | NeedsYouKind::ChecksFileInvalidOnMain
            | NeedsYouKind::SetupPreflightFailed
            | NeedsYouKind::CleanupFailed
            | NeedsYouKind::WorkerUnreachable
            | NeedsYouKind::RuntimeMoveFailed
            | NeedsYouKind::WorkerModelUnreachable
            | NeedsYouKind::ClaudeNotFound
            | NeedsYouKind::NotifyTargetOff
            | NeedsYouKind::AgentChange
            | NeedsYouKind::SharedChanged
            | NeedsYouKind::WorkerStalled
            | NeedsYouKind::UsageLimit
            | NeedsYouKind::StaleClaim
            | NeedsYouKind::LoginRefused
            | NeedsYouKind::CostCap
            | NeedsYouKind::ContextExhausted
            | NeedsYouKind::IntegrationBlocked
            | NeedsYouKind::KnowledgeRule
            | NeedsYouKind::GoalApproval
            | NeedsYouKind::GoalCancelled => NeedsYouGroup::Waiting,
        }
    }
}

/// The main agent's list of `items`: one row for each thing a human does, open questions first, then the other items, then the holds, each group oldest first. A held human task shows only as its hold, and a stalled worker whose claim went stale only as the stale claim, because the human does one thing for both.
pub fn for_the_main_agent(items: &[NeedsYouItem]) -> Vec<NeedsYouItem> {
    let held: BTreeSet<TaskId> = items
        .iter()
        .filter(|item| item.kind == NeedsYouKind::Hold)
        .filter_map(|item| item.task)
        .collect();
    let stale: BTreeSet<AgentName> = items
        .iter()
        .filter(|item| item.kind == NeedsYouKind::StaleClaim)
        .filter_map(|item| item.agent.clone())
        .collect();
    let mut seen = BTreeSet::new();
    let mut kept: Vec<NeedsYouItem> = items
        .iter()
        .filter(|item| match item.kind {
            NeedsYouKind::HumanTask => item.task.is_none_or(|task| !held.contains(&task)),
            NeedsYouKind::WorkerStalled => item
                .agent
                .as_ref()
                .is_none_or(|agent| !stale.contains(agent)),
            _ => true,
        })
        .filter(|item| seen.insert(row_key(item)))
        .cloned()
        .collect();
    kept.sort_by_key(|item| (item.kind.group(), item.since));
    kept
}

/// Folds each plain `Question` ([`NeedsYouItem::reply_ends`]) into the oldest open plain ask of the same agent in the same thread to the same people, naming it in that item's `later_asks`: a human's message in the thread that answers no ask ends them all, so a repeated ask, such as a reminder, waits as the first one and gets no notice of its own. An answer to the first ask, or its closure, ends only it, and the next ask then shows as the item. An ask with choices takes its own answer through them, and a question set or a worker's `AskUserQuestion` waits for its own answer, so each stays its own item. The oldest ask stays the item, so the age shows how long the people have waited. Every other item stays as it is, in its place.
pub fn without_repeated_asks(items: Vec<NeedsYouItem>) -> Vec<NeedsYouItem> {
    let mut kept: Vec<NeedsYouItem> = Vec::with_capacity(items.len());
    let mut first: HashMap<(MessageId, AgentName, Vec<HumanName>), usize> = HashMap::new();
    for item in items {
        let key = match (&item.kind, item.message, &item.agent) {
            (NeedsYouKind::Question, Some((_, thread)), Some(agent)) if item.reply_ends => {
                Some((thread, agent.clone(), item.humans.clone()))
            }
            _ => None,
        };
        let Some(key) = key else {
            kept.push(item);
            continue;
        };
        match first.get(&key) {
            Some(&index) => {
                let earlier = &mut kept[index];
                if (item.since, item.message) < (earlier.since, earlier.message) {
                    let mut later = std::mem::take(&mut earlier.later_asks);
                    later.extend(earlier.message.map(|(message, _)| message));
                    *earlier = item;
                    later.sort();
                    earlier.later_asks = later;
                } else {
                    earlier
                        .later_asks
                        .extend(item.message.map(|(message, _)| message));
                    earlier.later_asks.sort();
                }
            }
            None => {
                first.insert(key, kept.len());
                kept.push(item);
            }
        }
    }
    kept
}

/// The items one person is responsible for: named people by name, then the items any human may answer.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PersonGroup {
    /// `None` for the items any human may answer.
    pub human: Option<HumanName>,
    pub items: usize,
    /// Of `items`, those that started to wait within [`NEW_WITHIN_MS`] of the read.
    pub new: usize,
    /// When the oldest item started to wait.
    pub oldest: Timestamp,
}

/// How long an item counts as new work, against an old unanswered one.
pub const NEW_WITHIN_MS: i64 = 24 * 60 * 60 * 1000;

/// Groups `items` by the person responsible: the human an item waits for, each human a `Question` names, or anyone. An item that names two humans counts for each of them.
pub fn by_person(items: &[NeedsYouItem], now: Timestamp) -> Vec<PersonGroup> {
    let mut groups: BTreeMap<Option<HumanName>, PersonGroup> = BTreeMap::new();
    for item in items {
        let people: Vec<Option<HumanName>> = match (&item.human, item.humans.is_empty()) {
            (Some(human), _) => vec![Some(human.clone())],
            (None, false) => item.humans.iter().cloned().map(Some).collect(),
            (None, true) => vec![None],
        };
        let new = now.as_millis() - item.since.as_millis() < NEW_WITHIN_MS;
        for human in people {
            let group = groups.entry(human.clone()).or_insert(PersonGroup {
                human,
                items: 0,
                new: 0,
                oldest: item.since,
            });
            group.items += 1;
            group.new += usize::from(new);
            group.oldest = group.oldest.min(item.since);
        }
    }
    let (anyone, mut named): (Vec<PersonGroup>, Vec<PersonGroup>) = groups
        .into_values()
        .partition(|group| group.human.is_none());
    named.extend(anyone);
    named
}

/// What makes two items one row: the same kind about the same ids.
fn row_key(item: &NeedsYouItem) -> Vec<Option<String>> {
    vec![
        Some(item.kind.as_str().to_owned()),
        item.message.map(|(message, _)| message.to_string()),
        item.question.map(|question| question.to_string()),
        item.task.map(|task| task.to_string()),
        item.proposal.map(|proposal| proposal.to_string()),
        item.request.map(|request| request.to_string()),
        item.agent.as_ref().map(|agent| agent.as_str().to_owned()),
        item.about.clone(),
        item.target.map(|target| target.to_string()),
        item.limit.map(|limit| limit.as_str().to_owned()),
        item.knowledge.map(|entry| entry.to_string()),
        item.goal.map(|goal| goal.to_string()),
        item.version.map(|version| version.to_string()),
    ]
}

/// The most characters of a permission question's call that its Needs you line and its lead's message show.
const PERMISSION_COMMAND_LEN: usize = 200;

/// What a permission question asks to run, on one line: the `command` of a Bash call, else the call's compact input. Each line break shows as `↵`, and a long text is shortened.
pub(crate) fn permission_command(tool: &str, input: &serde_json::Value) -> String {
    let text = match input.get("command").and_then(serde_json::Value::as_str) {
        Some(command) if tool == "Bash" => command.to_owned(),
        _ => input.to_string(),
    };
    let line = text
        .lines()
        .map(str::trim)
        .filter(|line| !line.is_empty())
        .collect::<Vec<_>>()
        .join(" ↵ ");
    fold_core::text::shorten(&line, PERMISSION_COMMAND_LEN)
}

/// The reason of a `HumanReview` item of a task of Main without the human review mark.
pub const MAIN_APPROVAL_REASON: &str =
    "no human review mark: the main agent approves it, or any human approves it";

/// The reason of a `RequestDraft` item whose agent requester has ended.
pub const ENDED_REQUESTER_NEXT: &str = "its requester has stopped: the main agent or a human approves the draft, asks for changes or closes the request";

/// What a human does about an `IntegrationBlocked` item whose run fold could not complete.
pub const INTEGRATION_FOLD_FAILED_NEXT: &str = "fold could not run the integration checks: read the run's log, fix the fault, then integrate the proposal again";

/// What a human does about an `IntegrationBlocked` item of a review batch whose own run fold could not complete.
pub const INTEGRATION_BATCH_FOLD_FAILED_NEXT: &str = "fold could not run the integration checks of the review batch: read the run's log, fix the fault, then integrate the batch again";

/// What a human does about a failed cleanup: the reason of its Needs you item.
pub const CLEANUP_FAILED_NEXT: &str = "stop what the cleanup should have stopped, such as containers or servers of the folder, or fix what the [cleanup] of fold-checks.toml needs; then run `fld gc`, which runs the same cleanup again and ends the item when it passes";

/// What a human does about an `IntegrationBlocked` item whose setup failed in fold's check folder.
pub const INTEGRATION_SETUP_NEXT: &str = "the setup of the integration checks failed in fold's check folder: read the run's log, then clean the check folder, and fold integrates the same version once more";

/// What a human does about a `SharedChanged` item.
pub const SHARED_CHANGED_NEXT: &str =
    "check the shared files in the project folder, then run `fld share --dismiss`";

/// One item that waits for a human, with the public ids its screen opens.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct NeedsYouItem {
    pub kind: NeedsYouKind,
    /// When the item started to wait.
    pub since: Timestamp,
    /// The question message and its thread.
    pub message: Option<(MessageId, MessageId)>,
    pub question: Option<PermissionQuestionId>,
    /// The agent that asks: the question's sender, the worker of a permission question, or the worker that cannot reach fold.
    pub agent: Option<AgentName>,
    pub tool: Option<String>,
    pub task: Option<TaskId>,
    pub proposal: Option<ProposalId>,
    pub request: Option<RequestId>,
    /// The human a human review or a request draft waits for, or whose change a `HumanChange` is; `None` when any human may answer.
    pub human: Option<HumanName>,
    /// The humans a `Question` names, in name order, when none of its recipients came from `humans`; empty when any human may answer. The Messages count of each of them, and of no one else, counts the ask.
    pub humans: Vec<HumanName>,
    pub choices: Vec<Choice>,
    /// The short header of a `Question`.
    pub header: Option<String>,
    /// How many questions a `Question` asks as one set; 0 for every other kind.
    pub questions: usize,
    /// The first line of a `Question`'s body, for the main agent's list; `None` for every other kind.
    pub first_line: Option<String>,
    /// The call of a `Permission` (the Bash command, else the tool's input), on one line and shortened; the proposal title of a `HumanReview`; the request title of a `RequestDraft`, which the claim gave it before any draft; the task title of a `HumanTask` or a `Hold`; the entry title of a `KnowledgeRule`; the goal version's outcome of a `GoalApproval`, a `GoalPaused` or a `GoalCancelled`; Claude Code's error of a `WorkerModelUnreachable`; what fold saw of a `WorkerStalled` at the read, in the words of the board's chip.
    pub title: Option<String>,
    /// The reason of a `Hold`; the command that brings the branch back for `HeadMoved`, records the folder's changes for `FolderHeld`, ends the conflict for `UnstashConflicted`, or lets a `WorkerUnreachable` worker reach fold again; what to check for a `WorkerModelUnreachable`; who approves a `HumanReview` of a task of Main without the mark; the active version a `GoalApproval` replaces; the person's reason of a `GoalPaused`.
    pub reason: Option<String>,
    /// The human's Git commit of a `HumanChange`.
    pub commit: Option<String>,
    /// The paths of a `HumanChange` that conflict with main, those of a `FolderHeld` that keep the folder where it is, or those of an `UnstashConflicted` that hold the conflict, in path order.
    pub paths: Vec<String>,
    /// What a project folder item is about, the same for as long as it is the same item and across a daemon restart: the tree of a `HumanChange` or of an `UnstashConflicted` stash entry, the time main's checks file started to hold integrations for a `ChecksFileInvalidOnMain`, the end of the failed preflight of a `SetupPreflightFailed`, or a digest of the hint of a `HeadMoved`, which names the commit fold left or the branch to go back to. `None` for every other kind: the project folder waits as one `FolderHeld` item whatever paths hold it.
    pub about: Option<String>,
    /// The notice target of a `NotifyTargetOff`.
    pub target: Option<fold_core::NotifyTargetId>,
    /// The agents of an `AgentChange`, in name order.
    pub agents: Vec<AgentName>,
    /// What fold saw of the worker of a `WorkerStalled`.
    pub activity: Option<LiveActivity>,
    /// The limit of a `UsageLimit`.
    pub limit: Option<LimitKind>,
    /// Claude Code's wording of the reset of a `UsageLimit`, such as `1:50am (Asia/Tokyo)`.
    pub reset: Option<String>,
    /// The reset instant of a `UsageLimit`, when the runtime's message gives one or a delay.
    pub resets_at: Option<Timestamp>,
    /// When fold read the message of a `UsageLimit` that `reset` and `resets_at` come from: the newest of its turns.
    pub reset_seen_at: Option<Timestamp>,
    /// What the human can do from the item.
    pub actions: Vec<NeedsYouAction>,
    /// What the human does about the worker of a `WorkerStalled` or a `StaleClaim`.
    pub action: Option<PersonAction>,
    /// The runtime and account of the failed turn, not a later project selection.
    pub runtime: Option<Runtime>,
    /// The provider of the failed turn's model, whose account a switch selects.
    pub provider: Option<String>,
    pub account: Option<AccountName>,
    /// The current selection for a same-provider switch, separate from the failure.
    pub selected_account: Option<AccountName>,
    /// The runtime and model a `RuntimeMoveFailed` worker ran before the move, which its `SwitchBack` sets the role back to.
    pub from_runtime: Option<Runtime>,
    pub from_model: Option<String>,
    /// The end of the setup's log of a `SetupPreflightFailed`, or of the cleanup's log of a `CleanupFailed`.
    pub log: Option<String>,
    /// The folder of a `CleanupFailed`: a workspace id, or `checks` for fold's check folder.
    pub folder: Option<String>,
    /// The stable code of a `CleanupFailed`: `workspace_cleanup_failed` or `workspace_cleanup_timed_out`; of a `LoginRefused` that fold holds because the host disabled or drains the login: `account_disabled` or `account_draining`.
    pub code: Option<&'static str>,
    /// The proposal version of an `IntegrationBlocked`; the goal version of a `GoalApproval`, a `GoalPaused` or a `GoalCancelled`.
    pub version: Option<u32>,
    /// The review batch of an `IntegrationBlocked` whose own run holds all its members; `proposal` is then the member the run is stored on.
    pub batch: Option<ReviewBatchId>,
    /// The integration run of an `IntegrationBlocked`.
    pub run: Option<CheckRunId>,
    /// The proposed rule of a `KnowledgeRule`.
    pub knowledge: Option<KnowledgeId>,
    /// The goal of a `GoalApproval`, a `GoalPaused` or a `GoalCancelled`.
    pub goal: Option<GoalId>,
    /// Why fold's own step holds an `IntegrationBlocked`.
    pub blocked: Option<BlockedReason>,
    /// The current version of the proposal of a `HumanReview` changes `fold-checks.toml` against its base.
    pub changes_checks_file: bool,
    /// The later open plain asks of a plain `Question`'s agent in the same thread to the same people, which the same reply ends, in number order: the item stands for them, so a repeated ask is no new Needs you item, notice or footer count. The board's question mark and the Messages count still read each ask.
    pub later_asks: Vec<MessageId>,
    /// A `Question` that any human's message in its thread ends: it has no choices, no question set and is no worker's `AskUserQuestion`. Only such asks fold into one item.
    pub reply_ends: bool,
}

impl NeedsYouItem {
    /// The `HeadMoved` item of a branch that moved at `since`, with the command that brings it back.
    pub fn head_moved(since: Timestamp, hint: String) -> Self {
        let mut item = Self::new(NeedsYouKind::HeadMoved, since);
        item.about = Some(blake3::hash(hint.as_bytes()).to_hex()[..16].to_owned());
        item.reason = Some(hint);
        item
    }

    /// The `FolderHeld` item of a project folder that waits since `since` on the human's changes to `paths`.
    pub fn folder_held(since: Timestamp, paths: Vec<String>) -> Self {
        let mut item = Self::new(NeedsYouKind::FolderHeld, since);
        item.reason = Some(fold_core::folder::FOLDER_HELD_NEXT.to_owned());
        item.paths = paths;
        item
    }

    pub(crate) fn new(kind: NeedsYouKind, since: Timestamp) -> Self {
        Self {
            kind,
            since,
            message: None,
            question: None,
            agent: None,
            tool: None,
            task: None,
            proposal: None,
            request: None,
            human: None,
            humans: Vec::new(),
            choices: Vec::new(),
            header: None,
            questions: 0,
            first_line: None,
            title: None,
            reason: None,
            commit: None,
            paths: Vec::new(),
            about: None,
            target: None,
            agents: Vec::new(),
            activity: None,
            limit: None,
            reset: None,
            resets_at: None,
            reset_seen_at: None,
            actions: Vec::new(),
            action: None,
            runtime: None,
            provider: None,
            account: None,
            selected_account: None,
            from_runtime: None,
            from_model: None,
            log: None,
            folder: None,
            code: None,
            version: None,
            batch: None,
            run: None,
            knowledge: None,
            goal: None,
            blocked: None,
            changes_checks_file: false,
            later_asks: Vec::new(),
            reply_ends: false,
        }
    }

    /// The `IntegrationBlocked` item of `blocked`, keyed by its run, with the next steps for its reason.
    pub fn integration_blocked(blocked: BlockedIntegration) -> Self {
        let run = blocked.blocked;
        let mut item = Self::new(NeedsYouKind::IntegrationBlocked, run.since);
        item.about = Some(run.run.to_string());
        item.task = Some(blocked.task);
        item.proposal = Some(blocked.proposal);
        item.version = Some(blocked.version);
        item.batch = blocked.batch;
        item.run = Some(run.run);
        item.blocked = Some(run.reason);
        item.title = Some(blocked.title);
        item.reason = Some(
            match (run.reason, blocked.batch) {
                (BlockedReason::FoldFailed, Some(_)) => INTEGRATION_BATCH_FOLD_FAILED_NEXT,
                (BlockedReason::FoldFailed, None) => INTEGRATION_FOLD_FAILED_NEXT,
                (BlockedReason::CheckDirSetup, _) => INTEGRATION_SETUP_NEXT,
            }
            .to_owned(),
        );
        item
    }

    /// The `CleanupFailed` item of the open failed cleanup `failed`, keyed by its folder and the time it failed.
    pub fn cleanup_failed(failed: fold_store::workspaces::FailedCleanup) -> Self {
        let mut item = Self::new(NeedsYouKind::CleanupFailed, failed.failed_at);
        item.about = Some(format!(
            "{}:{}",
            failed.folder,
            failed.failed_at.as_millis()
        ));
        let exit = failed
            .exit_code
            .map_or_else(String::new, |code| format!(" (exit {code})"));
        let (code, ended) = if failed.outcome == fold_core::reviews::checks::Outcome::TimedOut {
            (codes::WORKSPACE_CLEANUP_TIMED_OUT, "ran out of time")
        } else {
            (codes::WORKSPACE_CLEANUP_FAILED, "failed")
        };
        item.title = Some(format!(
            "The [cleanup] of {CHECKS_FILE} {ended} in {}{exit}",
            failed.folder
        ));
        item.reason = Some(CLEANUP_FAILED_NEXT.to_owned());
        item.paths = vec![CHECKS_FILE.to_owned()];
        item.log = Some(failed.log);
        item.folder = Some(failed.folder);
        item.code = Some(code);
        item
    }

    /// The `SetupPreflightFailed` item of the failed preflight `row`.
    pub fn setup_preflight_failed(row: fold_store::reviews::preflight::PreflightRow) -> Self {
        let mut item = Self::new(NeedsYouKind::SetupPreflightFailed, row.finished_at);
        item.about = Some(row.finished_at.as_millis().to_string());
        let exit = row
            .exit_code
            .map_or_else(String::new, |code| format!(" (exit {code})"));
        item.title = Some(format!(
            "The [setup] of {CHECKS_FILE} failed on main {}{exit}",
            row.revision
        ));
        item.reason = Some(crate::services::reviews::checks::SETUP_PREFLIGHT_NEXT.to_owned());
        item.paths = vec![CHECKS_FILE.to_owned()];
        item.actions = vec![
            NeedsYouAction::RunSetupAgain,
            NeedsYouAction::LetStartsContinue,
        ];
        item.log = Some(row.log);
        item
    }

    /// The `WorkerStalled` item of the worker `agent` on `task`, whose stall `activity` shows, titled with what fold saw at `now` and with the command that starts it again in a new session.
    pub fn worker_stalled(
        agent: AgentName,
        task: Option<TaskId>,
        activity: LiveActivity,
        now: Timestamp,
    ) -> Self {
        let mut item = Self::new(NeedsYouKind::WorkerStalled, activity.since);
        item.title = activity.text(agent.as_str(), now);
        item.reason = Some(if activity.supervised {
            format!("restart it in a new session: `fld worker restart {agent}`")
        } else {
            "fold does not run its session; check the session where it runs".to_owned()
        });
        item.action = Some(if activity.supervised {
            PersonAction::RestartWorker
        } else {
            PersonAction::MessageWorker
        });
        item.agent = Some(agent);
        item.task = task;
        item.activity = Some(activity);
        item
    }

    /// The `StaleClaim` item of `claim`, held by `agent`, with what the human does: `running` is whether fold runs the holder's process now, `None` when fold does not run it.
    pub fn stale_claim(claim: &ClaimForPerson, running: Option<bool>) -> Self {
        let agent = claim.worker.agent();
        let mut item = Self::new(NeedsYouKind::StaleClaim, claim.since);
        match claim.target {
            ClaimTarget::Task(task) => item.task = Some(task),
            ClaimTarget::Review { proposal, task } => {
                item.task = Some(task);
                item.proposal = Some(proposal);
            }
        }
        let (action, reason) = match running {
            Some(true) => (
                PersonAction::RestartWorker,
                format!(
                    "it runs but makes no fold call; restart it in a new session: `fld worker restart {agent}`"
                ),
            ),
            Some(false) => (
                PersonAction::MessageWorker,
                format!(
                    "its process ended; message @{agent} to resume it in its session, or restart it in a new session: `fld worker restart {agent}`"
                ),
            ),
            None => (
                PersonAction::MessageWorker,
                format!(
                    "fold does not run its session; message @{agent}, or check the session where it runs"
                ),
            ),
        };
        item.action = Some(action);
        item.reason = Some(reason);
        item.agent = Some(agent);
        item
    }

    /// The item of a notice target fold turned off at `since`, with what the human does about it.
    pub fn notify_target_off(
        since: Timestamp,
        target: fold_core::NotifyTargetId,
        name: &str,
        reason: &str,
    ) -> Self {
        let mut item = Self::new(NeedsYouKind::NotifyTargetOff, since);
        item.target = Some(target);
        item.title = Some(name.to_owned());
        item.reason = Some(reason.to_owned());
        item
    }
}

/// The humans an ask waits for: its human recipients by name, in name order, or none when a recipient came from `humans`, which any human answers.
fn asked_humans(recipients: &[messages::RecipientRow]) -> Vec<HumanName> {
    if recipients
        .iter()
        .any(|recipient| recipient.addressed_as == AddressedAs::Humans)
    {
        return Vec::new();
    }
    recipients
        .iter()
        .filter_map(|recipient| match &recipient.target {
            Target::Human(name) => Some(name.clone()),
            Target::Worker(_) => None,
        })
        .collect::<BTreeSet<_>>()
        .into_iter()
        .collect()
}

/// The second line of a `ChecksFileInvalidOnMain` item: the file, then the problem as the parse states it, such as `fold-checks.toml line 12: unknown field`.
fn held_title(problem: &str) -> String {
    match problem
        .strip_prefix(CHECKS_FILE)
        .and_then(|rest| rest.strip_prefix(": "))
    {
        Some(rest) => format!("{CHECKS_FILE} {rest}"),
        None => problem.to_owned(),
    }
}

/// `items` with the items of the project folder's Git attention, oldest first: the branch that moved, from `moved`, and the folder that waits on the human's changes, from `held`. While a conflicted human change or a conflicted unstash waits, its item alone stands for the folder: it names the conflicting files, and its end lets the folder go on, so the waiting folder shows again only when it still waits after that.
pub fn with_folder_attention(
    mut items: Vec<NeedsYouItem>,
    moved: Option<(Timestamp, String)>,
    held: Option<(Timestamp, Vec<String>)>,
) -> Vec<NeedsYouItem> {
    if let Some((since, hint)) = moved {
        items.push(NeedsYouItem::head_moved(since, hint));
    }
    let conflicted = items.iter().any(|item| {
        matches!(
            item.kind,
            NeedsYouKind::HumanChange | NeedsYouKind::UnstashConflicted
        )
    });
    // A worker's change has its own item, so the waiting folder names only the human's paths.
    let from_agents: BTreeSet<String> = items
        .iter()
        .filter(|item| item.kind == NeedsYouKind::AgentChange)
        .flat_map(|item| item.paths.iter().cloned())
        .collect();
    let held = held.map(|(since, paths)| {
        let paths: Vec<String> = paths
            .into_iter()
            .filter(|path| !from_agents.contains(path))
            .collect();
        (since, paths)
    });
    if let Some((since, paths)) = held.filter(|(_, paths)| !conflicted && !paths.is_empty()) {
        items.push(NeedsYouItem::folder_held(since, paths));
    }
    items.sort_by_key(|item| item.since);
    items
}

/// The earliest time after `after` at which an item appears only because time passed, as the stored state stands now: today the end of the grace of a proposal of Main ([`next_main_approval_due`]). Each time-gated kind adds its own time here, so the notifier and the live `needs_you.changed` signal follow it with no path of their own. `None` when no such item comes.
pub async fn next_timed_item(
    store: &Store,
    after: Timestamp,
) -> Result<Option<Timestamp>, StoreError> {
    next_main_approval_due(store, after).await
}

/// Every item that waits for a human at `now`, oldest first. The daemon decides each item, so no client derives one.
pub async fn needs_you(store: &Store, now: Timestamp) -> Result<Vec<NeedsYouItem>, StoreError> {
    let mut items = Vec::new();
    let mut conn = store.read().acquire().await?;
    for row in messages::awaiting_human(&mut conn).await? {
        let mut item = NeedsYouItem::new(NeedsYouKind::Question, row.created_at);
        item.message = Some((row.id, row.thread));
        item.agent = match &row.sender {
            Sender::Worker(worker) => Some(worker.agent()),
            Sender::Human(_) | Sender::Fold => None,
        };
        item.task = row.task;
        item.proposal = row.proposal;
        item.request = row.request;
        item.humans = asked_humans(&row.recipients);
        item.questions = crate::services::messages::row_questions(&row).len();
        item.first_line = Some(fold_core::messages::first_line(&row.body));
        item.reply_ends =
            row.questions.is_empty() && row.choices.is_empty() && !row.worker_question;
        item.choices = row.choices;
        item.header = row.header;
        items.push(item);
    }
    let mut items = without_repeated_asks(items);
    // A stopped row gives no item of its own; only a stale claim's holder needs its process, ended or not.
    let processes = agents::list_unstopped_worker_processes(&mut conn).await?;
    // A worker whose turn stopped and whose process ended since is no item by itself; a message that waits for it is, because only a person's restart delivers that message.
    let owed: Vec<AgentName> = messages::owed_to_stopped(&mut *conn, None)
        .await?
        .into_iter()
        .map(|owed| owed.agent)
        .collect::<std::collections::BTreeSet<_>>()
        .into_iter()
        .collect();
    let mut stopped = if owed.is_empty() {
        Vec::new()
    } else {
        agents::list_worker_processes_of_agents(&mut conn, &owed).await?
    };
    stopped.retain(|row| !row.state.is_running() && row.stop.is_some());
    if !stopped.is_empty()
        || processes.iter().any(|row| {
            (row.wait.is_some() && shows_wait(row.state))
                || (row.stop.is_some() && row.state == WorkerState::Idle)
        })
    {
        let mut stops: Vec<agents::WorkerProcessRow> = processes
            .iter()
            .filter(|row| row.state == WorkerState::Idle && row.stop.is_some())
            .cloned()
            .collect();
        stops.extend(stopped);
        let routes = agents::routes::waiting_for_workers(&mut *conn, &processes).await?;
        let stop_routes = agents::routes::waiting_for_workers(&mut *conn, &stops).await?;
        items.extend(wait_items(&processes, &routes));
        items.extend(stop_items(&stops, &stop_routes));
    }
    let stale = claims::claims_for_person(&mut *conn).await?;
    let holders: Vec<AgentName> = stale
        .iter()
        .map(|claim| claim.worker.agent())
        .collect::<std::collections::BTreeSet<_>>()
        .into_iter()
        .collect();
    let running: std::collections::HashMap<AgentName, bool> =
        agents::list_worker_processes_of_agents(&mut conn, &holders)
            .await?
            .iter()
            .chain(&processes)
            .map(|row| (row.agent.clone(), row.state.is_running()))
            .collect();
    for claim in stale {
        let holder = claim.worker.agent();
        items.push(NeedsYouItem::stale_claim(
            &claim,
            running.get(&holder).copied(),
        ));
    }
    let moved: HashMap<i64, agents::moves::RuntimeMove> =
        agents::moves::all(&mut *conn).await?.into_iter().collect();
    let mut files_item: Option<NeedsYouItem> = None;
    for row in processes {
        if let Some(item) = moved
            .get(&row.id)
            .and_then(|found| runtime_move_failed(&row, found))
        {
            // The failure's own item, such as a missing omp login, still names its fix.
            items.push(item);
        }
        if model_unreachable(row.failed_turns, row.state) {
            let mut item = NeedsYouItem::new(
                NeedsYouKind::WorkerModelUnreachable,
                row.last_error_at.unwrap_or(row.started_at),
            );
            item.agent = Some(row.agent.clone());
            item.title = row.last_error.clone();
            item.runtime = Some(row.planned_runtime);
            item.provider = row
                .planned_runtime
                .provider_of(row.planned_model.as_deref())
                .map(str::to_owned);
            item.reason = Some(match row.planned_runtime {
                Runtime::Claude => MODEL_UNREACHABLE_HINT.to_owned(),
                Runtime::Omp => {
                    "check omp's login and usage limit for the provider of this worker's model"
                        .to_owned()
                }
            });
            items.push(item);
        }
        // A failed worker whose work went on without it needs nobody.
        let reason = row
            .failed_reason
            .as_deref()
            .filter(|_| row.state == WorkerState::Failed && !row.work_moved_on);
        // Launches that failed on the worker files share one cause on the host, so only the newest is an item.
        if let (Some(hint), Some(since)) = (reason.and_then(files_hint), row.stopped_at) {
            if files_item
                .as_ref()
                .is_none_or(|item: &NeedsYouItem| item.since <= since)
            {
                let mut item = NeedsYouItem::new(NeedsYouKind::WorkerUnreachable, since);
                item.agent = Some(row.agent.clone());
                item.reason = Some(hint.to_owned());
                files_item = Some(item);
            }
            continue;
        }
        // The account hint of Claude Code names its own commands; an omp reviewer's login is omp's.
        let omp_login = row
            .planned_runtime
            .provider_of(row.planned_model.as_deref())
            .filter(|_| {
                row.planned_runtime == Runtime::Omp
                    && matches!(reason, Some(codes::ACCOUNT_NOT_FOUND | codes::ACCOUNTS_IO))
            })
            .map(|provider| {
                format!(
                    "omp holds no usable login of {provider} for the selected account: sign omp in with `omp login {provider}` for its own login, or select another login for {provider} in Settings → Accounts, then message the worker to resume it"
                )
            });
        let hint = omp_login.or_else(|| reason.and_then(restart_hint).map(str::to_owned));
        let (Some(since), Some(hint)) = (row.stopped_at, hint) else {
            continue;
        };
        let kind = if row.failed_reason.as_deref() == Some(CLAUDE_NOT_FOUND) {
            NeedsYouKind::ClaudeNotFound
        } else {
            NeedsYouKind::WorkerUnreachable
        };
        let mut item = NeedsYouItem::new(kind, since);
        item.agent = Some(row.agent);
        item.reason = Some(hint);
        items.push(item);
    }
    items.extend(files_item);
    for question in agents::open_questions(&mut *conn).await? {
        if question.kind != QuestionKind::Tool {
            continue;
        }
        let mut item = NeedsYouItem::new(NeedsYouKind::Permission, question.created_at);
        item.question = question.number;
        item.title = Some(permission_command(&question.tool, &question.input));
        item.agent = Some(question.agent);
        item.tool = Some(question.tool);
        items.push(item);
    }
    let drafts = requests::list(
        &mut conn,
        &RequestFilter {
            state: Some(RequestState::DraftReady),
            ..RequestFilter::default()
        },
    )
    .await?;
    if let Some(change) = fold_store::workspaces::conflicted_human_change(&mut conn).await? {
        let mut item = NeedsYouItem::new(NeedsYouKind::HumanChange, change.created_at);
        item.about = Some(change.tree.to_string());
        item.human = HumanName::parse(&change.human).ok();
        item.commit = change.commit;
        item.paths = change
            .conflicts
            .iter()
            .map(|row| String::from_utf8_lossy(&row.path).into_owned())
            .collect();
        items.push(item);
    }
    let stack = fold_store::workspaces::stash_stack(&mut conn).await?;
    if let Some(entry) = stack.first()
        && let Some(since) = entry.conflicted_at
    {
        let mut item = NeedsYouItem::new(NeedsYouKind::UnstashConflicted, since);
        item.about = Some(entry.tree.to_string());
        item.reason = Some(fold_core::folder::UNSTASH_CONFLICTED_NEXT.to_owned());
        item.paths = entry
            .conflicts
            .iter()
            .map(|row| String::from_utf8_lossy(&row.path).into_owned())
            .collect();
        items.push(item);
    }
    for change in fold_store::workspaces::open_shared_changes(&mut *conn).await? {
        let mut item = NeedsYouItem::new(NeedsYouKind::SharedChanged, change.created_at);
        item.about = Some(change.id.to_string());
        item.agent = Some(change.agent);
        item.paths = change.paths;
        item.reason = Some(SHARED_CHANGED_NEXT.to_owned());
        items.push(item);
    }
    let changes = fold_store::workspaces::open_agent_changes(&mut *conn).await?;
    if let Some(since) = changes.iter().map(|row| row.seen_at).min() {
        let mut item = NeedsYouItem::new(NeedsYouKind::AgentChange, since);
        item.about = Some(since.as_millis().to_string());
        item.agents = changes
            .iter()
            .map(|row| row.agent.clone())
            .collect::<BTreeSet<_>>()
            .into_iter()
            .collect();
        item.agent = item.agents.first().cloned();
        item.paths = changes
            .iter()
            .map(|row| String::from_utf8_lossy(&row.path).into_owned())
            .collect::<BTreeSet<_>>()
            .into_iter()
            .collect();
        item.reason = Some(fold_core::agent_changes::AGENT_CHANGE_NEXT.to_owned());
        items.push(item);
    }
    if let Some((since, problem)) = reviews::checks::held_by_main(&mut *conn).await? {
        let mut item = NeedsYouItem::new(NeedsYouKind::ChecksFileInvalidOnMain, since);
        item.about = Some(since.as_millis().to_string());
        item.title = Some(held_title(&problem));
        item.paths = vec![CHECKS_FILE.to_owned()];
        items.push(item);
    }
    if let Some(row) = reviews::preflight::latest_preflight(&mut *conn).await?
        && row.refuses_starts()
    {
        items.push(NeedsYouItem::setup_preflight_failed(row));
    }
    for failed in fold_store::workspaces::open_failed_cleanups(&mut *conn).await? {
        items.push(NeedsYouItem::cleanup_failed(failed));
    }
    let human_tasks = tasks::ready_human_tasks(&mut *conn).await?;
    let held = tasks::held_tasks(&mut *conn).await?;
    for (kind, waiting) in human_tasks
        .into_iter()
        .map(|task| (NeedsYouKind::HumanTask, task))
        .chain(held.into_iter().map(|task| (NeedsYouKind::Hold, task)))
    {
        let mut item = NeedsYouItem::new(kind, waiting.since);
        item.task = Some(waiting.id);
        item.title = Some(waiting.title.as_str().to_owned());
        item.reason = waiting.reason.map(|reason| reason.as_str().to_owned());
        items.push(item);
    }
    for rule in tasks::knowledge::waiting_rules(&mut conn).await? {
        let mut item = NeedsYouItem::new(NeedsYouKind::KnowledgeRule, rule.recorded_at);
        item.knowledge = Some(rule.number);
        item.title = Some(rule.title);
        items.push(item);
    }
    items.extend(goal_items(&mut conn).await?);
    for request in drafts {
        let mut item = NeedsYouItem::new(NeedsYouKind::RequestDraft, request.updated_at);
        match &request.requester {
            Requester::Human(human) => item.human = Some(human.clone()),
            Requester::Agent(agent) => {
                let facts = requester_facts(&mut conn, &request.requester).await?;
                if facts.standing != RequesterStanding::Ended {
                    continue;
                }
                item.agent = Some(agent.clone());
                item.reason = Some(ENDED_REQUESTER_NEXT.to_owned());
            }
        }
        item.request = Some(request.id);
        item.title = request.title;
        items.push(item);
    }
    drop(conn);
    let waiting_reviews = awaiting_human_review(store).await?;
    let waiting_main = awaiting_main_approval(store, now).await?;
    let mut conn = store.read().acquire().await?;
    let reviews = waiting_reviews
        .into_iter()
        .map(|waiting| (waiting, None))
        .chain(
            waiting_main
                .into_iter()
                .map(|waiting| (waiting, Some(MAIN_APPROVAL_REASON))),
        );
    for (waiting, reason) in reviews {
        let mut item = NeedsYouItem::new(NeedsYouKind::HumanReview, waiting.since);
        item.task = Some(waiting.task);
        item.proposal = Some(waiting.proposal);
        item.human = waiting.reviewer;
        item.reason = reason.map(str::to_owned);
        let proposal = reviews::get_proposal(&mut *conn, waiting.proposal).await?;
        item.changes_checks_file = proposal
            .as_ref()
            .is_some_and(|proposal| proposal.changes_checks_file);
        item.title = proposal.map(|proposal| proposal.title);
        items.push(item);
    }
    items.sort_by_key(|item| item.since);
    Ok(items)
}

/// The goal versions that wait for a person's approval, the paused goals and the cancelled goals with open work, in a fixed number of reads whatever the number of goals.
async fn goal_items(
    conn: &mut fold_store::SqliteConnection,
) -> Result<Vec<NeedsYouItem>, StoreError> {
    use fold_core::tasks::goal_control::ControlAction;
    use fold_store::tasks::{goal_controls, goals};
    let mut items = Vec::new();
    for waiting in goals::awaiting_approval(&mut *conn).await? {
        let mut item = NeedsYouItem::new(NeedsYouKind::GoalApproval, waiting.submitted_at);
        item.goal = Some(waiting.goal);
        item.version = Some(waiting.version);
        item.title = Some(waiting.outcome);
        item.reason = waiting
            .active_version
            .filter(|active| *active != waiting.version)
            .map(|active| format!("it replaces the active v{active}"));
        items.push(item);
    }
    let holds = goal_controls::latest_holds(&mut *conn).await?;
    let open_work = goal_controls::cancelled_with_open_work(&mut *conn, &holds).await?;
    for held in holds {
        let control = held.control;
        let kind = match control.action {
            ControlAction::Pause => NeedsYouKind::GoalPaused,
            ControlAction::Cancel if open_work.contains(&control.goal) => {
                NeedsYouKind::GoalCancelled
            }
            ControlAction::Cancel | ControlAction::Resume => continue,
        };
        let mut item = NeedsYouItem::new(kind, control.at);
        item.goal = Some(control.goal);
        item.version = Some(control.version);
        item.title = Some(held.outcome);
        // A pause again after a resume is a new wait with its own notice.
        item.about = Some(control.at.as_millis().to_string());
        if kind == NeedsYouKind::GoalPaused {
            item.reason = Some(control.reason);
        }
        items.push(item);
    }
    Ok(items)
}

/// Group by the failed launch, never by the account currently selected in settings.
/// Each item starts at the oldest wait and quotes the latest failure in that group.
fn wait_items(
    rows: &[agents::WorkerProcessRow],
    routes: &HashMap<i64, agents::routes::Route>,
) -> Vec<NeedsYouItem> {
    let mut groups = BTreeMap::new();
    for row in rows {
        let Some(wait) = row.wait.as_ref().filter(|_| shows_wait(row.state)) else {
            continue;
        };
        let route = routes.get(&row.id);
        let runtime = route.map_or(row.planned_runtime, |route| route.runtime);
        let model = route.map_or(row.planned_model.as_deref(), |route| route.model.as_deref());
        let provider = runtime.provider_of(model).map(str::to_owned);
        let account = route.map(|route| &route.account).or(wait.account.as_ref());
        let group = wait.group();
        let key = (group, runtime.as_str(), provider.clone(), account);
        let (item, newest) = groups.entry(key).or_insert_with(|| {
            let kind = match group.reason {
                WaitReason::Network => NeedsYouKind::WorkerModelUnreachable,
                WaitReason::UsageLimit => NeedsYouKind::UsageLimit,
                WaitReason::Login => NeedsYouKind::LoginRefused,
            };
            let mut item = NeedsYouItem::new(kind, wait.since);
            item.runtime = Some(runtime);
            item.provider.clone_from(&provider);
            item.account = account.cloned();
            item.limit = group.limit;
            if group.reason != WaitReason::Network {
                item.actions.push(NeedsYouAction::Pause);
            }
            item.reason = Some(match group.reason {
                WaitReason::Network => NETWORK_WAIT_HINT.to_owned(),
                WaitReason::UsageLimit => LIMIT_WAIT_HINT.to_owned(),
                WaitReason::Login => item.login_hint(false),
            });
            // Preserve the established default-account notice keys. Other providers and
            // named credentials must never collapse into the same row or notification.
            let mut about = group.limit.map(|limit| limit.as_str().to_owned());
            if let Some(name) =
                account.filter(|name| !name.is_default() || group.reason == WaitReason::Login)
            {
                about = Some(match about {
                    Some(limit) => format!("{limit}:{name}"),
                    None if group.reason == WaitReason::Network => format!("account:{name}"),
                    None => name.to_string(),
                });
            }
            if runtime == Runtime::Omp {
                about = Some(format!(
                    "omp:{}:{}",
                    provider.as_deref().unwrap_or_default(),
                    about.unwrap_or_default()
                ));
            }
            item.about = about;
            (item, None)
        });
        item.since = item.since.min(wait.since);
        item.agents.push(row.agent.clone());
        let tried = (wait.tried_at, &row.agent);
        if newest.is_none_or(|last| tried > last) {
            *newest = Some(tried);
            item.title.clone_from(&row.last_error);
            item.reset.clone_from(&wait.reset);
            item.resets_at = wait.resets_at;
            item.reset_seen_at = (group.reason == WaitReason::UsageLimit).then_some(wait.tried_at);
        }
    }
    groups
        .into_values()
        .map(|(mut item, _)| {
            item.agents.sort_unstable();
            if item.kind == NeedsYouKind::UsageLimit {
                let known = item.reset.is_some() || item.resets_at.is_some();
                item.reason = Some(limit_wait_hint(known).to_owned());
            }
            held_login(&mut item);
            item
        })
        .collect()
}

/// The item of `row` when it failed to start on the runtime of `found`, the move a person confirmed and fold applied: the move stays until a turn on the new runtime ends, the row is still planned on that runtime, and it failed after the move. A move a person pins to a row that failed already waits for its next start instead.
fn runtime_move_failed(
    row: &agents::WorkerProcessRow,
    found: &agents::moves::RuntimeMove,
) -> Option<NeedsYouItem> {
    let failed_after = match (row.stopped_at, found.applied_at) {
        (Some(stopped), Some(applied)) => stopped >= applied,
        _ => false,
    };
    if row.state != WorkerState::Failed
        || !failed_after
        || !found.changes_runtime()
        || found.runtime != row.planned_runtime
    {
        return None;
    }
    let mut item = NeedsYouItem::new(NeedsYouKind::RuntimeMoveFailed, row.stopped_at?);
    item.agent = Some(row.agent.clone());
    item.runtime = Some(found.runtime);
    item.provider = found
        .runtime
        .provider_of(found.model.as_deref())
        .map(str::to_owned);
    item.title = row.failed_reason.clone();
    item.reason = Some(format!(
        "fold kept its claims, tasks and proposals and does not move it back to {} by itself. Fix the failure and restart the worker, or switch it back: its role goes back to {} and the worker starts again there",
        found.from_runtime.label(),
        found.from_runtime.label(),
    ));
    item.from_runtime = Some(found.from_runtime);
    item.from_model.clone_from(&found.from_model);
    item.actions.push(NeedsYouAction::SwitchBack);
    Some(item)
}

/// The items of workers whose newest turn stopped for a cause no timed retry passes: idle ones, and ended ones that a message waits for (the caller passes only those). A spend limit groups the workers by the launch's runtime, provider and account, as a usage limit does, since the human acts on the account; a full context is the one worker's. Each item starts at the oldest stop and quotes the newest.
fn stop_items(
    rows: &[agents::WorkerProcessRow],
    routes: &HashMap<i64, agents::routes::Route>,
) -> Vec<NeedsYouItem> {
    let mut groups: BTreeMap<_, (NeedsYouItem, Timestamp)> = BTreeMap::new();
    for row in rows {
        let (Some(stop), Some(at)) = (row.stop, row.last_error_at) else {
            continue;
        };
        if row.state.is_running() && row.state != WorkerState::Idle {
            continue;
        }
        let route = routes.get(&row.id);
        let runtime = route.map_or(row.planned_runtime, |route| route.runtime);
        let model = route.map_or(row.planned_model.as_deref(), |route| route.model.as_deref());
        let provider = runtime.provider_of(model).map(str::to_owned);
        let account = route.map(|route| route.account.clone());
        let agent = (stop == TurnStop::ContextExhausted).then(|| row.agent.clone());
        let key = (
            stop,
            runtime.as_str(),
            provider.clone(),
            account.clone(),
            agent,
        );
        let (item, newest) = groups.entry(key).or_insert_with(|| {
            let kind = match stop {
                TurnStop::CostCap => NeedsYouKind::CostCap,
                TurnStop::ContextExhausted => NeedsYouKind::ContextExhausted,
            };
            let mut item = NeedsYouItem::new(kind, at);
            item.runtime = Some(runtime);
            item.provider.clone_from(&provider);
            item.account.clone_from(&account);
            item.reason = Some(stop.hint().to_owned());
            if stop == TurnStop::CostCap {
                item.actions.push(NeedsYouAction::Pause);
                let mut about = format!(
                    "{}:{}",
                    runtime.as_str(),
                    provider.as_deref().unwrap_or_default()
                );
                if let Some(name) = &account {
                    about = format!("{about}:{name}");
                }
                item.about = Some(about);
            } else {
                item.agent = Some(row.agent.clone());
                item.task = row.tasks.first().copied();
                item.proposal = row.proposals.first().copied();
            }
            (item, at)
        });
        item.since = item.since.min(at);
        item.agents.push(row.agent.clone());
        if at >= *newest {
            *newest = at;
            item.title.clone_from(&row.last_error);
        }
    }
    groups
        .into_values()
        .map(|(mut item, _)| {
            item.agents.sort_unstable();
            item
        })
        .collect()
}

/// A login wait that fold itself holds because the host drains or disabled the login names that cause and its step, not a sign-in.
fn held_login(item: &mut NeedsYouItem) {
    let code = match item.title.as_deref() {
        Some(codes::ACCOUNT_DISABLED) => codes::ACCOUNT_DISABLED,
        Some(codes::ACCOUNT_DRAINING) => codes::ACCOUNT_DRAINING,
        _ => return,
    };
    item.code = Some(code);
    if let Some(refused) = item.held_refusal() {
        item.title = Some(refused.message().to_owned());
        item.reason = refused.hint().map(str::to_owned);
    }
}
impl NeedsYouItem {
    /// The refusal of a login wait that fold holds because the host disabled or drains the login.
    fn held_refusal(&self) -> Option<FoldError> {
        let state = match self.code {
            Some(codes::ACCOUNT_DISABLED) => fold_core::accounts::LoginState::Disabled,
            Some(codes::ACCOUNT_DRAINING) => fold_core::accounts::LoginState::Draining,
            _ => return None,
        };
        let name = self.account.as_ref()?;
        Some(fold_core::accounts::login_refused(
            state,
            self.provider.as_deref().unwrap_or("its provider"),
            name,
            &crate::services::agents::accounts::lifecycle::enable_step(name),
        ))
    }

    pub(crate) fn login_hint(&self, can_switch: bool) -> String {
        if let Some(hint) = self
            .held_refusal()
            .and_then(|refused| refused.hint().map(str::to_owned))
        {
            return hint;
        }
        if self.runtime != Some(Runtime::Omp) {
            return login_wait_hint(self.account.as_ref(), can_switch);
        }
        let provider = self.provider.as_deref().unwrap_or("PROVIDER");
        let switch = if can_switch {
            format!(", or switch to another omp login for {provider}")
        } else {
            String::new()
        };
        format!(
            "sign omp in again with `omp login {provider}` for its own login, or add a login with `fld account login NEW --provider {provider} --runtime omp` and select it with `fld account use NEW --provider {provider}` in this project{switch}; fold retries affected turns when their workers can continue"
        )
    }
}

/// `items` with a `WorkerStalled` item for each live workspace whose stall needs a person, oldest first.
pub fn with_stalls(mut items: Vec<NeedsYouItem>, live: Option<&LiveState>) -> Vec<NeedsYouItem> {
    let stalls = live.map(LiveState::all).unwrap_or_default();
    let mut added = false;
    for state in stalls.iter().filter(|state| state.view.stalled) {
        let (Some(activity), Ok(worker)) = (
            state.view.activity.clone(),
            fold_core::WorkerName::parse(&state.view.worker),
        ) else {
            continue;
        };
        let now = live.map_or(activity.since, LiveState::now);
        items.push(NeedsYouItem::worker_stalled(
            worker.agent(),
            state.view.task,
            activity,
            now,
        ));
        added = true;
    }
    if added {
        items.sort_by_key(|item| item.since);
    }
    items
}

#[cfg(test)]
mod tests {
    use super::*;

    fn at(millis: i64) -> Timestamp {
        Timestamp::from_millis(millis).unwrap()
    }

    fn kinds(items: &[NeedsYouItem]) -> Vec<NeedsYouKind> {
        items.iter().map(|item| item.kind).collect()
    }

    #[test]
    fn a_permission_call_shows_on_one_shortened_line() {
        use serde_json::json;
        assert_eq!(
            permission_command(
                "Bash",
                &json!({"command": "cargo test\n  && echo ✓ fertig\n"})
            ),
            "cargo test ↵ && echo ✓ fertig"
        );
        assert_eq!(
            permission_command("Read", &json!({"command": "x"})),
            r#"{"command":"x"}"#,
            "only a Bash call shows its command alone"
        );
        assert_eq!(
            permission_command("Bash", &json!({"description": "no command"})),
            r#"{"description":"no command"}"#
        );
        let long = permission_command("Bash", &json!({"command": "é".repeat(500)}));
        assert_eq!(long.chars().count(), PERMISSION_COMMAND_LEN);
        assert!(long.ends_with('…'));
    }

    #[test]
    fn a_waiting_conflict_stands_for_the_held_folder_until_it_is_resolved() {
        let held = || Some((at(5), vec!["README.md".to_owned()]));
        let moved = Some((at(3), "run `git switch main`".to_owned()));
        let mut conflict = NeedsYouItem::new(NeedsYouKind::HumanChange, at(9));
        conflict.paths = vec!["README.md".to_owned()];
        assert_eq!(
            kinds(&with_folder_attention(vec![conflict], moved, held())),
            [NeedsYouKind::HeadMoved, NeedsYouKind::HumanChange]
        );
        let items = with_folder_attention(Vec::new(), None, held());
        assert_eq!(kinds(&items), [NeedsYouKind::FolderHeld]);
        assert_eq!(items[0].paths, ["README.md"]);
        assert!(with_folder_attention(Vec::new(), None, None).is_empty());
        let unstash = NeedsYouItem::new(NeedsYouKind::UnstashConflicted, at(7));
        assert_eq!(
            kinds(&with_folder_attention(vec![unstash], None, held())),
            [NeedsYouKind::UnstashConflicted]
        );
        assert_eq!(NeedsYouKind::UnstashConflicted.screen(), Screen::Repository);
    }

    #[test]
    fn a_workers_change_leaves_only_the_humans_paths_to_the_held_folder() {
        let mut change = NeedsYouItem::new(NeedsYouKind::AgentChange, at(4));
        change.paths = vec!["plan.md".to_owned()];
        let both = Some((at(5), vec!["README.md".to_owned(), "plan.md".to_owned()]));
        let items = with_folder_attention(vec![change.clone()], None, both);
        assert_eq!(
            kinds(&items),
            [NeedsYouKind::AgentChange, NeedsYouKind::FolderHeld]
        );
        assert_eq!(items[1].paths, ["README.md"]);
        let only = Some((at(5), vec!["plan.md".to_owned()]));
        assert_eq!(
            kinds(&with_folder_attention(vec![change], None, only)),
            [NeedsYouKind::AgentChange]
        );
        assert_eq!(NeedsYouKind::AgentChange.screen(), Screen::Repository);
        assert_eq!(NeedsYouKind::AgentChange.as_str(), "agent_change");
    }

    fn on_task(kind: NeedsYouKind, since: i64, task: u32) -> NeedsYouItem {
        let mut item = NeedsYouItem::new(kind, at(since));
        item.task = Some(TaskId::from_number(task).unwrap());
        item
    }

    fn question(since: i64, message: u32, task: u32) -> NeedsYouItem {
        let mut item = on_task(NeedsYouKind::Question, since, task);
        let id = MessageId::from_number(message).unwrap();
        item.message = Some((id, id));
        item
    }

    #[test]
    fn the_main_agent_sees_questions_first_then_the_rest_then_the_holds() {
        let items = [
            on_task(NeedsYouKind::Hold, 1, 4),
            on_task(NeedsYouKind::HumanReview, 2, 5),
            question(3, 9, 6),
            question(4, 10, 6),
        ];
        let listed = for_the_main_agent(&items);
        assert_eq!(
            kinds(&listed),
            [
                NeedsYouKind::Question,
                NeedsYouKind::Question,
                NeedsYouKind::HumanReview,
                NeedsYouKind::Hold
            ]
        );
        assert_eq!(
            listed[0].message.map(|(id, _)| id.to_string()).as_deref(),
            Some("m-9"),
            "two questions on one task stay two rows, oldest first"
        );
    }

    #[test]
    fn the_main_agent_sees_one_row_for_each_thing_a_human_does() {
        let agent = AgentName::parse("backend").unwrap();
        let mut stalled = on_task(NeedsYouKind::WorkerStalled, 1, 3);
        stalled.agent = Some(agent.clone());
        let mut stale = on_task(NeedsYouKind::StaleClaim, 2, 3);
        stale.agent = Some(agent);
        let items = [
            on_task(NeedsYouKind::HumanTask, 1, 7),
            on_task(NeedsYouKind::Hold, 2, 7),
            on_task(NeedsYouKind::HumanTask, 3, 8),
            on_task(NeedsYouKind::HumanTask, 3, 8),
            stalled,
            stale,
        ];
        let listed = for_the_main_agent(&items);
        assert_eq!(
            kinds(&listed),
            [
                NeedsYouKind::StaleClaim,
                NeedsYouKind::HumanTask,
                NeedsYouKind::Hold
            ]
        );
        assert_eq!(
            listed[1].task.map(|t| t.to_string()).as_deref(),
            Some("T-8")
        );
        assert_eq!(
            listed[2].task.map(|t| t.to_string()).as_deref(),
            Some("T-7")
        );
        let mut lone = NeedsYouItem::new(NeedsYouKind::WorkerStalled, at(1));
        lone.agent = Some(AgentName::parse("web").unwrap());
        assert_eq!(
            kinds(&for_the_main_agent(&[lone])),
            [NeedsYouKind::WorkerStalled]
        );
    }

    #[test]
    fn every_kind_but_questions_and_holds_waits_in_the_middle_group() {
        assert_eq!(NeedsYouKind::Question.group(), NeedsYouGroup::Question);
        assert_eq!(NeedsYouKind::Hold.group(), NeedsYouGroup::Held);
        assert_eq!(NeedsYouKind::LoginRefused.group(), NeedsYouGroup::Waiting);
        assert_eq!(NeedsYouKind::KnowledgeRule.group(), NeedsYouGroup::Waiting);
        assert_eq!(NeedsYouKind::KnowledgeRule.screen(), Screen::Knowledge);
        assert_eq!(NeedsYouKind::GoalApproval.group(), NeedsYouGroup::Waiting);
        assert_eq!(NeedsYouKind::GoalPaused.group(), NeedsYouGroup::Held);
        assert_eq!(NeedsYouKind::GoalCancelled.group(), NeedsYouGroup::Waiting);
        assert_eq!(NeedsYouKind::GoalPaused.screen(), Screen::Goal);
        assert!(NeedsYouGroup::Question < NeedsYouGroup::Waiting);
        assert!(NeedsYouGroup::Waiting < NeedsYouGroup::Held);
    }

    #[test]
    fn the_held_title_puts_the_line_after_the_file() {
        assert_eq!(
            held_title("fold-checks.toml: line 12: unknown field `tiemout`"),
            "fold-checks.toml line 12: unknown field `tiemout`"
        );
        assert_eq!(held_title("something else"), "something else");
    }

    fn ask(since: i64, message: u32, thread: u32, agent: &str, humans: &[&str]) -> NeedsYouItem {
        let mut item = NeedsYouItem::new(NeedsYouKind::Question, at(since));
        item.message = Some((
            MessageId::from_number(message).unwrap(),
            MessageId::from_number(thread).unwrap(),
        ));
        item.agent = Some(AgentName::parse(agent).unwrap());
        item.humans = humans
            .iter()
            .map(|name| HumanName::parse(name).unwrap())
            .collect();
        item.reply_ends = true;
        item
    }

    fn messages(items: &[NeedsYouItem]) -> Vec<(u32, usize)> {
        items
            .iter()
            .map(|item| {
                (
                    item.message.map_or(0, |(message, _)| message.number()),
                    item.later_asks.len(),
                )
            })
            .collect()
    }

    #[test]
    fn a_repeated_ask_in_its_thread_waits_as_the_first_one() {
        let hold = NeedsYouItem::new(NeedsYouKind::Hold, at(1));
        let items = vec![
            ask(10, 5, 5, "web-worker", &[]),
            hold,
            ask(30, 9, 5, "web-worker", &[]),
            ask(20, 7, 5, "api-worker", &[]),
            ask(40, 11, 5, "web-worker", &["ana"]),
            ask(50, 12, 8, "web-worker", &[]),
            ask(60, 13, 5, "web-worker", &[]),
        ];
        let kept = without_repeated_asks(items);
        assert_eq!(
            messages(&kept),
            [(5, 2), (0, 0), (7, 0), (11, 0), (12, 0)],
            "another agent, other people and another thread stay apart"
        );
        assert_eq!(kept[0].since, at(10));
        assert_eq!(kept[1].kind, NeedsYouKind::Hold);
    }

    #[test]
    fn an_ask_that_waits_for_its_own_answer_stays_its_own_item() {
        let mut set = ask(20, 7, 5, "web-worker", &[]);
        set.reply_ends = false;
        set.questions = 2;
        let kept = without_repeated_asks(vec![
            ask(10, 5, 5, "web-worker", &[]),
            set,
            ask(30, 9, 5, "web-worker", &[]),
        ]);
        assert_eq!(messages(&kept), [(5, 1), (7, 0)]);
        let mut first = ask(10, 5, 5, "web-worker", &[]);
        first.reply_ends = false;
        let kept = without_repeated_asks(vec![first, ask(30, 9, 5, "web-worker", &[])]);
        assert_eq!(messages(&kept), [(5, 0), (9, 0)]);
    }

    #[test]
    fn an_older_ask_read_later_becomes_the_item() {
        let kept = without_repeated_asks(vec![
            ask(30, 9, 5, "web-worker", &[]),
            ask(10, 5, 5, "web-worker", &[]),
        ]);
        assert_eq!(messages(&kept), [(5, 1)]);
        assert_eq!(kept[0].since, at(10));
    }

    #[test]
    fn people_get_their_own_items_new_and_old_and_anyone_comes_last() {
        let day = NEW_WITHIN_MS;
        let now = at(10 * day);
        let mut review = NeedsYouItem::new(NeedsYouKind::HumanReview, at(2 * day));
        review.human = Some(HumanName::parse("bo").unwrap());
        let items = vec![
            ask(9 * day + 5, 1, 1, "web-worker", &["ana", "bo"]),
            review,
            ask(3 * day, 2, 2, "web-worker", &[]),
            NeedsYouItem::new(NeedsYouKind::Hold, at(9 * day + 1)),
        ];
        let groups = by_person(&items, now);
        let shown: Vec<(Option<&str>, usize, usize, Timestamp)> = groups
            .iter()
            .map(|group| {
                (
                    group.human.as_ref().map(HumanName::as_str),
                    group.items,
                    group.new,
                    group.oldest,
                )
            })
            .collect();
        assert_eq!(
            shown,
            [
                (Some("ana"), 1, 1, at(9 * day + 5)),
                (Some("bo"), 2, 1, at(2 * day)),
                (None, 2, 1, at(3 * day)),
            ]
        );
        assert!(by_person(&[], now).is_empty());
    }
}
