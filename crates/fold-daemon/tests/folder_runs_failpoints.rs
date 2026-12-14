#![cfg(test)]

use fold_daemon::services::projects::gc;
use fold_daemon::services::reviews::checks::CleanupResult;
use fold_daemon::services::workspaces::{DirectoryRemoval, WorkspaceService};
use serde_json::json;

use crate::common::acceptance::Harness;
use crate::folder_runs::{FOLDERS, Marks, checks_file, count, create, dir_of, until_gone};

const DUE: &str = "SELECT COUNT(*) FROM folder_runs_due";

/// A daemon that stops during the setup of a new workspace leaves it due; the create answers that it did not end, and the next start runs the setup again in the still active workspace.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_setup_a_stop_cut_short_runs_again_after_the_restart() {
    let scenario = fail::FailScenario::setup();
    let marks = Marks::new();
    let file = checks_file(&marks.note("setup"), FOLDERS, "true", "");
    let mut harness = Harness::start_with_main_files(&[("fold-checks.toml", &file)]).await;
    fail::cfg("folder_setup_before_run", "return").unwrap();
    let (created, task) = create(&harness).await;
    assert_eq!(created["setup"], "failed", "{created}");
    assert!(
        created["setup_failure"]["log"]
            .as_str()
            .unwrap()
            .contains("the daemon stopped"),
        "{created}"
    );
    assert!(marks.lines("setup").is_empty());
    assert_eq!(count(&harness, DUE).await, 1);
    fail::remove("folder_setup_before_run");

    harness.restart().await;
    let workspace = created["workspace"].as_str().unwrap();
    let dir = dir_of(&harness, &created);
    let lines = marks.wait_for("setup", 1).await;
    assert_eq!(
        lines,
        [format!("{workspace}|{task}|workspace|{}", dir.display())]
    );
    harness.handle.checks.wait_idle().await;
    assert_eq!(count(&harness, DUE).await, 0);
    scenario.teardown();
}

/// A daemon that stops before the cleanup of a closed workspace ran keeps the folder: neither the removal nor `fld gc` removes it while the cleanup is due. The next start runs the cleanup, then the folder goes.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_folder_waits_for_a_cleanup_a_stop_cut_short() {
    let scenario = fail::FailScenario::setup();
    let marks = Marks::new();
    let file = checks_file("true", FOLDERS, &marks.note("cleanup"), FOLDERS);
    let mut harness = Harness::start_with_main_files(&[("fold-checks.toml", &file)]).await;
    let (created, _) = create(&harness).await;
    let workspace = created["workspace"].as_str().unwrap().to_owned();
    let dir = dir_of(&harness, &created);
    fail::cfg("folder_cleanup_before_run", "return").unwrap();
    harness
        .call(
            "backend",
            "abandon_workspace",
            json!({"ws": workspace, "reason": "start over"}),
        )
        .await;
    harness.disconnect("backend").await;

    let service = WorkspaceService::for_project(&harness.handle);
    let removal = service
        .remove_closed_directory(workspace.parse().unwrap())
        .await
        .unwrap();
    assert_eq!(removal, DirectoryRemoval::CleanupDue);
    gc(&harness.handle, false).await.unwrap();
    assert!(dir.exists(), "no removal before the cleanup was tried");
    assert!(marks.lines("cleanup").is_empty());
    assert_eq!(count(&harness, DUE).await, 1);
    fail::remove("folder_cleanup_before_run");

    harness.restart().await;
    marks.wait_for("cleanup", 1).await;
    until_gone(&dir).await;
    assert_eq!(count(&harness, DUE).await, 0);
    scenario.teardown();
}

/// `fld gc` names a due cleanup that a stop cut short: a dry run lists it with `would_run` and runs nothing, and the next real run runs it and names it with its result.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn gc_names_a_due_cleanup_it_runs() {
    let scenario = fail::FailScenario::setup();
    let marks = Marks::new();
    let file = checks_file("true", FOLDERS, &marks.note("cleanup"), FOLDERS);
    let mut harness = Harness::start_with_main_files(&[("fold-checks.toml", &file)]).await;
    let (created, _) = create(&harness).await;
    let workspace = created["workspace"].as_str().unwrap().to_owned();
    fail::cfg("folder_cleanup_before_run", "return").unwrap();
    harness
        .call(
            "backend",
            "abandon_workspace",
            json!({"ws": workspace, "reason": "start over"}),
        )
        .await;
    harness.disconnect("backend").await;
    let report = gc(&harness.handle, false).await.unwrap();
    assert!(report.cleanups.is_empty(), "{:?}", report.cleanups);
    assert_eq!(count(&harness, DUE).await, 1);
    fail::remove("folder_cleanup_before_run");

    let planned = gc(&harness.handle, true).await.unwrap();
    let rows: Vec<_> = planned
        .cleanups
        .iter()
        .map(|run| (run.folder.as_str(), run.result, run.code, run.exit_code))
        .collect();
    assert_eq!(
        rows,
        [(workspace.as_str(), CleanupResult::WouldRun, None, None)]
    );
    assert!(
        marks.lines("cleanup").is_empty(),
        "a dry run runs no cleanup"
    );
    assert_eq!(count(&harness, DUE).await, 1);

    let report = gc(&harness.handle, false).await.unwrap();
    let rows: Vec<_> = report
        .cleanups
        .iter()
        .map(|run| (run.folder.as_str(), run.result, run.code, run.exit_code))
        .collect();
    assert_eq!(
        rows,
        [(workspace.as_str(), CleanupResult::Passed, None, Some(0))]
    );
    assert_eq!(marks.lines("cleanup").len(), 1);
    assert_eq!(count(&harness, DUE).await, 0);
    scenario.teardown();
}
