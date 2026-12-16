use std::collections::BTreeMap;
use std::fmt::Write as _;
use std::fs::File;
use std::io::{self, BufReader, Write};
use std::num::NonZeroU32;
use std::path::{Path, PathBuf};

use clap::{Args, Subcommand};
use fold_core::tasks::goals::{CriterionDraft, GoalDecision, GoalDraft, MilestoneDraft, Object};
use fold_core::{
    CheckRunId, FoldError, GoalId, MilestoneId, RequestId, RevisionId, TaskId, Timestamp, codes,
};
use fold_daemon::services::tasks::{GoalEvidenceView, GoalProgress};
use hyper::Method;
use serde::de::DeserializeOwned;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

use super::remote::{RemoteError, refusal, request_project_with};
use crate::output::{self, Item, escape_control};

#[derive(Args, Debug)]
pub struct GoalArgs {
    #[command(subcommand)]
    command: GoalCommand,
    #[command(flatten)]
    options: Options,
}

#[derive(Subcommand, Debug)]
enum GoalCommand {
    /// Save a new goal draft from JSON with request_key, expected_goal_version (0) and draft
    New(Input),
    /// Save a full replacement draft from JSON, with a new request_key and the expected_goal_version you read
    Revise {
        /// The goal to revise, such as G-1
        goal: GoalId,
        #[command(flatten)]
        input: Input,
    },
    /// Submit the exact latest draft for a human decision
    Submit(ReviewTarget),
    /// Activate a submitted goal version without approving any milestone plan
    Approve {
        #[command(flatten)]
        target: ReviewTarget,
        /// Record an explanation with the approval
        #[arg(long)]
        reason: Option<String>,
    },
    /// Return a submitted version for revision, explaining what must change
    Return {
        #[command(flatten)]
        target: ReviewTarget,
        /// What must change in the replacement draft
        #[arg(long)]
        reason: String,
    },
    /// Show a goal version with its review, criteria and milestone outline
    Show {
        /// The goal to read, such as G-1
        goal: GoalId,
        /// Read this exact version instead of the latest
        #[arg(long, value_name = "N")]
        version: Option<NonZeroU32>,
    },
    /// Inspect current verification, evidence history and any past achievement
    Progress {
        /// The goal to inspect, such as G-1
        goal: GoalId,
        /// Inspect this exact version instead of the latest
        #[arg(long, value_name = "N")]
        version: Option<NonZeroU32>,
    },
    /// Link a check or flow, attest personally, report a regression or invalidate a link
    Evidence(EvidenceArgs),
    /// List the latest version and review status of each goal in goal number order
    List {
        /// Continue after this goal, such as G-25
        #[arg(long, value_name = "GOAL")]
        after: Option<GoalId>,
        /// Number of goals per page, capped at 100
        #[arg(long, value_name = "N", default_value = "25")]
        limit: NonZeroU32,
    },
}

#[derive(Args, Debug, Serialize)]
#[command(group(clap::ArgGroup::new("source").required(true).args(["check", "origin", "passed", "regression", "invalidate"])))]
struct EvidenceArgs {
    /// The goal to update, such as G-1
    #[serde(skip)]
    goal: GoalId,
    /// The active approved version you inspected
    #[arg(long, value_name = "N")]
    #[serde(rename = "expected_goal_version")]
    version: NonZeroU32,
    /// Criterion key from this version, such as C1
    #[arg(long, value_name = "KEY", value_parser = criterion_key)]
    #[serde(skip)]
    criterion: String,
    /// Copy the scope from this criterion in the progress report you inspected
    #[arg(long, value_name = "SCOPE", allow_hyphen_values = true)]
    expected_scope: String,
    /// Unique retry key; reuse only for this identical command
    #[arg(long, value_name = "KEY")]
    request_key: String,
    /// Why the result applies to this criterion or why it no longer applies (1–1000 characters)
    #[arg(long)]
    note: String,
    /// Refuse if the signed-in person differs from this name
    #[arg(long, value_name = "NAME")]
    expected_human: Option<String>,
    /// Task covered by the check or flow, such as T-1
    #[arg(long, conflicts_with_all = ["passed", "regression", "invalidate"])]
    task: Option<TaskId>,
    /// Integration check run, such as cr-1
    #[arg(long, requires = "task")]
    check: Option<CheckRunId>,
    /// Exact origin of the recorded flow test
    #[arg(long, requires = "task", allow_hyphen_values = true)]
    origin: Option<String>,
    /// Current head inspected for a human attestation or regression, such as r7
    #[arg(long, conflicts_with_all = ["check", "origin", "invalidate"])]
    revision: Option<RevisionId>,
    /// Personally attest that the human criterion passed or failed
    #[arg(long, requires = "revision", action = clap::ArgAction::Set)]
    passed: Option<bool>,
    /// Corrective request for a regression, such as RQ-1
    #[arg(long, requires = "revision")]
    regression: Option<RequestId>,
    /// Number of the latest evidence association to invalidate
    #[arg(long, value_name = "N")]
    invalidate: Option<NonZeroU32>,
}

