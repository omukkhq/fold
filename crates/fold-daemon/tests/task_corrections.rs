#![cfg(test)]

use std::borrow::Cow;
use std::sync::Arc;

use axum::body::Body;
use axum::http::{Method, Request, StatusCode};
use fold_core::{
    Actor, HumanName, ProjectConfig, ProjectPaths, TaskId, TaskStatus, WorkerState, codes,
};
use fold_daemon::http::host::CLIENT_HEADER;
use fold_daemon::http::socket_router;
use fold_daemon::services::events::EventBus;
use fold_daemon::services::tasks::{ReopenFields, TaskError, TaskService};
use fold_store::testing::TestProject;
use http_body_util::BodyExt;
use serde_json::{Value, json};
use sqlx::Connection;
use sqlx::migrate::Migrator;
use sqlx::sqlite::{SqliteConnectOptions, SqliteConnection};
use tower::ServiceExt;

use crate::common::acceptance::{HUMAN, Harness, SLUG, StoredEvent, assert_in_order};
use crate::common::invariants::assert_consistent;
use crate::project_pause::until_not_running;
use crate::worker_resume::{
    MAIN, TASK_WORKER, proposed_by_a_task_worker, task_worker_for, until_state, worker,
};
use crate::workers_support::FakeClaude;

const LEAD: &str = "web-lead";
const WORDS: &str = "T-1 went the wrong way, send it back to To-do";

async fn http_post(harness: &Harness, path: &str) -> (StatusCode, Value) {
    harness
        .http(
            Method::POST,
            &format!("/api/v1/projects/{SLUG}/{path}"),
            None,
            HUMAN,
        )
        .await
}

/// The task view of `id` as the human [`HUMAN`] reads it.
async fn view_of(harness: &Harness, id: &str) -> Value {
    let (status, view) = harness
        .http(
            Method::GET,
            &format!("/api/v1/projects/{SLUG}/tasks/{id}"),
            None,
            HUMAN,
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{view}");
    view
}

/// A request over the socket that names no human.
async fn unnamed(harness: &Harness, method: Method, path: &str) -> (StatusCode, Value) {
    let request = Request::builder()
        .header(CLIENT_HEADER, "test")
        .method(method)
        .uri(format!("/api/v1/projects/{SLUG}/{path}"))
        .body(Body::empty())
        .unwrap();
    let response = socket_router(harness.state.clone())
        .oneshot(request)
        .await
        .unwrap();
    let status = response.status();
    let bytes = response.into_body().collect().await.unwrap().to_bytes();
    (status, serde_json::from_slice(&bytes).unwrap())
}

/// The view of `id` says `false` for `field`, and in the same state `route` refuses with `code` and `reason`.
async fn assert_not_offered(
    harness: &Harness,
    id: &str,
    (field, route): (&str, &str),
    (status, code): (StatusCode, &str),
    reason: Option<&str>,
) {
    let view = view_of(harness, id).await;
    assert_eq!(view[field], false, "{view}");
    let (answered, refused) = http_post(harness, &format!("tasks/{id}/{route}")).await;
    assert_eq!(answered, status, "{refused}");
    assert_eq!(refused["error"]["code"], code, "{refused}");
    assert_eq!(
        refused["error"]["details"]["reason"].as_str(),
        reason,
        "{refused}"
    );
}

const SEND_BACK: (&str, &str) = ("can_send_back", "back-to-todo");
const REOPEN: (&str, &str) = ("can_reopen", "reopen");

async fn task(harness: &Harness, id: &str) -> Value {
    harness.call(MAIN, "get_task", json!({"id": id})).await
}

fn of_kind<'a>(events: &'a [StoredEvent], kind: &str) -> Vec<&'a StoredEvent> {
    events.iter().filter(|event| event.kind == kind).collect()
}

/// A project with the main agent, area `web` over label `ui`, its lead, the human task `T-1`, `T-2` that needs it, and the human [`HUMAN`] known.
async fn with_a_human_task(fake: &FakeClaude) -> Harness {
    let mut harness = Harness::start_with_launcher(fake.launcher.clone()).await;
    fold_daemon::services::projects::ensure_human(
        harness.project.registry(),
        harness.project.clock(),
        &HumanName::parse(HUMAN).unwrap(),
    )
    .await
    .unwrap();
    harness.make_main(MAIN).await;
    harness
        .call(MAIN, "create_label", json!({"name": "ui", "color": "sage"}))
        .await;
    harness
        .call(MAIN, "define_area", json!({"name": "web", "label": "ui"}))
        .await;
    harness
        .call(
            MAIN,
            "create_task",
            json!({"title": "Verify the app on Meta", "labels": ["ui"], "kind": "human"}),
        )
        .await;
    harness
        .call(
            MAIN,
            "create_task",
            json!({"title": "Wire the Meta login", "labels": ["ui"], "needs": ["T-1"]}),
        )
        .await;
    harness
        .call(
            MAIN,
            "start_worker",
            json!({"role": "area_lead", "area": "web"}),
        )
        .await;
    harness.connect(LEAD).await;
    harness
}

