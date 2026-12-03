#![cfg(test)]

use std::fs;
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Output, Stdio};
use std::time::{Duration, Instant};

use tempfile::TempDir;

/// A host with no real home, its own daemon socket, `ana` as the human and UTC as the local time zone.
struct Sandbox {
    dir: TempDir,
}

impl Sandbox {
    fn new() -> Self {
        let sandbox = Self {
            dir: TempDir::new().unwrap(),
        };
        fs::create_dir_all(sandbox.path("config/fold")).unwrap();
        fs::write(
            sandbox.path("config/fold/daemon.toml"),
            "listen = \"127.0.0.1:0\"\n",
        )
        .unwrap();
        sandbox
    }

    fn path(&self, name: &str) -> PathBuf {
        self.dir.path().canonicalize().unwrap().join(name)
    }

    fn socket(&self) -> PathBuf {
        self.path("fold.sock")
    }

    fn command(&self, args: &[&str]) -> Command {
        let mut command = Command::new(env!("CARGO_BIN_EXE_fld"));
        command
            .args(args)
            .current_dir(self.dir.path())
            .env_clear()
            .env("HOME", self.path("home"))
            .env("XDG_DATA_HOME", self.path("data"))
            .env("XDG_CONFIG_HOME", self.path("config"))
            .env("FOLD_HUMAN", "ana")
            .env("TZ", "UTC")
            .env("PATH", std::env::var("PATH").unwrap_or_default())
            .env("GIT_CONFIG_NOSYSTEM", "1")
            .env("GIT_CONFIG_GLOBAL", "/dev/null");
        if let Some(profile) = std::env::var_os("LLVM_PROFILE_FILE") {
            command.env("LLVM_PROFILE_FILE", profile);
        }
        command
    }

    /// `fld init` of a new folder `name` holding `files`, with Git sync on when `git` is set.
    fn project(&self, name: &str, git: bool, files: &[(&str, &str)]) -> PathBuf {
        let root = self.path(name);
        fs::create_dir(&root).unwrap();
        fs::write(root.join(".gitignore"), ".fold/\n").unwrap();
        for (path, text) in files {
            write(&root, path, text);
        }
        let mut args = vec!["init"];
        if git {
            args.push("--with-git");
        }
        let init = self.command(&args).current_dir(&root).output().unwrap();
        assert!(init.status.success(), "{init:?}");
        root
    }

    fn serve(&self) -> Daemon {
        let socket = self.socket();
        let child = self
            .command(&["serve", "--socket", socket.to_str().unwrap()])
            .env("XDG_RUNTIME_DIR", self.path("run"))
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .spawn()
            .unwrap();
        let daemon = Daemon(child);
        let deadline = Instant::now() + Duration::from_secs(20);
        while std::os::unix::net::UnixStream::connect(&socket).is_err() {
            assert!(
                Instant::now() < deadline,
                "the daemon did not open its socket"
            );
            std::thread::sleep(Duration::from_millis(20));
        }
        daemon
    }

    /// `fld <action> [args]` for `project` on the sandbox socket, which must succeed.
    fn run(&self, project: &Path, action: &[&str]) -> String {
        let output = self.output(project, action);
        assert!(output.status.success(), "{action:?}: {output:?}");
        String::from_utf8(output.stdout).unwrap()
    }

    fn output(&self, project: &Path, action: &[&str]) -> Output {
        let socket = self.socket();
        let mut args = action.to_vec();
        args.extend([
            "--socket",
            socket.to_str().unwrap(),
            "--project",
            project.to_str().unwrap(),
        ]);
        self.command(&args).output().unwrap()
    }

    fn status(&self, project: &Path) -> Vec<String> {
        let text = self.run(project, &["status"]);
        assert!(!text.contains('\u{1b}'), "{text}");
        text.lines().map(str::to_owned).collect()
    }
}

struct Daemon(Child);

impl Drop for Daemon {
    fn drop(&mut self) {
        let _ = self.0.kill();
        let _ = self.0.wait();
    }
}

