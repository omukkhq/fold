use std::ffi::OsString;
use std::path::{Path, PathBuf};
use std::time::Duration;

use fold_cli::confine::{self, Confinement, Ended, ShellRun};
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
/// The socket of the worker's own sccache server. A server that one confined command starts keeps that command's confinement, so a server shared between workers would refuse another worker's writes, and a server started outside would accept every write.
const SCCACHE_SOCKET: &str = "sccache.sock";

/// The host tool definition omp registers for the shell.
pub(super) fn definition() -> Value {
    json!({"name":BASH, "label":BASH, "loadMode":"essential",
        "description":"Run a command with sh -c, in a fresh shell each call, and give its exit status and output (standard output and standard error together; a long output keeps its head and tail, and names the file in your private temporary folder that holds it whole, which you read with bash, not read_file). The command and every process it starts can change files only in your own workspaces, your start folder, your private temporary folder ($TMPDIR) and the build tools' caches; everything else is read only. A process that the command leaves running is stopped when the command ends.",
        "parameters":{"type":"object", "properties":{
            "command":{"type":"string", "description":"The command, as sh -c runs it."},
            "cwd":{"type":"string", "description":"Absolute path of the folder to run in: a folder of one of your own workspaces, or your start folder; your start folder when omitted."},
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
    start: PathBuf,
    tmp: PathBuf,
    run_tag: String,
    /// The role's `Bash(...)` deny rules.
    deny: Vec<String>,
    /// The worker's environment, which each command gets whole.
    env: Vec<(OsString, OsString)>,
    /// The build tools' caches, writable for every command that finds them there.
    caches: Vec<PathBuf>,
    /// Whether the session was told that its commands run unconfined.
    warned: bool,
}

impl Shell {
    /// The shell of a worker whose start folder is `start` and whose private temporary folder is `tmp`, with the environment of this process.
    pub(super) fn new(start: PathBuf, tmp: PathBuf, run_tag: String, deny: Vec<String>) -> Self {
        let mut env: Vec<(OsString, OsString)> = std::env::vars_os()
            .filter(|(name, _)| name != "SCCACHE_SERVER_UDS")
            .collect();
        env.push((
            "SCCACHE_SERVER_UDS".into(),
            tmp.join(SCCACHE_SOCKET).into_os_string(),
        ));
        let home = std::env::var_os("HOME").map(PathBuf::from);
        let caches = confine::tool_cache_dirs(home.as_deref(), |name| std::env::var_os(name));
        Self {
            start,
            tmp,
            run_tag,
            deny,
            env,
            caches,
            warned: false,
        }
    }

    /// The result of the shell tool for `args`, as an omp host tool result, and whether this call is the first one of the session that ran unconfined. `own` holds the absolute paths of the worker's own workspaces.
    pub(super) async fn call(&mut self, args: Value, own: Vec<PathBuf>) -> (Value, bool) {
        let result = match serde_json::from_value::<Args>(args) {
            Ok(args) => self.run(args, own).await,
            Err(_) => Err(FoldError::new(
                codes::INVALID_REQUEST,
                "the arguments do not fit the tool",
            )
            .with_hint("pass only the arguments in the tool's schema, with their types")),
        };
        match result {
            Ok((text, unconfined)) => {
                let first = unconfined && !self.warned;
                self.warned |= unconfined;
                (
                    reply(CallToolResult::success(vec![ContentBlock::text(text)])),
                    first,
                )
            }
            Err(error) => (reply(tool_error(&error)), false),
        }
    }

    async fn run(&self, args: Args, own: Vec<PathBuf>) -> Result<(String, bool), FoldError> {
        let cwd = match &args.cwd {
            Some(text) => Path::new(text).to_path_buf(),
            None => self.start.clone(),
        };
        let start = self.start.clone();
        let command = args.command.clone();
        let deny = self.deny.clone();
        let checked = own.clone();
        let caches = self.caches.clone();
        let (cwd, caches) = tokio::task::spawn_blocking(move || {
            refusal(&start, &checked, &cwd, &command, &deny)
                .map(|cwd| (cwd, confine::ready_cache_dirs(&caches)))
        })
        .await
        .map_err(|_| stopped())??;
        let timeout = args.timeout.unwrap_or(MOST_SECONDS).clamp(1, MOST_SECONDS);
        let mut spec = ShellRun::new(args.command, cwd, self.tmp.clone(), self.run_tag.clone());
        spec.env.clone_from(&self.env);
        spec.writable = own
            .into_iter()
            .chain([self.start.clone()])
            .chain(caches)
            .collect();
        spec.timeout = Duration::from_secs(timeout);
        spec.output_limit = OUTPUT_LIMIT;
        let outcome = confine::run(spec, std::future::pending())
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
        let unconfined = matches!(outcome.confinement, Confinement::Unconfined(_));
        Ok((format!("{status}\n{}", outcome.output.text()), unconfined))
    }
}

fn stopped() -> FoldError {
    FoldError::new(codes::INTERNAL_ERROR, "the shell tool stopped").with_hint("call bash again")
}

/// The folder the command runs in, or why fold refuses the command: a `cwd` that is neither in an own workspace nor the start folder, a command that a deny rule of the role names, or a command that the guard of Claude Code's shell hook refuses, with that hook's reason. Blocking.
fn refusal(
    start: &Path,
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
        .with_hint("give the absolute path of a folder of your workspace, or leave cwd out"));
    }
    let real = std::fs::canonicalize(cwd).map_err(|_| {
        FoldError::new(
            codes::NOT_FOUND,
            format!("no folder is at {}", cwd.display()),
        )
        .with_hint("give a folder of your workspace, or leave cwd out")
    })?;
    let inside = |dir: &Path, exact: bool| {
        std::fs::canonicalize(dir)
            .is_ok_and(|dir| real == dir || (!exact && real.starts_with(&dir)))
    };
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
    if let Some(rule) = fold_core::roles::denied_command(deny, command) {
        return Err(FoldError::new(
            codes::FILE_NOT_EDITABLE,
            format!("the settings of your role deny this command by the rule {rule}"),
        )
        .with_hint(
            "do the step another way, or send_message to your lead if you need the command",
        ));
    }
    let request = Request {
        cwd: &real,
        start: Some(start),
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
            &fixture.start,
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
    fn the_definition_names_its_arguments() {
        let definition = definition();
        assert_eq!(definition["name"], BASH);
        let properties = definition["parameters"]["properties"].as_object().unwrap();
        assert_eq!(
            properties.keys().collect::<Vec<_>>(),
            ["command", "cwd", "timeout"]
        );
    }
}
