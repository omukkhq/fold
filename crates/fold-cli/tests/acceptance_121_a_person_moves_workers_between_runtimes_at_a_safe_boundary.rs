#![cfg(test)]

// A person moves running workers to their role's new runtime in Settings → Agents, and fold moves each at a safe boundary. A busy Claude Code task worker (`fld dev stub`) keeps its turn: the move waits, and once the turn ends the worker goes on in a new omp session with its claim and workspace, and the scripted omp of `mixed_review` sends v2 of its proposal, which fold integrates. An idle omp area lead is asked for its hand-off note first, and its new Claude Code session starts with that note; a supervised Claude Code main moves to omp the same way. A task worker whose start on omp fails keeps its assignment, never goes back by itself and waits in Needs you.

use std::fs;

use fold_store::testing::eventually;
use hyper::Method;
use serde_json::{Value, json};

use crate::mixed_review::{Building, CHECKS, MODEL, get, leading, project, script, worker};

/// A turn runs fold's commands, checks and a review on a loaded test host, so it gets longer than one fold step.
const WAIT: std::time::Duration = std::time::Duration::from_secs(90);

/// Every role runs on Claude Code (`fld dev stub`); omp holds the login `checker` of OpenAI Codex for a move.
const CLAUDE_TEAM: &str = r#"
account = "writer"
[accounts]
openai-codex = "checker"
[roles.area_lead]
model = "fold-dev-stub"
[roles.review_lead]
model = "fold-dev-stub"
[roles.reviewer]
model = "fold-dev-stub"
[roles.task_worker]
model = "fold-dev-stub"
"#;

async fn request(run: &Building, method: Method, path: &str, body: &Value) -> Value {
    let response = run
        .api
        .request(method, &format!("/api/v1/projects/app{path}"), Some(body))
        .await
        .unwrap();
    assert!(response.is_success(), "{path}: {response:?}");
    response.body
}

/// Saves the role's new runtime and model, which moves no running assignment.
async fn set_role(run: &Building, role: &str, to: (&str, &str, &str), from: (&str, &str)) {
    let (runtime, model, account) = to;
    let (expected_runtime, expected_model) = from;
    request(
        run,
        Method::PUT,
        "/agent-settings",
        &json!({"roles": [{
            "role": role, "runtime": runtime, "model": model,
            "expected_runtime": expected_runtime, "expected_model": expected_model,
            "expected_account": account,
        }], "confirm_provider_change": true}),
    )
    .await;
}

/// A person continues the assignment of `name` with its role's saved settings.
async fn continue_with_role(run: &Building, name: &str, session: &str, to: (&str, &str, &str)) {
    let (runtime, model, account) = to;
    request(
        run,
        Method::POST,
        &format!("/workers/{name}/apply-settings"),
        &json!({
            "expected_session": session, "expected_runtime": runtime,
            "expected_model": model, "expected_account": account,
        }),
    )
    .await;
}

async fn worker_where(run: &Building, name: &str, holds: impl Fn(&Value) -> bool) -> Value {
    eventually(WAIT, async || {
        let errors = run.errors();
        assert!(errors.is_empty(), "{errors}");
        let view = get(&run.api, "/workers").await;
        let row = view["workers"]
            .as_array()
            .unwrap()
            .iter()
            .find(|row| row["name"] == name)
            .cloned();
        match row {
            Some(row) if holds(&row) => Ok(row),
            _ => Err(view),
        }
    })
    .await
}

/// The Claude Code task worker `builder` on the run's task, started by the area lead `build-lead`: it makes its workspace and greeting, then `then` steps.
async fn claude_builder(run: &Building, then: &[Value]) {
    let mut steps = vec![
        json!({"call": {"tool": "create_workspace", "arguments": {"task": &run.task}, "save": {"ws": "/workspace", "dir": "/path"}}}),
        json!({"write": {"path": "${dir}/greeting.txt", "text": "Hello, world!\n"}}),
        json!({"call": {"tool": "record_changes", "arguments": {"ws": "${ws}", "message": "Greet world"}}}),
    ];
    steps.extend_from_slice(then);
    script(&run.root, "builder", &json!([{"steps": steps}]));
    script(
        &run.root,
        "build-lead",
        &json!([{"steps": [{"call": {"tool": "start_worker", "arguments": {
            "role": "task_worker", "name": "builder", "tasks": [&run.task]
        }}}]}]),
    );
    run.main
        .ok(
            "start_worker",
            json!({"role": "area_lead", "area": "web", "name": "build-lead"}),
        )
        .await;
}