fn write(root: &Path, path: &str, text: &str) {
    let file = root.join(path);
    fs::create_dir_all(file.parent().unwrap()).unwrap();
    fs::write(file, text).unwrap();
}

fn git(dir: &Path, args: &[&str]) -> String {
    let output = Command::new("git")
        .arg("-C")
        .arg(dir)
        .args(args)
        .env_remove("GIT_DIR")
        .env_remove("GIT_WORK_TREE")
        .env_remove("GIT_INDEX_FILE")
        .env("GIT_CONFIG_NOSYSTEM", "1")
        .env("GIT_CONFIG_GLOBAL", "/dev/null")
        .env("GIT_AUTHOR_NAME", "Ana")
        .env("GIT_AUTHOR_EMAIL", "ana@example.com")
        .env("GIT_COMMITTER_NAME", "Ana")
        .env("GIT_COMMITTER_EMAIL", "ana@example.com")
        .output()
        .unwrap();
    assert!(output.status.success(), "git {args:?}: {output:?}");
    String::from_utf8(output.stdout).unwrap()
}

/// Waits until `fld status` of `project` holds `line`.
fn status_with(sandbox: &Sandbox, project: &Path, line: &str) -> Vec<String> {
    let deadline = Instant::now() + Duration::from_secs(20);
    loop {
        let lines = sandbox.status(project);
        if lines.iter().any(|found| found == line) {
            return lines;
        }
        assert!(Instant::now() < deadline, "no `{line}` in {lines:#?}");
        std::thread::sleep(Duration::from_millis(50));
    }
}

#[test]
fn fld_status_shows_a_clean_folder_its_changes_the_stash_and_an_unstash_conflict() {
    let sandbox = Sandbox::new();
    let project = sandbox.project(
        "app",
        false,
        &[("README.md", "# app\n"), ("old.md", "old\n")],
    );
    let _daemon = sandbox.serve();
    assert_eq!(
        sandbox.status(&project),
        ["Nothing to record: the project folder is at main r1"]
    );

    write(&project, "README.md", "# app, mine\n");
    write(&project, "docs/new.md", "new\n");
    fs::remove_file(project.join("old.md")).unwrap();
    std::os::unix::fs::symlink("README.md", project.join("readme")).unwrap();
    assert_eq!(
        sandbox.status(&project),
        [
            "Project folder at main r1",
            "",
            "To record: 4 files",
            "  ↳ modified: README.md",
            "  ↳ added: docs/new.md",
            "  ↳ deleted: old.md",
            "  ↳ added: readme (symlink)",
            "  ↳ Next: `fld record` records them on main; `fld stash` puts them aside",
            "",
            "4 files to record",
        ]
    );
    let json: serde_json::Value =
        serde_json::from_str(&sandbox.run(&project, &["status", "--json"])).unwrap();
    assert_eq!(json["head"], "r1");
    assert_eq!(json["changes"][0]["path"], "README.md");
    assert_eq!(json["changes"][0]["kind"], "modified");
    assert_eq!(json["changes"].as_array().unwrap().len(), 4);
    // The status records nothing: the record finds every change still there. The new top-level folder `docs` needs a yes.
    assert!(
        sandbox
            .run(&project, &["record", "--yes"])
            .starts_with("recorded your changes in main as r2")
    );
    assert_eq!(
        sandbox.status(&project),
        ["Nothing to record: the project folder is at main r2"]
    );

    write(&project, "README.md", "# mine\n");
    sandbox.run(&project, &["stash"]);
    let lines = sandbox.status(&project);
    assert_eq!(
        lines[..3],
        ["Project folder at main r2", "", "Stash: 1 entry"]
    );
    assert!(
        lines[3].starts_with("  ↳ stash@{0}: 1 file; stashed on r2 by @ana, "),
        "{lines:#?}"
    );
    assert_eq!(
        lines[4..],
        [
            "    ↳ `fld unstash` applies it next",
            "",
            "nothing to record · 1 stash entry"
        ]
    );

    write(&project, "README.md", "# theirs\n");
    sandbox.run(&project, &["record"]);
    sandbox.run(&project, &["unstash"]);
    let lines = sandbox.status(&project);
    assert_eq!(
        lines[..9],
        [
            "Project folder at main r3",
            "",
            "To record: 1 file",
            "  ↳ modified: README.md",
            "  ↳ Next: `fld record` records them on main; `fld stash` puts them aside",
            "",
            "Unstash conflict: conflict markers of `fld unstash` wait in 1 path",
            "  ↳ README.md",
            "  ↳ Next: fix the conflict markers in these files, then run `fld record`",
        ]
    );
    assert!(
        lines[11].starts_with("  ↳ stash@{0}: 1 file, its unstash conflicts; stashed on r2"),
        "{lines:#?}"
    );
    assert_eq!(
        lines.last().unwrap(),
        "1 file to record · unstash conflict · 1 stash entry"
    );
}

