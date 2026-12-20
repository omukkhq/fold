use std::ffi::OsString;
use std::path::{Path, PathBuf};
use std::time::Duration;

use fold_cli::shell_run::{self, Ended, ShellRun};
use fold_core::{FoldError, codes};
use fold_daemon::mcp::error::tool_error;
use rmcp::model::{CallToolResult, ContentBlock};
use serde::Deserialize;
use serde_json::{Value, json};

use super::fold_tools::{DELIVERABLE, reply};
use crate::guard::{self, Operation, Request};

pub(super) const BASH: &str = "bash";

/// The longest a command may run, the limit of Claude Code's own shell tool.
const MOST_SECONDS: u64 = 600;
/// The output a result holds: a character can take six bytes once the result is escaped into omp's input frame.
const OUTPUT_LIMIT: usize = DELIVERABLE / 8;
/// The socket of the worker's own sccache server. A server that a command starts carries that command's markers, so the end of the command stops it: a server shared with another worker could stop in the middle of that worker's build.
const SCCACHE_SOCKET: &str = "sccache.sock";

/// How often a worker's fold call renews its claims while one of its shell commands runs, which makes no fold call: half the project's lease, as fold renews the claims of a holder whose check run goes, and at least ten seconds. Each shell call renews them as it starts, so a chain of long commands keeps them too.
pub(super) fn renewal_period(lease_minutes: u64) -> Duration {
    Duration::from_secs(lease_minutes.saturating_mul(30)).max(Duration::from_secs(10))
}

/// [`renewal_period`] of the project at `root`, with the default lease when its config cannot be read.
pub(super) async fn project_renewal_period(root: &Path) -> Duration {
    let lease = fold_daemon::services::projects::load_config(&fold_core::ProjectPaths::new(root))
        .await
        .map_or(
            fold_core::ProjectConfig::default().lease_minutes,
            |config| config.lease_minutes,
        );
    renewal_period(lease)
}

/// The output of `command`, with `renew` called every `period` while it runs.
pub(super) async fn renewing<T>(
    period: Duration,
    command: impl Future<Output = T>,
    renew: impl AsyncFn(),
) -> T {
    tokio::pin!(command);
    let mut ticks = tokio::time::interval_at(tokio::time::Instant::now() + period, period);
    ticks.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
    loop {
        tokio::select! {
            output = &mut command => return output,
            _ = ticks.tick() => renew().await,
        }
    }
}

