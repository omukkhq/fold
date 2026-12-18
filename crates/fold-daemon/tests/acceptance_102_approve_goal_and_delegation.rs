#![cfg(test)]

use axum::http::{Method, StatusCode};
use fold_core::{Actor, AgentActor, GoalId, Tag, WorkerName, codes};
use serde_json::{Value, json};

use crate::common::acceptance::{HUMAN, Harness};
use crate::common::invariants::assert_consistent;
use crate::supervised_main::{UNREAD_TURN, connect_main, stop_by_fold, supervised, until_told};
use crate::worker_resume::{until_runs, until_state};
use crate::workers_support::FakeClaude;

const PERSONAL: &str = "frontend";
const MAIN: &str = "main";
const GOALS: &str = "/api/v1/projects/demo/goals";

fn bounded(goal: u32) -> Value {
    json!({
        "request_key": format!("draft-{goal}"),
        "expected_goal_version": 0,
        "draft": {
            "outcome": "Edit offline without losing work.",
            "rationale": "", "constraints": [], "exclusions": [],
            "criteria": [{"key": "C1", "required": true, "proof": "check", "expect": "Edits survive restart", "target": "disk"}],
            "milestones": [{"key": "save", "outcome": "Recover edits", "criteria": ["C1"], "needs": []}],
            "delegation": {
                "operations": ["publish", "split"],
                "areas": ["main"],
                "kinds": ["proposal"],
                "limits": {"max_tasks_per_revision": 5, "max_revisions": 3, "max_retries": 1}
            }
        }
    })
}

/// Drafts and submits a bounded goal as `agent`; returns the digest of its terms.
async fn submit(h: &Harness, agent: &str, goal: u32) -> String {
    let drafted = h.call(agent, "draft_goal", bounded(goal)).await;
    assert_eq!(drafted["summary"]["goal"], format!("G-{goal}"));
    assert_eq!(drafted["planning"], "bounded");
    assert_eq!(drafted["delegation"]["standing"], "proposed");
    h.call(
        agent,
        "submit_goal",
        json!({"goal": format!("G-{goal}"), "expected_goal_version": 1, "request_key": format!("submit-{goal}")}),
    )
    .await;
    drafted["delegation"]["digest"].as_str().unwrap().to_owned()
}

async fn decide(h: &Harness, goal: u32, body: Value) -> (StatusCode, Value) {
    h.http(
        Method::POST,
        &format!("{GOALS}/G-{goal}/versions/1/decision"),
        Some(&body),
        HUMAN,
    )
    .await
}

async fn delegation(h: &Harness, goal: u32, body: Value) -> (StatusCode, Value) {
    h.http(
        Method::POST,
        &format!("{GOALS}/G-{goal}/versions/1/delegation"),
        Some(&body),
        HUMAN,
    )
    .await
}

fn plan(goal: u32, milestone: &str) -> Value {
    json!({
        "candidate": {
            "name": format!("save-{goal}"), "summary": "Implement the edit queue.", "request_key": format!("plan-{goal}"),
            "expected_version": 0,
            "scope": {"goal": format!("G-{goal}"), "goal_version": 1, "milestone": milestone, "expected_plan_revision": 0}
        },
        "tasks": [{"key": "queue", "title": "Queue changes", "description": "Recover pending edits on restart.", "labels": ["main"]}]
    })
}