/// The live workspace of the run's task, as its id and its folder.
async fn task_workspace(run: &Building) -> (String, std::path::PathBuf) {
    let task = get(&run.api, &format!("/tasks/{}", run.task)).await;
    let id = task["workspace"].as_str().unwrap().to_owned();
    let workspace = get(&run.api, &format!("/workspaces/{id}")).await;
    let dir = run.root.join(workspace["path"].as_str().unwrap());
    (id, dir)
}

fn claim_holder(task: &Value) -> Value {
    task["claims"][0]["holder"].clone()
}

#[tokio::test]
async fn acceptance_121_a_busy_task_worker_moves_to_omp_after_its_turn_and_sends_v2_there() {
    let run = project("build", &[], CLAUDE_TEAM, CHECKS).await;
    // The turn stays open after the proposal until the task has a second label, which the main agent gives it.
    claude_builder(
        &run,
        &[
            json!({"call": {"tool": "create_proposal", "arguments": {"task": &run.task, "title": "Add greeting", "intent": {
                "summary": "Greet world.",
                "parts": [{"name": "Greeting", "does": "Say hello to world.", "files": ["greeting.txt"]}]
            }, "evidence": "Greeting file added."}}}),
            json!({"call": {"tool": "get_task", "arguments": {"id": &run.task}, "until": "/labels/1"}}),
        ],
    )
    .await;
    let proposal = eventually(WAIT, async || {
        let task = get(&run.api, &format!("/tasks/{}", run.task)).await;
        task["proposal"]["id"]
            .as_str()
            .map(str::to_owned)
            .ok_or(task)
    })
    .await;
    let busy = worker_where(&run, "builder", |row| row["state"] == "working").await;
    assert_eq!(busy["route"]["runtime"], "claude");
    let session = busy["session_id"].as_str().unwrap().to_owned();
    let (workspace, dir) = task_workspace(&run).await;
    // The scripted omp revises the greeting in the workspace the Claude Code turn made.
    fs::write(
        run.home.join("worker-ws"),
        json!({"ws": &workspace, "dir": dir, "task": &run.task}).to_string(),
    )
    .unwrap();

    set_role(
        &run,
        "task_worker",
        ("omp", MODEL, "checker"),
        ("claude", "fold-dev-stub"),
    )
    .await;
    continue_with_role(&run, "builder", &session, ("omp", MODEL, "checker")).await;
    // The move waits for the end of the turn: the worker keeps working on Claude Code in its session.
    let view = get(&run.api, "/workers").await;
    let waiting = worker(&view, "builder");
    assert_eq!(waiting["state"], "working", "{waiting}");
    assert_eq!(waiting["planned_runtime"], "claude");
    assert_eq!(waiting["session_id"], session.as_str());
    assert_eq!(
        waiting["pending_move"],
        json!({"runtime": "omp", "model": MODEL})
    );

    // The label ends the turn. The move follows at that boundary: the new runtime's process starts in a new session, unless fold stops the worker there because its work waits for review, and then its next start is on omp.
    run.main
        .ok("create_label", json!({"name": "go", "color": "sage"}))
        .await;
    run.main
        .ok(
            "update_task",
            json!({"id": &run.task, "labels": ["web", "go"]}),
        )
        .await;
    worker_where(&run, "builder", |row| {
        let stopped = row["state"] == "stopped";
        (row["planned_runtime"] == "omp" && (stopped || row["session_id"] != session.as_str()))
            || (stopped && row["pending_move"]["runtime"] == "omp")
    })
    .await;
    let task = get(&run.api, &format!("/tasks/{}", run.task)).await;
    assert_eq!(claim_holder(&task), "builder", "{task}");
    assert_eq!(task["workspace"], workspace.as_str());

    // A Claude Code reviewer requests changes, and the worker sends v2 from omp.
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
    eventually(WAIT, async || {
        let errors = run.errors();
        assert!(errors.is_empty(), "{errors}");
        let task = get(&run.api, &format!("/tasks/{}", run.task)).await;
        if task["status"] == "done" {
            Ok(())
        } else {
            Err(task)
        }
    })
    .await;
    assert_eq!(
        fs::read_to_string(run.home.join("worker-v2")).unwrap(),
        proposal
    );
    let view = get(&run.api, "/workers").await;
    let builder = worker(&view, "builder");
    assert_eq!(builder["route"]["runtime"], "omp");
    assert_eq!(builder["planned_runtime"], "omp");
    assert!(builder["pending_move"].is_null(), "{builder}");
    let left = builder["previous_sessions"]
        .as_array()
        .unwrap()
        .last()
        .unwrap();
    assert_eq!(left["session_id"], session.as_str());
    assert_eq!(left["runtime"], "claude");
    assert_eq!(left["reason"], "runtime_changed");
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
    assert_eq!(revision["session"], builder["session_id"], "{prompts:?}");
    assert_eq!(revision["resumed"], false, "{prompts:?}");
}

