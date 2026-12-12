#![cfg(test)]

use axum::http::{Method, StatusCode};
use fold_core::WorkerState;
use fold_core::roles::Role;
use serde_json::{Value, json};

use crate::common::acceptance::{HUMAN, Harness};
use crate::common::roles::give_role;
use crate::worker_resume::{
    MAIN, REVIEWER, TASK_WORKER, proposed_by_a_task_worker, task_worker_for, until_state,
};
use crate::workers_support::FakeClaude;

const BASE: &str = "/api/v1/projects/demo";

/// The task worker's request `RQ-<number>`, which the main agent claims and drafts as v1 with one card.
async fn drafted_request(h: &Harness, number: u32, body: &str, title: &str) -> String {
    let created = h
        .call(TASK_WORKER, "create_request", json!({"body": body}))
        .await;
    let id = format!("RQ-{number}");
    assert_eq!(created["id"], id.as_str());
    h.call(
        MAIN,
        "claim_request",
        json!({"id": id, "kind": "feature", "title": title}),
    )
    .await;
    submit(h, &id, 1).await;
    id
}

/// The main agent's draft version `version` of `id`, one card.
async fn submit(h: &Harness, id: &str, version: u32) {
    let drafted = h
        .call(
            MAIN,
            "submit_request_draft",
            json!({
                "id": id,
                "cards": [{"key": "c1", "title": format!("Card of {id} v{version}"), "description": "Do it.\n\n**Acceptance**: a test shows it."}],
            }),
        )
        .await;
    assert_eq!(drafted["version"], version, "{drafted}");
}

/// The fold notices to `agent` about version `version` of the draft of `id`.
async fn notices(h: &Harness, agent: &str, id: &str, version: u32) -> usize {
    let head = format!("{id} draft v{version} is ready");
    h.fold_messages(agent)
        .await
        .iter()
        .filter(|body| body.starts_with(&head))
        .count()
}

/// The `request_draft` items of the main agent's Needs you.
async fn draft_items(h: &Harness) -> Vec<Value> {
    h.call(MAIN, "get_needs_you", json!({})).await["items"]
        .as_array()
        .unwrap()
        .iter()
        .filter(|item| item["kind"] == "request_draft")
        .cloned()
        .collect()
}

/// Ends the task worker: its session first, then its process, which the web lead stops.
async fn end_task_worker(h: &mut Harness) {
    h.disconnect(TASK_WORKER).await;
    h.call("web-lead", "stop_worker", json!({"name": TASK_WORKER}))
        .await;
    until_state(h, TASK_WORKER, WorkerState::Stopped).await;
}

/// Acceptance 88, the draft of a stopped requester: the task worker asks for work and the main agent drafts it while the worker runs, so only the worker and its starter decide and nobody else is told. Once the worker's session and process have ended, fold tells the starter and the main agent once, and Needs you lists the draft with the requester. A new session that ends again tells nobody again; a new version while the requester has ended tells them once; the main agent approves it.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn acceptance_88_a_requester_that_stops_after_its_draft_is_ready_leaves_it_to_main() {
    let fake = FakeClaude::new("result");
    let mut h = task_worker_for(&fake, &["Add the report table"], WorkerState::Idle).await;
    let id = drafted_request(
        &h,
        1,
        "The report table needs a total row.",
        "Total row of the report",
    )
    .await;

    let refused = h
        .refused(
            MAIN,
            "approve_request_draft",
            json!({"id": id, "expected_version": 1}),
        )
        .await;
    assert_eq!(refused["code"], "requester_required");
    assert!(
        refused["hint"].as_str().unwrap().contains("ask them"),
        "{refused}"
    );
    assert_eq!(notices(&h, "web-lead", &id, 1).await, 0);
    assert_eq!(notices(&h, MAIN, &id, 1).await, 0);
    assert!(draft_items(&h).await.is_empty());

    end_task_worker(&mut h).await;
    assert_eq!(notices(&h, "web-lead", &id, 1).await, 1);
    assert_eq!(notices(&h, MAIN, &id, 1).await, 1);
    let notice = h
        .fold_messages(MAIN)
        .await
        .into_iter()
        .find(|body| body.starts_with("RQ-1 draft v1 is ready"))
        .unwrap();
    assert_eq!(
        notice,
        "RQ-1 draft v1 is ready (Total row of the report), and its requester web-worker has stopped. Read it with get_request, then decide with approve_request_draft, request_draft_changes or close_request."
    );
    let thread = h.call(MAIN, "get_thread", json!({"request": id})).await;
    assert_eq!(thread["messages"][0]["body"], notice.as_str(), "{thread}");
    let items = draft_items(&h).await;
    assert_eq!(items.len(), 1, "{items:?}");
    assert_eq!(items[0]["id"], "RQ-1");
    assert_eq!(items[0]["agent"], TASK_WORKER);
    assert!(
        items[0]["line"]
            .as_str()
            .unwrap()
            .starts_with("Total row of the report: its requester has stopped"),
        "{items:?}"
    );

    h.connect(TASK_WORKER).await;
    assert!(
        draft_items(&h).await.is_empty(),
        "an open session speaks for it"
    );
    h.disconnect(TASK_WORKER).await;
    assert_eq!(notices(&h, "web-lead", &id, 1).await, 1);
    assert_eq!(notices(&h, MAIN, &id, 1).await, 1);

    h.call(
        MAIN,
        "request_draft_changes",
        json!({"id": id, "version": 1, "comment": "Add the average too."}),
    )
    .await;
    assert!(draft_items(&h).await.is_empty());
    submit(&h, &id, 2).await;
    assert_eq!(notices(&h, "web-lead", &id, 2).await, 1);
    assert_eq!(notices(&h, MAIN, &id, 2).await, 1);

    let approved = h
        .call(
            MAIN,
            "approve_request_draft",
            json!({"id": id, "expected_version": 2}),
        )
        .await;
    assert_eq!(approved["state"], "approved", "{approved}");
    assert!(draft_items(&h).await.is_empty());
    let approval = h
        .events()
        .await
        .into_iter()
        .find(|event| event.kind == "request.approved")
        .unwrap();
    assert_eq!(approval.actor, MAIN);
}

