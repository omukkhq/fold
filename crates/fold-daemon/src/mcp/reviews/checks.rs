use fold_core::reviews::checks::{Purpose, RunState, Stage};
use fold_core::{Actor, CheckRunId, FoldError, codes};
use rmcp::handler::server::common::schema_for_type;
use rmcp::model::{JsonObject, Tool};
use rmcp::schemars::JsonSchema;
use serde::Deserialize;
use serde_json::{Value, json};

use super::super::error::from_review;
use super::super::{full_detail, parse};
use super::{id, task_id, version};
use crate::services::reviews::ReviewService;
use crate::services::reviews::checks::{
    BUILD_SLOT, CancelCause, CancelTarget, CheckRunView, FLAKY_DAYS_DEFAULT, ListedRun, LogLines,
    LogQuery, QueueKind, QueuedRun, QueuedRunSubject, QueuedWait, RUN_SLOT, RunFilter, Started,
    log_tail,
};

pub const RUN_CHECKS: &str = "run_checks";
pub const GET_CHECK_RUN: &str = "get_check_run";
pub const CANCEL_CHECK_RUN: &str = "cancel_check_run";
pub const LIST_FLAKY_CHECKS: &str = "list_flaky_checks";
pub const LIST_CHECK_RUNS: &str = "list_check_runs";
pub const CLEAN_CHECK_DIR: &str = "clean_check_dir";

/// The most lines of a failed result's log that `get_check_run` returns with `detail: full`.
const RESULT_TAIL_LINES: usize = 200;

/// The most characters of a failed result's log that `get_check_run` returns with `detail: full`.
const RESULT_TAIL_CHARS: usize = 20_000;

/// The most lines of a failed result's log in the short form: the end of a compiler or test report, where the cause is.
const SHORT_TAIL_LINES: usize = 60;

/// The most characters of a failed result's log in the short form, so a red run with several failed checks stays a few thousand characters.
const SHORT_TAIL_CHARS: usize = 3_000;

#[derive(Debug, Deserialize, JsonSchema)]
#[schemars(crate = "rmcp::schemars")]
pub struct RunChecksInput {
    /// The task, such as T-12, whose active task workspace you own. fold checks the workspace's recorded files there.
    pub task: String,
}

#[derive(Debug, Deserialize, JsonSchema)]
#[schemars(crate = "rmcp::schemars")]
pub struct GetCheckRunInput {
    /// The check run, such as cr-4, from run_checks, list_check_runs, a result message or get_proposal.
    pub run: String,
    /// full lists every command of the run, and gives each failed one the last 200 lines (at most 20000 characters) of its log. Leave it out for the short form: only the failed commands, each with the last 60 lines (at most 3000 characters) of its log, and not_shown, the number of the other commands.
    #[serde(default)]
    pub detail: Option<String>,
    /// The command whose whole log to read, a check's name or setup, such as test. With it the result has log: the lines from, to and pattern select. Leave it out for no log lines.
    #[serde(default)]
    pub check: Option<String>,
    /// The first line of check's log to read, from 1. Leave it out for line 1.
    #[serde(default)]
    pub from: Option<u64>,
    /// The last line of check's log to read. Leave it out for 200 lines from from, or for the end of the log with a pattern.
    #[serde(default)]
    pub to: Option<u64>,
    /// A literal text, not a regular expression, that each given line of check's log contains, case-sensitive, such as error[. The result gives the first 100 such lines from from to to and matches, their number.
    #[serde(default)]
    pub pattern: Option<String>,
}

#[derive(Debug, Deserialize, JsonSchema)]
#[schemars(crate = "rmcp::schemars")]
pub struct ListFlakyChecksInput {
    /// The window in days back from now, 1 to 365. Leave it out for 14.
    #[serde(default)]
    pub days: Option<u32>,
}

