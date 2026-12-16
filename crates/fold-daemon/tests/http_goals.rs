use axum::body::Body;
use axum::http::{Method, Request, StatusCode};
use fold_daemon::http::{host::CLIENT_HEADER, router, socket_router};
use http_body_util::BodyExt;
use serde_json::{Value, json};
use tower::ServiceExt;

use crate::common::acceptance::Harness;

const GOALS: &str = "/api/v1/projects/demo/goals";
const MILESTONES: &str = "/api/v1/projects/demo/milestones";

fn draft(key: &str, version: u32) -> Value {
    json!({
        "request_key": key,
        "expected_goal_version": version,
        "draft": {
            "outcome": "Create an issue offline",
            "rationale": "Work without a connection",
            "constraints": ["Keep the queue local"],
            "exclusions": ["Conflict resolution"],
            "criteria": [
                {"key":"C1", "required":true, "proof":"check", "expect":"Edits survive restart", "target":"disk"},
                {"key":"C2", "required":true, "proof":"flow", "expect":"Reconnect saves once", "target":"web"},
                {"key":"C3", "required":false, "proof":"human", "expect":"Pending edits stand out", "target":"web"}
            ],
            "milestones": [
                {"key":"local", "outcome":"Recover edits", "criteria":["C1"], "needs":[]},
                {"key":"sync", "outcome":"Sync once", "criteria":["C2","C3"], "needs":["local"]}
            ]
        }
    })
}

