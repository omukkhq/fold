mod claude;
mod claude_setup;
mod commands;
mod context_window;
mod doctor;
mod fold_name;
mod git_identity;
mod guard;
mod hook;
mod init;
mod mcp;
mod news;
mod omp_agent;
mod omp_main;
mod output;
mod platform;
mod restart;
#[cfg(feature = "dev-seed")]
mod seed;
mod serve;
mod service;
mod shared_project;
mod shell_env;
mod shell_targets;
mod since_note;
mod status;
mod token;

use std::ffi::OsString;
use std::io::{self, Write};
use std::path::Path;

use clap::{Parser, Subcommand};

/// The release is a static musl binary, and musl's own allocator holds one lock for every thread, so parallel requests wait on each other.
#[global_allocator]
static ALLOCATOR: mimalloc::MiMalloc = mimalloc::MiMalloc;

#[derive(Parser)]
#[command(name = "fld", version)]
struct Cli {
    #[command(subcommand)]
    command: Option<Command>,
}

#[derive(Subcommand)]
enum Command {
    /// Create a project in a directory and register it; fld init --reset starts the project again with its setup, after it says what it keeps and moves into a backup and asks
    Init(init::InitArgs),
    /// Run the daemon in the foreground
    Serve(serve::ServeArgs),
    /// Connect a Claude Code session to the daemon over stdio, starting the daemon when needed
    Mcp(mcp::McpArgs),
    /// Check the host, the daemon and each project, and name the fix for every problem
    Doctor(doctor::DoctorArgs),
    /// Restart the daemon, so a newly installed fld takes over: through the service that fld setup installed, else in the background as fld claude starts it. Supervised workers stop and continue in their sessions
    Restart(restart::RestartArgs),
    /// Install the service that starts the daemon at login, then start it: a systemd user unit on Linux, a launchd agent on macOS. Then offer to add fold to Claude Code for your user
    Setup(service::SetupArgs),
    /// Delete unreferenced objects, prune checkpoints and remove closed workspace directories
    Gc(commands::gc::GcArgs),
    /// Start the daemon when needed, then continue the project's main agent: the Claude Code session that fld started last, or a new one
    Claude(claude::ClaudeArgs),
    /// Start the daemon when needed, then continue the project's main agent in your own omp window, for a project whose main role runs on omp: the omp session that fld omp started last, or a new one
    Omp(omp_main::OmpArgs),
    /// Start the daemon when needed, then a new Claude Code session as the project's main agent; fld new claude is the same, and fld new omp starts a new omp window as fld omp does
    New(claude::NewArgs),
    /// Subscribe an email address to fold release news; the address goes once to Omukk and fld does not keep it
    Subscribe(news::SubscribeArgs),
    /// Manage the tokens that sign humans in to the web interface from any browser; fld web signs you in on this machine
    Token(token::TokenArgs),
    /// Print a one-time link that signs you in to the web interface; it works once, for a few minutes, starting the daemon when needed
    Web(commands::web::WebArgs),
    /// Add, remove and list the remote Git repositories that fld push and fld pull sync fold main with
    Remote(commands::remote::RemoteArgs),
    /// Push fold main's Git history, one commit per revision, from the local branch to a Git remote's branch, without force; the remote's name can be left out when the project has only one
    Push(commands::remote::PushArgs),
    /// Manage the project's local Git branch: fld git branch <name> renames the branch that each integration commits fold main to
    Git(commands::git::GitArgs),
    /// Run a Claude Code hook; the settings that fld setup and fold's sessions get call these
    #[command(hide = true)]
    Hook(hook::HookArgs),
    /// Bring the commits of a Git remote's branch into fold main; a conflict becomes a sync task. The remote's name can be left out when the project has only one
    Pull(commands::remote::PullArgs),
    /// Send the project's events to webhooks, Slack or Discord: list, add, edit, remove, test and log the notice targets
    Notify(commands::notify::NotifyArgs),
    /// Pause every agent of the project: fold stops each worker, keeps its session and starts none until fld resume
    Pause(commands::pause::PauseArgs),
    /// Resume the agents of a paused project: each stopped worker runs again in its own session
    Resume(commands::pause::PauseArgs),
    /// Record your changes in the project folder on main as one change of yours; a conflict with the agents' work waits for the main agent. It names new files and new top-level folders and asks first; fld record --dry-run only shows the change
    Record(commands::record::RecordArgs),
    /// Stop tracking files of the project folder, as git rm --cached does: one revision of yours removes them from main from now on and leaves them on disk. Older revisions keep them, so a leaked secret still needs to be changed. Add them to .foldignore, or fld record records them again. fold's own lines in .fold/exclude leave out its skills and .claude/settings.local.json; a ! line in .foldignore, such as !/.claude/skills/fold/, keeps one of them tracked
    Untrack(commands::untrack::UntrackArgs),
    /// Leave paths out of fold and Git on this machine through .fold/exclude: fld exclude <path-or-pattern>... adds the line of each path or the pattern as it is, fld exclude --list lists the lines, fld exclude --remove <line>... takes them out
    Exclude(commands::exclude::ExcludeArgs),
    /// Share ignored files or folders, such as design files, with every workspace through read-only links; fld share --list lists them with the ignored paths workers cannot see. Many ignored files are secrets, so fold shares only the paths you name
    Share(commands::share::ShareArgs),
    /// Stop sharing paths with the workspaces; each workspace drops its link at its next sync
    Unshare(commands::share::UnshareArgs),
    /// Put your changes in the project folder aside, so the folder follows main; fld stash list shows the stash, newest first, and fld stash drop and fld stash clear drop entries for good
    Stash(commands::stash::StashArgs),
    /// Merge the newest stash entry into the project folder as it is now; a conflict writes conflict markers and keeps the entry until fld record
    Unstash(commands::stash::UnstashArgs),
    /// Put the project folder back to main: fold stashes your unrecorded changes as stash@{0} first and drops your change that waits for the main agent, with its merge workspace. Asks first
    Reset(commands::reset::ResetArgs),
    /// Put the named files or folders back to main's files, after the same safety stash. Asks first
    Restore(commands::reset::RestoreArgs),
    /// Show the project folder against main: the files fld record would record, what keeps the folder from following main with the next step, and the stash; it changes nothing
    Status(commands::folder_status::StatusArgs),
    /// Print this process's environment for the daemon, which runs it through the user's login shell at its start
    #[command(hide = true, name = "shell-env")]
    ShellEnv,
    /// Manage the workers that fold runs: fld worker restart <name> starts one again in a new Claude Code session
    Worker(commands::worker::WorkerArgs),
    /// Manage the project's check runs: fld checks cancel stops one running run, every running run of a task with --task, or every running run of the project with --all
    Checks(commands::checks::ChecksArgs),
    /// Draft, submit and decide exact goal versions; goal approval publishes no tasks
    Goal(commands::goals::GoalArgs),
    /// Inspect a milestone in its goal
    Milestone(commands::goals::MilestoneArgs),
    /// Inspect, approve and publish, or return an exact version of a main agent plan
    Plan(commands::plans::PlanArgs),
    /// List main's revisions, newest first, as the web app's repository screen shows them: id and title, then the proposal, task and author or what the revision is, and the time in your local time zone with the Git commit
    Log(commands::log::LogArgs),
    /// Print the project's conflict report from stored ids and paths: conflicted integrations by file against how often each file changed without a conflict, and the live tasks that touch the same paths; it changes nothing
    Conflicts(commands::conflicts::ConflictsArgs),
    /// Print what the project's supervised workers cost, from the values Claude Code reported: the total of all time, today and the last 7 days, the tokens, by role, by area and the top tasks; --since, --by and --task narrow it
    Cost(commands::cost::CostArgs),
    /// Run an experiment on one launch setting of a role, show each arm's numbers, and record the decision; adopting prints the config change for you to apply
    Experiment(commands::experiments::ExperimentArgs),
    /// Show the project's areas, or change an area's model or MCP servers: fld area show [NAME], fld area set NAME --model M --mcp a,b
    Area(commands::area::AreaArgs),
    /// Show or choose who starts the project's task workers: standard (the area leads) or compact (also the main agent, for a task whose area has no lead)
    TeamMode(commands::team::TeamModeArgs),
    /// Show, or turn on or off, the project's knowledge: the lessons and proposed rules the agents search and record
    Knowledge(commands::team::KnowledgeArgs),
    /// Print the path of an agent's Claude Code transcript, the file of its current session; --tail N prints the file's last N lines instead
    Transcript(commands::transcript::TranscriptArgs),
    /// Development helpers
    #[cfg(feature = "dev-seed")]
    #[command(hide = true)]
    Dev(seed::DevArgs),
    #[command(hide = true)]
    OmpAgent(omp_agent::Args),
    /// Manage native provider logins on the host or select an account for a project
    Account(commands::account::AccountArgs),
}

