use axum::Json;
use axum::extract::{Path, State};
use fold_core::reviews::checks::{Outcome, Purpose, RunReason, RunState, Stage};
use fold_core::{Actor, CheckRunId, TaskId};
use serde::{Deserialize, Serialize};
use utoipa::{IntoParams, ToSchema};
use utoipa_axum::router::OpenApiRouter;
use utoipa_axum::routes;

use super::super::Project;
use super::super::actor::Human;
use super::super::error::{ApiError, ApiJson, ApiQuery, ErrorEnvelope};
use super::super::tasks::id;
use super::service;
use crate::daemon::AppState;
pub use crate::live::CheckPurpose;
use crate::services::reviews::checks::{
    CancelCause, CancelTarget, CheckRunView, CleanedCheckDir, FLAKY_DAYS_DEFAULT, ListedRun,
    LogLines, LogQuery, QueueKind, QueuedRun, QueuedRunSubject, QueuedWait, RunFilter,
    RunningOutput, VersionRun,
};
use fold_store::reviews::checks::FlakyCheck as FlakyCheckRow;

pub fn routes() -> OpenApiRouter<AppState> {
    OpenApiRouter::new()
        .routes(routes!(list_check_runs))
        .routes(routes!(get_check_run))
        .routes(routes!(cancel_check_runs))
        .routes(routes!(list_flaky_checks))
        .routes(routes!(clean_check_directory))
}

/// When a check runs.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
#[serde(rename_all = "snake_case")]
pub enum CheckStage {
    /// Before fold makes a proposal version, in the worker's task workspace.
    Proposal,
    /// On the merged tree before an integration reaches main, in fold's check directory.
    Integration,
}

impl From<CheckStage> for Stage {
    fn from(stage: CheckStage) -> Self {
        match stage {
            CheckStage::Proposal => Self::Proposal,
            CheckStage::Integration => Self::Integration,
        }
    }
}

impl From<Stage> for CheckStage {
    fn from(stage: Stage) -> Self {
        match stage {
            Stage::Proposal => Self::Proposal,
            Stage::Integration => Self::Integration,
        }
    }
}

/// The run in progress that makes a proposal's next version when its checks pass. While it goes, the current version is neither approved nor integrated (`update_checks_running`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, ToSchema)]
pub struct NextVersionRun {
    #[schema(example = "cr-4")]
    pub run: String,
    /// `update_proposal` for the author's update, `review_fix` for a reviewer's fix in a review checkout.
    pub purpose: CheckPurpose,
}

impl From<VersionRun> for NextVersionRun {
    fn from(run: VersionRun) -> Self {
        Self {
            run: run.run.to_string(),
            purpose: run.purpose.into(),
        }
    }
}

/// Where a run stands.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
#[serde(rename_all = "snake_case")]
pub enum CheckRunState {
    Running,
    Passed,
    Failed,
    /// The run ended without a verdict, as when the daemon stopped during it.
    Stopped,
}

impl From<CheckRunState> for RunState {
    fn from(state: CheckRunState) -> Self {
        match state {
            CheckRunState::Running => Self::Running,
            CheckRunState::Passed => Self::Passed,
            CheckRunState::Failed => Self::Failed,
            CheckRunState::Stopped => Self::Stopped,
        }
    }
}

impl From<RunState> for CheckRunState {
    fn from(state: RunState) -> Self {
        match state {
            RunState::Running => Self::Running,
            RunState::Passed => Self::Passed,
            RunState::Failed => Self::Failed,
            RunState::Stopped => Self::Stopped,
        }
    }
}

/// Why a run failed or stopped.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, ToSchema)]
#[serde(rename_all = "snake_case")]
pub enum CheckRunReason {
    CheckFailed,
    SetupFailed,
    ChecksFileInvalid,
    /// The checks or an edit changed recorded files during the run.
    FilesChanged,
    WorkspaceChanged,
    Refused,
    DaemonStopped,
    Superseded,
    /// fold itself could not run the checks; the integration can be asked again once the fault is fixed.
    FoldFailed,
    /// A signal that fold did not send ended a command, such as the kernel's OOM killer; no later command of the run started.
    Killed,
    /// A command waited longer than `[runs] build_slot_wait` for a slot of the machine's build gate; no later command of the run started, and the code was not at fault.
    NoBuildSlot,
    /// A worker, a lead, the main agent or a human cancelled the run, on purpose or by a stop of its worker or a pause of the project; `cancelled_by` names who and `cancel_cause` the stop or the pause.
    Cancelled,
}

impl From<RunReason> for CheckRunReason {
    fn from(reason: RunReason) -> Self {
        match reason {
            RunReason::CheckFailed => Self::CheckFailed,
            RunReason::SetupFailed => Self::SetupFailed,
            RunReason::ChecksFileInvalid => Self::ChecksFileInvalid,
            RunReason::FilesChanged => Self::FilesChanged,
            RunReason::WorkspaceChanged => Self::WorkspaceChanged,
            RunReason::Refused => Self::Refused,
            RunReason::DaemonStopped => Self::DaemonStopped,
            RunReason::Superseded => Self::Superseded,
            RunReason::FoldFailed => Self::FoldFailed,
            RunReason::Killed => Self::Killed,
            RunReason::NoBuildSlot => Self::NoBuildSlot,
            RunReason::Cancelled => Self::Cancelled,
        }
    }
}

