#![cfg(test)]

use std::time::Duration;

use axum::http::{Method, StatusCode};
use serde_json::{Value, json};

use crate::common::acceptance::{HUMAN, Harness};
use crate::common::invariants::assert_consistent;
use crate::delegation_support::{
    BASE, MAIN, approve, approve_and_grant, attest, bounded, first_plan, graph, hours_from_now,
    newest_evidence, outline, plan, reasons, replan, revision, revoke, submit,
    supervised_with_areas, task, terms,
};
use crate::workers_support::FakeClaude;

fn human(key: &str) -> Value {
    let mut task = task(key, "frontend");
    task["kind"] = json!("human");
    task
}

/// A retry of the latest failed evidence of `saved`, with the corrective human task `key`.
fn retry(key: &str, revision: u32, evidence: u64) -> Value {
    let mut change = replan(
        key,
        revision,
        json!([{"op": "retry", "task": key, "criterion": "saved", "evidence": evidence}]),
        json!([human(key)]),
    );
    change["criteria"] = json!(["saved"]);
    change
}

/// A split of T-1 into one child of the frontend area.
fn split_store(name: &str, model: Option<&str>) -> Value {
    let mut child = task(&format!("{name}-part"), "frontend");
    child["parent"] = json!("T-1");
    if let Some(model) = model {
        child["model"] = json!(model);
    }
    let key = child["key"].clone();
    replan(
        name,
        1,
        json!([{"op": "split", "task": "T-1", "into": [key]}]),
        json!([child]),
    )
}

/// The terms allow one retry of each failure: the first retry of `saved` is published, the second waits for a person.
#[tokio::test]
async fn acceptance_104_the_retry_limit_stages_the_next_retry() {
    let fake = FakeClaude::new("result");
    let h = bounded(&fake).await;
    let first = h
        .call(
            MAIN,
            "create_task_plan",
            plan("check", 0, json!([human("check")])),
        )
        .await;
    assert_eq!(first["route"], "delegated", "{first}");
    h.call(MAIN, "complete_task", json!({"id": "T-1"})).await;
    let failed = attest(&h, MAIN, "saved", false, "lost-1").await;
    let evidence = newest_evidence(&failed, "saved");
    let fixed = h
        .call(MAIN, "propose_replan", retry("fix", 1, evidence))
        .await;
    assert_eq!(fixed["state"], "published", "{fixed}");
    assert_eq!(fixed["route"], "delegated");
    assert_eq!(fixed["tasks"], json!([{"key": "fix", "id": "T-2"}]));
    h.call(MAIN, "complete_task", json!({"id": "T-2"})).await;
    let again = attest(&h, MAIN, "saved", false, "lost-2").await;
    let before = graph(&h, MAIN).await;
    let second = h
        .call(
            MAIN,
            "propose_replan",
            retry("fix-again", 2, newest_evidence(&again, "saved")),
        )
        .await;
    assert_eq!(second["state"], "awaiting_approval", "{second}");
    assert_eq!(reasons(&second), ["retry_limit"]);
    assert_eq!(graph(&h, MAIN).await, before);
    assert_eq!(revision(&h).await, 2);

    // Newer evidence arrives before the person decides, so the staged retry no longer answers the latest failure.
    attest(&h, MAIN, "saved", false, "lost-3").await;
    let error = decide(&h, "fix-again").await;
    assert_eq!(error["code"], "goal_evidence_stale", "{error}");
    assert_eq!(error["details"]["hint"], RETURN);
    assert_eq!(graph(&h, MAIN).await, before);
    assert_eq!(revision(&h).await, 2);
    assert_consistent(&h.project).await;
}

/// The step a person gets when the work a staged change names changed after main staged it.
const RETURN: &str = "request changes; the milestone's work changed after main staged this change";

/// A person approves version 1 of the staged change `name`, which is refused with 409; gives the error.
async fn decide(h: &Harness, name: &str) -> Value {
    let (status, error) = h
        .http(
            Method::POST,
            &format!("{BASE}/main/plans/{name}/versions/1/decision"),
            Some(&json!({"action": "approve_and_publish", "expected_human": HUMAN})),
            HUMAN,
        )
        .await;
    assert_eq!(status, StatusCode::CONFLICT, "{error}");
    error["error"].clone()
}