/// clap prints a parse outcome, including `--help` and `--version`, and exits with its own code; a failed write is a runtime error with exit code 1.
#[derive(Debug)]
enum Failure {
    Parse(clap::Error),
    Write(io::Error),
    Serve(serve::ServeError),
    Init(init::InitError),
    Mcp(mcp::McpError),
    Doctor(doctor::DoctorError),
    Service(service::ServiceError),
    Restart(restart::RestartError),
    Gc(commands::gc::GcError),
    Claude(claude::ClaudeError),
    Token(token::TokenError),
    News(news::NewsError),
    Remote(commands::remote::RemoteError),
    #[cfg(feature = "dev-seed")]
    Seed(seed::SeedError),
    Account(commands::account::AccountError),
    Shared(shared_project::SharedError),
}

/// The name of each host command, which only a project's owner runs in its folder, and the folder it acts on when it names one; `None` for the other commands, which a shared project's socket serves or refuses itself.
fn host_command(command: &Command) -> Option<(&'static str, Option<&Path>)> {
    Some(match command {
        Command::Init(args) => ("init", args.dir.as_deref()),
        Command::Serve(_) => ("serve", None),
        Command::Mcp(_) => ("mcp", None),
        Command::OmpAgent(_) => ("omp-agent", None),
        Command::Restart(_) => ("restart", None),
        Command::Setup(_) => ("setup", None),
        Command::Gc(_) => ("gc", None),
        Command::Claude(_) => ("claude", None),
        Command::Omp(_) => ("omp", None),
        Command::New(_) => ("new", None),
        Command::Token(_) => ("token", None),
        Command::Account(args) => ("account", args.project()),
        Command::Remote(args) => ("remote", args.project()),
        Command::Push(args) => ("push", args.project()),
        Command::Pull(args) => ("pull", args.project()),
        Command::Pause(args) => ("pause", args.project()),
        Command::Resume(args) => ("resume", args.project()),
        Command::Goal(args) => ("goal", args.project()),
        Command::Milestone(args) => ("milestone", args.project()),
        Command::Plan(args) => ("plan", args.project()),
        Command::Experiment(args) => ("experiment", args.project()),
        Command::Area(args) => ("area", args.project()),
        Command::TeamMode(args) => ("team-mode", args.project()),
        Command::Knowledge(args) => ("knowledge", args.project()),
        _ => return None,
    })
}