/// What one command did.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, ToSchema)]
#[serde(rename_all = "snake_case")]
pub enum CheckOutcome {
    Passed,
    Failed,
    TimedOut,
    /// Its `files` pattern matched no changed path.
    Skipped,
    /// The setup failed first.
    NotRun,
}

impl From<Outcome> for CheckOutcome {
    fn from(outcome: Outcome) -> Self {
        match outcome {
            Outcome::Passed => Self::Passed,
            Outcome::Failed => Self::Failed,
            Outcome::TimedOut => Self::TimedOut,
            Outcome::Skipped => Self::Skipped,
            Outcome::NotRun => Self::NotRun,
        }
    }
}

/// One command of a run.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, ToSchema)]
pub struct CheckResult {
    /// The check's name, or `setup` for the setup command.
    pub name: String,
    pub setup: bool,
    /// A required command that fails fails the run; one that is not required only shows.
    pub required: bool,
    pub outcome: CheckOutcome,
    #[schema(required = true)]
    pub exit_code: Option<i32>,
    pub duration_ms: u64,
    /// The size of the command's whole output.
    pub log_bytes: u64,
    /// The stored end of the output, as text. Empty on a proposal view, which leaves the logs out.
    pub log: String,
    /// The stored log is the end of a longer output.
    pub truncated: bool,
    /// The command failed, and a later run of the same check on the same tree passed: the failure is flaky, not the change's.
    pub flaky: bool,
}

/// One run of a project's checks by fold.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, ToSchema)]
pub struct CheckRun {
    #[schema(example = "cr-4")]
    pub id: String,
    pub stage: CheckStage,
    pub purpose: CheckPurpose,
    /// The task the run checks; null for the run of a direct change, which names its `changeset`.
    #[schema(example = "T-12")]
    pub task: Option<String>,
    /// The proposal whose version the run checks or whose next version it makes; null for any other run, such as one of `run_checks`, `create_proposal` or a direct change.
    #[schema(example = "P-3")]
    pub proposal: Option<String>,
    /// The changeset of the main workspace that the run of a direct change checks; null for every other run.
    #[schema(example = "C-40")]
    pub changeset: Option<String>,
    /// The version an integration run checks.
    #[schema(required = true)]
    pub version: Option<u32>,
    /// The revision the checked tree is based on: the workspace's base, or main's head for an integration.
    #[schema(example = "r17")]
    pub base: String,
    pub state: CheckRunState,
    #[schema(required = true)]
    pub reason: Option<CheckRunReason>,
    /// UTC milliseconds.
    pub created_at: i64,
    #[schema(required = true)]
    pub finished_at: Option<i64>,
    /// The review batch whose members an integration run checked together; the run shows on each member's page.
    #[schema(required = true, example = "rb-2")]
    pub batch: Option<String>,
    /// In run order: the setup first, then each check of the stage.
    pub results: Vec<CheckResult>,
    /// UTC milliseconds since the running run holds its permit and waits for free memory before its commands start. Absent while it does not wait.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub waiting_for_memory_since: Option<i64>,
    /// UTC milliseconds since a command of the running run waits for a slot of the machine's build gate; its timeout starts once it has one. Absent while it does not wait.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub waiting_for_build_slot_since: Option<i64>,
    /// The public name of the actor that cancelled the run, such as `human:ana` or `daemon-lead`, for a run that ended with reason `cancelled`; null otherwise.
    #[schema(example = "human:ana")]
    pub cancelled_by: Option<String>,
    /// Why fold cancelled the run when `cancelled_by` did not cancel the run itself: the stop of a worker or the pause of the project. Null for a run that `cancelled_by` cancelled on purpose and for a run that was not cancelled.
    pub cancel_cause: Option<CheckRunCancelCause>,
    /// The command that runs now with the end of its output so far, for a running run whose command runs. Absent otherwise. The live `checks.output` event tells when its output grew.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub running: Option<RunningCheck>,
    /// The lines of one command's log that the `check`, `from`, `to` and `pattern` parameters select. Absent without `check`.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub log_lines: Option<CheckLogLines>,
}

/// Why fold cancelled a run, next to the actor in `cancelled_by`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, ToSchema)]
pub struct CheckRunCancelCause {
    pub kind: CheckRunCancelKind,
    /// The worker whose stop cancelled the run, for `worker_stop`; null for `project_pause`.
    #[schema(required = true, example = "core-worker-42")]
    pub worker: Option<String>,
}

