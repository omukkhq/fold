use std::collections::BTreeSet;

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
async fn goal_review_binds_the_session_and_retries_preserve_the_actual_decider() {
    let mut h = Harness::start_without_leads().await;
    let (status, first) = h
        .http(Method::POST, GOALS, Some(&draft("first", 0)), "ana")
        .await;
    assert_eq!(status, StatusCode::OK, "{first}");
    assert_eq!(
        first["summary"]["review"],
        json!({
            "active_version":null, "submitted_by":null, "submitted_at":null,
            "decision":null, "decided_by":null, "decided_at":null, "reason":null
        })
    );

    let submit = format!("{GOALS}/G-1/versions/1/submit");
    let decision = format!("{GOALS}/G-1/versions/1/decision");
    let submission = json!({"request_key":"submit", "expected_human":"ana"});
    let approve = json!({"request_key":"approve", "action":"approve", "expected_human":"bea"});
    let (status, error) = h.http(Method::POST, &decision, Some(&approve), "bea").await;
    assert_eq!(status, StatusCode::CONFLICT, "{error}");
    assert_eq!(error["error"]["code"], "goal_not_pending");

    let (status, error) = h
        .http(Method::POST, &submit, Some(&submission), "bea")
        .await;
    assert_eq!(status, StatusCode::UNAUTHORIZED, "{error}");
    assert_eq!(error["error"]["code"], "auth_required");
    let (status, submitted) = h
        .http(Method::POST, &submit, Some(&submission), "ana")
        .await;
    assert_eq!(status, StatusCode::OK, "{submitted}");
    let review = &submitted["summary"]["review"];
    assert_eq!(review["submitted_by"], "human:ana");
    assert!(review["submitted_at"].is_i64());
    assert!(review["active_version"].is_null());
    assert!(review["decision"].is_null());

    for invalid in [
        json!({"action":"approve"}),
        json!({"request_key":"one", "action":"approve", "decided_by":"human:bea"}),
        json!({"request_key":"one", "action":{"approve":null}}),
        json!({"request_key":"one", "action":"return", "reason":"  "}),
        json!({"request_key":"one", "action":"return"}),
        json!({"request_key":"one", "action":"publish"}),
        json!(["bea", "one", "approve", null]),
    ] {
        let (status, error) = h.http(Method::POST, &decision, Some(&invalid), "ana").await;
        assert_eq!(status, StatusCode::BAD_REQUEST, "{invalid}: {error}");
        assert_eq!(error["error"]["code"], "invalid_request");
    }
    let (status, error) = h.http(Method::POST, &decision, Some(&approve), "ana").await;
    assert_eq!(status, StatusCode::UNAUTHORIZED, "{error}");
    assert_eq!(error["error"]["code"], "auth_required");
    let (status, decided) = h.http(Method::POST, &decision, Some(&approve), "bea").await;
    assert_eq!(status, StatusCode::OK, "{decided}");
    let review = &decided["summary"]["review"];
    assert_eq!(review["active_version"], 1);
    assert_eq!(review["decision"], "approve");
    assert_eq!(review["decided_by"], "human:bea");
    assert!(review["decided_at"].is_i64());
    assert_eq!(
        review["submitted_at"],
        submitted["summary"]["review"]["submitted_at"]
    );
    assert_eq!(decided["draft"], first["draft"]);
    let (status, replay) = h.http(Method::POST, &decision, Some(&approve), "bea").await;
    assert_eq!(status, StatusCode::OK, "{replay}");
    assert_eq!(replay, decided);
    let mut changed = approve;
    changed["reason"] = json!("Edited after the fact");
    let (status, error) = h.http(Method::POST, &decision, Some(&changed), "bea").await;
    assert_eq!(status, StatusCode::CONFLICT, "{error}");
    assert_eq!(error["error"]["code"], "goal_request_conflict");
    let (status, page) = h.http(Method::GET, GOALS, None, "ana").await;
    assert_eq!(status, StatusCode::OK, "{page}");
    assert_eq!(page["goals"][0], decided["summary"]);
    h.stop().await;
}

