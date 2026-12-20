use std::collections::BTreeMap;
use std::fmt::Write as _;
use std::fs::File;
use std::io::{self, BufReader, Write};
use std::num::NonZeroU32;
use std::path::{Path, PathBuf};

use clap::{Args, Subcommand};
use fold_core::tasks::delegation::Delegation;
use fold_core::tasks::goals::{
    CriterionDraft, GoalDecision, GoalDecisionAction, GoalDraft, MilestoneDraft, Object,
};
use fold_core::{
    CheckRunId, FoldError, GoalId, MilestoneId, RequestId, RevisionId, TaskId, Timestamp, codes,
};
use fold_daemon::http::candidates::{
    GoalHistoryEntry, GoalHistoryKind, GoalHistoryView, MilestoneReplansView, PlanDecisionAction,
    PlanKindView, PlanOperationView, PlanRouteView, ReplanView,
};
use fold_daemon::http::goals::AdoptionPreviewView;
use fold_daemon::http::tasks::TaskStatus;
use fold_daemon::services::tasks::{
    GoalControlOutcome, GoalControlView, GoalEvidenceView, GoalImpactView, GoalProgress,
    TaskTransferView,
};
use hyper::Method;
use serde::de::DeserializeOwned;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

use super::confirm::Consent;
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
    /// Activate a submitted goal version without approving any milestone plan; a version with delegation terms needs --with-delegation or --without-delegation
    Approve {
        #[command(flatten)]
        target: ReviewTarget,
        /// Record an explanation with the approval
        #[arg(long)]
        reason: Option<String>,
        /// Also grant the version's delegation terms, named by the digest `fld goal show` prints
        #[arg(long, value_name = "DIGEST", conflicts_with = "without_delegation")]
        with_delegation: Option<String>,
        /// Approve the version plan by plan and leave its delegation terms ungranted
        #[arg(long)]
        without_delegation: bool,
        /// Grant without asking; only for a script a person set up for this
        #[arg(long, requires = "with_delegation")]
        yes: bool,
    },
    /// Grant or withdraw the delegation of the active approved version
    Delegation {
        #[command(subcommand)]
        command: DelegationCommand,
    },
    /// Make existing tasks a milestone's own: shows the preview of exactly those tasks and asks before it adopts them; their status, claims and history stay
    Adopt(AdoptArgs),
    /// Move an open task from the milestone that owns it to another milestone of an active goal, with the reason: the earlier owner stays in its history, turns already recorded keep their owner, and later turns count for the new milestone
    Transfer(TransferArgs),
    /// Pause a goal: fold starts, restarts and claims none of its work, stages its delegated plans for a person, and stops its task workers with their claims and files kept, so other work takes their places; checks, reviews, integrations and other goals go on
    Pause(ControlTarget),
    /// Resume a paused goal: its stopped task workers wait in the start queue in their old order and run again in their own sessions as places free, and its queued starts are served
    Resume(ControlTarget),
    /// Cancel a goal after showing what it leaves for a person: its task workers stop and its queued starts drop, its open tasks become normal tasks to finish, archive or adopt into another goal, and its proposals, claims and history stay
    Cancel {
        #[command(flatten)]
        target: ControlTarget,
        /// Cancel without asking; only for a script a person set up for this
        #[arg(long)]
        yes: bool,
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
    /// List the goal's versions, decisions, delegation grants and withdrawals, milestone revisions, achievements, regressions and the moves of tasks into or out of its milestones in time order
    History {
        /// The goal, such as G-1
        goal: GoalId,
        /// Continue after this many entries, as the previous page names
        #[arg(long, value_name = "N")]
        after: Option<u32>,
        /// Number of entries per page, capped at 500
        #[arg(long, value_name = "N", default_value = "100")]
        limit: NonZeroU32,
    },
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

#[derive(Subcommand, Debug)]
enum DelegationCommand {
    /// Grant the terms of a version that was approved plan by plan
    Grant {
        /// The goal, such as G-1
        goal: GoalId,
        /// The active approved version
        #[arg(long, value_name = "N")]
        version: NonZeroU32,
        /// The digest `fld goal show` prints for the terms you read
        #[arg(long, value_name = "DIGEST")]
        digest: String,
        /// Grant without asking; only for a script a person set up for this
        #[arg(long)]
        yes: bool,
    },
    /// Withdraw a granted delegation; existing tasks, claims and plans stay as they are
    Revoke {
        /// The goal, such as G-1
        goal: GoalId,
        /// The active approved version
        #[arg(long, value_name = "N")]
        version: NonZeroU32,
        /// Why the delegation ends (1–1000 characters)
        #[arg(long)]
        reason: String,
    },
}

#[derive(Args, Debug)]
struct AdoptArgs {
    /// The milestone of an approved goal the tasks join, such as MS-2
    milestone: MilestoneId,
    /// The tasks to adopt, comma separated, such as T-4,T-9
    #[arg(long, value_name = "TASKS", value_delimiter = ',', required = true)]
    tasks: Vec<TaskId>,
    /// The milestone's published revision you read; the preview prints it
    #[arg(long, value_name = "N")]
    revision: u32,
    /// Why these tasks serve the milestone (1–2000 characters)
    #[arg(long)]
    reason: String,
    /// Print the preview only and adopt nothing
    #[arg(long)]
    preview: bool,
    /// Retry key; defaults to a stable key for this milestone, revision and set of tasks
    #[arg(long, value_name = "KEY")]
    request_key: Option<String>,
    /// Adopt without asking; only for a script a person set up for this
    #[arg(long, conflicts_with = "preview")]
    yes: bool,
}

#[derive(Args, Debug)]
struct TransferArgs {
    /// The open task to move, such as T-4
    task: TaskId,
    /// The milestone the task moves to, such as MS-3
    #[arg(long, value_name = "MILESTONE")]
    to: MilestoneId,
    /// Why the task belongs to that milestone (1–1000 characters)
    #[arg(long)]
    reason: String,
    /// Retry key; defaults to a new key for each run
    #[arg(long, value_name = "KEY")]
    request_key: Option<String>,
}

impl TransferArgs {
    fn body(&self) -> Value {
        let key = self.request_key.clone().unwrap_or_else(|| {
            let now = Timestamp::from_system_time(std::time::SystemTime::now())
                .unwrap_or(Timestamp::EPOCH);
            format!("fld:{}:transfer:{}:{}", self.task, self.to, now.as_millis())
        });
        json!({"task": self.task, "reason": self.reason, "request_key": key})
    }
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
        decision: Option<(GoalDecisionAction, Option<&str>)>,
        out: &mut impl Write,
    ) -> Result<(), RemoteError> {
        let goal = self.goal;
        let version = self.version;
        let action = decision
            .as_ref()
            .map_or("submit", |(action, _)| action.as_str());
        let (endpoint, mut body) = match &decision {
            Some((action, reason)) => {
                let mut body = json!({"action": action.as_str(), "reason": reason});
                if let GoalDecisionAction::ApproveWithDelegation { digest } = action {
                    body["delegation_digest"] = json!(digest);
                }
                ("decision", body)
            }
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
struct ControlTarget {
    /// The goal, such as G-1
    goal: GoalId,
    /// Why, in 1 to 1000 characters
    #[arg(long)]
    reason: String,
    /// Retry key; defaults to a new key for each run
    #[arg(long, value_name = "KEY")]
    request_key: Option<String>,
}

impl ControlTarget {
    fn body(&self, action: &str) -> Value {
        let key = self.request_key.clone().unwrap_or_else(|| {
            let now = Timestamp::from_system_time(std::time::SystemTime::now())
                .unwrap_or(Timestamp::EPOCH);
            format!("fld:{}:{action}:{}", self.goal, now.as_millis())
        });
        json!({"request_key": key, "reason": self.reason})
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
    /// List the published revisions of a milestone with their kind, route, reason, operations and decider
    Replans {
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
        self.request_with(method, action, body, out, human)
    }

    /// [`Options::request`] with the method named.
    pub(super) fn request_with<T: DeserializeOwned>(
        &self,
        method: Method,
        action: &str,
        body: Option<&Value>,
        out: &mut impl Write,
        human: impl FnOnce(T) -> Result<Vec<String>, RemoteError>,
    ) -> Result<(), RemoteError> {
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
            GoalCommand::Approve {
                target,
                reason,
                with_delegation,
                without_delegation,
                yes,
            } => {
                let action = match (with_delegation, without_delegation) {
                    (Some(digest), _) => {
                        let command = format!(
                            "fld goal approve {} --version {} --with-delegation {}",
                            target.goal,
                            target.version,
                            escape_control(digest)
                        );
                        if !self.confirm_grant(
                            target.goal,
                            target.version,
                            digest,
                            &command,
                            *yes,
                            out,
                        )? {
                            return output::line(out, "nothing granted").map_err(Into::into);
                        }
                        GoalDecisionAction::ApproveWithDelegation {
                            digest: digest.clone(),
                        }
                    }
                    (None, true) => GoalDecisionAction::ApproveWithoutDelegation,
                    (None, false) => GoalDecisionAction::Approve,
                };
                target.send(&self.options, Some((action, reason.as_deref())), out)
            }
            GoalCommand::Return { target, reason } => target.send(
                &self.options,
                Some((GoalDecisionAction::Return, Some(reason))),
                out,
            ),
            GoalCommand::Delegation { command } => self.delegation(command, out),
            GoalCommand::Adopt(args) => self.adopt(args, out),
            GoalCommand::Transfer(args) => self.options.request(
                &format!("milestones/{}/transfers", args.to),
                Some(&args.body()),
                out,
                transfer_lines,
            ),
            GoalCommand::Pause(target) => self.options.request(
                &format!("goals/{}/pause", target.goal),
                Some(&target.body("pause")),
                out,
                outcome_lines,
            ),
            GoalCommand::Resume(target) => self.options.request(
                &format!("goals/{}/resume", target.goal),
                Some(&target.body("resume")),
                out,
                outcome_lines,
            ),
            GoalCommand::Cancel { target, yes } => self.cancel(target, *yes, out),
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
            GoalCommand::History { goal, after, limit } => {
                let action = match after {
                    Some(after) => format!("goals/{goal}/history?after={after}&limit={limit}"),
                    None => format!("goals/{goal}/history?limit={limit}"),
                };
                self.options
                    .request(&action, None, out, |page: GoalHistoryView| {
                        let mut lines = history_lines(&page)?;
                        if let Some(next) = page.next {
                            lines.push(self.options.with_paths(format!(
                                "more: fld goal history {goal} --after {next} --limit {limit}"
                            )));
                        }
                        Ok(lines)
                    })
            }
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

impl GoalArgs {
    fn delegation(
        &self,
        command: &DelegationCommand,
        out: &mut impl Write,
    ) -> Result<(), RemoteError> {
        let (goal, version, body) = match command {
            DelegationCommand::Grant {
                goal,
                version,
                digest,
                yes,
            } => {
                let command = format!(
                    "fld goal delegation grant {goal} --version {version} --digest {}",
                    escape_control(digest)
                );
                if !self.confirm_grant(*goal, *version, digest, &command, *yes, out)? {
                    return output::line(out, "nothing granted").map_err(Into::into);
                }
                (
                    goal,
                    version,
                    json!({"action": "grant", "delegation_digest": digest}),
                )
            }
            DelegationCommand::Revoke {
                goal,
                version,
                reason,
            } => (goal, version, json!({"action": "revoke", "reason": reason})),
        };
        self.options.request(
            &format!("goals/{goal}/versions/{version}/delegation"),
            Some(&body),
            out,
            goal_lines,
        )
    }

    /// Shows the impact of the cancellation and asks the person, so a goal is never cancelled from a shell with no terminal, such as an agent's, nor for an impact no one read: the cancellation names the digest of the impact shown.
    fn cancel(
        &self,
        target: &ControlTarget,
        yes: bool,
        out: &mut impl Write,
    ) -> Result<(), RemoteError> {
        let goal = target.goal;
        let response = request_project_with(
            self.options.socket.as_deref(),
            self.options.project.as_deref(),
            Method::GET,
            &format!("goals/{goal}/cancel-preview"),
            None,
        )?;
        refusal(&response)?;
        let impact: GoalImpactView =
            serde_json::from_value(response.body).map_err(|_| RemoteError::Answer)?;
        let Some(digest) = impact.digest.clone() else {
            return Err(FoldError::new(
                codes::INVALID_REQUEST,
                format!("{goal} cannot be cancelled now"),
            )
            .with_hint(format!(
                "run `fld goal progress {goal}` to see whether it is approved, achieved or cancelled already"
            ))
            .into());
        };
        let mut prompt: Box<dyn Write + '_> = if self.options.json {
            Box::new(io::stderr())
        } else {
            Box::new(&mut *out)
        };
        for line in impact_lines(&impact) {
            output::line(&mut prompt, &line)?;
        }
        let command = self.options.with_paths(format!(
            "fld goal cancel {goal} --reason {}",
            output::shell_quote(Path::new(&target.reason))
        ));
        let agreed = Consent::of(yes).ask_because(
            "Cancel this goal? Its workers stop, its queued starts drop, its tasks become normal tasks, and the work above stays for you to dispose of",
            &command,
            "ends the goal for good",
            &mut io::stdin().lock(),
            &mut prompt,
        )?;
        drop(prompt);
        if !agreed {
            return output::line(out, "nothing cancelled").map_err(Into::into);
        }
        let mut body = target.body("cancel");
        body["preview_digest"] = json!(digest);
        self.options.request(
            &format!("goals/{goal}/cancel"),
            Some(&body),
            out,
            outcome_lines,
        )
    }

    /// Shows the terms the digest names and asks the person, so a grant is never given for terms no one read and never from a shell with no terminal, such as an agent's. A digest of other terms is refused before the question.
    fn confirm_grant(
        &self,
        goal: GoalId,
        version: NonZeroU32,
        digest: &str,
        command: &str,
        yes: bool,
        out: &mut impl Write,
    ) -> Result<bool, RemoteError> {
        let response = request_project_with(
            self.options.socket.as_deref(),
            self.options.project.as_deref(),
            Method::GET,
            &format!("goals/{goal}?version={version}"),
            None,
        )?;
        refusal(&response)?;
        let read: GoalVersion =
            serde_json::from_value(response.body).map_err(|_| RemoteError::Answer)?;
        let (Some(terms), Some(state)) = (&read.draft.delegation, &read.delegation) else {
            return Err(FoldError::new(
                codes::INVALID_REQUEST,
                format!("{goal} version {version} proposes no delegation"),
            )
            .with_details([("reason", json!("no_delegation"))])
            .with_hint(format!(
                "approve the goal plan by plan with `fld goal approve {goal} --version {version}`"
            ))
            .into());
        };
        if state.digest != digest {
            return Err(FoldError::new(
                codes::GOAL_VERSION_STALE,
                "the digest does not name the terms of this version",
            )
            .with_details([("reason", json!("delegation_changed"))])
            .with_hint(format!(
                "run `fld goal show {goal} --version {version}` and copy the digest of the terms you read"
            ))
            .into());
        }
        let mut prompt: Box<dyn Write + '_> = if self.options.json {
            Box::new(io::stderr())
        } else {
            Box::new(&mut *out)
        };
        let mut item = Item::new(format!("{goal} v{version} delegation terms"));
        delegation_details(&mut item, terms, state);
        for line in output::items(vec![item]) {
            output::line(&mut prompt, &line)?;
        }
        Consent::of(yes).ask_because(
            "Grant these terms? Main then publishes the plans they cover without asking you",
            command,
            "grants main authority",
            &mut io::stdin().lock(),
            &mut prompt,
        )
    }
}

impl GoalArgs {
    /// Reads the preview of exactly the named tasks, prints it, and adopts them with its digest once the person agrees, so an adoption never covers tasks that changed after the person read them.
    fn adopt(&self, args: &AdoptArgs, out: &mut impl Write) -> Result<(), RemoteError> {
        let read = |action: &str| -> Result<Value, RemoteError> {
            let response = request_project_with(
                self.options.socket.as_deref(),
                self.options.project.as_deref(),
                Method::GET,
                action,
                None,
            )?;
            refusal(&response)?;
            Ok(response.body)
        };
        let milestone = args.milestone;
        let version: GoalVersion =
            serde_json::from_value(read(&format!("milestones/{milestone}"))?)
                .map_err(|_| RemoteError::Answer)?;
        let tasks: Vec<String> = args.tasks.iter().map(ToString::to_string).collect();
        let body = read(&format!(
            "goals/{}/adoption-preview?milestone={milestone}&tasks={}",
            version.summary.goal,
            tasks.join(",")
        ))?;
        let preview: AdoptionPreviewView =
            serde_json::from_value(body.clone()).map_err(|_| RemoteError::Answer)?;
        if args.preview && self.options.json {
            writeln!(out, "{body:#}")?;
            return Ok(());
        }
        let mut prompt: Box<dyn Write + '_> = if self.options.json {
            Box::new(io::stderr())
        } else {
            Box::new(&mut *out)
        };
        for line in adoption_lines(&preview) {
            output::line(&mut prompt, &line)?;
        }
        if args.preview {
            return Ok(());
        }
        let command = format!(
            "fld goal adopt {milestone} --tasks {} --revision {} --reason {}",
            tasks.join(","),
            args.revision,
            output::shell_quote(Path::new(&args.reason))
        );
        let agreed = Consent::of(args.yes).ask_because(
            &format!("Adopt these tasks into {milestone}? It records your approval"),
            &self.options.with_paths(command),
            "records a person's approval",
            &mut io::stdin().lock(),
            &mut prompt,
        )?;
        drop(prompt);
        if !agreed {
            return output::line(out, "nothing adopted").map_err(Into::into);
        }
        let request_key = args.request_key.clone().unwrap_or_else(|| {
            fold_core::tasks::adoption::request_key(milestone, args.revision, &args.tasks)
        });
        let body = json!({
            "tasks": tasks,
            "expected_plan_revision": args.revision,
            "preview_digest": preview.digest,
            "reason": args.reason,
            "request_key": request_key,
        });
        self.options.request(
            &format!("milestones/{milestone}/adoptions"),
            Some(&body),
            out,
            super::plans::plan_lines,
        )
    }
}

/// The preview of the named tasks: the milestone and its revision, then each task with what the person should know before it joins.
fn adoption_lines(preview: &AdoptionPreviewView) -> Vec<String> {
    let mut items = vec![Item::new(format!(
        "Adopt into {} of {} v{} at plan revision {}",
        preview.milestone, preview.goal, preview.goal_version, preview.revision
    ))];
    for task in &preview.tasks {
        let mut item = Item::new(format!(
            "{}  {} · {}",
            task.id,
            escape_control(&task.title),
            status_name(task.status)
        ));
        if let Some(area) = &task.area {
            item.detail(format_args!("area {}", escape_control(area)));
        }
        if let Some(parent) = task.parent {
            item.detail(format_args!("under {parent}"));
        }
        if let Some(owner) = task.milestone {
            item.detail(format_args!("owned by {owner}: cannot be adopted"));
        }
        if task.archived {
            item.detail("archived: cannot be adopted");
        }
        if task.live_claim {
            item.detail("claimed; the claim stays");
        }
        if task.open_proposal {
            item.detail("has an open proposal");
        }
        if task.unowned_cost_micro_usd > 0 {
            item.detail(format_args!(
                "cost so far {}, which keeps no owner; the goal counts it as unattributed",
                super::cost::dollars(task.unowned_cost_micro_usd)
            ));
        }
        items.push(item);
    }
    output::items(items)
}

fn status_name(status: TaskStatus) -> &'static str {
    match status {
        TaskStatus::Backlog => "backlog",
        TaskStatus::Todo => "to do",
        TaskStatus::InProgress => "in progress",
        TaskStatus::Review => "review",
        TaskStatus::Done => "done",
    }
}

impl MilestoneArgs {
    pub(crate) fn project(&self) -> Option<&Path> {
        self.options.project.as_deref()
    }

    pub(crate) fn run(&self, out: &mut impl Write) -> Result<(), RemoteError> {
        let milestone = match self.command {
            MilestoneCommand::Show { milestone } => milestone,
            MilestoneCommand::Replans { milestone } => {
                return self.options.request(
                    &format!("milestones/{milestone}/replans"),
                    None,
                    out,
                    |view: MilestoneReplansView| Ok(replan_lines(&view)),
                );
            }
        };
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

fn control_line(control: &GoalControlView) -> String {
    match (&control.action, &control.by, control.at) {
        (Some(action), Some(by), Some(at)) => {
            let done = match action.as_str() {
                "pause" => "paused",
                "resume" => "resumed",
                _ => "cancelled",
            };
            let at = Timestamp::from_millis(at).map_or_else(|_| at.to_string(), output::local_time);
            format!("{done} by {} · {at}", output::person(&escape_control(by)))
        }
        _ => "never paused or cancelled".to_owned(),
    }
}

fn impact_lines(impact: &GoalImpactView) -> Vec<String> {
    let mut item = Item::new(format!(
        "{} {}",
        escape_control(&impact.goal),
        escape_control(&impact.control.control)
    ));
    item.detail(control_line(&impact.control));
    if let Some(reason) = &impact.control.reason {
        item.detail(format_args!("reason: {}", escape_control(reason)));
    }
    let list = |name: &str, ids: Vec<String>| {
        if ids.is_empty() {
            format!("{name}: none")
        } else {
            format!("{name}: {}", escape_control(&ids.join(", ")))
        }
    };
    item.detail(list("tasks", impact.tasks.clone()));
    item.detail(list("open proposals", impact.proposals.clone()));
    item.detail(list(
        "claims",
        impact
            .claims
            .iter()
            .map(|claim| format!("{} by {}", claim.task, claim.holder))
            .collect(),
    ));
    item.detail(list(
        "queued starts",
        impact
            .queued_starts
            .iter()
            .map(|start| {
                format!(
                    "{} for {}",
                    start.role.replace('_', " "),
                    start.tasks.join(" ")
                )
            })
            .collect(),
    ));
    item.detail(list(
        "workspaces",
        impact
            .workspaces
            .iter()
            .map(|space| format!("{} of {}", space.workspace, space.task))
            .collect(),
    ));
    item.detail(list("task workers", impact.workers.clone()));
    item.detail(list("needed by other work", impact.needed_by.clone()));
    output::items(vec![item])
}

fn transfer_lines(transfer: TaskTransferView) -> Result<Vec<String>, RemoteError> {
    Ok(vec![
        format!(
            "Moved {} from {} to {} of {} v{}",
            transfer.task, transfer.from, transfer.to, transfer.goal, transfer.goal_version
        ),
        format!("Reason: {}", transfer.reason),
        format!(
            "Turns recorded before the move stay with {}; later turns count for {}",
            transfer.from, transfer.to
        ),
    ])
}

fn outcome_lines(outcome: GoalControlOutcome) -> Result<Vec<String>, RemoteError> {
    Ok(impact_lines(&outcome.impact))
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
    let lifecycle = &progress.lifecycle;
    let since = match lifecycle.since {
        Some(at) => format!(" since {}", time(at)?),
        None => String::new(),
    };
    goal.detail(format_args!(
        "state: {}{since} · next actor: {}",
        escape_control(&lifecycle.state).replace('_', " "),
        escape_control(&lifecycle.next_actor)
    ));
    if lifecycle.control.action.is_some() {
        goal.detail(control_line(&lifecycle.control));
        if let Some(reason) = &lifecycle.control.reason {
            goal.detail(format_args!("reason: {}", escape_control(reason)));
        }
    }
    goal.detail(format_args!("next: {}", escape_control(&progress.next)));
    for obligation in &progress.obligations {
        let mut line = format!(
            "obligation {} · {} · {} by {}",
            escape_control(&obligation.criterion),
            escape_control(&obligation.status),
            escape_control(&obligation.cause),
            escape_control(&obligation.responsible),
        );
        if let Some(milestone) = &obligation.milestone {
            let _ = write!(line, " · {}", escape_control(milestone));
        }
        if let Some(number) = obligation.evidence {
            let _ = write!(line, " · evidence #{number}");
        }
        goal.detail(line);
    }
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
    delegation: Option<DelegationState>,
}

#[derive(Deserialize)]
struct DelegationState {
    standing: String,
    digest: String,
    granted_by: Option<String>,
    granted_at: Option<Timestamp>,
    revoked_by: Option<String>,
    revoked_at: Option<Timestamp>,
    revoke_reason: Option<String>,
}

fn delegation_details(item: &mut Item, terms: &Delegation, state: &DelegationState) {
    let list = |items: &mut dyn Iterator<Item = &str>| {
        let items: Vec<_> = items.map(escape_control).collect();
        if items.is_empty() {
            "none".to_owned()
        } else {
            items.join(", ")
        }
    };
    item.detail(format_args!(
        "delegation {} · digest {}",
        escape_control(&state.standing),
        escape_control(&state.digest)
    ));
    item.deeper(format_args!(
        "operations: {}",
        list(&mut terms.operations.iter().map(|op| op.as_str()))
    ));
    item.deeper(format_args!(
        "areas: {} · kinds: {}",
        list(&mut terms.areas.iter().map(String::as_str)),
        list(&mut terms.kinds.iter().map(String::as_str))
    ));
    item.deeper(format_args!(
        "models: {}",
        list(&mut terms.models.iter().map(String::as_str))
    ));
    if !terms.human_review_areas.is_empty() {
        item.deeper(format_args!(
            "human review mark in: {}",
            list(&mut terms.human_review_areas.iter().map(String::as_str))
        ));
    }
    item.deeper(format_args!(
        "main approves proposals: {}",
        if terms.allow_main_approves {
            "allowed"
        } else {
            "not allowed"
        }
    ));
    let limits = terms.limits;
    item.deeper(format_args!(
        "limits: {} per revision · {} · {}",
        output::count(limits.max_tasks_per_revision as usize, "task", "tasks"),
        output::count(limits.max_revisions as usize, "revision", "revisions"),
        output::count(
            limits.max_retries as usize,
            "retry per failure",
            "retries per failure"
        ),
    ));
    if let Some(at) = terms.expires_at {
        item.deeper(format_args!("expires {}", output::local_time(at)));
    }
    item.deeper(format_args!(
        "providers: {} · payers: {}",
        list(&mut terms.providers.iter().map(String::as_str)),
        list(&mut terms.payers.iter().map(String::as_str))
    ));
    item.deeper(format_args!(
        "spending ceiling: {} · external resources: {}",
        terms.max_spend_micro_usd.map_or_else(
            || "none, so any spending needs a person".to_owned(),
            dollars
        ),
        list(&mut terms.external_resources.iter().map(String::as_str))
    ));
    if let (Some(actor), Some(at)) = (&state.granted_by, state.granted_at) {
        item.deeper(format_args!(
            "granted by {} · {}",
            output::person(&escape_control(actor)),
            output::local_time(at)
        ));
    }
    if let (Some(actor), Some(at)) = (&state.revoked_by, state.revoked_at) {
        item.deeper(format_args!(
            "withdrawn by {} · {}: {}",
            output::person(&escape_control(actor)),
            output::local_time(at),
            escape_control(state.revoke_reason.as_deref().unwrap_or_default())
        ));
    }
}

/// Micro-dollars as dollars and cents, rounded down.
pub(super) fn dollars(micro_usd: u64) -> String {
    format!(
        "${}.{:02}",
        micro_usd / 1_000_000,
        micro_usd % 1_000_000 / 10_000
    )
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
    match (&draft.delegation, &version.delegation) {
        (Some(terms), Some(state)) => delegation_details(&mut goal, terms, state),
        _ => {
            goal.detail("planned plan by plan");
        }
    }
    let mut items = vec![goal];
    for outline in &draft.milestones {
        items.push(version.milestone(outline)?);
    }
    Ok(output::items(items))
}

fn route_name(route: PlanRouteView) -> &'static str {
    match route {
        PlanRouteView::Delegated => "delegated",
        PlanRouteView::Human => "human",
        PlanRouteView::Terminal => "terminal",
    }
}

fn operation_text(operation: &PlanOperationView) -> String {
    match operation {
        PlanOperationView::Split { task, into } => {
            format!("split {task} into {}", escape_control(&into.join(", ")))
        }
        PlanOperationView::Order { task, after } => format!("order {task} after {after}"),
        PlanOperationView::AddPrerequisite { task, needs } => {
            format!("{task} needs {}", escape_control(needs))
        }
        PlanOperationView::Retry {
            task,
            criterion,
            evidence,
            feature,
        } => match (criterion, evidence, feature) {
            (Some(key), Some(number), _) => format!(
                "retry {} #{number} with {}",
                escape_control(key),
                escape_control(task)
            ),
            (_, _, Some(feature)) => {
                format!("retry the flow of {feature} with {}", escape_control(task))
            }
            _ => format!("retry with {}", escape_control(task)),
        },
        PlanOperationView::Adopt { task } => format!("adopt {task}"),
    }
}

fn replan_item(replan: &ReplanView) -> Item {
    let plan = &replan.plan;
    let mut item = Item::new(format!(
        "revision {}  {} v{} · {} · {}",
        replan.revision,
        escape_control(&plan.name),
        plan.version,
        match plan.kind {
            PlanKindView::Plan => "plan",
            PlanKindView::Amendment => "amendment",
            PlanKindView::Adoption => "adoption",
        },
        route_name(plan.route),
    ));
    if let Some(decision) = &plan.decision {
        let by = match decision.action {
            PlanDecisionAction::Delegated => "published by",
            PlanDecisionAction::TerminalConsent => "published with the user's words by",
            PlanDecisionAction::ApproveAndPublish => "approved by",
            PlanDecisionAction::RequestChanges => "returned by",
        };
        item.detail(format_args!(
            "{by} {} · {}",
            output::person(&escape_control(&decision.actor)),
            output::local_time(decision.at)
        ));
    }
    item.detail(escape_control(&plan.summary));
    if let Some(reason) = &plan.reason {
        item.detail(format_args!("reason: {}", escape_control(reason)));
    }
    if let Some(exposure) = super::plans::exposure_line(&plan.exposure) {
        item.detail(exposure);
    }
    for operation in &plan.operations {
        item.deeper(operation_text(operation));
    }
    if let Some(decision) = &plan.decision
        && !decision.tasks.is_empty()
    {
        let tasks: Vec<String> = decision.tasks.iter().map(|t| t.id.to_string()).collect();
        item.deeper(format_args!("tasks: {}", tasks.join(", ")));
    }
    item
}

fn replan_lines(view: &MilestoneReplansView) -> Vec<String> {
    if view.replans.is_empty() {
        return vec![format!("{} has no published revision", view.milestone)];
    }
    let mut lines = vec![format!("{}  revision {}", view.milestone, view.revision)];
    lines.extend(output::items(
        view.replans.iter().map(replan_item).collect(),
    ));
    lines
}

fn history_entry(entry: &GoalHistoryEntry) -> Result<Item, RemoteError> {
    let at = Timestamp::from_millis(entry.at)
        .map(output::local_time)
        .map_err(|_| RemoteError::Answer)?;
    let what = match entry.kind {
        GoalHistoryKind::Version => format!("v{} saved", entry.version),
        GoalHistoryKind::Submitted => format!("v{} submitted", entry.version),
        GoalHistoryKind::Approved => format!("v{} approved", entry.version),
        GoalHistoryKind::Returned => format!("v{} returned", entry.version),
        GoalHistoryKind::DelegationGranted => format!("v{} delegation granted", entry.version),
        GoalHistoryKind::DelegationRevoked => format!("v{} delegation withdrawn", entry.version),
        GoalHistoryKind::PlanPublished | GoalHistoryKind::PlanReturned => {
            let plan = entry.plan.as_ref().ok_or(RemoteError::Answer)?;
            match (entry.kind, plan.revision, plan.route) {
                (GoalHistoryKind::PlanPublished, Some(revision), Some(route)) => format!(
                    "{} revision {revision} published ({}) · {} v{}",
                    plan.milestone,
                    route_name(route),
                    escape_control(&plan.name),
                    plan.version
                ),
                _ => format!(
                    "{} change returned · {} v{}",
                    plan.milestone,
                    escape_control(&plan.name),
                    plan.version
                ),
            }
        }
        GoalHistoryKind::Achieved => match entry.revision {
            Some(revision) => format!("v{} achieved at {revision}", entry.version),
            None => format!("v{} achieved", entry.version),
        },
        GoalHistoryKind::Regression => format!(
            "v{} regression of {}{}",
            entry.version,
            escape_control(entry.criterion.as_deref().unwrap_or_default()),
            entry
                .request
                .map(|request| format!(" · {request}"))
                .unwrap_or_default()
        ),
        GoalHistoryKind::TaskTransferred => {
            let transfer = entry.transfer.as_ref().ok_or(RemoteError::Answer)?;
            format!(
                "v{} {} moved from {} to {}",
                entry.version, transfer.task, transfer.from, transfer.to
            )
        }
    };
    let mut item = Item::new(format!("{at}  {what}"));
    if let Some(actor) = &entry.actor {
        item.detail(format_args!(
            "by {}",
            output::person(&escape_control(actor))
        ));
    }
    if let Some(reason) = &entry.reason {
        item.detail(format_args!("reason: {}", escape_control(reason)));
    }
    if let Some(digest) = &entry.digest {
        item.detail(format_args!("digest {}", escape_control(digest)));
    }
    Ok(item)
}

fn history_lines(page: &GoalHistoryView) -> Result<Vec<String>, RemoteError> {
    if page.entries.is_empty() {
        return Ok(vec![format!("{} has no history on this page", page.goal)]);
    }
    let items = page
        .entries
        .iter()
        .map(history_entry)
        .collect::<Result<Vec<_>, _>>()?;
    Ok(output::items(items))
}