#[derive(Debug, Deserialize, JsonSchema)]
#[schemars(crate = "rmcp::schemars")]
pub struct ListCheckRunsInput {
    /// Only runs in this state: running, passed, failed or stopped. A queued integration has no state, so any state leaves the queued rows out. Leave it out for every state.
    #[serde(default)]
    pub state: Option<String>,
    /// Only runs of this stage: proposal or integration. A queued integration is of stage integration. Leave it out for both.
    #[serde(default)]
    pub stage: Option<String>,
    /// Only runs of this purpose: check, create_proposal, update_proposal, integrate, review_fix or integrate_direct. A queued proposal or batch is integrate, a queued direct change integrate_direct. Leave it out for every purpose.
    #[serde(default)]
    pub purpose: Option<String>,
    /// Only the runs of this task, such as T-12.
    #[serde(default)]
    pub task: Option<String>,
    /// Only the runs of this proposal, such as P-3.
    #[serde(default)]
    pub proposal: Option<String>,
    /// Only the runs of this direct change, such as C-40, as submit_main_change names it.
    #[serde(default)]
    pub changeset: Option<String>,
    /// Only the runs of this review batch, such as rb-2.
    #[serde(default)]
    pub batch: Option<String>,
    /// Only the runs this actor started: a worker name such as daemon-lead, human:<name>, or fold for the automatic integration.
    #[serde(default)]
    pub actor: Option<String>,
    /// Only the runs checked against this revision, such as r17. A queued integration has no base, so a base leaves the queued rows out.
    #[serde(default)]
    pub base: Option<String>,
    /// next_before of the previous page, such as cr-40: only older runs. Leave it out for the first page, the only page with the queued integrations.
    #[serde(default)]
    pub before: Option<String>,
    /// The page size, 1 to 200; a larger limit gives 200. Leave it out for 50.
    #[serde(default)]
    pub limit: Option<u32>,
}

#[derive(Debug, Deserialize, JsonSchema)]
#[schemars(crate = "rmcp::schemars")]
pub struct CancelCheckRunInput {
    /// The running check run to cancel, such as cr-4, from run_checks, list_check_runs, a result message or get_proposal.
    pub run: String,
}

#[derive(Debug, Deserialize, JsonSchema)]
#[schemars(crate = "rmcp::schemars")]
pub struct CleanCheckDirInput {
    /// 1 to 100 ignored files or folders to remove, each relative to the project folder, such as node_modules. Leave it out to remove every ignored file of the check directory.
    #[serde(default)]
    pub paths: Option<Vec<String>>,
}

