use std::collections::BTreeMap;
use std::fs::File;
use std::io::{self, BufReader, Write};
use std::num::NonZeroU32;
use std::path::{Path, PathBuf};

use clap::{Args, Subcommand};
use fold_core::tasks::goals::{CriterionDraft, GoalDraft, MilestoneDraft, Object};
use fold_core::{FoldError, GoalId, MilestoneId, Timestamp, codes};
use hyper::Method;
use serde::de::DeserializeOwned;
use serde::{Deserialize, Serialize};
use serde_json::Value;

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
    /// Show a goal draft with its criteria and milestone outline
    Show {
        /// The goal to read, such as G-1
        goal: GoalId,
        /// Read this exact version instead of the latest
        #[arg(long, value_name = "N")]
        version: Option<NonZeroU32>,
    },
    /// List the latest draft of each goal in goal number order
    List {
        /// Continue after this goal, such as G-25
        #[arg(long, value_name = "GOAL")]
        after: Option<GoalId>,
        /// Number of goals per page, capped at 100
        #[arg(long, value_name = "N", default_value = "25")]
        limit: NonZeroU32,
    },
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
struct Options {
    /// Print the daemon's answer as JSON
    #[arg(long, global = true)]
    json: bool,
    /// Unix socket of the daemon; overrides daemon.toml (default $XDG_RUNTIME_DIR/fold/fold.sock)
    #[arg(long, global = true)]
    socket: Option<PathBuf>,
    /// The project directory or a directory inside it; defaults to the current directory
    #[arg(long, value_name = "DIR", global = true)]
    project: Option<PathBuf>,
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
    fn request<T: DeserializeOwned>(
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
            GoalCommand::Show { goal, version } => {
                let action = match version {
                    Some(version) => format!("goals/{goal}?version={version}"),
                    None => format!("goals/{goal}"),
                };
                self.options.request(&action, None, out, goal_lines)
            }
            GoalCommand::List { after, limit } => {
                let action = match after {
                    Some(after) => format!("goals?after={after}&limit={limit}"),
                    None => format!("goals?limit={limit}"),
                };
                self.options.request(&action, None, out, |page: GoalPage| {
                    let mut lines: Vec<_> = page.goals.iter().map(GoalSummary::headline).collect();
                    if lines.is_empty() {
                        lines.push("No goal drafts on this page".to_owned());
                    }
                    if let Some(next) = page.next {
                        let mut command =
                            format!("more: fld goal list --after {next} --limit {limit}");
                        for (flag, path) in [
                            (" --project ", &self.options.project),
                            (" --socket ", &self.options.socket),
                        ] {
                            if let Some(path) = path {
                                command.push_str(flag);
                                command.push_str(&output::shell_quote(path));
                            }
                        }
                        lines.push(command);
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
}

impl GoalSummary {
    fn headline(&self) -> String {
        format!(
            "{} v{}  {}",
            self.goal,
            self.version,
            escape_control(&self.outcome)
        )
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