/// An order that serves a criterion of the next milestone, so it waits for a person.
fn staged_order(name: &str, task: &str, after: &str) -> Value {
    let mut order = replan(
        name,
        1,
        json!([{"op": "order", "task": task, "after": after}]),
        json!([]),
    );
    order["criteria"] = json!(["synced"]);
    order
}

/// A staged change whose target was archived, or whose edge someone added, after staging is refused when a person approves it, with the person's step.
#[tokio::test]
async fn acceptance_104_a_change_of_work_after_staging_refuses_the_approval() {
    let fake = FakeClaude::new("result");
    let h = bounded(&fake).await;
    first_plan(&h).await;
    for (name, task, after) in [("archived", "T-3", "T-2"), ("existing", "T-3", "T-1")] {
        let staged = h
            .call(MAIN, "propose_replan", staged_order(name, task, after))
            .await;
        assert_eq!(staged["state"], "awaiting_approval", "{staged}");
        assert_eq!(reasons(&staged), ["criterion_outside_milestone"]);
    }
    h.call("frontend", "archive_task", json!({"id": "T-2"}))
        .await;
    h.call(
        "backend",
        "add_dependency",
        json!({"task": "T-3", "needs": "T-1"}),
    )
    .await;
    let before = graph(&h, MAIN).await;
    let archived = decide(&h, "archived").await;
    assert_eq!(archived["code"], "task_closed", "{archived}");
    assert_eq!(archived["details"]["hint"], RETURN);
    let existing = decide(&h, "existing").await;
    assert_eq!(existing["code"], "dependency_exists", "{existing}");
    assert_eq!(existing["details"]["hint"], RETURN);
    assert_eq!(graph(&h, MAIN).await, before);
    assert_eq!(revision(&h).await, 1);
    assert_consistent(&h.project).await;
}

/// After the delegation expires, a split waits for a person, and the published tasks and the lead's claim stay as they were.
#[tokio::test]
async fn acceptance_104_expiry_stops_delegated_writes_and_keeps_the_work() {
    let fake = FakeClaude::new("result");
    let h = supervised_with_areas(&fake).await;
    let mut expiring = terms();
    expiring["expires_at"] = json!(hours_from_now(&h, 1));
    submit(&h, MAIN, 1, outline(expiring)).await;
    approve_and_grant(&h, 1).await;
    first_plan(&h).await;
    h.call("frontend", "claim_task", json!({"id": "T-1"})).await;
    h.project
        .clock()
        .advance(Duration::from_secs(2 * 3600))
        .unwrap();
    let before = graph(&h, MAIN).await;
    let claimed = h.call(MAIN, "get_task", json!({"id": "T-1"})).await;
    let split = replan(
        "split-editor",
        1,
        json!([{"op": "split", "task": "T-2", "into": ["ui"]}]),
        json!([{
            "key": "ui", "title": "Build ui", "description": "Implement the ui part.",
            "labels": Harness::work_labels_of("frontend"), "parent": "T-2", "needs": ["T-1"]
        }]),
    );
    let staged = h.call(MAIN, "propose_replan", split).await;
    assert_eq!(staged["state"], "awaiting_approval", "{staged}");
    assert_eq!(staged["route"], "human");
    assert!(staged.get("escalations").is_none(), "{staged}");
    assert_eq!(graph(&h, MAIN).await, before);
    assert_eq!(
        h.call(MAIN, "get_task", json!({"id": "T-1"})).await,
        claimed
    );
    assert_eq!(revision(&h).await, 1);
    assert_consistent(&h.project).await;
}