pub fn tools() -> Vec<Tool> {
    vec![
        Tool::new(
            RUN_CHECKS,
            "Ask fold to run the project's checks from fold-checks.toml (its setup, then the proposal checks whose files match your change) in your task workspace. It returns at once; fold sends the result as a message, a failure with the check names and the end of the log. Wait for checks.finished with wait_for_events, and do not edit the files of the workspace until it comes: the first edit of a tracked file, by you or by a check, stops the run at once with files_changed and the path. checks none means the tree has no fold-checks.toml or no check runs for the change.",
            schema_for_type::<RunChecksInput>(),
        ),
        Tool::new(
            GET_CHECK_RUN,
            "Read one check run: its stage, state and reason, and each command that failed with its outcome, exit code, duration, flaky true when a later run of the same check on the same tree passed, and the end of its log (the last 60 lines, at most 3000 characters), with not_shown counting the other commands; pass detail full for every command and the last 200 lines of each failed log. A running run gives running: the command that runs now with the end of its output so far. Pass check (a check's name or setup) to read that command's whole log, also while it runs: up to 200 lines from from to to, or with pattern the lines that contain that literal text, each with its line number; fold keeps each log up to 4 MiB, the start and the end of a larger one, so the first error of a long log stays; whole false means the run has no log file of it any more, and the lines are those of the stored end. A running run with waiting_for memory holds its permit and waits until the machine has enough free memory to start its commands; with waiting_for check, it waits before the command of waiting_check until fewer runs than that check's max_parallel run it; with waiting_for run_slot, it waits at position (1 is next) until fewer runs of the project than [runs] max_parallel_runs of fold-checks.toml run; with waiting_for build_slot, a command waits for a slot of the machine's build gate, and its timeout starts once it has one.",
            schema_for_type::<GetCheckRunInput>(),
        ),
        Tool::new(
            LIST_CHECK_RUNS,
            "List the project's check runs, newest first: each run with its stage, purpose, state, reason, title (what it checked), started_by, base, its task, proposal and version, changeset or batch, and failed (the commands that failed). Filters narrow the list and combine. The first page also gives queued: the integrations that wait with no run yet, each with its queue (direct for a submitted direct change, manual for an asked integration, automatic for a turn of the automatic integration), position in that queue, wait (next, behind_run with run, behind_queue with ahead, or main_checks_invalid), title and started_by. With more runs, next_before is the before of the next page. Pass changeset C-n to find the integration run of a direct change, and read a run with get_check_run.",
            schema_for_type::<ListCheckRunsInput>(),
        ),
        Tool::new(
            CANCEL_CHECK_RUN,
            "Cancel a running check run: fold ends the process group of its running command, or its wait for memory or a run slot, starts no later check, and ends the run as failed with reason cancelled. The worker that asked for the run gets fold's message as for any end. The worker that asked for the run, the lead of its task's area and the main agent may cancel it; others get check_cancel_denied. A run that ended first gives check_run_ended, and an integration run is not cancelled.",
            schema_for_type::<CancelCheckRunInput>(),
        ),
        Tool::new(
            LIST_FLAKY_CHECKS,
            "List the project's flaky checks: a check whose failure passed in a later run on the same tree, by the number of such failures in the runs of the last days days (14 when left out), the most first, with the failed runs. Read a run with get_check_run, whose results mark each flaky failure. A flaky check gets a create_request to fix its test, not a silent rerun.",
            schema_for_type::<ListFlakyChecksInput>(),
        ),
        Tool::new(
            CLEAN_CHECK_DIR,
            "Remove the ignored files of fold's check directory .fold/checks/main, where the integration checks run, such as a stale node_modules that makes them fail only at integration: every ignored file, or only the given paths. Main's tracked files, fold's .fold folder and the links of the shared paths stay; the next integration's setup installs again what its checks need. Only the main agent, when the user asks, and a human; others get main_agent_required. While an integration's checks or the setup preflight use the directory it is refused with checks_running and removes nothing: try again when they end. A path that is not ignored there is invalid_request with details.reason not_ignored. A removal that fails part way stops with workspace_io, whose details name the path and how many paths were removed before it. Gives the removed paths (a folder with / at its end, at most 200) and count. A clean of every ignored file also gives unreadable: each venv or symbolic link that stays there and that the daemon's user cannot read through (path, and target: the link's target or null), at most 200, with unreadable_count; a setup run as that user fails on them, so fix their owner or mode by hand. After a clean, the automatic integration tries again an approved version whose integration setup failed once.",
            schema_for_type::<CleanCheckDirInput>(),
        ),
    ]
}

/// Runs a check tool. `None` when `tool` is not one.
pub async fn run(
    reviews: &ReviewService,
    tool: &str,
    actor: &Actor,
    arguments: &JsonObject,
) -> Result<Option<Value>, FoldError> {
    let value = match tool {
        RUN_CHECKS => run_checks(reviews, actor, arguments).await?,
        GET_CHECK_RUN => get_check_run(reviews, actor, arguments).await?,
        CANCEL_CHECK_RUN => cancel_check_run(reviews, actor, arguments).await?,
        LIST_FLAKY_CHECKS => list_flaky_checks(reviews, arguments).await?,
        LIST_CHECK_RUNS => list_check_runs(reviews, arguments).await?,
        CLEAN_CHECK_DIR => clean_check_dir(reviews, actor, arguments).await?,
        _ => return Ok(None),
    };
    Ok(Some(value))
}

async fn run_checks(
    reviews: &ReviewService,
    actor: &Actor,
    arguments: &JsonObject,
) -> Result<Value, FoldError> {
    let input: RunChecksInput = parse(arguments)?;
    let task = task_id(&input.task)?;
    let started = reviews.run_checks(actor, task).await.map_err(from_review)?;
    Ok(started_json(task, started))
}

/// What a worker does while its run goes: the first edit of a tracked file stops the run.
pub const EDIT_HINT: &str = "do not edit the files of the workspace until checks.finished: the first edit of a tracked file stops the run with files_changed";

/// The answer of a command that started checks, or found none to run.
pub fn started_json(task: fold_core::TaskId, started: Started) -> Value {
    match started {
        Started::Running { run, workspace, .. } => json!({
            "task": task,
            "workspace": workspace,
            "checks": "running",
            "run": run,
            "hint": EDIT_HINT,
        }),
        Started::NoChecks => json!({"task": task, "checks": "none"}),
    }
}

