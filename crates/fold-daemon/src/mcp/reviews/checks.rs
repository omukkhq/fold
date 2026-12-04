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
    BUILD_SLOT, CancelTarget, CheckRunView, FLAKY_DAYS_DEFAULT, LogLines, LogQuery, RUN_SLOT,
    Started, log_tail,
};

pub const RUN_CHECKS: &str = "run_checks";
pub const GET_CHECK_RUN: &str = "get_check_run";
pub const CANCEL_CHECK_RUN: &str = "cancel_check_run";
pub const LIST_FLAKY_CHECKS: &str = "list_flaky_checks";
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
    /// The check run, such as cr-4, from run_checks, a result message or get_proposal.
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
pub struct CancelCheckRunInput {
    /// The running check run to cancel, such as cr-4, from run_checks, a result message or get_proposal.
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
        GET_CHECK_RUN => get_check_run(reviews, arguments).await?,
        CANCEL_CHECK_RUN => cancel_check_run(reviews, actor, arguments).await?,
        LIST_FLAKY_CHECKS => list_flaky_checks(reviews, arguments).await?,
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
        "pass a check run id such as cr-4; get_proposal lists the runs of a proposal",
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

async fn get_check_run(
    reviews: &ReviewService,
    arguments: &JsonObject,
) -> Result<Value, FoldError> {
    let input: GetCheckRunInput = parse(arguments)?;
    let run: CheckRunId = id(
        &input.run,
        "pass a check run id such as cr-4; get_proposal lists the runs of a proposal",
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
        .get_check_run(run, true)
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