/// After a person withdraws the delegation, personal main needs the user's words again, and nothing it published changes.
#[tokio::test]
async fn acceptance_104_a_withdrawal_stops_delegated_writes_and_keeps_the_work() {
    let mut h = Harness::start().await;
    h.connect_tagged(MAIN, &["main"]).await;
    submit(&h, MAIN, 1, outline(terms())).await;
    approve_and_grant(&h, 1).await;
    first_plan(&h).await;
    h.call("frontend", "claim_task", json!({"id": "T-1"})).await;
    revoke(&h, 1).await;
    let before = graph(&h, MAIN).await;
    let order = replan(
        "order-api",
        1,
        json!([{"op": "order", "task": "T-3", "after": "T-2"}]),
        json!([]),
    );
    let refused = h.refused(MAIN, "propose_replan", order).await;
    assert_eq!(refused["code"], "delegation_inactive", "{refused}");
    assert_eq!(refused["details"]["standing"], "revoked");
    assert!(
        refused["hint"]
            .as_str()
            .unwrap()
            .starts_with("the delegation is withdrawn or expired"),
        "{refused}"
    );
    assert_eq!(graph(&h, MAIN).await, before);
    assert_eq!(revision(&h).await, 1);
    assert_consistent(&h.project).await;
}

/// A started target is refused on the delegated route and again when a person approves a change staged before the claim.
#[tokio::test]
async fn acceptance_104_a_split_of_a_claimed_task_is_refused_on_both_routes() {
    let fake = FakeClaude::new("result");
    let h = bounded(&fake).await;
    first_plan(&h).await;
    let staged = h
        .call(MAIN, "propose_replan", split_store("tuned", Some("opus")))
        .await;
    assert_eq!(staged["state"], "awaiting_approval", "{staged}");
    assert_eq!(reasons(&staged), ["model_not_permitted"]);
    h.call("frontend", "claim_task", json!({"id": "T-1"})).await;
    let before = graph(&h, MAIN).await;
    let refused = h
        .refused(MAIN, "propose_replan", split_store("plain", None))
        .await;
    assert_eq!(refused["code"], "amendment_target_started", "{refused}");
    assert_eq!(
        refused["hint"],
        "ask the area lead to finish or stop the work; use back_to_todo with the user's words; then prepare again"
    );
    assert_eq!(refused["details"]["task"], "T-1");
    let (status, error) = h
        .http(
            Method::POST,
            &format!("{BASE}/main/plans/tuned/versions/1/decision"),
            Some(&json!({"action": "approve_and_publish", "expected_human": HUMAN})),
            HUMAN,
        )
        .await;
    assert_eq!(status, StatusCode::CONFLICT, "{error}");
    assert_eq!(error["error"]["code"], "amendment_target_started");
    assert_eq!(
        error["error"]["details"]["hint"],
        "request changes; the target task has started"
    );
    assert_eq!(graph(&h, MAIN).await, before);
    assert_eq!(revision(&h).await, 1);
    assert_consistent(&h.project).await;
}

/// Approving a newer version ends the delegation of the old one: the old version cannot be planned, and the new one is planned plan by plan.
#[tokio::test]
async fn acceptance_104_a_newer_approved_version_ends_the_old_delegation() {
    let fake = FakeClaude::new("result");
    let h = bounded(&fake).await;
    first_plan(&h).await;
    let mut plain = outline(json!(null));
    plain.as_object_mut().unwrap().remove("delegation");
    plain["constraints"] = json!(["Encrypt pending edits."]);
    submit(&h, MAIN, 2, plain).await;
    approve(&h, 2).await;
    let order = replan(
        "order-api",
        1,
        json!([{"op": "order", "task": "T-3", "after": "T-1"}]),
        json!([]),
    );
    let refused = h.refused(MAIN, "propose_replan", order.clone()).await;
    assert_eq!(refused["code"], "goal_not_approved", "{refused}");
    let mut current = order;
    current["expected_goal_version"] = json!(2);
    let staged = h.call(MAIN, "propose_replan", current).await;
    assert_eq!(staged["state"], "awaiting_approval", "{staged}");
    assert!(staged.get("escalations").is_none(), "{staged}");
    assert_eq!(revision(&h).await, 1);
    assert_consistent(&h.project).await;
}
