#![cfg(test)]

use axum::http::{Method, StatusCode};
use fold_core::{GoalId, Timestamp};
use serde_json::{Value, json};

use crate::common::acceptance::{HUMAN, Harness};
use crate::supervised_main::{connect_main, supervised};
use crate::workers_support::FakeClaude;

pub(crate) const MAIN: &str = "main";

pub(crate) const BASE: &str = "/api/v1/projects/demo";
pub(crate) const GOAL: &str = "/api/v1/projects/demo/goals/G-1";

/// Terms over both work areas: every operation, proposal and human tasks, no model override, a human review mark on each task of the backend area, and one retry of each failure.
pub(crate) fn terms() -> Value {
    json!({
        "operations": ["publish", "split", "order", "add_prerequisite", "retry"],
        "areas": ["frontend-work", "backend-work"],
        "kinds": ["proposal", "human"],
        "human_review_areas": ["backend-work"],
        "allow_main_approves": false,
        "limits": {"max_tasks_per_revision": 4, "max_revisions": 10, "max_retries": 1}
    })
}

/// An offline editor goal: `local` (MS-1) serves a person's check and a flow, `share` (MS-2) needs it.
pub(crate) fn outline(delegation: Value) -> Value {
    json!({
        "outcome": "Keep an offline edit and send it once.",
        "rationale": "Work through network outages.", "constraints": [], "exclusions": [],
        "criteria": [
            {"key": "saved", "required": true, "proof": "human", "expect": "The edit survives a restart", "target": "offline editor"},
            {"key": "recover", "required": true, "proof": "flow", "expect": "Recover the edit after a crash", "target": "offline editor"},
            {"key": "synced", "required": true, "proof": "human", "expect": "The server gets the edit once", "target": "sync"}
        ],
        "milestones": [
            {"key": "local", "outcome": "Save offline", "criteria": ["saved", "recover"], "needs": []},
            {"key": "share", "outcome": "Sync on reconnect", "criteria": ["synced"], "needs": ["local"]}
        ],
        "delegation": delegation
    })
}

/// `agent` drafts and submits version `version` of G-1 with `draft`.
pub(crate) async fn submit(h: &Harness, agent: &str, version: u32, draft: Value) {
    let mut request = json!({
        "request_key": format!("draft-{version}"), "expected_goal_version": version - 1, "draft": draft
    });
    if version > 1 {
        request["goal"] = json!("G-1");
    }
    h.call(agent, "draft_goal", request).await;
    h.call(
        agent,
        "submit_goal",
        json!({"goal": "G-1", "expected_goal_version": version, "request_key": format!("submit-{version}")}),
    )
    .await;
}