async fn cancel_check_run(
    reviews: &ReviewService,
    actor: &Actor,
    arguments: &JsonObject,
) -> Result<Value, FoldError> {
    let input: CancelCheckRunInput = parse(arguments)?;
    let run: CheckRunId = id(
        &input.run,
        "pass a check run id such as cr-4; list_check_runs finds a run by task, proposal, changeset or batch, and get_proposal lists the runs of a proposal",
    )?;
    reviews
        .cancel_check_runs(actor, CancelTarget::Run(run))
        .await
        .map_err(from_review)?;
    Ok(json!({"run": run, "state": "failed", "reason": "cancelled"}))
}

async fn clean_check_dir(
    reviews: &ReviewService,
    actor: &Actor,
    arguments: &JsonObject,
) -> Result<Value, FoldError> {
    let input: CleanCheckDirInput = parse(arguments)?;
    let cleaned = reviews
        .clean_check_dir(actor, input.paths)
        .await
        .map_err(from_review)?;
    let unreadable: Vec<Value> = cleaned
        .unreadable
        .iter()
        .map(|found| json!({"path": found.path, "target": found.target}))
        .collect();
    Ok(json!({
        "removed": cleaned.removed,
        "count": cleaned.count,
        "unreadable": unreadable,
        "unreadable_count": cleaned.unreadable_count,
    }))
}

async fn list_flaky_checks(
    reviews: &ReviewService,
    arguments: &JsonObject,
) -> Result<Value, FoldError> {
    let input: ListFlakyChecksInput = parse(arguments)?;
    let days = input.days.unwrap_or(FLAKY_DAYS_DEFAULT);
    let checks = reviews.flaky_checks(days).await.map_err(from_review)?;
    Ok(json!({
        "days": days,
        "checks": checks
            .iter()
            .map(|check| json!({"check": check.check, "count": check.count, "runs": check.runs}))
            .collect::<Vec<_>>(),
    }))
}

/// A name of a run's state, stage or purpose, or `invalid_request` that names the field and its values.
fn name_of<T>(
    field: &str,
    text: Option<&str>,
    parse: fn(&str) -> Option<T>,
    values: &str,
) -> Result<Option<T>, FoldError> {
    text.map(|text| {
        parse(text).ok_or_else(|| {
            FoldError::new(codes::INVALID_REQUEST, format!("unknown {field}"))
                .with_details([("field", json!(field))])
                .with_hint(format!("pass {field} as one of {values}, or leave it out"))
        })
    })
    .transpose()
}

async fn list_check_runs(
    reviews: &ReviewService,
    arguments: &JsonObject,
) -> Result<Value, FoldError> {
    let input: ListCheckRunsInput = parse(arguments)?;
    let hint = "pass ids such as T-12, P-3, C-40, rb-2, r17 and cr-40";
    let filter = RunFilter {
        state: name_of(
            "state",
            input.state.as_deref(),
            RunState::parse,
            "running, passed, failed, stopped",
        )?,
        stage: name_of(
            "stage",
            input.stage.as_deref(),
            Stage::parse,
            "proposal, integration",
        )?,
        purpose: name_of(
            "purpose",
            input.purpose.as_deref(),
            Purpose::parse,
            "check, create_proposal, update_proposal, integrate, review_fix, integrate_direct",
        )?,
        task: input
            .task
            .as_deref()
            .map(|text| id(text, hint))
            .transpose()?,
        proposal: input
            .proposal
            .as_deref()
            .map(|text| id(text, hint))
            .transpose()?,
        changeset: input
            .changeset
            .as_deref()
            .map(|text| id(text, hint))
            .transpose()?,
        batch: input
            .batch
            .as_deref()
            .map(|text| id(text, hint))
            .transpose()?,
        actor: input.actor.as_deref(),
        base: input
            .base
            .as_deref()
            .map(|text| id(text, hint))
            .transpose()?,
    };
    let before: Option<CheckRunId> = input
        .before
        .as_deref()
        .map(|text| id(text, hint))
        .transpose()?;
    let list = reviews
        .list_check_runs(&filter, before, input.limit)
        .await
        .map_err(from_review)?;
    let runs: Vec<Value> = list.runs.iter().map(listed_run_json).collect();
    let queued: Vec<Value> = list.queued.iter().map(queued_run_json).collect();
    let mut value = json!({"runs": runs, "queued": queued});
    if let Some(next) = list.next_before {
        value["next_before"] = json!(next);
    }
    Ok(value)
}