/// What cancelled a run for the actor in `cancelled_by`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, ToSchema)]
#[serde(rename_all = "snake_case")]
pub enum CheckRunCancelKind {
    /// `cancelled_by` stopped or parked the worker, or sent its task back, and the run lost its reader.
    WorkerStop,
    /// `cancelled_by` paused the project.
    ProjectPause,
}

impl From<CancelCause> for CheckRunCancelCause {
    fn from(cause: CancelCause) -> Self {
        match cause {
            CancelCause::WorkerStop(agent) => Self {
                kind: CheckRunCancelKind::WorkerStop,
                worker: Some(agent.to_string()),
            },
            CancelCause::ProjectPause => Self {
                kind: CheckRunCancelKind::ProjectPause,
                worker: None,
            },
        }
    }
}

/// The command that runs now in a running run.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, ToSchema)]
pub struct RunningCheck {
    /// The check's name, or `setup` for the setup command.
    #[schema(example = "test")]
    pub name: String,
    pub setup: bool,
    /// The command's place in the run, from 0: the place of its result once it ends.
    pub position: u32,
    /// The end of the output so far, as text, at most 64 KiB.
    pub log: String,
    /// The size of the output so far.
    pub log_bytes: u64,
}

impl From<RunningOutput> for RunningCheck {
    fn from(running: RunningOutput) -> Self {
        Self {
            setup: running.check.is_none(),
            name: running.check.unwrap_or_else(|| "setup".to_owned()),
            position: running.position,
            log: String::from_utf8_lossy(&running.log).into_owned(),
            log_bytes: running.log_bytes,
        }
    }
}

/// One line of a command's log with its number.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, ToSchema)]
pub struct CheckLogLine {
    /// From 1.
    pub number: u64,
    /// The line without its line end; a line over 1000 characters is cut and ends with `…`.
    pub text: String,
}

/// The lines of one command's log that a read selects: at most 200 lines of a range, or the first 100 lines of the range that contain the pattern, and at most 20000 characters.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, ToSchema)]
pub struct CheckLogLines {
    /// The check's name, or `setup` for the setup command.
    #[schema(example = "test")]
    pub name: String,
    pub setup: bool,
    pub position: u32,
    /// True when the lines come from the whole log: fold keeps up to 4 MiB of each command's output, its start and its end with one line between them that says how many bytes were cut. False when the run has no log file of the command any more and the lines are those of the stored end of the log.
    pub whole: bool,
    /// The number of lines of the log.
    pub total_lines: u64,
    pub lines: Vec<CheckLogLine>,
    /// The number of lines of the range that contain the pattern; null without a pattern.
    #[schema(required = true)]
    pub matches: Option<u64>,
    /// More lines of the range, or more matches, exist than the read gives: read on from the line after the last one.
    pub more: bool,
}

impl From<LogLines> for CheckLogLines {
    fn from(log: LogLines) -> Self {
        Self {
            setup: log.check.is_none(),
            name: log.check.unwrap_or_else(|| "setup".to_owned()),
            position: log.position,
            whole: log.whole,
            total_lines: log.selected.total_lines,
            lines: log
                .selected
                .lines
                .into_iter()
                .map(|(number, text)| CheckLogLine { number, text })
                .collect(),
            matches: log.selected.matches,
            more: log.selected.more,
        }
    }
}

impl From<CheckRunView> for CheckRun {
    fn from(view: CheckRunView) -> Self {
        let run = view.run;
        Self {
            id: run.id.to_string(),
            stage: run.stage.into(),
            purpose: run.purpose.into(),
            task: run.task.map(|task| task.to_string()),
            proposal: run.proposal.map(|proposal| proposal.to_string()),
            changeset: run.changeset.map(|changeset| changeset.to_string()),
            version: run.version,
            base: run.base.to_string(),
            state: run.state.into(),
            reason: run.reason.map(CheckRunReason::from),
            created_at: run.created_at.as_millis(),
            finished_at: run.finished_at.map(|at| at.as_millis()),
            batch: run.batch.map(|batch| batch.to_string()),
            waiting_for_memory_since: view.waiting_for_memory.map(|since| since.as_millis()),
            waiting_for_build_slot_since: view
                .waiting_for_build_slot
                .map(|since| since.as_millis()),
            cancelled_by: run.cancelled_by,
            cancel_cause: run.cancel_cause.map(CheckRunCancelCause::from),
            running: view.running.map(RunningCheck::from),
            log_lines: None,
            results: view
                .results
                .into_iter()
                .map(|result| CheckResult {
                    flaky: view.flaky.contains(&result.position),
                    setup: result.check.is_none(),
                    name: result.check.unwrap_or_else(|| "setup".to_owned()),
                    required: result.required,
                    outcome: result.outcome.into(),
                    exit_code: result.exit_code,
                    duration_ms: result.duration_ms,
                    log_bytes: result.log_bytes,
                    log: String::from_utf8_lossy(&result.log).into_owned(),
                    truncated: result.truncated,
                })
                .collect(),
        }
    }
}

