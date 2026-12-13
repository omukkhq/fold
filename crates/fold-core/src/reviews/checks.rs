use std::collections::HashSet;
use std::num::NonZeroUsize;
use std::time::Duration;

use regex::Regex;
use serde::Deserialize;

use crate::EventActor;
use crate::agents::AgentName;
use crate::error::{FoldError, codes};
use crate::messages::{FIRST_LINE_LEN, first_line};
use crate::tasks::define_names;
use crate::text::shorten;
use crate::tree::FlatEntry;

/// The checks file at the root of a tree. The checks that run on a tree are the ones its own copy of the file names, so a proposal changes its checks together with its code.
pub const CHECKS_FILE: &str = "fold-checks.toml";

/// How long one setup or check command may run before fold stops its process group.
pub const CHECK_TIMEOUT: Duration = Duration::from_secs(30 * 60);

/// How long one command may wait for a slot of the machine's build gate before fold stops it and fails the run as `no_build_slot`, so a full machine is never reported as a slow check: 2 hours unless `[runs] build_slot_wait` says otherwise. The wait counts in no check's timeout.
pub const BUILD_SLOT_WAIT: Duration = Duration::from_secs(2 * 60 * 60);

/// The most checks one file may name.
pub const MAX_CHECKS: usize = 64;

/// The largest checks file fold reads, in bytes. A larger file is refused before it is parsed, so a huge file in a tree cannot take the daemon's time and memory.
pub const MAX_FILE_BYTES: usize = 256 * 1024;

const MAX_NAME_CHARS: usize = 64;
const MAX_RUN_CHARS: usize = 4000;
const MAX_PATTERN_CHARS: usize = 1000;
/// A compiled `files` pattern may use at most this much memory, so a hostile pattern cannot take the daemon's memory.
const MAX_PATTERN_BYTES: usize = 1 << 20;

/// The most `[[serial]]` lanes one file may name.
pub const MAX_LANES: usize = 16;
/// The most globs one lane may list.
pub const MAX_LANE_GLOBS: usize = 64;
const MAX_GLOB_CHARS: usize = 500;
/// The longest `refresh` text of a lane, in characters.
pub const MAX_REFRESH_CHARS: usize = 1000;
/// The longest `[preview] url`, in characters.
pub const MAX_PREVIEW_URL_CHARS: usize = 2000;

define_names!(
    /// When a check runs: before fold makes a proposal version, or on the merged tree before an integration reaches main.
    #[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
    pub enum Stage {
        Proposal = "proposal",
        Integration = "integration",
    }
);

define_names!(
    /// What asked for a run: a worker's `run_checks`, the gate of `create_proposal`, `update_proposal` or a reviewer's `submit_review_fix`, the integration of a proposal, or the integration of the main agent's direct change.
    #[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
    pub enum Purpose {
        Check = "check",
        CreateProposal = "create_proposal",
        UpdateProposal = "update_proposal",
        Integrate = "integrate",
        ReviewFix = "review_fix",
        /// The integration checks of a direct change from `submit_main_change`: the run checks one changeset of the main workspace and belongs to no task, proposal or version.
        IntegrateDirect = "integrate_direct",
    }
);

define_names!(
    /// Where a run stands. A run is `running` from its start until one transaction writes its results and its end; `stopped` is a run that ended without a verdict, such as one a daemon stop cut short or one whose integration started again.
    #[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
    pub enum RunState {
        Running = "running",
        Passed = "passed",
        Failed = "failed",
        Stopped = "stopped",
    }
);

define_names!(
    /// Why a run failed or stopped.
    #[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
    pub enum RunReason {
        /// A required check failed or timed out.
        CheckFailed = "check_failed",
        /// The setup command failed or timed out, so no check ran.
        SetupFailed = "setup_failed",
        /// The checks file of the tree is not valid.
        ChecksFileInvalid = "checks_file_invalid",
        /// The recorded files after the run differ from the ones that were checked: the checks or an edit during the run changed them.
        FilesChanged = "files_changed",
        /// The workspace was synced, restored or replaced during the run, or could not be read.
        WorkspaceChanged = "workspace_changed",
        /// The command the run was for is refused now, such as a proposal that another one replaced or a claim that was lost.
        Refused = "refused",
        /// The daemon stopped during the run.
        DaemonStopped = "daemon_stopped",
        /// The integration started again on a newer state, with a run of its own.
        Superseded = "superseded",
        /// fold itself could not run the checks, such as when its check directory could not take the tree or a command could not start: the run says nothing of the change, and the integration can be asked again once the fault is fixed.
        FoldFailed = "fold_failed",
        /// A signal that fold did not send ended a command, as the kernel's OOM killer does when the machine runs out of memory: no later command of the run starts, and the run says nothing of the change.
        Killed = "killed",
        /// A command waited for a slot of the machine's build gate longer than `[runs] build_slot_wait`: no later command of the run starts, and the run says nothing of the change.
        NoBuildSlot = "no_build_slot",
        /// A worker, a lead, the main agent or a human cancelled the run: fold ended its running command's process group and started no later command.
        Cancelled = "cancelled",
    }
);

define_names!(
    /// What one command of a run did. `skipped` is a check whose `files` pattern matched no changed path; `not_run` is a check after a failed setup.
    #[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
    pub enum Outcome {
        Passed = "passed",
        Failed = "failed",
        TimedOut = "timed_out",
        Skipped = "skipped",
        NotRun = "not_run",
    }
);

impl Outcome {
    /// Whether the command did not pass: it failed or ran out of time.
    pub fn is_failure(self) -> bool {
        matches!(self, Outcome::Failed | Outcome::TimedOut)
    }
}

/// One `[[check]]` of the file. `files` limits the check to trees whose change touches a matching path; `required = false` shows the result and never blocks; `timeout` replaces [`CHECK_TIMEOUT`] for this check; `max_parallel` is the most runs of the project that run this check's command at the same time.
#[derive(Debug, Clone)]
pub struct Check {
    pub name: String,
    pub run: String,
    pub files: Option<Regex>,
    pub required: bool,
    /// The stages the check runs in, in the order the file lists them; never empty.
    pub stages: Vec<Stage>,
    pub timeout: Option<Duration>,
    pub max_parallel: Option<NonZeroUsize>,
}

/// One `[[serial]]` lane of the file: the proposals whose change touches a path that one of `paths` matches integrate one at a time. A glob matches the whole path: `*` and `?` stay inside one path segment, and `**` spans segments, so `migrations/**` matches every file under `migrations/` and `**/alembic/versions/*.py` matches that folder at any depth.
#[derive(Debug, Clone)]
pub struct Lane {
    pub name: String,
    /// The globs as the file writes them, in file order.
    pub paths: Vec<String>,
    /// `refresh`: the one-line step the approving reviewer redoes on the new main, as the file writes it. When main changed a path of the lane since a member's version base, the daemon starts no integration run for that member: it hands the version to its approving reviewer the way it hands a conflict, with this text, and the reviewer's fix version runs its checks on the new main. `None` keeps the lane's plain order.
    pub refresh: Option<String>,
    matcher: Regex,
}

impl Lane {
    /// Whether a glob of the lane matches `path`.
    pub fn matches(&self, path: &str) -> bool {
        self.matcher.is_match(path)
    }
}

define_names!(
    /// The kind of folder fold makes: a check folder where checks run, a task workspace, or a review checkout. `[setup]` and `[cleanup]` name the kinds they run in with `for`.
    #[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
    pub enum FolderKind {
        Check = "check",
        Workspace = "workspace",
        Review = "review",
    }
);

define_names!(
    /// The two commands of a folder's life: `setup` when fold makes it and `cleanup` when it ends.
    #[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
    pub enum FolderPhase {
        Setup = "setup",
        Cleanup = "cleanup",
    }
);

/// The keys of `[setup]` besides `run`: where the command runs, which changes it is for, and how long it may take. A file without `[setup]` has the default.
#[derive(Debug, Clone)]
pub struct SetupScope {
    /// The folder kinds the setup runs in, in the order the file lists them; never empty. All three kinds when `for` is absent.
    pub folders: Vec<FolderKind>,
    /// `files`: the setup runs only for trees whose change touches a matching path, searched anywhere in the path as a check's `files` is.
    pub files: Option<Regex>,
    /// `timeout`; `None` is [`CHECK_TIMEOUT`].
    pub timeout: Option<Duration>,
}

impl Default for SetupScope {
    fn default() -> Self {
        Self {
            folders: FolderKind::ALL.to_vec(),
            files: None,
            timeout: None,
        }
    }
}

/// The `[cleanup]` section: the command that ends what a folder's setup or its agents started, such as containers and servers.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Cleanup {
    pub run: String,
    /// The folder kinds the cleanup runs for, in the order the file lists them; never empty. All three kinds when `for` is absent.
    pub folders: Vec<FolderKind>,
    /// `timeout`; `None` is [`CHECK_TIMEOUT`].
    pub timeout: Option<Duration>,
}