/// A person approves version `version` of G-1, which proposes no delegation terms, in Goals.
pub(crate) async fn approve(h: &Harness, version: u32) {
    let (status, goal) = h
        .http(
            Method::POST,
            &format!("{GOAL}/versions/{version}/decision"),
            Some(&json!({"action": "approve", "request_key": format!("approve-{version}")})),
            HUMAN,
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{goal}");
    assert_eq!(goal["summary"]["review"]["active_version"], version);
}

/// The digest of the terms version `version` of G-1 proposes.
pub(crate) async fn digest(h: &Harness, version: u32) -> String {
    let mut conn = h.handle.store.read().acquire().await.unwrap();
    fold_store::tasks::goals::delegation(&mut conn, goal(), version)
        .await
        .unwrap()
        .expect("the version proposes terms")
        .digest
}

fn goal() -> GoalId {
    "G-1".parse().unwrap()
}

/// A person approves version `version` of G-1 in Goals with the exact terms it proposes, which grants them; gives the digest.
pub(crate) async fn approve_and_grant(h: &Harness, version: u32) -> String {
    let digest = digest(h, version).await;
    let (status, goal) = h
        .http(
            Method::POST,
            &format!("{GOAL}/versions/{version}/decision"),
            Some(&json!({
                "action": "approve_with_delegation", "delegation_digest": digest,
                "request_key": format!("approve-{version}")
            })),
            HUMAN,
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{goal}");
    assert_eq!(goal["summary"]["review"]["active_version"], version);
    assert_eq!(goal["delegation"]["standing"], "granted", "{goal}");
    digest
}

/// A person withdraws the delegation of version `version` of G-1.
pub(crate) async fn revoke(h: &Harness, version: u32) {
    let now = h.project.now();
    h.handle
        .store
        .write(async |tx| {
            fold_store::tasks::goals::revoke(
                tx,
                goal(),
                version,
                "human:ana",
                "Stop delegated planning.",
                now,
            )
            .await
        })
        .await
        .unwrap_or_else(|error: fold_store::StoreError| panic!("{error}"));
}

/// The clock's time `hours` from now, in UTC milliseconds.
pub(crate) fn hours_from_now(h: &Harness, hours: i64) -> i64 {
    let now: Timestamp = h.project.now();
    now.as_millis() + hours * 3_600_000
}

/// A task of the area of `lead`, `frontend` or `backend`.
pub(crate) fn task(key: &str, lead: &str) -> Value {
    json!({
        "key": key, "title": format!("Build {key}"), "description": format!("Implement the {key} part."),
        "labels": Harness::work_labels_of(lead)
    })
}

/// A milestone plan of MS-1 of G-1 v1 at `revision`.
pub(crate) fn plan(name: &str, revision: u32, tasks: Value) -> Value {
    json!({
        "candidate": {
            "name": name, "summary": format!("Implement {name}"), "request_key": name, "expected_version": 0,
            "scope": {"goal": "G-1", "goal_version": 1, "milestone": "MS-1", "expected_plan_revision": revision}
        },
        "tasks": tasks
    })
}

/// A change of MS-1 of G-1 v1 at `revision`.
pub(crate) fn replan(name: &str, revision: u32, operations: Value, tasks: Value) -> Value {
    json!({
        "goal": "G-1", "expected_goal_version": 1, "milestone": "MS-1", "expected_plan_revision": revision,
        "name": name, "expected_version": 0, "request_key": name,
        "summary": format!("Change {name}"), "reason": format!("The milestone needs {name}."),
        "operations": operations, "tasks": tasks
    })
}

/// The milestone's published revision.
pub(crate) async fn revision(h: &Harness) -> u64 {
    let (status, history) = h
        .http(
            Method::GET,
            &format!("{BASE}/milestones/MS-1/plans"),
            None,
            HUMAN,
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{history}");
    history["revision"].as_u64().unwrap()
}

/// The frozen plan as a person reads it.
pub(crate) async fn read_plan(h: &Harness, name: &str, version: u32) -> Value {
    let (status, plan) = h
        .http(
            Method::GET,
            &format!("{BASE}/main/plans/{name}/versions/{version}"),
            None,
            HUMAN,
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{plan}");
    plan
}

/// Every task of the graph, Done ones included.
pub(crate) async fn graph(h: &Harness, agent: &str) -> Value {
    h.call(agent, "get_task_graph", json!({"include_done": true}))
        .await["tasks"]
        .take()
}

/// The reasons of the escalations of a staged answer.
pub(crate) fn reasons(answer: &Value) -> Vec<String> {
    answer["escalations"]
        .as_array()
        .map(|items| {
            items
                .iter()
                .map(|item| item["reason"].as_str().unwrap().to_owned())
                .collect()
        })
        .unwrap_or_default()
}

/// A person records a verdict on the human criterion `key` of G-1 v1 at the current head; gives the progress.
pub(crate) async fn attest(
    h: &Harness,
    agent: &str,
    key: &str,
    passed: bool,
    request_key: &str,
) -> Value {
    let progress = h
        .call(agent, "get_goal_progress", json!({"goal": "G-1"}))
        .await;
    let criterion = progress["criteria"]
        .as_array()
        .unwrap()
        .iter()
        .find(|c| c["key"] == key)
        .unwrap()
        .clone();
    let (status, body) = h
        .http(
            Method::POST,
            &format!("{GOAL}/criteria/{key}/evidence"),
            Some(&json!({
                "expected_goal_version": 1, "expected_human": HUMAN, "request_key": request_key,
                "expected_scope": criterion["scope"], "revision": progress["head"], "passed": passed,
                "note": if passed { "The edit came back after a restart." } else { "The edit was lost on restart." }
            })),
            HUMAN,
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    body
}

/// The number of the newest evidence of `key` in a progress answer.
pub(crate) fn newest_evidence(progress: &Value, key: &str) -> u64 {
    progress["criteria"]
        .as_array()
        .unwrap()
        .iter()
        .find(|c| c["key"] == key)
        .unwrap()["history"][0]["number"]
        .as_u64()
        .unwrap()
}

/// A supervised project whose goal G-1 v1 a person approved with the delegation of [`terms`], and areas for both work leads.
pub(crate) async fn bounded(fake: &FakeClaude) -> Harness {
    let h = supervised_with_areas(fake).await;
    submit(&h, MAIN, 1, outline(terms())).await;
    approve_and_grant(&h, 1).await;
    h
}

/// A supervised project with areas for both work leads and main connected, before any goal.
pub(crate) async fn supervised_with_areas(fake: &FakeClaude) -> Harness {
    let mut h = supervised(fake).await;
    connect_main(&mut h, fake).await;
    h.lead_area("frontend").await;
    h.lead_area("backend").await;
    h
}

/// `store` and `editor` in the frontend area, `editor` after `store`, and `api` in the backend area with the human review mark its area requires.
pub(crate) fn first_tasks() -> Value {
    let mut editor = task("editor", "frontend");
    editor["needs"] = json!(["store"]);
    let mut api = task("api", "backend");
    api["human_review"] = json!({"reason": "Check the API contract"});
    json!([task("store", "frontend"), editor, api])
}

/// Publishes [`first_tasks`] as the first plan of MS-1 under the delegation: T-1 store, T-2 editor, T-3 api.
pub(crate) async fn first_plan(h: &Harness) -> Value {
    let mut first = plan("offline", 0, first_tasks());
    first["candidate"]["criteria"] = json!(["saved"]);
    let published = h.call(MAIN, "create_task_plan", first).await;
    assert_eq!(published["state"], "published", "{published}");
    assert_eq!(published["route"], "delegated");
    assert_eq!(
        published["tasks"],
        json!([{"key": "store", "id": "T-1"}, {"key": "editor", "id": "T-2"}, {"key": "api", "id": "T-3"}])
    );
    published
}
