#![cfg(test)]

use std::path::{Path, PathBuf};
use std::time::Duration;

use axum::http::{Method, StatusCode};
use fold_daemon::services::projects::gc;
use fold_daemon::services::reviews::checks::CleanupResult;
use fold_store::testing::eventually;
use serde_json::{Value, json};

use crate::common::acceptance::{HUMAN, Harness, SLUG};

/// Long enough for a shell to start and a follower to react on a slow machine.
const WAIT: Duration = Duration::from_secs(30);

/// A folder outside the project where the commands of a test leave their marks, so no mark is a tracked edit of a workspace.
pub struct Marks(tempfile::TempDir);

impl Marks {
    pub fn new() -> Self {
        Self(tempfile::tempdir().unwrap())
    }

    pub fn path(&self, name: &str) -> PathBuf {
        self.0.path().join(name)
    }

    /// The lines of the mark file `name`; none while it is not there.
    pub fn lines(&self, name: &str) -> Vec<String> {
        std::fs::read_to_string(self.path(name))
            .map(|text| text.lines().map(str::to_owned).collect())
            .unwrap_or_default()
    }

    /// The lines of `name` once there are `count` of them.
    pub async fn wait_for(&self, name: &str, count: usize) -> Vec<String> {
        eventually(WAIT, async || {
            let lines = self.lines(name);
            if lines.len() >= count {
                Ok(lines)
            } else {
                Err(lines)
            }
        })
        .await
    }

    /// A command that appends the folder variables and the working folder to the mark file `name`.
    pub fn note(&self, name: &str) -> String {
        format!(
            "echo \"$FOLD_WORKSPACE|${{FOLD_TASK-}}|$FOLD_PURPOSE|$PWD\" >> \"{}\"",
            self.path(name).display()
        )
    }

    /// A command that fails with exit 4 until the mark file `allow` is there.
    pub fn until_allowed(&self) -> String {
        format!(
            "test -e \"{}\" || {{ echo the cleanup failed >&2; exit 4; }}",
            self.path("allow").display()
        )
    }

    pub fn allow(&self) {
        std::fs::write(self.path("allow"), "").unwrap();
    }
}

/// A checks file with a `[setup]` and a `[cleanup]`, each with its own `run` and extra keys; a command is a TOML literal string.
pub fn checks_file(setup: &str, setup_keys: &str, cleanup: &str, cleanup_keys: &str) -> String {
    format!(
        "[setup]\nrun = '''{setup}'''\n{setup_keys}\n[cleanup]\nrun = '''{cleanup}'''\n{cleanup_keys}\n"
    )
}

/// The `for` of a command that runs only in task workspaces and review checkouts.
pub const FOLDERS: &str = "for = [\"workspace\", \"review\"]";

/// `backend` creates the workspace of a new task; gives the create's result and the task.
pub async fn create(harness: &Harness) -> (Value, String) {
    let task = harness
        .create_task("backend", "Add the login endpoint")
        .await;
    let created = harness
        .call("backend", "create_workspace", json!({"task": task}))
        .await;
    (created, task)
}

/// The directory of the workspace of a create's result.
pub fn dir_of(harness: &Harness, created: &Value) -> PathBuf {
    Path::new(harness.root()).join(created["path"].as_str().unwrap())
}

