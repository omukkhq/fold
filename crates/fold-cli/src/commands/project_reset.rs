use std::io::{self, BufRead, Write};

use fold_cli::daemon_client::Response;
use fold_core::{FoldError, codes};
use hyper::Method;
use serde_json::json;

use super::confirm::Consent;
use super::remote::{RemoteError, refusal, request_project};
use crate::init::InitArgs;
use crate::output;

/// Says what `fld init --reset` keeps, what moves into the backup and what happens to Git, asks on the terminal, then asks the daemon to start the project again with its setup, starting the daemon when none runs. It has no flag that skips the question, because a reset is hard to undo: without a terminal it is refused with `needs_confirmation`.
pub fn run(args: &InitArgs, out: &mut impl Write) -> Result<(), RemoteError> {
    let (socket, project) = (args.socket.as_deref(), args.dir.as_deref());
    reset_with(
        |method, action| request_project(socket, project, method, action),
        Consent::of(false),
        &mut io::BufReader::new(io::stdin()),
        out,
    )
}

/// [`run`] with the daemon's answers from `request`, which takes the method and the action below the project, and the human's yes from `consent`, which reads `input`.
fn reset_with(
    mut request: impl FnMut(Method, &str) -> Result<Response, RemoteError>,
    consent: Consent,
    input: &mut impl BufRead,
    out: &mut impl Write,
) -> Result<(), RemoteError> {
    let status = request(Method::GET, "folder")?;
    refusal(&status)?;
    let head = status.body["head"].as_str().ok_or(RemoteError::Answer)?;
    for line in explain_lines(head, status.body["branch"].as_str()) {
        output::line(out, &line)?;
    }
    if !consent.interactive {
        return Err(no_terminal().into());
    }
    if !consent.ask("Reset the project?", "fld init --reset", input, out)? {
        output::line(out, "nothing was reset")?;
        return Ok(());
    }
    let response = request(Method::POST, "reset")?;
    for line in outcome_lines(&response)? {
        output::line(out, &line)?;
    }
    Ok(())
}

/// What the reset does, before the question, as the daemon's reset does it: the setup entries of `.fold/` stay, every other entry moves into the backup, and `.git` is not touched. `branch` is the Git branch while Git sync is on.
fn explain_lines(head: &str, branch: Option<&str>) -> Vec<String> {
    let git = match branch {
        Some(branch) => format!(
            "  Git: the Git-sync commits on the branch `{}` and every other part of .git stay; the new project starts from HEAD, which holds main",
            output::escape_control(branch)
        ),
        None => "  Git sync is off: main's revisions stay only in the backup; the new project starts from the files of main".to_owned(),
    };
    vec![
        format!(
            "fld init --reset starts this project again at main {head} and keeps its setup:"
        ),
        "  Keeps: the files of the project folder; in .fold/, config.toml with the remotes, the account and the settings, the exclude patterns, the shared paths and the role prompts; the project's slug, name and humans".to_owned(),
        "  Moves into a new backup folder .fold/backup-<UTC time>, which fold never deletes: every other entry of .fold/ but the lock files and the backups of earlier resets, such as the database with the tasks, proposals, reviews, messages and revisions, the objects, the workspaces, the checks, the sessions and the worker folders. The workers stop".to_owned(),
        git,
        "  The folder must be at main with no unrecorded change and an empty stash; `fld status` shows both".to_owned(),
    ]
}

/// The refusal of a reset that no terminal can confirm.
fn no_terminal() -> FoldError {
    FoldError::new(
        codes::INVALID_REQUEST,
        "fld init --reset asks first, and no terminal can answer",
    )
    .with_hint("run `fld init --reset` in a terminal and answer the question; no flag skips it, because a reset is hard to undo")
    .with_details([("reason", json!("needs_confirmation"))])
}

/// The lines for the daemon's answer to the reset, or the error it carries.
fn outcome_lines(response: &Response) -> Result<Vec<String>, RemoteError> {
    refusal(response)?;
    let body = &response.body;
    let text = |key: &str| {
        body[key]
            .as_str()
            .map(output::escape_control)
            .ok_or(RemoteError::Answer)
    };
    let names = |key: &str| -> Result<String, RemoteError> {
        Ok(body[key]
            .as_array()
            .ok_or(RemoteError::Answer)?
            .iter()
            .map(|name| name.as_str().map(output::escape_control))
            .collect::<Option<Vec<_>>>()
            .ok_or(RemoteError::Answer)?
            .join(", "))
    };
    let git_sync = body["git_sync"].as_bool().ok_or(RemoteError::Answer)?;
    Ok(vec![
        format!(
            "reset the project: the new project is open at main {}",
            text("revision")?
        ),
        format!("moved into {}: {}", text("backup")?, names("moved")?),
        format!("kept in .fold/: {}", names("kept")?),
        if git_sync {
            "Git sync is on, as before; the Git-sync commits stay".to_owned()
        } else {
            "Git sync is off, as before".to_owned()
        },
    ])
}