#[test]
fn with_git_sync_fld_status_shows_the_branch_a_path_held_by_main_and_a_moved_head() {
    let sandbox = Sandbox::new();
    let project = sandbox.project("app", true, &[("a.txt", "one\n")]);
    let origin = sandbox.path("origin.git");
    fs::create_dir(&origin).unwrap();
    git(
        &origin,
        &["init", "--quiet", "--bare", "--initial-branch=main"],
    );
    let _daemon = sandbox.serve();
    let added = sandbox
        .command(&[
            "remote",
            "add",
            "origin",
            origin.to_str().unwrap(),
            "--socket",
            sandbox.socket().to_str().unwrap(),
        ])
        .current_dir(&project)
        .output()
        .unwrap();
    assert!(added.status.success(), "{added:?}");
    sandbox.run(&project, &["push"]);
    assert_eq!(
        sandbox.status(&project),
        [
            "Nothing to record: the project folder is at main r1",
            "  ↳ Git: fold main → local branch `main` → origin/`main`",
        ]
    );

    // Someone else changes a.txt on the remote while the human changes it in the folder.
    let other = sandbox.path("other");
    git(
        sandbox.dir.path(),
        &[
            "clone",
            "--quiet",
            origin.to_str().unwrap(),
            other.to_str().unwrap(),
        ],
    );
    write(&other, "a.txt", "theirs\n");
    git(&other, &["commit", "--quiet", "-am", "Change a.txt"]);
    git(&other, &["push", "--quiet", "origin", "main"]);
    write(&project, "a.txt", "mine\n");
    write(&project, "b.txt", "new\n");
    sandbox.run(&project, &["pull"]);
    assert_eq!(
        sandbox.status(&project),
        [
            "Project folder at r1, behind main r2",
            "  ↳ Why: paths main changed hold changes of yours that no revision records",
            "  ↳ Git: fold main → local branch `main` → origin/`main`",
            "",
            "To record: 2 files",
            "  ↳ modified: a.txt, held by main",
            "  ↳ added: b.txt",
            "  ↳ Next: `fld record` records them on main; `fld stash` puts them aside",
            "",
            "Held by main: changes of yours on 1 path that main changed too",
            "  ↳ a.txt",
            "  ↳ Next: run `fld record`, or take the changes back",
            "",
            "2 files to record · 1 held by main",
        ]
    );

    fs::remove_file(project.join("b.txt")).unwrap();
    write(&project, "a.txt", "theirs\n");
    let lines = status_with(
        &sandbox,
        &project,
        "Nothing to record: the project folder is at main r2",
    );
    assert_eq!(
        lines,
        [
            "Nothing to record: the project folder is at main r2",
            "  ↳ Git: fold main → local branch `main` → origin/`main`",
        ]
    );

    git(&project, &["switch", "--quiet", "-c", "side"]);
    assert_eq!(
        sandbox.status(&project),
        [
            "Project folder at main r2",
            "  ↳ Git: fold main → local branch `main` → origin/`main`",
            "",
            "Git branch moved: the local branch or HEAD shows a change fold did not make, so fold does not update the folder",
            "  ↳ Next: run `git switch main` in the project folder",
            "",
            "nothing to record · Git branch moved",
        ]
    );
    git(&project, &["switch", "--quiet", "main"]);
    assert_eq!(
        sandbox.status(&project),
        [
            "Nothing to record: the project folder is at main r2",
            "  ↳ Git: fold main → local branch `main` → origin/`main`",
        ]
    );

    assert_eq!(
        sandbox.run(&project, &["git", "branch", "dev"]),
        "renamed the local branch `main` to `dev`: the next integration commits fold main to `dev`\n"
    );
    assert_eq!(git(&project, &["branch", "--show-current"]), "dev\n");
    assert_eq!(
        sandbox.status(&project),
        [
            "Nothing to record: the project folder is at main r2",
            "  ↳ Git: fold main → local branch `dev` → origin/`main`",
        ]
    );
    assert_eq!(
        sandbox.run(&project, &["git", "branch", "dev"]),
        "the local branch is `dev` already; nothing changed\n"
    );
    let refused = sandbox.output(&project, &["git", "branch", "side"]);
    assert!(!refused.status.success(), "{refused:?}");
}

