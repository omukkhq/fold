use std::io::Write;
use std::path::{Path, PathBuf};

use clap::Args;
use fold_cli::daemon_client::Response;
use fold_core::FoldError;
use hyper::Method;
use serde_json::{Value, json};

use super::remote::{RemoteError, refusal, request_project, request_project_with};
use super::untrack::{project_path, root_and_cwd};
use crate::output::{self, Item};

#[derive(Args, Debug)]
pub struct ExcludeArgs {
    /// Paths or patterns. A path, relative to the current directory or absolute inside the project, becomes the line that matches only it, such as /data/ for the folder data at the top. An argument with *, ? or [, one that starts with !, and one that starts with / but names nothing on disk, such as build/ or *.log, is a .gitignore pattern as it is. With --remove, the lines as --list prints them
    #[arg(
        value_name = "PATH_OR_PATTERN",
        required_unless_present = "list",
        conflicts_with = "list"
    )]
    patterns: Vec<String>,
    /// List the lines of .fold/exclude, each as --remove takes it
    #[arg(long, conflicts_with = "remove")]
    list: bool,
    /// Take the lines out of .fold/exclude instead of adding them
    #[arg(long)]
    remove: bool,
    /// Unix socket of the daemon; overrides daemon.toml (default $XDG_RUNTIME_DIR/fold/fold.sock)
    #[arg(long)]
    socket: Option<PathBuf>,
    /// The project directory or a directory inside it; defaults to the current directory
    #[arg(long, value_name = "DIR")]
    project: Option<PathBuf>,
}

/// Lists, adds or removes the patterns of the project's `.fold/exclude`, starting the daemon when none runs.
pub fn run_exclude(args: &ExcludeArgs, out: &mut impl Write) -> Result<(), RemoteError> {
    let (socket, project) = (args.socket.as_deref(), args.project.as_deref());
    let lines = if args.list {
        list_lines(&request_project(socket, project, Method::GET, "exclude")?)?
    } else {
        let action = if args.remove {
            "exclude/remove"
        } else {
            "exclude"
        };
        let lines = if args.remove {
            args.patterns.clone()
        } else {
            let (root, cwd) = root_and_cwd(project)?;
            args.patterns
                .iter()
                .map(|argument| exclude_line(argument, &root, &cwd, &on_disk))
                .collect::<Result<Vec<_>, _>>()?
        };
        let body = json!({ "patterns": lines });
        let response = request_project_with(socket, project, Method::POST, action, Some(&body))?;
        if args.remove {
            removed_lines(&response)?
        } else {
            added_lines(&response, &lines)?
        }
    };
    for line in lines {
        output::line(out, &line)?;
    }
    Ok(())
}

/// What is at `path` on disk, without following a last symbolic link: `Some(true)` for a folder, `Some(false)` for anything else, `None` for nothing.
fn on_disk(path: &Path) -> Option<bool> {
    std::fs::symlink_metadata(path)
        .ok()
        .map(|meta| meta.is_dir())
}

/// True for an argument that `fld exclude` sends as a `.gitignore` pattern as it is: it holds a glob character, or starts with `!`.
fn is_pattern(argument: &str) -> bool {
    argument.starts_with('!') || argument.contains(['*', '?', '['])
}

/// The `.fold/exclude` line for one argument of `fld exclude`, with `root` the project folder, `cwd` the current directory and `probe` what is on disk at a path ([`on_disk`]). A pattern ([`is_pattern`]) goes as it is, and so does an argument that starts with `/` and names nothing on disk, such as `/data/`, which `.gitignore` anchors at the project folder. Any other argument is a path: it is resolved from `cwd` and becomes the anchored line of that path, such as `/data/` for the folder `data` at the top, with a `/` at the end for a folder on disk, so it matches that path only. Each `\` of the path is escaped, and so is each space at its end, so the line matches that path only. A path outside the project, or the project folder itself, is refused with `invalid_path`.
fn exclude_line(
    argument: &str,
    root: &Path,
    cwd: &Path,
    probe: &dyn Fn(&Path) -> Option<bool>,
) -> Result<String, FoldError> {
    if is_pattern(argument) {
        return Ok(argument.to_owned());
    }
    let given = Path::new(argument);
    if given.is_absolute() && !given.starts_with(root) && probe(given).is_none() {
        return Ok(argument.to_owned());
    }
    let relative = project_path(root, cwd, given)?;
    let folder = argument.ends_with('/') || probe(&root.join(&relative)) == Some(true);
    let mut line = format!("/{}", relative.replace('\\', "\\\\"));
    if folder {
        line.push('/');
    } else {
        // `.gitignore` drops the spaces at the end of a line unless a `\` escapes each one.
        let kept = line.trim_end_matches(' ').len();
        let spaces = line.len() - kept;
        line.truncate(kept);
        line.push_str(&"\\ ".repeat(spaces));
    }
    Ok(line)
}

