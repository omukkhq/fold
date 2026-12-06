#![cfg(test)]

use axum::http::{Method, StatusCode};
use fold_core::WorkerState;
use fold_daemon::services::tasks::{FOLD, HUMANS, WaitKind};
use fold_store::testing::eventually;
use serde_json::{Value, json};

use crate::auto_integrate::{approve, reviewer};
use crate::common::acceptance::{HUMAN, Harness, SLUG, WAIT};
use crate::common::intents::Covering as _;
use crate::proposal_tools_support::{Fixture, human, t};
use crate::worker_park::parked_worker;
use crate::worker_resume::{MAIN, TASK_WORKER, task_worker_for};
use crate::workers_support::FakeClaude;

fn path(rest: &str) -> String {
    format!("/api/v1/projects/{SLUG}{rest}")
}

/// The `waits_for` of `task` as `agent` reads it with `get_task`.
async fn waits(h: &Harness, agent: &str, task: &str) -> Value {
    h.call(agent, "get_task", json!({"id": task})).await["waits_for"].clone()
}

/// The `waits_for` of `task` on the task route.
async fn waits_on_route(h: &Harness, task: &str) -> Value {
    let (status, view) = h
        .http(Method::GET, &path(&format!("/tasks/{task}")), None, HUMAN)
        .await;
    assert_eq!(status, StatusCode::OK, "{view}");
    view["waits_for"].clone()
}

/// The kind, item, next and position of a `waits_for`; `since` must be a time.
fn shape(wait: &Value) -> (&str, &str, &str, Value) {
    assert!(wait["since"].as_i64().is_some_and(|at| at > 0), "{wait}");
    (
        wait["kind"].as_str().unwrap(),
        wait["item"].as_str().unwrap(),
        wait["next"].as_str().unwrap(),
        wait["position"].clone(),
    )
}

/// `waits_for` of `task` read by `agent` once its kind is `kind`.
async fn until_kind(h: &Harness, agent: &str, task: &str, kind: &str) -> Value {
    eventually(WAIT, async || {
        let wait = waits(h, agent, task).await;
        if wait["kind"] == kind {
            Ok(wait)
        } else {
            Err(wait)
        }
    })
    .await
}