/// One run of `list_check_runs`: its subject's ids only where it has them.
fn listed_run_json(listed: &ListedRun) -> Value {
    let run = &listed.run;
    let mut line = json!({
        "run": run.id,
        "stage": run.stage.as_str(),
        "purpose": run.purpose.as_str(),
        "state": run.state.as_str(),
        "title": listed.title,
        "started_by": run.actor,
        "base": run.base,
        "created_at": run.created_at.as_millis(),
    });
    if let Some(reason) = run.reason {
        line["reason"] = json!(reason.as_str());
    }
    if let Some(at) = run.finished_at {
        line["finished_at"] = json!(at.as_millis());
    }
    if let Some(task) = run.task {
        line["task"] = json!(task);
    }
    if let Some(proposal) = run.proposal {
        line["proposal"] = json!(proposal);
    }
    if let Some(number) = run.version {
        line["version"] = json!(version(number));
    }
    if let Some(changeset) = run.changeset {
        line["changeset"] = json!(changeset);
    }
    if let Some(batch) = run.batch {
        line["batch"] = json!(batch);
    }
    if !listed.failed_checks.is_empty() {
        line["failed"] = json!(listed.failed_checks);
    }
    if let Some(by) = &run.cancelled_by {
        line["cancelled_by"] = json!(by);
    }
    if let Some(cause) = &run.cancel_cause {
        line["cancel_cause"] = json!(cause.as_str());
        if let CancelCause::WorkerStop(worker) = cause {
            line["stopped_worker"] = json!(worker.to_string());
        }
    }
    line
}

/// One queued integration of `list_check_runs`.
fn queued_run_json(queued: &QueuedRun) -> Value {
    let mut line = json!({
        "queue": match queued.queue {
            QueueKind::Manual => "manual",
            QueueKind::Automatic => "automatic",
            QueueKind::Direct => "direct",
        },
        "title": queued.title,
        "started_by": queued.started_by,
        "position": queued.position,
    });
    match &queued.subject {
        QueuedRunSubject::Proposal {
            proposal,
            version: number,
            task,
            ..
        } => {
            line["task"] = json!(task);
            line["proposal"] = json!(proposal);
            line["version"] = json!(version(*number));
        }
        QueuedRunSubject::Batch(batch) => line["batch"] = json!(batch),
        QueuedRunSubject::Changeset(changeset) => line["changeset"] = json!(changeset),
    }
    match queued.wait {
        QueuedWait::Next => line["wait"] = json!("next"),
        QueuedWait::BehindRun(run) => {
            line["wait"] = json!("behind_run");
            line["run"] = json!(run);
        }
        QueuedWait::BehindQueue => line["wait"] = json!("behind_queue"),
        QueuedWait::MainChecksInvalid => line["wait"] = json!("main_checks_invalid"),
    }
    if let Some(ahead) = queued.ahead {
        line["ahead"] = json!(ahead.to_string());
    }
    if let Some(at) = queued.estimated_start {
        line["estimated_start"] = json!(at.as_millis());
    }
    line
}

