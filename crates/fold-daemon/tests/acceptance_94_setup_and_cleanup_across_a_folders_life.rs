#![cfg(test)]

use std::path::Path;

use fold_daemon::services::projects::gc;
use fold_store::testing::eventually;
use serde_json::{Value, json};

use crate::common::acceptance::Harness;
use crate::folder_runs::{Marks, checks_file};

const ENDPOINT: (&str, &str) = ("src/login.txt", "POST /login\n");

/// The main agent's `cleanup_failed` items, as `get_needs_you` lists them.
async fn cleanup_items(harness: &Harness) -> Vec<Value> {
    let listed = harness.call("main", "get_needs_you", json!({})).await;
    listed["items"]
        .as_array()
        .unwrap()
        .iter()
        .filter(|item| item["kind"] == "cleanup_failed")
        .cloned()
        .collect()
}

/// Acceptance 94: main's `fold-checks.toml` has a `[setup]` and a `[cleanup]` for every folder kind, which leave marks with the folder's variables. A task workspace and a review checkout each wait for their setup; the integration run sets up and cleans up fold's check folder; the integration closes the workspace and the checkout, and each runs its cleanup. A second workspace whose cleanup fails still closes; the main agent's Needs you shows the failure until `fld gc` runs the same cleanup again and it passes.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn acceptance_94_setup_and_cleanup_run_across_a_folders_life() {
    let marks = Marks::new();
    let deny = marks.path("deny");
    let cleanup = format!(
        "if test \"$FOLD_WORKSPACE\" = \"$(cat \"{}\" 2>/dev/null)\"; then echo the cleanup failed >&2; exit 4; fi; {}",
        deny.display(),
        marks.note("cleanup")
    );
    let file = format!(
        "{}\n[[check]]\nname = \"t\"\nrun = \"true\"\nstage = [\"integration\"]\n",
        checks_file(&marks.note("setup"), "", &cleanup, "")
    );
    let mut harness = Harness::start_with_main_files(&[("fold-checks.toml", &file)]).await;
    harness.connect_tagged("main", &["main"]).await;
    let check_dir = Path::new(harness.root()).join(".fold/checks/main");
    let checks_line = format!("checks||check|{}", check_dir.display());
    assert_eq!(
        marks.wait_for("cleanup", 1).await,
        std::slice::from_ref(&checks_line),
        "the preflight of main cleans up the check folder"
    );

    let task = harness
        .create_task("backend", "Add the login endpoint")
        .await;
    let work = harness.start_work("backend", &task).await;
    let ws_line = format!("{}|{task}|workspace|{}", work.workspace, work.dir.display());
    assert!(
        marks.lines("setup").contains(&ws_line),
        "{:?}",
        marks.lines("setup")
    );
    work.write(&[ENDPOINT]);
    let proposal = harness
        .propose("backend", &work, "Add the login endpoint")
        .await;
    harness.give_review("review", &proposal).await;
    let checkout = harness
        .call("review", "create_review_checkout", json!({"id": proposal}))
        .await;
    assert_eq!(checkout["setup"], "passed", "{checkout}");
    let checkout_dir = Path::new(harness.root()).join(checkout["path"].as_str().unwrap());
    let review_line = format!(
        "{}|{task}|review|{}",
        checkout["workspace"].as_str().unwrap(),
        checkout_dir.display()
    );
    assert!(marks.lines("setup").contains(&review_line));

    harness.approve(&proposal).await;
    harness
        .call(
            "review",
            "integrate_proposal",
            json!({"id": proposal, "expected_version": 1}),
        )
        .await;
    eventually(std::time::Duration::from_secs(30), async || {
        let read = harness
            .call("review", "get_proposal", json!({"id": proposal}))
            .await;
        if read["state"] == "integrated" {
            Ok(())
        } else {
            Err(read)
        }
    })
    .await;
    let cleaned = eventually(std::time::Duration::from_secs(30), async || {
        let lines = marks.lines("cleanup");
        let all = [&ws_line, &review_line]
            .iter()
            .all(|line| lines.contains(line));
        if all && lines.iter().filter(|line| **line == checks_line).count() >= 2 {
            Ok(lines)
        } else {
            Err(lines)
        }
    })
    .await;
    assert_eq!(cleaned.len(), 4, "{cleaned:?}");

    let task = harness
        .create_task("backend", "Add the logout endpoint")
        .await;
    let second = harness.start_work("backend", &task).await;
    std::fs::write(&deny, &second.workspace).unwrap();
    harness
        .call(
            "backend",
            "abandon_workspace",
            json!({"ws": second.workspace, "reason": "start over"}),
        )
        .await;
    let item = eventually(std::time::Duration::from_secs(30), async || {
        let items = cleanup_items(&harness).await;
        items.first().cloned().ok_or(items)
    })
    .await;
    assert_eq!(item["folder"], second.workspace.as_str(), "{item}");
    assert_eq!(item["code"], "workspace_cleanup_failed", "{item}");
    let closed = harness
        .call("backend", "get_workspace", json!({"ws": second.workspace}))
        .await;
    assert_eq!(closed["state"], "abandoned", "{closed}");

    std::fs::remove_file(&deny).unwrap();
    gc(&harness.handle, false).await.unwrap();
    assert!(cleanup_items(&harness).await.is_empty());
    assert!(
        marks
            .lines("cleanup")
            .iter()
            .any(|line| line.starts_with(&format!("{}|{task}|workspace|", second.workspace))),
        "{:?}",
        marks.lines("cleanup")
    );
}
