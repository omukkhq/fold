#![cfg(test)]

use axum::body::Body;
use axum::http::{Method, Request, StatusCode};
use fold_core::WorkerState;
use fold_daemon::http::host::CLIENT_HEADER;
use fold_daemon::http::socket_router;
use http_body_util::BodyExt;
use serde_json::{Value, json};
use tower::ServiceExt;

use crate::common::acceptance::Harness;
use crate::worker_resume::{MAIN, TASK_WORKER, task_worker_for, until_state};
use crate::workers_support::FakeClaude;

const URL: &str = "/api/v1/projects/demo/requests/RQ-1";

fn card() -> Value {
    json!([{"key": "c1", "title": "Index the board query", "description": "Add the index.\n\n**Acceptance**: a test shows it."}])
}

/// `can_decide` of `RQ-1` as `human` reads it.
async fn can_decide(h: &Harness, human: &str) -> bool {
    let (status, view) = h.http(Method::GET, URL, None, human).await;
    assert_eq!(status, StatusCode::OK, "{view}");
    view["can_decide"].as_bool().unwrap()
}

/// `can_decide` of `RQ-1` for a read over the socket that names no human.
async fn can_decide_unnamed(h: &Harness) -> bool {
    let request = Request::builder()
        .header(CLIENT_HEADER, "test")
        .method(Method::GET)
        .uri(URL)
        .body(Body::empty())
        .unwrap();
    let response = socket_router(h.state.clone())
        .oneshot(request)
        .await
        .unwrap();
    assert_eq!(response.status(), StatusCode::OK);
    let bytes = response.into_body().collect().await.unwrap().to_bytes();
    let view: Value = serde_json::from_slice(&bytes).unwrap();
    view["can_decide"].as_bool().unwrap()
}

#[tokio::test]
async fn a_human_requester_decides_while_the_request_is_open() {
    let h = Harness::start_without_leads().await;
    h.make_main("backend").await;
    let (status, created) = h
        .create_request_form(&[("body", None, None, b"The board is slow.")], Some("ana"))
        .await;
    assert_eq!(status, StatusCode::CREATED, "{created}");
    assert_eq!(
        created["can_decide"], true,
        "the requester may close before a draft"
    );
    assert!(can_decide(&h, "ana").await, "open, no draft yet");
    assert!(
        !can_decide(&h, "tanim").await,
        "another human, no draft yet"
    );

    h.call(
        "backend",
        "claim_request",
        json!({"id": "RQ-1", "kind": "feature", "title": "Faster board"}),
    )
    .await;
    assert!(can_decide(&h, "ana").await, "drafting");
    h.call(
        "backend",
        "submit_request_draft",
        json!({"id": "RQ-1", "cards": card()}),
    )
    .await;
    assert!(
        can_decide(&h, "ana").await,
        "the requester's own draft_ready request"
    );
    assert!(
        !can_decide(&h, "tanim").await,
        "another human while the requester is a human"
    );
    assert!(!can_decide_unnamed(&h).await, "a read that names no human");

    let (status, changes) = h
        .http(
            Method::POST,
            &format!("{URL}/changes"),
            Some(&json!({"version": 1, "comment": "Also the list."})),
            "ana",
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{changes}");
    assert_eq!(
        changes["can_decide"], true,
        "the requester may still edit or close while the drafter works"
    );
    assert!(
        !can_decide(&h, "tanim").await,
        "another human, changes_requested"
    );

    h.call(
        "backend",
        "submit_request_draft",
        json!({"id": "RQ-1", "cards": card()}),
    )
    .await;
    assert!(can_decide(&h, "ana").await);
    let (status, approved) = h
        .http(
            Method::POST,
            &format!("{URL}/approve"),
            Some(&json!({"expected_version": 2})),
            "ana",
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{approved}");
    assert_eq!(approved["can_decide"], false);
    assert!(!can_decide(&h, "ana").await, "an approved request");
}

#[tokio::test]
async fn a_closed_request_cannot_be_decided() {
    let h = Harness::start_without_leads().await;
    h.make_main("backend").await;
    h.create_request_form(&[("body", None, None, b"The board is slow.")], Some("ana"))
        .await;
    h.call(
        "backend",
        "claim_request",
        json!({"id": "RQ-1", "kind": "feature", "title": "Faster board"}),
    )
    .await;
    h.call(
        "backend",
        "submit_request_draft",
        json!({"id": "RQ-1", "cards": card()}),
    )
    .await;
    assert!(can_decide(&h, "ana").await);
    let (status, closed) = h
        .http(
            Method::POST,
            &format!("{URL}/close"),
            Some(&json!({"reason": "Not needed."})),
            "ana",
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{closed}");
    assert_eq!(closed["can_decide"], false);
    assert!(!can_decide(&h, "ana").await);
}

/// The task worker's request `RQ-1`, drafted by the main agent as v1.
async fn drafted_by_main(h: &Harness) {
    h.call(
        TASK_WORKER,
        "create_request",
        json!({"body": "The report needs a chart."}),
    )
    .await;
    h.call(
        MAIN,
        "claim_request",
        json!({"id": "RQ-1", "kind": "feature", "title": "Chart of the report"}),
    )
    .await;
    h.call(
        MAIN,
        "submit_request_draft",
        json!({"id": "RQ-1", "cards": card()}),
    )
    .await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_human_decides_for_an_agent_requester_once_it_has_ended() {
    let fake = FakeClaude::new("result");
    let mut h = task_worker_for(&fake, &["Add the report table"], WorkerState::Idle).await;
    drafted_by_main(&h).await;
    assert!(!can_decide(&h, "tanim").await, "the requester still runs");

    h.disconnect(TASK_WORKER).await;
    h.call("web-lead", "stop_worker", json!({"name": TASK_WORKER}))
        .await;
    until_state(&h, TASK_WORKER, WorkerState::Stopped).await;
    assert!(can_decide(&h, "tanim").await, "the requester has ended");
    assert!(!can_decide_unnamed(&h).await);

    let (status, closed) = h
        .http(
            Method::POST,
            &format!("{URL}/close"),
            Some(&json!({"reason": "Not needed."})),
            "tanim",
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{closed}");
    assert_eq!(closed["can_decide"], false);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_parked_requester_keeps_the_decision_from_another_human() {
    let fake = FakeClaude::new("result");
    let mut h = task_worker_for(&fake, &["Add the report table"], WorkerState::Idle).await;
    drafted_by_main(&h).await;
    h.call(
        "web-lead",
        "stop_worker",
        json!({"name": TASK_WORKER, "wait_for": "my go after the design review"}),
    )
    .await;
    until_state(&h, TASK_WORKER, WorkerState::Stopped).await;
    h.disconnect(TASK_WORKER).await;
    assert!(
        !can_decide(&h, "tanim").await,
        "the park speaks for the requester"
    );

    h.call("web-lead", "stop_worker", json!({"name": TASK_WORKER}))
        .await;
    assert!(can_decide(&h, "tanim").await, "the park has ended");
}