fn run(args: impl IntoIterator<Item = OsString>, out: &mut impl Write) -> Result<(), Failure> {
    run_as(args, out, shared_project::caller_uid())
}

/// [`run`] for the user `caller_uid`. A host command in a project that another user owns is refused before it reads or sends anything else.
fn run_as(
    args: impl IntoIterator<Item = OsString>,
    out: &mut impl Write,
    caller_uid: u32,
) -> Result<(), Failure> {
    let command = Cli::try_parse_from(args).map_err(Failure::Parse)?.command;
    if let Some((name, dir)) = command.as_ref().and_then(host_command) {
        let cwd = std::env::current_dir().ok();
        if let Some(dir) = dir.or(cwd.as_deref()) {
            shared_project::refuse_host_command_as(name, dir, caller_uid)
                .map_err(Failure::Shared)?;
        }
    }
    match command {
        Some(Command::Init(args)) if args.reset => {
            commands::project_reset::run(&args, out).map_err(Failure::Remote)
        }
        Some(Command::Init(args)) => {
            init::run(&args, &serve::Dirs::from_env(), out).map_err(Failure::Init)
        }
        Some(Command::Serve(args)) => serve::run(&args).map_err(Failure::Serve),
        Some(Command::Doctor(args)) => doctor::run(&args, out).map_err(Failure::Doctor),
        Some(Command::Setup(args)) => service::run(&args, out).map_err(Failure::Service),
        Some(Command::Restart(args)) => restart::run(&args, out).map_err(Failure::Restart),
        Some(Command::Mcp(args)) => mcp::run(&args).map_err(Failure::Mcp),
        Some(Command::OmpAgent(args)) => tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .map_err(Failure::Write)?
            .block_on(omp_agent::run(args))
            .map_err(Failure::Write),
        Some(Command::Gc(args)) => commands::gc::run(
            &args,
            &serve::Dirs::from_env(),
            std::env::current_dir(),
            fold_name::current(),
            out,
        )
        .map_err(Failure::Gc),
        Some(Command::Claude(args)) => {
            claude::run(&args, claude::Session::Continue, &serve::Dirs::from_env())
                .map_err(Failure::Claude)
        }
        Some(Command::Omp(args)) => {
            omp_main::run(&args, claude::Session::Continue, &serve::Dirs::from_env())
                .map_err(Failure::Claude)
        }
        Some(Command::New(args)) => {
            claude::run_new(&args, &serve::Dirs::from_env()).map_err(Failure::Claude)
        }
        Some(Command::Subscribe(args)) => {
            news::run(&args, &serve::Dirs::from_env(), out).map_err(Failure::News)
        }
        Some(Command::Token(args)) => {
            token::run(&args, &serve::Dirs::from_env(), out).map_err(Failure::Token)
        }
        Some(Command::Remote(args)) => {
            commands::remote::run_remote(&args, out).map_err(Failure::Remote)
        }
        Some(Command::Web(args)) => commands::web::run(&args, out).map_err(Failure::Remote),
        Some(Command::Push(args)) => {
            commands::remote::run_push(&args, out).map_err(Failure::Remote)
        }
        Some(Command::Git(args)) => commands::git::run(&args, out).map_err(Failure::Remote),
        Some(Command::Hook(args)) => {
            hook::run(&args, out);
            Ok(())
        }
        Some(Command::Pull(args)) => {
            commands::remote::run_pull(&args, out).map_err(Failure::Remote)
        }
        Some(Command::Notify(args)) => {
            commands::notify::run(&args, &mut std::io::BufReader::new(std::io::stdin()), out)
                .map_err(Failure::Remote)
        }
        Some(Command::Pause(args)) => {
            commands::pause::run_pause(&args, out).map_err(Failure::Remote)
        }
        Some(Command::Resume(args)) => {
            commands::pause::run_resume(&args, out).map_err(Failure::Remote)
        }
        Some(Command::Record(args)) => {
            commands::record::run_record(&args, out).map_err(Failure::Remote)
        }
        Some(Command::Untrack(args)) => {
            commands::untrack::run_untrack(&args, out).map_err(Failure::Remote)
        }
        Some(Command::Exclude(args)) => {
            commands::exclude::run_exclude(&args, out).map_err(Failure::Remote)
        }
        Some(Command::Share(args)) => {
            commands::share::run_share(&args, out).map_err(Failure::Remote)
        }
        Some(Command::Unshare(args)) => {
            commands::share::run_unshare(&args, out).map_err(Failure::Remote)
        }
        Some(Command::Stash(args)) => {
            commands::stash::run_stash(&args, &mut std::io::BufReader::new(std::io::stdin()), out)
                .map_err(Failure::Remote)
        }
        Some(Command::Unstash(args)) => {
            commands::stash::run_unstash(&args, out).map_err(Failure::Remote)
        }
        Some(Command::Reset(args)) => {
            commands::reset::run_reset(&args, &mut std::io::BufReader::new(std::io::stdin()), out)
                .map_err(Failure::Remote)
        }
        Some(Command::Restore(args)) => {
            commands::reset::run_restore(&args, &mut std::io::BufReader::new(std::io::stdin()), out)
                .map_err(Failure::Remote)
        }
        Some(Command::Status(args)) => {
            commands::folder_status::run_status(&args, out).map_err(Failure::Remote)
        }
        Some(Command::ShellEnv) => {
            shell_env::print(std::env::vars_os(), out).map_err(Failure::Write)
        }
        Some(Command::Worker(args)) => commands::worker::run(&args, out).map_err(Failure::Remote),
        Some(Command::Checks(args)) => commands::checks::run(&args, out).map_err(Failure::Remote),
        Some(Command::Goal(args)) => args.run(out).map_err(Failure::Remote),
        Some(Command::Milestone(args)) => args.run(out).map_err(Failure::Remote),
        Some(Command::Plan(args)) => args.run(out).map_err(Failure::Remote),
        Some(Command::Log(args)) => commands::log::run_log(&args, out).map_err(Failure::Remote),
        Some(Command::Conflicts(args)) => {
            commands::conflicts::run_conflicts(&args, out).map_err(Failure::Remote)
        }
        Some(Command::Cost(args)) => commands::cost::run_cost(&args, out).map_err(Failure::Remote),
        Some(Command::Experiment(args)) => args.run(out).map_err(Failure::Remote),
        Some(Command::Area(args)) => args.run(out).map_err(Failure::Remote),
        Some(Command::TeamMode(args)) => args.run(out).map_err(Failure::Remote),
        Some(Command::Knowledge(args)) => args.run(out).map_err(Failure::Remote),
        Some(Command::Transcript(args)) => {
            commands::transcript::run_transcript(&args, out).map_err(Failure::Remote)
        }
        #[cfg(feature = "dev-seed")]
        Some(Command::Dev(args)) => {
            seed::run(&args, &serve::Dirs::from_env(), out).map_err(Failure::Seed)
        }
        Some(Command::Account(args)) => {
            use std::io::IsTerminal as _;
            // Not locked here: the project's lookup for `use` may read the terminal on another thread.
            let mut stdin = std::io::stdin();
            let terminal = stdin.is_terminal();
            commands::account::run(&args, &serve::Dirs::from_env(), &mut stdin, terminal, out)
                .map_err(Failure::Account)
        }
        None => status::run(out).map_err(Failure::Write),
    }
}