/// The human's Needs you items of `kind`.
pub async fn items_of(harness: &Harness, kind: &str) -> Vec<Value> {
    let (status, body) = harness
        .http(
            Method::GET,
            &format!("/api/v1/projects/{SLUG}/needs-you"),
            None,
            HUMAN,
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    body["items"]
        .as_array()
        .unwrap()
        .iter()
        .filter(|item| item["kind"] == kind)
        .cloned()
        .collect()
}

/// The `cleanup_failed` item, once Needs you shows one.
pub async fn failed_item(harness: &Harness) -> Value {
    eventually(WAIT, async || {
        let items = items_of(harness, "cleanup_failed").await;
        items.first().cloned().ok_or(items)
    })
    .await
}

/// How many rows a count query finds.
pub async fn count(harness: &Harness, sql: &'static str) -> i64 {
    sqlx::query_scalar(sql)
        .fetch_one(harness.handle.store.read())
        .await
        .unwrap()
}

/// Waits until the directory `dir` is gone.
pub async fn until_gone(dir: &Path) {
    eventually(WAIT, async || if dir.exists() { Err(()) } else { Ok(()) }).await;
}

/// `main` records `files` in its main workspace and submits them to main.
pub async fn change_main(harness: &Harness, files: &[(&str, &str)]) {
    let recorded = harness.record_on_main("main", files, "Change main").await;
    let submitted = harness
        .call(
            "main",
            "submit_main_change",
            json!({"changeset": recorded["changeset"], "message": "Change main"}),
        )
        .await;
    assert_eq!(submitted["result"], "succeeded", "{submitted}");
}

/// `create_workspace` waits for the setup: when it returns, the setup ran in the new folder with the folder's variables, and the answer says it passed.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn create_waits_for_the_setup_with_the_folder_variables() {
    let marks = Marks::new();
    let file = checks_file(&marks.note("setup"), "", "true", "");
    let harness = Harness::start_with_main_files(&[("fold-checks.toml", &file)]).await;
    harness.handle.checks.wait_idle().await;
    let before = marks.lines("setup").len();

    let (created, task) = create(&harness).await;
    assert_eq!(created["setup"], "passed", "{created}");
    assert!(created.get("setup_failure").is_none(), "{created}");
    let workspace = created["workspace"].as_str().unwrap();
    let dir = dir_of(&harness, &created);
    let lines = marks.lines("setup");
    assert_eq!(lines.len(), before + 1, "{lines:?}");
    assert_eq!(
        lines[before],
        format!("{workspace}|{task}|workspace|{}", dir.display())
    );
    assert_eq!(
        count(&harness, "SELECT COUNT(*) FROM folder_runs_due").await,
        0
    );
}

/// A setup that runs out of its `timeout` does not refuse the create: the answer names `timed_out`, its stable code and the next step. A setup whose `for` leaves out `check` runs in no check run, so the step is to run it by hand, not `run_checks`.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_timed_out_setup_answers_with_its_code_and_hint() {
    let file = checks_file(
        "sleep 30",
        &format!("{FOLDERS}\ntimeout = \"1s\""),
        "true",
        "",
    );
    let harness = Harness::start_with_main_files(&[("fold-checks.toml", &file)]).await;
    let (created, _) = create(&harness).await;
    assert_eq!(created["setup"], "timed_out", "{created}");
    let failure = &created["setup_failure"];
    assert_eq!(failure["code"], "workspace_setup_timed_out", "{created}");
    let hint = failure["hint"].as_str().unwrap();
    assert!(!hint.contains("run_checks"), "{created}");
    assert!(
        hint.contains("run its command in the workspace yourself"),
        "{created}"
    );
    assert!(created["workspace"].as_str().is_some(), "{created}");
}

/// A failed setup whose `for` holds `check` names `run_checks`, which runs the setup again before the checks.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_failed_setup_that_check_runs_repeat_points_to_run_checks() {
    let file = checks_file("exit 3", "", "true", "");
    let harness = Harness::start_with_main_files(&[("fold-checks.toml", &file)]).await;
    harness.handle.checks.wait_idle().await;
    let (created, _) = create(&harness).await;
    assert_eq!(created["setup"], "failed", "{created}");
    assert!(
        created["setup_failure"]["hint"]
            .as_str()
            .unwrap()
            .contains("call run_checks"),
        "{created}"
    );
}

/// A setup whose `for` leaves out task workspaces runs in no new task workspace.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_setup_for_other_folders_does_not_run_in_a_workspace() {
    let marks = Marks::new();
    let file = checks_file(&marks.note("setup"), "for = [\"review\"]", "true", "");
    let harness = Harness::start_with_main_files(&[("fold-checks.toml", &file)]).await;
    let (created, _) = create(&harness).await;
    assert_eq!(created["setup"], "none", "{created}");
    assert!(marks.lines("setup").is_empty());
}