#[tokio::test]
async fn back_to_todo_while_paused_stops_the_task_worker_abandons_the_workspace_and_releases_the_claim()
 {
    let fake = FakeClaude::new("result");
    let harness = task_worker_for(&fake, &["Draw the page"], WorkerState::Idle).await;
    let work = harness.start_work(TASK_WORKER, "T-1").await;
    work.write(&[("page.html", "<p>page</p>\n")]);
    harness.call(MAIN, "pause_project", json!({})).await;
    until_not_running(&harness, TASK_WORKER).await;

    for (agent, arguments, code) in [
        (MAIN, json!({"task": "T-1"}), codes::USER_WORDS_REQUIRED),
        (
            MAIN,
            json!({"task": "T-1", "user_words": " \u{200B} "}),
            codes::USER_WORDS_REQUIRED,
        ),
        (
            MAIN,
            json!({"task": "T-1", "user_words": "w".repeat(2001)}),
            codes::INVALID_REQUEST,
        ),
        (
            LEAD,
            json!({"task": "T-1", "user_words": WORDS}),
            codes::MAIN_AGENT_REQUIRED,
        ),
        (
            TASK_WORKER,
            json!({"task": "T-1", "user_words": WORDS}),
            codes::MAIN_AGENT_REQUIRED,
        ),
        (
            MAIN,
            json!({"task": "T-9", "user_words": WORDS}),
            codes::TASK_NOT_FOUND,
        ),
    ] {
        let refused = harness.refused(agent, "back_to_todo", arguments).await;
        assert_eq!(refused["code"], code, "{agent}: {refused}");
    }
    assert_eq!(task(&harness, "T-1").await["claim"]["holder"], TASK_WORKER);

    let sent = harness
        .call(
            MAIN,
            "back_to_todo",
            json!({"task": "T-1", "user_words": WORDS}),
        )
        .await;
    assert_eq!(
        sent,
        json!({
            "task": "T-1",
            "status": "todo",
            "released": TASK_WORKER,
            "stopped": true,
            "workspace": work.workspace,
            "proposal": null,
        })
    );
    let view = task(&harness, "T-1").await;
    assert_eq!(view["status"], "todo", "{view}");
    assert_eq!(view["claim"], Value::Null, "{view}");
    let workspace = harness
        .call(MAIN, "get_workspace", json!({"ws": work.workspace}))
        .await;
    assert_eq!(workspace["state"], "abandoned", "{workspace}");
    assert_eq!(
        worker(&harness, TASK_WORKER).await.state,
        WorkerState::Stopped
    );
    let events = harness.events().await;
    let released = of_kind(&events, "claim.released");
    assert_eq!(released.len(), 1);
    assert_eq!(released[0].actor, MAIN);
    assert_eq!(released[0].data["reason"], "released");
    assert_eq!(released[0].data["worker"], TASK_WORKER);
    assert_eq!(released[0].data["user_words"], WORDS);
    assert_eq!(
        of_kind(&events, "workspace.abandoned")[0].data["reason"],
        "sent back to To-do"
    );

    let again = harness
        .refused(
            MAIN,
            "back_to_todo",
            json!({"task": "T-1", "user_words": WORDS}),
        )
        .await;
    assert_eq!(again["code"], codes::NOT_CLAIMED, "{again}");

    harness.call(MAIN, "resume_project", json!({})).await;
    assert_eq!(
        worker(&harness, TASK_WORKER).await.state,
        WorkerState::Stopped
    );
    assert_eq!(
        fake.runs_of(TASK_WORKER).len(),
        1,
        "the resume runs no worker sent back"
    );
    assert_consistent(&harness.project).await;
}

#[tokio::test]
async fn a_human_sends_a_proposed_task_back_to_todo_and_its_proposal_closes() {
    let fake = FakeClaude::new("result");
    let (harness, work) = proposed_by_a_task_worker(&fake, &[("page.html", "<p>page</p>\n")]).await;

    let (status, view) = http_post(&harness, "tasks/T-1/back-to-todo").await;
    assert_eq!(status, StatusCode::OK, "{view}");
    assert_eq!(view["status"], "todo", "{view}");
    let proposal = harness
        .call(MAIN, "get_proposal", json!({"id": "P-1"}))
        .await;
    assert_eq!(proposal["state"], "closed", "{proposal}");
    let workspace = harness
        .call(MAIN, "get_workspace", json!({"ws": work.workspace}))
        .await;
    assert_eq!(workspace["state"], "abandoned", "{workspace}");
    let events = harness.events().await;
    let closed = of_kind(&events, "proposal.closed");
    assert_eq!(closed[0].actor, format!("human:{HUMAN}"));
    assert_eq!(closed[0].data["reason"], "sent back to To-do");
    let released = of_kind(&events, "claim.released");
    let released = released
        .iter()
        .find(|event| event.data["kind"] == "implementation")
        .unwrap();
    assert!(
        released.data.get("user_words").is_none(),
        "{:?}",
        released.data
    );

    let (status, again) = http_post(&harness, "tasks/T-1/back-to-todo").await;
    assert_eq!(status, StatusCode::NOT_FOUND, "{again}");
    assert_eq!(again["error"]["code"], codes::NOT_CLAIMED);
    assert_consistent(&harness.project).await;
}

#[tokio::test]
async fn a_done_human_task_reopens_its_dependents_wait_again_and_it_completes_a_second_time() {
    let fake = FakeClaude::new("result");
    let harness = with_a_human_task(&fake).await;
    let (status, done) = http_post(&harness, "tasks/T-1/complete").await;
    assert_eq!(status, StatusCode::OK, "{done}");
    assert_eq!(task(&harness, "T-2").await["status"], "todo");

    let words = "I marked T-1 Done by mistake, open it again";
    for (agent, arguments, code) in [
        (MAIN, json!({"task": "T-1"}), codes::USER_WORDS_REQUIRED),
        (
            LEAD,
            json!({"task": "T-1", "user_words": words}),
            codes::MAIN_AGENT_REQUIRED,
        ),
        (
            MAIN,
            json!({"task": "T-2", "user_words": words}),
            codes::TASK_NOT_DONE,
        ),
    ] {
        let refused = harness.refused(agent, "reopen_task", arguments).await;
        assert_eq!(refused["code"], code, "{agent}: {refused}");
    }

    let reopened = harness
        .call(
            MAIN,
            "reopen_task",
            json!({"task": "T-1", "user_words": words}),
        )
        .await;
    assert_eq!(reopened, json!({"task": "T-1", "status": "todo"}));
    assert_eq!(task(&harness, "T-2").await["status"], "backlog");
    let open = harness
        .refused(
            MAIN,
            "reopen_task",
            json!({"task": "T-1", "user_words": words}),
        )
        .await;
    assert_eq!(open["code"], codes::TASK_NOT_DONE, "{open}");

    let again = harness
        .call(MAIN, "complete_task", json!({"id": "T-1"}))
        .await;
    assert_eq!(again["status"], "done", "{again}");
    assert_eq!(task(&harness, "T-2").await["status"], "todo");
    let (status, by_human) = http_post(&harness, "tasks/T-1/reopen").await;
    assert_eq!(status, StatusCode::OK, "{by_human}");
    assert_eq!(by_human["status"], "todo", "{by_human}");
    let (status, not_done) = http_post(&harness, "tasks/T-1/reopen").await;
    assert_eq!(status, StatusCode::CONFLICT, "{not_done}");
    assert_eq!(not_done["error"]["code"], codes::TASK_NOT_DONE);

    let events = harness.events().await;
    let reopens = of_kind(&events, "task.reopened");
    assert_eq!(reopens.len(), 2);
    assert_eq!(reopens[0].actor, MAIN);
    assert_eq!(reopens[0].task.as_deref(), Some("T-1"));
    assert_eq!(reopens[0].data, json!({"user_words": words}));
    assert_eq!(reopens[1].actor, format!("human:{HUMAN}"));
    assert_eq!(reopens[1].data, json!({}));
    let of_t1: Vec<StoredEvent> = events
        .into_iter()
        .filter(|event| event.task.as_deref() == Some("T-1"))
        .collect();
    assert_in_order(
        &of_t1,
        &[
            "task.completed",
            "task.reopened",
            "task.status_changed",
            "task.completed",
            "task.reopened",
            "task.status_changed",
        ],
    );
    assert_consistent(&harness.project).await;
}