/// What the command line shows of a failure besides its message: the stable code and the hint that names the next step.
trait Coded: std::error::Error {
    fn code_and_hint(&self) -> (Option<String>, Option<String>);
}

/// Implements [`Coded`] for an error type from its `code` and, when it has one, `hint`.
macro_rules! coded {
    ($error:ty) => {
        impl Coded for $error {
            fn code_and_hint(&self) -> (Option<String>, Option<String>) {
                (self.code().map(str::to_owned), None)
            }
        }
    };
    ($error:ty, hint) => {
        impl Coded for $error {
            fn code_and_hint(&self) -> (Option<String>, Option<String>) {
                (
                    self.code().map(str::to_owned),
                    self.hint().map(str::to_owned),
                )
            }
        }
    };
}

coded!(serve::ServeError);
coded!(init::InitError, hint);
coded!(claude::ClaudeError, hint);
coded!(news::NewsError, hint);
coded!(token::TokenError, hint);
coded!(doctor::DoctorError, hint);
coded!(service::ServiceError, hint);
coded!(restart::RestartError, hint);
coded!(commands::gc::GcError, hint);
coded!(commands::remote::RemoteError, hint);
#[cfg(feature = "dev-seed")]
coded!(seed::SeedError, hint);
coded!(commands::account::AccountError, hint);
coded!(shared_project::SharedError, hint);