/// Acceptance 88, who else decides: the requester's process stops first and its session ends last, which tells the starter and the main agent; then a human closes its draft over HTTP, while an agent that is neither the requester, its starter nor the main agent stays refused with a hint that names who can decide.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn acceptance_88_a_human_closes_the_draft_of_a_stopped_requester() {
    let fake = FakeClaude::new("result");
    let mut h = task_worker_for(&fake, &["Add the report table"], WorkerState::Idle).await;
    let id = drafted_request(&h, 1, "The report needs a chart.", "Chart of the report").await;

    let (status, refused) = h
        .http(
            Method::POST,
            &format!("{BASE}/requests/{id}/close"),
            Some(&json!({"reason": "Not needed."})),
            HUMAN,
        )
        .await;
    assert_eq!(status, StatusCode::FORBIDDEN, "{refused}");
    assert_eq!(refused["error"]["code"], "requester_required");

    h.call("web-lead", "stop_worker", json!({"name": TASK_WORKER}))
        .await;
    until_state(&h, TASK_WORKER, WorkerState::Stopped).await;
    assert_eq!(notices(&h, MAIN, &id, 1).await, 0, "its session still runs");
    h.disconnect(TASK_WORKER).await;
    assert_eq!(notices(&h, "web-lead", &id, 1).await, 1);
    assert_eq!(notices(&h, MAIN, &id, 1).await, 1);
    let refused = h
        .refused(
            "review",
            "close_request",
            json!({"id": id, "reason": "Not needed."}),
        )
        .await;
    assert_eq!(refused["code"], "requester_required");
    assert!(
        refused["hint"]
            .as_str()
            .unwrap()
            .contains("its starter, the main agent or a human"),
        "{refused}"
    );

    let (status, closed) = h
        .http(
            Method::POST,
            &format!("{BASE}/requests/{id}/close"),
            Some(&json!({"reason": "Not needed."})),
            HUMAN,
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{closed}");
    assert_eq!(closed["request"]["state"], "closed");
    assert!(draft_items(&h).await.is_empty());
}

/// Acceptance 88, a parked requester: the web lead parks the task worker after its draft is ready, and its session ends, but the park keeps the draft with the worker and its starter, so nobody is told and Needs you lists nothing. A plain stop of the parked worker ends the park, and that write tells the starter and the main agent once.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn acceptance_88_a_parked_requester_keeps_its_draft_until_its_park_ends() {
    let fake = FakeClaude::new("result");
    let mut h = task_worker_for(&fake, &["Add the report table"], WorkerState::Idle).await;
    let id = drafted_request(&h, 1, "The report needs a legend.", "Legend of the report").await;

    h.call(
        "web-lead",
        "stop_worker",
        json!({"name": TASK_WORKER, "wait_for": "my go after the design review"}),
    )
    .await;
    until_state(&h, TASK_WORKER, WorkerState::Stopped).await;
    h.disconnect(TASK_WORKER).await;
    assert_eq!(notices(&h, "web-lead", &id, 1).await, 0);
    assert_eq!(notices(&h, MAIN, &id, 1).await, 0);
    assert!(draft_items(&h).await.is_empty(), "the park speaks for it");
    let refused = h
        .refused(
            MAIN,
            "approve_request_draft",
            json!({"id": id, "expected_version": 1}),
        )
        .await;
    assert_eq!(refused["code"], "requester_required");

    h.call("web-lead", "stop_worker", json!({"name": TASK_WORKER}))
        .await;
    assert_eq!(notices(&h, "web-lead", &id, 1).await, 1);
    assert_eq!(notices(&h, MAIN, &id, 1).await, 1);
    assert_eq!(draft_items(&h).await.len(), 1);
}

