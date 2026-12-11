#![cfg(test)]

use axum::body::Body;
use axum::http::{Method, Request, StatusCode};
use fold_core::{HumanName, WorkerState, codes};
use fold_daemon::http::host::CLIENT_HEADER;
use fold_daemon::http::socket_router;
use http_body_util::BodyExt;
use serde_json::{Value, json};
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

/// A project with the main agent, area `web` over label `ui`, its lead, and the `no_proposal` task `T-1` that the lead completed after its report; with `parent`, the open task `T-2` links `T-1` in its checklist first, so the container rule completes it with `T-1`.
async fn with_a_done_code_task(fake: &FakeClaude, parent: bool) -> Harness {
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
    if parent {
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

#[tokio::test]
async fn a_done_code_task_is_not_offered_a_reopen_and_its_refusal_names_a_step() {
    let fake = FakeClaude::new("result");
    let harness = with_a_done_code_task(&fake, false).await;
    let before = harness.events().await.len();

    assert_not_offered(
        &harness,
        "T-1",
        REOPEN,
        (StatusCode::CONFLICT, codes::TASK_KIND_MISMATCH),
        None,
    )
    .await;
    let refused = harness
        .refused(
            MAIN,
            "reopen_task",
            json!({"task": "T-1", "user_words": "T-1 has a defect, open it again"}),
        )
        .await;
    assert_eq!(refused["code"], codes::TASK_KIND_MISMATCH, "{refused}");
    assert_eq!(refused["details"]["kind"], "no_proposal", "{refused}");
    assert!(
        refused["hint"].as_str().unwrap().contains("create_task"),
        "{refused}"
    );

    assert_eq!(task(&harness, "T-1").await["status"], "done");
    let written = harness.command_events_since(before).await;
    assert!(written.is_empty(), "{written:?}");
    assert_consistent(&harness.project).await;
}

#[tokio::test]
async fn a_code_child_of_a_done_parent_does_not_reopen() {
    let fake = FakeClaude::new("result");
    let harness = with_a_done_code_task(&fake, true).await;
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