#[test]
fn fld_untrack_stops_tracking_a_file_the_rules_match_and_leaves_it_on_disk() {
    let sandbox = Sandbox::new();
    let project = sandbox.project(
        "app",
        true,
        &[("README.md", "# app\n"), ("secret.env", "TOKEN=1\n")],
    );
    let _daemon = sandbox.serve();
    // `fld init` wrote a .foldignore already; this one replaces it.
    write(&project, ".foldignore", "*.env\n");
    // Unchanged, the file is only counted; once it changes, it is listed.
    let lines = status_with(
        &sandbox,
        &project,
        "  ↳ 1 tracked file matches ignore rules; `fld status --json` lists them",
    );
    assert!(!lines.contains(&"  ↳ secret.env".to_owned()), "{lines:#?}");
    write(&project, "secret.env", "TOKEN=2\n");
    let lines = status_with(
        &sandbox,
        &project,
        "Tracked although ignored: 1 file, which `fld record` records because main tracks them",
    );
    assert!(
        lines.contains(&"  ↳ modified: secret.env".to_owned()),
        "{lines:#?}"
    );
    assert!(lines.contains(&"  ↳ secret.env".to_owned()), "{lines:#?}");
    assert!(
        !lines.iter().any(|line| line.contains("match ignore rules")),
        "{lines:#?}"
    );

    let file = project.join("secret.env");
    let untracked = sandbox.run(&project, &["untrack", file.to_str().unwrap()]);
    let lines: Vec<&str> = untracked.lines().collect();
    assert!(
        lines[0].starts_with("Stopped tracking 1 file in main as r2, Git commit "),
        "{lines:#?}"
    );
    assert_eq!(lines[1], "  ↳ secret.env");
    assert_eq!(lines.len(), 3, "{lines:#?}");
    assert_eq!(fs::read_to_string(&file).unwrap(), "TOKEN=2\n");
    assert_eq!(git(&project, &["ls-files", "secret.env"]), "");
    assert_eq!(
        sandbox.status(&project),
        [
            "Project folder at main r2",
            "  ↳ Git: fold main → local branch `main`",
            "  ↳ Workers cannot see 1 ignored path: secret.env. `fld share <path>` shares one with them, read-only",
            "",
            "To record: 1 file",
            "  ↳ modified: .foldignore",
            "  ↳ Next: `fld record` records them on main; `fld stash` puts them aside",
            "",
            "1 file to record",
        ]
    );

    let refused = sandbox.output(&project, &["untrack", file.to_str().unwrap()]);
    assert!(!refused.status.success());
    let text = String::from_utf8_lossy(&refused.stderr);
    assert!(text.contains("path_not_tracked"), "{text}");
}