/// Acceptance 88, the stopped reviewer: the reviewer that the review lead started asks for work during its review, and fold stops it after its verdict. The draft that the main agent writes afterwards goes to the review lead and the main agent at once, the web's Needs you shows it with the reviewer and who decides, and the main agent approves it.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn acceptance_88_the_draft_of_a_stopped_reviewer_goes_to_the_review_lead_and_main() {
    let fake = FakeClaude::new("result");
    let (mut h, _work) = proposed_by_a_task_worker(&fake, &[("page.html", "<p>page</p>\n")]).await;
    h.call(MAIN, "start_worker", json!({"role": "review_lead"}))
        .await;
    until_state(&h, "review-lead", WorkerState::Idle).await;
    h.connect("review-lead").await;
    h.call(
        "review-lead",
        "start_worker",
        json!({"role": "reviewer", "proposals": ["P-1"]}),
    )
    .await;
    until_state(&h, REVIEWER, WorkerState::Idle).await;
    h.connect(REVIEWER).await;
    let created = h
        .call(
            REVIEWER,
            "create_request",
            json!({"body": "The page has no title; every page needs one."}),
        )
        .await;
    assert_eq!(created["id"], "RQ-1");
    h.call(
        REVIEWER,
        "submit_review",
        json!({"id": "P-1", "version": 1, "verdict": "approve", "body": "Looks right."}),
    )
    .await;
    until_state(&h, REVIEWER, WorkerState::Stopped).await;
    h.disconnect(REVIEWER).await;

    h.call(
        MAIN,
        "claim_request",
        json!({"id": "RQ-1", "kind": "feature", "title": "Page titles"}),
    )
    .await;
    submit(&h, "RQ-1", 1).await;
    assert_eq!(notices(&h, "review-lead", "RQ-1", 1).await, 1);
    assert_eq!(notices(&h, MAIN, "RQ-1", 1).await, 1);

    let (status, listed) = h
        .http(Method::GET, &format!("{BASE}/needs-you"), None, HUMAN)
        .await;
    assert_eq!(status, StatusCode::OK, "{listed}");
    let drafts: Vec<&Value> = listed["items"]
        .as_array()
        .unwrap()
        .iter()
        .filter(|item| item["kind"] == "request_draft")
        .collect();
    assert_eq!(drafts.len(), 1, "{listed}");
    assert_eq!(drafts[0]["request"], "RQ-1");
    assert_eq!(drafts[0]["agent"], REVIEWER);
    assert_eq!(drafts[0]["human"], Value::Null);
    assert_eq!(drafts[0]["title"], "Page titles");
    assert_eq!(
        drafts[0]["reason"],
        "its requester has stopped: the main agent or a human approves the draft, asks for changes or closes the request"
    );

    let approved = h
        .call(
            MAIN,
            "approve_request_draft",
            json!({"id": "RQ-1", "expected_version": 1}),
        )
        .await;
    assert_eq!(approved["state"], "approved", "{approved}");
}

/// Acceptance 88, a starter that is no agent: a stopped reviewer whose stored starter names no registered agent still hands its draft to the main agent, and the draft is written.
#[tokio::test]
async fn acceptance_88_a_starter_that_is_no_agent_leaves_the_notice_to_main() {
    let mut h = Harness::start_without_roles().await;
    h.make_main("frontend").await;
    give_role(&h.handle.store, "backend", Role::Reviewer, None).await;
    h.call(
        "backend",
        "create_request",
        json!({"body": "Saving an empty title fails."}),
    )
    .await;
    h.disconnect("backend").await;
    h.call(
        "frontend",
        "claim_request",
        json!({"id": "RQ-1", "kind": "bug", "title": "Empty title"}),
    )
    .await;
    let drafted = h
        .call(
            "frontend",
            "submit_request_draft",
            json!({
                "id": "RQ-1",
                "cards": [{"key": "c1", "title": "Refuse an empty title", "description": "Do it.\n\n**Acceptance**: a test shows it."}],
            }),
        )
        .await;
    assert_eq!(drafted["version"], 1, "{drafted}");
    assert_eq!(notices(&h, "frontend", "RQ-1", 1).await, 1);
}
