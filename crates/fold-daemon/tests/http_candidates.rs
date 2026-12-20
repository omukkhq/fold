#![cfg(test)]

use axum::body::Body;
use axum::http::{Method, Request, StatusCode};
use fold_daemon::http::{host::CLIENT_HEADER, router, socket_router};
use serde_json::{Value, json};
use tower::ServiceExt;

use crate::common::acceptance::{HUMAN, Harness};
use crate::supervised_main::{connect_main, supervised};
use crate::workers_support::FakeClaude;

const PLANS: &str = "/api/v1/projects/demo/main/plans";
const MILESTONE: &str = "/api/v1/projects/demo/milestones/MS-1/plans";
const GOALS: &str = "/api/v1/projects/demo/goals";

async fn get(h: &Harness, path: &str) -> Value {
    let (status, body) = h.http(Method::GET, path, None, HUMAN).await;
    assert_eq!(status, StatusCode::OK, "{path}: {body}");
    body
}

async fn post(h: &Harness, path: &str, body: Value) -> Value {
    let (status, answer) = h.http(Method::POST, path, Some(&body), HUMAN).await;
    assert_eq!(status, StatusCode::OK, "{path}: {answer}");
    answer
}

async fn approve_goal(h: &Harness) {
    post(h, GOALS, json!({
        "request_key": "offline", "expected_goal_version": 0,
        "draft": {
            "outcome": "Edit offline", "rationale": "Protect work", "constraints": [], "exclusions": [],
            "criteria": [{"key":"C1", "required":true, "proof":"check", "expect":"Recover edits", "target":"disk"}],
            "milestones": [{"key":"save", "outcome":"Save edits", "criteria":["C1"], "needs":[]}]
        }
    })).await;
    let version = format!("{GOALS}/G-1/versions/1");
    post(
        h,
        &format!("{version}/submit"),
        json!({"request_key":"submit"}),
    )
    .await;
    post(
        h,
        &format!("{version}/decision"),
        json!({"request_key":"activate", "action":"approve"}),
    )
    .await;
}

async fn stage(
    h: &Harness,
    name: &str,
    expected_version: u32,
    scope: Option<&Value>,
    thread: Option<&Value>,
) -> Value {
    let title = if expected_version == 0 {
        "Persist edits"
    } else {
        "Persist and sync edits"
    };
    let staged = h.call("main", "create_task_plan", json!({
        "candidate": {
            "name": name, "summary": format!("Save edits in {name}"), "scope": scope, "thread": thread,
            "expected_version": expected_version, "request_key": format!("{name}-{expected_version}")
        },
        "tasks": [{
            "key": "disk", "title": title, "description": "Recover pending edits",
            "human_review": {"reviewer": HUMAN, "reason": "Check storage"},
            "hold": {"reason": "Confirm the disk limit"}, "model": "opus",
            "checklist": [{"text":"Restart", "checklist":"Recovery"}]
        }]
    })).await;
    assert_eq!(staged["state"], "awaiting_approval", "{staged}");
    assert_eq!(staged["version"], expected_version + 1);
    staged
}