/// The log lines of one command that a read of a check run asks for.
#[derive(Debug, Deserialize, IntoParams)]
#[into_params(parameter_in = Query)]
pub struct CheckRunQuery {
    /// The command whose log to read: a check's name or `setup`. Needed for `from`, `to` and `pattern`.
    #[serde(default)]
    pub check: Option<String>,
    /// The first line, from 1; 1 when left out.
    #[serde(default)]
    pub from: Option<u64>,
    /// The last line; when left out, 200 lines from `from`, or the end of the log with a pattern.
    #[serde(default)]
    pub to: Option<u64>,
    /// A literal text, case-sensitive, that each given line contains; 1 to 200 characters.
    #[serde(default)]
    pub pattern: Option<String>,
}

/// One check run with the stored end of each command's output, the output so far of the command that runs, and with `check` the lines of that command's whole log that `from`, `to` and `pattern` select. The log of a running command is its output so far.
#[utoipa::path(
    get,
    path = "/api/v1/projects/{slug}/check-runs/{id}",
    operation_id = "get_check_run",
    extensions(("x-fold-takes-human" = json!("optional"))),
    params(
        ("slug" = String, Path, description = "The project slug"),
        ("id" = String, Path, description = "The check run id, such as cr-4"),
        CheckRunQuery,
    ),
    responses(
        (status = 200, description = "The run", body = CheckRun),
        (status = 400, description = "`invalid_id`; or `invalid_request`: `from`, `to` or `pattern` without `check`, a line 0, `to` before `from`, a pattern that is empty or over 200 characters, or `details.reason` `unknown_check` for a `check` that is no command of the run", body = ErrorEnvelope),
        (status = 404, description = "`check_run_not_found` or `project_not_found`", body = ErrorEnvelope),
        (status = 503, description = "The project failed to open", body = ErrorEnvelope),
        (status = 500, description = "Internal error", body = ErrorEnvelope),
    )
)]
pub async fn get_check_run(
    human: Option<Human>,
    State(state): State<AppState>,
    project: Project,
    Path((_slug, run)): Path<(String, String)>,
    ApiQuery(query): ApiQuery<CheckRunQuery>,
) -> Result<Json<CheckRun>, ApiError> {
    let run: CheckRunId = id(&run)?;
    let lines = LogQuery {
        from: query.from,
        to: query.to,
        pattern: query.pattern,
    };
    if query.check.is_none() && lines != LogQuery::default() {
        return Err(ApiError::invalid_request(
            "from, to and pattern read the log of one command: give check too",
        ));
    }
    let reviews = service(&state, &project);
    let actor = human.as_ref().map_or(Actor::System, Human::actor);
    let view = reviews.get_check_run(&actor, run, true).await?;
    let log_lines = match &query.check {
        Some(check) => Some(reviews.check_log(&view, check, &lines).await?),
        None => None,
    };
    let mut body = CheckRun::from(view);
    body.log_lines = log_lines.map(CheckLogLines::from);
    Ok(Json(body))
}

/// The filters and the page of a list of check runs; each filter that is present narrows the list, and they combine.
#[derive(Debug, Deserialize, IntoParams)]
#[into_params(parameter_in = Query)]
pub struct CheckRunListQuery {
    /// Only runs in this state. A queued integration has no state, so any state leaves the queued rows out.
    #[serde(default)]
    pub state: Option<CheckRunState>,
    /// Only runs of this stage; a queued integration is of stage `integration`.
    #[serde(default)]
    pub stage: Option<CheckStage>,
    /// Only runs of this purpose; a queued proposal or batch is `integrate`, a queued direct change `integrate_direct`.
    #[serde(default)]
    pub purpose: Option<CheckPurpose>,
    /// Only the runs of this task, such as T-12.
    #[serde(default)]
    pub task: Option<String>,
    /// Only the runs of this proposal, such as P-3.
    #[serde(default)]
    pub proposal: Option<String>,
    /// Only the runs of this direct change, such as C-40.
    #[serde(default)]
    pub changeset: Option<String>,
    /// Only the runs of this review batch, such as rb-2.
    #[serde(default)]
    pub batch: Option<String>,
    /// Only the runs this actor started: an agent's worker name, `human:<name>`, or `fold` for the automatic integration.
    #[serde(default)]
    pub actor: Option<String>,
    /// Only the runs checked against this revision, such as r17. A queued integration has no base yet, so a base leaves the queued rows out.
    #[serde(default)]
    pub base: Option<String>,
    /// The `next_before` of the previous page: only runs older than this run, such as cr-40. The queued rows come only on the first page, without `before`.
    #[serde(default)]
    pub before: Option<String>,
    /// The page size, 1 to 200; 50 when left out, and 200 for a larger limit.
    #[serde(default)]
    pub limit: Option<u32>,
}

