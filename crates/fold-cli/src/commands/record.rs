use std::io::{self, BufRead, Write};
use std::path::PathBuf;

use clap::Args;
use fold_cli::daemon_client::Response;
use fold_core::{FoldError, codes};
use hyper::Method;
use serde_json::Value;

use super::confirm::Consent;
use super::folder_status::change_line;
use super::remote::{RemoteError, refusal, request_project};
use crate::output;

#[derive(Args, Debug)]
pub struct RecordArgs {
    /// Record without asking: about new files and new top-level folders, and when the change empties a tracked file, adds many empty files or holds files that changed while a worker worked
    #[arg(long, short = 'y', conflicts_with = "dry_run")]
    yes: bool,
    /// Show what fld record would record, with the new files and new top-level folders first, and record nothing
    #[arg(long)]
    dry_run: bool,
    /// Unix socket of the daemon; overrides daemon.toml (default $XDG_RUNTIME_DIR/fold/fold.sock)
    #[arg(long)]
    socket: Option<PathBuf>,
    /// The project directory or a directory inside it; defaults to the current directory
    #[arg(long, value_name = "DIR")]
    project: Option<PathBuf>,
}

/// The most changed or conflicted paths the command lists; the rest are counted.
const LISTED_PATHS: usize = 20;

/// The code of a record that waits for the human's confirmation.
const NEEDS_CONFIRMATION: &str = "record_needs_confirmation";

/// Shows the new paths of the human's changes in the project folder, asks as [`next_step`] decides, then asks the daemon to record the changes on main, starting the daemon when none runs. A change the daemon holds back for a confirmation is named, then recorded with `--yes` or after a yes on the terminal, as [`Consent`] decides; without a terminal or `--yes` it is refused with `needs_confirmation`.
pub fn run_record(args: &RecordArgs, out: &mut impl Write) -> Result<(), RemoteError> {
    record_with(
        |method, action| {
            request_project(
                args.socket.as_deref(),
                args.project.as_deref(),
                method,
                action,
            )
        },
        Consent::of(args.yes),
        args.dry_run,
        // Not locked for the whole command: a request can read the human's name from the terminal.
        &mut io::BufReader::new(io::stdin()),
        out,
    )
}

/// The paths a record adds to main: each new top-level folder with the number of its new files, and the new files outside those folders, in path order.
#[derive(Debug, Default, PartialEq, Eq)]
struct NewPaths {
    folders: Vec<(String, usize)>,
    files: Vec<String>,
}

impl NewPaths {
    fn is_empty(&self) -> bool {
        self.folders.is_empty() && self.files.is_empty()
    }
}

/// Sorts the `added` paths into new top-level folders, those whose first name `main_root` does not hold, and the other new files, each in the order of `added`.
fn new_paths<'a>(added: impl IntoIterator<Item = &'a str>, main_root: &[&str]) -> NewPaths {
    let mut new = NewPaths::default();
    for path in added {
        match path.split_once('/') {
            Some((top, _)) if !main_root.contains(&top) => {
                match new.folders.iter_mut().find(|(folder, _)| folder == top) {
                    Some((_, count)) => *count += 1,
                    None => new.folders.push((top.to_owned(), 1)),
                }
            }
            _ => new.files.push(path.to_owned()),
        }
    }
    new
}

/// What `fld record` does with the new paths it found before it records.
#[derive(Debug, PartialEq, Eq)]
enum Step {
    /// Records at once: nothing is new, `--yes` was given, or no terminal can answer and no top-level folder is new.
    Record,
    /// Asks on the terminal first.
    Ask,
    /// Refuses: no terminal can answer, and a new top-level folder, which often holds data or tool output, would go into main.
    Refuse,
}

/// Decides how `fld record` treats `new` paths with the human's `consent`. A new file in a known folder records without a terminal, because a script that records its own output expects that; a new top-level folder needs a yes.
fn next_step(new: &NewPaths, consent: Consent) -> Step {
    if new.is_empty() || consent.yes {
        Step::Record
    } else if consent.interactive {
        Step::Ask
    } else if new.folders.is_empty() {
        Step::Record
    } else {
        Step::Refuse
    }
}

