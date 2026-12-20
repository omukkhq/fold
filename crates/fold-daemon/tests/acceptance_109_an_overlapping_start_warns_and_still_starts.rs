#![cfg(test)]

use axum::http::{Method, StatusCode};
use fold_core::WorkerState;
use fold_core::roles::Role;
use serde_json::{Value, json};

use crate::common::acceptance::Harness;
use crate::common::roles::give_role;
use crate::worker_resume::{MAIN, TASK_WORKER, until_state};
use crate::workers_support::FakeClaude;

/// The web area with its lead, and four planned tasks with their expected paths: T-1 the board folder, T-2 one file inside it, T-3 the docs and T-4 none.
async fn planned_area(fake: &FakeClaude) -> Harness {
    let mut harness = Harness::start_with_launcher(fake.launcher.clone()).await;
    harness.make_main(MAIN).await;
    give_role(&harness.handle.store, "review", Role::Reviewer, None).await;
    harness
        .call(MAIN, "create_label", json!({"name": "ui", "color": "sage"}))
        .await;
    harness
        .call(MAIN, "define_area", json!({"name": "web", "label": "ui"}))
        .await;
    let plan = harness
        .call(
            MAIN,
            "create_task_plan",
            json!({"tasks": [
                {"key": "board", "title": "Draw the board", "description": "Acceptance: the board shows", "labels": ["ui"], "expected_paths": ["web/board/"]},
                {"key": "card", "title": "Draw a card", "description": "Acceptance: a card shows", "labels": ["ui"], "expected_paths": ["web/board/card.ts"]},
                {"key": "docs", "title": "Write the guide", "description": "Acceptance: the guide reads", "labels": ["ui"], "expected_paths": ["docs"]},
                {"key": "misc", "title": "Tidy", "description": "Acceptance: tidy", "labels": ["ui"]},
            ]}),
        )
        .await;
    assert_eq!(plan["tasks"].as_array().unwrap().len(), 4, "{plan}");
    let card = harness.call(MAIN, "get_task", json!({"id": "T-2"})).await;
    assert_eq!(card["expected_paths"], json!(["web/board/card.ts"]));
    let misc = harness.call(MAIN, "get_task", json!({"id": "T-4"})).await;
    assert!(misc.get("expected_paths").is_none(), "{misc}");
    harness
        .call(
            MAIN,
            "start_worker",
            json!({"role": "area_lead", "area": "web"}),
        )
        .await;
    harness.connect("web-lead").await;
    harness
}

async fn start(harness: &Harness, tasks: &[&str]) -> Value {
    let started = harness
        .call(
            "web-lead",
            "start_worker",
            json!({"role": "task_worker", "tasks": tasks}),
        )
        .await;
    assert!(
        started.get("worker").is_some() || started["queued"] == true,
        "{started}"
    );
    started
}

/// A lead starts a task worker on work whose expected paths live work already expects or changes. The start goes on: fold names the overlapping task, its proposal and workspace, the shared paths and how earlier proposals on those paths fared, as a warning only. Work on other paths starts without one, and the conflict report shows the live pair to the lead and to a human.
#[tokio::test]
async fn acceptance_109_an_overlapping_start_warns_and_still_starts() {
    let fake = FakeClaude::new("result");
    let mut harness = planned_area(&fake).await;

    let first = start(&harness, &["T-1"]).await;
    assert!(first.get("overlap").is_none(), "{first}");
    until_state(&harness, TASK_WORKER, WorkerState::Idle).await;
    harness.connect(TASK_WORKER).await;
    let work = harness.start_work(TASK_WORKER, "T-1").await;
    work.write(&[("web/board/card.ts", "export const card = 1;\n")]);
    let proposal = harness.propose(TASK_WORKER, &work, "Draw the board").await;

    let second = start(&harness, &["T-2"]).await;
    let overlap = &second["overlap"];
    assert_eq!(overlap.as_array().unwrap().len(), 1, "{second}");
    let warning = &overlap[0];
    assert_eq!(warning["task"], "T-2");
    let with = &warning["with"][0];
    assert_eq!(with["task"], "T-1");
    assert_eq!(with["proposal"], proposal.as_str());
    assert_eq!(with["workspace"], work.workspace.as_str());
    assert_eq!(with["behind"], 0, "the workspace is on main's head");
    let touches: Vec<(&str, &str)> = with["paths"]
        .as_array()
        .unwrap()
        .iter()
        .map(|path| {
            (
                path["theirs"].as_str().unwrap(),
                path["touch"].as_str().unwrap(),
            )
        })
        .collect();
    assert_eq!(
        touches,
        [("web/board", "expected"), ("web/board/card.ts", "recorded")]
    );
    assert_eq!(
        warning["history"],
        json!({"touched": 1, "conflicted": 0, "wait_ms": null}),
        "P-1 changed the file and nothing has integrated yet"
    );
    assert!(
        second["overlap_hint"]
            .as_str()
            .unwrap()
            .starts_with("a warning, not a refusal")
    );

    let docs = start(&harness, &["T-3"]).await;
    assert!(docs.get("overlap").is_none(), "{docs}");
    let misc = start(&harness, &["T-4"]).await;
    assert!(misc.get("overlap").is_none(), "{misc}");

    let report = harness
        .call("web-lead", "get_conflict_report", json!({}))
        .await;
    assert_eq!(report["conflicts"], 0, "{report}");
    assert_eq!(report["touched"], 1);
    let pairs: Vec<(Value, Value)> = report["live"]
        .as_array()
        .unwrap()
        .iter()
        .map(|pair| {
            (
                pair["tasks"][0]["task"].clone(),
                pair["tasks"][1]["task"].clone(),
            )
        })
        .collect();
    assert_eq!(pairs, [(json!("T-1"), json!("T-2"))], "{report}");

    let (status, shown) = harness
        .socket(Method::GET, "/api/v1/projects/demo/conflicts", None)
        .await;
    assert_eq!(status, StatusCode::OK, "{shown}");
    assert_eq!(shown["live"][0]["first"]["task"], "T-1");
    assert_eq!(shown["live"][0]["second"]["task"], "T-2");
    assert_eq!(shown["live"][0]["first"]["proposal"], proposal.as_str());
}