#[tokio::test]
async fn milestone_publication_links_the_exact_frozen_plan_to_the_original_human_receipt() {
    let fake = FakeClaude::new("result");
    let mut h = supervised(&fake).await;
    approve_goal(&h).await;
    let scope =
        json!({"goal":"G-1", "goal_version":1, "milestone":"MS-1", "expected_plan_revision":0});
    connect_main(&mut h, &fake).await;
    stage(&h, "offline", 0, Some(&scope), None).await;
    stage(&h, "sync", 0, None, None).await;
    let path = format!("{PLANS}/offline/versions/1");
    let detail = get(&h, &path).await;
    let summary = &detail["summary"];
    assert!(summary["created_at"].is_i64());
    assert!(
        summary["thread"]
            .as_str()
            .is_some_and(|id| id.parse::<fold_core::MessageId>().is_ok())
    );
    assert_eq!(
        summary,
        &json!({
            "name":"offline", "version":1, "latest_version":1, "summary":"Save edits in offline",
            "author":"main", "created_at":summary["created_at"], "source_draft":null,
            "scope":scope, "thread":summary["thread"], "review_all":false, "decision":null,
            "kind":"plan", "reason":null, "criteria":[], "operations":[], "route":"human",
            "exposure":{"providers":[], "payers":[], "spend_micro_usd":null, "external_resources":[]},
            "beyond_delegation":false
        })
    );
    assert_eq!(
        detail["tasks"],
        json!([{
            "key":"disk", "title":"Persist edits", "description":"Recover pending edits", "kind":"proposal",
            "labels":[], "needs":[], "parent":null, "reviewer":HUMAN, "review_reason":"Check storage",
            "hold":"Confirm the disk limit", "model":"opus", "area":null,
            "checklist":[{"text":"Restart", "checklist":"Recovery"}], "main_approves":false, "feature":false
        }])
    );
    assert_eq!(
        get(&h, MILESTONE).await,
        json!({"revision":0, "plans":[summary]})
    );
    let pending = format!("{PLANS}?pending_only=true&limit=1");
    assert_eq!(
        get(&h, &pending).await,
        json!({"plans":[summary], "next":"offline"})
    );
    let last = get(&h, &format!("{pending}&after=offline")).await;
    assert_eq!(last["plans"][0]["name"], "sync");
    assert!(last["next"].is_null());

    let decision = format!("{path}/decision");
    let approve = json!({"action":"approve_and_publish", "expected_human":HUMAN});
    for app in [router(h.state.clone()), socket_router(h.state.clone())] {
        let request = Request::post(&decision)
            .header(CLIENT_HEADER, "test")
            .header("content-type", "application/json")
            .body(Body::from(approve.to_string()))
            .unwrap();
        let response = app.oneshot(request).await.unwrap();
        assert_eq!(response.status(), StatusCode::UNAUTHORIZED);
    }
    let (status, error) = h.http(Method::POST, &decision, Some(&approve), "bea").await;
    assert_eq!(status, StatusCode::UNAUTHORIZED, "{error}");
    assert_eq!(error["error"]["code"], "auth_required");
    let published = post(&h, &decision, approve).await;
    let receipt = &published["summary"]["decision"];
    assert!(receipt["at"].is_i64());
    assert_eq!(
        receipt,
        &json!({
            "action":"approve_and_publish", "actor":"human:ana", "at":receipt["at"], "reason":null,
            "tasks":[{"key":"disk", "id":"T-1"}], "delegation_digest":null
        })
    );
    assert_eq!(published["tasks"], detail["tasks"]);
    assert_eq!(get(&h, &path).await, published);
    assert_eq!(
        get(&h, MILESTONE).await,
        json!({"revision":1, "plans":[published["summary"]]})
    );
    assert_eq!(get(&h, &pending).await, last);
    let (status, retry) = h
        .http(
            Method::POST,
            &decision,
            Some(&json!({"action":"approve_and_publish"})),
            "bea",
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{retry}");
    assert_eq!(retry, published);
    let (status, error) = h
        .socket(
            Method::POST,
            &decision,
            Some(&json!({"action":"request_changes", "reason":"wait"})),
        )
        .await;
    assert_eq!(status, StatusCode::CONFLICT, "{error}");
    assert_eq!(error["error"]["code"], "plan_decision_conflict");
    h.stop().await;
}

#[tokio::test]
async fn the_return_names_one_version_and_neither_stale_nor_malformed_requests_can_publish() {
    let fake = FakeClaude::new("result");
    let mut h = supervised(&fake).await;
    connect_main(&mut h, &fake).await;
    let staged = stage(&h, "save", 0, None, None).await;
    let thread = &staged["thread"];
    let chat = format!("/api/v1/projects/demo/threads/{}", thread.as_str().unwrap());
    assert_eq!(get(&h, &chat).await["messages"][0]["sender"], "main");
    let (status, reply) = h
        .http(
            Method::POST,
            "/api/v1/projects/demo/feedback",
            Some(&json!({"body":"Looks good", "reply_to":thread})),
            HUMAN,
        )
        .await;
    assert_eq!(status, StatusCode::CREATED, "{reply}");
    assert_eq!(&reply["thread"], thread);
    let recipients = reply["recipients"].as_array().unwrap();
    assert_eq!(recipients.len(), 1);
    assert_eq!(recipients[0]["name"], "main");
    let replacement = stage(&h, "save", 1, None, Some(thread)).await;
    assert_eq!(&replacement["thread"], thread);
    let versions = format!("{PLANS}/save/versions");
    let old = get(&h, &format!("{versions}/1")).await;
    assert_eq!(old["summary"]["latest_version"], 2);
    assert!(old["summary"]["decision"].is_null());
    assert_eq!(old["tasks"][0]["title"], "Persist edits");
    let (status, error) = h
        .socket(
            Method::POST,
            &format!("{versions}/1/decision"),
            Some(&json!({"action":"approve_and_publish"})),
        )
        .await;
    assert_eq!(status, StatusCode::CONFLICT, "{error}");
    assert_eq!(error["error"]["code"], "plan_version_stale");
    let path = format!("{versions}/2/decision");
    for invalid in [
        json!({"action":"request_changes"}),
        json!({"action":"terminal_consent"}),
        json!({"action":"approve_and_publish", "reason":"please change this"}),
        json!({"action":"approve_and_publish", "actor":"human:bea"}),
        json!({"action":{"approve_and_publish":null}}),
        json!(["approve_and_publish", null, null]),
    ] {
        let (status, error) = h.socket(Method::POST, &path, Some(&invalid)).await;
        assert_eq!(status, StatusCode::BAD_REQUEST, "{invalid}: {error}");
        assert_eq!(error["error"]["code"], "invalid_request");
    }
    let returned = post(
        &h,
        &path,
        json!({"action":"request_changes", "reason":"Explain the limit"}),
    )
    .await;
    assert_eq!(returned["tasks"][0]["title"], "Persist and sync edits");
    let decision = &returned["summary"]["decision"];
    assert_eq!(decision["action"], "request_changes");
    assert_eq!(decision["reason"], "Explain the limit");
    assert_eq!(&returned["summary"]["thread"], thread);
    let chat = get(&h, &chat).await;
    let notices = chat["messages"].as_array().unwrap();
    let decision_notice = notices.last().unwrap();
    assert_eq!(decision_notice["sender"], "fold");
    assert_eq!(decision_notice["recipients"][0]["name"], "main");
    assert_eq!(decision["tasks"], json!([]));
    assert_eq!(get(&h, &format!("{versions}/1")).await, old);
    assert_eq!(
        get(&h, PLANS).await,
        json!({"plans":[returned["summary"]], "next":null})
    );
    for (path, status, code) in [
        (
            format!("{versions}/latest"),
            StatusCode::BAD_REQUEST,
            "invalid_request",
        ),
        (
            format!("{versions}/0"),
            StatusCode::BAD_REQUEST,
            "invalid_request",
        ),
        (format!("{versions}/3"), StatusCode::NOT_FOUND, "not_found"),
        (
            format!("{PLANS}?limit=0"),
            StatusCode::BAD_REQUEST,
            "invalid_request",
        ),
        (
            format!("{PLANS}?pending_only=yes"),
            StatusCode::BAD_REQUEST,
            "invalid_request",
        ),
        (MILESTONE.to_owned(), StatusCode::NOT_FOUND, "not_found"),
    ] {
        let (actual, error) = h.socket(Method::GET, &path, None).await;
        assert_eq!(actual, status, "{path}: {error}");
        assert_eq!(error["error"]["code"], code, "{path}");
    }
    h.stop().await;
}
