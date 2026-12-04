use std::io::Write;
use std::path::PathBuf;

use clap::{ArgGroup, Args, Subcommand};
use fold_cli::daemon_client::Response;
use fold_core::codes;
use hyper::Method;
use serde_json::{Value, json};

use super::remote::{RemoteError, refusal, request_project_with};
use crate::output;

#[derive(Args, Debug)]
pub struct ChecksArgs {
    #[command(subcommand)]
    command: ChecksCommand,
    /// Unix socket of the daemon; overrides daemon.toml (default $XDG_RUNTIME_DIR/fold/fold.sock)
    #[arg(long, global = true)]
    socket: Option<PathBuf>,
    /// The project directory or a directory inside it; defaults to the current directory
    #[arg(long, value_name = "DIR", global = true)]
    project: Option<PathBuf>,
}

#[derive(Subcommand, Debug)]
enum ChecksCommand {
    /// Cancel running check runs: one run, every running run of a task, or every running run of the project. The running command stops, no later command starts, and each run fails with reason cancelled; integration runs are not cancelled
    Cancel(CancelArgs),
    /// Remove the ignored files of fold's check directory .fold/checks/main, where the integration checks run, such as a stale node_modules that breaks them: every ignored file, or only the given paths. Main's tracked files stay, and the next integration's setup installs again what its checks need. A clean of every ignored file also lists the venvs and symbolic links that stay and that the daemon's user cannot read through. Refused, and nothing removed, while the integration checks or the setup preflight run there
    Clean(CleanArgs),
}

#[derive(Args, Debug)]
struct CleanArgs {
    /// Up to 100 ignored files or folders to remove, each relative to the project folder, such as node_modules; leave them out to remove every ignored file
    paths: Vec<String>,
}

impl CleanArgs {
    /// The body of the daemon's clean route: the route refuses an empty list, so no paths sends no list.
    fn body(&self) -> Value {
        if self.paths.is_empty() {
            json!({})
        } else {
            json!({ "paths": self.paths })
        }
    }
}

#[derive(Args, Debug)]
#[command(group(ArgGroup::new("target").required(true).args(["run", "task", "all"])))]
struct CancelArgs {
    /// The running check run, such as cr-4
    run: Option<String>,
    /// Cancel every running run of this task, such as T-12
    #[arg(long, value_name = "T-ID")]
    task: Option<String>,
    /// Cancel every running run of the project
    #[arg(long)]
    all: bool,
}

impl CancelArgs {
    /// The body of the daemon's cancel route; clap lets exactly one of the three through.
    fn body(&self) -> Value {
        match (&self.run, &self.task) {
            (Some(run), _) => json!({ "run": run }),
            (None, Some(task)) => json!({ "task": task }),
            (None, None) => json!({ "all": self.all }),
        }
    }
}

/// Sends the command to the daemon, starting the daemon when none runs, and prints its answer: each cancelled run, or each removed path and each unreadable one.
pub fn run(args: &ChecksArgs, out: &mut impl Write) -> Result<(), RemoteError> {
    let (route, body) = match &args.command {
        ChecksCommand::Cancel(cancel) => ("check-runs/cancel", cancel.body()),
        ChecksCommand::Clean(clean) => ("check-directory/clean", clean.body()),
    };
    let response = request_project_with(
        args.socket.as_deref(),
        args.project.as_deref(),
        Method::POST,
        route,
        Some(&body),
    )?;
    let lines = match &args.command {
        ChecksCommand::Cancel(_) => cancel_lines(&response)?,
        ChecksCommand::Clean(clean) => clean_lines(&response, !clean.paths.is_empty())?,
    };
    for line in lines {
        output::line(out, &line)?;
    }
    Ok(())
}