fn criterion_key(key: &str) -> Result<String, &'static str> {
    if key.len() <= 64
        && key.as_bytes().first().is_some_and(u8::is_ascii_alphabetic)
        && key
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_'))
    {
        Ok(key.to_owned())
    } else {
        Err("use a criterion key from the goal, such as C1")
    }
}

#[derive(Args, Debug)]
struct ReviewTarget {
    /// The goal to review, such as G-1
    goal: GoalId,
    /// The exact version you inspected with `fld goal show`
    #[arg(long, value_name = "N")]
    version: NonZeroU32,
    /// Retry key; defaults to a stable key for this goal, version and action
    #[arg(long, value_name = "KEY")]
    request_key: Option<String>,
}

impl ReviewTarget {
    fn send(
        &self,
        options: &Options,
        decision: Option<(GoalDecision, Option<&str>)>,
        out: &mut impl Write,
    ) -> Result<(), RemoteError> {
        let goal = self.goal;
        let version = self.version;
        let action = decision.map_or("submit", |(action, _)| action.as_str());
        let (endpoint, mut body) = match decision {
            Some((action, reason)) => ("decision", json!({"action": action, "reason": reason})),
            None => ("submit", json!({})),
        };
        body["request_key"] = self.request_key.as_deref().map_or_else(
            || Value::String(format!("fld:{goal}:v{version}:{action}")),
            Value::from,
        );
        options.request(
            &format!("goals/{goal}/versions/{version}/{endpoint}"),
            Some(&body),
            out,
            goal_lines,
        )
    }
}

#[derive(Args, Debug)]
struct Input {
    /// Read the complete JSON request from FILE, or - for standard input
    #[arg(long, value_name = "FILE", default_value = "-")]
    file: PathBuf,
}

#[derive(Args, Debug)]
pub struct MilestoneArgs {
    #[command(subcommand)]
    command: MilestoneCommand,
    #[command(flatten)]
    options: Options,
}

#[derive(Subcommand, Debug)]
enum MilestoneCommand {
    /// Show a milestone and its criteria in the latest goal version that included it
    Show {
        /// The milestone to read, such as MS-1
        milestone: MilestoneId,
    },
}

#[derive(Args, Debug)]
pub(super) struct Options {
    /// Print the daemon's answer as JSON
    #[arg(long, global = true)]
    pub(super) json: bool,
    /// Unix socket of the daemon; overrides daemon.toml (default $XDG_RUNTIME_DIR/fold/fold.sock)
    #[arg(long, global = true)]
    pub(super) socket: Option<PathBuf>,
    /// The project directory or a directory inside it; defaults to the current directory
    #[arg(long, value_name = "DIR", global = true)]
    pub(super) project: Option<PathBuf>,
}

#[derive(Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
struct DraftRequest {
    request_key: String,
    expected_goal_version: u32,
    draft: Object<GoalDraft>,
}

impl Input {
    fn body(&self) -> Result<Value, RemoteError> {
        let stdin = self.file == Path::new("-");
        let request: Object<DraftRequest> = if stdin {
            serde_json::from_reader(io::stdin().lock())
        } else {
            let file = File::open(&self.file).map_err(|error| {
                FoldError::new(
                    codes::INVALID_PATH,
                    format!(
                        "cannot open {}: {error}",
                        escape_control(&self.file.to_string_lossy())
                    ),
                )
            })?;
            serde_json::from_reader(BufReader::new(file))
        }
        .map_err(|error| {
            let source = if stdin {
                "standard input".to_owned()
            } else {
                escape_control(&self.file.to_string_lossy())
            };
            FoldError::new(
                codes::INVALID_REQUEST,
                format!(
                    "cannot read goal JSON from {source}: {}",
                    escape_control(&error.to_string())
                ),
            )
            .with_hint("provide request_key, expected_goal_version and the complete draft")
        })?;
        serde_json::to_value(request)
            .map_err(|error| FoldError::new(codes::INVALID_REQUEST, error.to_string()).into())
    }
}