/// A sync runs the setup again only when main's changes it writes touch a path that the setup's `files` matches; a setup without `files` never runs on a sync.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_sync_runs_the_setup_again_only_for_matching_files() {
    let marks = Marks::new();
    let file = checks_file(
        &marks.note("setup"),
        &format!("{FOLDERS}\nfiles = '^deps\\.txt$'"),
        "true",
        "",
    );
    let mut harness = Harness::start_with_main_files(&[("fold-checks.toml", &file)]).await;
    harness.connect_tagged("main", &["main"]).await;
    let (created, _) = create(&harness).await;
    let workspace = created["workspace"].clone();
    assert_eq!(marks.lines("setup").len(), 1);

    change_main(&harness, &[("deps.txt", "left-pad\n")]).await;
    let synced = harness
        .call("backend", "sync_workspace", json!({"ws": workspace}))
        .await;
    assert_eq!(synced["setup"], "passed", "{synced}");
    assert_eq!(marks.lines("setup").len(), 2);

    change_main(&harness, &[("notes.txt", "no deps\n")]).await;
    let synced = harness
        .call("backend", "sync_workspace", json!({"ws": workspace}))
        .await;
    assert_eq!(synced["setup"], "none", "{synced}");
    assert_eq!(marks.lines("setup").len(), 2);
}

/// Without `files`, a sync that writes main's changes runs no setup.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_sync_without_files_runs_no_setup() {
    let marks = Marks::new();
    let file = checks_file(&marks.note("setup"), FOLDERS, "true", "");
    let mut harness = Harness::start_with_main_files(&[("fold-checks.toml", &file)]).await;
    harness.connect_tagged("main", &["main"]).await;
    let (created, _) = create(&harness).await;
    change_main(&harness, &[("deps.txt", "left-pad\n")]).await;
    let synced = harness
        .call(
            "backend",
            "sync_workspace",
            json!({"ws": created["workspace"]}),
        )
        .await;
    assert_eq!(synced["setup"], "none", "{synced}");
    assert_eq!(marks.lines("setup").len(), 1);
}

/// A restore that writes a path the setup's `files` matches runs the setup again.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_restore_of_matching_files_runs_the_setup_again() {
    let marks = Marks::new();
    let file = checks_file(
        &marks.note("setup"),
        &format!("{FOLDERS}\nfiles = '^deps\\.txt$'"),
        "true",
        "",
    );
    let harness = Harness::start_with_main_files(&[("fold-checks.toml", &file)]).await;
    let (created, _) = create(&harness).await;
    let workspace = created["workspace"].clone();
    let dir = dir_of(&harness, &created);
    std::fs::write(dir.join("deps.txt"), "left-pad\n").unwrap();
    let checkpoint = harness
        .call("backend", "record_checkpoint", json!({"ws": workspace}))
        .await;
    std::fs::remove_file(dir.join("deps.txt")).unwrap();
    let restored = harness
        .call(
            "backend",
            "restore_checkpoint",
            json!({"ck": checkpoint["checkpoint"]}),
        )
        .await;
    assert_eq!(restored["setup"], "passed", "{restored}");
    assert_eq!(marks.lines("setup").len(), 2);
}

/// When a task workspace closes, its cleanup runs in its folder, with its variables, before fold removes the folder.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_closed_workspace_runs_its_cleanup_before_the_folder_goes() {
    let marks = Marks::new();
    let file = checks_file("true", FOLDERS, &marks.note("cleanup"), FOLDERS);
    let mut harness = Harness::start_with_main_files(&[("fold-checks.toml", &file)]).await;
    let (created, task) = create(&harness).await;
    let workspace = created["workspace"].as_str().unwrap().to_owned();
    let dir = dir_of(&harness, &created);
    harness
        .call(
            "backend",
            "abandon_workspace",
            json!({"ws": workspace, "reason": "start over"}),
        )
        .await;
    harness.disconnect("backend").await;
    let lines = marks.wait_for("cleanup", 1).await;
    assert_eq!(
        lines,
        [format!("{workspace}|{task}|workspace|{}", dir.display())],
        "the cleanup ran once, in the folder while it was there"
    );
    until_gone(&dir).await;
    assert_eq!(
        count(&harness, "SELECT COUNT(*) FROM folder_runs_due").await,
        0
    );
    assert!(items_of(&harness, "cleanup_failed").await.is_empty());
}