async fn get_check_run(
    reviews: &ReviewService,
    actor: &Actor,
    arguments: &JsonObject,
) -> Result<Value, FoldError> {
    let input: GetCheckRunInput = parse(arguments)?;
    let run: CheckRunId = id(
        &input.run,
        "pass a check run id such as cr-4; list_check_runs finds a run by task, proposal, changeset or batch, and get_proposal lists the runs of a proposal",
    )?;
    let full = full_detail(
        input.detail.as_deref(),
        "get_check_run",
        "the failed commands only",
    )?;
    let (tail_lines, tail_chars) = if full {
        (RESULT_TAIL_LINES, RESULT_TAIL_CHARS)
    } else {
        (SHORT_TAIL_LINES, SHORT_TAIL_CHARS)
    };
    let query = LogQuery {
        from: input.from,
        to: input.to,
        pattern: input.pattern,
    };
    if input.check.is_none() && query != LogQuery::default() {
        return Err(FoldError::new(
            codes::INVALID_REQUEST,
            "from, to and pattern read the log of one command",
        )
        .with_details([("field", json!("check"))])
        .with_hint(
            "pass check, the name of a check of the run or setup, with from, to or pattern",
        ));
    }
    let view = reviews
        .get_check_run(actor, run, true)
        .await
        .map_err(from_review)?;
    let log = match &input.check {
        Some(check) => Some(
            reviews
                .check_log(&view, check, &query)
                .await
                .map_err(from_review)?,
        ),
        None => None,
    };
    let mut value = run_json(&view);
    value["task"] = json!(view.run.task);
    if let Some(proposal) = view.run.proposal {
        value["proposal"] = json!(proposal);
    }
    value["workspace"] = json!(view.run.workspace);
    let shown: Vec<_> = view
        .results
        .iter()
        .filter(|result| full || result.outcome.is_failure())
        .collect();
    if !full {
        value["not_shown"] = json!(view.results.len() - shown.len());
    }
    value["results"] = json!(
        shown
            .into_iter()
            .map(|result| {
                let mut line = json!({
                    "name": result.check.as_deref().unwrap_or("setup"),
                    "outcome": result.outcome.as_str(),
                    "required": result.required,
                    "exit_code": result.exit_code,
                    "duration_ms": result.duration_ms,
                });
                if view.flaky.contains(&result.position) {
                    line["flaky"] = json!(true);
                }
                if result.outcome.is_failure() {
                    line["log_tail"] = json!(log_tail(&result.log, tail_lines, tail_chars));
                    line["log_bytes"] = json!(result.log_bytes);
                }
                line
            })
            .collect::<Vec<_>>()
    );
    if let Some(running) = &view.running {
        value["running"] = json!({
            "name": running.check.as_deref().unwrap_or("setup"),
            "position": running.position,
            "log_tail": log_tail(&running.log, tail_lines, tail_chars),
            "log_bytes": running.log_bytes,
        });
    }
    if let Some(log) = &log {
        value["log"] = log_json(log);
    }
    Ok(value)
}

/// The lines of one log as `get_check_run` gives them: one text with a number before each line.
fn log_json(log: &LogLines) -> Value {
    let selected = &log.selected;
    let lines: Vec<String> = selected
        .lines
        .iter()
        .map(|(number, line)| format!("{number}: {line}"))
        .collect();
    let mut value = json!({
        "name": log.check.as_deref().unwrap_or("setup"),
        "total_lines": selected.total_lines,
        "lines": lines.join("\n"),
    });
    if !log.whole {
        value["whole"] = json!(false);
    }
    if let Some(matches) = selected.matches {
        value["matches"] = json!(matches);
    }
    if selected.more {
        value["more"] = json!(true);
    }
    value
}

/// One run as `get_proposal` lists it: compact, with the names of the commands that failed.
pub fn run_json(view: &CheckRunView) -> Value {
    let run = &view.run;
    let failed: Vec<&str> = view
        .results
        .iter()
        .filter(|result| result.outcome.is_failure())
        .map(|result| result.check.as_deref().unwrap_or("setup"))
        .collect();
    let mut line = json!({
        "run": run.id,
        "stage": run.stage.as_str(),
        "state": run.state.as_str(),
        "reason": run.reason.map(|reason| reason.as_str()),
        "failed": failed,
    });
    if let Some(number) = run.version {
        line["version"] = json!(version(number));
    }
    if let Some(batch) = run.batch {
        line["batch"] = json!(batch);
    }
    if let Some(changeset) = run.changeset {
        line["purpose"] = json!(run.purpose.as_str());
        line["changeset"] = json!(changeset);
    }
    if let Some(since) = view.waiting_for_memory {
        line["waiting_for"] = json!("memory");
        line["waiting_since"] = json!(since.as_millis());
    }
    if let Some((check, since)) = &view.waiting_for_check {
        line["waiting_for"] = json!("check");
        line["waiting_check"] = json!(check);
        line["waiting_since"] = json!(since.as_millis());
    }
    if let Some(since) = view.waiting_for_build_slot {
        line["waiting_for"] = json!(BUILD_SLOT);
        line["waiting_since"] = json!(since.as_millis());
    }
    if let Some(position) = view.waiting_for_run_slot {
        line["waiting_for"] = json!(RUN_SLOT);
        line["position"] = json!(position);
    }
    line
}