impl Options {
    pub(super) fn with_paths(&self, mut command: String) -> String {
        for (flag, path) in [(" --project ", &self.project), (" --socket ", &self.socket)] {
            if let Some(path) = path {
                command.push_str(flag);
                command.push_str(&output::shell_quote(path));
            }
        }
        command
    }

    pub(super) fn request<T: DeserializeOwned>(
        &self,
        action: &str,
        body: Option<&Value>,
        out: &mut impl Write,
        human: impl FnOnce(T) -> Result<Vec<String>, RemoteError>,
    ) -> Result<(), RemoteError> {
        let method = if body.is_some() {
            Method::POST
        } else {
            Method::GET
        };
        let response = request_project_with(
            self.socket.as_deref(),
            self.project.as_deref(),
            method,
            action,
            body,
        )?;
        refusal(&response)?;
        if self.json {
            writeln!(out, "{:#}", response.body)?;
        } else {
            let answer = serde_json::from_value(response.body).map_err(|_| RemoteError::Answer)?;
            for line in human(answer)? {
                output::line(out, &line)?;
            }
        }
        Ok(())
    }
}

impl GoalArgs {
    pub(crate) fn project(&self) -> Option<&Path> {
        self.options.project.as_deref()
    }

    pub(crate) fn run(&self, out: &mut impl Write) -> Result<(), RemoteError> {
        match &self.command {
            GoalCommand::New(input) => {
                self.options
                    .request("goals", Some(&input.body()?), out, goal_lines)
            }
            GoalCommand::Revise { goal, input } => self.options.request(
                &format!("goals/{goal}/versions"),
                Some(&input.body()?),
                out,
                goal_lines,
            ),
            GoalCommand::Submit(target) => target.send(&self.options, None, out),
            GoalCommand::Approve { target, reason } => target.send(
                &self.options,
                Some((GoalDecision::Approve, reason.as_deref())),
                out,
            ),
            GoalCommand::Return { target, reason } => target.send(
                &self.options,
                Some((GoalDecision::Return, Some(reason))),
                out,
            ),
            GoalCommand::Show { goal, version } => {
                let action = match version {
                    Some(version) => format!("goals/{goal}?version={version}"),
                    None => format!("goals/{goal}"),
                };
                self.options.request(&action, None, out, goal_lines)
            }
            GoalCommand::Progress { goal, version } => {
                let action = match version {
                    Some(version) => format!("goals/{goal}/progress?version={version}"),
                    None => format!("goals/{goal}/progress"),
                };
                self.options.request(&action, None, out, progress_lines)
            }
            GoalCommand::Evidence(input) => self.options.request(
                &format!("goals/{}/criteria/{}/evidence", input.goal, input.criterion),
                Some(&json!(input)),
                out,
                progress_lines,
            ),
            GoalCommand::List { after, limit } => {
                let action = match after {
                    Some(after) => format!("goals?after={after}&limit={limit}"),
                    None => format!("goals?limit={limit}"),
                };
                self.options.request(&action, None, out, |page: GoalPage| {
                    let mut lines: Vec<_> = page.goals.iter().map(GoalSummary::headline).collect();
                    if lines.is_empty() {
                        lines.push("No goals on this page".to_owned());
                    }
                    if let Some(next) = page.next {
                        lines.push(self.options.with_paths(format!(
                            "more: fld goal list --after {next} --limit {limit}"
                        )));
                    }
                    Ok(lines)
                })
            }
        }
    }
}

impl MilestoneArgs {
    pub(crate) fn project(&self) -> Option<&Path> {
        self.options.project.as_deref()
    }