fn patterns(value: &Value) -> Result<Vec<String>, RemoteError> {
    value
        .as_array()
        .ok_or(RemoteError::Answer)?
        .iter()
        .map(|pattern| pattern.as_str().map(output::escape_control))
        .collect::<Option<_>>()
        .ok_or(RemoteError::Answer)
}

/// The lines of `fld exclude --list`: one pattern per line, as `fld exclude --remove` takes it.
fn list_lines(response: &Response) -> Result<Vec<String>, RemoteError> {
    refusal(response)?;
    let patterns = patterns(&response.body["patterns"])?;
    if patterns.is_empty() {
        return Ok(vec![
            "No exclude lines: `fld exclude <path>` adds one".to_owned(),
        ]);
    }
    let mut item = Item::new(format!(
        "Excluded on this machine: {}",
        output::count(patterns.len(), "line", "lines")
    ));
    for pattern in &patterns {
        item.detail(pattern);
    }
    Ok(output::items(vec![item]))
}

/// The lines `fld exclude` prints for the lines it `sent`: those the daemon added, each exactly as `.fold/exclude` holds it, and those the file held already.
fn added_lines(response: &Response, sent: &[String]) -> Result<Vec<String>, RemoteError> {
    refusal(response)?;
    let added = patterns(&response.body["added"])?;
    let held: Vec<String> = sent
        .iter()
        .map(|line| output::escape_control(line))
        .filter(|line| !added.contains(line))
        .collect();
    let mut lines = Vec::new();
    if !added.is_empty() {
        lines.push(format!(
            "Excluded: {}. fold and Git leave the paths out from now on: `fld record`, the workspaces and the proposals",
            added.join(", ")
        ));
        lines.push("A file that main tracks stays tracked; `fld untrack <path>` removes it from main and leaves it on disk".to_owned());
    }
    if !held.is_empty() {
        lines.push(format!("Excluded already: {}", held.join(", ")));
    }
    Ok(lines)
}

/// The lines `fld exclude --remove` prints, or the refusal it carries. The exclude line of a shared folder is named with the command that takes it out.
fn removed_lines(response: &Response) -> Result<Vec<String>, RemoteError> {
    if response.body["error"]["details"]["reason"] == "shared_path" {
        let refused = response.refusal();
        return Err(RemoteError::Refused {
            code: refused.code.ok_or(RemoteError::Answer)?,
            message: refused.message.ok_or(RemoteError::Answer)?,
            hint: Some(
                "the line keeps a shared folder out of the records; `fld unshare <path>` takes it out with the share".to_owned(),
            ),
        });
    }
    refusal(response)?;
    let removed = patterns(&response.body["removed"])?;
    if removed.is_empty() {
        return Ok(vec![
            "Nothing to remove: .fold/exclude does not hold these lines; `fld exclude --list` lists it".to_owned(),
        ]);
    }
    Ok(vec![format!(
        "No longer excluded: {}. The next `fld record` and the workspaces see the paths again",
        removed.join(", ")
    )])
}

#[cfg(test)]
mod tests {
    use super::*;

    fn reply(status: u16, body: Value) -> Response {
        Response { status, body }
    }

    #[test]
    fn the_list_names_each_pattern_or_says_there_is_none() {
        assert_eq!(
            list_lines(&reply(200, json!({"patterns": ["/data/", "*.log"]}))).unwrap(),
            [
                "Excluded on this machine: 2 lines",
                "  ↳ /data/",
                "  ↳ *.log"
            ]
        );
        assert_eq!(
            list_lines(&reply(200, json!({"patterns": []}))).unwrap(),
            ["No exclude lines: `fld exclude <path>` adds one"]
        );
        assert!(matches!(
            list_lines(&reply(200, json!({}))),
            Err(RemoteError::Answer)
        ));
    }