/// The lines `fld checks cancel` prints for the daemon's answer, or the error it carries.
fn cancel_lines(response: &Response) -> Result<Vec<String>, RemoteError> {
    refusal(response)?;
    let runs = response.body["cancelled"]
        .as_array()
        .ok_or(RemoteError::Answer)?
        .iter()
        .map(|run| run.as_str().map(|run| format!("{run} cancelled")))
        .collect::<Option<Vec<String>>>()
        .ok_or(RemoteError::Answer)?;
    if runs.is_empty() {
        return Ok(vec!["no check run was running".to_owned()]);
    }
    Ok(runs)
}

/// The lines `fld checks clean` prints for the daemon's answer: each removed path, the number the list leaves out and the total, then the [`unreadable_lines`]. `named` says the person named paths, which the daemon leaves out when they are not there. A busy directory and a removal that stopped part way get their own refusal text, chosen by the error code.
fn clean_lines(response: &Response, named: bool) -> Result<Vec<String>, RemoteError> {
    clean_refusal(response)?;
    let count = number(response, "count")?;
    let unreadable = unreadable_lines(response)?;
    let removed = response.body["removed"]
        .as_array()
        .ok_or(RemoteError::Answer)?
        .iter()
        .map(|path| {
            path.as_str()
                .map(|path| format!("removed {}", output::escape_control(path)))
        })
        .collect::<Option<Vec<String>>>()
        .ok_or(RemoteError::Answer)?;
    if count == 0 {
        let none = if named {
            "none of the named paths is in fold's check directory, so nothing was removed"
        } else {
            "fold's check directory holds no ignored file to remove"
        };
        let mut lines = vec![none.to_owned()];
        lines.extend(unreadable);
        return Ok(lines);
    }
    let listed = removed.len();
    let mut lines = removed;
    if count > listed {
        lines.push(format!(
            "and {}",
            output::count(count - listed, "more path", "more paths")
        ));
    }
    lines.push(format!(
        "{} removed from fold's check directory",
        output::count(count, "path", "paths")
    ));
    lines.extend(unreadable);
    Ok(lines)
}

fn number(response: &Response, field: &str) -> Result<usize, RemoteError> {
    response.body[field]
        .as_u64()
        .and_then(|number| usize::try_from(number).ok())
        .ok_or(RemoteError::Answer)
}

/// The lines of the venvs and symbolic links that stay in fold's check directory and that the daemon's user cannot read through: each path, with the target of a link, the number the list leaves out, and the total. Nothing when there is none.
fn unreadable_lines(response: &Response) -> Result<Vec<String>, RemoteError> {
    let total = number(response, "unreadable_count")?;
    let mut lines = response.body["unreadable"]
        .as_array()
        .ok_or(RemoteError::Answer)?
        .iter()
        .map(|found| {
            let path = output::escape_control(found.get("path")?.as_str()?);
            match found.get("target")? {
                Value::Null => Some(format!("cannot read {path}")),
                target => Some(format!(
                    "cannot read {path} -> {}",
                    output::escape_control(target.as_str()?)
                )),
            }
        })
        .collect::<Option<Vec<String>>>()
        .ok_or(RemoteError::Answer)?;
    if total == 0 {
        return Ok(lines);
    }
    let listed = lines.len();
    if total > listed {
        lines.push(format!(
            "and {}",
            output::count(
                total - listed,
                "more unreadable path",
                "more unreadable paths"
            )
        ));
    }
    lines.push(format!(
        "{} in .fold/checks/main: a setup run as the daemon's user fails there, so fix the owner or mode by hand",
        output::count(total, "unreadable path", "unreadable paths")
    ));
    Ok(lines)
}

/// The refusal of a clean, with fld's own text for a busy directory and fld's own hint for a removal that stopped part way; the daemon's message of that removal names the path, the cause and how many paths went before it.
fn clean_refusal(response: &Response) -> Result<(), RemoteError> {
    let refused = refusal(response);
    let Err(RemoteError::Refused {
        code,
        message,
        hint,
    }) = refused
    else {
        return refused;
    };
    let details = &response.body["error"]["details"];
    let (message, hint) = match code.as_str() {
        codes::CHECKS_RUNNING if details["reason"] == "check_dir_busy" => (
            "fold's check directory is busy: the integration checks or the setup preflight of main run there now, so nothing was removed".to_owned(),
            Some("run fld checks clean again when they end".to_owned()),
        ),
        codes::WORKSPACE_IO if details["removed"].is_u64() => (
            message,
            Some("make the path writable or remove it by hand, then run fld checks clean again; it removes what is left".to_owned()),
        ),
        _ => (message, hint),
    };
    Err(RemoteError::Refused {
        code,
        message,
        hint,
    })
}

