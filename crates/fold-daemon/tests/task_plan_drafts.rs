#![cfg(test)]

use axum::http::{Method, StatusCode};
use serde_json::{Value, json};

use crate::common::acceptance::{HUMAN, Harness};

const MAIN: &str = "frontend";
const LEAD: &str = "backend";

async fn refusal(h: &Harness, agent: &str, tool: &str, arguments: Value) -> Value {
    h.refused(agent, tool, arguments).await
}

async fn graph_ids(h: &Harness) -> Vec<String> {
    h.call(MAIN, "get_task_graph", json!({"include_done": true}))
        .await["tasks"]
        .as_array()
        .unwrap()
        .iter()
        .map(|task| task["id"].as_str().unwrap().to_owned())
        .collect()
}

async fn get(h: &Harness, path: &str) -> Value {
    let (status, body) = h
        .http(
            Method::GET,
            &format!("/api/v1/projects/demo{path}"),
            None,
            HUMAN,
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{path}: {body}");
    body
}

fn task(key: &str, needs: &[&str]) -> Value {
    json!({"key": key, "title": format!("Build {key}"), "description": "Acceptance: check it", "needs": needs})
}

async fn harness() -> Harness {
    let mut h = Harness::start_without_leads().await;
    h.make_main(MAIN).await;
    h.lead_area(LEAD).await;
    h
}

#[tokio::test]
async fn draft_tasks_stay_out_of_the_graph_until_the_draft_is_published() {
    let h = harness().await;
    let first = h
        .call(
            MAIN,
            "create_task_plan",
            json!({"draft": "billing", "tasks": [task("api", &["db"])]}),
        )
        .await;
    assert_eq!(first["draft"], "billing");
    assert_eq!(first["created"], true);
    assert_eq!(first["total"], 1);
    let second = h
        .call(
            MAIN,
            "create_task_plan",
            json!({"draft": "billing", "tasks": [task("db", &[]), task("ui", &["api"])]}),
        )
        .await;
    assert_eq!(second["added"], 2);
    assert_eq!(second["total"], 3);
    assert!(second.get("created").is_none());
    assert!(graph_ids(&h).await.is_empty());
    assert!(
        get(&h, "/task-plans").await["plans"]
            .as_array()
            .unwrap()
            .is_empty()
    );
    let read = h
        .call(MAIN, "get_task_plan", json!({"name": "billing"}))
        .await;
    assert_eq!(read["state"], "drafting");
    assert_eq!(read["author"], MAIN);
    assert_eq!(
        read["tasks"][0],
        json!({"key": "api", "title": "Build api", "needs": ["db"]})
    );
    assert_eq!(read["tasks"].as_array().unwrap().len(), 3);
    let list = h.call(MAIN, "get_task_plan", json!({})).await;
    assert_eq!(
        list["plans"],
        json!([{"name": "billing", "state": "drafting", "author": MAIN, "tasks": 3}])
    );
}

#[tokio::test]
async fn a_dry_run_lists_every_problem_and_a_refused_publication_creates_nothing() {
    let h = harness().await;
    h.call(
        MAIN,
        "create_task_plan",
        json!({"draft": "broken", "tasks": [
            {"key": "a", "title": "A", "description": "d", "labels": ["nolabel"]},
            task("b", &["c"]),
        ]}),
    )
    .await;
    h.call(
        MAIN,
        "create_task_plan",
        json!({"draft": "broken", "tasks": [task("c", &["b"]), task("d", &["T-99", "missing"])]}),
    )
    .await;
    let dry = h
        .call(
            MAIN,
            "publish_task_plan",
            json!({"draft": "broken", "dry_run": true}),
        )
        .await;
    assert_eq!(dry["ready"], false);
    assert_eq!(dry["tasks"], 4);
    let codes: Vec<&str> = dry["problems"]
        .as_array()
        .unwrap()
        .iter()
        .map(|problem| problem["code"].as_str().unwrap())
        .collect();
    assert!(codes.contains(&"label_not_found"), "{dry}");
    assert!(codes.contains(&"task_not_found"), "{dry}");
    assert!(
        dry["problems"]
            .as_array()
            .unwrap()
            .iter()
            .any(|problem| problem["details"]["reason"] == "unknown_key"
                && problem["details"]["key"] == "d"),
        "{dry}"
    );
    assert!(codes.len() >= 4, "a cycle is reported too: {dry}");
    assert!(graph_ids(&h).await.is_empty());
    let refused = refusal(
        &h,
        MAIN,
        "publish_task_plan",
        json!({"draft": "broken", "summary": "Billing", "approval": "ok"}),
    )
    .await;
    assert_eq!(refused["code"], "invalid_draft");
    assert_eq!(
        refused["details"]["problems"].as_array().unwrap().len(),
        codes.len()
    );
    assert!(graph_ids(&h).await.is_empty());
    let kept = h
        .call(MAIN, "get_task_plan", json!({"name": "broken"}))
        .await;
    assert_eq!(kept["state"], "drafting");
    let discarded = h
        .call(MAIN, "discard_task_plan", json!({"draft": "broken"}))
        .await;
    assert_eq!(discarded, json!({"draft": "broken", "discarded": 4}));
    let gone = refusal(&h, MAIN, "get_task_plan", json!({"name": "broken"})).await;
    assert_eq!(gone["code"], "not_found");
    h.call(
        MAIN,
        "create_task_plan",
        json!({"draft": "broken", "tasks": [task("a", &[])]}),
    )
    .await;
}

#[tokio::test]
async fn publication_links_the_plan_record_to_its_tasks_once() {
    let h = harness().await;
    let alone = h.create_task(MAIN, "Created alone").await;
    h.call(
        MAIN,
        "create_task_plan",
        json!({"draft": "v1", "tasks": [task("api", &["db"]), task("db", &[])]}),
    )
    .await;
    let missing = refusal(
        &h,
        MAIN,
        "publish_task_plan",
        json!({"draft": "v1", "summary": "Two tasks"}),
    )
    .await;
    assert_eq!(missing["details"]["field"], "approval");
    let dry = h
        .call(
            MAIN,
            "publish_task_plan",
            json!({"draft": "v1", "dry_run": true}),
        )
        .await;
    assert_eq!(dry["ready"], true);
    assert_eq!(graph_ids(&h).await, vec![alone.clone()]);
    let published = h
        .call(
            MAIN,
            "publish_task_plan",
            json!({"draft": "v1", "summary": "Two tasks", "approval": "Go ahead"}),
        )
        .await;
    let tasks = published["tasks"].as_array().unwrap();
    assert_eq!(tasks.len(), 2);
    assert_eq!(tasks[0]["key"], "api");
    assert_eq!(tasks[0]["status"], "backlog");
    assert_eq!(tasks[1]["status"], "todo");
    let api = tasks[0]["id"].as_str().unwrap().to_owned();
    let db = tasks[1]["id"].as_str().unwrap().to_owned();
    let detail = h.call(MAIN, "get_task", json!({"id": api})).await;
    assert_eq!(detail["needs"][0]["id"], db);
    let read = h.call(MAIN, "get_task_plan", json!({"name": "v1"})).await;
    assert_eq!(read["state"], "published");
    assert_eq!(read["summary"], "Two tasks");
    assert_eq!(read["approval"], "Go ahead");
    assert_eq!(
        read["tasks"],
        json!([{"key": "api", "id": api}, {"key": "db", "id": db}])
    );
    let records = get(&h, "/task-plans").await;
    assert_eq!(records["plans"][0]["name"], "v1");
    assert_eq!(records["plans"][0]["author"], MAIN);
    assert_eq!(
        records["plans"][0]["tasks"],
        json!([{"key": "api", "id": api}, {"key": "db", "id": db}])
    );
    let of_task = get(&h, &format!("/tasks/{db}/plan")).await;
    assert_eq!(of_task["plan"]["name"], "v1");
    assert_eq!(of_task["plan"]["approval"], "Go ahead");
    assert_eq!(
        get(&h, &format!("/tasks/{alone}/plan")).await,
        json!({"plan": null})
    );
    let (status, body) = h
        .http(
            Method::GET,
            "/api/v1/projects/demo/tasks/T-99/plan",
            None,
            HUMAN,
        )
        .await;
    assert_eq!(status, StatusCode::NOT_FOUND, "{body}");
    assert_eq!(body["error"]["code"], "task_not_found");
    for (tool, arguments) in [
        (
            "publish_task_plan",
            json!({"draft": "v1", "summary": "Again", "approval": "Go"}),
        ),
        (
            "create_task_plan",
            json!({"draft": "v1", "tasks": [task("more", &[])]}),
        ),
        ("discard_task_plan", json!({"draft": "v1"})),
    ] {
        let again = refusal(&h, MAIN, tool, arguments).await;
        assert_eq!(again["details"]["reason"], "plan_published", "{tool}");
    }
    assert_eq!(graph_ids(&h).await.len(), 3);
}

#[tokio::test]
async fn a_draft_refuses_a_repeated_key_and_a_bad_name() {
    let h = harness().await;
    h.call(
        MAIN,
        "create_task_plan",
        json!({"draft": "keys", "tasks": [task("a", &[])]}),
    )
    .await;
    let repeated = refusal(
        &h,
        MAIN,
        "create_task_plan",
        json!({"draft": "keys", "tasks": [task("b", &[]), task("a", &[])]}),
    )
    .await;
    assert_eq!(repeated["details"]["reason"], "duplicate_key");
    assert_eq!(repeated["details"]["position"], 2);
    let in_part = refusal(
        &h,
        MAIN,
        "create_task_plan",
        json!({"draft": "keys", "tasks": [task("c", &[]), task("c", &[])]}),
    )
    .await;
    assert_eq!(in_part["details"]["reason"], "duplicate_key");
    for name in ["", "two\nlines", &"x".repeat(81)] {
        let bad = refusal(
            &h,
            MAIN,
            "create_task_plan",
            json!({"draft": name, "tasks": [task("a", &[])]}),
        )
        .await;
        assert_eq!(bad["details"]["reason"], "plan_name");
    }
    let read = h.call(MAIN, "get_task_plan", json!({"name": "keys"})).await;
    assert_eq!(read["tasks"].as_array().unwrap().len(), 1);
}

#[tokio::test]
async fn an_area_lead_sees_and_publishes_only_a_draft_of_its_own_area() {
    let h = harness().await;
    let own = Harness::work_labels_of(LEAD);
    h.call(
        LEAD,
        "create_task_plan",
        json!({"draft": "lead", "tasks": [{"key": "a", "title": "A", "description": "d", "labels": own}]}),
    )
    .await;
    let outside = refusal(
        &h,
        LEAD,
        "create_task_plan",
        json!({"draft": "lead", "tasks": [task("b", &[])]}),
    )
    .await;
    assert_eq!(outside["code"], "task_outside_area");
    h.call(
        MAIN,
        "create_task_plan",
        json!({"draft": "mixed", "tasks": [task("x", &[])]}),
    )
    .await;
    let hidden = refusal(&h, LEAD, "get_task_plan", json!({"name": "mixed"})).await;
    assert_eq!(hidden["code"], "not_found");
    let unknown = refusal(&h, LEAD, "get_task_plan", json!({"name": "nothing"})).await;
    assert_eq!(hidden["message"], unknown["message"]);
    for (tool, arguments) in [
        (
            "publish_task_plan",
            json!({"draft": "mixed", "summary": "s", "approval": "a"}),
        ),
        ("discard_task_plan", json!({"draft": "mixed"})),
    ] {
        let hidden = refusal(&h, LEAD, tool, arguments).await;
        assert_eq!(hidden["code"], "not_found", "{tool}");
    }
    let listed = h.call(LEAD, "get_task_plan", json!({})).await;
    assert_eq!(listed["plans"].as_array().unwrap().len(), 1);
    assert_eq!(listed["plans"][0]["name"], "lead");
    let published = h
        .call(
            LEAD,
            "publish_task_plan",
            json!({"draft": "lead", "summary": "One", "approval": "ok"}),
        )
        .await;
    assert_eq!(published["tasks"].as_array().unwrap().len(), 1);
    let worker = refusal(
        &h,
        "review",
        "create_task_plan",
        json!({"draft": "review", "tasks": [task("a", &[])]}),
    )
    .await;
    assert_eq!(worker["code"], "main_agent_required");
}

#[tokio::test]
async fn a_dry_run_reports_a_refusal_of_the_insertion_and_creates_nothing() {
    let h = harness().await;
    h.call(
        MAIN,
        "create_task_plan",
        json!({"draft": "review", "tasks": [{
            "key": "a", "title": "A", "description": "d",
            "human_review": {"reviewer": "nobody", "reason": "Check it"}
        }]}),
    )
    .await;
    let dry = h
        .call(
            MAIN,
            "publish_task_plan",
            json!({"draft": "review", "dry_run": true}),
        )
        .await;
    assert_eq!(dry["problems"][0]["code"], "unknown_human");
    assert_eq!(dry["problems"][0]["details"]["position"], 1);
    assert!(graph_ids(&h).await.is_empty());
}

#[cfg(feature = "failpoints")]
#[tokio::test]
async fn a_failure_inside_the_publication_creates_nothing_and_keeps_the_draft() {
    let scenario = fail::FailScenario::setup();
    let h = harness().await;
    h.call(
        MAIN,
        "create_task_plan",
        json!({"draft": "crash", "tasks": [task("a", &["b"]), task("b", &[])]}),
    )
    .await;
    let before = h.events().await.len();
    fail::cfg("create_task_plan_in_transaction", "return").unwrap();
    let failed = refusal(
        &h,
        MAIN,
        "publish_task_plan",
        json!({"draft": "crash", "summary": "s", "approval": "a"}),
    )
    .await;
    fail::remove("create_task_plan_in_transaction");
    assert_eq!(failed["code"], "failpoint");
    assert!(graph_ids(&h).await.is_empty());
    let written = h.command_events_since(before).await;
    assert!(written.is_empty(), "{written:?}");
    let kept = h
        .call(MAIN, "get_task_plan", json!({"name": "crash"}))
        .await;
    assert_eq!(kept["state"], "drafting");
    let published = h
        .call(
            MAIN,
            "publish_task_plan",
            json!({"draft": "crash", "summary": "s", "approval": "a"}),
        )
        .await;
    assert_eq!(published["tasks"].as_array().unwrap().len(), 2);
    scenario.teardown();
}