/// One run of the project's list.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, ToSchema)]
pub struct ListedCheckRun {
    #[schema(example = "cr-4")]
    pub id: String,
    pub stage: CheckStage,
    pub purpose: CheckPurpose,
    pub state: CheckRunState,
    #[schema(required = true)]
    pub reason: Option<CheckRunReason>,
    /// What the run checked: the member titles of a batch, the first line of a direct change's message, the proposal title or the task title; null when none exists.
    #[schema(required = true)]
    pub title: Option<String>,
    /// Who started the run: an agent's worker name, `human:<name>`, or `fold` for the automatic integration.
    #[schema(example = "daemon-worker-4")]
    pub started_by: String,
    /// The revision the checked tree is based on.
    #[schema(example = "r17")]
    pub base: String,
    /// UTC milliseconds.
    pub created_at: i64,
    /// UTC milliseconds; null while the run goes.
    #[schema(required = true)]
    pub finished_at: Option<i64>,
    /// Null for the run of a direct change.
    #[schema(required = true, example = "T-12")]
    pub task: Option<String>,
    #[schema(required = true)]
    pub task_title: Option<String>,
    #[schema(required = true, example = "P-3")]
    pub proposal: Option<String>,
    /// The proposal version an integration run checks.
    #[schema(required = true)]
    pub version: Option<u32>,
    /// The changeset of a direct change's run.
    #[schema(required = true, example = "C-40")]
    pub changeset: Option<String>,
    /// The review batch whose members an integration run checked together.
    #[schema(required = true, example = "rb-2")]
    pub batch: Option<String>,
    /// The names of the commands that failed or timed out, in run order; the setup command is `setup`.
    #[schema(example = json!(["test"]))]
    pub failed_checks: Vec<String>,
    /// The public name of the actor that cancelled the run; null unless the run ended with reason `cancelled`.
    #[schema(required = true, example = "human:ana")]
    pub cancelled_by: Option<String>,
    /// Why fold cancelled the run when `cancelled_by` did not cancel it itself; null otherwise.
    #[schema(required = true)]
    pub cancel_cause: Option<CheckRunCancelCause>,
}

impl From<ListedRun> for ListedCheckRun {
    fn from(listed: ListedRun) -> Self {
        let run = listed.run;
        Self {
            id: run.id.to_string(),
            stage: run.stage.into(),
            purpose: run.purpose.into(),
            state: run.state.into(),
            reason: run.reason.map(CheckRunReason::from),
            title: listed.title,
            started_by: run.actor,
            base: run.base.to_string(),
            created_at: run.created_at.as_millis(),
            finished_at: run.finished_at.map(|at| at.as_millis()),
            task: run.task.map(|task| task.to_string()),
            task_title: listed.task_title,
            proposal: run.proposal.map(|proposal| proposal.to_string()),
            version: run.version,
            changeset: run.changeset.map(|changeset| changeset.to_string()),
            batch: run.batch.map(|batch| batch.to_string()),
            failed_checks: listed.failed_checks,
            cancelled_by: run.cancelled_by,
            cancel_cause: run.cancel_cause.map(CheckRunCancelCause::from),
        }
    }
}

/// The queue whose count a queued row's `position` is.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, ToSchema)]
#[serde(rename_all = "snake_case")]
pub enum QueuedCheckRunQueue {
    /// A caller's integrate that waits for the integrations asked before it.
    Manual,
    /// The automatic integration, which takes the ready proposals and batches in its own order; a subject that also has a manual request shows here once.
    Automatic,
    /// The main agent's submit of a direct change, which takes the next integration turn.
    Direct,
}

impl From<QueueKind> for QueuedCheckRunQueue {
    fn from(kind: QueueKind) -> Self {
        match kind {
            QueueKind::Manual => Self::Manual,
            QueueKind::Automatic => Self::Automatic,
            QueueKind::Direct => Self::Direct,
        }
    }
}

/// Why a queued integration has no run yet.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, ToSchema)]
#[serde(rename_all = "snake_case")]
pub enum QueuedCheckRunWait {
    /// First in its queue: fold takes it on its next turn.
    Next,
    /// It waits for the integration run in `behind_run` to end.
    BehindRun,
    /// The items ahead of it in its queue take their turns first.
    BehindQueue,
    /// main's `fold-checks.toml` has invalid integration checks, so no integration starts.
    MainChecksInvalid,
}