    pub(crate) fn run(&self, out: &mut impl Write) -> Result<(), RemoteError> {
        let MilestoneCommand::Show { milestone } = self.command;
        self.options.request(
            &format!("milestones/{milestone}"),
            None,
            out,
            |version: GoalVersion| {
                let outline = version
                    .draft
                    .milestones
                    .iter()
                    .find(|m| version.milestone_ids.get(&m.key) == Some(&milestone))
                    .ok_or(RemoteError::Answer)?;
                let mut item = version.milestone(outline)?;
                item.detail(version.summary.headline());
                for criterion in &version.draft.criteria {
                    if outline.criteria.contains(&criterion.key) {
                        show_criterion(&mut item, criterion);
                    }
                }
                Ok(output::items(vec![item]))
            },
        )
    }
}

fn evidence_source(entry: &GoalEvidenceView) -> Result<String, RemoteError> {
    if let Some(number) = entry.invalidates {
        return Ok(format!("invalidated #{number}"));
    }
    if let Some(request) = &entry.regression {
        return Ok(format!("regression {}", escape_control(request)));
    }
    let verdict = if entry.passed { "passed" } else { "failed" };
    match (&entry.task, &entry.check, &entry.origin) {
        (Some(task), Some(run), None) => Ok(format!(
            "{} check {} {verdict}",
            escape_control(task),
            escape_control(run)
        )),
        (Some(task), None, Some(origin)) => Ok(format!(
            "{} flow {} {verdict}",
            escape_control(task),
            escape_control(origin)
        )),
        (None, None, None) => Ok(format!("attestation {verdict}")),
        _ => Err(RemoteError::Answer),
    }
}

fn progress_lines(progress: GoalProgress) -> Result<Vec<String>, RemoteError> {
    let time = |millis| {
        Timestamp::from_millis(millis)
            .map(output::local_time)
            .map_err(|_| RemoteError::Answer)
    };
    let mut goal = Item::new(format!(
        "{} v{}  {} · {} · head {} · {}/{} required verified",
        escape_control(&progress.goal),
        progress.version,
        if progress.active {
            "active"
        } else {
            "inactive"
        },
        escape_control(&progress.health),
        escape_control(&progress.head),
        progress.verified,
        progress.required,
    ));
    if let (Some(revision), Some(at)) = (progress.achieved_revision, progress.achieved_at) {
        goal.detail(format_args!(
            "achieved at {} · {}",
            escape_control(&revision),
            time(at)?
        ));
    }
    goal.detail(format_args!("next: {}", escape_control(&progress.next)));
    let mut items = vec![goal];
    for milestone in progress.milestones {
        let mut item = Item::new(format!(
            "{} ({})  {}",
            escape_control(&milestone.id),
            escape_control(&milestone.key),
            escape_control(&milestone.state)
        ));
        if !milestone.tasks.is_empty() {
            item.detail(format_args!(
                "tasks: {}",
                escape_control(&milestone.tasks.join(", "))
            ));
        }
        if !milestone.missing.is_empty() {
            item.detail(format_args!(
                "missing: {}",
                escape_control(&milestone.missing.join(", "))
            ));
        }
        items.push(item);
    }
    for criterion in progress.criteria {
        let mut item = Item::new(format!(
            "{} ({}, {})  {}",
            escape_control(&criterion.key),
            if criterion.required {
                "required"
            } else {
                "optional"
            },
            escape_control(&criterion.proof),
            escape_control(&criterion.state),
        ));
        item.detail(format_args!("scope: {}", escape_control(&criterion.scope)));
        for entry in criterion.history {
            item.detail(format_args!(
                "#{} {} at {} by {} · {}{}",
                entry.number,
                evidence_source(&entry)?,
                escape_control(&entry.revision),
                output::person(&escape_control(&entry.actor)),
                time(entry.created_at)?,
                if entry.used_for_achievement {
                    " · used for achievement"
                } else {
                    ""
                },
            ));
            item.deeper(escape_control(&entry.note));
        }
        items.push(item);
    }
    Ok(output::items(items))
}

#[derive(Deserialize)]
struct GoalPage {
    goals: Vec<GoalSummary>,
    next: Option<GoalId>,
}

#[derive(Deserialize)]
struct GoalSummary {
    goal: GoalId,
    version: u32,
    owner: String,
    outcome: String,
    created_by: String,
    created_at: Timestamp,
    review: GoalReview,
}