/// The lines that name the new paths: each new top-level folder with its file count, then the other new files, each list cut at [`LISTED_PATHS`] and counted.
fn new_path_lines(new: &NewPaths) -> Vec<String> {
    let mut lines = Vec::new();
    if !new.folders.is_empty() {
        lines.push("new top-level folders, which main does not hold:".to_owned());
        for (folder, files) in new.folders.iter().take(LISTED_PATHS) {
            lines.push(format!(
                "  {}/ ({})",
                output::escape_control(folder),
                output::count(*files, "file", "files")
            ));
        }
        if new.folders.len() > LISTED_PATHS {
            lines.push(format!("  and {} more", new.folders.len() - LISTED_PATHS));
        }
    }
    if !new.files.is_empty() {
        lines.push("new files:".to_owned());
        for file in new.files.iter().take(LISTED_PATHS) {
            lines.push(format!("  {}", output::escape_control(file)));
        }
        if new.files.len() > LISTED_PATHS {
            lines.push(format!("  and {} more", new.files.len() - LISTED_PATHS));
        }
    }
    lines
}

/// How to keep a new path out of main for good, named after a no, a refusal and a dry run with new paths.
const LEAVE_OUT: &str = "`fld exclude <path>` leaves a path out of fold and Git on this machine, and a line in `.foldignore` leaves it out for everyone";

/// The refusal of a record without a terminal that would add new top-level folders.
fn new_folders_refused() -> FoldError {
    FoldError::new(
        codes::INVALID_REQUEST,
        "fld record asks first before it records a new top-level folder, and no terminal can answer",
    )
    .with_hint(format!(
        "`fld record --dry-run` shows the change; run `fld record` in a terminal and answer the question. {LEAVE_OUT}. Only a script that a person set up for this runs `fld record --yes`"
    ))
    .with_details([("reason", serde_json::json!("needs_confirmation"))])
}

/// [`run_record`] with the daemon's answers from `request`, which takes the method and the action below the project, and the human's yes from `consent`, which reads `input`.
fn record_with(
    mut request: impl FnMut(Method, &str) -> Result<Response, RemoteError>,
    consent: Consent,
    dry_run: bool,
    input: &mut impl BufRead,
    out: &mut impl Write,
) -> Result<(), RemoteError> {
    let status = request(Method::GET, "folder")?;
    refusal(&status)?;
    let changes = status.body["changes"]
        .as_array()
        .ok_or(RemoteError::Answer)?;
    let added = changes
        .iter()
        .filter(|change| change["kind"] == "added")
        .map(|change| change["path"].as_str().ok_or(RemoteError::Answer))
        .collect::<Result<Vec<_>, _>>()?;
    let main_root = if added.iter().any(|path| path.contains('/')) {
        let head = status.body["head"].as_str().ok_or(RemoteError::Answer)?;
        let tree = request(Method::GET, &format!("revisions/{head}/tree"))?;
        refusal(&tree)?;
        tree.body["entries"]
            .as_array()
            .ok_or(RemoteError::Answer)?
            .iter()
            .map(|entry| entry["name"].as_str().map(str::to_owned))
            .collect::<Option<Vec<_>>>()
            .ok_or(RemoteError::Answer)?
    } else {
        Vec::new()
    };
    let main_root: Vec<&str> = main_root.iter().map(String::as_str).collect();
    let new = new_paths(added, &main_root);
    if dry_run {
        for line in dry_run_lines(&new, changes)? {
            output::line(out, &line)?;
        }
        return Ok(());
    }
    match next_step(&new, consent) {
        Step::Record => {}
        Step::Refuse => {
            for line in new_path_lines(&new) {
                output::line(out, &line)?;
            }
            return Err(new_folders_refused().into());
        }
        Step::Ask => {
            for line in new_path_lines(&new) {
                output::line(out, &line)?;
            }
            if !consent.ask("Record these new paths too?", "fld record", input, out)? {
                output::line(out, "nothing was recorded")?;
                output::line(out, LEAVE_OUT)?;
                return Ok(());
            }
        }
    }
    let mut response = request(Method::POST, "record")?;
    if let Some(tree) = confirmation_tree(&response) {
        for line in confirmation_lines(&response) {
            output::line(out, &line)?;
        }
        if !consent.ask(
            "Record these files as your change?",
            "fld record",
            input,
            out,
        )? {
            output::line(out, "nothing was recorded")?;
            return Ok(());
        }
        response = request(Method::POST, &format!("record?confirm={tree}"))?;
    }
    for line in summary(&response)? {
        output::line(out, &line)?;
    }
    Ok(())
}