/// An integration that waits for its turn and has no run yet.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, ToSchema)]
pub struct QueuedCheckRun {
    pub queue: QueuedCheckRunQueue,
    /// What the integration will integrate, by the same rule as a run's title; null when none exists.
    #[schema(required = true)]
    pub title: Option<String>,
    /// Who asked for the integration: the caller of a manual integrate, `fold` for the automatic integration, or the author of the direct change's changeset.
    #[schema(example = "human:ana")]
    pub started_by: String,
    /// UTC milliseconds when a manual request was made; null for the other queues.
    #[schema(required = true)]
    pub requested_at: Option<i64>,
    #[schema(required = true, example = "T-12")]
    pub task: Option<String>,
    #[schema(required = true)]
    pub task_title: Option<String>,
    #[schema(required = true, example = "P-3")]
    pub proposal: Option<String>,
    /// The proposal version it will integrate.
    #[schema(required = true)]
    pub version: Option<u32>,
    #[schema(required = true, example = "C-40")]
    pub changeset: Option<String>,
    #[schema(required = true, example = "rb-2")]
    pub batch: Option<String>,
    /// The place in its `queue`, from 1.
    pub position: u32,
    pub wait: QueuedCheckRunWait,
    /// The integration run it waits for, with `wait` `behind_run`; null otherwise.
    #[schema(required = true, example = "cr-9")]
    pub behind_run: Option<String>,
    /// The proposal or batch one place ahead in the automatic queue; null for the first place and the other queues.
    #[schema(required = true, example = "P-2")]
    pub ahead: Option<String>,
    /// UTC milliseconds when its automatic turn starts by the average of the recent integration runs; null without such runs and for the other queues.
    #[schema(required = true)]
    pub estimated_start: Option<i64>,
}

impl From<QueuedRun> for QueuedCheckRun {
    fn from(queued: QueuedRun) -> Self {
        let (wait, behind_run) = match queued.wait {
            QueuedWait::Next => (QueuedCheckRunWait::Next, None),
            QueuedWait::BehindRun(run) => (QueuedCheckRunWait::BehindRun, Some(run.to_string())),
            QueuedWait::BehindQueue => (QueuedCheckRunWait::BehindQueue, None),
            QueuedWait::MainChecksInvalid => (QueuedCheckRunWait::MainChecksInvalid, None),
        };
        let mut row = Self {
            queue: queued.queue.into(),
            title: queued.title,
            started_by: queued.started_by,
            requested_at: queued.requested_at.map(|at| at.as_millis()),
            task: None,
            task_title: None,
            proposal: None,
            version: None,
            changeset: None,
            batch: None,
            position: queued.position,
            wait,
            behind_run,
            ahead: queued.ahead.map(|item| item.to_string()),
            estimated_start: queued.estimated_start.map(|at| at.as_millis()),
        };
        match queued.subject {
            QueuedRunSubject::Proposal {
                proposal,
                version,
                task,
                task_title,
            } => {
                row.task = Some(task.to_string());
                row.task_title = Some(task_title);
                row.proposal = Some(proposal.to_string());
                row.version = Some(version);
            }
            QueuedRunSubject::Batch(batch) => row.batch = Some(batch.to_string()),
            QueuedRunSubject::Changeset(changeset) => row.changeset = Some(changeset.to_string()),
        }
        row
    }
}

/// One page of the project's check runs.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, ToSchema)]
pub struct CheckRunList {
    /// Newest first.
    pub runs: Vec<ListedCheckRun>,
    /// The integrations that wait with no run yet and that the filters admit, one row per proposal, batch or changeset: the direct change first, then the manual requests, then the automatic queue. Empty on every page but the first.
    pub queued: Vec<QueuedCheckRun>,
    /// The `before` of the next page; null on the last page.
    #[schema(required = true, example = "cr-40")]
    pub next_before: Option<String>,
}

/// The project's check runs, newest first, with the filters, and on the first page the integrations that wait with no run yet: manual requests, turns of the automatic integration and a submitted direct change.
#[utoipa::path(
    get,
    path = "/api/v1/projects/{slug}/check-runs",
    operation_id = "list_check_runs",
    params(
        ("slug" = String, Path, description = "The project slug"),
        CheckRunListQuery,
    ),
    responses(
        (status = 200, description = "One page of runs, with the queued integrations on the first page", body = CheckRunList),
        (status = 400, description = "`invalid_id` for a task, proposal, changeset, batch, base or before that is no id of its kind; `invalid_request` for an unknown state, stage or purpose, or a limit of 0", body = ErrorEnvelope),
        (status = 404, description = "`project_not_found`", body = ErrorEnvelope),
        (status = 503, description = "The project failed to open", body = ErrorEnvelope),
        (status = 500, description = "Internal error", body = ErrorEnvelope),
    )
)]
pub async fn list_check_runs(
    State(state): State<AppState>,
    project: Project,
    ApiQuery(query): ApiQuery<CheckRunListQuery>,
) -> Result<Json<CheckRunList>, ApiError> {
    let filter = RunFilter {
        state: query.state.map(RunState::from),
        stage: query.stage.map(Stage::from),
        purpose: query.purpose.map(Purpose::from),
        task: query.task.as_deref().map(id).transpose()?,
        proposal: query.proposal.as_deref().map(id).transpose()?,
        changeset: query.changeset.as_deref().map(id).transpose()?,
        batch: query.batch.as_deref().map(id).transpose()?,
        actor: query.actor.as_deref(),
        base: query.base.as_deref().map(id).transpose()?,
    };
    let before = query.before.as_deref().map(id).transpose()?;
    let list = service(&state, &project)
        .list_check_runs(&filter, before, query.limit)
        .await?;
    Ok(Json(CheckRunList {
        runs: list.runs.into_iter().map(ListedCheckRun::from).collect(),
        queued: list.queued.into_iter().map(QueuedCheckRun::from).collect(),
        next_before: list.next_before.map(|run| run.to_string()),
    }))
}