#[tokio::test]
async fn the_task_view_lists_each_reopen_newest_first_and_an_unreopened_task_lists_none() {
    let fake = FakeClaude::new("result");
    let harness = with_a_human_task(&fake).await;
    assert_eq!(view_of(&harness, "T-1").await["reopens"], json!([]));

    let (status, done) = http_post(&harness, "tasks/T-1/complete").await;
    assert_eq!(status, StatusCode::OK, "{done}");
    let words = "I marked T-1 Done by mistake, open it again";
    let reopened = harness
        .call(
            MAIN,
            "reopen_task",
            json!({"task": "T-1", "user_words": words}),
        )
        .await;
    assert_eq!(reopened["status"], "todo");
    harness
        .call(MAIN, "complete_task", json!({"id": "T-1"}))
        .await;
    let (status, by_human) = http_post(&harness, "tasks/T-1/reopen").await;
    assert_eq!(status, StatusCode::OK, "{by_human}");

    let view = view_of(&harness, "T-1").await;
    let reopens = view["reopens"].as_array().unwrap();
    assert_eq!(reopens.len(), 2, "{view}");
    assert_eq!(reopens[0]["by"], format!("human:{HUMAN}"), "{view}");
    assert_eq!(reopens[1]["by"], MAIN, "{view}");
    for reopen in reopens {
        assert!(reopen["at"].is_i64(), "{view}");
        for part in ["defect", "how_found", "evidence"] {
            assert!(reopen[part].is_null(), "{view}");
        }
        assert_eq!(reopen.as_object().unwrap().len(), 5, "{view}");
    }
    assert!(reopens[0]["at"].as_i64() >= reopens[1]["at"].as_i64());
    assert!(!view.to_string().contains(words), "{view}");
    assert_eq!(view_of(&harness, "T-2").await["reopens"], json!([]));
    assert_consistent(&harness.project).await;
}

#[tokio::test]
async fn a_human_child_of_a_done_parent_does_not_reopen_and_nothing_changes() {
    let fake = FakeClaude::new("result");
    let harness = with_a_human_task(&fake).await;
    harness
        .call(
            MAIN,
            "create_task",
            json!({"title": "Launch on Meta", "labels": ["ui"]}),
        )
        .await;
    let item = harness
        .call(
            MAIN,
            "add_checklist_item",
            json!({"task": "T-3", "linked_task": "T-1"}),
        )
        .await;
    let (status, _) = http_post(&harness, "tasks/T-1/complete").await;
    assert_eq!(status, StatusCode::OK);
    let parent = task(&harness, "T-3").await;
    assert_eq!(parent["status"], "done", "the container rule completes it");
    assert_not_offered(
        &harness,
        "T-1",
        REOPEN,
        (StatusCode::CONFLICT, codes::TASK_CLOSED),
        Some("done_parent"),
    )
    .await;
    let before = harness.events().await.len();

    let refused = harness
        .refused(
            MAIN,
            "reopen_task",
            json!({"task": "T-1", "user_words": "open T-1 again"}),
        )
        .await;
    assert_eq!(refused["code"], codes::TASK_CLOSED, "{refused}");
    assert_eq!(refused["details"]["reason"], "done_parent");
    assert_eq!(refused["details"]["parent"], "T-3");
    assert!(
        refused["hint"].as_str().unwrap().contains("create_task"),
        "{refused}"
    );
    let (status, by_human) = http_post(&harness, "tasks/T-1/reopen").await;
    assert_eq!(status, StatusCode::CONFLICT, "{by_human}");
    assert_eq!(by_human["error"]["details"]["reason"], "done_parent");

    assert_eq!(task(&harness, "T-1").await["status"], "done");
    assert_eq!(task(&harness, "T-3").await, parent);
    let written = harness.command_events_since(before).await;
    assert!(written.is_empty(), "{item}: {written:?}");
    assert_consistent(&harness.project).await;
}

#[tokio::test]
async fn a_reopen_unticks_the_linked_item_of_an_open_parent() {
    let fake = FakeClaude::new("result");
    let harness = with_a_human_task(&fake).await;
    harness
        .call(
            MAIN,
            "create_task",
            json!({"title": "Launch on Meta", "labels": ["ui"]}),
        )
        .await;
    let linked = harness
        .call(
            MAIN,
            "add_checklist_item",
            json!({"task": "T-3", "linked_task": "T-1"}),
        )
        .await;
    harness
        .call(
            MAIN,
            "add_checklist_item",
            json!({"task": "T-3", "text": "Write the launch post"}),
        )
        .await;
    let (status, _) = http_post(&harness, "tasks/T-1/complete").await;
    assert_eq!(status, StatusCode::OK);
    let ticked = task(&harness, "T-3").await;
    assert_eq!(
        ticked["progress"],
        json!({"done": 1, "total": 2}),
        "{ticked}"
    );
    let child = view_of(&harness, "T-1").await;
    assert_eq!(child["can_reopen"], true, "{child}");

    let (status, reopened) = http_post(&harness, "tasks/T-1/reopen").await;
    assert_eq!(status, StatusCode::OK, "{reopened}");
    let parent = task(&harness, "T-3").await;
    assert_eq!(
        parent["progress"],
        json!({"done": 0, "total": 2}),
        "{parent}"
    );
    assert_eq!(parent["status"], "backlog", "{parent}");
    let events = harness.events().await;
    let unticked = of_kind(&events, "checklist.item_updated");
    let unticked = unticked.last().unwrap();
    assert_eq!(unticked.task.as_deref(), Some("T-3"));
    assert_eq!(unticked.data["item"], linked["item"]);
    assert_eq!(unticked.data["fields"], json!(["done"]));
    assert_consistent(&harness.project).await;
}