#[test]
fn fld_reset_restore_and_stash_drop_ask_first_and_go_on_with_yes() {
    let sandbox = Sandbox::new();
    let project = sandbox.project("app", false, &[("README.md", "# app\n")]);
    let _daemon = sandbox.serve();
    write(&project, "README.md", "");
    write(&project, "junk", "");
    write(&project, "notes.md", "mine\n");

    // No terminal answers, so the command refuses without --yes and changes nothing.
    let refused = sandbox.output(&project, &["reset"]);
    assert!(!refused.status.success());
    let stderr = String::from_utf8(refused.stderr).unwrap();
    assert!(stderr.contains("fld reset --yes"), "{stderr}");
    assert_eq!(fs::read_to_string(project.join("README.md")).unwrap(), "");

    let notes = project.join("notes.md");
    let restored = sandbox.run(&project, &["restore", "--yes", notes.to_str().unwrap()]);
    assert!(
        restored.contains("these changes go back to main's files: 1 file"),
        "{restored}"
    );
    assert!(
        restored.contains("put back 1 file and stashed their changes as stash@{0}"),
        "{restored}"
    );
    assert!(!notes.exists());

    let reset = sandbox.run(&project, &["reset", "--yes"]);
    assert!(reset.contains("  junk"), "{reset}");
    assert!(
        reset.contains("put back 2 files and stashed their changes as stash@{0}; the project folder holds main r1"),
        "{reset}"
    );
    assert_eq!(
        fs::read_to_string(project.join("README.md")).unwrap(),
        "# app\n"
    );
    assert!(!project.join("junk").exists());
    assert_eq!(
        sandbox.run(&project, &["reset"]),
        "nothing to reset: the project folder has no change that is not recorded\n"
    );

    let refused = sandbox.output(&project, &["stash", "drop"]);
    assert!(!refused.status.success());
    let dropped = sandbox.run(&project, &["stash", "drop", "--yes"]);
    assert!(
        dropped.contains("dropped stash@{0}: 2 files; 1 entry is left"),
        "{dropped}"
    );
    let cleared = sandbox.run(&project, &["stash", "clear", "-y"]);
    assert!(
        cleared.contains("dropped stash@{0}: 1 file; the stash is empty"),
        "{cleared}"
    );
    assert_eq!(
        sandbox.run(&project, &["stash", "clear"]),
        "the stash is empty\n"
    );
}

#[test]
fn fld_record_shows_new_folders_first_and_fld_exclude_leaves_them_out() {
    let sandbox = Sandbox::new();
    let project = sandbox.project(
        "app",
        false,
        &[("README.md", "# app\n"), ("src/lib.rs", "\n")],
    );
    let _daemon = sandbox.serve();
    write(&project, "data/a.csv", "1\n");
    write(&project, "data/b.csv", "2\n");
    write(&project, "src/new.rs", "\n");

    let preview = sandbox.run(&project, &["record", "--dry-run"]);
    assert_eq!(
        preview.lines().collect::<Vec<_>>()[..6],
        [
            "fld record would record 3 files; this dry run recorded nothing",
            "new top-level folders, which main does not hold:",
            "  data/ (2 files)",
            "new files:",
            "  src/new.rs",
            "`fld exclude <path>` leaves a path out of fold and Git on this machine, and a line in `.foldignore` leaves it out for everyone",
        ]
    );

    // Without a terminal a new top-level folder is refused, and nothing is recorded.
    let refused = sandbox.output(&project, &["record"]);
    assert!(!refused.status.success(), "{refused:?}");
    let stderr = String::from_utf8(refused.stderr).unwrap();
    assert!(
        stderr.contains(
            "invalid_request: fld record asks first before it records a new top-level folder"
        ),
        "{stderr}"
    );
    assert!(
        stderr.contains("hint: `fld record --dry-run` shows the change"),
        "{stderr}"
    );
    assert!(
        String::from_utf8(refused.stdout)
            .unwrap()
            .contains("  data/ (2 files)")
    );
    assert_eq!(sandbox.status(&project)[2], "To record: 3 files");

    // A path becomes the line that matches it only, whether it is given absolute or from the current folder.
    let data = project.join("data");
    assert!(
        sandbox
            .run(&project, &["exclude", data.to_str().unwrap()])
            .starts_with("Excluded: /data/. fold and Git leave the paths out")
    );
    let socket = sandbox.socket();
    let again = sandbox
        .command(&["exclude", "./data", "--socket", socket.to_str().unwrap()])
        .current_dir(&project)
        .output()
        .unwrap();
    assert!(again.status.success(), "{again:?}");
    assert_eq!(
        String::from_utf8(again.stdout).unwrap(),
        "Excluded already: /data/\n"
    );
    let outside = sandbox.output(&project, &["exclude", "../elsewhere"]);
    assert!(!outside.status.success(), "{outside:?}");
    assert!(
        String::from_utf8(outside.stderr)
            .unwrap()
            .contains("invalid_path")
    );
    let listed = sandbox.run(&project, &["exclude", "--list"]);
    assert!(listed.contains("  ↳ /data/\n"), "{listed}");
    assert!(!listed.contains("/.fold/"), "{listed}");

    // Only the new file in a folder main holds is left, which needs no terminal.
    assert!(
        sandbox
            .run(&project, &["record"])
            .starts_with("recorded your changes in main as r2")
    );
    assert_eq!(
        sandbox.status(&project),
        [
            "Nothing to record: the project folder is at main r2",
            "  ↳ Workers cannot see 1 ignored path: data/. `fld share <path>` shares one with them, read-only",
        ]
    );

    assert!(
        sandbox
            .run(&project, &["exclude", "--remove", "/data/"])
            .starts_with("No longer excluded: /data/.")
    );
    assert!(
        sandbox
            .run(&project, &["exclude", "--remove", "/data/"])
            .starts_with("Nothing to remove")
    );
    let lines = sandbox.status(&project);
    assert_eq!(lines[2], "To record: 2 files", "{lines:#?}");
    let listed = sandbox.run(&project, &["exclude", "--list"]);
    assert!(!listed.contains("/data/"), "{listed}");
}