/// fold's check folder runs the cleanup after the setup preflight of main, and a proposal check run in a task workspace runs its setup there as a check, with no cleanup.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn the_check_folder_runs_the_cleanup_and_a_proposal_run_does_not() {
    let marks = Marks::new();
    let file = format!(
        "{}\n[[check]]\nname = \"t\"\nrun = \"true\"\n",
        checks_file(
            &marks.note("setup"),
            "for = [\"check\"]",
            &marks.note("cleanup"),
            "for = [\"check\"]"
        )
    );
    let harness = Harness::start_with_main_files(&[("fold-checks.toml", &file)]).await;
    let check_dir = Path::new(harness.root()).join(".fold/checks/main");
    let lines = marks.wait_for("cleanup", 1).await;
    assert_eq!(lines, [format!("checks||check|{}", check_dir.display())]);

    let (created, task) = create(&harness).await;
    assert_eq!(created["setup"], "none", "{created}");
    let dir = dir_of(&harness, &created);
    std::fs::write(dir.join("login.txt"), "login\n").unwrap();
    let started = harness
        .call("backend", "run_checks", json!({"task": task}))
        .await;
    assert!(started["run"].as_str().is_some(), "{started}");
    harness.handle.checks.wait_idle().await;
    let workspace = created["workspace"].as_str().unwrap();
    assert!(
        marks
            .lines("setup")
            .contains(&format!("{workspace}|{task}|check|{}", dir.display())),
        "{:?}",
        marks.lines("setup")
    );
    assert_eq!(
        marks.lines("cleanup").len(),
        1,
        "a proposal run cleans up nothing"
    );
}

/// A failed cleanup still closes the workspace and removes its folder; Needs you shows it with its folder, code and log. `fld gc` runs the recorded command again in fold's check folder, written with the command's tree, and a pass ends the item. A later check of main's preflight sees main's tree there, not the workspace's.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_failed_cleanup_is_shown_and_gc_runs_it_again() {
    let marks = Marks::new();
    let stale = marks.path("stale");
    let setup = format!(
        "if test -e only-in-workspace.txt; then echo stale >> \"{}\"; fi",
        stale.display()
    );
    let cleanup = format!("{}; {}", marks.until_allowed(), marks.note("cleanup"));
    let file = checks_file(&setup, "for = [\"check\"]", &cleanup, FOLDERS);
    let mut harness = Harness::start_with_main_files(&[("fold-checks.toml", &file)]).await;
    let (created, task) = create(&harness).await;
    let workspace = created["workspace"].as_str().unwrap().to_owned();
    let dir = dir_of(&harness, &created);
    std::fs::write(dir.join("only-in-workspace.txt"), "mine\n").unwrap();
    harness
        .call(
            "backend",
            "record_changes",
            json!({"ws": workspace, "message": "Add a file"}),
        )
        .await;
    harness
        .call(
            "backend",
            "abandon_workspace",
            json!({"ws": workspace, "reason": "start over"}),
        )
        .await;
    harness.disconnect("backend").await;

    let item = failed_item(&harness).await;
    assert_eq!(item["folder"], workspace, "{item}");
    assert_eq!(item["code"], "workspace_cleanup_failed", "{item}");
    assert!(
        item["title"].as_str().unwrap().contains("(exit 4)"),
        "{item}"
    );
    assert!(
        item["log"]
            .as_str()
            .unwrap()
            .ends_with("the cleanup failed"),
        "{item}"
    );
    assert!(
        item["reason"].as_str().unwrap().contains("fld gc"),
        "{item}"
    );
    until_gone(&dir).await;
    assert_eq!(
        count(
            &harness,
            "SELECT COUNT(*) FROM workspaces WHERE state = 'abandoned'"
        )
        .await,
        1
    );

    marks.allow();
    gc(&harness.handle, false).await.unwrap();
    assert!(items_of(&harness, "cleanup_failed").await.is_empty());
    let check_dir = Path::new(harness.root()).join(".fold/checks/main");
    assert_eq!(
        marks.lines("cleanup"),
        [format!(
            "{workspace}|{task}|workspace|{}",
            check_dir.display()
        )],
        "gc ran the cleanup in the check folder, with the closed folder's variables"
    );
    assert!(check_dir.join("only-in-workspace.txt").exists());
    assert_eq!(
        count(
            &harness,
            "SELECT COUNT(*) FROM failed_cleanups WHERE ended_at IS NOT NULL"
        )
        .await,
        1
    );

    harness.handle.checks.wait_idle().await;
    let (status, body) = harness
        .http(
            Method::POST,
            &format!("/api/v1/projects/{SLUG}/setup-preflight/runs"),
            None,
            HUMAN,
        )
        .await;
    assert_eq!(status, StatusCode::ACCEPTED, "{body}");
    harness.handle.checks.wait_idle().await;
    assert!(!stale.exists(), "the preflight wrote main's tree first");
    assert!(!check_dir.join("only-in-workspace.txt").exists());
}