#[derive(Deserialize)]
struct GoalReview {
    active_version: Option<u32>,
    submitted_by: Option<String>,
    submitted_at: Option<Timestamp>,
    decision: Option<GoalDecision>,
    decided_by: Option<String>,
    decided_at: Option<Timestamp>,
    reason: Option<String>,
}

impl GoalReview {
    fn state(&self) -> &'static str {
        match self.decision {
            Some(GoalDecision::Approve) => "approved",
            Some(GoalDecision::Return) => "returned",
            None if self.submitted_by.is_some() => "submitted",
            None => "draft",
        }
    }

    fn details(&self, goal: &mut Item) {
        if let (Some(actor), Some(at)) = (&self.submitted_by, self.submitted_at) {
            goal.detail(format_args!(
                "submitted by {} · {}",
                output::person(&escape_control(actor)),
                output::local_time(at)
            ));
        }
        if let (Some(actor), Some(at)) = (&self.decided_by, self.decided_at) {
            goal.detail(format_args!(
                "{} by {} · {}",
                self.state(),
                output::person(&escape_control(actor)),
                output::local_time(at)
            ));
        }
        if let Some(reason) = &self.reason {
            goal.detail(format_args!("reason: {}", escape_control(reason)));
        }
    }
}

impl GoalSummary {
    fn headline(&self) -> String {
        let mut line = format!(
            "{} v{}  {} · {}",
            self.goal,
            self.version,
            escape_control(&self.outcome),
            self.review.state()
        );
        if let Some(active) = self.review.active_version {
            let _ = write!(line, " · active v{active}");
        }
        line
    }
}

#[derive(Deserialize)]
struct GoalVersion {
    summary: GoalSummary,
    draft: GoalDraft,
    milestone_ids: BTreeMap<String, MilestoneId>,
}

impl GoalVersion {
    fn milestone(&self, outline: &MilestoneDraft) -> Result<Item, RemoteError> {
        let id = |key: &str| self.milestone_ids.get(key).ok_or(RemoteError::Answer);
        let mut item = Item::new(format!(
            "{} ({})  {}",
            id(&outline.key)?,
            escape_control(&outline.key),
            escape_control(&outline.outcome)
        ));
        if !outline.criteria.is_empty() {
            item.detail(format_args!(
                "criteria: {}",
                escape_control(&outline.criteria.join(", "))
            ));
        }
        for key in &outline.needs {
            item.detail(format_args!("needs {} ({})", id(key)?, escape_control(key)));
        }
        Ok(item)
    }
}

fn show_criterion(item: &mut Item, criterion: &CriterionDraft) {
    let requirement = if criterion.required {
        "required"
    } else {
        "optional"
    };
    let proof = criterion.proof;
    item.detail(format_args!(
        "{} ({requirement}, {proof}): {}",
        escape_control(&criterion.key),
        escape_control(&criterion.expect)
    ));
    if !criterion.target.is_empty() {
        item.deeper(format_args!(
            "target: {}",
            escape_control(&criterion.target)
        ));
    }
}

fn goal_lines(version: GoalVersion) -> Result<Vec<String>, RemoteError> {
    let summary = &version.summary;
    let mut goal = Item::new(summary.headline());
    goal.detail(format_args!(
        "draft by {} · {} · owner {}",
        output::person(&escape_control(&summary.created_by)),
        output::local_time(summary.created_at),
        output::person(&escape_control(&summary.owner)),
    ));
    summary.review.details(&mut goal);
    let draft = &version.draft;
    if !draft.rationale.is_empty() {
        goal.detail(format_args!("why: {}", escape_control(&draft.rationale)));
    }
    for constraint in &draft.constraints {
        goal.detail(format_args!("constraint: {}", escape_control(constraint)));
    }
    for exclusion in &draft.exclusions {
        goal.detail(format_args!("excluded: {}", escape_control(exclusion)));
    }
    if draft.criteria.is_empty() {
        goal.detail("No criteria defined");
    }
    for criterion in &draft.criteria {
        show_criterion(&mut goal, criterion);
    }
    if draft.milestones.is_empty() {
        goal.detail("No milestones defined");
    }
    let mut items = vec![goal];
    for outline in &draft.milestones {
        items.push(version.milestone(outline)?);
    }
    Ok(output::items(items))
}