#[tokio::test]
async fn a_task_view_offers_a_send_back_only_when_the_route_takes_it() {
    let fake = FakeClaude::new("result");
    let (harness, _work) =
        proposed_by_a_task_worker(&fake, &[("page.html", "<p>page</p>\n")]).await;

    let claimed = view_of(&harness, "T-1").await;
    assert_eq!(claimed["can_send_back"], true, "{claimed}");
    assert_not_offered(
        &harness,
        "T-1",
        REOPEN,
        (StatusCode::CONFLICT, codes::TASK_NOT_DONE),
        None,
    )
    .await;
    let (status, view) = unnamed(&harness, Method::GET, "tasks/T-1").await;
    assert_eq!(status, StatusCode::OK, "{view}");
    assert_eq!(view["can_send_back"], false, "{view}");
    let (status, refused) = unnamed(&harness, Method::POST, "tasks/T-1/back-to-todo").await;
    assert_eq!(status, StatusCode::UNAUTHORIZED, "{refused}");
    assert_eq!(refused["error"]["code"], codes::HUMAN_NAME_REQUIRED);

    let (status, sent) = http_post(&harness, "tasks/T-1/back-to-todo").await;
    assert_eq!(status, StatusCode::OK, "{sent}");
    assert_eq!(sent["can_send_back"], false, "{sent}");
    assert_not_offered(
        &harness,
        "T-1",
        SEND_BACK,
        (StatusCode::NOT_FOUND, codes::NOT_CLAIMED),
        None,
    )
    .await;

    harness
        .call(MAIN, "archive_task", json!({"id": "T-1"}))
        .await;
    assert_not_offered(
        &harness,
        "T-1",
        SEND_BACK,
        (StatusCode::CONFLICT, codes::TASK_CLOSED),
        Some("archived"),
    )
    .await;
    assert_consistent(&harness.project).await;
}

#[tokio::test]
async fn a_task_view_offers_a_reopen_only_when_the_route_takes_it() {
    let fake = FakeClaude::new("result");
    let harness = with_a_human_task(&fake).await;

    assert_not_offered(
        &harness,
        "T-1",
        REOPEN,
        (StatusCode::CONFLICT, codes::TASK_NOT_DONE),
        None,
    )
    .await;
    assert_not_offered(
        &harness,
        "T-2",
        REOPEN,
        (StatusCode::CONFLICT, codes::TASK_NOT_DONE),
        None,
    )
    .await;

    let (status, done) = http_post(&harness, "tasks/T-1/complete").await;
    assert_eq!(status, StatusCode::OK, "{done}");
    assert_eq!(done["can_reopen"], true, "{done}");
    assert_not_offered(
        &harness,
        "T-1",
        SEND_BACK,
        (StatusCode::CONFLICT, codes::TASK_CLOSED),
        Some("done"),
    )
    .await;
    let (status, view) = unnamed(&harness, Method::GET, "tasks/T-1").await;
    assert_eq!(status, StatusCode::OK, "{view}");
    assert_eq!(view["can_reopen"], false, "{view}");
    let (status, refused) = unnamed(&harness, Method::POST, "tasks/T-1/reopen").await;
    assert_eq!(status, StatusCode::UNAUTHORIZED, "{refused}");
    assert_eq!(refused["error"]["code"], codes::HUMAN_NAME_REQUIRED);

    harness
        .call(MAIN, "archive_task", json!({"id": "T-1"}))
        .await;
    assert_not_offered(
        &harness,
        "T-1",
        REOPEN,
        (StatusCode::CONFLICT, codes::TASK_CLOSED),
        Some("archived"),
    )
    .await;
    assert_consistent(&harness.project).await;
}

#[tokio::test]
async fn back_to_todo_stops_a_running_task_worker() {
    let fake = FakeClaude::new("result");
    let harness = task_worker_for(&fake, &["Draw the page"], WorkerState::Idle).await;
    let work = harness.start_work(TASK_WORKER, "T-1").await;

    let sent = harness
        .call(
            MAIN,
            "back_to_todo",
            json!({"task": "T-1", "user_words": WORDS}),
        )
        .await;
    assert_eq!(sent["stopped"], true, "{sent}");
    assert_eq!(sent["workspace"], work.workspace.as_str(), "{sent}");
    until_not_running(&harness, TASK_WORKER).await;
    assert_eq!(
        worker(&harness, TASK_WORKER).await.state,
        WorkerState::Stopped
    );
    assert_eq!(task(&harness, "T-1").await["status"], "todo");
    assert_consistent(&harness.project).await;
}

#[tokio::test]
async fn a_task_worker_sent_back_is_told_whom_to_tell_when_it_opens_a_proposal() {
    let fake = FakeClaude::new("result");
    let harness = task_worker_for(&fake, &["Draw the page"], WorkerState::Idle).await;
    let work = harness.start_work(TASK_WORKER, "T-1").await;
    work.write(&[("page.html", "<p>page</p>\n")]);
    harness
        .call(
            MAIN,
            "back_to_todo",
            json!({"task": "T-1", "user_words": WORDS}),
        )
        .await;
    until_not_running(&harness, TASK_WORKER).await;

    let refused = harness
        .refused(
            TASK_WORKER,
            "create_proposal",
            json!({
                "task": "T-1",
                "title": "Draw the page",
                "intent": {
                    "summary": "Adds the page.",
                    "parts": [{"name": "Page", "does": "Adds page.html.", "files": ["page.html"]}],
                },
            }),
        )
        .await;
    assert_eq!(refused["code"], codes::NOT_CLAIM_HOLDER, "{refused}");
    assert_eq!(
        refused["hint"],
        "your task has no claim of yours: tell your lead or the main agent with send_message, then end your turn",
        "{refused}"
    );
    assert_consistent(&harness.project).await;
}

