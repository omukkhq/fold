#![cfg(test)]

use axum::http::{Method, StatusCode};
use serde_json::{Value, json};

use crate::common::acceptance::{HUMAN, Harness};

const MAIN: &str = "frontend";

async fn main_harness() -> Harness {
    let harness = Harness::start_without_leads().await;
    harness.make_main(MAIN).await;
    harness
}

async fn expected(harness: &Harness, task: &str) -> Value {
    let read = harness.call(MAIN, "get_task", json!({"id": task})).await;
    read.get("expected_paths").cloned().unwrap_or(Value::Null)
}

#[tokio::test]
async fn a_planner_sets_replaces_and_removes_a_tasks_expected_paths() {
    let harness = main_harness().await;
    let created = harness
        .call(
            MAIN,
            "create_task",
            json!({"title": "Board", "expected_paths": ["web/board/", "web/board", "crates/fold-core"]}),
        )
        .await;
    let task = created["id"].as_str().unwrap().to_owned();
    assert_eq!(
        expected(&harness, &task).await,
        json!(["web/board", "crates/fold-core"]),
        "a trailing / is dropped and a repeat is kept once"
    );
    harness
        .call(
            MAIN,
            "update_task",
            json!({"id": task, "expected_paths": ["docs"]}),
        )
        .await;
    assert_eq!(expected(&harness, &task).await, json!(["docs"]));
    harness
        .call(MAIN, "update_task", json!({"id": task, "title": "Board 2"}))
        .await;
    assert_eq!(
        expected(&harness, &task).await,
        json!(["docs"]),
        "an update without the field keeps them"
    );
    harness
        .call(
            MAIN,
            "update_task",
            json!({"id": task, "expected_paths": []}),
        )
        .await;
    assert_eq!(expected(&harness, &task).await, Value::Null);
    let updated: Vec<_> = harness
        .events()
        .await
        .into_iter()
        .filter(|event| event.kind == "task.updated")
        .filter(|event| {
            event.data["fields"]
                .as_array()
                .is_some_and(|fields| fields.contains(&json!("expected_paths")))
        })
        .collect();
    assert_eq!(
        updated.len(),
        2,
        "a change names the field, the same list none"
    );
}

#[tokio::test]
async fn a_path_outside_the_project_or_too_many_paths_create_nothing() {
    let harness = main_harness().await;
    for bad in ["/etc/passwd", "../x", "web/../../x", "a\\b", ""] {
        let error = harness
            .refused(
                MAIN,
                "create_task",
                json!({"title": "Bad", "expected_paths": [bad]}),
            )
            .await;
        assert_eq!(error["code"], "invalid_path", "{bad:?}: {error}");
        assert_eq!(error["details"]["reason"], "expected_path");
    }
    let many: Vec<String> = (0..21).map(|n| format!("p{n}")).collect();
    let error = harness
        .refused(
            MAIN,
            "create_task_plan",
            json!({"tasks": [{"key": "a", "title": "A", "description": "d", "expected_paths": many}]}),
        )
        .await;
    assert_eq!(error["code"], "invalid_request", "{error}");
    assert_eq!(error["details"]["field"], "expected_paths");
    let graph = harness.call(MAIN, "get_task_graph", json!({})).await;
    assert_eq!(graph["tasks"], json!([]), "{graph}");
}

#[tokio::test]
async fn a_draft_takes_no_expected_paths() {
    let harness = main_harness().await;
    let error = harness
        .refused(
            MAIN,
            "create_task_plan",
            json!({"draft": "big", "tasks": [{"key": "a", "title": "A", "description": "d", "expected_paths": ["web"]}]}),
        )
        .await;
    assert_eq!(error["code"], "invalid_request", "{error}");
    assert_eq!(error["details"]["reason"], "expected_paths_in_draft");
    assert_eq!(error["details"]["key"], "a");
}

#[tokio::test]
async fn a_human_reads_and_changes_expected_paths_and_reads_the_conflict_report() {
    let harness = main_harness().await;
    let task = harness.create_task(MAIN, "Board").await;
    let path = format!("/api/v1/projects/demo/tasks/{task}");
    let (status, body) = harness
        .http(
            Method::PATCH,
            &path,
            Some(&json!({"expected_paths": ["web/board"]})),
            HUMAN,
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    let (status, read) = harness.http(Method::GET, &path, None, HUMAN).await;
    assert_eq!(status, StatusCode::OK, "{read}");
    assert_eq!(read["expected_paths"], json!(["web/board"]));
    let (status, refused) = harness
        .http(
            Method::PATCH,
            &path,
            Some(&json!({"expected_paths": ["/root"]})),
            HUMAN,
        )
        .await;
    assert_eq!(status, StatusCode::BAD_REQUEST, "{refused}");
    assert_eq!(refused["error"]["code"], "invalid_path");

    let (status, report) = harness
        .http(Method::GET, "/api/v1/projects/demo/conflicts", None, HUMAN)
        .await;
    assert_eq!(status, StatusCode::OK, "{report}");
    assert_eq!(
        report,
        json!({
            "conflicts": 0,
            "proposals": 0,
            "touched": 0,
            "paths": [],
            "conflict_only_versions": 0,
            "wait_ms": null,
            "live": [],
            "more_live": 0,
        })
    );
    let tool = harness.call(MAIN, "get_conflict_report", json!({})).await;
    assert_eq!(tool["live"], json!([]), "{tool}");
    assert_eq!(tool["wait_ms"], Value::Null);
}

#[tokio::test]
async fn a_repeated_ask_in_its_thread_is_one_item_for_its_person() {
    let harness = main_harness().await;
    let first = harness
        .send_with(
            "backend",
            json!({"to": [format!("human:{HUMAN}")], "body": "Which colour for the chart?", "asks_human": true}),
        )
        .await;
    harness
        .send_with(
            "backend",
            json!({"to": [format!("human:{HUMAN}")], "body": "Still waiting: which colour?", "asks_human": true, "reply_to": first}),
        )
        .await;
    harness
        .send_with(
            "review",
            json!({"to": ["humans"], "body": "Is the font licence fine?", "asks_human": true}),
        )
        .await;
    let listed = harness.call(MAIN, "get_needs_you", json!({})).await;
    let items = listed["items"].as_array().unwrap();
    assert_eq!(items.len(), 2, "{listed}");
    let colour = items
        .iter()
        .find(|item| item["id"] == first.as_str())
        .unwrap();
    assert_eq!(colour["later_asks"], 1, "{colour}");
    assert_eq!(colour["for"], json!([HUMAN]));
    assert_eq!(
        listed["people"],
        json!([
            {"human": HUMAN, "items": 1, "new": 1, "oldest": "0s"},
            {"human": "anyone", "items": 1, "new": 1, "oldest": "0s"},
        ]),
        "{listed}"
    );
    let (status, web) = harness
        .http(Method::GET, "/api/v1/projects/demo/needs-you", None, HUMAN)
        .await;
    assert_eq!(status, StatusCode::OK, "{web}");
    assert_eq!(web["items"].as_array().unwrap().len(), 2);
    assert_eq!(web["people"][0]["human"], HUMAN);
    assert_eq!(web["people"][1]["human"], Value::Null);
}