#[tokio::test]
async fn replacing_a_pending_version_rejects_stale_submissions_and_decisions() {
    let mut h = Harness::start_without_leads().await;
    let versions = format!("{GOALS}/G-1/versions");
    let submit = json!({"request_key":"submit"});
    for version in ["0", "latest", "4294967296"] {
        let (status, error) = h
            .socket(
                Method::POST,
                &format!("{versions}/{version}/submit"),
                Some(&submit),
            )
            .await;
        assert_eq!(status, StatusCode::BAD_REQUEST, "{error}");
        assert_eq!(error["error"]["code"], "invalid_request");
    }
    let mut replacement = draft("second", 1);
    replacement["draft"]["outcome"] = json!("Edit the offline issue too");
    for (path, body) in [
        (GOALS.to_owned(), draft("first", 0)),
        (format!("{versions}/1/submit"), submit),
        (versions.clone(), replacement),
    ] {
        let (status, result) = h.http(Method::POST, &path, Some(&body), "ana").await;
        assert_eq!(status, StatusCode::OK, "{result}");
    }
    for (action, body) in [
        ("submit", json!({"request_key":"new-submit"})),
        ("decision", json!({"request_key":"old", "action":"approve"})),
    ] {
        let (status, error) = h
            .http(
                Method::POST,
                &format!("{versions}/1/{action}"),
                Some(&body),
                "bea",
            )
            .await;
        assert_eq!(status, StatusCode::CONFLICT, "{error}");
        assert_eq!(error["error"]["code"], "goal_version_stale");
        assert_eq!(error["error"]["details"]["current_version"], 2);
    }
    let (status, latest) = h
        .http(Method::GET, &format!("{GOALS}/G-1"), None, "bea")
        .await;
    assert_eq!(status, StatusCode::OK, "{latest}");
    assert_eq!(latest["summary"]["version"], 2);
    assert!(latest["summary"]["review"]["active_version"].is_null());
    assert!(latest["summary"]["review"]["submitted_by"].is_null());
    h.stop().await;
}

#[tokio::test]
async fn progress_is_versioned_and_evidence_requires_a_single_source_and_matching_session() {
    let mut h = Harness::start_without_leads().await;
    let goal = format!("{GOALS}/G-1");
    let path = format!("{goal}/criteria/C3/evidence");
    for (url, body) in [
        (GOALS.to_owned(), draft("first", 0)),
        (format!("{goal}/versions"), draft("second", 1)),
    ] {
        let (status, reply) = h.socket(Method::POST, &url, Some(&body)).await;
        assert_eq!(status, StatusCode::OK, "{reply}");
    }
    let progress = format!("{goal}/progress");
    let (status, latest) = h.socket(Method::GET, &progress, None).await;
    assert_eq!(status, StatusCode::OK, "{latest}");
    assert_eq!(latest["version"], 2);
    assert_eq!(latest["active"], false);
    let earlier = h
        .call(
            "frontend",
            "get_goal_progress",
            json!({"goal":"G-1","version":"v1"}),
        )
        .await;
    let (status, first) = h
        .http(Method::GET, &format!("{progress}?version=1"), None, "ana")
        .await;
    assert_eq!(status, StatusCode::OK, "{first}");
    assert_eq!(first["version"], 1);
    assert_eq!(first, earlier);
    let (status, error) = h
        .socket(Method::GET, &format!("{progress}?version=latest"), None)
        .await;
    assert_eq!(status, StatusCode::BAD_REQUEST, "{error}");
    let mut request = json!({
        "expected_human":"ana", "expected_goal_version":2, "request_key":"label",
        "expected_scope":latest["criteria"][2]["scope"],
        "note":"The label is hard to read.", "revision":"r1", "passed":false
    });
    let (status, error) = h.http(Method::POST, &path, Some(&request), "bea").await;
    assert_eq!(status, StatusCode::UNAUTHORIZED, "{error}");
    assert_eq!(error["error"]["code"], "auth_required");
    for (field, value) in [
        ("actor", json!("human:bea")),
        ("expected_scope", Value::Null),
        ("task", json!("T-1")),
        ("check", json!("cr-1")),
        ("origin", json!("other")),
        ("regression", json!("RQ-1")),
        ("invalidate", json!(1)),
        ("passed", Value::Null),
        ("revision", Value::Null),
    ] {
        let mut mixed = request.clone();
        mixed[field] = value;
        let (status, error) = h.http(Method::POST, &path, Some(&mixed), "ana").await;
        assert_eq!(status, StatusCode::BAD_REQUEST, "{mixed}: {error}");
        assert_eq!(error["error"]["code"], "invalid_request");
    }
    request["revision"] = json!("T-1");
    let (status, error) = h.http(Method::POST, &path, Some(&request), "ana").await;
    assert_eq!(status, StatusCode::BAD_REQUEST, "{error}");
    assert_eq!(error["error"]["code"], "invalid_id");
    assert_eq!(h.socket(Method::GET, &progress, None).await.1, latest);
    h.stop().await;
}