#[tokio::test]
async fn acceptance_121_an_omp_lead_moves_to_claude_code_with_its_hand_off_note() {
    let run = leading("lead-handoff", &[]).await;
    let lead = worker_where(&run, "web-lead", |row| {
        row["state"] == "idle" && row["route"]["running"] == true
    })
    .await;
    assert_eq!(lead["route"]["runtime"], "omp");
    let session = lead["session_id"].as_str().unwrap().to_owned();
    // The Claude Code lead tells the main agent once its first turn holds the note.
    script(
        &run.root,
        "web-lead",
        &json!([{"when": "Lead note: the greeting task waits for its worker.", "steps": [
            {"call": {"tool": "send_message", "arguments": {"to": ["main"], "body": "The note reached Claude Code."}}}
        ]}]),
    );
    set_role(
        &run,
        "area_lead",
        ("claude", "fold-dev-stub", "writer"),
        ("omp", MODEL),
    )
    .await;
    continue_with_role(
        &run,
        "web-lead",
        &session,
        ("claude", "fold-dev-stub", "writer"),
    )
    .await;

    let moved = worker_where(&run, "web-lead", |row| {
        row["route"]["runtime"] == "claude" && row["route"]["running"] == true
    })
    .await;
    assert_eq!(moved["planned_runtime"], "claude");
    assert_ne!(moved["session_id"], session.as_str());
    let left = moved["previous_sessions"]
        .as_array()
        .unwrap()
        .last()
        .unwrap()
        .clone();
    assert_eq!(left["session_id"], session.as_str());
    assert_eq!(left["runtime"], "omp");
    assert_eq!(left["reason"], "runtime_changed");
    // omp was asked for the note in the old session.
    let prompts: Vec<Value> = fs::read_to_string(run.home.join("prompts"))
        .unwrap()
        .lines()
        .map(|line| serde_json::from_str(line).unwrap())
        .collect();
    let asked = prompts
        .iter()
        .find(|turn| {
            turn["message"]
                .as_str()
                .is_some_and(|text| text.contains("moved you to another runtime"))
        })
        .unwrap_or_else(|| panic!("{prompts:?}"));
    assert_eq!(asked["session"], session.as_str());
    eventually(WAIT, async || {
        let inbox = run.main.ok("get_inbox", json!({})).await;
        let told = inbox["messages"].as_array().is_some_and(|messages| {
            messages
                .iter()
                .any(|message| message["body"] == "The note reached Claude Code.")
        });
        if told { Ok(()) } else { Err(inbox) }
    })
    .await;
}

#[tokio::test]
async fn acceptance_121_a_failed_start_on_the_new_runtime_keeps_the_assignment_and_waits_for_a_person()
 {
    let run = project("build", &[], CLAUDE_TEAM, CHECKS).await;
    claude_builder(&run, &[]).await;
    let idle = worker_where(&run, "builder", |row| {
        row["state"] == "idle" && row["turns"] == 1 && row["route"]["running"] == true
    })
    .await;
    let session = idle["session_id"].as_str().unwrap().to_owned();
    let (workspace, _) = task_workspace(&run).await;
    // The host's omp is older than fold supports, which its adapter finds as it starts.
    fs::write(run.home.join("omp-version"), "omp/19.8.1").unwrap();
    set_role(
        &run,
        "task_worker",
        ("omp", MODEL, "checker"),
        ("claude", "fold-dev-stub"),
    )
    .await;
    continue_with_role(&run, "builder", &session, ("omp", MODEL, "checker")).await;

    let failed = worker_where(&run, "builder", |row| row["state"] == "failed").await;
    assert_eq!(failed["failed_reason"], fold_core::roles::OMP_UNSUPPORTED);
    assert_eq!(failed["planned_runtime"], "omp", "no fall back by itself");
    let needs = eventually(WAIT, async || {
        let list = get(&run.api, "/needs-you").await;
        let item = list["items"]
            .as_array()
            .unwrap()
            .iter()
            .find(|item| item["kind"] == "runtime_move_failed")
            .cloned();
        item.ok_or(list)
    })
    .await;
    assert_eq!(needs["agent"], "builder");
    assert_eq!(needs["runtime"], "omp");
    assert_eq!(needs["from_runtime"], "claude");
    assert_eq!(needs["from_model"], "fold-dev-stub");
    assert_eq!(needs["actions"], json!([{"action": "switch_back"}]));
    assert_eq!(needs["screen"], "worker");
    assert!(
        needs["reason"]
            .as_str()
            .unwrap()
            .contains("back to Claude Code"),
        "{needs}"
    );
    let task = get(&run.api, &format!("/tasks/{}", run.task)).await;
    assert_eq!(claim_holder(&task), "builder", "{task}");
    assert_eq!(task["workspace"], workspace.as_str());

    // The item's switch back sets the role back and continues the worker with it: the failed worker takes Claude Code for its next start, the item ends, and a restart runs it there.
    set_role(
        &run,
        "task_worker",
        ("claude", "fold-dev-stub", "writer"),
        ("omp", MODEL),
    )
    .await;
    let failed_session = failed["session_id"].as_str().unwrap().to_owned();
    continue_with_role(
        &run,
        "builder",
        &failed_session,
        ("claude", "fold-dev-stub", "writer"),
    )
    .await;
    let pinned = worker_where(&run, "builder", |row| row["planned_runtime"] == "claude").await;
    assert_eq!(pinned["state"], "failed", "nothing starts");
    let list = get(&run.api, "/needs-you").await;
    assert!(
        list["items"]
            .as_array()
            .unwrap()
            .iter()
            .all(|item| item["kind"] != "runtime_move_failed"),
        "{list}"
    );
    let task = get(&run.api, &format!("/tasks/{}", run.task)).await;
    assert_eq!(claim_holder(&task), "builder", "{task}");
    request(&run, Method::POST, "/workers/builder/restart", &json!({})).await;
    let back = worker_where(&run, "builder", |row| {
        row["state"] == "idle"
            && row["route"]["runtime"] == "claude"
            && row["route"]["running"] == true
    })
    .await;
    assert_ne!(back["session_id"], failed["session_id"]);
    let task = get(&run.api, &format!("/tasks/{}", run.task)).await;
    assert_eq!(claim_holder(&task), "builder", "{task}");
    assert_eq!(task["workspace"], workspace.as_str());
}