/// The host tool definition omp registers for the shell. The supervised main's shell runs in the project folder, as a Claude Code supervised main's does; every other worker's in its own workspaces or its start folder.
pub(super) fn definition(main: bool) -> Value {
    let (place, folder) = if main {
        (
            "It runs in the project folder, or in the folder below it that you give as cwd, such as your main workspace. fold refuses a command that the settings of your role deny.",
            "Absolute path of the folder to run in: the project folder or a folder below it; the project folder when omitted.",
        )
    } else {
        (
            "It runs only in a folder of your own workspaces or in your start folder. fold refuses a command that the settings of your role deny, and a command that writes to a shared file of the project folder.",
            "Absolute path of the folder to run in: a folder of one of your own workspaces, or your start folder; your start folder when omitted.",
        )
    };
    json!({"name":BASH, "label":BASH, "loadMode":"essential",
        "description":format!("Run a command with sh -c, in a fresh shell each call, and give its exit status and output (standard output and standard error together; a long output keeps its head and tail, and names the file in your private temporary folder that holds it whole, which you read with bash, not read_file). {place} A process that the command leaves running is stopped when the command ends."),
        "parameters":{"type":"object", "properties":{
            "command":{"type":"string", "description":"The command, as sh -c runs it."},
            "cwd":{"type":"string", "description":folder},
            "timeout":{"type":"integer", "minimum":1, "maximum":MOST_SECONDS, "description":"Most seconds the command may run; 600 when omitted."},
        }, "required":["command"], "additionalProperties":false}})
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Args {
    command: String,
    #[serde(default)]
    cwd: Option<String>,
    #[serde(default)]
    timeout: Option<u64>,
}

/// The shell of one omp worker. Its own workspaces come with each call, as for the file tools.
pub(super) struct Shell {
    /// The folder a command runs in when its call names none: the start folder, or the project folder for the supervised main.
    home: PathBuf,
    /// The worker's start folder; `None` for the supervised main, which works in the project folder without one, as a Claude Code supervised main does.
    start: Option<PathBuf>,
    tmp: PathBuf,
    run_tag: String,
    /// The role's `Bash(...)` deny rules.
    deny: Vec<String>,
    /// The worker's environment, which each command gets whole.
    env: Vec<(OsString, OsString)>,
}

impl Shell {
    /// The shell of a worker whose start folder is `start` and whose private temporary folder is `tmp`, with the environment of this process.
    pub(super) fn new(start: PathBuf, tmp: PathBuf, run_tag: String, deny: Vec<String>) -> Self {
        Self::at(start.clone(), Some(start), tmp, run_tag, deny)
    }

    /// The shell of the supervised main, which runs in the project folder `root`.
    pub(super) fn main(root: PathBuf, tmp: PathBuf, run_tag: String, deny: Vec<String>) -> Self {
        Self::at(root, None, tmp, run_tag, deny)
    }

    fn at(
        home: PathBuf,
        start: Option<PathBuf>,
        tmp: PathBuf,
        run_tag: String,
        deny: Vec<String>,
    ) -> Self {
        let mut env: Vec<(OsString, OsString)> = std::env::vars_os()
            .filter(|(name, _)| name != "SCCACHE_SERVER_UDS")
            .collect();
        env.push((
            "SCCACHE_SERVER_UDS".into(),
            tmp.join(SCCACHE_SOCKET).into_os_string(),
        ));
        Self {
            home,
            start,
            tmp,
            run_tag,
            deny,
            env,
        }
    }

    /// The result of the shell tool for `args`, as an omp host tool result. `own` holds the absolute paths of the worker's own workspaces.
    pub(super) async fn call(&self, args: Value, own: Vec<PathBuf>) -> Value {
        let result = match serde_json::from_value::<Args>(args) {
            Ok(args) => self.run(args, own).await,
            Err(_) => Err(FoldError::new(
                codes::INVALID_REQUEST,
                "the arguments do not fit the tool",
            )
            .with_hint("pass only the arguments in the tool's schema, with their types")),
        };
        match result {
            Ok(text) => reply(CallToolResult::success(vec![ContentBlock::text(text)])),
            Err(error) => reply(tool_error(&error)),
        }
    }

    async fn run(&self, args: Args, own: Vec<PathBuf>) -> Result<String, FoldError> {
        let cwd = match &args.cwd {
            Some(text) => Path::new(text).to_path_buf(),
            None => self.home.clone(),
        };
        let place = match &self.start {
            Some(start) => Place::Start(start.clone()),
            None => Place::Main(self.home.clone()),
        };
        let command = args.command.clone();
        let deny = self.deny.clone();
        let cwd = tokio::task::spawn_blocking(move || refusal(&place, &own, &cwd, &command, &deny))
            .await
            .map_err(|_| stopped())??;
        let timeout = args.timeout.unwrap_or(MOST_SECONDS).clamp(1, MOST_SECONDS);
        let mut spec = ShellRun::new(args.command, cwd, self.tmp.clone(), self.run_tag.clone());
        spec.env.clone_from(&self.env);
        spec.timeout = Duration::from_secs(timeout);
        spec.output_limit = OUTPUT_LIMIT;
        let outcome = shell_run::run(spec, std::future::pending())
            .await
            .map_err(|error| {
                FoldError::new(
                    codes::INTERNAL_ERROR,
                    format!("the command could not run: {error}"),
                )
                .with_hint("call bash again")
            })?;
        let status = match outcome.ended {
            Ended::Exited(code) => format!("exit status {code}"),
            Ended::Signaled(signal) => format!("ended by signal {signal}"),
            Ended::TimedOut => format!("stopped after {timeout} seconds"),
            Ended::Aborted => "stopped".to_owned(),
        };
        Ok(format!("{status}\n{}", outcome.output.text()))
    }
}

fn stopped() -> FoldError {
    FoldError::new(codes::INTERNAL_ERROR, "the shell tool stopped").with_hint("call bash again")
}

/// Where a worker's shell may run besides its own workspaces.
enum Place {
    /// The start folder of a worker that fold starts apart from the project folder.
    Start(PathBuf),
    /// The project folder of the supervised main, which works there as a Claude Code supervised main does.
    Main(PathBuf),
}

/// The folder the command runs in, or why fold refuses the command: a `cwd` that is neither in an own workspace nor the start folder, or for the supervised main outside the project folder, a command that a deny rule of the role names, or a command that the guard of Claude Code's shell hook refuses, with that hook's reason. The hook judges no shell command of the main agent, which has no start folder, so the supervised main's commands meet only its role's deny rules, as a Claude Code supervised main's Bash does. Blocking.
fn refusal(
    place: &Place,
    own: &[PathBuf],
    cwd: &Path,
    command: &str,
    deny: &[String],
) -> Result<PathBuf, FoldError> {
    if !cwd.is_absolute() {
        return Err(FoldError::new(
            codes::INVALID_PATH,
            format!("{} is not an absolute path", cwd.display()),
        )
        .with_hint(match place {
            Place::Start(_) => {
                "give the absolute path of a folder of your workspace, or leave cwd out"
            }
            Place::Main(_) => {
                "give the absolute path of a folder in the project folder, or leave cwd out"
            }
        }));
    }
    let real = std::fs::canonicalize(cwd).map_err(|_| {
        FoldError::new(
            codes::NOT_FOUND,
            format!("no folder is at {}", cwd.display()),
        )
        .with_hint(match place {
            Place::Start(_) => "give a folder of your workspace, or leave cwd out",
            Place::Main(_) => "give a folder in the project folder, or leave cwd out",
        })
    })?;
    let inside = |dir: &Path, exact: bool| {
        std::fs::canonicalize(dir)
            .is_ok_and(|dir| real == dir || (!exact && real.starts_with(&dir)))
    };
    let start = match place {
        Place::Start(start) => {
            if !(inside(start, true) || own.iter().any(|ws| inside(ws, false))) {
                return Err(FoldError::new(
                    codes::FILE_NOT_EDITABLE,
                    format!(
                        "fold runs your shell commands only in your own workspaces or in your start folder {}",
                        start.display()
                    ),
                )
                .with_hint("give the absolute path of a folder of your workspace as cwd"));
            }
            Some(start.as_path())
        }
        Place::Main(root) => {
            if !inside(root, false) {
                return Err(FoldError::new(
                    codes::FILE_NOT_EDITABLE,
                    format!(
                        "fold runs the main agent's shell commands only in the project folder {} or in a folder below it",
                        root.display()
                    ),
                )
                .with_hint("give the absolute path of a folder in the project folder as cwd, or leave cwd out"));
            }
            None
        }
    };
    if let Some(rule) = fold_core::roles::denied_command(deny, command) {
        return Err(FoldError::new(
            codes::FILE_NOT_EDITABLE,
            format!("the settings of your role deny this command by the rule {rule}"),
        )
        .with_hint(match place {
            Place::Start(_) => {
                "do the step another way, or send_message to your lead if you need the command"
            }
            Place::Main(_) => {
                "do the step another way, or ask the humans with send_message if you need the command"
            }
        }));
    }
    let request = Request {
        cwd: &real,
        start,
        operation: Operation::Shell(command),
    };
    // A shell command never asks the daemon: only a file write into a review checkout does.
    if let Some(reason) = guard::decide(&request, |_, _| Ok(None)) {
        return Err(FoldError::new(codes::FILE_NOT_EDITABLE, reason)
            .with_hint("run the command in your own workspace"));
    }
    Ok(real)
}

#[cfg(test)]
mod tests {
    use super::*;

    struct Fixture {
        _dir: tempfile::TempDir,
        main: PathBuf,
        start: PathBuf,
        ws: PathBuf,
        other: PathBuf,
    }

    fn fixture() -> Fixture {
        let dir = tempfile::tempdir().unwrap();
        let main = dir.path().canonicalize().unwrap();
        std::fs::create_dir_all(main.join(".fold")).unwrap();
        let start = main.join(".fold/workers/builder/start");
        let ws = main.join(".fold/ws/t-1");
        let other = main.join(".fold/ws/t-2");
        for folder in [&start, &ws.join("src"), &other] {
            std::fs::create_dir_all(folder).unwrap();
        }
        Fixture {
            _dir: dir,
            main,
            start,
            ws,
            other,
        }
    }

    fn refused(fixture: &Fixture, cwd: &Path, command: &str, deny: &[&str]) -> Option<String> {
        let deny: Vec<String> = deny.iter().map(|rule| (*rule).to_owned()).collect();
        refusal(
            &Place::Start(fixture.start.clone()),
            std::slice::from_ref(&fixture.ws),
            cwd,
            command,
            &deny,
        )
        .err()
        .map(|error| error.message().to_owned())
    }

    #[test]
    fn a_command_runs_only_in_an_own_workspace_or_the_start_folder() {
        let fixture = fixture();
        assert_eq!(refused(&fixture, &fixture.ws, "ls", &[]), None);
        assert_eq!(refused(&fixture, &fixture.ws.join("src"), "ls", &[]), None);
        assert_eq!(refused(&fixture, &fixture.start, "ls", &[]), None);
        for elsewhere in [&fixture.main, &fixture.other, &fixture.main.join(".fold")] {
            let reason = refused(&fixture, elsewhere, "ls", &[]).unwrap();
            assert!(reason.contains("only in your own workspaces"), "{reason}");
        }
        assert!(refused(&fixture, Path::new("relative"), "ls", &[]).is_some());
    }

    #[test]
    fn a_deny_rule_of_the_role_refuses_the_command_before_it_runs() {
        let fixture = fixture();
        let reason = refused(
            &fixture,
            &fixture.ws,
            "cd src && psql -c 1",
            &["Bash(psql:*)"],
        )
        .unwrap();
        assert!(reason.contains("Bash(psql:*)"), "{reason}");
        assert_eq!(
            refused(&fixture, &fixture.ws, "ls", &["Bash(psql:*)"]),
            None
        );
    }

    #[test]
    fn a_command_renews_the_claims_twice_in_each_lease() {
        assert_eq!(renewal_period(30), Duration::from_secs(15 * 60));
        assert_eq!(renewal_period(3), Duration::from_secs(90));
        assert_eq!(renewal_period(0), Duration::from_secs(10));
    }

    #[tokio::test(start_paused = true)]
    async fn a_long_command_renews_the_claims_while_it_runs() {
        let renewals = std::sync::atomic::AtomicUsize::new(0);
        let period = renewal_period(30);
        // Three test runs of ten minutes each, one after the other.
        for _ in 0..3 {
            let command = tokio::time::sleep(Duration::from_secs(MOST_SECONDS));
            renewing(period, command, async || {
                renewals.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
            })
            .await;
        }
        // A ten-minute command is shorter than the period; the renewal as each call starts keeps the claims.
        assert_eq!(renewals.load(std::sync::atomic::Ordering::SeqCst), 0);
        let long = renewing(
            renewal_period(3),
            async {
                tokio::time::sleep(Duration::from_secs(MOST_SECONDS)).await;
                "done"
            },
            async || {
                renewals.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
            },
        )
        .await;
        assert_eq!(long, "done");
        // A lease of three minutes renews every 90 seconds of a ten-minute command.
        assert_eq!(renewals.load(std::sync::atomic::Ordering::SeqCst), 6);
    }

    #[test]
    fn the_definition_names_its_arguments() {
        for main in [false, true] {
            let definition = definition(main);
            assert_eq!(definition["name"], BASH);
            let properties = definition["parameters"]["properties"].as_object().unwrap();
            assert_eq!(
                properties.keys().collect::<Vec<_>>(),
                ["command", "cwd", "timeout"]
            );
        }
        assert!(
            definition(true)["description"]
                .as_str()
                .unwrap()
                .contains("It runs in the project folder")
        );
    }

    #[test]
    fn the_supervised_mains_commands_run_in_the_project_folder_with_its_roles_deny_rules_alone() {
        let fixture = fixture();
        let shared = fixture.main.join("design");
        std::fs::create_dir_all(&shared).unwrap();
        std::fs::write(fixture.main.join(".fold/shared"), "design\n").unwrap();
        let main = Place::Main(fixture.main.clone());
        let refused = |cwd: &Path, command: &str| {
            refusal(&main, &[], cwd, command, &["Bash(psql:*)".to_owned()])
                .err()
                .map(|error| error.message().to_owned())
        };
        // The hook judges no shell command of the main agent: the project folder, a workspace and a write to a shared path all run.
        for cwd in [&fixture.main, &fixture.ws, &fixture.other] {
            assert_eq!(refused(cwd, "touch x"), None, "{}", cwd.display());
        }
        assert_eq!(refused(&fixture.main, "echo x > design/home.pen"), None);
        let denied = refused(&fixture.main, "psql -c 1").unwrap();
        assert!(denied.contains("Bash(psql:*)"), "{denied}");
        let away = tempfile::tempdir().unwrap();
        let outside = refused(away.path(), "ls").unwrap();
        assert!(outside.contains("only in the project folder"), "{outside}");
    }
}