#[cfg(test)]
mod tests {
    use clap::Parser;
    use fold_daemon::http::reviews::checks::{CleanedCheckDirectory, UnreadableCheckPath};

    use super::*;

    #[derive(Parser, Debug)]
    struct Cli {
        #[command(flatten)]
        checks: ChecksArgs,
    }

    fn command(args: &[&str]) -> Result<ChecksCommand, clap::Error> {
        let cli = Cli::try_parse_from(std::iter::once("fld").chain(args.iter().copied()))?;
        Ok(cli.checks.command)
    }

    fn parse(args: &[&str]) -> Result<CancelArgs, clap::Error> {
        match command(args)? {
            ChecksCommand::Cancel(cancel) => Ok(cancel),
            ChecksCommand::Clean(clean) => panic!("cancel parsed as {clean:?}"),
        }
    }

    fn clean_body(args: &[&str]) -> Value {
        match command(args).unwrap() {
            ChecksCommand::Clean(clean) => clean.body(),
            ChecksCommand::Cancel(cancel) => panic!("clean parsed as {cancel:?}"),
        }
    }

    fn response(status: u16, body: Value) -> Response {
        Response { status, body }
    }

    #[test]
    fn each_form_sends_its_one_target() {
        assert_eq!(
            parse(&["cancel", "cr-4"]).unwrap().body(),
            json!({"run": "cr-4"})
        );
        assert_eq!(
            parse(&["cancel", "--task", "T-12"]).unwrap().body(),
            json!({"task": "T-12"})
        );
        assert_eq!(
            parse(&["cancel", "--all"]).unwrap().body(),
            json!({"all": true})
        );
    }

    #[test]
    fn the_command_needs_exactly_one_target() {
        for args in [
            &["cancel"][..],
            &["cancel", "cr-4", "--all"],
            &["cancel", "--task", "T-1", "--all"],
            &["cancel", "cr-4", "--task", "T-1"],
        ] {
            let error = parse(args).unwrap_err();
            assert!(
                matches!(
                    error.kind(),
                    clap::error::ErrorKind::MissingRequiredArgument
                        | clap::error::ErrorKind::ArgumentConflict
                ),
                "{args:?}: {error}"
            );
        }
    }

    #[test]
    fn the_lines_name_each_cancelled_run_or_say_none_ran() {
        let two = response(200, json!({"cancelled": ["cr-4", "cr-7"]}));
        assert_eq!(
            cancel_lines(&two).unwrap(),
            ["cr-4 cancelled", "cr-7 cancelled"]
        );
        let none = response(200, json!({"cancelled": []}));
        assert_eq!(cancel_lines(&none).unwrap(), ["no check run was running"]);
        for body in [json!({}), json!({"cancelled": [4]})] {
            assert!(matches!(
                cancel_lines(&response(200, body)),
                Err(RemoteError::Answer)
            ));
        }
        let refused = response(
            404,
            json!({"error": {"code": "check_run_not_found", "message": "no cr-9", "details": {"hint": "call get_check_run"}}}),
        );
        assert!(matches!(
            cancel_lines(&refused),
            Err(RemoteError::Refused { code, hint: Some(_), .. }) if code == "check_run_not_found"
        ));
    }

    #[test]
    fn a_clean_without_paths_sends_no_list_and_with_paths_sends_each() {
        assert_eq!(clean_body(&["clean"]), json!({}));
        assert_eq!(
            clean_body(&["clean", "node_modules", "web/dist/"]),
            json!({"paths": ["node_modules", "web/dist/"]})
        );
    }

