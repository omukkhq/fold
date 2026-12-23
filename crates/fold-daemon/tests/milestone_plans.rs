#![cfg(test)]

use std::collections::BTreeMap;
use std::time::Duration;

use axum::http::{Method, StatusCode};
use fold_core::policy::PlanRoute;
use fold_core::tasks::amendments::Operation;
use fold_core::tasks::goals::GoalDecision;
use fold_daemon::services::tasks::{BoardFilter, ReplanInput, TaskError};
use fold_store::tasks::candidates::MilestoneScope;
use serde_json::{Value, json};
use sqlx::Connection;
use sqlx::sqlite::{SqliteConnectOptions, SqliteConnection};

use crate::common::acceptance::{HUMAN, Harness};
use crate::common::invariants::assert_consistent;
use crate::delegation_support as delegation;
use crate::supervised_main::{connect_main, main_worker, supervised};
use crate::workers_support::FakeClaude;

const BASE: &str = "/api/v1/projects/demo";
const MAIN: &str = "main";
const PERSONAL: &str = "frontend";

async fn draft(h: &Harness, agent: &str, version: u32) {
    submit(h, agent, version, &["store"]).await;
}

async fn submit(h: &Harness, agent: &str, version: u32, send_needs: &[&str]) {
    let mut request = json!({
        "request_key": format!("draft-{version}"), "expected_goal_version": version - 1,
        "draft": {
            "outcome": "Queue an edit offline and sync it once.",
            "rationale": "Work through network outages.", "constraints": [], "exclusions": [],
            "criteria": [
                {"key": "disk", "required": true, "proof": "check", "expect": "Edits survive restart", "target": "queue"},
                {"key": "sync", "required": true, "proof": "flow", "expect": "Send once", "target": "server"}
            ],
            "milestones": [
                {"key": "store", "outcome": "Save offline", "criteria": ["disk"], "needs": []},
                {"key": "send", "outcome": "Sync on reconnect", "criteria": ["sync"], "needs": send_needs}
            ]
        }
    });
    if version > 1 {
        request["goal"] = json!("G-1");
        request["draft"]["constraints"] = json!(["Encrypt pending edits."]);
    }
    let created = h.call(agent, "draft_goal", request).await;
    assert_eq!(
        created["milestone_ids"],
        json!({"store": "MS-1", "send": "MS-2"})
    );
    h.call(agent, "submit_goal", json!({
        "goal": "G-1", "expected_goal_version": version, "request_key": format!("submit-{version}")
    })).await;
}

async fn approve_goal(h: &Harness, version: u32) -> (StatusCode, Value) {
    h.http(
        Method::POST,
        &format!("{BASE}/goals/G-1/versions/{version}/decision"),
        Some(&json!({"action": "approve", "request_key": format!("activate-{version}"), "expected_human": HUMAN})),
        HUMAN,
    ).await
}

async fn activate(h: &Harness, version: u32) {
    let (status, goal) = approve_goal(h, version).await;
    assert_eq!(status, StatusCode::OK, "{goal}");
    assert_eq!(goal["summary"]["review"]["active_version"], version);
}

fn plan(name: &str, milestone: &str, version: u32, revision: u32) -> Value {
    json!({
        "candidate": {
            "name": name, "summary": "Implement the edit queue.", "request_key": name, "expected_version": 0,
            "scope": {"goal": "G-1", "goal_version": version, "milestone": milestone, "expected_plan_revision": revision}
        },
        "tasks": [{"key": "queue", "title": "Queue changes", "description": "Recover pending edits on restart."}]
    })
}

async fn approve(h: &Harness, name: &str) -> (StatusCode, Value) {
    h.http(
        Method::POST,
        &format!("{BASE}/main/plans/{name}/versions/1/decision"),
        Some(&json!({"action": "approve_and_publish", "expected_human": HUMAN})),
        HUMAN,
    )
    .await
}