/// The error and every cause in its chain that its own message does not already hold, joined with `: `. Most of the CLI's errors name their cause in their message, which the chain would print a second time.
fn message_with_causes(error: &dyn std::error::Error) -> String {
    let mut message = error.to_string();
    let mut cause = error.source();
    while let Some(next) = cause {
        let text = next.to_string();
        if !message.contains(&text) {
            message = format!("{message}: {text}");
        }
        cause = next.source();
    }
    message
}

/// `code: message`, then `hint: ...` on its own line, for the parts the error has.
fn failure_message(error: &(impl Coded + 'static)) -> anyhow::Error {
    let message = message_with_causes(error);
    let (code, hint) = error.code_and_hint();
    let mut text = match code {
        Some(code) => format!("{code}: {message}"),
        None => message,
    };
    if let Some(hint) = hint {
        text.push_str("\nhint: ");
        text.push_str(&hint);
    }
    anyhow::anyhow!(text)
}

fn main() -> anyhow::Result<()> {
    // By default mimalloc keeps freed memory for a time and gives it back only when a thread allocates again, so an idle daemon would hold what its last burst of requests used.
    mimalloc::option_set(mimalloc::sys::mi_option_purge_delay, 0);
    omp_main::restore_host_dirs();
    // Not locked here: `fld mcp` writes stdout from a tokio blocking thread, which would wait forever for a lock that this thread holds.
    match run(std::env::args_os(), &mut io::stdout()) {
        Ok(()) => Ok(()),
        Err(Failure::Parse(error)) => error.exit(),
        Err(Failure::Write(error)) => Err(error.into()),
        Err(Failure::Serve(error)) => Err(failure_message(&error)),
        Err(Failure::Init(error)) => Err(failure_message(&error)),
        Err(Failure::Claude(error)) => Err(failure_message(&error)),
        Err(Failure::Token(error)) => Err(failure_message(&error)),
        Err(Failure::News(error)) => Err(failure_message(&error)),
        Err(Failure::Mcp(error)) => {
            let _ = output::line(&mut io::stderr().lock(), &format!("fld mcp: {error}"));
            std::process::exit(1)
        }
        Err(Failure::Doctor(error)) => Err(failure_message(&error)),
        Err(Failure::Service(error)) => Err(failure_message(&error)),
        Err(Failure::Restart(error)) => Err(failure_message(&error)),
        Err(Failure::Gc(error)) => Err(failure_message(&error)),
        Err(Failure::Remote(error)) => Err(failure_message(&error)),
        #[cfg(feature = "dev-seed")]
        Err(Failure::Seed(error)) => Err(failure_message(&error)),
        Err(Failure::Account(error)) => Err(failure_message(&error)),
        Err(Failure::Shared(error)) => Err(failure_message(&error)),
    }
}

#[cfg(test)]
mod tests {
    use clap::error::ErrorKind;

    use super::*;

    fn run_with(args: &[&str]) -> (Result<(), Failure>, String) {
        let mut out = Vec::new();
        let result = run(args.iter().map(OsString::from), &mut out);
        (result, String::from_utf8(out).unwrap())
    }

    fn parse_kind(result: Result<(), Failure>) -> ErrorKind {
        match result {
            Err(Failure::Parse(error)) => error.kind(),
            other => panic!("expected a parse failure, got {other:?}"),
        }
    }

    #[test]
    fn no_subcommand_is_the_status() {
        let cli = Cli::try_parse_from(["fld"]).unwrap();
        assert!(cli.command.is_none());
    }

    #[test]
    fn version_flag_is_reported_as_display_version() {
        let (result, out) = run_with(&["fld", "--version"]);
        let Err(Failure::Parse(error)) = result else {
            panic!("expected a parse failure, got {result:?}");
        };
        assert_eq!(error.kind(), ErrorKind::DisplayVersion);
        assert_eq!(error.to_string().trim(), "fld 0.15.0");
        assert!(out.is_empty());
    }

    #[test]
    fn the_flags_of_record_exclude_and_init_reset_refuse_their_conflicts() {
        for args in [
            &["fld", "record", "--yes", "--dry-run"][..],
            &["fld", "init", "--reset", "--with-git"],
            &["fld", "init", "--reset", "--refresh"],
            &["fld", "init", "--reset", "--name", "x"],
            &["fld", "exclude", "--list", "/data/"],
            &["fld", "exclude", "--list", "--remove"],
        ] {
            assert_eq!(
                parse_kind(run_with(args).0),
                ErrorKind::ArgumentConflict,
                "{args:?}"
            );
        }
        for args in [&["fld", "exclude"][..], &["fld", "exclude", "--remove"]] {
            assert_eq!(
                parse_kind(run_with(args).0),
                ErrorKind::MissingRequiredArgument,
                "{args:?}"
            );
        }
        assert_eq!(
            host_command(&parsed(&["fld", "init", "--reset", "/srv/app"])),
            Some(("init", Some(Path::new("/srv/app"))))
        );
        assert_eq!(host_command(&parsed(&["fld", "exclude", "--list"])), None);
    }

    #[test]
    fn goal_and_plan_commands_reject_invalid_ids_names_versions_and_page_sizes() {
        for args in [
            &["fld", "goal", "show", "MS-1"][..],
            &["fld", "goal", "revise", "G-01"],
            &["fld", "milestone", "show", "G-1"],
            &["fld", "goal", "list", "--after", "T-1"],
            &["fld", "goal", "list", "--limit", "0"],
            &["fld", "goal", "show", "G-1", "--version", "0"],
            &["fld", "plan", "show", "changes", "--version", "0"],
            &["fld", "plan", "approve", "a/b", "--version", "1"],
            &["fld", "plan", "list", "--after", "a&limit=1"],
            &["fld", "plan", "list", "--limit", "0"],
        ] {
            assert_eq!(
                parse_kind(run_with(args).0),
                ErrorKind::ValueValidation,
                "{args:?}"
            );
        }
    }

    #[test]
    fn unknown_argument_is_rejected_without_output() {
        let (result, out) = run_with(&["fld", "--bogus"]);
        assert_eq!(parse_kind(result), ErrorKind::UnknownArgument);
        assert!(out.is_empty());
    }

    #[test]
    fn a_failure_shows_its_code_hint_and_each_cause_once() {
        let cause = io::Error::other("disk full");
        let error = service::ServiceError::WriteUnit {
            path: "/unit".into(),
            source: cause,
        };
        let shown = failure_message(&error).to_string();
        assert_eq!(
            shown,
            "service_install_failed: cannot write /unit: disk full"
        );
        let hinted = claude::ClaudeError::Refused {
            code: "main_tag_denied".to_owned(),
            message: "taken".to_owned(),
            hint: Some("run fld claude --name lead".to_owned()),
        };
        assert_eq!(
            failure_message(&hinted).to_string(),
            "main_tag_denied: taken\nhint: run fld claude --name lead"
        );
        let plain = doctor::DoctorError::Runtime(io::Error::other("x"));
        assert_eq!(
            failure_message(&plain).to_string(),
            "cannot start the async runtime: x"
        );
        let refused = commands::gc::GcError::Refused {
            code: "gc_in_progress".to_owned(),
            message: "a collection runs".to_owned(),
            hint: Some("try again later".to_owned()),
        };
        assert_eq!(
            failure_message(&refused).to_string(),
            "gc_in_progress: a collection runs\nhint: try again later"
        );
        let token = token::TokenError::Fold(
            fold_core::FoldError::new(fold_core::codes::TOKEN_NOT_FOUND, "no wt-9")
                .with_hint("run fld token list"),
        );
        assert_eq!(
            failure_message(&token).to_string(),
            "token_not_found: no wt-9\nhint: run fld token list"
        );
        let paths = doctor::DoctorError::HostPaths(
            fold_core::FoldError::new(fold_core::codes::INVALID_HOST_PATHS, "bad")
                .with_hint("set HOME"),
        );
        assert_eq!(
            failure_message(&paths).to_string(),
            "invalid_host_paths: bad\nhint: set HOME"
        );
    }

    #[test]
    fn a_cause_the_message_leaves_out_is_appended() {
        #[derive(Debug, thiserror::Error)]
        #[error("cannot read the file")]
        struct Outer(#[source] io::Error);
        let shown = message_with_causes(&Outer(io::Error::other("permission denied")));
        assert_eq!(shown, "cannot read the file: permission denied");
    }

    /// Every visible subcommand path below `command`, such as `token create`.
    fn subcommand_paths(command: &clap::Command, prefix: &str, paths: &mut Vec<String>) {
        for sub in command.get_subcommands().filter(|sub| !sub.is_hide_set()) {
            let path = format!("{prefix}{}", sub.get_name());
            subcommand_paths(sub, &format!("{path} "), paths);
            paths.push(path);
        }
    }

    #[test]
    fn the_reference_names_every_visible_subcommand() {
        use clap::CommandFactory;
        let reference = include_str!("../templates/REFERENCE.md");
        let mut paths = Vec::new();
        subcommand_paths(&Cli::command(), "", &mut paths);
        assert!(paths.iter().any(|path| path == "token create"));
        assert!(!paths.iter().any(|path| path == "hook"));
        for path in paths {
            assert!(
                reference.contains(&format!("`fld {path}`"))
                    || reference.contains(&format!("`fld {path} ")),
                "REFERENCE.md does not name `fld {path}`"
            );
        }
    }

    fn parsed(args: &[&str]) -> Command {
        Cli::try_parse_from(args).unwrap().command.unwrap()
    }

    #[test]
    fn the_host_commands_are_the_ones_only_the_owner_runs() {
        for name in [
            "init",
            "serve",
            "mcp",
            "restart",
            "setup",
            "gc",
            "claude",
            "omp",
            "new",
            "pause",
            "resume",
            "remote",
            "push",
            "pull",
            "team-mode",
            "knowledge",
        ] {
            let command = parsed(&["fld", name]);
            assert_eq!(host_command(&command), Some((name, None)), "{name}");
        }
        assert_eq!(
            host_command(&parsed(&["fld", "token", "list"])),
            Some(("token", None))
        );
        assert_eq!(
            host_command(&parsed(&["fld", "account", "login", "work"])),
            Some(("account", None))
        );
        assert_eq!(
            host_command(&parsed(&[
                "fld",
                "account",
                "use",
                "work",
                "--project",
                "/srv/app"
            ])),
            Some(("account", Some(Path::new("/srv/app"))))
        );
        assert_eq!(
            host_command(&parsed(&["fld", "area", "set", "web", "--model", "opus"])),
            Some(("area", None))
        );
        assert_eq!(
            host_command(&parsed(&["fld", "init", "/srv/app/new"])),
            Some(("init", Some(Path::new("/srv/app/new"))))
        );
        for args in [
            &["fld", "status"][..],
            &["fld", "log"],
            &["fld", "web"],
            &["fld", "record"],
            &["fld", "stash"],
            &["fld", "doctor"],
            &["fld", "cost"],
            &["fld", "worker", "restart", "w"],
        ] {
            assert_eq!(host_command(&parsed(args)), None, "{args:?}");
        }
    }

    #[test]
    fn a_host_command_in_another_users_project_is_refused_before_any_request() {
        let dir = tempfile::TempDir::new().unwrap();
        std::fs::create_dir(dir.path().join(".fold")).unwrap();
        std::fs::write(dir.path().join(".fold/fold.db"), b"").unwrap();
        let socket = dir.path().join("daemon.sock");
        let listener = std::os::unix::net::UnixListener::bind(&socket).unwrap();
        listener.set_nonblocking(true).unwrap();
        let (project, socket) = (dir.path().to_str().unwrap(), socket.to_str().unwrap());
        let other = shared_project::caller_uid() + 1;
        for args in [
            vec!["fld", "pause", "--project", project, "--socket", socket],
            vec!["fld", "resume", "--project", project, "--socket", socket],
            vec![
                "fld",
                "goal",
                "new",
                "--project",
                project,
                "--socket",
                socket,
            ],
            vec![
                "fld",
                "milestone",
                "show",
                "MS-1",
                "--project",
                project,
                "--socket",
                socket,
            ],
            vec![
                "fld",
                "plan",
                "approve",
                "offline",
                "--version",
                "1",
                "--project",
                project,
                "--socket",
                socket,
            ],
            vec!["fld", "push", "--project", project, "--socket", socket],
            vec!["fld", "pull", "--project", project, "--socket", socket],
            vec!["fld", "remote", "list", "--project", project],
            vec![
                "fld",
                "account",
                "use",
                "work",
                "--project",
                project,
                "--socket",
                socket,
            ],
            vec!["fld", "init", project],
        ] {
            let mut out = Vec::new();
            let result = run_as(args.iter().map(OsString::from), &mut out, other);
            let Err(Failure::Shared(error)) = result else {
                panic!("{args:?}: expected the host command refusal, got {result:?}");
            };
            assert!(
                matches!(error, shared_project::SharedError::HostCommand { .. }),
                "{error:?}"
            );
            let shown = failure_message(&error).to_string();
            assert!(
                shown.starts_with("shared_command_refused: only "),
                "{shown}"
            );
            assert!(out.is_empty());
            assert_eq!(
                listener.accept().unwrap_err().kind(),
                io::ErrorKind::WouldBlock,
                "{args:?} sent a request"
            );
        }
    }

    #[test]
    fn a_failed_write_is_not_a_parse_failure() {
        let mut full: &mut [u8] = &mut [];
        let result = run([OsString::from("fld")], &mut full);
        let Err(Failure::Write(error)) = result else {
            panic!("expected a write failure, got {result:?}");
        };
        assert_eq!(error.kind(), io::ErrorKind::WriteZero);
    }
}