    #[test]
    fn the_clean_lines_name_each_removed_path_and_the_total() {
        let some = response(
            200,
            json!({"removed": ["node_modules/", ".env.local"], "count": 2, "unreadable": [], "unreadable_count": 0}),
        );
        assert_eq!(
            clean_lines(&some, false).unwrap(),
            [
                "removed node_modules/",
                "removed .env.local",
                "2 paths removed from fold's check directory"
            ]
        );
        let one = response(
            200,
            json!({"removed": ["target/"], "count": 1, "unreadable": [], "unreadable_count": 0}),
        );
        assert_eq!(
            clean_lines(&one, false).unwrap(),
            [
                "removed target/",
                "1 path removed from fold's check directory"
            ]
        );
        let none = response(
            200,
            json!({"removed": [], "count": 0, "unreadable": [], "unreadable_count": 0}),
        );
        assert_eq!(
            clean_lines(&none, false).unwrap(),
            ["fold's check directory holds no ignored file to remove"]
        );
        assert_eq!(
            clean_lines(&none, true).unwrap(),
            ["none of the named paths is in fold's check directory, so nothing was removed"]
        );
    }

    #[test]
    fn a_cut_list_counts_the_paths_it_leaves_out_and_paths_are_escaped() {
        let cut = response(
            200,
            json!({"removed": ["a\u{1b}[31m"], "count": 203, "unreadable": [], "unreadable_count": 0}),
        );
        assert_eq!(
            clean_lines(&cut, false).unwrap(),
            [
                "removed a\\u{1b}[31m",
                "and 202 more paths",
                "203 paths removed from fold's check directory"
            ]
        );
        for body in [
            json!({"removed": [], "unreadable": [], "unreadable_count": 0}),
            json!({"count": 1, "unreadable": [], "unreadable_count": 0}),
            json!({"removed": [7], "count": 1, "unreadable": [], "unreadable_count": 0}),
            json!({"removed": [], "count": -1, "unreadable": [], "unreadable_count": 0}),
        ] {
            assert!(matches!(
                clean_lines(&response(200, body), false),
                Err(RemoteError::Answer)
            ));
        }
    }

    /// The daemon's answer to a clean, serialised from its HTTP response type, so a renamed field fails these tests.
    fn cleaned(
        removed: &[&str],
        unreadable: &[(&str, Option<&str>)],
        unreadable_count: usize,
    ) -> Response {
        let body = CleanedCheckDirectory {
            removed: removed.iter().map(|path| (*path).to_owned()).collect(),
            count: removed.len(),
            unreadable: unreadable
                .iter()
                .map(|(path, target)| UnreadableCheckPath {
                    path: (*path).to_owned(),
                    target: target.map(str::to_owned),
                })
                .collect(),
            unreadable_count,
        };
        response(200, serde_json::to_value(body).unwrap())
    }

    #[test]
    fn the_clean_lines_name_each_unreadable_path_its_target_and_the_full_count() {
        let capped = cleaned(
            &["target/"],
            &[
                ("py", Some("/home/other/python")),
                ("tools/.venv/", None),
                ("a\u{1b}", Some("b\n")),
            ],
            205,
        );
        assert_eq!(
            clean_lines(&capped, false).unwrap(),
            [
                "removed target/",
                "1 path removed from fold's check directory",
                "cannot read py -> /home/other/python",
                "cannot read tools/.venv/",
                "cannot read a\\u{1b} -> b\\n",
                "and 202 more unreadable paths",
                "205 unreadable paths in .fold/checks/main: a setup run as the daemon's user fails there, so fix the owner or mode by hand"
            ]
        );
    }

    #[test]
    fn a_clean_that_removes_nothing_still_names_what_it_cannot_read() {
        let stays = cleaned(&[], &[("api/env/pyvenv.cfg", None)], 1);
        assert_eq!(
            clean_lines(&stays, false).unwrap(),
            [
                "fold's check directory holds no ignored file to remove",
                "cannot read api/env/pyvenv.cfg",
                "1 unreadable path in .fold/checks/main: a setup run as the daemon's user fails there, so fix the owner or mode by hand"
            ]
        );
    }