#[tokio::test]
async fn a_task_waits_for_its_prerequisite_and_then_for_the_hold_upstream() {
    let h = Harness::start().await;
    let api = h.create_task("frontend", "Build the API").await;
    let created = h
        .call(
            "backend",
            "create_task",
            json!({"title": "Show the API", "labels": Harness::work_labels_of("backend"), "needs": [api]}),
        )
        .await;
    let page = created["id"].as_str().unwrap().to_owned();
    assert_eq!(
        waits(&h, "backend", &api).await,
        Value::Null,
        "Todo, nobody started it"
    );

    let wait = waits(&h, "backend", &page).await;
    assert_eq!(
        shape(&wait),
        ("dependency", api.as_str(), "frontend", Value::Null),
        "the lead of the prerequisite's area acts next"
    );
    assert_eq!(
        waits_on_route(&h, &page).await,
        wait,
        "the route says the same"
    );

    let (status, held) = h
        .http(
            Method::PUT,
            &path(&format!("/tasks/{api}/hold")),
            Some(&json!({"reason": "Wait for the schema review"})),
            HUMAN,
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{held}");
    assert_eq!(held["waits_for"]["kind"], "hold", "{held}");
    for task in [&api, &page] {
        let wait = waits(&h, "backend", task).await;
        assert_eq!(
            shape(&wait),
            ("hold", api.as_str(), HUMANS, Value::Null),
            "{task}"
        );
    }
}

#[tokio::test]
async fn an_ask_about_the_task_waits_for_the_human_it_asks() {
    let h = Harness::start().await;
    let task = h.create_task("frontend", "Build the API").await;
    let ask = h
        .send_with(
            "frontend",
            json!({"to": [format!("human:{HUMAN}")], "body": "Which port?", "asks_human": true, "task": task}),
        )
        .await;
    let wait = waits(&h, "frontend", &task).await;
    assert_eq!(
        shape(&wait),
        ("ask", ask.as_str(), "human:ana", Value::Null)
    );
}

#[tokio::test]
async fn a_reviewers_ask_about_the_open_proposal_waits_for_the_human_it_asks() {
    let h = Harness::start().await;
    let task = h.create_task("frontend", "Build the API").await;
    let work = h.start_work("frontend", &task).await;
    work.write(&[("src/api.rs", "pub fn api() {}\n")]);
    let proposal = h.propose("frontend", &work, "Build the API").await;
    h.give_review("review", &proposal).await;
    let ask = h
        .send_with(
            "review",
            json!({"to": [format!("human:{HUMAN}")], "body": "Which port?", "asks_human": true, "proposal": proposal}),
        )
        .await;
    let wait = waits(&h, "frontend", &task).await;
    assert_eq!(
        shape(&wait),
        ("ask", ask.as_str(), "human:ana", Value::Null),
        "the ask names only the proposal, not the task"
    );
}

#[tokio::test]
async fn an_open_proposal_waits_for_its_reviewer_and_after_a_request_for_changes_for_its_author() {
    let h = Harness::start().await;
    let task = h.create_task("frontend", "Build the API").await;
    let work = h.start_work("frontend", &task).await;
    work.write(&[("src/api.rs", "pub fn api() {}\n")]);
    let proposal = h.propose("frontend", &work, "Build the API").await;
    let wait = waits(&h, "frontend", &task).await;
    assert_eq!(
        shape(&wait),
        ("review_turn", proposal.as_str(), HUMANS, Value::Null),
        "no reviewer, review lead or main agent yet"
    );

    h.give_review("review", &proposal).await;
    let wait = waits(&h, "frontend", &task).await;
    assert_eq!(shape(&wait).2, "review", "the review claim holder");

    let version = h.version_of("review", &proposal).await;
    h.call(
        "review",
        "submit_review",
        json!({"id": proposal, "version": version, "verdict": "request_changes", "body": "Name the port."}),
    )
    .await;
    let wait = waits(&h, "frontend", &task).await;
    assert_eq!(
        shape(&wait),
        ("review_turn", proposal.as_str(), "frontend", Value::Null),
        "the author's claim holder"
    );
}

#[tokio::test]
async fn an_approved_proposal_waits_at_its_place_in_the_integration_queue() {
    let fx = Fixture::new().await;
    let review = reviewer(&fx, "review").await;
    let frontend = fx.agent("frontend").await;
    let backend = fx.agent("backend").await;
    fx.proposal(&frontend, 1, "pub fn y() {}\n").await;
    fx.workspaces()
        .create_workspace(&backend, t(2))
        .await
        .unwrap();
    fx.write(2, "README.md", "# demo, exported\n");
    fx.reviews()
        .create_proposal_covering(&backend, t(2), "Export it", None)
        .await
        .unwrap()
        .detail()
        .unwrap();
    approve(&fx, &review, 2).await;
    approve(&fx, &review, 1).await;

    let wait = fx.reviews().waits_for(t(2)).await.unwrap().unwrap();
    assert_eq!(wait.kind, WaitKind::Integration);
    assert_eq!(wait.item, "P-2");
    assert_eq!(wait.next, FOLD);
    assert_eq!(wait.position, Some(2), "number order");
}

#[tokio::test]
async fn a_marked_task_waits_for_the_named_human_after_the_reviewer_approved() {
    let fx = Fixture::new().await;
    let review = reviewer(&fx, "review").await;
    let frontend = fx.agent("frontend").await;
    fx.reviews()
        .require_human_review(
            &human("tanim"),
            t(1),
            Some(fold_core::HumanName::parse("tanim").unwrap()),
            "touches the billing",
        )
        .await
        .unwrap();
    fx.proposal(&frontend, 1, "pub fn y() {}\n").await;
    let before = fx.reviews().waits_for(t(1)).await.unwrap().unwrap();
    assert_eq!(
        (before.kind, before.next.as_str()),
        (WaitKind::ReviewTurn, HUMANS),
        "a reviewer agent approves first"
    );

    approve(&fx, &review, 1).await;
    let wait = fx.reviews().waits_for(t(1)).await.unwrap().unwrap();
    assert_eq!(wait.kind, WaitKind::HumanMark);
    assert_eq!(wait.item, "P-1");
    assert_eq!(wait.next, "human:tanim");
    assert_eq!(wait.position, None);
}

#[tokio::test]
async fn a_task_of_main_waits_for_the_human_mark_and_then_for_the_main_agents_approval() {
    let mut h = Harness::start_without_leads().await;
    h.make_main("frontend").await;
    h.lead_area("backend").await;
    let created = h
        .call(
            "frontend",
            "create_task",
            json!({"title": "Write the agent notes", "labels": ["main"]}),
        )
        .await;
    let task = created["id"].as_str().unwrap().to_owned();
    let work = h.start_work("frontend", &task).await;
    work.write(&[("AGENTS.md", "# Notes\n")]);
    let proposal = h.propose("frontend", &work, "Write the agent notes").await;
    let wait = waits(&h, "frontend", &task).await;
    assert_eq!(
        shape(&wait),
        ("human_mark", proposal.as_str(), HUMANS, Value::Null)
    );

    let (status, cleared) = h
        .http(
            Method::DELETE,
            &path(&format!("/tasks/{task}/human-review")),
            None,
            HUMAN,
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{cleared}");
    let wait = waits(&h, "frontend", &task).await;
    assert_eq!(
        shape(&wait),
        ("main_approval", proposal.as_str(), "frontend", Value::Null)
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_parked_worker_makes_its_task_wait_for_the_agent_that_parked_it() {
    let fake = FakeClaude::new("result");
    let (h, work) = parked_worker(&fake).await;
    let wait = waits(&h, MAIN, &work.task).await;
    assert_eq!(
        shape(&wait),
        ("worker_parked", TASK_WORKER, "web-lead", Value::Null)
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_permission_question_of_the_claim_holder_waits_for_the_humans() {
    let fake = FakeClaude::new("permission_request");
    let h = task_worker_for(&fake, &["Draw the page"], WorkerState::Working).await;
    let wait = until_kind(&h, MAIN, "T-1", "permission_question").await;
    let (status, list) = h
        .socket(Method::GET, &path("/worker-questions"), None)
        .await;
    assert_eq!(status, StatusCode::OK, "{list}");
    let own = list["items"]
        .as_array()
        .unwrap()
        .iter()
        .find(|question| question["worker"] == TASK_WORKER)
        .expect("the task worker's question")["id"]
        .clone();
    assert_eq!(
        shape(&wait),
        (
            "permission_question",
            own.as_str().unwrap(),
            HUMANS,
            Value::Null
        ),
        "the claim holder's question, not its lead's"
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_queued_task_worker_start_waits_at_its_place() {
    let fake = FakeClaude::new("result");
    let h = task_worker_for(&fake, &["Draw the page"], WorkerState::Idle).await;
    let config = std::path::Path::new(h.root()).join(".fold/config.toml");
    std::fs::write(&config, "[workers]\ntask_worker = 1\n").unwrap();
    let created = h
        .call(
            MAIN,
            "create_task",
            json!({"title": "Draw the menu", "labels": ["ui"]}),
        )
        .await;
    let task = created["id"].as_str().unwrap().to_owned();
    let queued = h
        .call(
            "web-lead",
            "start_worker",
            json!({"role": "task_worker", "tasks": [task], "queue": true}),
        )
        .await;
    assert_eq!(queued["queued"], true, "{queued}");
    let wait = waits(&h, MAIN, &task).await;
    assert_eq!(
        shape(&wait),
        ("queue_position", task.as_str(), FOLD, json!(1))
    );
}