/// The running check runs to cancel: give exactly one of `run`, `task` and `all`.
#[derive(Debug, Deserialize, ToSchema)]
#[serde(deny_unknown_fields)]
pub struct CancelCheckRunsBody {
    /// One running run, such as cr-4.
    #[serde(default)]
    #[schema(example = "cr-4")]
    pub run: Option<String>,
    /// A task, such as T-12: every running run of its task workspace and review checkouts.
    #[serde(default)]
    #[schema(example = "T-12")]
    pub task: Option<String>,
    /// True for every running run of the project.
    #[serde(default)]
    pub all: bool,
}

/// The runs a cancel ended.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, ToSchema)]
pub struct CancelledCheckRuns {
    /// Each run that ended as failed with reason `cancelled`, oldest first; empty when the task or the project had no running run.
    #[schema(example = json!(["cr-4"]))]
    pub cancelled: Vec<String>,
}

/// Cancels running check runs: the running command's process group ends, no later command starts, and each run ends as failed with reason `cancelled`. Integration runs are not cancelled: a run id of one is `invalid_request` with `details.reason` `integration_run`, and `task` and `all` leave them out.
#[utoipa::path(
    post,
    path = "/api/v1/projects/{slug}/check-runs/cancel",
    operation_id = "cancel_check_runs",
    params(
        ("slug" = String, Path, description = "The project slug"),
    ),
    request_body = CancelCheckRunsBody,
    responses(
        (status = 200, description = "The cancelled runs", body = CancelledCheckRuns),
        (status = 400, description = "`invalid_request`: not exactly one of `run`, `task` and `all`, or `details.reason` `integration_run`; or `invalid_id`", body = ErrorEnvelope),
        (status = 401, description = "`human_name_required`", body = ErrorEnvelope),
        (status = 404, description = "`check_run_not_found`, `task_not_found` or `project_not_found`", body = ErrorEnvelope),
        (status = 409, description = "`check_run_ended`: the run ended before the cancel", body = ErrorEnvelope),
        (status = 503, description = "The project failed to open", body = ErrorEnvelope),
        (status = 500, description = "Internal error", body = ErrorEnvelope),
    )
)]
pub async fn cancel_check_runs(
    State(state): State<AppState>,
    human: Human,
    project: Project,
    ApiJson(body): ApiJson<CancelCheckRunsBody>,
) -> Result<Json<CancelledCheckRuns>, ApiError> {
    let target = match (body.run.as_deref(), body.task.as_deref(), body.all) {
        (Some(run), None, false) => CancelTarget::Run(id::<CheckRunId>(run)?),
        (None, Some(task), false) => CancelTarget::Task(id::<TaskId>(task)?),
        (None, None, true) => CancelTarget::All,
        _ => {
            return Err(ApiError::invalid_request(
                "give exactly one of run, task and all",
            ));
        }
    };
    let cancelled = service(&state, &project)
        .cancel_check_runs(&human.actor(), target)
        .await?;
    Ok(Json(CancelledCheckRuns {
        cancelled: cancelled.iter().map(ToString::to_string).collect(),
    }))
}

/// The ignored files of fold's check directory to remove.
#[derive(Debug, Default, Deserialize, ToSchema)]
#[serde(deny_unknown_fields)]
pub struct CleanCheckDirectoryBody {
    /// 1 to 100 ignored files or folders, each relative to the project folder, such as `node_modules`. Leave it out to remove every ignored file.
    #[serde(default)]
    #[schema(example = json!(["node_modules"]))]
    pub paths: Option<Vec<String>>,
}

/// What a clean of fold's check directory removed.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, ToSchema)]
pub struct CleanedCheckDirectory {
    /// The removed paths in path order, at most 200; a folder ends with `/` and counts once.
    #[schema(example = json!(["node_modules/"]))]
    pub removed: Vec<String>,
    /// The number of all removed paths.
    pub count: usize,
    /// After a clean of every ignored file, the venvs and symbolic links left in the directory that the daemon's user cannot read through, in path order, at most 200; a setup run as that user fails on them. Empty after a clean of named paths.
    pub unreadable: Vec<UnreadableCheckPath>,
    /// The number of all unreadable paths found.
    pub unreadable_count: usize,
}

/// A path of fold's check directory that the daemon's user cannot read through.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, ToSchema)]
pub struct UnreadableCheckPath {
    /// The path relative to the check directory; a folder ends with `/`.
    #[schema(example = "services/api/.venv/bin/python")]
    pub path: String,
    /// The target the symbolic link names; null for a venv folder or file that cannot be read itself.
    pub target: Option<String>,
}