    #[test]
    fn an_answer_with_a_malformed_unreadable_list_is_refused() {
        for (unreadable, count) in [
            (None, Some(json!(0))),
            (Some(json!([])), None),
            (Some(json!([{"target": null}])), Some(json!(1))),
            (Some(json!([{"path": "py"}])), Some(json!(1))),
            (Some(json!([{"path": "py", "target": 7}])), Some(json!(1))),
        ] {
            let mut body = json!({"removed": [], "count": 0});
            if let Some(unreadable) = unreadable {
                body["unreadable"] = unreadable;
            }
            if let Some(count) = count {
                body["unreadable_count"] = count;
            }
            assert!(
                matches!(
                    clean_lines(&response(200, body.clone()), false),
                    Err(RemoteError::Answer)
                ),
                "{body}"
            );
        }
    }

    #[test]
    fn a_busy_directory_says_why_by_its_code_and_removes_nothing() {
        let busy = response(
            409,
            json!({"error": {"code": "checks_running", "message": "daemon text", "details": {"reason": "check_dir_busy", "hint": "daemon hint"}}}),
        );
        let Err(RemoteError::Refused {
            code,
            message,
            hint,
        }) = clean_lines(&busy, false)
        else {
            panic!("a busy directory is a refusal");
        };
        assert_eq!(code, "checks_running");
        assert!(message.contains("busy"), "{message}");
        assert!(message.contains("nothing was removed"), "{message}");
        assert!(!message.contains("daemon text"));
        assert_eq!(
            hint.as_deref(),
            Some("run fld checks clean again when they end")
        );
    }

    #[test]
    fn a_removal_that_stopped_part_way_keeps_the_daemons_cause_and_names_fld() {
        let daemon_text = "fold removed 3 ignored paths of its check directory, then could not remove node_modules/x: Permission denied (os error 13)";
        let stopped = response(
            500,
            json!({"error": {"code": "workspace_io", "message": daemon_text, "details": {"path": "node_modules/x", "removed": 3, "hint": "daemon hint"}}}),
        );
        let Err(RemoteError::Refused {
            code,
            message,
            hint,
        }) = clean_lines(&stopped, false)
        else {
            panic!("a failed removal is a refusal");
        };
        assert_eq!(code, "workspace_io");
        assert_eq!(message, daemon_text);
        assert_eq!(
            hint.as_deref(),
            Some(
                "make the path writable or remove it by hand, then run fld checks clean again; it removes what is left"
            )
        );
        let before_any = response(
            500,
            json!({"error": {"code": "workspace_io", "message": "could not read the check directory", "details": {"hint": "daemon hint"}}}),
        );
        assert!(matches!(
            clean_lines(&before_any, false),
            Err(RemoteError::Refused { message, hint: Some(hint), .. })
                if message == "could not read the check directory" && hint == "daemon hint"
        ));
    }

    #[test]
    fn other_refusals_keep_the_daemons_text() {
        let not_ignored = response(
            400,
            json!({"error": {"code": "invalid_request", "message": "src is not ignored", "details": {"reason": "not_ignored", "hint": "name an ignored path"}}}),
        );
        assert!(matches!(
            clean_lines(&not_ignored, false),
            Err(RemoteError::Refused { code, message, hint: Some(hint) })
                if code == "invalid_request" && message == "src is not ignored" && hint == "name an ignored path"
        ));
        let other_running = response(
            409,
            json!({"error": {"code": "checks_running", "message": "daemon text", "details": {}}}),
        );
        assert!(matches!(
            clean_lines(&other_running, false),
            Err(RemoteError::Refused { message, .. }) if message == "daemon text"
        ));
        assert!(matches!(
            clean_lines(&response(500, json!({})), false),
            Err(RemoteError::Answer)
        ));
    }
}