#[tokio::test]
async fn a_task_whose_report_waits_for_a_lead_check_is_not_sent_back() {
    let fake = FakeClaude::new("result");
    let mut harness = Harness::start_with_launcher(fake.launcher.clone()).await;
    fold_daemon::services::projects::ensure_human(
        harness.project.registry(),
        harness.project.clock(),
        &HumanName::parse(HUMAN).unwrap(),
    )
    .await
    .unwrap();
    harness.make_main(MAIN).await;
    harness
        .call(MAIN, "create_label", json!({"name": "ui", "color": "sage"}))
        .await;
    harness
        .call(MAIN, "define_area", json!({"name": "web", "label": "ui"}))
        .await;
    harness
        .call(
            MAIN,
            "create_task",
            json!({"title": "Update the screens in Pencil", "labels": ["ui"], "kind": "no_proposal"}),
        )
        .await;
    harness
        .call(
            MAIN,
            "start_worker",
            json!({"role": "area_lead", "area": "web"}),
        )
        .await;
    harness.connect(LEAD).await;
    harness
        .call(
            LEAD,
            "start_worker",
            json!({"role": "task_worker", "tasks": ["T-1"]}),
        )
        .await;
    until_state(&harness, TASK_WORKER, WorkerState::Idle).await;
    harness.connect(TASK_WORKER).await;
    harness
        .call(
            TASK_WORKER,
            "report_task",
            json!({"id": "T-1", "note": "Done."}),
        )
        .await;

    let refused = harness
        .refused(
            MAIN,
            "back_to_todo",
            json!({"task": "T-1", "user_words": WORDS}),
        )
        .await;
    assert_eq!(refused["code"], codes::INVALID_REQUEST, "{refused}");
    assert_eq!(refused["details"]["reason"], "reported");
    assert!(
        refused["hint"].as_str().unwrap().contains("send_back_task"),
        "{refused}"
    );
    assert_not_offered(
        &harness,
        "T-1",
        SEND_BACK,
        (StatusCode::BAD_REQUEST, codes::INVALID_REQUEST),
        Some("reported"),
    )
    .await;
    let view = task(&harness, "T-1").await;
    assert_eq!(view["status"], "review", "{view}");
    assert_eq!(view["claim"]["holder"], TASK_WORKER, "{view}");
    assert_consistent(&harness.project).await;
}

/// The parent task `T-2` that `with_a_done_code_task` links to `T-1`.
#[derive(Clone, Copy, PartialEq)]
enum Parent {
    None,
    /// `T-2` has no other step, so the container rule completes it with `T-1`.
    Done,
    /// `T-2` has a plain step beside the link, so it stays open.
    Open,
}

/// A project with the main agent, area `web` over label `ui`, its lead, and the `no_proposal` task `T-1` that the lead completed after its report; `parent` says whether the task `T-2` links `T-1` in its checklist first, and whether the container rule completes it.
async fn with_a_done_code_task(fake: &FakeClaude, parent: Parent) -> Harness {
    let mut harness = Harness::start_with_launcher(fake.launcher.clone()).await;
    fold_daemon::services::projects::ensure_human(
        harness.project.registry(),
        harness.project.clock(),
        &HumanName::parse(HUMAN).unwrap(),
    )
    .await
    .unwrap();
    harness.make_main(MAIN).await;
    harness
        .call(MAIN, "create_label", json!({"name": "ui", "color": "sage"}))
        .await;
    harness
        .call(MAIN, "define_area", json!({"name": "web", "label": "ui"}))
        .await;
    harness
        .call(
            MAIN,
            "create_task",
            json!({"title": "Update the screens in Pencil", "description": CODE_DESCRIPTION, "labels": ["ui"], "kind": "no_proposal"}),
        )
        .await;
    if parent != Parent::None {
        harness
            .call(
                MAIN,
                "create_task",
                json!({"title": "Launch on Meta", "labels": ["ui"]}),
            )
            .await;
        harness
            .call(
                MAIN,
                "add_checklist_item",
                json!({"task": "T-2", "linked_task": "T-1"}),
            )
            .await;
    }
    if parent == Parent::Open {
        harness
            .call(
                MAIN,
                "add_checklist_item",
                json!({"task": "T-2", "text": "Write the launch post"}),
            )
            .await;
    }
    harness
        .call(
            MAIN,
            "start_worker",
            json!({"role": "area_lead", "area": "web"}),
        )
        .await;
    harness.connect(LEAD).await;
    harness
        .call(
            LEAD,
            "start_worker",
            json!({"role": "task_worker", "tasks": ["T-1"]}),
        )
        .await;
    until_state(&harness, TASK_WORKER, WorkerState::Idle).await;
    harness.connect(TASK_WORKER).await;
    harness
        .call(
            TASK_WORKER,
            "report_task",
            json!({"id": "T-1", "note": "Done."}),
        )
        .await;
    let done = harness
        .call(LEAD, "complete_task", json!({"id": "T-1"}))
        .await;
    assert_eq!(done["status"], "done", "{done}");
    harness
}

const CODE_DESCRIPTION: &str = "Update the screens in Pencil: the login screen has a Meta button.";

/// The corrected description of the task that `with_a_done_code_task` makes: it changes the rule text and adds a dated entry with its source.
const CODE_CORRECTED: &str = "Update the screens in Pencil: the login screen has a Meta button and a Google button.\n\n**Decisions**\n- 2026-12-11: the login screen has a Google button too. By: the user. Source: the main agent's conversation. Replaces: a Meta button alone.";

const CODE_WORDS: &str = "T-1 has a defect, open it again";