#[test]
fn fld_init_reset_explains_itself_and_refuses_without_a_terminal() {
    let sandbox = Sandbox::new();
    let project = sandbox.project("app", false, &[("README.md", "# app\n")]);
    let _daemon = sandbox.serve();
    let socket = sandbox.socket();
    let output = sandbox
        .command(&["init", "--reset", "--socket", socket.to_str().unwrap()])
        .current_dir(&project)
        .stdin(Stdio::null())
        .output()
        .unwrap();
    assert!(!output.status.success(), "{output:?}");
    let stdout = String::from_utf8(output.stdout).unwrap();
    assert!(
        stdout.starts_with(
            "fld init --reset starts this project again at main r1 and keeps its setup:"
        ),
        "{stdout}"
    );
    assert!(stdout.contains("  Git sync is off"), "{stdout}");
    let stderr = String::from_utf8(output.stderr).unwrap();
    assert!(
        stderr.contains("invalid_request: fld init --reset asks first, and no terminal can answer"),
        "{stderr}"
    );
    let backups = fs::read_dir(project.join(".fold"))
        .unwrap()
        .filter(|entry| {
            entry
                .as_ref()
                .unwrap()
                .file_name()
                .to_string_lossy()
                .starts_with("backup-")
        })
        .count();
    assert_eq!(backups, 0);
    assert_eq!(
        sandbox.status(&project),
        ["Nothing to record: the project folder is at main r1"]
    );
}

#[test]
fn fld_exclude_escapes_a_backslash_and_end_spaces_so_the_line_matches_the_path() {
    let sandbox = Sandbox::new();
    let project = sandbox.project("app", false, &[("README.md", "# app\n")]);
    let _daemon = sandbox.serve();
    write(&project, "a\\b", "1\n");
    write(&project, "notes ", "2\n");
    write(&project, "ab", "3\n");
    write(&project, "notes", "4\n");
    for name in ["a\\b", "notes "] {
        let path = project.join(name);
        sandbox.run(&project, &["exclude", path.to_str().unwrap()]);
    }
    let lines = sandbox.status(&project);
    assert_eq!(
        lines[3..6],
        ["To record: 2 files", "  ↳ added: ab", "  ↳ added: notes"],
        "{lines:#?}"
    );
}