#[tokio::test]
async fn writes_require_a_session_on_tcp_and_a_human_on_the_daemon_socket() {
    let mut h = Harness::start_without_leads().await;
    for (path, body) in [
        (GOALS.to_owned(), draft("create", 0)),
        (format!("{GOALS}/G-1/versions"), draft("revise", 1)),
        (
            format!("{GOALS}/G-1/versions/1/submit"),
            json!({"request_key":"submit"}),
        ),
        (
            format!("{GOALS}/G-1/versions/1/decision"),
            json!({"request_key":"decide", "action":"approve"}),
        ),
        (
            format!("{GOALS}/G-1/versions/1/delegation"),
            json!({"action":"revoke", "reason":"Stop"}),
        ),
        (
            format!("{GOALS}/G-1/criteria/C3/evidence"),
            json!({"request_key":"attest", "expected_goal_version":1, "expected_scope":"snapshot", "note":"Readable", "revision":"r1", "passed":true}),
        ),
    ] {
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
                .oneshot(request.body(Body::from(body.to_string())).unwrap())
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

/// The terms in the order and form a saved draft reads back in.
fn delegation() -> Value {
    json!({
        "operations": ["publish", "split", "add_prerequisite"],
        "areas": ["main"],
        "kinds": ["no_proposal", "proposal"],
        "models": ["opus"],
        "human_review_areas": ["main"],
        "allow_main_approves": false,
        "limits": {"max_tasks_per_revision": 8, "max_revisions": 4, "max_retries": 2},
        "expires_at": 4_102_444_800_000_i64,
        "providers": ["openai-codex"],
        "payers": ["work"],
        "max_spend_micro_usd": 5_000_000,
        "external_resources": ["hosted queue"]
    })
}

#[cfg(test)]
fn keys(value: &Value) -> BTreeSet<String> {
    value.as_object().unwrap().keys().cloned().collect()
}

#[tokio::test]
async fn delegation_terms_of_a_draft_are_declared_and_saved_over_http_and_mcp() {
    let mut h = Harness::start_without_leads().await;
    h.make_main("frontend").await;
    let doc = serde_json::to_value(fold_daemon::http::openapi()).unwrap();
    let schemas = &doc["components"]["schemas"];
    assert!(
        schemas["GoalDraftBody"]["properties"]["delegation"].is_object(),
        "{}",
        schemas["GoalDraftBody"]
    );
    assert!(
        !schemas["GoalDraftBody"]["required"]
            .as_array()
            .unwrap()
            .contains(&json!("delegation"))
    );
    assert_eq!(
        keys(&schemas["DelegationBody"]["properties"]),
        keys(&delegation())
    );
    assert_eq!(
        keys(&schemas["DelegationLimitsBody"]["properties"]),
        keys(&delegation()["limits"])
    );
    let tools = h.client("frontend").list_all_tools().await.unwrap();
    let tool = tools.iter().find(|tool| tool.name == "draft_goal").unwrap();
    let input = serde_json::to_value(tool.input_schema.as_ref()).unwrap();
    let terms = &input["$defs"]["DelegationBody"]["properties"];
    assert_eq!(keys(terms), keys(&delegation()), "{input}");
    for (field, schema) in terms.as_object().unwrap() {
        assert!(
            schema["description"]
                .as_str()
                .is_some_and(|text| !text.is_empty()),
            "draft.delegation.{field} has no description"
        );
    }
    assert!(input["$defs"]["GoalDraftBody"]["properties"]["delegation"]["description"].is_string());

    let mut body = draft("bounded", 0);
    body["draft"]["delegation"] = delegation();
    let (status, saved) = h.socket(Method::POST, GOALS, Some(&body)).await;
    assert_eq!(status, StatusCode::OK, "{saved}");
    assert_eq!(saved["draft"], body["draft"]);
    let mut wrong = draft("unknown", 0);
    wrong["draft"]["delegation"] = delegation();
    wrong["draft"]["delegation"]["planning"] = json!("bounded");
    let (status, error) = h.socket(Method::POST, GOALS, Some(&wrong)).await;
    assert_eq!(status, StatusCode::BAD_REQUEST, "{error}");

    let mut arguments = draft("bounded-mcp", 0);
    arguments["draft"]["delegation"] = delegation();
    let drafted = h.call("frontend", "draft_goal", arguments.clone()).await;
    assert_eq!(drafted["draft"], arguments["draft"]);
    let read = h
        .call(
            "frontend",
            "get_goal",
            json!({"id": drafted["summary"]["goal"]}),
        )
        .await;
    assert_eq!(read["draft"]["delegation"], delegation());
    h.stop().await;
}

#[tokio::test]
async fn a_bounded_version_is_approved_with_or_without_its_delegation_and_a_person_withdraws_it() {
    let mut h = Harness::start_without_leads().await;
    let mut body = draft("bounded", 0);
    body["draft"]["delegation"] = delegation();
    let (status, saved) = h.http(Method::POST, GOALS, Some(&body), "ana").await;
    assert_eq!(status, StatusCode::OK, "{saved}");
    assert_eq!(saved["planning"], "bounded");
    assert_eq!(saved["delegation"]["standing"], "proposed");
    assert!(saved["delegation"]["granted_by"].is_null());
    let digest = saved["delegation"]["digest"].as_str().unwrap().to_owned();
    assert_eq!(digest.len(), 64);
    let (status, plain) = h
        .http(Method::POST, GOALS, Some(&draft("plain", 0)), "ana")
        .await;
    assert_eq!(status, StatusCode::OK, "{plain}");
    assert_eq!(plain["planning"], "plan_by_plan");
    assert!(plain["delegation"].is_null());
    for goal in ["G-1", "G-2"] {
        let (status, submitted) = h
            .http(
                Method::POST,
                &format!("{GOALS}/{goal}/versions/1/submit"),
                Some(&json!({"request_key": format!("submit-{goal}")})),
                "ana",
            )
            .await;
        assert_eq!(status, StatusCode::OK, "{submitted}");
    }
    let decision = format!("{GOALS}/G-1/versions/1/decision");
    let delegation_path = format!("{GOALS}/G-1/versions/1/delegation");
    for (body, status, code, reason) in [
        (
            json!({"request_key":"d", "action":"approve"}),
            StatusCode::BAD_REQUEST,
            "invalid_request",
            json!("delegation_choice_required"),
        ),
        (
            json!({"request_key":"d", "action":"approve_with_delegation"}),
            StatusCode::BAD_REQUEST,
            "invalid_request",
            Value::Null,
        ),
        (
            json!({"request_key":"d", "action":"approve_without_delegation", "delegation_digest": digest}),
            StatusCode::BAD_REQUEST,
            "invalid_request",
            Value::Null,
        ),
        (
            json!({"request_key":"d", "action":"approve_with_delegation", "delegation_digest": "0".repeat(64)}),
            StatusCode::CONFLICT,
            "goal_version_stale",
            json!("delegation_changed"),
        ),
    ] {
        let (got, error) = h.http(Method::POST, &decision, Some(&body), "ana").await;
        assert_eq!(got, status, "{body}: {error}");
        assert_eq!(error["error"]["code"], code, "{error}");
        assert_eq!(error["error"]["details"]["reason"], reason, "{error}");
    }
    let (status, error) = h
        .http(
            Method::POST,
            &delegation_path,
            Some(&json!({"action":"grant", "delegation_digest": digest})),
            "ana",
        )
        .await;
    assert_eq!(status, StatusCode::CONFLICT, "{error}");
    assert_eq!(error["error"]["code"], "goal_not_approved");
    let (status, approved) = h
        .http(
            Method::POST,
            &decision,
            Some(&json!({"request_key":"d", "action":"approve_with_delegation", "delegation_digest": digest})),
            "ana",
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{approved}");
    assert_eq!(approved["delegation"]["standing"], "granted");
    assert_eq!(approved["delegation"]["granted_by"], "human:ana");
    assert_eq!(approved["summary"]["review"]["decision"], "approve");
    let (status, plain) = h
        .http(
            Method::POST,
            &format!("{GOALS}/G-2/versions/1/decision"),
            Some(&json!({"request_key":"p", "action":"approve_without_delegation"})),
            "ana",
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{plain}");
    assert!(plain["delegation"].is_null());

    for body in [
        json!({"action":"grant"}),
        json!({"action":"revoke"}),
        json!({"action":"revoke", "reason":"Stop", "delegation_digest": digest}),
        json!({"action":"revoke", "reason":"Stop", "extra": true}),
        json!({"action":{"revoke": null}, "reason":"Stop"}),
    ] {
        let (status, error) = h
            .http(Method::POST, &delegation_path, Some(&body), "ana")
            .await;
        assert_eq!(status, StatusCode::BAD_REQUEST, "{body}: {error}");
    }
    let (status, revoked) = h
        .http(
            Method::POST,
            &delegation_path,
            Some(&json!({"action":"revoke", "reason":"Review each plan", "expected_human":"bea"})),
            "bea",
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{revoked}");
    assert_eq!(revoked["delegation"]["standing"], "revoked");
    assert_eq!(revoked["delegation"]["revoked_by"], "human:bea");
    assert_eq!(revoked["delegation"]["revoke_reason"], "Review each plan");
    let (status, error) = h
        .http(
            Method::POST,
            &delegation_path,
            Some(&json!({"action":"grant", "delegation_digest": digest})),
            "ana",
        )
        .await;
    assert_eq!(status, StatusCode::CONFLICT, "{error}");
    assert_eq!(error["error"]["code"], "delegation_inactive");
    assert_eq!(error["error"]["details"]["standing"], "revoked");
    let (status, progress) = h
        .http(Method::GET, &format!("{GOALS}/G-1/progress"), None, "ana")
        .await;
    assert_eq!(status, StatusCode::OK, "{progress}");
    assert_eq!(progress["delegation"]["state"], revoked["delegation"]);
    assert_eq!(progress["delegation"]["terms"], delegation());
    assert_eq!(
        progress["delegation"]["usage"],
        json!({"revisions": 0, "retries": [], "spend_micro_usd": 0})
    );
    let (_, progress) = h
        .http(Method::GET, &format!("{GOALS}/G-2/progress"), None, "ana")
        .await;
    assert!(progress["delegation"].is_null(), "{progress}");
    h.stop().await;
}