fn reopen_arguments(words: bool, fields: &[(&str, &str)]) -> Value {
    let mut arguments = json!({"task": "T-1"});
    if words {
        arguments["user_words"] = json!(CODE_WORDS);
    }
    for (name, value) in fields {
        arguments[name] = json!(value);
    }
    arguments
}

const FULL_FIELDS: [(&str, &str); 4] = [
    ("defect", "the login screen has no Google button"),
    ("how_found", "a user asked for it"),
    ("evidence", "the screen of T-1 shows one button"),
    ("description", CODE_CORRECTED),
];

#[tokio::test]
async fn a_done_code_task_is_offered_a_reopen_and_each_refusal_names_a_step() {
    let fake = FakeClaude::new("result");
    let harness = with_a_done_code_task(&fake, Parent::None).await;
    let view = view_of(&harness, "T-1").await;
    assert_eq!(view["can_reopen"], true, "{view}");
    let before = harness.events().await.len();

    for (agent, step) in [(LEAD, "asks_human"), (TASK_WORKER, "asks_human")] {
        let refused = harness
            .refused(agent, "reopen_task", reopen_arguments(true, &FULL_FIELDS))
            .await;
        assert_eq!(refused["code"], codes::MAIN_AGENT_REQUIRED, "{refused}");
        assert!(
            refused["hint"].as_str().unwrap().contains(step),
            "{refused}"
        );
    }
    let no_words = harness
        .refused(MAIN, "reopen_task", reopen_arguments(false, &FULL_FIELDS))
        .await;
    assert_eq!(no_words["code"], codes::USER_WORDS_REQUIRED, "{no_words}");

    let without = |name: &str| -> Vec<(&'static str, &'static str)> {
        FULL_FIELDS
            .iter()
            .filter(|(field, _)| *field != name)
            .copied()
            .collect()
    };
    for missing in ["defect", "how_found", "evidence"] {
        let fields = without(missing);
        let refused = harness
            .refused(MAIN, "reopen_task", reopen_arguments(true, &fields))
            .await;
        assert_eq!(
            refused["code"],
            codes::TASK_REOPEN_REASON_MISSING,
            "{refused}"
        );
        assert_eq!(refused["details"]["part"], missing, "{refused}");
        assert!(refused["hint"].as_str().unwrap().contains("evidence"));
    }
    let no_description = without("description");
    let unchanged = harness
        .refused(MAIN, "reopen_task", reopen_arguments(true, &no_description))
        .await;
    assert_eq!(
        unchanged["code"],
        codes::TASK_REOPEN_DESCRIPTION_UNCHANGED,
        "{unchanged}"
    );
    let no_entry = harness
        .refused(
            MAIN,
            "reopen_task",
            reopen_arguments(
                true,
                &[
                    ("defect", "bug"),
                    ("how_found", "found"),
                    ("evidence", "proof"),
                    ("description", "Update the screens in Pencil: two buttons."),
                ],
            ),
        )
        .await;
    assert_eq!(
        no_entry["code"],
        codes::TASK_REOPEN_DECISION_MISSING,
        "{no_entry}"
    );
    assert!(no_entry["hint"].as_str().unwrap().contains("Decisions"));

    let (status, refused) = http_post(&harness, "tasks/T-1/reopen").await;
    assert_eq!(status, StatusCode::BAD_REQUEST, "{refused}");
    assert_eq!(refused["error"]["code"], codes::TASK_REOPEN_REASON_MISSING);
    let (status, refused) = unnamed(&harness, Method::POST, "tasks/T-1/reopen").await;
    assert_eq!(status, StatusCode::UNAUTHORIZED, "{refused}");

    let done = task(&harness, "T-1").await;
    assert_eq!(done["status"], "done", "{done}");
    assert_eq!(done["description"], CODE_DESCRIPTION, "{done}");
    let written = harness.command_events_since(before).await;
    assert!(written.is_empty(), "{written:?}");
    assert_consistent(&harness.project).await;
}

#[tokio::test]
async fn main_reopens_a_done_code_task_with_its_fields_and_the_lead_is_told() {
    let fake = FakeClaude::new("result");
    let harness = with_a_done_code_task(&fake, Parent::None).await;

    let reopened = harness
        .call(MAIN, "reopen_task", reopen_arguments(true, &FULL_FIELDS))
        .await;
    assert_eq!(reopened, json!({"task": "T-1", "status": "todo"}));
    let view = task(&harness, "T-1").await;
    assert_eq!(view["description"], CODE_CORRECTED, "{view}");
    assert_eq!(view["status"], "todo", "{view}");

    let rows: Vec<(String, String, String, Option<String>)> =
        sqlx::query_as("SELECT defect, how_found, evidence, user_words FROM task_reopens")
            .fetch_all(harness.handle.store.read())
            .await
            .unwrap();
    assert_eq!(
        rows,
        [(
            FULL_FIELDS[0].1.to_owned(),
            FULL_FIELDS[1].1.to_owned(),
            FULL_FIELDS[2].1.to_owned(),
            Some(CODE_WORDS.to_owned())
        )]
    );
    let events = harness.events().await;
    let reopens = of_kind(&events, "task.reopened");
    assert_eq!(reopens.len(), 1);
    assert_eq!(reopens[0].data, json!({"user_words": CODE_WORDS}));
    let updated = of_kind(&events, "task.updated");
    assert_eq!(
        updated.last().unwrap().data["fields"],
        json!(["description"])
    );
    let of_t1: Vec<StoredEvent> = events
        .into_iter()
        .filter(|event| event.task.as_deref() == Some("T-1"))
        .collect();
    assert_in_order(
        &of_t1,
        &[
            "task.completed",
            "task.updated",
            "task.reopened",
            "task.status_changed",
        ],
    );

    // The lead's worker consumes its message at once, so the thread is read through the main agent.
    let events = harness.events().await;
    let to_lead: Vec<&StoredEvent> = of_kind(&events, "message.sent")
        .into_iter()
        .filter(|event| event.data["recipients"] == json!([LEAD]))
        .collect();
    assert_eq!(to_lead.len(), 1, "{to_lead:?}");
    let thread = harness
        .call(
            MAIN,
            "get_thread",
            json!({"thread": to_lead[0].data["thread"]}),
        )
        .await;
    let notice = &thread["messages"][0];
    assert_eq!(notice["from"], "fold", "{notice}");
    assert_eq!(notice["task"], "T-1", "{notice}");
    let body = notice["body"].as_str().unwrap();
    assert!(
        body.contains("T-1") && body.contains("ready again"),
        "{body}"
    );
    assert!(!body.contains(FULL_FIELDS[0].1), "{body}");

    let again = harness
        .refused(MAIN, "reopen_task", reopen_arguments(true, &FULL_FIELDS))
        .await;
    assert_eq!(again["code"], codes::TASK_NOT_DONE, "{again}");
    assert_consistent(&harness.project).await;
}