/// What `fld record --dry-run` prints: the new paths first, then the other changes, each line as `fld status` names it, and that nothing was recorded.
fn dry_run_lines(new: &NewPaths, changes: &[Value]) -> Result<Vec<String>, RemoteError> {
    if changes.is_empty() {
        return Ok(vec![
            "nothing to record: the project folder has no change that main does not hold"
                .to_owned(),
        ]);
    }
    let mut lines = vec![format!(
        "fld record would record {}; this dry run recorded nothing",
        output::count(changes.len(), "file", "files")
    )];
    lines.extend(new_path_lines(new));
    let others = changes
        .iter()
        .filter(|change| change["kind"] != "added")
        .collect::<Vec<_>>();
    if !others.is_empty() {
        lines.push("other changes:".to_owned());
        for change in others.iter().take(LISTED_PATHS) {
            lines.push(format!("  {}", change_line(change)?));
        }
        if others.len() > LISTED_PATHS {
            lines.push(format!("  and {} more", others.len() - LISTED_PATHS));
        }
    }
    if !new.is_empty() {
        lines.push(LEAVE_OUT.to_owned());
    }
    Ok(lines)
}

/// The tree a `record_needs_confirmation` refusal asks to confirm.
fn confirmation_tree(response: &Response) -> Option<String> {
    let refused = response.refusal();
    if response.is_success() || refused.code.as_deref() != Some(NEEDS_CONFIRMATION) {
        return None;
    }
    response.body["error"]["details"]["tree"]
        .as_str()
        .map(str::to_owned)
}

/// What the record holds back for a confirmation: the daemon's sentence, then the files of each reason, each list cut at [`LISTED_PATHS`] and counted.
fn confirmation_lines(response: &Response) -> Vec<String> {
    let details = &response.body["error"]["details"];
    let mut lines = vec![format!(
        "fold asks first: {}",
        response
            .refusal()
            .message
            .unwrap_or_else(|| "the change needs a confirmation".to_owned())
    )];
    for (key, title) in [
        ("emptied", "emptied"),
        ("empty_added", "new and empty"),
        ("agent_changed", "changed while a worker worked"),
    ] {
        let paths: Vec<&str> = details[key]
            .as_array()
            .map(|paths| paths.iter().filter_map(Value::as_str).collect())
            .unwrap_or_default();
        let count = details[format!("{key}_count")]
            .as_u64()
            .and_then(|count| usize::try_from(count).ok())
            .unwrap_or(paths.len());
        if count == 0 {
            continue;
        }
        lines.push(format!("{title}:"));
        for path in paths.iter().take(LISTED_PATHS) {
            lines.push(format!("  {path}"));
        }
        if count > LISTED_PATHS.min(paths.len()) {
            lines.push(format!(
                "  and {} more",
                count - LISTED_PATHS.min(paths.len())
            ));
        }
    }
    lines
}