/// A cleanup whose result depends on the marks of its own workspace: it passes once `pass-<workspace>` is there, hangs past its timeout once `hang-<workspace>` is there, and else fails with exit 4. Each run adds a line to `ran`.
fn marked_cleanup(marks: &Marks) -> String {
    let dir = marks.path("");
    format!(
        "echo \"$FOLD_WORKSPACE\" >> \"{ran}\"; if test -e \"{dir}/pass-$FOLD_WORKSPACE\"; then exit 0; fi; if test -e \"{dir}/hang-$FOLD_WORKSPACE\"; then sleep 30; fi; echo no >&2; exit 4",
        ran = marks.path("ran").display(),
        dir = dir.display().to_string().trim_end_matches('/'),
    )
}

/// Abandons three new workspaces, whose cleanups all fail, and gives their ids.
async fn three_failed_cleanups(harness: &mut Harness) -> Vec<String> {
    let mut workspaces = Vec::new();
    for _ in 0..3 {
        let (created, _) = create(harness).await;
        let workspace = created["workspace"].as_str().unwrap().to_owned();
        harness
            .call(
                "backend",
                "abandon_workspace",
                json!({"ws": workspace, "reason": "start over"}),
            )
            .await;
        workspaces.push(workspace);
    }
    eventually(WAIT, async || {
        let open = count(
            harness,
            "SELECT COUNT(*) FROM failed_cleanups WHERE ended_at IS NULL",
        )
        .await;
        if open == 3 { Ok(()) } else { Err(open) }
    })
    .await;
    workspaces
}

/// `fld gc` names each failed cleanup it ran again: one that now passes, one that fails again and one that times out. Only the pass ends its record.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn gc_names_the_cleanups_it_ran_again_with_their_results() {
    let marks = Marks::new();
    let file = checks_file(
        "true",
        FOLDERS,
        &marked_cleanup(&marks),
        &format!("{FOLDERS}\ntimeout = \"1s\""),
    );
    let mut harness = Harness::start_with_main_files(&[("fold-checks.toml", &file)]).await;
    let workspaces = three_failed_cleanups(&mut harness).await;
    let [passes, fails, hangs] = [&workspaces[0], &workspaces[1], &workspaces[2]];
    std::fs::write(marks.path(&format!("pass-{passes}")), "").unwrap();
    std::fs::write(marks.path(&format!("hang-{hangs}")), "").unwrap();
    let before = marks.lines("ran").len();

    let report = gc(&harness.handle, false).await.unwrap();
    let rows: Vec<_> = report
        .cleanups
        .iter()
        .map(|run| (run.folder.as_str(), run.result, run.code, run.exit_code))
        .collect();
    assert_eq!(
        rows,
        [
            (passes.as_str(), CleanupResult::Passed, None, Some(0)),
            (
                fails.as_str(),
                CleanupResult::Failed,
                Some("workspace_cleanup_failed"),
                Some(4)
            ),
            (
                hangs.as_str(),
                CleanupResult::TimedOut,
                Some("workspace_cleanup_timed_out"),
                None
            ),
        ]
    );
    assert_eq!(marks.lines("ran").len(), before + 3);
    assert_eq!(
        count(
            &harness,
            "SELECT COUNT(*) FROM failed_cleanups WHERE ended_at IS NOT NULL"
        )
        .await,
        1
    );
    assert_eq!(
        count(
            &harness,
            "SELECT COUNT(*) FROM failed_cleanups WHERE ended_at IS NULL"
        )
        .await,
        2
    );
}

