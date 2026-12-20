#![cfg(test)]

use axum::http::{Method, StatusCode};
use fold_core::tasks::goals::GoalDecision;
use fold_core::{Actor, AgentActor, GoalId, Tag, WorkerName, codes};
use serde_json::{Value, json};

use crate::common::acceptance::Harness;
use crate::common::invariants::assert_consistent;

const MAIN: &str = "frontend";
const LEAD: &str = "backend";
const VERSIONS: &str = "/api/v1/projects/demo/goals/G-1/versions";

fn draft() -> Value {
    json!({
        "request_key": "offline",
        "expected_goal_version": 0,
        "draft": {
            "outcome": "Edit offline without losing work.",
            "rationale": "", "constraints": [], "exclusions": [],
            "criteria": [{"key":"C1", "required":true, "proof":"check", "expect":"Edits survive restart", "target":"disk"}],
            "milestones": [{"key":"save", "outcome":"Recover edits", "criteria":["C1"], "needs":[]}]
        }
    })
}

/// Acceptance 96: personal main can put an exact outcome to a human, never decide it.
/// Returning a replacement keeps the last approved version active and publishes no tasks.
#[tokio::test]
async fn acceptance_96_a_goal_decision_belongs_to_one_version_and_one_human() {
    let mut h = Harness::start_without_leads().await;
    h.make_main(MAIN).await;
    h.lead_area(LEAD).await;
    let mut revision = draft();
    let first = h.call(MAIN, "draft_goal", revision.clone()).await;
    let submission = json!({"goal":"G-1", "expected_goal_version":"v1", "request_key":"submit-1"});
    let denied = h.refused(LEAD, "submit_goal", submission.clone()).await;
    assert_eq!(denied["code"], codes::MAIN_AGENT_REQUIRED, "{denied}");
    for (field, value) in [
        ("action", "approve"),
        ("approval", "The user said yes"),
        ("actor", "human:ana"),
    ] {
        let mut forged = submission.clone();
        forged[field] = json!(value);
        let denied = h.refused(MAIN, "submit_goal", forged).await;
        assert_eq!(denied["code"], codes::INVALID_REQUEST, "{denied}");
        assert_eq!(denied["details"]["field"], field);
    }
    let submitted = h.call(MAIN, "submit_goal", submission.clone()).await;
    assert_eq!(submitted["draft"], first["draft"]);
    assert_eq!(submitted["summary"]["review"]["submitted_by"], MAIN);
    assert!(submitted["summary"]["review"]["decision"].is_null());
    assert_eq!(h.call(MAIN, "submit_goal", submission).await, submitted);

    let worker = WorkerName::parse(MAIN).unwrap();
    let personal = Actor::Agent(AgentActor {
        agent: worker.agent(),
        worker,
        tags: vec![Tag::parse("main").unwrap()],
    });
    let goal = GoalId::from_number(1).unwrap();
    let decision = format!("{VERSIONS}/1/decision");
    let approve = json!({"request_key":"accept", "action":"approve"});
    let denied = h
        .handle
        .tasks
        .decide_goal(&personal, goal, 1, "accept", GoalDecision::Approve, None)
        .await
        .unwrap_err();
    assert_eq!(denied.code(), Some(codes::HUMAN_REQUIRED));
    let (status, approved) = h.http(Method::POST, &decision, Some(&approve), "ana").await;
    assert_eq!(status, StatusCode::OK, "{approved}");
    assert_eq!(approved["summary"]["review"]["active_version"], 1);
    assert_eq!(approved["summary"]["review"]["decided_by"], "human:ana");
    let (status, replay) = h
        .http(
            Method::POST,
            &decision,
            Some(&json!({"request_key":"also-accept", "action":"approve"})),
            "bea",
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{replay}");
    assert_eq!(replay, approved);

    revision["goal"] = json!("G-1");
    revision["expected_goal_version"] = json!(1);
    revision["request_key"] = json!("extend");
    revision["draft"]["outcome"] = json!("Recover edits and synchronize on reconnect.");
    let second = h.call(MAIN, "draft_goal", revision).await;
    assert_eq!(second["summary"]["review"]["active_version"], 1);
    assert!(second["summary"]["review"]["submitted_by"].is_null());
    let stale = h
        .refused(
            MAIN,
            "submit_goal",
            json!({"goal":"G-1", "expected_goal_version":1, "request_key":"old"}),
        )
        .await;
    assert_eq!(stale["code"], codes::GOAL_VERSION_STALE, "{stale}");
    assert!(stale["hint"].as_str().unwrap().contains("get_goal"));
    let pending = h
        .call(
            MAIN,
            "submit_goal",
            json!({"goal":"G-1", "expected_goal_version":2, "request_key":"submit-2"}),
        )
        .await;
    assert_eq!(pending["summary"]["review"]["active_version"], 1);
    let reason = "Specify how to verify synchronization.";
    let (status, returned) = h
        .http(
            Method::POST,
            &format!("{VERSIONS}/2/decision"),
            Some(&json!({"request_key":"revise", "action":"return", "reason":reason})),
            "bea",
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{returned}");
    let review = &returned["summary"]["review"];
    assert_eq!(review["decision"], "return");
    assert_eq!(review["decided_by"], "human:bea");
    assert_eq!(review["reason"], reason);
    assert_eq!(review["active_version"], 1);
    assert_eq!(
        h.call(MAIN, "get_goal", json!({"id":"G-1"})).await,
        returned
    );
    assert_eq!(
        h.call(LEAD, "get_goal", json!({"id":"G-1", "version":1}))
            .await,
        approved
    );
    assert_eq!(
        h.call(LEAD, "get_task_graph", json!({"include_done":true}))
            .await["tasks"],
        json!([])
    );
    let notices = h.fold_messages(MAIN).await;
    let mut reviews = notices
        .iter()
        .filter(|text| text.contains("G-1") && text.contains("get_goal"));
    assert!(reviews.next().unwrap().contains("version 1"));
    assert!(reviews.next().unwrap().contains("version 2"));
    assert_eq!(reviews.next(), None, "{notices:?}");
    let events = h.events().await;
    let reviews: Vec<_> = events
        .iter()
        .filter(|event| matches!(event.kind.as_str(), "goal.submitted" | "goal.decided"))
        .map(|event| {
            (
                event.kind.as_str(),
                event.actor.as_str(),
                event.data["version"].as_u64().unwrap(),
            )
        })
        .collect();
    assert_eq!(
        reviews,
        [
            ("goal.submitted", MAIN, 1),
            ("goal.decided", "human:ana", 1),
            ("goal.submitted", MAIN, 2),
            ("goal.decided", "human:bea", 2),
        ]
    );
    assert_consistent(&h.project).await;
    h.stop().await;
}