#[tokio::test]
async fn a_human_reopens_a_done_code_task_over_http_and_it_unticks_its_parent() {
    let fake = FakeClaude::new("result");
    let harness = with_a_done_code_task(&fake, Parent::Open).await;
    let parent = task(&harness, "T-2").await;
    assert_eq!(
        parent["progress"],
        json!({"done": 1, "total": 2}),
        "{parent}"
    );

    let body = json!({
        "defect": FULL_FIELDS[0].1,
        "how_found": FULL_FIELDS[1].1,
        "evidence": FULL_FIELDS[2].1,
        "description": CODE_CORRECTED,
    });
    let (status, reopened) = harness
        .http(
            Method::POST,
            &format!("/api/v1/projects/{SLUG}/tasks/T-1/reopen"),
            Some(&body),
            HUMAN,
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{reopened}");
    assert_eq!(reopened["status"], "todo", "{reopened}");
    assert_eq!(reopened["description"], CODE_CORRECTED, "{reopened}");
    assert_eq!(reopened["can_reopen"], false, "{reopened}");
    let parent = task(&harness, "T-2").await;
    assert_eq!(
        parent["progress"],
        json!({"done": 0, "total": 2}),
        "{parent}"
    );
    let events = harness.events().await;
    let reopens = of_kind(&events, "task.reopened");
    assert_eq!(reopens[0].actor, format!("human:{HUMAN}"));
    assert_eq!(reopens[0].data, json!({}));
    assert_consistent(&harness.project).await;
}

#[tokio::test]
async fn a_human_task_takes_no_reason_or_description() {
    let fake = FakeClaude::new("result");
    let harness = with_a_human_task(&fake).await;
    let (status, _) = http_post(&harness, "tasks/T-1/complete").await;
    assert_eq!(status, StatusCode::OK);
    let before = harness.events().await.len();

    let refused = harness
        .refused(
            MAIN,
            "reopen_task",
            json!({"task": "T-1", "user_words": WORDS, "defect": "a bug"}),
        )
        .await;
    assert_eq!(refused["code"], codes::INVALID_REQUEST, "{refused}");
    assert_eq!(refused["details"]["reason"], "fields_for_human_task");
    let (status, by_human) = harness
        .http(
            Method::POST,
            &format!("/api/v1/projects/{SLUG}/tasks/T-1/reopen"),
            Some(&json!({"description": "new text"})),
            HUMAN,
        )
        .await;
    assert_eq!(status, StatusCode::BAD_REQUEST, "{by_human}");
    assert_eq!(by_human["error"]["code"], codes::INVALID_REQUEST);
    assert_eq!(task(&harness, "T-1").await["status"], "done");
    assert!(harness.command_events_since(before).await.is_empty());
    assert_consistent(&harness.project).await;
}

#[tokio::test]
async fn a_code_child_of_a_done_parent_does_not_reopen() {
    let fake = FakeClaude::new("result");
    let harness = with_a_done_code_task(&fake, Parent::Done).await;
    assert_eq!(task(&harness, "T-2").await["status"], "done");

    assert_not_offered(
        &harness,
        "T-1",
        REOPEN,
        (StatusCode::CONFLICT, codes::TASK_CLOSED),
        Some("done_parent"),
    )
    .await;
    let refused = harness
        .refused(
            MAIN,
            "reopen_task",
            json!({"task": "T-1", "user_words": "T-1 has a defect, open it again"}),
        )
        .await;
    assert_eq!(refused["code"], codes::TASK_CLOSED, "{refused}");
    assert_eq!(refused["details"]["parent"], "T-2", "{refused}");
    assert_eq!(task(&harness, "T-1").await["status"], "done");
    assert_consistent(&harness.project).await;
}

/// The reopen of a parent whose children are all Done would complete it again in its own recompute, so it is refused and not offered, whatever fields it carries.
#[tokio::test]
async fn a_parent_that_its_children_completed_does_not_reopen_and_nothing_changes() {
    let fake = FakeClaude::new("result");
    let harness = with_a_done_code_task(&fake, Parent::Done).await;
    let parent = task(&harness, "T-2").await;
    assert_eq!(parent["status"], "done", "{parent}");
    let before = harness.events().await.len();

    assert_not_offered(
        &harness,
        "T-2",
        REOPEN,
        (StatusCode::CONFLICT, codes::TASK_CLOSED),
        Some("completed_by_children"),
    )
    .await;
    let mut arguments = reopen_arguments(true, &FULL_FIELDS);
    arguments["task"] = json!("T-2");
    arguments["description"] = json!(format!(
        "{} It also has a new rule.\n\n**Decisions**\n- 2026-12-11: a new rule. By: the user. Source: the main agent's conversation.",
        parent["description"].as_str().unwrap()
    ));
    let refused = harness.refused(MAIN, "reopen_task", arguments).await;
    assert_eq!(refused["code"], codes::TASK_CLOSED, "{refused}");
    assert_eq!(
        refused["details"]["reason"], "completed_by_children",
        "{refused}"
    );
    assert!(
        refused["hint"].as_str().unwrap().contains("create_task"),
        "{refused}"
    );

    let after = task(&harness, "T-2").await;
    assert_eq!(after["status"], "done", "{after}");
    assert_eq!(after["description"], parent["description"], "{after}");
    let written = harness.command_events_since(before).await;
    assert!(written.is_empty(), "{written:?}");
    assert_consistent(&harness.project).await;
}

#[tokio::test]
async fn upgrading_a_completed_feature_preserves_its_reopen_restriction_without_reusing_legacy_proof()
 {
    let project = TestProject::initialized(async |root, _, _| {
        let paths = ProjectPaths::new(root);
        tokio::fs::create_dir_all(paths.db().parent().unwrap()).await.unwrap();
        let options = SqliteConnectOptions::new().filename(paths.db()).create_if_missing(true).foreign_keys(true);
        let mut conn = SqliteConnection::connect_with(&options).await.unwrap();
        let mut before: Migrator = sqlx::migrate!("../fold-store/migrations/project");
        let added = before.migrations.iter().position(|migration| migration.description == "flow test origins").unwrap();
        before.migrations = Cow::Owned(before.migrations[..added].to_vec());
        before.run(&mut conn).await.unwrap();
        sqlx::raw_sql("
            INSERT INTO tasks (id, number, title, created_by, created_at, updated_at, status, feature)
            VALUES (1, 1, 'login', 'human:ana', 0, 0, 'done', 1), (2, 2, 'screen', 'human:ana', 0, 0, 'done', 0);
            INSERT INTO checklists (id, task_id, name, position, created_at) VALUES (1, 1, 'parts', 0, 0);
            INSERT INTO checklist_items (number, checklist_id, linked_task_id, position, created_at, done_at, done_by)
            VALUES (1, 1, 2, 0, 0, 1, 'fold');
            INSERT INTO dependencies (task_id, needs_task_id, origin, created_by, created_at) VALUES (1, 2, 'checklist', 'human:ana', 0);
            INSERT INTO completions (task_id, kind, created_at) VALUES (2, 'children', 1), (1, 'children', 2);
            INSERT INTO flow_tests (task_id, passed, evidence, recorded_by_human, created_at)
            VALUES (1, 1, 'signed in', 'ana', 2);
        ").execute(&mut conn).await.unwrap();
        conn.close().await.unwrap();
    }).await;
    let service = TaskService::new(
        project.store().clone(),
        EventBus::new(),
        Arc::new(project.clock().clone()),
        ProjectConfig::default().lease_minutes,
    );
    let task = TaskId::from_number(1).unwrap();
    let view = service.get_view(task).await.unwrap();
    assert_eq!(view.task.status, TaskStatus::Done);
    assert!(!view.reopen_allowed);
    assert!(view.flow_tests[0].passed && !view.flow_tests[0].current);
    assert_eq!(view.flow_tests[0].origin, None);
    let actor = Actor::Human {
        name: HumanName::parse("ana").unwrap(),
    };
    let fields = ReopenFields {
        defect: Some(FULL_FIELDS[0].1.to_owned()),
        how_found: Some(FULL_FIELDS[1].1.to_owned()),
        evidence: Some(FULL_FIELDS[2].1.to_owned()),
        description: Some(CODE_CORRECTED.to_owned()),
    };
    let err = service
        .reopen_task(&actor, task, None, &fields)
        .await
        .unwrap_err();
    let TaskError::Fold(refusal) = err else {
        panic!("{err:?}")
    };
    assert_eq!(refusal.code(), codes::TASK_CLOSED);
    assert_eq!(
        refusal.details().unwrap()["reason"],
        "completed_by_children"
    );
    let after = service.get_view(task).await.unwrap();
    assert_eq!(after.task, view.task);
    assert!(after.reopens.is_empty());
}

/// A reopen request with `body` and the `content_type` header when one is given, by the human [`HUMAN`].
async fn reopen_with(
    harness: &Harness,
    content_type: Option<&str>,
    body: &str,
) -> (StatusCode, Value) {
    let mut request = Request::builder()
        .header(CLIENT_HEADER, "test")
        .method(Method::POST)
        .uri(format!("/api/v1/projects/{SLUG}/tasks/T-1/reopen"));
    if let Some(content_type) = content_type {
        request = request.header("content-type", content_type);
    }
    let request = request.body(Body::from(body.to_owned())).unwrap();
    let response = crate::common::signed_in_router(&harness.state, HUMAN)
        .await
        .oneshot(request)
        .await
        .unwrap();
    let status = response.status();
    let bytes = response.into_body().collect().await.unwrap().to_bytes();
    (status, serde_json::from_slice(&bytes).unwrap())
}

/// The fields of a code task's reopen reach the service only as a JSON body: a body without a `Content-Type` counts as none, and a body that is not JSON is refused before the service runs.
#[tokio::test]
async fn a_reopen_body_counts_only_as_json() {
    let fake = FakeClaude::new("result");
    let harness = with_a_done_code_task(&fake, Parent::None).await;
    let before = harness.events().await.len();
    let fields: serde_json::Map<String, Value> = FULL_FIELDS
        .iter()
        .map(|(name, value)| ((*name).to_owned(), json!(value)))
        .collect();
    let fields = Value::Object(fields).to_string();

    let (status, refused) = reopen_with(&harness, None, &fields).await;
    assert_eq!(status, StatusCode::BAD_REQUEST, "{refused}");
    assert_eq!(
        refused["error"]["code"],
        codes::TASK_REOPEN_REASON_MISSING,
        "{refused}"
    );
    for (content_type, body) in [
        (Some("text/plain"), fields.as_str()),
        (Some("application/json"), ""),
        (Some("application/json"), "{\"defect\": "),
    ] {
        let (status, refused) = reopen_with(&harness, content_type, body).await;
        assert_eq!(status, StatusCode::BAD_REQUEST, "{content_type:?} {body}");
        assert_eq!(
            refused["error"]["code"],
            codes::INVALID_REQUEST,
            "{refused}"
        );
    }

    assert_eq!(task(&harness, "T-1").await["status"], "done");
    let written = harness.command_events_since(before).await;
    assert!(written.is_empty(), "{written:?}");

    let (status, reopened) = reopen_with(&harness, Some("application/json"), &fields).await;
    assert_eq!(status, StatusCode::OK, "{reopened}");
    assert_eq!(reopened["status"], "todo", "{reopened}");
    assert_consistent(&harness.project).await;
}