/// A parsed and checked `fold-checks.toml`. `setup` runs before the checks of every run, in the directory where they run, as `setup_scope` limits.
#[derive(Debug, Clone, Default)]
pub struct ChecksFile {
    pub setup: Option<String>,
    /// The other keys of `[setup]`; the default when the file has no `[setup]`.
    pub setup_scope: SetupScope,
    pub cleanup: Option<Cleanup>,
    pub checks: Vec<Check>,
    /// The `[[serial]]` lanes in file order.
    pub lanes: Vec<Lane>,
    /// `[runs] max_parallel_runs`: the most check runs of the project that run their commands at the same time; `None` is no limit.
    pub max_parallel_runs: Option<NonZeroUsize>,
    /// `[runs] build_slot_wait`: how long one command may wait for a build gate slot; `None` is [`BUILD_SLOT_WAIT`].
    pub build_slot_wait: Option<Duration>,
    /// `[preview]`: the local preview stack on which the main agent tests the whole flow of a feature.
    pub preview: Option<Preview>,
}

/// The `[preview]` section: how the main agent starts, seeds and stops a local stack of the newest main, and where it opens it. fold stores the commands and shows them; it never runs them.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Preview {
    /// The command that starts the stack, such as `docker compose up -d`.
    pub up: String,
    /// The command that fills the started stack with seed data.
    pub seed: Option<String>,
    /// The command that stops the stack.
    pub down: Option<String>,
    /// Where the started stack answers, such as `http://localhost:8080`, kept as written.
    pub url: String,
}