#[tokio::test]
async fn revisions_preserve_history_and_each_milestone_links_to_its_last_version() {
    let mut h = Harness::start_without_leads().await;
    let mut original = draft("first", 0);
    original["expected_human"] = json!("ana");
    let (status, first) = h.http(Method::POST, GOALS, Some(&original), "ana").await;
    assert_eq!(status, StatusCode::OK, "{first}");
    assert_eq!(first["draft"], original["draft"]);
    assert_eq!(first["summary"]["goal"], "G-1");
    assert_eq!(first["summary"]["version"], 1);
    assert_eq!(first["summary"]["owner"], "human:ana");
    assert!(first["summary"]["created_at"].is_i64());
    assert_eq!(
        first["milestone_ids"],
        json!({"local":"MS-1", "sync":"MS-2"})
    );

    let (status, error) = h.http(Method::POST, GOALS, Some(&original), "bea").await;
    assert_eq!(status, StatusCode::UNAUTHORIZED, "{error}");
    assert_eq!(error["error"]["code"], "auth_required");

    let mut revision = draft("second", 1);
    revision["draft"]["outcome"] = json!("Recover an offline issue after restarting");
    revision["draft"]["milestones"]
        .as_array_mut()
        .unwrap()
        .pop();
    let (status, second) = h
        .http(
            Method::POST,
            &format!("{GOALS}/G-1/versions"),
            Some(&revision),
            "bea",
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{second}");
    assert_eq!(second["draft"], revision["draft"]);
    assert_eq!(second["summary"]["version"], 2);
    assert_eq!(second["summary"]["owner"], "human:ana");
    assert_eq!(second["summary"]["created_by"], "human:bea");
    assert_eq!(second["milestone_ids"], json!({"local":"MS-1"}));
    for (path, expected) in [
        (format!("{GOALS}/G-1"), &second),
        (format!("{GOALS}/G-1?version=1"), &first),
        (format!("{MILESTONES}/MS-1"), &second),
        (format!("{MILESTONES}/MS-2"), &first),
    ] {
        let (status, actual) = h.http(Method::GET, &path, None, "ana").await;
        assert_eq!(status, StatusCode::OK, "{actual}");
        assert_eq!(&actual, expected, "{path}");
    }
    let (status, replay) = h.socket(Method::POST, GOALS, Some(&original)).await;
    assert_eq!(status, StatusCode::OK, "{replay}");
    assert_eq!(replay, first);

    let (status, other) = h
        .socket(Method::POST, GOALS, Some(&draft("other", 0)))
        .await;
    assert_eq!(status, StatusCode::OK, "{other}");
    assert_eq!(other["summary"]["goal"], "G-2");
    let (status, page) = h
        .http(Method::GET, &format!("{GOALS}?limit=1"), None, "ana")
        .await;
    assert_eq!(status, StatusCode::OK, "{page}");
    assert_eq!(page, json!({"goals":[second["summary"]], "next":"G-1"}));
    let (status, page) = h
        .http(Method::GET, &format!("{GOALS}?after=G-1"), None, "ana")
        .await;
    assert_eq!(status, StatusCode::OK, "{page}");
    assert_eq!(page, json!({"goals":[other["summary"]], "next":null}));
    h.stop().await;
}

#[tokio::test]
async fn goal_routes_reject_invalid_requests_and_distinguish_write_conflicts() {
    let mut h = Harness::start_without_leads().await;
    let mut extra = draft("extra", 0);
    extra["draft"]["milestones"][0]["approved"] = json!(true);
    let mut missing = draft("missing", 0);
    missing["draft"]["criteria"][0]
        .as_object_mut()
        .unwrap()
        .remove("target");
    let mut cycle = draft("cycle", 0);
    cycle["draft"]["milestones"][0]["needs"] = json!(["sync"]);
    let mut malformed = draft("malformed", 0);
    malformed["draft"]["criteria"][0]["proof"] = json!({"check": null});
    for body in [extra, missing, cycle, malformed, draft("", 0)] {
        let (status, error) = h.socket(Method::POST, GOALS, Some(&body)).await;
        assert_eq!(status, StatusCode::BAD_REQUEST, "{error}");
        assert_eq!(error["error"]["code"], "invalid_request");
    }
    for (suffix, code) in [
        ("?limit=0", "invalid_request"),
        ("?after=MS-1", "invalid_id"),
        ("/G-01", "invalid_id"),
        ("/G-1?version=0", "invalid_request"),
        ("/G-1?version=latest", "invalid_request"),
    ] {
        let (status, error) = h
            .socket(Method::GET, &format!("{GOALS}{suffix}"), None)
            .await;
        assert_eq!(status, StatusCode::BAD_REQUEST, "{error}");
        assert_eq!(error["error"]["code"], code);
    }
    let (status, page) = h.socket(Method::GET, GOALS, None).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(page["goals"], json!([]));
    for (path, body) in [
        (GOALS.to_owned(), draft("create", 0)),
        (format!("{GOALS}/G-1/versions"), draft("revise", 1)),
    ] {
        let (status, result) = h.socket(Method::POST, &path, Some(&body)).await;
        assert_eq!(status, StatusCode::OK, "{result}");
    }
    for (key, code) in [
        ("create", "goal_request_conflict"),
        ("stale", "goal_version_stale"),
    ] {
        let (status, error) = h
            .socket(
                Method::POST,
                &format!("{GOALS}/G-1/versions"),
                Some(&draft(key, 1)),
            )
            .await;
        assert_eq!(status, StatusCode::CONFLICT, "{error}");
        assert_eq!(error["error"]["code"], code);
    }
    for path in [
        format!("{GOALS}/G-1?version=3"),
        format!("{GOALS}/G-2"),
        format!("{MILESTONES}/MS-3"),
    ] {
        let (status, error) = h.socket(Method::GET, &path, None).await;
        assert_eq!(status, StatusCode::NOT_FOUND, "{error}");
        assert_eq!(error["error"]["code"], "not_found");
    }
    h.stop().await;
}

#[tokio::test]
async fn writes_require_a_session_on_tcp_and_a_human_on_the_daemon_socket() {
    let mut h = Harness::start_without_leads().await;
    for path in [GOALS.to_owned(), format!("{GOALS}/G-1/versions")] {
        for (app, code) in [
            (router(h.state.clone()), "auth_required"),
            (socket_router(h.state.clone()), "human_name_required"),
        ] {
            let mut request = Request::post(&path)
                .header(CLIENT_HEADER, "test")
                .header("content-type", "application/json");
            if code == "auth_required" {
                request = request.header("x-fold-human", "ana");
            }
            let response = app
                .oneshot(
                    request
                        .body(Body::from(draft("create", 0).to_string()))
                        .unwrap(),
                )
                .await
                .unwrap();
            assert_eq!(response.status(), StatusCode::UNAUTHORIZED);
            let bytes = response.into_body().collect().await.unwrap().to_bytes();
            let envelope: Value = serde_json::from_slice(&bytes).unwrap();
            assert_eq!(envelope["error"]["code"], code);
        }
    }
    h.stop().await;
}
