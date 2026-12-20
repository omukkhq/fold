#![cfg(test)]

// A supervised omp task worker builds its task on the real `fld omp-agent` adapter and the scripted omp of `mixed_review`: it writes with fold's file tools, runs its shell, records, runs the checks, waits for them and proposes. It is stopped, a Claude Code reviewer (`fld dev stub`) requests changes, the same omp worker resumes its own session in a new process and sends v2, and fold integrates it. `mixed_review::an_omp_task_workers_tools_refuse_what_the_hook_refuses` holds the refusals of its tools.

use std::fs;

use fold_store::testing::eventually;
use serde_json::{Value, json};

use crate::mixed_review::{building, get, worker};

/// A build turn runs fold's commands, checks and a review on a loaded test host, so it gets longer than one fold step.
const WAIT: std::time::Duration = std::time::Duration::from_secs(90);

fn script(root: &std::path::Path, name: &str, turns: &Value) {
    let path = root.join(".fold/dev-stub").join(format!("{name}.json"));
    fs::write(path, json!({"turns": turns}).to_string()).unwrap();
}

#[tokio::test]
async fn acceptance_116_an_omp_task_worker_builds_revises_and_integrates() {
    let run = building("build").await;
    let proposal = eventually(WAIT, async || {
        let errors = run.errors();
        assert!(errors.is_empty(), "{errors}");
        let current = get(&run.api, &format!("/tasks/{}", run.task)).await;
        current["proposal"]["id"]
            .as_str()
            .map(str::to_owned)
            .ok_or(current)
    })
    .await;
    let view = get(&run.api, "/workers").await;
    let builder = worker(&view, "builder").clone();
    assert_eq!(builder["route"]["runtime"], "omp");
    assert_eq!(builder["route"]["account"], "checker");
    let session = builder["session_id"].as_str().unwrap().to_owned();
    // omp's prompt starts with the launch prompt that fold composed as for Claude Code.
    let folder = run.root.join(".fold/workers/builder");
    let launch = fs::read_to_string(folder.join("omp-launch.md")).unwrap();
    let prompt = fs::read_to_string(folder.join("omp-prompt.md")).unwrap();
    assert!(prompt.starts_with(&launch));
    assert!(prompt.contains(&format!(
        "Your start folder is `{}`",
        folder.join("start").display()
    )));
    // A stop keeps the worker's session and claims; the requested changes resume it.
    run.main.ok("stop_worker", json!({"name": "builder"})).await;
    eventually(WAIT, async || {
        let view = get(&run.api, "/workers").await;
        if worker(&view, "builder")["state"] == "stopped" {
            Ok(())
        } else {
            Err(view)
        }
    })
    .await;

    script(
        &run.root,
        "inspector",
        &json!([
            {"steps": [{"call": {"tool": "submit_review", "arguments": {
                "id": &proposal, "version": 1, "verdict": "request_changes",
                "body": "greeting.txt:1: name fold, not world."
            }}}]},
            {"when": "v2", "steps": [{"call": {"tool": "submit_review", "arguments": {
                "id": &proposal, "version": 2, "verdict": "approve", "body": "The greeting names fold."
            }}}]}
        ]),
    );
    script(
        &run.root,
        "review-lead",
        &json!([{"steps": [{"call": {"tool": "start_worker", "arguments": {
            "role": "reviewer", "name": "inspector", "proposals": [&proposal]
        }}}]}]),
    );
    run.main
        .ok(
            "start_worker",
            json!({"role": "review_lead", "name": "review-lead"}),
        )
        .await;

    let done = eventually(WAIT, async || {
        let errors = run.errors();
        assert!(errors.is_empty(), "{errors}");
        let task = get(&run.api, &format!("/tasks/{}", run.task)).await;
        if task["status"] == "done" {
            Ok(task)
        } else {
            Err(task)
        }
    })
    .await;
    assert_eq!(done["proposal"]["id"], proposal.as_str());
    // The project folder takes the integrated revision right after the integration commits.
    eventually(WAIT, async || {
        let main = fs::read_to_string(run.root.join("greeting.txt")).unwrap_or_default();
        if main == "Hello, fold!\n" {
            Ok(())
        } else {
            Err(main)
        }
    })
    .await;
    assert_eq!(
        fs::read_to_string(run.home.join("worker-v2")).unwrap(),
        proposal
    );
    // A new process resumed the same omp session to revise the proposal.
    let prompts: Vec<Value> = fs::read_to_string(run.home.join("prompts"))
        .unwrap()
        .lines()
        .map(|line| serde_json::from_str(line).unwrap())
        .collect();
    let revision = prompts
        .iter()
        .find(|turn| {
            turn["message"]
                .as_str()
                .is_some_and(|text| text.contains("changes requested"))
        })
        .unwrap_or_else(|| panic!("{prompts:?}"));
    assert_eq!(revision["session"], session.as_str());
    assert_ne!(revision["process"], prompts[0]["process"], "{prompts:?}");
    assert_eq!(revision["resumed"], true, "{prompts:?}");
    assert!(
        prompts
            .iter()
            .all(|turn| turn["session"] == session.as_str())
    );
    let view = get(&run.api, "/workers").await;
    assert_eq!(worker(&view, "builder")["session_id"], session.as_str());
}