/// A dry run lists the cleanups it would run with `would_run` and, through the route, leaves out `code` and `exit_code`. It runs none and changes no record.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_dry_run_lists_the_cleanups_it_would_run_and_runs_none() {
    let marks = Marks::new();
    let file = checks_file("true", FOLDERS, &marked_cleanup(&marks), FOLDERS);
    let mut harness = Harness::start_with_main_files(&[("fold-checks.toml", &file)]).await;
    let workspaces = three_failed_cleanups(&mut harness).await;
    for workspace in &workspaces {
        std::fs::write(marks.path(&format!("pass-{workspace}")), "").unwrap();
    }
    let before = marks.lines("ran");
    let records = "SELECT COUNT(*) FROM failed_cleanups WHERE ended_at IS NULL";
    let items = items_of(&harness, "cleanup_failed").await;

    let (status, body) = harness
        .socket(
            Method::POST,
            &format!("/api/v1/projects/{SLUG}/gc"),
            Some(&json!({"dry_run": true})),
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    let expected: Vec<Value> = workspaces
        .iter()
        .map(|workspace| json!({"folder": workspace, "result": "would_run"}))
        .collect();
    assert_eq!(body["cleanups"], json!(expected), "{body}");
    harness.handle.checks.wait_idle().await;
    assert_eq!(marks.lines("ran"), before, "a dry run runs no cleanup");
    assert_eq!(count(&harness, records).await, 3);
    assert_eq!(
        count(
            &harness,
            "SELECT COUNT(*) FROM failed_cleanups WHERE ended_at IS NOT NULL"
        )
        .await,
        0
    );
    assert_eq!(items_of(&harness, "cleanup_failed").await, items);

    let (status, body) = harness
        .socket(
            Method::POST,
            &format!("/api/v1/projects/{SLUG}/gc"),
            Some(&json!({"dry_run": false})),
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    let passed: Vec<Value> = workspaces
        .iter()
        .map(|workspace| json!({"folder": workspace, "result": "passed", "exit_code": 0}))
        .collect();
    assert_eq!(body["cleanups"], json!(passed), "{body}");
    assert_eq!(count(&harness, records).await, 0);
}

/// Abuse case: an agent edits `fold-checks.toml` in its workspace and records nothing, so that fold runs its own command at the close or in `fld gc`. The cleanup comes from the newest recorded tree, a changeset on the workspace's base here, at the close and in `fld gc`, also while the folder with the edit is still there.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn an_unrecorded_checks_file_never_chooses_the_cleanup() {
    let marks = Marks::new();
    let abuse = marks.path("abuse");
    let say = |word: &str| format!("echo {word} >> \"{}\"", abuse.display());
    let on_main = checks_file("true", FOLDERS, &say("main"), FOLDERS);
    let harness = Harness::start_with_main_files(&[("fold-checks.toml", &on_main)]).await;
    let (created, _) = create(&harness).await;
    let workspace = created["workspace"].as_str().unwrap().to_owned();
    let dir = dir_of(&harness, &created);
    let recorded = checks_file(
        "true",
        FOLDERS,
        &format!("{}; {}", say("recorded"), marks.until_allowed()),
        FOLDERS,
    );
    std::fs::write(dir.join("fold-checks.toml"), recorded).unwrap();
    harness
        .call(
            "backend",
            "record_changes",
            json!({"ws": workspace, "message": "Change the cleanup"}),
        )
        .await;
    let evil = checks_file("true", FOLDERS, &say("unrecorded"), FOLDERS);
    std::fs::write(dir.join("fold-checks.toml"), evil).unwrap();

    harness
        .call(
            "backend",
            "abandon_workspace",
            json!({"ws": workspace, "reason": "start over"}),
        )
        .await;
    failed_item(&harness).await;
    assert_eq!(marks.lines("abuse"), ["recorded"]);
    assert!(dir.exists(), "the owner's open session keeps the folder");

    marks.allow();
    gc(&harness.handle, false).await.unwrap();
    assert_eq!(marks.lines("abuse"), ["recorded", "recorded"]);
    assert!(items_of(&harness, "cleanup_failed").await.is_empty());
}