/// The lines `fld record` prints for the daemon's answer, or the error it carries: one line, then one per listed path, touched workspace and skipped file.
fn summary(response: &Response) -> Result<Vec<String>, RemoteError> {
    refusal(response)?;
    let body = &response.body;
    let text = |key: &str| body[key].as_str().ok_or(RemoteError::Answer);
    let list = |key: &str| body[key].as_array().ok_or(RemoteError::Answer);
    let short = |commit: &str| commit.get(..7).unwrap_or(commit).to_owned();
    let revision = text("revision")?;
    let mut lines = super::stash::finished_unstash_lines(body)?;
    lines.extend(match text("outcome")? {
        "up_to_date" => vec![format!(
            "nothing to record: the project folder has no change that main does not hold (main is {revision})"
        )],
        "recorded" => {
            let files = list("files")?;
            let commit = body["commit"]
                .as_str()
                .map(|commit| format!(", Git commit {}", short(commit)))
                .unwrap_or_default();
            let mut lines = vec![format!(
                "recorded your changes in main as {revision}{commit}: {}; the project folder follows main",
                output::count(files.len(), "file", "files")
            )];
            push_paths(
                &mut lines,
                files.iter().map(|file| file.as_str()),
                files.len(),
            )?;
            lines
        }
        "conflicted" => {
            let conflicted = list("conflicted")?;
            let paths = output::count(conflicted.len(), "path", "paths");
            let mut lines = vec![if body["created"].as_bool().ok_or(RemoteError::Answer)? {
                format!(
                    "your changes conflict with main {revision} in {paths}; main did not move. Your files stay as they are and the change waits in Needs you; ask the main agent to explain the conflict and prepare the merge for your OK"
                )
            } else {
                format!(
                    "your changes wait for the main agent already ({paths} conflicted); nothing new was recorded"
                )
            }];
            for conflict in conflicted.iter().take(LISTED_PATHS) {
                let (Some(path), Some(kind)) =
                    (conflict["path"].as_str(), conflict["kind"].as_str())
                else {
                    return Err(RemoteError::Answer);
                };
                lines.push(format!("  {path} ({kind})"));
            }
            if conflicted.len() > LISTED_PATHS {
                lines.push(format!("  and {} more", conflicted.len() - LISTED_PATHS));
            }
            lines
        }
        _ => return Err(RemoteError::Answer),
    });
    for touched in list("touched")? {
        let (Some(task), Some(workspace)) =
            (touched["task"].as_str(), touched["workspace"].as_str())
        else {
            return Err(RemoteError::Answer);
        };
        lines.push(format!(
            "{task} changes the same files in {workspace}; fold tells its lead and the main agent"
        ));
    }
    for skipped in list("skipped")? {
        let (Some(path), Some(reason)) = (skipped["path"].as_str(), skipped["reason"].as_str())
        else {
            return Err(RemoteError::Answer);
        };
        lines.push(format!(
            "left out {path} ({reason}), as an import leaves it out"
        ));
    }
    Ok(lines)
}