    /// The disk of the tests: the project `/work/app` holds the folders `data` and `src`, the file `src/lib.rs`, and the host holds the folder `/srv`.
    fn probe(path: &Path) -> Option<bool> {
        match path.to_str()? {
            "/work/app/data" | "/work/app/src" | "/srv" => Some(true),
            "/work/app/src/lib.rs" => Some(false),
            _ => None,
        }
    }

    fn line(argument: &str, cwd: &str) -> Result<String, FoldError> {
        exclude_line(argument, Path::new("/work/app"), Path::new(cwd), &probe)
    }

    #[test]
    fn a_path_becomes_its_anchored_line_and_a_pattern_stays_as_it_is() {
        let top = "/work/app";
        for (argument, cwd, expected) in [
            ("./data", top, "/data/"),
            ("data", top, "/data/"),
            ("data/", top, "/data/"),
            ("lib.rs", "/work/app/src", "/src/lib.rs"),
            ("../data", "/work/app/src", "/data/"),
            ("data", "/work/app/src", "/src/data"),
            ("notes.md", top, "/notes.md"),
            ("logs/", top, "/logs/"),
            ("/work/app/data", "/work/app/src", "/data/"),
            ("/work/app/new.txt", top, "/new.txt"),
            ("/data/", "/work/app/src", "/data/"),
            ("*.log", "/work/app/src", "*.log"),
            ("build/*", top, "build/*"),
            ("data[12]", top, "data[12]"),
            ("!keep.md", top, "!keep.md"),
            ("a\\b", top, "/a\\\\b"),
            ("notes  ", top, "/notes\\ \\ "),
            ("my notes.md", top, "/my notes.md"),
            ("données", top, "/données"),
        ] {
            assert_eq!(
                line(argument, cwd).unwrap(),
                expected,
                "{argument} in {cwd}"
            );
        }
    }

    #[test]
    fn a_path_outside_the_project_or_the_project_itself_is_refused() {
        for (argument, cwd) in [
            ("/srv", "/work/app"),
            ("..", "/work/app"),
            (".", "/work/app"),
            ("../../etc", "/work/app/src"),
        ] {
            let error = line(argument, cwd).unwrap_err();
            assert_eq!(error.code(), "invalid_path", "{argument}");
        }
    }

    #[test]
    fn an_add_names_each_line_it_added_and_each_the_file_held_already() {
        let sent = ["/data/".to_owned(), "*.log".to_owned()];
        let lines = added_lines(&reply(200, json!({"added": ["/data/"]})), &sent).unwrap();
        assert!(lines[0].starts_with("Excluded: /data/. fold and Git leave"));
        assert!(lines[1].contains("`fld untrack <path>`"));
        assert_eq!(lines[2], "Excluded already: *.log");
        assert_eq!(
            added_lines(&reply(200, json!({"added": []})), &sent).unwrap(),
            ["Excluded already: /data/, *.log"]
        );
        let refused = json!({"error": {"code": "invalid_request", "message": "pattern 1 is not one line", "details": {"field": "patterns", "index": 0}}});
        assert_eq!(
            added_lines(&reply(400, refused), &sent).unwrap_err().code(),
            Some("invalid_request")
        );
    }

    #[test]
    fn a_remove_names_the_patterns_and_sends_a_shared_line_to_unshare() {
        assert_eq!(
            removed_lines(&reply(200, json!({"removed": ["*.log", "/data/"]}))).unwrap(),
            [
                "No longer excluded: *.log, /data/. The next `fld record` and the workspaces see the paths again"
            ]
        );
        assert!(
            removed_lines(&reply(200, json!({"removed": []}))).unwrap()[0]
                .starts_with("Nothing to remove")
        );
        let shared = json!({"error": {"code": "invalid_request", "message": "pattern 1 keeps a shared folder out of the records", "details": {"reason": "shared_path", "index": 0, "hint": "unshare the folder to take its line out"}}});
        let RemoteError::Refused { code, hint, .. } =
            removed_lines(&reply(400, shared)).unwrap_err()
        else {
            panic!("a refusal");
        };
        assert_eq!(code, "invalid_request");
        assert!(hint.unwrap().contains("`fld unshare <path>`"));
        let human = json!({"error": {"code": "human_name_required", "message": "who are you", "details": {}}});
        assert_eq!(
            removed_lines(&reply(401, human)).unwrap_err().code(),
            Some("human_name_required")
        );
    }
}