/// Acceptance 102: a person approves a bounded goal with the exact terms they read or plan by plan. A plain approval, a stale digest and the main agent never grant them, and a goal approved plan by plan keeps the user's words as the approval of each plan of personal main.
#[tokio::test]
async fn acceptance_102_a_person_grants_exactly_the_terms_they_read_and_main_never_does() {
    let mut h = Harness::start_without_leads().await;
    h.make_main(PERSONAL).await;
    let digest = submit(&h, PERSONAL, 1).await;

    let (status, error) = decide(&h, 1, json!({"request_key": "plain", "action": "approve"})).await;
    assert_eq!(status, StatusCode::BAD_REQUEST, "{error}");
    assert_eq!(
        error["error"]["details"]["reason"],
        "delegation_choice_required"
    );
    let (status, error) = decide(
        &h,
        1,
        json!({"request_key": "old", "action": "approve_with_delegation", "delegation_digest": "0".repeat(64)}),
    )
    .await;
    assert_eq!(status, StatusCode::CONFLICT, "{error}");
    assert_eq!(error["error"]["code"], codes::GOAL_VERSION_STALE);
    assert_eq!(error["error"]["details"]["reason"], "delegation_changed");
    let read = h.call(PERSONAL, "get_goal", json!({"id": "G-1"})).await;
    assert!(read["summary"]["review"]["decision"].is_null(), "{read}");

    let (status, approved) = decide(
        &h,
        1,
        json!({"request_key": "yes", "action": "approve_with_delegation", "delegation_digest": digest}),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{approved}");
    assert_eq!(approved["summary"]["review"]["active_version"], 1);
    assert_eq!(approved["delegation"]["standing"], "granted");
    assert_eq!(
        approved["delegation"]["granted_by"],
        format!("human:{HUMAN}")
    );
    assert_eq!(
        h.call(PERSONAL, "get_goal", json!({"id": "G-1"})).await,
        approved
    );
    let progress = h
        .call(PERSONAL, "get_goal_progress", json!({"goal": "G-1"}))
        .await;
    assert_eq!(progress["delegation"]["state"], approved["delegation"]);
    assert_eq!(
        progress["delegation"]["terms"],
        approved["draft"]["delegation"]
    );
    assert_eq!(progress["delegation"]["usage"]["revisions"], 0);
    let notices = h.fold_messages(PERSONAL).await;
    assert!(
        notices
            .iter()
            .any(|text| text.contains("approved #G-1 version 1 and granted its delegation")),
        "{notices:?}"
    );

    let tools = h.client(PERSONAL).list_all_tools().await.unwrap();
    assert!(
        !tools.iter().any(|tool| tool.name.contains("delegation")),
        "no model tool grants or withdraws a delegation"
    );
    let worker = WorkerName::parse(PERSONAL).unwrap();
    let personal = Actor::Agent(AgentActor {
        agent: worker.agent(),
        worker,
        tags: vec![Tag::parse("main").unwrap()],
    });
    let goal = GoalId::from_number(1).unwrap();
    for refused in [
        h.handle
            .tasks
            .grant_delegation(&personal, goal, 1, &digest)
            .await
            .unwrap_err(),
        h.handle
            .tasks
            .revoke_delegation(&personal, goal, 1, "Plan by plan again")
            .await
            .unwrap_err(),
    ] {
        assert_eq!(refused.code(), Some(codes::HUMAN_REQUIRED));
    }

    let other = submit(&h, PERSONAL, 2).await;
    let (status, plain) = decide(
        &h,
        2,
        json!({"request_key": "plain-2", "action": "approve_without_delegation"}),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{plain}");
    assert_eq!(plain["planning"], "bounded");
    assert_eq!(plain["delegation"]["standing"], "proposed");
    assert!(plain["delegation"]["granted_by"].is_null());
    assert_eq!(plain["delegation"]["digest"], other);
    let milestone = plain["milestone_ids"]["save"].as_str().unwrap().to_owned();
    let mut input = plan(2, &milestone);
    let refused = h.refused(PERSONAL, "create_task_plan", input.clone()).await;
    assert_eq!(refused["code"], codes::INVALID_REQUEST, "{refused}");
    assert_eq!(
        h.call(PERSONAL, "get_task_graph", json!({"include_done": true}))
            .await["tasks"],
        json!([])
    );
    input["candidate"]["approval"] = json!("Go ahead with the edit queue.");
    let published = h.call(PERSONAL, "create_task_plan", input).await;
    assert_eq!(published["state"], "published", "{published}");

    let events = h.events().await;
    let delegation_events: Vec<_> = events
        .iter()
        .filter(|event| event.kind.starts_with("goal.delegation"))
        .map(|event| (event.kind.as_str(), event.actor.as_str(), &event.data))
        .collect();
    assert_eq!(
        delegation_events,
        [(
            "goal.delegation_granted",
            "human:ana",
            &json!({"goal": "G-1", "version": 1, "digest": digest})
        )]
    );
    assert_consistent(&h.project).await;
    h.stop().await;
}

/// Acceptance 102: supervised main stages the plans of a goal approved plan by plan, and a person's later grant and withdrawal of the delegation each resume it once to read the change.
#[tokio::test]
async fn acceptance_102_a_goal_approved_plan_by_plan_stages_supervised_plans_and_each_delegation_change_wakes_main()
 {
    let fake = FakeClaude::new("result");
    let mut h = supervised(&fake).await;
    connect_main(&mut h, &fake).await;
    let digest = submit(&h, MAIN, 1).await;
    h.disconnect(MAIN).await;
    stop_by_fold(&h).await;

    let (status, approved) = decide(
        &h,
        1,
        json!({"request_key": "plain", "action": "approve_without_delegation"}),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{approved}");
    assert_eq!(approved["delegation"]["standing"], "proposed");
    until_told(&fake, UNREAD_TURN).await;
    until_runs(&fake, MAIN, 2).await;
    until_state(&h, MAIN, fold_core::WorkerState::Idle).await;

    connect_main(&mut h, &fake).await;
    let milestone = approved["milestone_ids"]["save"]
        .as_str()
        .unwrap()
        .to_owned();
    let staged = h.call(MAIN, "create_task_plan", plan(1, &milestone)).await;
    assert_eq!(staged["state"], "awaiting_approval", "{staged}");
    assert!(h.handle.tasks.list(true).await.unwrap().is_empty());
    h.disconnect(MAIN).await;
    stop_by_fold(&h).await;

    let (status, granted) = delegation(
        &h,
        1,
        json!({"action": "grant", "delegation_digest": digest, "expected_human": HUMAN}),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{granted}");
    assert_eq!(granted["delegation"]["standing"], "granted");
    let (status, again) = delegation(
        &h,
        1,
        json!({"action": "grant", "delegation_digest": digest}),
    )
    .await;
    assert_eq!((status, &again), (StatusCode::OK, &granted));
    until_runs(&fake, MAIN, 3).await;
    until_state(&h, MAIN, fold_core::WorkerState::Idle).await;
    stop_by_fold(&h).await;

    let (status, revoked) = delegation(
        &h,
        1,
        json!({"action": "revoke", "reason": "Review each plan again"}),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{revoked}");
    assert_eq!(revoked["delegation"]["standing"], "revoked");
    until_runs(&fake, MAIN, 4).await;
    until_state(&h, MAIN, fold_core::WorkerState::Idle).await;
    assert_eq!(fake.runs_of(MAIN).len(), 4, "one start for each change");
    let notices = h.fold_messages(MAIN).await;
    for text in [
        "approved #G-1 version 1 without its delegation",
        "granted the delegation of #G-1 version 1",
        "withdrew the delegation of #G-1 version 1",
    ] {
        assert!(
            notices.iter().any(|notice| notice.contains(text)),
            "{text}: {notices:?}"
        );
    }

    connect_main(&mut h, &fake).await;
    let second = submit(&h, MAIN, 2).await;
    h.disconnect(MAIN).await;
    stop_by_fold(&h).await;
    let runs = fake.runs_of(MAIN).len();
    let (status, both) = decide(
        &h,
        2,
        json!({"request_key": "both", "action": "approve_with_delegation", "delegation_digest": second}),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{both}");
    assert_eq!(both["delegation"]["standing"], "granted");
    until_runs(&fake, MAIN, runs + 1).await;
    until_state(&h, MAIN, fold_core::WorkerState::Idle).await;
    assert_eq!(
        fake.runs_of(MAIN).len(),
        runs + 1,
        "one start for an approval with its grant"
    );
    let notices = h.fold_messages(MAIN).await;
    assert_eq!(
        notices
            .iter()
            .filter(|notice| notice.contains("#G-2"))
            .count(),
        1,
        "{notices:?}"
    );
    assert!(h.handle.tasks.list(true).await.unwrap().is_empty());
    assert_consistent(&h.project).await;
}