impl From<CleanedCheckDir> for CleanedCheckDirectory {
    fn from(cleaned: CleanedCheckDir) -> Self {
        Self {
            removed: cleaned.removed,
            count: cleaned.count,
            unreadable: cleaned
                .unreadable
                .into_iter()
                .map(|found| UnreadableCheckPath {
                    path: found.path,
                    target: found.target,
                })
                .collect(),
            unreadable_count: cleaned.unreadable_count,
        }
    }
}

/// A named human removes the ignored files of fold's check directory `.fold/checks/main`, where the integration checks run, such as a stale `node_modules` that breaks them: every ignored file, or only the given paths. Main's tracked files stay, and the next integration's setup installs again what its checks need. A clean of every ignored file also lists the venvs and symbolic links that stay and that the daemon's user cannot read through. The clean lets the automatic integration try again a version whose integration setup failed once.
#[utoipa::path(
    post,
    path = "/api/v1/projects/{slug}/check-directory/clean",
    operation_id = "clean_check_directory",
    params(
        ("slug" = String, Path, description = "The project slug"),
    ),
    request_body = CleanCheckDirectoryBody,
    responses(
        (status = 200, description = "The removed paths and, after a clean of every ignored file, the unreadable venvs and links that stay", body = CleanedCheckDirectory),
        (status = 400, description = "`invalid_request`: no 1 to 100 valid paths, or `details.reason` `not_ignored` for a path that is not ignored there", body = ErrorEnvelope),
        (status = 401, description = "`human_name_required`", body = ErrorEnvelope),
        (status = 404, description = "`project_not_found`", body = ErrorEnvelope),
        (status = 409, description = "`checks_running` with `details.reason` `check_dir_busy`: a run uses the directory now", body = ErrorEnvelope),
        (status = 503, description = "The project failed to open", body = ErrorEnvelope),
        (status = 500, description = "`workspace_io`: a removal failed part way; `details.path` names the path and `details.removed` how many paths went before it", body = ErrorEnvelope),
    )
)]
pub async fn clean_check_directory(
    State(state): State<AppState>,
    human: Human,
    project: Project,
    ApiJson(body): ApiJson<CleanCheckDirectoryBody>,
) -> Result<Json<CleanedCheckDirectory>, ApiError> {
    let cleaned = service(&state, &project)
        .clean_check_dir(&human.actor(), body.paths)
        .await?;
    Ok(Json(cleaned.into()))
}

/// The window of the flaky checks.
#[derive(Debug, Deserialize, IntoParams)]
#[into_params(parameter_in = Query)]
pub struct FlakyChecksQuery {
    /// The number of days back from now, 1 to 365; 14 when left out.
    #[serde(default)]
    pub days: Option<u32>,
}

/// One check whose failures a later pass of the same check on the same tree made flaky.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, ToSchema)]
pub struct FlakyCheck {
    /// The check's name in fold-checks.toml.
    #[schema(example = "test")]
    pub check: String,
    /// The number of its flaky failures in the window.
    pub count: u32,
    /// The runs of those failures, oldest first.
    #[schema(example = json!(["cr-4", "cr-9"]))]
    pub runs: Vec<String>,
}

/// The flaky checks of a window.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, ToSchema)]
pub struct FlakyChecks {
    /// The window in days.
    pub days: u32,
    /// The most flaky failures first, then by name; empty when no check failed flakily.
    pub checks: Vec<FlakyCheck>,
}

impl From<FlakyCheckRow> for FlakyCheck {
    fn from(row: FlakyCheckRow) -> Self {
        Self {
            check: row.check,
            count: row.count,
            runs: row.runs.iter().map(ToString::to_string).collect(),
        }
    }
}

/// The checks of the project that failed and later passed on the same tree, by the number of such flaky failures in the runs of the last `days` days.
#[utoipa::path(
    get,
    path = "/api/v1/projects/{slug}/checks/flaky",
    operation_id = "list_flaky_checks",
    params(
        ("slug" = String, Path, description = "The project slug"),
        FlakyChecksQuery,
    ),
    responses(
        (status = 200, description = "The flaky checks", body = FlakyChecks),
        (status = 400, description = "`invalid_request`: days is not 1 to 365", body = ErrorEnvelope),
        (status = 404, description = "`project_not_found`", body = ErrorEnvelope),
        (status = 503, description = "The project failed to open", body = ErrorEnvelope),
        (status = 500, description = "Internal error", body = ErrorEnvelope),
    )
)]
pub async fn list_flaky_checks(
    State(state): State<AppState>,
    project: Project,
    ApiQuery(query): ApiQuery<FlakyChecksQuery>,
) -> Result<Json<FlakyChecks>, ApiError> {
    let days = query.days.unwrap_or(FLAKY_DAYS_DEFAULT);
    let checks = service(&state, &project).flaky_checks(days).await?;
    Ok(Json(FlakyChecks {
        days,
        checks: checks.into_iter().map(FlakyCheck::from).collect(),
    }))
}