async fn history(h: &Harness) -> Value {
    let (status, history) = h
        .http(
            Method::GET,
            &format!("{BASE}/milestones/MS-1/plans"),
            None,
            HUMAN,
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{history}");
    history
}

async fn graph(h: &Harness) -> Value {
    h.call("frontend", "get_task_graph", json!({"include_done": true}))
        .await["tasks"]
        .take()
}

async fn board(h: &Harness, query: &str) -> Value {
    let (status, board) = h
        .http(Method::GET, &format!("{BASE}/board{query}"), None, HUMAN)
        .await;
    assert_eq!(status, StatusCode::OK, "{board}");
    board
}

#[tokio::test]
async fn board_uses_the_publishing_goal_version_and_leaves_shared_prerequisites_unassigned() {
    let fake = FakeClaude::new("result");
    let mut h = supervised(&fake).await;
    connect_main(&mut h, &fake).await;
    let mut standalone = plan("storage", "MS-1", 1, 0);
    standalone["candidate"]["scope"] = Value::Null;
    h.call(MAIN, "create_task_plan", standalone).await;
    let (status, receipt) = approve(&h, "storage").await;
    assert_eq!(status, StatusCode::OK, "{receipt}");

    for (name, version, milestone, revision) in [
        ("queue", 1, "MS-1", 0),
        ("encrypt", 2, "MS-1", 1),
        ("sync", 2, "MS-2", 0),
    ] {
        if milestone == "MS-1" {
            submit(&h, MAIN, version, &[]).await;
            activate(&h, version).await;
        }
        let mut input = plan(name, milestone, version, revision);
        input["tasks"][0]["needs"] = json!(["T-1"]);
        h.call(MAIN, "create_task_plan", input).await;
        let (status, receipt) = approve(&h, name).await;
        assert_eq!(status, StatusCode::OK, "{receipt}");
    }

    let all = board(&h, "").await;
    let unassigned = board(&h, "?goal=unassigned").await;
    assert_eq!(unassigned["ownership"], all["ownership"]);
    assert_eq!(unassigned["columns"][0]["total"], 0);
    assert_eq!(unassigned["columns"][1]["total"], 1);
    let shared = &unassigned["columns"][1]["cards"][0];
    assert_eq!(shared["task"], "T-1");
    assert_eq!(shared["blocks"], 3);
    for key in ["goal", "goal_version", "milestone"] {
        assert!(shared.get(key).is_none(), "{shared}");
    }
    let goal = board(&h, "?goal=G-1").await;
    assert_eq!(goal["columns"][1]["total"], 0);
    assert_eq!(goal["columns"][0]["total"], 3);
    let waiting = &goal["columns"][0]["cards"];
    for (index, id, version, milestone) in [
        (0, "T-2", 1, "MS-1"),
        (1, "T-3", 2, "MS-1"),
        (2, "T-4", 2, "MS-2"),
    ] {
        let card = &waiting[index];
        assert_eq!(card["task"], id);
        assert_eq!(card["goal"], "G-1");
        assert_eq!(card["goal_version"], version);
        assert_eq!(card["milestone"], milestone);
        assert_eq!(card["blocked_by"], json!(["T-1"]));
    }
    let version = board(&h, "?goal_version=2").await;
    assert_eq!(version["columns"][0]["total"], 2);
    let intersection = board(&h, "?goal=G-1&goal_version=2&milestone=MS-1").await;
    assert_eq!(intersection["columns"][0]["total"], 1);
    assert_eq!(intersection["columns"][0]["cards"][0]["task"], "T-3");
    let empty = board(&h, "?goal=unassigned&milestone=MS-1").await;
    assert_eq!(empty["ownership"], all["ownership"]);
    assert!(
        empty["columns"]
            .as_array()
            .unwrap()
            .iter()
            .all(|column| column["total"] == 0)
    );
    h.stop().await;
}

#[tokio::test]
async fn board_applies_ownership_before_counting_and_limiting_done_cards() {
    let mut h = Harness::start_without_leads().await;
    h.make_main(PERSONAL).await;
    for (name, version, milestone, count) in [("store", 1, "MS-1", 1), ("sync", 2, "MS-2", 21)] {
        submit(&h, PERSONAL, version, &[]).await;
        activate(&h, version).await;
        let mut input = plan(name, milestone, version, 0);
        input["candidate"]["approval"] = json!("Confirm the offline settings.");
        input["tasks"] = Value::Array(
            (1..=count)
                .map(|n| json!({
                    "key":format!("setting-{n}"), "kind":"human",
                    "title":format!("Confirm {name} setting {n}"), "description":"Verify the setting."
                }))
                .collect(),
        );
        let receipt = h.call(PERSONAL, "create_task_plan", input).await;
        for task in receipt["tasks"].as_array().unwrap() {
            h.call(PERSONAL, "complete_task", json!({"id":task["id"]}))
                .await;
        }
    }

    let scopes = json!([
        {"goal":"G-1", "goal_version":1, "milestone":"MS-1"},
        {"goal":"G-1", "goal_version":2, "milestone":"MS-2"}
    ]);
    let all = board(&h, "").await;
    assert_eq!(all["ownership"], scopes);
    let done = &all["columns"][4];
    assert_eq!(done["total"], 22);
    assert_eq!(done["cards"].as_array().unwrap().len(), 20);
    assert_eq!(done["cards"][19]["task"], "T-3");

    let old = h
        .handle
        .tasks
        .board_in(BoardFilter {
            milestone: Some("MS-1".parse().unwrap()),
            ..Default::default()
        })
        .await
        .unwrap();
    assert_eq!(old.columns[4].total, 1);
    assert_eq!(old.columns[4].cards[0].id.to_string(), "T-1");
    let historical = board(&h, "?goal=G-1&goal_version=1").await;
    assert_eq!(historical["ownership"], scopes);
    assert_eq!(historical["columns"][4]["total"], 1);
    assert_eq!(historical["columns"][4]["cards"][0]["task"], "T-1");
    let current = board(&h, "?milestone=MS-2").await;
    assert_eq!(current["columns"][4]["total"], 21);
    assert_eq!(current["columns"][4]["cards"], done["cards"]);
    h.stop().await;
}

#[tokio::test]
async fn only_the_active_goal_and_current_milestone_revision_can_publish() {
    let fake = FakeClaude::new("result");
    let mut h = supervised(&fake).await;
    connect_main(&mut h, &fake).await;
    draft(&h, MAIN, 1).await;
    let actor = h
        .handle
        .agents()
        .actor_of(&main_worker(&h).await)
        .await
        .unwrap();
    let denied = h
        .handle
        .tasks
        .decide_goal(
            &actor,
            "G-1".parse().unwrap(),
            1,
            "model-decision",
            GoalDecision::Approve,
            None,
        )
        .await
        .unwrap_err();
    let TaskError::Fold(error) = denied else {
        panic!("expected a policy refusal")
    };
    assert_eq!(error.code(), "human_required");
    let first = plan("queue", "MS-1", 1, 0);
    let denied = h.refused(MAIN, "create_task_plan", first.clone()).await;
    assert_eq!(denied["code"], "goal_not_approved", "{denied}");
    activate(&h, 1).await;
    assert_eq!(history(&h).await, json!({"revision": 0, "plans": []}));
    let next = plan("sync", "MS-2", 1, 0);
    let blocked = h.refused(MAIN, "create_task_plan", next.clone()).await;
    assert_eq!(blocked["code"], "milestone_blocked", "{blocked}");
    draft(&h, MAIN, 2).await;
    h.refused(MAIN, "create_task_plan", plan("encrypted", "MS-1", 2, 0))
        .await;
    // A proposed replacement is not yet a change of authority. Two plans can be
    // reviewed against revision zero, but only one can make it revision one.
    for input in [first.clone(), plan("alternative", "MS-1", 1, 0)] {
        let staged = h.call(MAIN, "create_task_plan", input).await;
        assert_eq!(staged["state"], "awaiting_approval", "{staged}");
    }
    assert_eq!(graph(&h).await, json!([]));
    assert_eq!(history(&h).await["revision"], 0);
    let (status, published) = approve(&h, "queue").await;
    assert_eq!(status, StatusCode::OK, "{published}");
    let summary = &published["summary"];
    assert_eq!(summary["scope"], first["candidate"]["scope"]);
    assert_eq!(
        summary["decision"]["tasks"],
        json!([{"key": "queue", "id": "T-1"}])
    );
    let (status, stale) = approve(&h, "alternative").await;
    assert_eq!(status, StatusCode::CONFLICT, "{stale}");
    assert_eq!(history(&h).await["revision"], 1);
    // A plan receipt is not evidence that the prerequisite was fulfilled.
    let blocked = h.refused(MAIN, "create_task_plan", next).await;
    assert_eq!(blocked["code"], "milestone_blocked", "{blocked}");
    h.call(MAIN, "create_task_plan", plan("more", "MS-1", 1, 1))
        .await;
    activate(&h, 2).await;
    let (status, stale) = approve(&h, "more").await;
    assert_eq!(status, StatusCode::CONFLICT, "{stale}");
    assert_eq!(graph(&h).await.as_array().unwrap().len(), 1);
    let stored = history(&h).await;
    assert_eq!(stored["revision"], 1);
    assert!(stored["plans"].as_array().unwrap().contains(summary));
    let publications: Vec<_> = h
        .events()
        .await
        .into_iter()
        .filter(|e| e.kind == "milestone.plan_published")
        .map(|e| e.data)
        .collect();
    assert_eq!(
        publications,
        [
            json!({"plan": "queue", "version": 1, "milestone": "MS-1", "goal": "G-1", "goal_version": 1, "revision": 1, "kind": "plan", "route": "human"})
        ]
    );
    assert_consistent(&h.project).await;
}

#[tokio::test]
async fn personal_terminal_consent_publishes_one_plan_without_impersonating_the_human() {
    let h = Harness::start_without_leads().await;
    h.make_main(PERSONAL).await;
    draft(&h, PERSONAL, 1).await;
    activate(&h, 1).await;
    let mut input = plan("local", "MS-1", 1, 0);
    h.refused(PERSONAL, "create_task_plan", input.clone()).await;
    assert_eq!(graph(&h).await, json!([]));
    input["candidate"]["approval"] = json!("Go ahead with the local queue.");
    let published = h.call(PERSONAL, "create_task_plan", input.clone()).await;
    assert_eq!(published["state"], "published");
    assert_eq!(published["tasks"], json!([{"key": "queue", "id": "T-1"}]));
    let retry = h.call(PERSONAL, "create_task_plan", input).await;
    assert_eq!(retry["tasks"], published["tasks"]);
    let stored = history(&h).await;
    assert_eq!(stored["revision"], 1);
    let decision = &stored["plans"][0]["decision"];
    assert_eq!(decision["action"], "terminal_consent");
    assert_eq!(decision["actor"], PERSONAL);
    assert_eq!(decision["tasks"], published["tasks"]);
    let board = board(&h, "").await;
    let card = &board["columns"][1]["cards"][0];
    assert_eq!(card["task"], "T-1");
    assert_eq!(card["goal"], "G-1");
    assert_eq!(card["goal_version"], 1);
    assert_eq!(card["milestone"], "MS-1");
    h.refused(
        PERSONAL,
        "create_task_plan",
        plan("additional", "MS-1", 1, 1),
    )
    .await;
    assert_eq!(graph(&h).await.as_array().unwrap().len(), 1);
}

/// The task graph alone is acyclic throughout. Its order must also agree with
/// the milestone order, regardless of which edge was added first.
#[tokio::test]
async fn replacement_and_unscoped_bridges_cannot_reverse_milestone_order() {
    let fake = FakeClaude::new("result");
    let mut h = supervised(&fake).await;
    connect_main(&mut h, &fake).await;
    submit(&h, MAIN, 1, &[]).await;
    activate(&h, 1).await;
    for (name, milestone, id) in [("store", "MS-1", "T-1"), ("send", "MS-2", "T-2")] {
        h.call(MAIN, "create_task_plan", plan(name, milestone, 1, 0))
            .await;
        let (status, receipt) = approve(&h, name).await;
        assert_eq!(status, StatusCode::OK, "{receipt}");
        assert_eq!(receipt["summary"]["decision"]["tasks"][0]["id"], id);
    }
    let reverse = json!({"task": "T-1", "needs": "T-2"});
    h.call(MAIN, "add_dependency", reverse.clone()).await;
    draft(&h, MAIN, 2).await;
    let (status, refused) = approve_goal(&h, 2).await;
    assert_eq!(status, StatusCode::CONFLICT, "{refused}");
    assert_eq!(refused["error"]["code"], "dependency_cycle");
    let pending = h.call(MAIN, "get_goal", json!({"id":"G-1"})).await;
    assert_eq!(pending["summary"]["review"]["active_version"], 1);
    assert!(pending["summary"]["review"]["decision"].is_null());
    assert_eq!(graph(&h).await[0]["needs"], json!(["T-2"]));

    // Supervised main leaves a change of the active goal's work to a person.
    let (status, removed) = h
        .http(
            Method::DELETE,
            &format!("{BASE}/tasks/T-1/dependencies/T-2"),
            None,
            HUMAN,
        )
        .await;
    assert!(status.is_success(), "{removed}");
    let bridge = json!({
        "candidate": {"name": "bridge", "summary": "Link the queue to sync.", "expected_version": 0, "request_key": "bridge"},
        "tasks": [{"key":"join", "title":"Link the queue", "description":"Coordinate sync.", "parent":"T-1", "needs":["T-2"]}]
    });
    h.call(MAIN, "create_task_plan", bridge.clone()).await;
    activate(&h, 2).await;
    let unchanged = graph(&h).await;
    let (status, stale) = approve(&h, "bridge").await;
    assert_eq!(status, StatusCode::CONFLICT, "{stale}");
    assert_eq!(stale["error"]["code"], "dependency_cycle");
    let mut fresh = bridge;
    fresh["candidate"]["name"] = json!("fresh");
    fresh["candidate"]["request_key"] = json!("fresh");
    let refused = h.refused(MAIN, "create_task_plan", fresh).await;
    assert_eq!(refused["code"], "dependency_cycle", "{refused}");
    let refused = h.refused(MAIN, "add_dependency", reverse).await;
    assert_eq!(refused["code"], "dependency_cycle", "{refused}");
    assert_eq!(graph(&h).await, unchanged);
    assert_consistent(&h.project).await;
}

#[tokio::test]
async fn a_leads_late_draft_part_invalidates_personal_milestone_consent() {
    let mut h = Harness::start_without_leads().await;
    h.make_main(PERSONAL).await;
    h.lead_area("backend").await;
    draft(&h, PERSONAL, 1).await;
    activate(&h, 1).await;
    let part = |key: &str| {
        json!({"draft": "local", "tasks": [{
            "key": key, "title": format!("Build {key}"), "description": "Persist queue entries.",
            "labels": Harness::work_labels_of("backend")
        }]})
    };
    h.call(PERSONAL, "create_task_plan", part("queue")).await;
    let preview = json!({"draft": "local", "dry_run": true, "candidate": plan("disk", "MS-1", 1, 0)["candidate"]});
    let first = h.call(PERSONAL, "publish_task_plan", preview.clone()).await;
    assert_eq!(first["ready"], true, "{first}");
    assert!(first["draft_digest"].is_string());
    let mut publish = json!({"draft": "local", "candidate": preview["candidate"]});
    publish["candidate"]["approval"] = json!("Build the queue.");
    let missing = h
        .refused(PERSONAL, "publish_task_plan", publish.clone())
        .await;
    assert_eq!(missing["code"], "invalid_request", "{missing}");

    h.call("backend", "create_task_plan", part("backup")).await;
    publish["candidate"]["draft_digest"] = first["draft_digest"].clone();
    let stale = h
        .refused(PERSONAL, "publish_task_plan", publish.clone())
        .await;
    assert_eq!(stale["code"], "plan_version_stale", "{stale}");
    assert_eq!(history(&h).await, json!({"revision": 0, "plans": []}));
    assert_eq!(graph(&h).await, json!([]));
    let current = h.call(PERSONAL, "publish_task_plan", preview).await;
    assert_eq!(current["tasks"], 2);
    assert_ne!(current["draft_digest"], first["draft_digest"]);
    publish["candidate"]["approval"] = json!("Build the queue and backup.");
    publish["candidate"]["draft_digest"] = current["draft_digest"].clone();
    let receipt = h.call(PERSONAL, "publish_task_plan", publish).await;
    assert_eq!(
        receipt["tasks"],
        json!([{"key":"queue","id":"T-1"}, {"key":"backup","id":"T-2"}])
    );
    assert_eq!(history(&h).await["revision"], 1);
}

#[cfg(feature = "failpoints")]
#[tokio::test]
async fn failed_publication_rolls_back_the_decision_graph_and_revision_together() {
    let scenario = fail::FailScenario::setup();
    let fake = FakeClaude::new("result");
    let mut h = supervised(&fake).await;
    connect_main(&mut h, &fake).await;
    draft(&h, MAIN, 1).await;
    activate(&h, 1).await;
    h.call(MAIN, "create_task_plan", plan("queue", "MS-1", 1, 0))
        .await;
    let pending = history(&h).await;
    fail::cfg("create_task_plan_in_transaction", "return").unwrap();
    let (status, error) = approve(&h, "queue").await;
    fail::remove("create_task_plan_in_transaction");
    assert!(!status.is_success(), "{error}");
    assert_eq!(history(&h).await, pending);
    assert_eq!(graph(&h).await, json!([]));
    assert!(!h.events().await.iter().any(|e| matches!(
        e.kind.as_str(),
        "plan.decided" | "task.created" | "milestone.plan_published"
    )));
    let (status, receipt) = approve(&h, "queue").await;
    assert_eq!(status, StatusCode::OK, "{receipt}");
    assert_eq!(history(&h).await["revision"], 1);
    assert_eq!(graph(&h).await[0]["id"], "T-1");
    scenario.teardown();
}

/// A plan of two tasks on milestone `MS-1`, where `queue` needs `disk`.
fn chained(name: &str) -> Value {
    let mut input = plan(name, "MS-1", 1, 0);
    input["tasks"] = json!([
        {"key": "disk", "title": "Write to disk", "description": "Store pending edits."},
        {"key": "queue", "title": "Queue changes", "description": "Recover pending edits on restart.", "needs": ["disk"]}
    ]);
    input
}

#[tokio::test]
async fn supervised_main_leaves_changes_to_active_goal_work_to_a_person() {
    let fake = FakeClaude::new("result");
    let mut h = supervised(&fake).await;
    connect_main(&mut h, &fake).await;
    draft(&h, MAIN, 1).await;
    activate(&h, 1).await;
    h.call(MAIN, "create_task_plan", chained("queue")).await;
    let (status, published) = approve(&h, "queue").await;
    assert_eq!(status, StatusCode::OK, "{published}");
    for (tool, arguments) in [
        ("remove_dependency", json!({"task": "T-2", "needs": "T-1"})),
        ("archive_task", json!({"id": "T-1"})),
        ("delete_task", json!({"id": "T-2"})),
    ] {
        let denied = h.refused(MAIN, tool, arguments).await;
        assert_eq!(denied["code"], "plan_approval_required", "{tool}: {denied}");
        assert_eq!(
            denied["hint"], "ask a person to make this change on the board or in the CLI",
            "{tool}"
        );
    }
    assert_eq!(graph(&h).await.as_array().unwrap().len(), 2);
    let (status, removed) = h
        .http(
            Method::DELETE,
            &format!("{BASE}/tasks/T-2/dependencies/T-1"),
            None,
            HUMAN,
        )
        .await;
    assert!(status.is_success(), "a person removes it: {removed}");
    assert_consistent(&h.project).await;
}

#[tokio::test]
async fn personal_main_keeps_its_own_rules_for_active_goal_work() {
    let h = Harness::start_without_leads().await;
    h.make_main(PERSONAL).await;
    draft(&h, PERSONAL, 1).await;
    activate(&h, 1).await;
    let mut input = chained("local");
    input["candidate"]["approval"] = json!("Go ahead with both tasks.");
    let published = h.call(PERSONAL, "create_task_plan", input).await;
    assert_eq!(published["state"], "published", "{published}");
    h.call(
        PERSONAL,
        "remove_dependency",
        json!({"task": "T-2", "needs": "T-1"}),
    )
    .await;
    h.call(PERSONAL, "delete_task", json!({"id": "T-2"})).await;
    h.call(PERSONAL, "archive_task", json!({"id": "T-1"})).await;
    assert_consistent(&h.project).await;
}

/// A delegated change is routed at the time of its write: one that waited for the writer past the delegation's expiry waits for a person, though the delegation was live when the call arrived.
#[tokio::test]
async fn a_change_that_waits_for_the_writer_past_the_expiry_waits_for_a_person() {
    let fake = FakeClaude::new("result");
    let h = delegation::supervised_with_areas(&fake).await;
    let mut expiring = delegation::terms();
    expiring["expires_at"] = json!(delegation::hours_from_now(&h, 1));
    delegation::submit(&h, MAIN, 1, delegation::outline(expiring)).await;
    delegation::approve_and_grant(&h, 1).await;
    delegation::first_plan(&h).await;
    let before = delegation::graph(&h, MAIN).await;
    let actor = h
        .handle
        .agents()
        .actor_of(&main_worker(&h).await)
        .await
        .unwrap();
    let order = ReplanInput {
        scope: MilestoneScope {
            goal: "G-1".parse().unwrap(),
            goal_version: 1,
            milestone: "MS-1".parse().unwrap(),
            expected_plan_revision: 1,
        },
        name: "order-api".into(),
        expected_version: 0,
        request_key: "order-api".into(),
        summary: "Order the API after the store".into(),
        reason: "The API reads the store.".into(),
        criteria: Vec::new(),
        operations: vec![Operation::Order {
            task: "T-3".parse().unwrap(),
            after: "T-1".parse().unwrap(),
        }],
        tasks: Vec::new(),
        exposure: Default::default(),
        models: BTreeMap::new(),
        thread: None,
        dry_run: false,
        approval: None,
        preview_digest: None,
    };
    let options = SqliteConnectOptions::new()
        .filename(h.project.paths().db())
        .busy_timeout(Duration::from_secs(30));
    let mut holder = SqliteConnection::connect_with(&options).await.unwrap();
    sqlx::query("BEGIN IMMEDIATE")
        .execute(&mut holder)
        .await
        .unwrap();
    let change = h.handle.tasks.propose_replan(&actor, order, None);
    let expire = async {
        tokio::time::timeout(Duration::from_secs(30), async {
            while !h.handle.store.writer_in_use() {
                tokio::time::sleep(Duration::from_millis(5)).await;
            }
        })
        .await
        .expect("the change reaches its write");
        h.project
            .clock()
            .advance(Duration::from_secs(2 * 3600))
            .unwrap();
        sqlx::query("COMMIT").execute(&mut holder).await.unwrap();
    };
    let (staged, ()) = tokio::join!(change, expire);
    let staged = staged.unwrap();
    assert_eq!(
        staged.route,
        Some(PlanRoute::Human {
            escalations: Vec::new()
        })
    );
    assert!(staged.candidate.unwrap().decision.is_none());
    assert_eq!(delegation::graph(&h, MAIN).await, before);
    assert_eq!(delegation::revision(&h).await, 1);
    holder.close().await.unwrap();
    assert_consistent(&h.project).await;
}
