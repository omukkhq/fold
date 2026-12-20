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
        assert!(
            error["hint"].as_str().unwrap().starts_with(
                "call create_task again with each expected path relative to the project root"
            ),
            "{error}"
        );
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
    assert!(
        error["hint"]
            .as_str()
            .unwrap()
            .starts_with("call create_task_plan again with at most 20 expected paths"),
        "{error}"
    );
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
    assert!(
        refused["error"]["details"]["hint"]
            .as_str()
            .unwrap()
            .starts_with("send the request again with each expected path"),
        "a human gets the step it can take too: {refused}"
    );

    let (status, created) = harness
        .http(
            Method::POST,
            "/api/v1/projects/demo/tasks",
            Some(&json!({"title": "Chart", "expected_paths": ["web/chart/", "docs"]})),
            HUMAN,
        )
        .await;
    assert_eq!(status, StatusCode::CREATED, "{created}");
    assert_eq!(created["expected_paths"], json!(["web/chart", "docs"]));
    let (status, refused) = harness
        .http(
            Method::POST,
            "/api/v1/projects/demo/tasks",
            Some(&json!({"title": "Bad", "expected_paths": ["../up"]})),
            HUMAN,
        )
        .await;
    assert_eq!(status, StatusCode::BAD_REQUEST, "{refused}");
    assert_eq!(refused["error"]["details"]["reason"], "expected_path");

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
    let second = harness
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
    assert_eq!(colour["later_asks"], json!([second]), "{colour}");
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
    let item = web["items"]
        .as_array()
        .unwrap()
        .iter()
        .find(|item| item["message"] == first.as_str())
        .unwrap();
    assert_eq!(item["later_asks"], json!([second]), "{item}");
    assert_eq!(web["people"][0]["human"], HUMAN);
    assert_eq!(web["people"][1]["human"], Value::Null);
}

async fn needs_you_asks(harness: &Harness) -> Vec<(String, usize)> {
    let listed = harness.call(MAIN, "get_needs_you", json!({})).await;
    listed["items"]
        .as_array()
        .unwrap()
        .iter()
        .filter(|item| item["kind"] == "question")
        .map(|item| {
            (
                item["id"].as_str().unwrap().to_owned(),
                item["later_asks"].as_array().map_or(0, Vec::len),
            )
        })
        .collect()
}

#[tokio::test]
async fn an_ask_that_waits_for_its_own_answer_is_never_folded_into_an_earlier_one() {
    let harness = main_harness().await;
    let to = json!([format!("human:{HUMAN}")]);
    let first = harness
        .send_with(
            "backend",
            json!({"to": to, "body": "Which colour for the chart?", "asks_human": true}),
        )
        .await;
    let set = harness
        .send_with(
            "backend",
            json!({"to": to, "body": "Two more.", "reply_to": first, "questions": [
                {"text": "Which font?", "choices": ["Inter", "Plex"]},
                {"text": "Which size?"},
            ]}),
        )
        .await;
    let choice = harness
        .send_with(
            "backend",
            json!({"to": to, "body": "Dark mode too?", "reply_to": first, "choices": ["Yes", "No"]}),
        )
        .await;
    assert_eq!(
        needs_you_asks(&harness).await,
        [(first.clone(), 0), (set.clone(), 0), (choice.clone(), 0)],
        "a set and an ask with choices each wait for their own answer"
    );
    let (status, reply) = harness
        .http(
            Method::POST,
            "/api/v1/projects/demo/feedback",
            Some(&json!({"body": "Blue.", "reply_to": first})),
            HUMAN,
        )
        .await;
    assert_eq!(status, StatusCode::CREATED, "{reply}");
    assert_eq!(
        needs_you_asks(&harness).await,
        [(set, 0)],
        "a plain reply ends the plain ask and the ask with choices, not the set"
    );
}

#[tokio::test]
async fn a_plain_reply_ends_every_folded_ask_and_an_answer_to_the_first_leaves_the_next() {
    let harness = main_harness().await;
    let to = json!([format!("human:{HUMAN}")]);
    let ask = |body: &'static str, reply_to: Option<&str>| {
        let mut arguments = json!({"to": to, "body": body, "asks_human": true});
        if let Some(parent) = reply_to {
            arguments["reply_to"] = json!(parent);
        }
        arguments
    };
    let first = harness
        .send_with("backend", ask("Which colour?", None))
        .await;
    let second = harness
        .send_with("backend", ask("Still waiting: which colour?", Some(&first)))
        .await;
    assert_eq!(needs_you_asks(&harness).await, [(first.clone(), 1)]);
    let (status, answered) = harness
        .http(
            Method::POST,
            &format!("/api/v1/projects/demo/asks/{first}/answer"),
            Some(&json!({"answers": ["Blue"]})),
            HUMAN,
        )
        .await;
    assert_eq!(status, StatusCode::CREATED, "{answered}");
    assert_eq!(
        needs_you_asks(&harness).await,
        [(second.clone(), 0)],
        "an answer to the first ask ends only it, and the next shows as its own item"
    );
    harness
        .send_with("backend", ask("And the border?", Some(&first)))
        .await;
    assert_eq!(needs_you_asks(&harness).await, [(second.clone(), 1)]);
    let (status, reply) = harness
        .http(
            Method::POST,
            "/api/v1/projects/demo/feedback",
            Some(&json!({"body": "Blue, no border.", "reply_to": second})),
            HUMAN,
        )
        .await;
    assert_eq!(status, StatusCode::CREATED, "{reply}");
    assert_eq!(needs_you_asks(&harness).await, []);
}
