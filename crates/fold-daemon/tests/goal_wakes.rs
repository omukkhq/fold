#![cfg(test)]

use axum::http::{Method, StatusCode};
use serde_json::{Value, json};

use crate::common::acceptance::{HUMAN, Harness};
use crate::delegation_support::bounded;
use crate::goal_evidence::{GOAL, MAIN, activate, evidence, plan, progress};
use crate::workers_support::FakeClaude;

const GOALS: &str = "/api/v1/projects/demo/goals";

/// MS-1 `local` ends in a person's check; MS-2 `share` needs it and its own person's check.
fn outline() -> Value {
    json!({
        "outcome": "Keep an offline edit and send it once.",
        "rationale": "", "constraints": [], "exclusions": [],
        "criteria": [
            {"key": "saved", "required": true, "proof": "human", "expect": "The edit survives a restart", "target": "offline editor"},
            {"key": "synced", "required": true, "proof": "human", "expect": "The server gets the edit once", "target": "sync"}
        ],
        "milestones": [
            {"key": "local", "outcome": "Save offline", "criteria": ["saved"], "needs": []},
            {"key": "share", "outcome": "Sync on reconnect", "criteria": ["synced"], "needs": ["local"]}
        ]
    })
}

/// The fold messages to main about G-1's progress, oldest first.
async fn progress_wakes(h: &Harness) -> Vec<String> {
    h.fold_messages(MAIN)
        .await
        .into_iter()
        .filter(|body| body.starts_with("Progress on #G-1"))
        .collect()
}

/// Every fold message to main that names G-1: the approval and the progress wakes.
async fn goal_messages(h: &Harness) -> usize {
    h.fold_messages(MAIN)
        .await
        .iter()
        .filter(|body| body.contains("#G-1"))
        .count()
}

async fn attest_saved(h: &Harness) -> Value {
    let inspected = progress(h).await;
    let (status, body) = evidence(
        h,
        "saved",
        &json!({
            "expected_goal_version": 1, "expected_human": HUMAN, "request_key": "saved-1",
            "expected_scope": inspected["criteria"][0]["scope"], "revision": inspected["head"],
            "passed": true, "note": "The edit came back after a restart."
        }),
        HUMAN,
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    body
}

/// D-02: completing MS-1 while MS-2 is only outlined gives main exactly one actionable planning wake, and neither a settle that changes nothing nor a daemon restart repeats it. The approval itself is the planning wake of MS-1.
#[tokio::test]
async fn a_verified_milestone_wakes_main_once_to_plan_the_next_and_a_restart_adds_none() {
    let mut h = Harness::start().await;
    h.connect_tagged(MAIN, &["main"]).await;
    activate(&h, 1, outline()).await;
    assert_eq!(goal_messages(&h).await, 1, "the approval asks for the plan");
    assert!(progress_wakes(&h).await.is_empty());
    h.restart().await;
    h.connect_tagged(MAIN, &["main"]).await;
    assert_eq!(
        goal_messages(&h).await,
        1,
        "the restart finds the approval's planning wake"
    );

    let published = h
        .call(
            MAIN,
            "create_task_plan",
            plan(
                "local",
                "MS-1",
                0,
                json!([{"key": "save", "kind": "human", "title": "Save the edit", "description": "Keep it on disk."}]),
            ),
        )
        .await;
    assert_eq!(published["state"], "published", "{published}");
    let obligation = &progress(&h).await["obligations"];
    assert_eq!(
        obligation,
        &json!([{
            "criterion": "saved", "responsible": "human", "target": "offline editor",
            "cause": "plan_published", "milestone": "MS-1", "status": "open", "evidence": null,
            "created_at": obligation[0]["created_at"]
        }])
    );
    h.call(MAIN, "complete_task", json!({"id": "T-1"})).await;
    assert!(
        progress_wakes(&h).await.is_empty(),
        "a person's proof is due, not main's"
    );

    let verified = attest_saved(&h).await;
    assert_eq!(verified["milestones"][0]["state"], "verified");
    assert_eq!(verified["milestones"][1]["state"], "needs_plan");
    assert_eq!(verified["achieved_revision"], Value::Null);
    assert_eq!(verified["obligations"][0]["status"], "satisfied");
    assert_eq!(verified["obligations"][0]["evidence"], 1);
    let wakes = progress_wakes(&h).await;
    assert_eq!(wakes.len(), 1, "{wakes:?}");
    assert!(
        wakes[0].contains("Main must prepare a plan for MS-2."),
        "{wakes:?}"
    );
    let tasks = h
        .call(MAIN, "get_task_graph", json!({"include_done": true}))
        .await;
    assert_eq!(
        tasks["tasks"].as_array().map(Vec::len),
        Some(1),
        "no speculative task: {tasks}"
    );

    h.restart().await;
    h.restart().await;
    assert_eq!(progress_wakes(&h).await, wakes);
    let wakes_rows: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM goal_wakes")
        .fetch_one(h.handle.store.read())
        .await
        .unwrap();
    assert_eq!(
        wakes_rows, 3,
        "needs_plan:MS-1, verified:MS-1 and needs_plan:MS-2"
    );
}

/// A goal that a person drafted and approved while no main agent existed owes main its first plan; the next daemon start tells the main agent that exists then, once.
#[tokio::test]
async fn a_restart_wakes_a_main_that_did_not_exist_when_the_goal_needed_it() {
    let mut h = Harness::start().await;
    let draft = json!({"request_key": "draft", "expected_goal_version": 0, "draft": outline()});
    let (status, body) = h.http(Method::POST, GOALS, Some(&draft), HUMAN).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    for (path, request) in [
        (
            "submit",
            json!({"request_key": "submit", "expected_human": HUMAN}),
        ),
        (
            "decision",
            json!({"request_key": "approve", "action": "approve", "expected_human": HUMAN}),
        ),
    ] {
        let (status, body) = h
            .http(
                Method::POST,
                &format!("{GOAL}/versions/1/{path}"),
                Some(&request),
                HUMAN,
            )
            .await;
        assert_eq!(status, StatusCode::OK, "{path}: {body}");
    }
    h.connect_tagged(MAIN, &["main"]).await;
    assert_eq!(goal_messages(&h).await, 0);

    h.restart().await;
    let wakes = progress_wakes(&h).await;
    assert_eq!(wakes.len(), 1, "{wakes:?}");
    assert!(
        wakes[0].contains("Main must prepare a plan for MS-1."),
        "{wakes:?}"
    );
    h.restart().await;
    assert_eq!(progress_wakes(&h).await, wakes);
}

/// Under supervision the approval with its grant is main's planning wake for MS-1: it is recorded, so a restart, whose start serves the messages a stopped main owes, adds no second wake.
#[tokio::test]
async fn a_supervised_main_keeps_one_planning_wake_across_a_restart() {
    let fake = FakeClaude::new("result");
    let mut h = bounded(&fake).await;
    let told = goal_messages(&h).await;
    assert!(told >= 1, "the approval tells main");
    let rows: Vec<String> = sqlx::query_scalar("SELECT subject FROM goal_wakes")
        .fetch_all(h.handle.store.read())
        .await
        .unwrap();
    assert_eq!(rows, ["needs_plan:MS-1"]);
    h.restart().await;
    assert_eq!(goal_messages(&h).await, told);
    assert!(progress_wakes(&h).await.is_empty());
}
