#![cfg(test)]

use std::path::Path;

use crate::common::acceptance::Harness;
use serde_json::json;

const SETUP: &str =
    "[setup]\nrun = \"mkdir -p node_modules && echo ready > node_modules/marker\"\n";

/// Acceptance 56: main's `fold-checks.toml` has a `[setup]` that installs into the ignored `node_modules/`. A new task workspace and a new review checkout each wait for the setup and answer `setup: passed`, with the setup's marker in the folder when the call returns. A tree without `[setup]` answers `setup: none` and runs nothing.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn acceptance_56_fold_runs_the_setup_in_each_new_folder() {
    let mut harness = Harness::start().await;
    harness.connect_tagged("main", &["main"]).await;

    let plain = harness.create_task("backend", "Before the setup").await;
    let created = harness
        .call("backend", "create_workspace", json!({"task": plain}))
        .await;
    assert_eq!(created["setup"], "none", "{created}");

    let opened = harness.call("main", "open_main_workspace", json!({})).await;
    let main_dir = Path::new(harness.root()).join(opened["path"].as_str().unwrap());
    std::fs::write(main_dir.join("fold-checks.toml"), SETUP).unwrap();
    std::fs::write(main_dir.join(".gitignore"), "node_modules/\n").unwrap();
    let recorded = harness
        .call(
            "main",
            "record_changes",
            json!({"ws": opened["workspace"], "message": "Add the setup"}),
        )
        .await;
    let submitted = harness
        .call(
            "main",
            "submit_main_change",
            json!({"changeset": recorded["changeset"], "message": "Add the setup"}),
        )
        .await;
    assert_eq!(submitted["result"], "succeeded", "{submitted}");

    let task = harness
        .create_task("backend", "Add the login endpoint")
        .await;
    let created = harness
        .call("backend", "create_workspace", json!({"task": task}))
        .await;
    assert_eq!(created["setup"], "passed", "{created}");
    assert!(created.get("setup_failure").is_none(), "{created}");
    let workspace = created["workspace"].as_str().unwrap().to_owned();
    let dir = Path::new(harness.root()).join(created["path"].as_str().unwrap());
    assert_eq!(
        std::fs::read_to_string(dir.join("node_modules/marker")).unwrap(),
        "ready\n"
    );

    std::fs::write(dir.join("src.txt"), "login\n").unwrap();
    let recorded = harness
        .call(
            "backend",
            "record_changes",
            json!({"ws": workspace, "message": "Add the endpoint"}),
        )
        .await;
    assert!(recorded["changeset"].as_str().is_some(), "{recorded}");
    let proposed = harness
        .call(
            "backend",
            "create_proposal",
            json!({"intent": "Make the change the task asks for.", "task": task, "title": "Add the login endpoint"}),
        )
        .await;
    let proposal = proposed["id"].as_str().unwrap().to_owned();
    harness.give_review("review", &proposal).await;
    let checkout = harness
        .call("review", "create_review_checkout", json!({"id": proposal}))
        .await;
    assert_eq!(checkout["setup"], "passed", "{checkout}");
    let checkout_dir = Path::new(harness.root()).join(checkout["path"].as_str().unwrap());
    assert!(checkout_dir.join("node_modules/marker").exists());

    let again = harness
        .call("review", "create_review_checkout", json!({"id": proposal}))
        .await;
    assert_eq!(
        again["setup"], "none",
        "a checkout fold already made runs no setup again"
    );
}

/// Acceptance 56, a failed setup: the create still succeeds, and its answer names the stable code, the exit code, the end of the log and the next step.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn acceptance_56_a_failed_setup_is_told_with_its_log() {
    let mut harness = Harness::start().await;
    harness.connect_tagged("main", &["main"]).await;
    let opened = harness.call("main", "open_main_workspace", json!({})).await;
    let main_dir = Path::new(harness.root()).join(opened["path"].as_str().unwrap());
    std::fs::write(
        main_dir.join("fold-checks.toml"),
        "[setup]\nrun = \"echo no lockfile >&2; exit 3\"\n",
    )
    .unwrap();
    let recorded = harness
        .call(
            "main",
            "record_changes",
            json!({"ws": opened["workspace"], "message": "Add the setup"}),
        )
        .await;
    let submitted = harness
        .call(
            "main",
            "submit_main_change",
            json!({"changeset": recorded["changeset"], "message": "Add the setup"}),
        )
        .await;
    assert_eq!(submitted["result"], "succeeded", "{submitted}");

    let task = harness
        .create_task("backend", "Add the login endpoint")
        .await;
    let created = harness
        .call("backend", "create_workspace", json!({"task": task}))
        .await;
    assert_eq!(created["setup"], "failed", "{created}");
    assert!(created["workspace"].as_str().is_some(), "{created}");
    let failure = &created["setup_failure"];
    assert_eq!(failure["code"], "workspace_setup_failed", "{created}");
    assert_eq!(failure["exit_code"], 3, "{created}");
    assert!(
        failure["log"].as_str().unwrap().ends_with("no lockfile"),
        "{created}"
    );
    assert!(
        failure["hint"]
            .as_str()
            .unwrap()
            .contains("tell your lead with send_message"),
        "{created}"
    );
}