/// The supervised main runs on Claude Code (`fld dev stub`) while the user's own main session is closed.
const CLAUDE_MAIN: &str = r#"
account = "writer"
[main]
supervised = true
[accounts]
openai-codex = "checker"
[roles.main]
model = "fold-dev-stub"
[roles.area_lead]
model = "fold-dev-stub"
[roles.review_lead]
model = "fold-dev-stub"
[roles.reviewer]
model = "fold-dev-stub"
[roles.task_worker]
model = "fold-dev-stub"
"#;

#[tokio::test]
async fn acceptance_121_a_supervised_claude_code_main_moves_to_omp_with_its_hand_off_note() {
    let mut run = project("main-handoff", &[], CLAUDE_MAIN, CHECKS).await;
    script(
        &run.root,
        "main",
        &json!([{"when": "moved you to another runtime", "steps": [
            {"call": {"tool": "write_handoff", "arguments": {"text": "Main note: the greeting plan waits for a lead."}}}
        ]}]),
    );
    run.main.close().await;
    let main = worker_where(&run, "main", |row| {
        row["state"] == "idle" && row["route"]["running"] == true
    })
    .await;
    assert_eq!(main["route"]["runtime"], "claude");
    let session = main["session_id"].as_str().unwrap().to_owned();
    set_role(
        &run,
        "main",
        ("omp", MODEL, "checker"),
        ("claude", "fold-dev-stub"),
    )
    .await;
    continue_with_role(&run, "main", &session, ("omp", MODEL, "checker")).await;

    let moved = worker_where(&run, "main", |row| {
        row["route"]["runtime"] == "omp" && row["route"]["running"] == true
    })
    .await;
    assert_eq!(moved["planned_runtime"], "omp");
    let left = moved["previous_sessions"]
        .as_array()
        .unwrap()
        .last()
        .unwrap()
        .clone();
    assert_eq!(left["session_id"], session.as_str());
    assert_eq!(left["runtime"], "claude");
    assert_eq!(left["reason"], "runtime_changed");
    // omp's first turn of the new session starts from the note the Claude Code session wrote.
    let first = eventually(WAIT, async || {
        let errors = run.errors();
        assert!(errors.is_empty(), "{errors}");
        let prompts: Vec<Value> = fs::read_to_string(run.home.join("prompts"))
            .unwrap_or_default()
            .lines()
            .map(|line| serde_json::from_str(line).unwrap())
            .collect();
        prompts.first().cloned().ok_or(prompts)
    })
    .await;
    assert_eq!(first["session"], moved["session_id"]);
    assert_eq!(first["resumed"], false);
    assert!(
        first["message"]
            .as_str()
            .unwrap()
            .contains("Main note: the greeting plan waits for a lead."),
        "{first}"
    );
}