/// One line per path, up to [`LISTED_PATHS`], then a count of the rest.
fn push_paths<'a>(
    lines: &mut Vec<String>,
    paths: impl Iterator<Item = Option<&'a str>>,
    count: usize,
) -> Result<(), RemoteError> {
    for path in paths.take(LISTED_PATHS) {
        lines.push(format!("  {}", path.ok_or(RemoteError::Answer)?));
    }
    if count > LISTED_PATHS {
        lines.push(format!("  and {} more", count - LISTED_PATHS));
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::*;

    fn reply(status: u16, body: serde_json::Value) -> Response {
        Response { status, body }
    }

    fn lines(body: serde_json::Value) -> Vec<String> {
        summary(&reply(200, body)).unwrap()
    }

    const COMMIT: &str = "0123456789abcdef0123456789abcdef01234567";

    #[test]
    fn each_outcome_reads_as_lines() {
        assert_eq!(
            lines(
                json!({"outcome": "up_to_date", "commit": null, "revision": "r3", "files": [], "conflicted": [], "touched": [], "skipped": [], "created": false})
            ),
            [
                "nothing to record: the project folder has no change that main does not hold (main is r3)"
            ]
        );
        assert_eq!(
            lines(json!({
                "outcome": "recorded", "commit": COMMIT, "revision": "r4", "files": ["README.md", "docs/plan.md"],
                "conflicted": [], "touched": [{"task": "T-2", "workspace": "ws-3"}],
                "skipped": [{"path": "big.bin", "reason": "too_large"}], "created": true,
            })),
            [
                "recorded your changes in main as r4, Git commit 0123456: 2 files; the project folder follows main",
                "  README.md",
                "  docs/plan.md",
                "T-2 changes the same files in ws-3; fold tells its lead and the main agent",
                "left out big.bin (too_large), as an import leaves it out",
            ]
        );
        assert_eq!(
            lines(json!({
                "outcome": "recorded", "commit": null, "revision": "r4", "files": ["a.txt"],
                "conflicted": [], "touched": [], "skipped": [], "created": true,
            }))[0],
            "recorded your changes in main as r4: 1 file; the project folder follows main"
        );
        let conflicted = lines(json!({
            "outcome": "conflicted", "commit": null, "revision": "r5", "files": [],
            "conflicted": [{"path": "a.txt", "kind": "both_modified_text"}], "touched": [], "skipped": [], "created": true,
        }));
        assert!(
            conflicted[0]
                .starts_with("your changes conflict with main r5 in 1 path; main did not move.")
        );
        assert!(conflicted[0].contains("main agent"));
        assert_eq!(conflicted[1], "  a.txt (both_modified_text)");
        let waiting = lines(json!({
            "outcome": "conflicted", "commit": null, "revision": "r5", "files": [],
            "conflicted": [{"path": "a.txt", "kind": "both_modified_text"}], "touched": [], "skipped": [], "created": false,
        }));
        assert_eq!(
            waiting[0],
            "your changes wait for the main agent already (1 path conflicted); nothing new was recorded"
        );
    }

    #[test]
    fn a_record_names_the_unstash_it_finished_first() {
        assert_eq!(
            lines(json!({
                "outcome": "up_to_date", "commit": null, "revision": "r3", "files": [], "conflicted": [], "touched": [], "skipped": [], "created": false,
                "unstash": {"outcome": "conflicted", "revision": "r2", "files": ["a.txt"], "conflicted": [{"path": "a.txt", "kind": "both_modified_text", "sidecar": null}], "entries": 1},
            })),
            [
                "first finished the unstash that stopped part-way: stash@{0} conflicts with the project folder (r2) in 1 path. fold wrote conflict markers and keeps the entry; the project folder does not follow main until you fix the files and run fld record",
                "  a.txt (both_modified_text)",
                "nothing to record: the project folder has no change that main does not hold (main is r3)",
            ]
        );
    }

    fn held_back() -> Response {
        reply(
            409,
            json!({"error": {"code": "record_needs_confirmation", "message": "the change empties 1 tracked file, and holds 27 files that changed while reviewer-35 worked; nothing was recorded", "details": {
                "hint": "check the files", "tree": "abc", "emptied": ["plan.md"], "emptied_count": 1,
                "empty_added": [], "empty_added_count": 0,
                "agent_changed": (0..25).map(|n| format!("f{n}")).collect::<Vec<_>>(), "agent_changed_count": 27,
                "agents": ["reviewer-35"],
            }}}),
        )
    }

    fn recorded() -> Response {
        reply(
            200,
            json!({"outcome": "recorded", "commit": null, "revision": "r4", "files": ["plan.md"], "conflicted": [], "touched": [], "skipped": [], "created": true}),
        )
    }

    /// A `GET folder` answer at main `r3` with `added` new paths and one modified file when `modified` is set.
    fn folder(added: &[&str], modified: bool) -> Response {
        let mut changes: Vec<serde_json::Value> = added
            .iter()
            .map(|path| json!({"path": path, "kind": "added", "entry": "file", "held": false, "agents": []}))
            .collect();
        if modified {
            changes.push(json!({"path": "README.md", "kind": "modified", "entry": "file", "held": false, "agents": ["worker-2"]}));
        }
        changes.sort_by(|a, b| a["path"].as_str().cmp(&b["path"].as_str()));
        reply(
            200,
            json!({"head": "r3", "folder": "r3", "changes": changes}),
        )
    }

    /// Main's root at `r3`: the folder `src` and the file `README.md`.
    fn main_root() -> Response {
        reply(
            200,
            json!({"path": "", "entries": [
                {"name": "README.md", "path": "README.md", "kind": "file", "hash": "h1", "size": 3},
                {"name": "src", "path": "src", "kind": "dir", "hash": "h2", "size": null},
            ]}),
        )
    }

    /// The answers and the human of one run.
    struct Case {
        folder: Response,
        first: Response,
        yes: bool,
        interactive: bool,
        dry_run: bool,
        typed: &'static str,
    }

    impl Case {
        fn new(folder: Response, first: Response) -> Self {
            Self {
                folder,
                first,
                yes: false,
                interactive: false,
                dry_run: false,
                typed: "",
            }
        }

        /// Runs the record; returns every request sent, as `GET folder` or `POST record`, the output and the result.
        fn run(self) -> (Vec<String>, String, Result<(), RemoteError>) {
            let mut sent = Vec::new();
            let (mut folder, mut first) = (Some(self.folder), Some(self.first));
            let mut out = Vec::new();
            let result = record_with(
                |method, action| {
                    sent.push(format!("{method} {action}"));
                    Ok(match action {
                        "folder" => folder.take().unwrap(),
                        "revisions/r3/tree" => main_root(),
                        _ => first.take().unwrap_or_else(recorded),
                    })
                },
                Consent {
                    yes: self.yes,
                    interactive: self.interactive,
                },
                self.dry_run,
                &mut self.typed.as_bytes(),
                &mut out,
            );
            (sent, String::from_utf8(out).unwrap(), result)
        }
    }

    /// Runs a record with nothing new whose first answer is `first` and whose confirmed one records, with `typed` as the human's answer; returns the records sent and the output.
    fn run(
        first: Response,
        yes: bool,
        interactive: bool,
        typed: &'static str,
    ) -> (Vec<String>, String, Result<(), RemoteError>) {
        let (sent, out, result) = Case {
            yes,
            interactive,
            typed,
            ..Case::new(folder(&[], true), first)
        }
        .run();
        let records = sent
            .iter()
            .filter_map(|request| request.strip_prefix("POST "))
            .map(str::to_owned)
            .collect();
        (records, out, result)
    }

    #[test]
    fn new_paths_split_new_top_level_folders_from_new_files() {
        let new = new_paths(
            [
                "data/a.csv",
                "data/b/c.csv",
                "notes.txt",
                "src/new.rs",
                "tmp/x",
                "data/z.csv",
            ],
            &["README.md", "src"],
        );
        assert_eq!(
            new,
            NewPaths {
                folders: vec![("data".to_owned(), 3), ("tmp".to_owned(), 1)],
                files: vec!["notes.txt".to_owned(), "src/new.rs".to_owned()],
            }
        );
        assert!(new_paths([], &[]).is_empty());
        // Names are compared as they are: another case is another folder, and any script works.
        assert_eq!(
            new_paths(["données/a.csv", "Src/x.rs", "src/ü.rs"], &["src"]),
            NewPaths {
                folders: vec![("données".to_owned(), 1), ("Src".to_owned(), 1)],
                files: vec!["src/ü.rs".to_owned()],
            }
        );
    }

    #[test]
    fn a_change_of_only_deletions_records_at_once_and_its_dry_run_lists_them() {
        let deleted = || {
            reply(
                200,
                json!({"head": "r3", "folder": "r3", "changes": [
                    {"path": "old.md", "kind": "deleted", "entry": "file", "held": false, "agents": []},
                ]}),
            )
        };
        let (sent, out, result) = Case {
            dry_run: true,
            ..Case::new(deleted(), recorded())
        }
        .run();
        result.unwrap();
        assert_eq!(sent, ["GET folder"]);
        assert_eq!(
            out,
            "fld record would record 1 file; this dry run recorded nothing\nother changes:\n  deleted: old.md\n"
        );
        let (sent, out, result) = Case::new(deleted(), recorded()).run();
        result.unwrap();
        assert_eq!(sent, ["GET folder", "POST record"]);
        assert!(!out.contains("[y/N]"), "{out}");
    }

    #[test]
    fn the_step_asks_on_a_terminal_and_refuses_only_new_folders_without_one() {
        let files = NewPaths {
            folders: vec![],
            files: vec!["notes.txt".to_owned()],
        };
        let folders = NewPaths {
            folders: vec![("data".to_owned(), 1)],
            files: vec![],
        };
        let consent = |yes, interactive| Consent { yes, interactive };
        for (new, yes, interactive, step) in [
            (&NewPaths::default(), false, false, Step::Record),
            (&NewPaths::default(), false, true, Step::Record),
            (&files, false, true, Step::Ask),
            (&folders, false, true, Step::Ask),
            (&files, true, true, Step::Record),
            (&folders, true, false, Step::Record),
            (&files, false, false, Step::Record),
            (&folders, false, false, Step::Refuse),
        ] {
            assert_eq!(
                next_step(new, consent(yes, interactive)),
                step,
                "{new:?} yes {yes} terminal {interactive}"
            );
        }
    }

    #[test]
    fn a_record_names_new_paths_and_asks_on_a_terminal() {
        let new = || folder(&["data/a.csv", "data/b.csv", "notes.txt"], false);
        let (sent, out, result) = Case {
            interactive: true,
            typed: "y\n",
            ..Case::new(new(), recorded())
        }
        .run();
        result.unwrap();
        assert_eq!(sent, ["GET folder", "GET revisions/r3/tree", "POST record"]);
        assert!(
            out.starts_with(
                "new top-level folders, which main does not hold:\n  data/ (2 files)\nnew files:\n  notes.txt\nRecord these new paths too? [y/N] "
            ),
            "{out}"
        );
        assert!(out.contains("recorded your changes in main as r4"), "{out}");

        let (sent, out, result) = Case {
            interactive: true,
            typed: "\n",
            ..Case::new(new(), recorded())
        }
        .run();
        result.unwrap();
        assert!(
            !sent.iter().any(|request| request.starts_with("POST")),
            "{sent:?}"
        );
        assert!(
            out.ends_with(&format!("nothing was recorded\n{LEAVE_OUT}\n")),
            "{out}"
        );

        // `--yes` records without the question and lists nothing first.
        let (sent, out, result) = Case {
            yes: true,
            ..Case::new(new(), recorded())
        }
        .run();
        result.unwrap();
        assert_eq!(sent.last().unwrap(), "POST record");
        assert!(out.starts_with("recorded your changes"), "{out}");
    }

    #[test]
    fn without_a_terminal_a_record_refuses_a_new_folder_but_records_new_files() {
        let (sent, out, result) = Case::new(folder(&["data/a.csv"], true), recorded()).run();
        assert_eq!(sent, ["GET folder", "GET revisions/r3/tree"]);
        assert!(out.contains("  data/ (1 file)\n"), "{out}");
        let RemoteError::Fold(refused) = result.unwrap_err() else {
            panic!("a local refusal");
        };
        assert_eq!(refused.code(), "invalid_request");
        assert_eq!(refused.details().unwrap()["reason"], "needs_confirmation");
        assert!(refused.hint().unwrap().contains("`fld record --dry-run`"));

        // A new file in a folder main holds, or at the top, needs no answer; a new file at the top needs no tree.
        let (sent, out, result) = Case::new(folder(&["notes.txt"], false), recorded()).run();
        result.unwrap();
        assert_eq!(sent, ["GET folder", "POST record"]);
        assert!(out.starts_with("recorded your changes"), "{out}");
        let (sent, _, result) = Case::new(folder(&["src/new.rs"], false), recorded()).run();
        result.unwrap();
        assert_eq!(sent.last().unwrap(), "POST record");
    }

    #[test]
    fn a_dry_run_shows_the_change_and_records_nothing() {
        let (sent, out, result) = Case {
            dry_run: true,
            ..Case::new(folder(&["data/a.csv", "notes.txt"], true), recorded())
        }
        .run();
        result.unwrap();
        assert_eq!(sent, ["GET folder", "GET revisions/r3/tree"]);
        assert_eq!(
            out,
            format!(
                "fld record would record 3 files; this dry run recorded nothing\nnew top-level folders, which main does not hold:\n  data/ (1 file)\nnew files:\n  notes.txt\nother changes:\n  modified: README.md, changed while worker-2 worked\n{LEAVE_OUT}\n"
            )
        );

        let (sent, out, result) = Case {
            dry_run: true,
            ..Case::new(folder(&[], false), recorded())
        }
        .run();
        result.unwrap();
        assert_eq!(sent, ["GET folder"]);
        assert_eq!(
            out,
            "nothing to record: the project folder has no change that main does not hold\n"
        );

        let many: Vec<String> = (0..25).map(|n| format!("n{n:02}.txt")).collect();
        let many: Vec<&str> = many.iter().map(String::as_str).collect();
        let (_, out, result) = Case {
            dry_run: true,
            ..Case::new(folder(&many, false), recorded())
        }
        .run();
        result.unwrap();
        assert!(out.contains("  n19.txt\n  and 5 more\n"), "{out}");
    }

    #[test]
    fn a_refused_folder_read_stops_the_record() {
        let refused = reply(
            404,
            json!({"error": {"code": "project_not_found", "message": "no project", "details": {"hint": "init"}}}),
        );
        let (sent, _, result) = Case::new(refused, recorded()).run();
        assert_eq!(sent, ["GET folder"]);
        assert_eq!(result.unwrap_err().code(), Some("project_not_found"));
    }

    #[test]
    fn new_questions_and_held_back_files_each_ask_and_yes_skips_both() {
        let (sent, out, result) = Case {
            interactive: true,
            typed: "y\ny\n",
            ..Case::new(folder(&["notes.txt"], false), held_back())
        }
        .run();
        result.unwrap();
        assert_eq!(sent[1..], ["POST record", "POST record?confirm=abc"]);
        assert_eq!(out.matches("[y/N] ").count(), 2, "{out}");

        let (sent, out, result) = Case {
            yes: true,
            ..Case::new(folder(&["notes.txt"], false), held_back())
        }
        .run();
        result.unwrap();
        assert_eq!(sent[1..], ["POST record", "POST record?confirm=abc"]);
        assert!(!out.contains("[y/N]"), "{out}");
    }

    #[test]
    fn a_held_back_record_names_the_files_and_goes_on_only_after_a_yes() {
        let (sent, out, result) = run(held_back(), true, false, "");
        result.unwrap();
        assert_eq!(sent, ["record", "record?confirm=abc"]);
        assert!(
            out.starts_with("fold asks first: the change empties 1 tracked file"),
            "{out}"
        );
        assert!(out.contains("emptied:\n  plan.md\n"), "{out}");
        assert!(
            out.contains("changed while a worker worked:\n  f0\n"),
            "{out}"
        );
        assert!(out.contains("  f19\n  and 7 more\n"), "{out}");
        assert!(!out.contains("new and empty"), "{out}");
        assert!(out.contains("recorded your changes in main as r4"), "{out}");

        let (sent, out, result) = run(held_back(), false, true, "y\n");
        result.unwrap();
        assert_eq!(sent.len(), 2);
        assert!(out.contains("[y/N] "), "{out}");

        let (sent, out, result) = run(held_back(), false, true, "\n");
        result.unwrap();
        assert_eq!(sent, ["record"]);
        assert!(out.ends_with("nothing was recorded\n"), "{out}");

        // Without a terminal the question cannot be answered, so the record stops with the reason the other commands that ask give.
        let (sent, out, result) = run(held_back(), false, false, "y\n");
        assert_eq!(sent, ["record"]);
        assert!(out.contains("emptied:\n  plan.md\n"), "{out}");
        let RemoteError::Fold(refused) = result.unwrap_err() else {
            panic!("a local refusal");
        };
        assert_eq!(refused.code(), "invalid_request");
        assert_eq!(refused.details().unwrap()["reason"], "needs_confirmation");
        assert!(
            refused
                .hint()
                .unwrap()
                .contains("`fld record` in a terminal")
        );

        let (sent, _, result) = run(recorded(), false, false, "");
        result.unwrap();
        assert_eq!(sent, ["record"]);
    }

    #[test]
    fn a_long_list_is_counted_and_a_bad_answer_or_refusal_is_an_error() {
        let files: Vec<String> = (0..25).map(|n| format!("f{n}")).collect();
        let many = lines(json!({
            "outcome": "recorded", "commit": COMMIT, "revision": "r4", "files": files,
            "conflicted": [], "touched": [], "skipped": [], "created": true,
        }));
        assert_eq!(many.len(), 1 + LISTED_PATHS + 1);
        assert_eq!(many.last().unwrap(), "  and 5 more");
        assert!(matches!(
            summary(&reply(200, json!({"outcome": "strange", "revision": "r1"}))),
            Err(RemoteError::Answer)
        ));
        let refused = json!({"error": {"code": "human_required", "message": "only a human records the changes of the project folder", "details": {"hint": "ask a human"}}});
        let error = summary(&reply(403, refused)).unwrap_err();
        assert_eq!(error.code(), Some("human_required"));
    }
}
