#![cfg(test)]

use axum::http::{Method, StatusCode};
use fold_daemon::services::tasks::TaskError;
use serde_json::{Value, json};

use crate::common::acceptance::{HUMAN, Harness};
use crate::common::invariants::assert_consistent;
use crate::supervised_main::{connect_main, main_worker, supervised};
use crate::workers_support::FakeClaude;

const MAIN: &str = "main";
const PLANS: &str = "/api/v1/projects/demo/main/plans";

fn candidate(name: &str, previous: u32) -> Value {
    json!({
        "name": name, "expected_version": previous, "request_key": format!("{name}-{previous}"),
        "summary": "Add a search box to the board."
    })
}

async fn read(h: &Harness, path: &str) -> Value {
    let (status, body) = h
        .http(Method::GET, &format!("{PLANS}{path}"), None, HUMAN)
        .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    body
}

async fn approve(h: &Harness, path: &str, human: &str) -> Value {
    let (status, body) = h
        .http(
            Method::POST,
            &format!("{PLANS}{path}/decision"),
            Some(&json!({"action": "approve_and_publish", "expected_human": human})),
            human,
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    body
}

async fn graph(h: &Harness) -> Value {
    h.call("frontend", "get_task_graph", json!({"include_done": true}))
        .await["tasks"]
        .take()
}

/// The same supervised process cannot publish by switching entry points, quoting a user,
/// or approving its own candidate. Only the exact replacement reaches the board.
#[tokio::test]
async fn acceptance_97_two_browsers_publish_one_frozen_graph_and_recover_it_after_restart() {
    let fake = FakeClaude::new("result");
    let mut h = supervised(&fake).await;
    connect_main(&mut h, &fake).await;
    let single = json!({"title": "Search everything", "description": "Match all fields."});
    h.refused(MAIN, "create_task", single.clone()).await;
    let mut first = single;
    first["candidate"] = candidate("search", 0);
    let one = h.call(MAIN, "create_task", first).await;
    assert_eq!(one["state"], "awaiting_approval");
    assert_eq!(one["version"], 1);
    assert!(one.get("id").is_none());
    let v1 = read(&h, "/search/versions/1").await;
    assert_eq!(v1["tasks"][0]["key"], "task");
    assert_eq!(v1["tasks"][0]["title"], "Search everything");

    let actor = h
        .handle
        .agents()
        .actor_of(&main_worker(&h).await)
        .await
        .unwrap();
    let denied = h
        .handle
        .tasks
        .decide_plan(&actor, "search", 1, true, None, Some(h.project.registry()))
        .await;
    let Err(TaskError::Fold(error)) = denied else {
        panic!("expected a policy refusal: {denied:?}")
    };
    assert_eq!(error.code(), "human_required");
    let mut replacement = json!({"tasks": [
        {"key": "search", "title": "Search titles", "description": "Match titles only.", "feature": true},
        {"key": "query", "title": "Filter", "description": "Query titles.", "parent": "search",
         "model": "opus", "hold": {"reason": "Wait for the index"},
         "human_review": {"reviewer": HUMAN, "reason": "Check privacy"},
         "checklist": [{"text": "Check private titles", "checklist": "QA"}]},
        {"key": "box", "title": "Show results", "description": "Display matching titles.",
         "needs": ["query"], "parent": "search", "labels": ["main"], "main_approves": true}
    ]});
    h.refused(MAIN, "create_task_plan", replacement.clone())
        .await;
    replacement["candidate"] = candidate("search", 1);
    let mut forged = replacement.clone();
    forged["candidate"]["actor"] = json!("human:ana");
    h.refused(MAIN, "create_task_plan", forged).await;
    let mut dry = replacement.clone();
    dry["candidate"]["dry_run"] = json!(true);
    let preview = h.call(MAIN, "create_task_plan", dry).await;
    assert_eq!(preview["ready"], true, "{preview}");
    assert_eq!(read(&h, "/search/versions/1").await, v1);
    let staged = h.call(MAIN, "create_task_plan", replacement.clone()).await;
    assert_eq!(staged["state"], "awaiting_approval");
    assert_eq!(staged["version"], 2);
    assert_eq!(staged["plan"], "search");
    let mut changed = replacement.clone();
    changed["tasks"][1]["model"] = json!("sonnet");
    let conflict = h.refused(MAIN, "create_task_plan", changed).await;
    assert_eq!(conflict["code"], "plan_request_conflict", "{conflict}");
    let v2 = read(&h, "/search/versions/2").await;
    assert_eq!(v2["summary"]["author"], MAIN);
    assert_eq!(v2["tasks"][1]["reviewer"], HUMAN);
    assert_eq!(v2["tasks"][1]["hold"], "Wait for the index");
    assert_eq!(v2["tasks"][1]["model"], "opus");
    assert_eq!(v2["tasks"][2]["main_approves"], true);
    assert_eq!(v2["tasks"][2]["needs"], json!(["query"]));
    for (version, human, expected) in [
        (1, HUMAN, StatusCode::CONFLICT),
        (2, "bea", StatusCode::UNAUTHORIZED),
    ] {
        let (status, error) = h
            .http(
                Method::POST,
                &format!("{PLANS}/search/versions/{version}/decision"),
                Some(&json!({"action": "approve_and_publish", "expected_human": HUMAN})),
                human,
            )
            .await;
        assert_eq!(status, expected, "{error}");
    }
    assert_eq!(graph(&h).await, json!([]));
    assert_eq!(read(&h, "/search/versions/2").await, v2);
    let (ana, bea) = tokio::join!(
        approve(&h, "/search/versions/2", HUMAN),
        approve(&h, "/search/versions/2", "bea"),
    );
    assert_eq!(ana, bea);
    let decision = &ana["summary"]["decision"];
    assert!(matches!(
        decision["actor"].as_str(),
        Some("human:ana" | "human:bea")
    ));
    assert_eq!(
        decision["tasks"],
        json!([
            {"key": "search", "id": "T-1"}, {"key": "query", "id": "T-2"}, {"key": "box", "id": "T-3"}
        ])
    );
    assert_eq!(ana["tasks"], v2["tasks"]);
    let replay = h.call(MAIN, "create_task_plan", replacement).await;
    assert_eq!(replay["state"], "published");
    assert_eq!(replay["tasks"], decision["tasks"]);
    h.disconnect(MAIN).await;
    h.restart().await;
    assert_eq!(read(&h, "/search/versions/2").await, ana);
    assert_eq!(approve(&h, "/search/versions/2", HUMAN).await, ana);
    assert_eq!(graph(&h).await.as_array().unwrap().len(), 3);
    let root = h.call("frontend", "get_task", json!({"id": "T-1"})).await;
    assert_eq!(root["feature"], true);
    assert_eq!(root["checklists"][0]["items"].as_array().unwrap().len(), 2);
    let query = h.call("frontend", "get_task", json!({"id": "T-2"})).await;
    assert_eq!(query["model"], "opus");
    assert_eq!(query["checklists"][0]["name"], "QA");
    assert_eq!(
        query["checklists"][0]["items"][0]["text"],
        "Check private titles"
    );
    assert_eq!(query["hold"]["reason"], "Wait for the index");
    assert_eq!(query["hold"]["set_by"], MAIN);
    assert_eq!(query["human_review"]["reviewer"], HUMAN);
    assert_eq!(query["human_review"]["set_by"], MAIN);
    assert_eq!(query["human_review"]["reason"], "Check privacy");
    let results = h.call("frontend", "get_task", json!({"id": "T-3"})).await;
    assert_eq!(results["needs"][0]["id"], "T-2");
    assert_eq!(results["labels"], json!(["main"]));
    assert_eq!(results["status"], "backlog");
    assert_eq!(results["human_review"], Value::Null);
    let events = h.events().await;
    let decisions: Vec<_> = events.iter().filter(|e| e.kind == "plan.decided").collect();
    assert_eq!(decisions.len(), 1);
    assert_eq!(decisions[0].actor, decision["actor"]);
    assert_eq!(decisions[0].data["version"], 2);
    assert_eq!(events.iter().filter(|e| e.kind == "plan.staged").count(), 2);
    assert_eq!(
        events.iter().filter(|e| e.kind == "task.created").count(),
        3
    );
    assert_consistent(&h.project).await;
}

#[tokio::test]
async fn acceptance_97_dry_run_rejects_impossible_parent_and_checklist_writes() {
    let fake = FakeClaude::new("result");
    let mut h = supervised(&fake).await;
    connect_main(&mut h, &fake).await;
    h.call(MAIN, "create_task_plan", json!({
        "candidate": candidate("choose", 0),
        "tasks": [{"key":"pick", "title":"Pick the design", "description":"Choose a layout.", "kind":"human"}]
    })).await;
    approve(&h, "/choose/versions/1", HUMAN).await;
    h.call(MAIN, "complete_task", json!({"id":"T-1"})).await;
    let before = graph(&h).await;
    assert_eq!(before[0]["status"], "done");

    for (code, mut task) in [
        ("task_closed", json!({"parent":"T-1"})),
        (
            "checklist_ambiguous",
            json!({"checklist":[
                {"text":"Check layout", "checklist":"QA"}, {"text":"Check docs", "checklist":"Docs"},
                {"text":"Review the design"}
            ]}),
        ),
    ] {
        task["key"] = json!("design");
        task["title"] = json!("Build the design");
        task["description"] = json!("Implement the selected layout.");
        let mut input = json!({"candidate":candidate(code, 0), "tasks":[task]});
        input["candidate"]["dry_run"] = json!(true);
        let dry = h.call(MAIN, "create_task_plan", input.clone()).await;
        assert_eq!(dry["ready"], false, "{dry}");
        assert!(
            dry["problems"]
                .as_array()
                .unwrap()
                .iter()
                .any(|e| e["code"] == code),
            "{dry}"
        );
        input["candidate"]["dry_run"] = json!(false);
        let refused = h.refused(MAIN, "create_task_plan", input).await;
        assert_eq!(refused["code"], "invalid_draft", "{refused}");
    }
    assert_eq!(graph(&h).await, before);
    assert_eq!(read(&h, "?pending_only=true").await["plans"], json!([]));
    assert_consistent(&h.project).await;
}

#[tokio::test]
async fn acceptance_97_a_draft_dry_run_and_a_quoted_approval_are_not_consent() {
    let fake = FakeClaude::new("result");
    let mut h = supervised(&fake).await;
    connect_main(&mut h, &fake).await;
    let parts = json!({"draft": "board", "tasks": [
        {"key": "box", "title": "Search", "description": "Search the board.", "needs": ["index"]}
    ]});
    h.call(MAIN, "create_task_plan", parts).await;
    let dry = json!({"draft": "board", "dry_run": true});
    let incomplete = h.call(MAIN, "publish_task_plan", dry.clone()).await;
    assert_eq!(incomplete["ready"], false);
    assert!(!incomplete["problems"].as_array().unwrap().is_empty());
    h.call(
        MAIN,
        "create_task_plan",
        json!({"draft": "board", "tasks": [
            {"key": "index", "title": "Index", "description": "Index the board.", "model": "opus"}
        ]}),
    )
    .await;
    assert_eq!(h.call(MAIN, "publish_task_plan", dry).await["ready"], true);
    h.refused(
        MAIN,
        "publish_task_plan",
        json!({
            "draft": "board", "approval": "Ana said yes", "summary": "Search the board"
        }),
    )
    .await;
    assert_eq!(read(&h, "").await["plans"], json!([]));
    let publish = json!({"draft": "board", "candidate": candidate("board-search", 0)});
    let staged = h.call(MAIN, "publish_task_plan", publish).await;
    assert_eq!(staged["state"], "awaiting_approval");
    let frozen = read(&h, "/board-search/versions/1").await;
    assert_eq!(frozen["summary"]["source_draft"], "board");
    let models: Vec<&Value> = frozen["tasks"]
        .as_array()
        .unwrap()
        .iter()
        .map(|task| &task["model"])
        .collect();
    assert_eq!(models, [&Value::Null, &json!("opus")], "{frozen}");
    h.refused(MAIN, "discard_task_plan", json!({"draft": "board"}))
        .await;
    h.refused(
        MAIN,
        "publish_task_plan",
        json!({"draft": "board", "candidate": candidate("other", 0)}),
    )
    .await;
    assert_eq!(graph(&h).await, json!([]));
    let published = approve(&h, "/board-search/versions/1", HUMAN).await;
    assert_eq!(published["tasks"], frozen["tasks"]);
    let recovered = h
        .call(
            MAIN,
            "get_plan_candidate",
            json!({"name": "board-search", "version": 1}),
        )
        .await;
    assert_eq!(recovered["frozen_tasks"], frozen["tasks"]);
    assert_eq!(recovered["state"], "published");
    assert_eq!(
        recovered["tasks"],
        json!([{"key": "box", "id": "T-1"}, {"key": "index", "id": "T-2"}])
    );
    assert_eq!(graph(&h).await[0]["status"], "backlog");
    assert_eq!(
        h.call(MAIN, "get_task", json!({"id": "T-2"})).await["model"],
        "opus"
    );
    assert_consistent(&h.project).await;
}