/// A check of one stage with whether it runs for the changed paths.
#[derive(Debug, Clone, Copy)]
pub struct Planned<'a> {
    pub check: &'a Check,
    /// False when the check has a `files` pattern that no changed path matches.
    pub runs: bool,
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct RawFile {
    setup: Option<RawSetup>,
    cleanup: Option<RawCleanup>,
    #[serde(default)]
    check: Vec<RawCheck>,
    #[serde(default)]
    serial: Vec<RawLane>,
    runs: Option<RawRuns>,
    preview: Option<RawPreview>,
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct RawPreview {
    up: Option<String>,
    seed: Option<String>,
    down: Option<String>,
    url: Option<String>,
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct RawRuns {
    max_parallel_runs: Option<toml::Spanned<toml::Value>>,
    build_slot_wait: Option<toml::Spanned<toml::Value>>,
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct RawLane {
    name: String,
    paths: Vec<String>,
    refresh: Option<String>,
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct RawSetup {
    run: String,
    #[serde(rename = "for")]
    folders: Option<toml::Spanned<Vec<String>>>,
    files: Option<toml::Spanned<String>>,
    timeout: Option<toml::Spanned<String>>,
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct RawCleanup {
    run: String,
    #[serde(rename = "for")]
    folders: Option<toml::Spanned<Vec<String>>>,
    timeout: Option<toml::Spanned<String>>,
}

/// `stage` as the file writes it: one name or a list of names.
#[derive(Debug, Deserialize)]
#[serde(untagged, expecting = "proposal, integration or a list of them")]
enum RawStage {
    One(String),
    Many(Vec<String>),
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct RawCheck {
    name: String,
    run: String,
    files: Option<String>,
    required: Option<bool>,
    stage: Option<RawStage>,
    timeout: Option<toml::Spanned<String>>,
    max_parallel: Option<toml::Spanned<toml::Value>>,
}

impl ChecksFile {
    /// Parses the file. Every key is known: a misspelt key such as `require` is refused rather than read as a default, because a default here decides whether a check blocks. The error is `checks_file_invalid`, whose message names what is wrong.
    pub fn parse(text: &str) -> Result<ChecksFile, FoldError> {
        if text.len() > MAX_FILE_BYTES {
            return Err(invalid(format!(
                "the file must be at most {} KiB",
                MAX_FILE_BYTES / 1024
            )));
        }
        let raw: RawFile = toml::from_str(text).map_err(|error| {
            let line = error.span().map(|span| line_of(text, span.start));
            match line {
                Some(line) => invalid(format!("line {line}: {}", error.message())),
                None => invalid(error.message().to_owned()),
            }
        })?;
        let (setup, setup_scope) = match raw.setup {
            None => (None, SetupScope::default()),
            Some(setup) => {
                let run = command(setup.run, "[setup] run")?;
                let scope = SetupScope {
                    folders: parse_folders(setup.folders, text, "[setup]")?,
                    files: setup
                        .files
                        .map(|value| {
                            let at = format!(
                                "line {}: [setup] files",
                                line_of(text, value.span().start)
                            );
                            files_pattern(value.get_ref(), &at)
                        })
                        .transpose()?,
                    timeout: setup
                        .timeout
                        .map(|value| timeout_value(&value, text, "[setup]"))
                        .transpose()?,
                };
                (Some(run), scope)
            }
        };
        let cleanup = raw
            .cleanup
            .map(|cleanup| {
                Ok::<_, FoldError>(Cleanup {
                    run: command(cleanup.run, "[cleanup] run")?,
                    folders: parse_folders(cleanup.folders, text, "[cleanup]")?,
                    timeout: cleanup
                        .timeout
                        .map(|value| timeout_value(&value, text, "[cleanup]"))
                        .transpose()?,
                })
            })
            .transpose()?;
        if raw.check.len() > MAX_CHECKS {
            return Err(invalid(format!("at most {MAX_CHECKS} checks are allowed")));
        }
        let mut names = HashSet::new();
        let mut checks = Vec::with_capacity(raw.check.len());
        for (index, check) in raw.check.into_iter().enumerate() {
            let at = format!("check {}", index + 1);
            let name = check_name(check.name, &at)?;
            if !names.insert(name.clone()) {
                return Err(invalid(format!("{at}: the name {name} is used twice")));
            }
            let run = command(check.run, &format!("{at} ({name}) run"))?;
            let files = check
                .files
                .map(|pattern| files_pattern(&pattern, &format!("{at} ({name}) files")))
                .transpose()?;
            let stages = parse_stages(check.stage, &format!("{at} ({name})"))?;
            let timeout = check
                .timeout
                .map(|value| timeout_value(&value, text, &format!("{at} ({name})")))
                .transpose()?;
            let max_parallel = check
                .max_parallel
                .map(|value| {
                    whole_number(value.get_ref()).ok_or_else(|| {
                            invalid(format!(
                                "line {}: {at} ({name}) max_parallel is a whole number of 1 or more, such as 1",
                                line_of(text, value.span().start)
                            ))
                        })
                })
                .transpose()?;
            checks.push(Check {
                name,
                run,
                files,
                required: check.required.unwrap_or(true),
                stages,
                timeout,
                max_parallel,
            });
        }
        let lanes = parse_lanes(raw.serial)?;
        let (max_parallel_runs, build_slot_wait) = raw.runs.map_or((None, None), |runs| {
            (runs.max_parallel_runs, runs.build_slot_wait)
        });
        let max_parallel_runs = max_parallel_runs
            .map(|value| {
                whole_number(value.get_ref()).ok_or_else(|| {
                    invalid(format!(
                        "line {}: [runs] max_parallel_runs is a whole number of 1 or more, such as 2",
                        line_of(text, value.span().start)
                    ))
                })
            })
            .transpose()?;
        let build_slot_wait = build_slot_wait
            .map(|value| {
                value.get_ref().as_str().and_then(parse_timeout).ok_or_else(|| {
                    invalid(format!(
                        "line {}: [runs] build_slot_wait is a whole number and s, m or h, such as \"90m\" or \"3h\", from 1s to {MAX_TIMEOUT_HOURS}h",
                        line_of(text, value.span().start)
                    ))
                })
            })
            .transpose()?;
        let preview = raw.preview.map(parse_preview).transpose()?;
        Ok(ChecksFile {
            setup,
            setup_scope,
            cleanup,
            checks,
            lanes,
            max_parallel_runs,
            build_slot_wait,
            preview,
        })
    }

    /// The lane of a change: the first lane in file order with a glob that matches at least one of `changed`. A change that touches the paths of two lanes belongs to the first one only, so it holds one place in one lane.
    pub fn lane_of(&self, changed: &[String]) -> Option<&Lane> {
        self.lanes
            .iter()
            .find(|lane| changed.iter().any(|path| lane.matches(path)))
    }

    /// The checks of `stage` in file order, each with whether it runs: a check without a pattern always runs, and one with a pattern runs when it matches at least one of `changed`, searched anywhere in the path.
    pub fn plan<'a>(&'a self, stage: Stage, changed: &[String]) -> Vec<Planned<'a>> {
        self.checks
            .iter()
            .filter(|check| check.stages.contains(&stage))
            .map(|check| Planned {
                check,
                runs: check
                    .files
                    .as_ref()
                    .is_none_or(|pattern| changed.iter().any(|path| pattern.is_match(path))),
            })
            .collect()
    }

    /// Whether the file names any check of `stage`, whatever the changed paths.
    pub fn has_stage(&self, stage: Stage) -> bool {
        self.checks
            .iter()
            .any(|check| check.stages.contains(&stage))
    }
}

/// A TOML integer of 1 or more.
fn whole_number(value: &toml::Value) -> Option<NonZeroUsize> {
    value
        .as_integer()
        .and_then(|number| usize::try_from(number).ok())
        .and_then(NonZeroUsize::new)
}

/// Whether a plan runs anything. A plan with only skipped checks needs no run.
pub fn runs_any(plan: &[Planned<'_>]) -> bool {
    plan.iter().any(|planned| planned.runs)
}

/// Whether a change adds, changes or removes the checks file, from its entry in the base tree and in the changed tree.
pub fn checks_file_changed(base: Option<&FlatEntry>, tree: Option<&FlatEntry>) -> bool {
    base != tree
}

/// The stages of a check from its `stage` value: `proposal` when absent, otherwise one name or a list of distinct names.
fn parse_stages(raw: Option<RawStage>, at: &str) -> Result<Vec<Stage>, FoldError> {
    let names = match raw {
        None => return Ok(vec![Stage::Proposal]),
        Some(RawStage::One(name)) => vec![name],
        Some(RawStage::Many(names)) => names,
    };
    if names.is_empty() {
        return Err(invalid(format!(
            "{at}: stage must not be empty; list proposal, integration or both"
        )));
    }
    let mut stages = Vec::with_capacity(names.len());
    for name in &names {
        let stage = Stage::parse(name).ok_or_else(|| {
            invalid(format!(
                "{at}: stage is proposal, integration or a list of both"
            ))
        })?;
        if stages.contains(&stage) {
            return Err(invalid(format!(
                "{at}: stage lists {} twice",
                stage.as_str()
            )));
        }
        stages.push(stage);
    }
    Ok(stages)
}

/// A `for` value: one or more distinct folder kinds, all three when absent. `at` names the section.
fn parse_folders(
    raw: Option<toml::Spanned<Vec<String>>>,
    text: &str,
    at: &str,
) -> Result<Vec<FolderKind>, FoldError> {
    let Some(raw) = raw else {
        return Ok(FolderKind::ALL.to_vec());
    };
    let line = line_of(text, raw.span().start);
    let names = raw.into_inner();
    if names.is_empty() {
        return Err(invalid(format!(
            "line {line}: {at} for must not be empty; list check, workspace or review"
        )));
    }
    let mut kinds = Vec::with_capacity(names.len());
    for name in &names {
        let kind = FolderKind::parse(name).ok_or_else(|| {
            invalid(format!(
                "line {line}: {at} for lists check, workspace or review, not {name:?}"
            ))
        })?;
        if kinds.contains(&kind) {
            return Err(invalid(format!(
                "line {line}: {at} for lists {} twice",
                kind.as_str()
            )));
        }
        kinds.push(kind);
    }
    Ok(kinds)
}

/// A `timeout` value read with [`parse_timeout`]; the error names the line and `at`, the section or check the key belongs to.
fn timeout_value(
    value: &toml::Spanned<String>,
    text: &str,
    at: &str,
) -> Result<Duration, FoldError> {
    parse_timeout(value.get_ref()).ok_or_else(|| {
        invalid(format!(
            "line {}: {at} timeout is a whole number and s, m or h, such as \"90s\", \"10m\" or \"2h\", from 1s to {MAX_TIMEOUT_HOURS}h",
            line_of(text, value.span().start)
        ))
    })
}

/// The `[preview]` section: `up` and `url` are required, `seed` and `down` are optional, and each command follows the rules of a check's `run`. The URL is one line of 1 to [`MAX_PREVIEW_URL_CHARS`] characters that starts with `http://` or `https://`.
fn parse_preview(raw: RawPreview) -> Result<Preview, FoldError> {
    let up = raw.up.ok_or_else(|| {
        invalid("[preview] up is required: the command that starts the stack".to_owned())
    })?;
    let url = raw.url.ok_or_else(|| {
        invalid("[preview] url is required: where the started stack answers".to_owned())
    })?;
    let count = url.chars().count();
    if count == 0
        || count > MAX_PREVIEW_URL_CHARS
        || url.chars().any(|c| c.is_control() || c.is_whitespace())
        || !(url.starts_with("http://") || url.starts_with("https://"))
    {
        return Err(invalid(format!(
            "[preview] url is an http:// or https:// address of at most {MAX_PREVIEW_URL_CHARS} characters without spaces, such as \"http://localhost:8080\""
        )));
    }
    Ok(Preview {
        up: command(up, "[preview] up")?,
        seed: raw
            .seed
            .map(|seed| command(seed, "[preview] seed"))
            .transpose()?,
        down: raw
            .down
            .map(|down| command(down, "[preview] down"))
            .transpose()?,
        url,
    })
}

/// The longest `timeout` a check may have, in hours.
const MAX_TIMEOUT_HOURS: u64 = 24;

/// The 1-based line of the byte offset `at` in `text`.
fn line_of(text: &str, at: usize) -> usize {
    text.get(..at).map_or(0, |head| head.matches('\n').count()) + 1
}

/// A duration as a check's `timeout` writes it: a whole number followed by `s`, `m` or `h`, from one second to [`MAX_TIMEOUT_HOURS`] hours.
pub fn parse_timeout(text: &str) -> Option<Duration> {
    let unit = text.chars().last()?;
    let scale = match unit {
        's' => 1,
        'm' => 60,
        'h' => 3600,
        _ => return None,
    };
    let number = &text[..text.len() - 1];
    if number.is_empty() || !number.bytes().all(|byte| byte.is_ascii_digit()) || number.len() > 6 {
        return None;
    }
    let seconds = number.parse::<u64>().ok()?.checked_mul(scale)?;
    (1..=MAX_TIMEOUT_HOURS * 3600)
        .contains(&seconds)
        .then(|| Duration::from_secs(seconds))
}

fn invalid(problem: String) -> FoldError {
    FoldError::new(
        codes::CHECKS_FILE_INVALID,
        format!("{CHECKS_FILE}: {problem}"),
    )
    .with_hint("fix fold-checks.toml in the workspace, then try again")
}

fn command(run: String, at: &str) -> Result<String, FoldError> {
    if run.trim().is_empty() {
        return Err(invalid(format!("{at} must not be empty")));
    }
    if run.chars().count() > MAX_RUN_CHARS {
        return Err(invalid(format!(
            "{at} must be at most {MAX_RUN_CHARS} characters"
        )));
    }
    Ok(run)
}

fn check_name(name: String, at: &str) -> Result<String, FoldError> {
    let fits = !name.is_empty()
        && name.chars().count() <= MAX_NAME_CHARS
        && name
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'_' | b'-' | b'.'));
    if fits {
        Ok(name)
    } else {
        Err(invalid(format!(
            "{at}: a name is 1 to {MAX_NAME_CHARS} letters, digits, '_', '-' or '.'"
        )))
    }
}

/// The lanes of the `[[serial]]` tables: each with a valid name used once among the lanes and 1 to [`MAX_LANE_GLOBS`] valid globs.
fn parse_lanes(raw: Vec<RawLane>) -> Result<Vec<Lane>, FoldError> {
    if raw.len() > MAX_LANES {
        return Err(invalid(format!(
            "at most {MAX_LANES} serial lanes are allowed"
        )));
    }
    let mut names = HashSet::new();
    let mut lanes = Vec::with_capacity(raw.len());
    for (index, lane) in raw.into_iter().enumerate() {
        let at = format!("serial {}", index + 1);
        let name = check_name(lane.name, &at)?;
        if !names.insert(name.clone()) {
            return Err(invalid(format!("{at}: the lane name {name} is used twice")));
        }
        let at = format!("{at} ({name}) paths");
        if lane.paths.is_empty() {
            return Err(invalid(format!("{at} must list at least one glob")));
        }
        if lane.paths.len() > MAX_LANE_GLOBS {
            return Err(invalid(format!(
                "{at} must list at most {MAX_LANE_GLOBS} globs"
            )));
        }
        let mut alternatives = Vec::with_capacity(lane.paths.len());
        for glob in &lane.paths {
            alternatives.push(glob_regex(glob, &at)?);
        }
        let matcher = regex::RegexBuilder::new(&format!("^(?:{})$", alternatives.join("|")))
            .size_limit(MAX_PATTERN_BYTES)
            .build()
            .map_err(|_| invalid(format!("{at} are too large to match")))?;
        let refresh = lane
            .refresh
            .map(|text| check_refresh(text, &name, index))
            .transpose()?;
        lanes.push(Lane {
            name,
            paths: lane.paths,
            refresh,
            matcher,
        });
    }
    Ok(lanes)
}

/// A lane's `refresh` text: one line of 1 to [`MAX_REFRESH_CHARS`] characters that is not blank and holds no control character, kept as written.
fn check_refresh(text: String, name: &str, index: usize) -> Result<String, FoldError> {
    let at = format!("serial {} ({name}) refresh", index + 1);
    let count = text.chars().count();
    if count == 0 || count > MAX_REFRESH_CHARS || text.trim().is_empty() {
        return Err(invalid(format!(
            "{at} must have 1 to {MAX_REFRESH_CHARS} characters and not be blank"
        )));
    }
    if text.chars().any(char::is_control) {
        return Err(invalid(format!(
            "{at} must be one line without control characters"
        )));
    }
    Ok(text)
}

/// The regular expression of one glob, unanchored. A glob is a relative path of 1 to [`MAX_GLOB_CHARS`] characters: no leading `/`, no empty, `.` or `..` segment, and `**` only as a whole segment.
fn glob_regex(glob: &str, at: &str) -> Result<String, FoldError> {
    let refuse = |why: &str| invalid(format!("{at}: the glob {glob:?} {why}"));
    if glob.is_empty() || glob.chars().count() > MAX_GLOB_CHARS {
        return Err(refuse(&format!(
            "must have 1 to {MAX_GLOB_CHARS} characters"
        )));
    }
    let segments: Vec<&str> = glob.split('/').collect();
    if segments
        .iter()
        .any(|segment| segment.is_empty() || *segment == "." || *segment == "..")
    {
        return Err(refuse(
            "must be a relative path without empty, . or .. segments",
        ));
    }
    let last = segments.len() - 1;
    let mut out = String::new();
    for (index, segment) in segments.iter().enumerate() {
        if *segment == "**" {
            // `a/**/b` also matches `a/b`, and a trailing `**` needs at least one segment after the slash.
            out.push_str(if index == last {
                "[^/].*"
            } else {
                "(?:[^/]+/)*"
            });
            continue;
        }
        if segment.contains("**") {
            return Err(refuse("may use ** only as a whole path segment"));
        }
        for character in segment.chars() {
            match character {
                '*' => out.push_str("[^/]*"),
                '?' => out.push_str("[^/]"),
                other => out.push_str(&regex::escape(&other.to_string())),
            }
        }
        if index != last {
            out.push('/');
        }
    }
    Ok(out)
}

fn files_pattern(pattern: &str, at: &str) -> Result<Regex, FoldError> {
    if pattern.chars().count() > MAX_PATTERN_CHARS {
        return Err(invalid(format!(
            "{at} must be at most {MAX_PATTERN_CHARS} characters"
        )));
    }
    regex::RegexBuilder::new(pattern)
        .size_limit(MAX_PATTERN_BYTES)
        .build()
        .map_err(|_| invalid(format!("{at} is not a valid regular expression")))
}

/// The raw texts a check run's title is chosen from; the store gathers them in one read.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct RunTitleParts<'a> {
    /// The titles of the members of the review batch the run checked or will check, in member order; empty for any other run.
    pub batch_titles: &'a [String],
    /// The message of the changeset a direct change's run checks.
    pub changeset_message: Option<&'a str>,
    /// The title of the proposal the run checks, or of the proposal its passing creates.
    pub proposal_title: Option<&'a str>,
    /// The title of the run's task.
    pub task_title: Option<&'a str>,
}

/// The separator between the member titles of a batch run.
const BATCH_TITLE_SEPARATOR: &str = " · ";

/// The title a list of runs shows for a run: the member titles of a review batch joined with ` · `, else the first line of the changeset message of a direct change, else the proposal title, else the task title. A text that is empty after trimming counts as absent, and a result has at most [`FIRST_LINE_LEN`] characters. `None` when no part gives a title.
pub fn run_title(parts: &RunTitleParts<'_>) -> Option<String> {
    let members: Vec<&str> = parts
        .batch_titles
        .iter()
        .map(|title| title.trim())
        .filter(|title| !title.is_empty())
        .collect();
    if !members.is_empty() {
        return Some(shorten(
            &members.join(BATCH_TITLE_SEPARATOR),
            FIRST_LINE_LEN,
        ));
    }
    let single = |text: Option<&str>| {
        let text = text?.trim();
        (!text.is_empty()).then(|| shorten(text, FIRST_LINE_LEN))
    };
    parts
        .changeset_message
        .map(first_line)
        .filter(|line| !line.is_empty())
        .or_else(|| single(parts.proposal_title))
        .or_else(|| single(parts.task_title))
}

/// Why fold cancelled a run when the actor did not cancel the run itself: the run stores it as `cancel_cause` (and `cancel_stopped_worker`) next to `cancelled_by`, `checks.finished` carries it as `cause` (and `stopped_worker`), and the notice to the run's owner names it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum CancelCause {
    /// The actor stopped or parked this worker, or sent its task back, and the run lost its reader.
    WorkerStop(AgentName),
    /// The actor paused the project.
    ProjectPause,
}

impl CancelCause {
    /// The `cause` value of `checks.finished`.
    pub fn as_str(&self) -> &'static str {
        match self {
            Self::WorkerStop(_) => "worker_stop",
            Self::ProjectPause => "project_pause",
        }
    }

    /// The cause and the actor in words, such as `the stop of core-worker-42 by core-lead`.
    pub fn describe(&self, by: &EventActor) -> String {
        match self {
            Self::WorkerStop(agent) => format!("the stop of {agent} by {}", by.as_str()),
            Self::ProjectPause => format!("the pause of the project by {}", by.as_str()),
        }
    }

    /// The keys that `checks.finished` adds for the cause.
    pub fn event_data(&self) -> serde_json::Value {
        match self {
            Self::WorkerStop(agent) => {
                serde_json::json!({ "cause": self.as_str(), "stopped_worker": agent.as_str() })
            }
            Self::ProjectPause => serde_json::json!({ "cause": self.as_str() }),
        }
    }

    /// The worker a `worker_stop` names, which the run stores next to the cause text.
    pub fn stopped_worker(&self) -> Option<&AgentName> {
        match self {
            Self::WorkerStop(agent) => Some(agent),
            Self::ProjectPause => None,
        }
    }

    /// The cause that the stored `cause` text and stopped worker name, as [`CancelCause::as_str`] and [`CancelCause::stopped_worker`] write them. `None` for an unknown text, for a `worker_stop` without a valid worker, and for a `project_pause` that names a worker.
    pub fn parse(cause: &str, stopped_worker: Option<&str>) -> Option<Self> {
        match (cause, stopped_worker) {
            ("worker_stop", Some(agent)) => AgentName::parse(agent).ok().map(Self::WorkerStop),
            ("project_pause", None) => Some(Self::ProjectPause),
            _ => None,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::object::ObjectHash;
    use crate::tree::EntryKind;
    use proptest::prelude::*;

    const EXAMPLE: &str = r#"
[setup]
run = "bun install --frozen-lockfile"

[[check]]
name  = "test"
run   = "bun run test"
files = "\\.(ts|tsx)$"

[[check]]
name     = "format"
run      = "bunx biome check ."
required = false

[[check]]
name  = "e2e"
run   = "bun run test:e2e"
stage = "integration"
"#;

    fn paths(list: &[&str]) -> Vec<String> {
        list.iter().map(|path| (*path).to_owned()).collect()
    }

    #[test]
    fn the_example_file_parses_with_its_defaults() {
        let file = ChecksFile::parse(EXAMPLE).unwrap();
        assert_eq!(file.setup.as_deref(), Some("bun install --frozen-lockfile"));
        let names: Vec<_> = file.checks.iter().map(|c| c.name.as_str()).collect();
        assert_eq!(names, ["test", "format", "e2e"]);
        assert!(file.checks[0].required);
        assert_eq!(file.checks[0].stages, [Stage::Proposal]);
        assert!(!file.checks[1].required);
        assert_eq!(file.checks[2].stages, [Stage::Integration]);
        assert!(file.has_stage(Stage::Integration));
    }

    #[test]
    fn a_pattern_limits_its_check_to_matching_changes() {
        let file = ChecksFile::parse(EXAMPLE).unwrap();
        let plan = file.plan(Stage::Proposal, &paths(&["README.md"]));
        assert_eq!(plan.len(), 2);
        assert!(!plan[0].runs, "no .ts file changed");
        assert!(plan[1].runs, "a check without a pattern always runs");
        let plan = file.plan(Stage::Proposal, &paths(&["web/src/board.tsx"]));
        assert!(plan[0].runs);
        let plan = file.plan(Stage::Integration, &[]);
        assert_eq!(plan.len(), 1);
        assert!(runs_any(&plan));
    }

    #[test]
    fn a_stage_list_runs_the_check_in_each_listed_stage() {
        let file = ChecksFile::parse(
            "[[check]]\nname = \"both\"\nrun = \"x\"\nstage = [\"proposal\", \"integration\"]\n[[check]]\nname = \"one\"\nrun = \"y\"\nstage = [\"integration\"]\n[[check]]\nname = \"text\"\nrun = \"z\"\nstage = \"integration\"\n[[check]]\nname = \"plain\"\nrun = \"w\"\n",
        )
        .unwrap();
        assert_eq!(file.checks[0].stages, [Stage::Proposal, Stage::Integration]);
        assert_eq!(file.checks[1].stages, file.checks[2].stages);
        let name = |stage| -> Vec<&str> {
            file.plan(stage, &[])
                .iter()
                .map(|p| p.check.name.as_str())
                .collect()
        };
        assert_eq!(name(Stage::Proposal), ["both", "plain"]);
        assert_eq!(name(Stage::Integration), ["both", "one", "text"]);
        let only = ChecksFile::parse(
            "[[check]]\nname = \"a\"\nrun = \"x\"\nstage = [\"proposal\", \"integration\"]\n",
        )
        .unwrap();
        assert!(only.has_stage(Stage::Proposal) && only.has_stage(Stage::Integration));
    }

    fn refused(text: &str) -> String {
        let error = ChecksFile::parse(text).unwrap_err();
        assert_eq!(error.code(), codes::CHECKS_FILE_INVALID, "{text}");
        error.message().to_owned()
    }

    #[test]
    fn a_setup_with_only_run_is_for_every_folder_kind() {
        let file = ChecksFile::parse("[setup]\nrun = \"bun install\"\n").unwrap();
        assert_eq!(file.setup.as_deref(), Some("bun install"));
        assert_eq!(file.setup_scope.folders, FolderKind::ALL);
        assert!(file.setup_scope.files.is_none() && file.setup_scope.timeout.is_none());
        assert!(file.cleanup.is_none());
        let none = ChecksFile::parse("").unwrap();
        assert!(none.setup.is_none());
        assert_eq!(none.setup_scope.folders, FolderKind::ALL);
    }

    #[test]
    fn a_setup_takes_for_files_and_timeout() {
        let file = ChecksFile::parse(
            "[setup]\nrun = \"x\"\nfor = [\"review\", \"check\"]\nfiles = \"^web/\"\ntimeout = \"5m\"\n",
        )
        .unwrap();
        let scope = &file.setup_scope;
        assert_eq!(scope.folders, [FolderKind::Review, FolderKind::Check]);
        let files = scope.files.as_ref().unwrap();
        assert!(files.is_match("web/src/a.ts") && !files.is_match("crates/a.rs"));
        assert_eq!(scope.timeout, Some(Duration::from_secs(300)));
    }

    #[test]
    fn a_cleanup_takes_run_for_and_timeout() {
        let plain = ChecksFile::parse("[cleanup]\nrun = \"docker compose down\"\n").unwrap();
        assert_eq!(
            plain.cleanup,
            Some(Cleanup {
                run: "docker compose down".to_owned(),
                folders: FolderKind::ALL.to_vec(),
                timeout: None,
            })
        );
        assert!(plain.setup.is_none());
        let full =
            ChecksFile::parse("[cleanup]\nrun = \"x\"\nfor = [\"workspace\"]\ntimeout = \"90s\"\n")
                .unwrap();
        let cleanup = full.cleanup.unwrap();
        assert_eq!(cleanup.folders, [FolderKind::Workspace]);
        assert_eq!(cleanup.timeout, Some(Duration::from_secs(90)));
    }

    #[test]
    fn a_bad_for_names_its_line_and_section() {
        for section in ["setup", "cleanup"] {
            for (value, part) in [
                ("[]", "must not be empty"),
                ("[\"later\"]", "check, workspace or review, not \"later\""),
                ("[\"check\", \"review\", \"check\"]", "check twice"),
            ] {
                let message = refused(&format!("# c\n[{section}]\nrun = \"x\"\nfor = {value}\n"));
                assert!(
                    message.contains(&format!("line 4: [{section}] for")) && message.contains(part),
                    "{message}"
                );
            }
            let message = refused(&format!("[{section}]\nrun = \"x\"\nfor = \"check\"\n"));
            assert!(message.contains("line 3"), "{message}");
            let message = refused(&format!("[{section}]\nrun = \"x\"\nfor = [3]\n"));
            assert!(message.contains("line 3"), "{message}");
        }
    }

    #[test]
    fn a_bad_timeout_or_files_of_a_setup_or_cleanup_names_its_line() {
        for section in ["setup", "cleanup"] {
            for bad in ["\"0s\"", "\"25h\"", "\"10\"", "\"x\"", "\"\""] {
                let message = refused(&format!("[{section}]\nrun = \"x\"\n\ntimeout = {bad}\n"));
                assert!(
                    message.contains(&format!("line 4: [{section}] timeout is a whole number")),
                    "{message}"
                );
            }
            let message = refused(&format!("[{section}]\nrun = \"x\"\ntimeout = 90\n"));
            assert!(message.contains("line 3"), "{message}");
            let message = refused(&format!("[{section}]\nrun = \" \"\n"));
            assert!(
                message.contains(&format!("[{section}] run must not be empty")),
                "{message}"
            );
        }
        let message = refused("[setup]\nrun = \"x\"\nfiles = \"(\"\n");
        assert!(
            message.contains("line 3: [setup] files is not a valid regular expression"),
            "{message}"
        );
        let long = "a".repeat(MAX_PATTERN_CHARS + 1);
        let message = refused(&format!("[setup]\nrun = \"x\"\nfiles = \"{long}\"\n"));
        assert!(
            message.contains("line 3: [setup] files must be at most"),
            "{message}"
        );
        let message = refused("[setup]\nrun = \"x\"\nfiles = 3\n");
        assert!(message.contains("line 3"), "{message}");
    }

    #[test]
    fn a_cleanup_has_no_files_and_unknown_keys_are_refused() {
        let message = refused("[cleanup]\nrun = \"x\"\nfiles = \"^a\"\n");
        assert!(
            message.contains("line 3") && message.contains("files"),
            "{message}"
        );
        let message = refused("[setup]\nrun = \"x\"\nonly = true\n");
        assert!(message.contains("line 3"), "{message}");
        let message = refused("[cleanup]\n");
        assert!(message.contains("run"), "{message}");
        let message = refused("[cleanup]\nrun = \"x\"\n[cleanup]\nrun = \"y\"\n");
        assert!(message.contains("line"), "{message}");
    }

    #[test]
    fn an_empty_unknown_or_repeated_stage_names_its_check() {
        for (stage, part) in [
            ("[]", "must not be empty"),
            ("[\"later\"]", "proposal, integration or a list of both"),
            ("\"later\"", "proposal, integration or a list of both"),
            ("[\"proposal\", \"proposal\"]", "proposal twice"),
            (
                "[\"integration\", \"proposal\", \"integration\"]",
                "integration twice",
            ),
        ] {
            let text = format!("[[check]]\nname = \"t\"\nrun = \"x\"\nstage = {stage}\n");
            let error = ChecksFile::parse(&text).unwrap_err();
            assert_eq!(error.code(), codes::CHECKS_FILE_INVALID, "{stage}");
            assert!(
                error.message().contains("check 1 (t): stage"),
                "{}",
                error.message()
            );
            assert!(error.message().contains(part), "{}", error.message());
            assert!(!error.message().contains("later"), "{}", error.message());
        }
        for stage in ["3", "[\"proposal\", 3]"] {
            let text = format!("[[check]]\nname = \"t\"\nrun = \"x\"\nstage = {stage}\n");
            let error = ChecksFile::parse(&text).unwrap_err();
            assert_eq!(error.code(), codes::CHECKS_FILE_INVALID, "{stage}");
            assert!(
                error
                    .message()
                    .contains("line 4: proposal, integration or a list of them"),
                "{}",
                error.message()
            );
            assert!(!error.message().contains("RawStage"), "{}", error.message());
        }
    }

    #[test]
    fn an_empty_file_has_no_checks() {
        let file = ChecksFile::parse("").unwrap();
        assert!(file.setup.is_none());
        assert!(file.checks.is_empty());
        assert!(!runs_any(&file.plan(Stage::Proposal, &paths(&["a"]))));
    }

    #[test]
    fn unknown_keys_and_bad_values_are_refused() {
        for text in [
            "[[check]]\nname = \"t\"\nrun = \"x\"\nrequire = false\n",
            "[[check]]\nname = \"t\"\nrun = \"x\"\nstage = \"later\"\n",
            "[[check]]\nname = \"t\"\nrun = \"  \"\n",
            "[[check]]\nname = \"has space\"\nrun = \"x\"\n",
            "[[check]]\nname = \"\"\nrun = \"x\"\n",
            "[[check]]\nname = \"t\"\nrun = \"x\"\n[[check]]\nname = \"t\"\nrun = \"y\"\n",
            "[[check]]\nname = \"t\"\nrun = \"x\"\nfiles = \"(\"\n",
            "[setup]\nrun = \"\"\n",
            "[setup]\nrun = \"x\"\ncache = true\n",
            "[[check]]\nrun = \"x\"\n",
            "checks = 1\n",
            "[[check]\n",
        ] {
            let error = ChecksFile::parse(text).unwrap_err();
            assert_eq!(error.code(), codes::CHECKS_FILE_INVALID, "{text}");
            assert!(error.message().starts_with(CHECKS_FILE));
        }
        let error = ChecksFile::parse("[[check]]\nname = \"t\"\nrun = \"x\"\nrequire = false\n")
            .unwrap_err();
        assert!(error.message().contains("line 4"), "{}", error.message());
    }

    #[test]
    fn a_timeout_is_a_number_and_a_unit_and_a_bad_one_names_its_line() {
        let file = ChecksFile::parse(
            "[[check]]\nname = \"e2e\"\nrun = \"x\"\ntimeout = \"10m\"\n[[check]]\nname = \"t\"\nrun = \"y\"\n",
        )
        .unwrap();
        assert_eq!(file.checks[0].timeout, Some(Duration::from_secs(600)));
        assert_eq!(file.checks[1].timeout, None);
        assert_eq!(parse_timeout("90s"), Some(Duration::from_secs(90)));
        assert_eq!(parse_timeout("2h"), Some(Duration::from_secs(7200)));
        assert_eq!(parse_timeout("24h"), Some(Duration::from_secs(86_400)));
        for bad in [
            "10", "0s", "25h", "10 m", "ten", "m", "1.5h", "-1s", "", "9999999s",
        ] {
            assert_eq!(parse_timeout(bad), None, "{bad}");
        }
        let error = ChecksFile::parse(
            "[[check]]\nname = \"e2e\"\nrun = \"x\"\ntimeout = \"ten minutes\"\n",
        )
        .unwrap_err();
        assert_eq!(error.code(), codes::CHECKS_FILE_INVALID);
        assert!(error.message().contains("line 4"), "{}", error.message());
        assert!(
            error.message().contains("(e2e) timeout"),
            "{}",
            error.message()
        );
        let number = ChecksFile::parse("[[check]]\nname = \"e2e\"\nrun = \"x\"\ntimeout = 600\n")
            .unwrap_err();
        assert!(number.message().contains("line 4"), "{}", number.message());
    }

    #[test]
    fn max_parallel_is_a_whole_number_of_one_or_more() {
        let file = ChecksFile::parse(
            "[[check]]\nname = \"py\"\nrun = \"x\"\nmax_parallel = 2\n[[check]]\nname = \"t\"\nrun = \"y\"\n",
        )
        .unwrap();
        assert_eq!(file.checks[0].max_parallel, NonZeroUsize::new(2));
        assert_eq!(file.checks[1].max_parallel, None);
        for bad in ["0", "-1", "\"2\"", "1.5", "true"] {
            let error = ChecksFile::parse(&format!(
                "[[check]]\nname = \"py\"\nrun = \"x\"\nmax_parallel = {bad}\n"
            ))
            .unwrap_err();
            assert_eq!(error.code(), codes::CHECKS_FILE_INVALID, "{bad}");
            assert!(
                error
                    .message()
                    .contains("line 4: check 1 (py) max_parallel"),
                "{bad}: {}",
                error.message()
            );
        }
    }

    #[test]
    fn max_parallel_runs_is_a_whole_number_of_one_or_more_under_runs() {
        let check = "[[check]]\nname = \"t\"\nrun = \"y\"\n";
        assert_eq!(ChecksFile::parse(check).unwrap().max_parallel_runs, None);
        let empty = ChecksFile::parse(&format!("[runs]\n{check}")).unwrap();
        assert_eq!(empty.max_parallel_runs, None);
        let limited =
            ChecksFile::parse(&format!("[runs]\nmax_parallel_runs = 2\n{check}")).unwrap();
        assert_eq!(limited.max_parallel_runs, NonZeroUsize::new(2));
        for bad in ["0", "-1", "\"2\"", "1.5", "true"] {
            let message = refusal(&format!("[runs]\nmax_parallel_runs = {bad}\n{check}"));
            assert!(
                message.contains("line 2: [runs] max_parallel_runs is a whole number"),
                "{bad}: {message}"
            );
        }
        let unknown = refusal(&format!("[runs]\nmax_parallel = 2\n{check}"));
        assert!(unknown.contains("line 2"), "{unknown}");
    }

    #[test]
    fn build_slot_wait_is_a_duration_under_runs() {
        let check = "[[check]]\nname = \"t\"\nrun = \"y\"\n";
        assert_eq!(ChecksFile::parse(check).unwrap().build_slot_wait, None);
        let empty = ChecksFile::parse(&format!("[runs]\n{check}")).unwrap();
        assert_eq!(empty.build_slot_wait, None);
        let set = ChecksFile::parse(&format!("[runs]\nbuild_slot_wait = \"3h\"\n{check}")).unwrap();
        assert_eq!(set.build_slot_wait, Some(Duration::from_secs(3 * 3600)));
        assert_eq!(set.max_parallel_runs, None);
        for bad in ["\"0s\"", "\"two hours\"", "\"25h\"", "7200", "true"] {
            let message = refusal(&format!("[runs]\nbuild_slot_wait = {bad}\n{check}"));
            assert!(
                message.contains("line 2: [runs] build_slot_wait is a whole number and s, m or h"),
                "{bad}: {message}"
            );
        }
        assert!(BUILD_SLOT_WAIT > CHECK_TIMEOUT);
    }

    #[test]
    fn a_preview_section_keeps_its_commands_and_url() {
        let file = ChecksFile::parse(&format!(
            "{EXAMPLE}\n[preview]\nup = \"docker compose up -d\"\nseed = \"make seed\"\ndown = \"docker compose down\"\nurl = \"http://localhost:8080/app\"\n"
        ))
        .unwrap();
        assert_eq!(
            file.preview,
            Some(Preview {
                up: "docker compose up -d".to_owned(),
                seed: Some("make seed".to_owned()),
                down: Some("docker compose down".to_owned()),
                url: "http://localhost:8080/app".to_owned(),
            })
        );
        assert_eq!(file.checks.len(), 3);
        let short = ChecksFile::parse("[preview]\nup = \"up\"\nurl = \"https://dev.local\"\n")
            .unwrap()
            .preview
            .unwrap();
        assert_eq!((short.seed, short.down), (None, None));
        assert_eq!(ChecksFile::parse(EXAMPLE).unwrap().preview, None);
    }

    #[test]
    fn a_preview_without_up_or_url_or_with_a_bad_value_is_refused() {
        for (text, part) in [
            ("[preview]\nup = \"up\"\n", "[preview] url is required"),
            (
                "[preview]\nurl = \"http://localhost\"\n",
                "[preview] up is required",
            ),
            ("[preview]\n", "[preview] up is required"),
            (
                "[preview]\nup = \"up\"\nurl = \"http://localhost\"\nport = 8080\n",
                "line 4: unknown field `port`",
            ),
            (
                "[preview]\nup = \" \"\nurl = \"http://localhost\"\n",
                "[preview] up must not be empty",
            ),
            (
                "[preview]\nup = \"up\"\nseed = \"\"\nurl = \"http://localhost\"\n",
                "[preview] seed must not be empty",
            ),
            (
                "[preview]\nup = \"up\"\ndown = \"\"\nurl = \"http://localhost\"\n",
                "[preview] down must not be empty",
            ),
            (
                "[preview]\nup = \"up\"\nurl = \"\"\n",
                "[preview] url is an http://",
            ),
            (
                "[preview]\nup = \"up\"\nurl = \"localhost:8080\"\n",
                "[preview] url is an http://",
            ),
            (
                "[preview]\nup = \"up\"\nurl = \"ftp://host\"\n",
                "[preview] url is an http://",
            ),
            (
                "[preview]\nup = \"up\"\nurl = \"http://a b\"\n",
                "[preview] url is an http://",
            ),
            (
                "[preview]\nup = \"up\"\nurl = \"http://a\\nb\"\n",
                "[preview] url is an http://",
            ),
            ("[preview]\nup = 1\nurl = \"http://a\"\n", "line 2"),
            ("[[preview]]\nup = \"up\"\nurl = \"http://a\"\n", "line 1"),
        ] {
            let message = refusal(text);
            assert!(message.contains(part), "{text}: {message}");
        }
        let long = format!("http://{}", "a".repeat(MAX_PREVIEW_URL_CHARS));
        assert!(
            refusal(&format!("[preview]\nup = \"up\"\nurl = \"{long}\"\n"))
                .contains("at most 2000")
        );
        let longest = format!("http://{}", "é".repeat(MAX_PREVIEW_URL_CHARS - 7));
        let file =
            ChecksFile::parse(&format!("[preview]\nup = \"up\"\nurl = \"{longest}\"\n")).unwrap();
        assert_eq!(file.preview.unwrap().url, longest);
    }

    #[test]
    fn too_many_checks_are_refused() {
        let text: String = (0..=MAX_CHECKS)
            .map(|n| format!("[[check]]\nname = \"c{n}\"\nrun = \"true\"\n"))
            .collect();
        assert_eq!(
            ChecksFile::parse(&text).unwrap_err().code(),
            codes::CHECKS_FILE_INVALID
        );
    }

    #[test]
    fn a_file_over_the_size_limit_is_refused() {
        let comment = format!("# {}\n", "x".repeat(MAX_FILE_BYTES));
        let error = ChecksFile::parse(&comment).unwrap_err();
        assert_eq!(error.code(), codes::CHECKS_FILE_INVALID);
        assert!(
            error.message().contains("at most 256 KiB"),
            "{}",
            error.message()
        );
        let fits = format!("# {}\n", "x".repeat(MAX_FILE_BYTES - 4));
        assert!(ChecksFile::parse(&fits).unwrap().checks.is_empty());
    }

    #[test]
    fn a_long_run_or_pattern_is_refused() {
        let run = "x".repeat(MAX_RUN_CHARS + 1);
        let text = format!("[[check]]\nname = \"t\"\nrun = \"{run}\"\n");
        assert!(ChecksFile::parse(&text).is_err());
        let files = "a".repeat(MAX_PATTERN_CHARS + 1);
        let text = format!("[[check]]\nname = \"t\"\nrun = \"x\"\nfiles = \"{files}\"\n");
        assert!(ChecksFile::parse(&text).is_err());
    }

    #[test]
    fn the_names_round_trip() {
        for stage in Stage::ALL {
            assert_eq!(Stage::parse(stage.as_str()), Some(stage));
        }
        assert_eq!(Stage::parse("main"), None);
        for purpose in Purpose::ALL {
            assert_eq!(Purpose::parse(purpose.as_str()), Some(purpose));
        }
        for state in RunState::ALL {
            assert_eq!(RunState::parse(state.as_str()), Some(state));
        }
        for reason in RunReason::ALL {
            assert_eq!(RunReason::parse(reason.as_str()), Some(reason));
        }
        for outcome in Outcome::ALL {
            assert_eq!(Outcome::parse(outcome.as_str()), Some(outcome));
        }
        assert!(Outcome::TimedOut.is_failure() && Outcome::Failed.is_failure());
        assert!(!Outcome::Skipped.is_failure() && !Outcome::NotRun.is_failure());
    }

    #[test]
    fn a_change_of_the_file_entry_is_a_change_of_the_checks() {
        let entry = |byte| FlatEntry {
            kind: EntryKind::File,
            hash: ObjectHash::from_bytes([byte; 32]),
        };
        assert!(!checks_file_changed(None, None));
        assert!(!checks_file_changed(Some(&entry(1)), Some(&entry(1))));
        assert!(checks_file_changed(None, Some(&entry(1))));
        assert!(checks_file_changed(Some(&entry(1)), None));
        assert!(checks_file_changed(Some(&entry(1)), Some(&entry(2))));
    }

    proptest! {
        #[test]
        fn parse_never_panics(text in ".{0,400}") {
            let _ = ChecksFile::parse(&text);
        }

        #[test]
        fn a_generated_file_parses_and_plans_every_check(
            checks in proptest::collection::vec(("[a-z][a-z0-9_-]{0,12}", any::<bool>(), any::<bool>()), 0..8),
            changed in proptest::collection::vec("[a-z]{1,8}\\.(rs|ts|md)", 0..5),
        ) {
            let mut seen = HashSet::new();
            let mut text = String::new();
            for (name, required, integration) in &checks {
                if !seen.insert(name.clone()) {
                    continue;
                }
                let stage = if *integration { "integration" } else { "proposal" };
                text.push_str(&format!(
                    "[[check]]\nname = \"{name}\"\nrun = \"true\"\nrequired = {required}\nstage = \"{stage}\"\n"
                ));
            }
            let file = ChecksFile::parse(&text).unwrap();
            prop_assert_eq!(file.checks.len(), seen.len());
            let proposal = file.plan(Stage::Proposal, &changed);
            let integration = file.plan(Stage::Integration, &changed);
            prop_assert_eq!(proposal.len() + integration.len(), file.checks.len());
            prop_assert!(proposal.iter().chain(&integration).all(|planned| planned.runs));
        }

        #[test]
        fn a_pattern_runs_exactly_when_a_path_matches(
            changed in proptest::collection::vec("[a-z]{1,6}\\.(rs|ts)", 0..6),
        ) {
            let file = ChecksFile::parse(
                "[[check]]\nname = \"rust\"\nrun = \"cargo test\"\nfiles = \"\\\\.rs$\"\n",
            )
            .unwrap();
            let plan = file.plan(Stage::Proposal, &changed);
            prop_assert_eq!(plan[0].runs, changed.iter().any(|path| path.ends_with(".rs")));
        }
    }

    const LANES: &str = r#"
[[serial]]
name  = "migrations"
paths = ["**/alembic/versions/*.py", "crates/fold-store/migrations/**"]

[[serial]]
name  = "lockfiles"
paths = ["Cargo.lock", "web/bun.lock", "crates/fold-store/migrations/project/*.sql"]
"#;

    fn refusal(text: &str) -> String {
        let error = ChecksFile::parse(text).unwrap_err();
        assert_eq!(error.code(), codes::CHECKS_FILE_INVALID);
        error.message().to_owned()
    }

    fn lane(globs: &str) -> String {
        format!("[[serial]]\nname = \"m\"\npaths = {globs}\n")
    }

    #[test]
    fn serial_lanes_parse_in_file_order() {
        let file = ChecksFile::parse(LANES).unwrap();
        let names: Vec<_> = file.lanes.iter().map(|lane| lane.name.as_str()).collect();
        assert_eq!(names, ["migrations", "lockfiles"]);
        assert_eq!(
            file.lanes[1].paths,
            [
                "Cargo.lock",
                "web/bun.lock",
                "crates/fold-store/migrations/project/*.sql"
            ]
        );
        assert!(file.checks.is_empty());
        assert!(ChecksFile::parse(EXAMPLE).unwrap().lanes.is_empty());
    }

    #[test]
    fn a_glob_matches_whole_paths_by_segment() {
        let file = ChecksFile::parse(LANES).unwrap();
        let migrations = &file.lanes[0];
        assert!(migrations.matches("api/alembic/versions/0001_init.py"));
        assert!(migrations.matches("alembic/versions/0001_init.py"));
        assert!(
            !migrations.matches("alembic/versions/sub/0001_init.py"),
            "* stays in one segment"
        );
        assert!(
            !migrations.matches("alembic/versions/0001_init.pyc"),
            "the glob matches the whole path"
        );
        assert!(migrations.matches("crates/fold-store/migrations/project/1_a.sql"));
        assert!(
            !migrations.matches("crates/fold-store/migrations"),
            "a trailing ** needs a path below"
        );
        let lockfiles = &file.lanes[1];
        assert!(lockfiles.matches("Cargo.lock"));
        assert!(!lockfiles.matches("sub/Cargo.lock"));
        assert!(!lockfiles.matches("web/bun_lock"), "a dot is literal");
        let single = ChecksFile::parse(&lane(r#"["a/**/b", "x?.txt", "**"]"#)).unwrap();
        assert!(single.lanes[0].matches("a/b"));
        assert!(single.lanes[0].matches("a/c/d/b"));
        assert!(single.lanes[0].matches("x1.txt"));
        assert!(single.lanes[0].matches("anything/at/all"));
    }

    #[test]
    fn a_change_belongs_to_the_first_lane_whose_glob_it_touches() {
        let file = ChecksFile::parse(LANES).unwrap();
        let of = |changed: &[&str]| file.lane_of(&paths(changed)).map(|lane| lane.name.clone());
        assert_eq!(of(&["README.md"]), None);
        assert_eq!(of(&[]), None);
        assert_eq!(
            of(&["README.md", "Cargo.lock"]),
            Some("lockfiles".to_owned())
        );
        assert_eq!(
            of(&["Cargo.lock", "api/alembic/versions/2.py"]),
            Some("migrations".to_owned())
        );
        assert_eq!(
            of(&["crates/fold-store/migrations/project/1_a.sql"]),
            Some("migrations".to_owned()),
            "a path of two lanes goes to the first lane in file order"
        );
    }

    #[test]
    fn a_lane_refresh_is_one_line_kept_as_written() {
        let with = |text: &str| format!("{}refresh = {text:?}\n", lane(r#"["m/**"]"#));
        let file =
            ChecksFile::parse(&with(" regenerate the migration on the current head ")).unwrap();
        assert_eq!(
            file.lanes[0].refresh.as_deref(),
            Some(" regenerate the migration on the current head ")
        );
        assert_eq!(
            ChecksFile::parse(&lane(r#"["m/**"]"#)).unwrap().lanes[0].refresh,
            None
        );
        let longest = "é".repeat(MAX_REFRESH_CHARS);
        let file = ChecksFile::parse(&with(&longest)).unwrap();
        assert_eq!(file.lanes[0].refresh.as_deref(), Some(longest.as_str()));
        for text in ["", "   ", &"a".repeat(MAX_REFRESH_CHARS + 1)] {
            assert!(
                refusal(&with(text))
                    .contains("serial 1 (m) refresh must have 1 to 1000 characters"),
                "{text:?}"
            );
        }
        for text in ["redo\nit", "redo\tit"] {
            assert!(
                refusal(&with(text))
                    .contains("refresh must be one line without control characters"),
                "{text:?}"
            );
        }
    }

    #[test]
    fn each_invalid_lane_is_refused_with_its_reason() {
        assert!(refusal("[[serial]]\nname = \"m\"\n").contains("paths"));
        assert!(
            refusal("[[serial]]\nname = \"m\"\npaths = [\"a\"]\nfiles = \"x\"\n")
                .contains("unknown field")
        );
        assert!(refusal(&lane("[]")).contains("at least one glob"));
        assert!(
            refusal("[[serial]]\nname = \"bad name\"\npaths = [\"a\"]\n")
                .contains("serial 1: a name is")
        );
        assert!(
            refusal(&format!("{}{}", lane(r#"["a"]"#), lane(r#"["b"]"#)))
                .contains("serial 2: the lane name m is used twice")
        );
        let many: Vec<String> = (0..=MAX_LANE_GLOBS)
            .map(|n| format!("\"d{n}/*\""))
            .collect();
        assert!(refusal(&lane(&format!("[{}]", many.join(",")))).contains("at most 64 globs"));
        let lanes: String = (0..=MAX_LANES)
            .map(|n| format!("[[serial]]\nname = \"l{n}\"\npaths = [\"a\"]\n"))
            .collect();
        assert!(refusal(&lanes).contains("at most 16 serial lanes"));
        assert!(refusal(&lane(r#"[""]"#)).contains("must have 1 to 500 characters"));
        assert!(
            refusal(&lane(&format!("[\"{}\"]", "a".repeat(MAX_GLOB_CHARS + 1))))
                .contains("must have 1 to 500")
        );
        for bad in ["/abs", "a//b", "a/./b", "../up", "trailing/"] {
            assert!(
                refusal(&lane(&format!("[\"{bad}\"]"))).contains("relative path"),
                "{bad}"
            );
        }
        assert!(refusal(&lane(r#"["a**/b"]"#)).contains("whole path segment"));
        assert!(refusal(&lane(r#"["a"]"#).replace("name = \"m\"\n", "")).contains("name"));
    }

    #[test]
    fn a_lane_name_may_equal_a_check_name() {
        let text = "[[check]]\nname = \"m\"\nrun = \"true\"\n".to_owned() + &lane(r#"["a"]"#);
        let file = ChecksFile::parse(&text).unwrap();
        assert_eq!(file.checks[0].name, "m");
        assert_eq!(file.lanes[0].name, "m");
    }

    fn titles(items: &[&str]) -> Vec<String> {
        items.iter().map(|title| (*title).to_owned()).collect()
    }

    #[test]
    fn a_run_title_prefers_the_batch_then_the_changeset_then_the_proposal_then_the_task() {
        let members = titles(&["Add queue", "Fix café"]);
        let all = RunTitleParts {
            batch_titles: &members,
            changeset_message: Some("Direct\n\nbody"),
            proposal_title: Some("Proposal"),
            task_title: Some("Task"),
        };
        assert_eq!(run_title(&all).unwrap(), "Add queue · Fix café");
        let no_batch = RunTitleParts {
            batch_titles: &[],
            ..all
        };
        assert_eq!(run_title(&no_batch).unwrap(), "Direct");
        let no_message = RunTitleParts {
            changeset_message: None,
            ..no_batch
        };
        assert_eq!(run_title(&no_message).unwrap(), "Proposal");
        let only_task = RunTitleParts {
            proposal_title: None,
            ..no_message
        };
        assert_eq!(run_title(&only_task).unwrap(), "Task");
        assert_eq!(run_title(&RunTitleParts::default()), None);
    }

    #[test]
    fn a_changeset_message_gives_its_first_line_and_an_empty_one_falls_through() {
        let parts = |message| RunTitleParts {
            changeset_message: Some(message),
            task_title: Some("Task"),
            ..RunTitleParts::default()
        };
        assert_eq!(run_title(&parts("Subject\r\n\r\nbody")).unwrap(), "Subject");
        assert_eq!(run_title(&parts("\n  \nSecond")).unwrap(), "Second");
        assert_eq!(run_title(&parts("")).unwrap(), "Task");
        assert_eq!(run_title(&parts(" \r\n ")).unwrap(), "Task");
    }

    #[test]
    fn an_empty_batch_or_empty_titles_fall_through_and_blank_members_are_skipped() {
        let blank = titles(&["", "  "]);
        let parts = RunTitleParts {
            batch_titles: &blank,
            proposal_title: Some("Proposal"),
            ..RunTitleParts::default()
        };
        assert_eq!(run_title(&parts).unwrap(), "Proposal");
        let some = titles(&["", " one ", "two"]);
        let parts = RunTitleParts {
            batch_titles: &some,
            ..parts
        };
        assert_eq!(run_title(&parts).unwrap(), "one · two");
    }

    #[test]
    fn a_run_title_is_cut_at_120_characters_never_inside_a_character() {
        let long = "é".repeat(130);
        let single = RunTitleParts {
            proposal_title: Some(&long),
            ..RunTitleParts::default()
        };
        let cut = run_title(&single).unwrap();
        assert_eq!(cut.chars().count(), 120);
        assert!(cut.ends_with('…') && cut.starts_with("éé"));
        let members = titles(&["日本語".repeat(30).as_str(), "日本語".repeat(30).as_str()]);
        let batch = RunTitleParts {
            batch_titles: &members,
            ..RunTitleParts::default()
        };
        assert_eq!(run_title(&batch).unwrap().chars().count(), 120);
        let exact = "x".repeat(120);
        let fits = RunTitleParts {
            task_title: Some(&exact),
            ..RunTitleParts::default()
        };
        assert_eq!(run_title(&fits).unwrap(), exact);
        let message = format!("{}\nrest", "ü".repeat(200));
        let direct = RunTitleParts {
            changeset_message: Some(&message),
            ..RunTitleParts::default()
        };
        assert_eq!(run_title(&direct).unwrap().chars().count(), 120);
    }

    #[test]
    fn a_cancel_cause_reads_back_from_the_text_it_writes() {
        let stop = CancelCause::WorkerStop(AgentName::parse("core-worker-42").unwrap());
        for cause in [stop, CancelCause::ProjectPause] {
            assert_eq!(
                CancelCause::parse(
                    cause.as_str(),
                    cause.stopped_worker().map(AgentName::as_str)
                ),
                Some(cause)
            );
        }
    }

    #[test]
    fn a_cancel_cause_describes_the_stop_or_the_pause_with_its_actor() {
        let lead = EventActor::parse("core-lead").unwrap();
        let stop = CancelCause::WorkerStop(AgentName::parse("core-worker-42").unwrap());
        assert_eq!(
            stop.describe(&lead),
            "the stop of core-worker-42 by core-lead"
        );
        assert_eq!(
            CancelCause::ProjectPause.describe(&lead),
            "the pause of the project by core-lead"
        );
    }

    #[test]
    fn a_cancel_cause_parses_the_stored_text_and_worker() {
        assert_eq!(
            CancelCause::parse("worker_stop", Some("core-worker-1")),
            Some(CancelCause::WorkerStop(
                AgentName::parse("core-worker-1").unwrap()
            ))
        );
        assert_eq!(
            CancelCause::parse("project_pause", None),
            Some(CancelCause::ProjectPause)
        );
        for (cause, worker) in [
            ("", None),
            ("other", None),
            ("other", Some("core-worker-1")),
            ("worker_stop", None),
            ("worker_stop", Some("NOT A NAME")),
            ("project_pause", Some("core-worker-1")),
        ] {
            assert_eq!(
                CancelCause::parse(cause, worker),
                None,
                "{cause} {worker:?}"
            );
        }
    }
}