#[cfg(test)]
mod tests {
    use serde_json::Value;

    use super::*;

    fn reply(status: u16, body: Value) -> Response {
        Response { status, body }
    }

    fn folder(branch: Option<&str>) -> Response {
        reply(
            200,
            json!({"head": "r12", "folder": "r12", "branch": branch}),
        )
    }

    fn reset() -> Response {
        reply(
            200,
            json!({"backup": ".fold/backup-2026-12-03T09-30-00Z", "moved": ["checks", "fold.db", "objects", "ws"], "kept": ["config.toml", "exclude", "shared"], "revision": "r0", "git_sync": true}),
        )
    }

    /// Runs a reset with `answer` as the daemon's answer to it; returns the requests sent, the output and the result.
    fn run(
        branch: Option<&str>,
        answer: Response,
        interactive: bool,
        typed: &str,
    ) -> (Vec<String>, String, Result<(), RemoteError>) {
        let mut sent = Vec::new();
        let (mut status, mut answer) = (Some(folder(branch)), Some(answer));
        let mut out = Vec::new();
        let result = reset_with(
            |method, action| {
                sent.push(format!("{method} {action}"));
                Ok(match action {
                    "folder" => status.take().unwrap(),
                    _ => answer.take().unwrap(),
                })
            },
            Consent {
                yes: false,
                interactive,
            },
            &mut typed.as_bytes(),
            &mut out,
        );
        (sent, String::from_utf8(out).unwrap(), result)
    }

    #[test]
    fn a_yes_on_the_terminal_resets_after_the_text_and_prints_the_backup() {
        let (sent, out, result) = run(Some("main"), reset(), true, "y\n");
        result.unwrap();
        assert_eq!(sent, ["GET folder", "POST reset"]);
        let lines: Vec<&str> = out.lines().collect();
        assert_eq!(
            lines[0],
            "fld init --reset starts this project again at main r12 and keeps its setup:"
        );
        assert!(lines[1].contains("the exclude patterns, the shared paths and the role prompts"));
        assert!(lines[2].contains(".fold/backup-<UTC time>, which fold never deletes"));
        assert!(lines[3].starts_with("  Git: the Git-sync commits on the branch `main`"));
        assert!(lines[5].starts_with("Reset the project? [y/N] "));
        assert!(out.ends_with(
            "reset the project: the new project is open at main r0\nmoved into .fold/backup-2026-12-03T09-30-00Z: checks, fold.db, objects, ws\nkept in .fold/: config.toml, exclude, shared\nGit sync is on, as before; the Git-sync commits stay\n"
        ), "{out}");
    }

    #[test]
    fn a_no_or_no_terminal_resets_nothing() {
        let (sent, out, result) = run(None, reset(), true, "\n");
        result.unwrap();
        assert_eq!(sent, ["GET folder"]);
        assert!(out.contains("  Git sync is off: main's revisions stay only in the backup"));
        assert!(out.ends_with("nothing was reset\n"), "{out}");

        let (sent, out, result) = run(None, reset(), false, "y\n");
        assert_eq!(sent, ["GET folder"]);
        assert!(
            out.starts_with("fld init --reset starts this project again"),
            "{out}"
        );
        assert!(!out.contains("[y/N]"), "{out}");
        let RemoteError::Fold(refused) = result.unwrap_err() else {
            panic!("a local refusal");
        };
        assert_eq!(refused.code(), "invalid_request");
        assert_eq!(refused.details().unwrap()["reason"], "needs_confirmation");
        assert!(refused.hint().unwrap().contains("in a terminal"));
        assert!(!refused.hint().unwrap().contains("--yes"));
    }

    #[test]
    fn a_refusal_of_the_daemon_keeps_its_code() {
        let busy = json!({"error": {"code": "integration_running", "message": "an integration runs", "details": {"hint": "wait"}}});
        let (_, _, result) = run(Some("main"), reply(409, busy), true, "yes\n");
        assert_eq!(result.unwrap_err().code(), Some("integration_running"));
        let (_, _, result) = run(
            Some("main"),
            reply(200, json!({"backup": "b"})),
            true,
            "y\n",
        );
        assert!(matches!(result, Err(RemoteError::Answer)));
        let off = reply(
            200,
            json!({"backup": "b", "moved": [], "kept": [], "revision": "r1", "git_sync": false}),
        );
        let (_, out, result) = run(None, off, true, "y\n");
        result.unwrap();
        assert!(out.ends_with("Git sync is off, as before\n"), "{out}");
    }
}
