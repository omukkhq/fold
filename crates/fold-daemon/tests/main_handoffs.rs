#![cfg(test)]

use std::os::unix::fs::PermissionsExt;
use std::time::Duration;

use axum::http::{Method, StatusCode};
use fold_core::events::{EventActor, NewEvent, types};
use fold_core::roles::Role;
use fold_core::{AgentName, Clock as _, codes};
use fold_daemon::mcp::agents::MAIN_NOTE_NEXT;
use fold_daemon::services::agents::MAX_SINCE_NOTE_CHANGES;
use fold_store::events::MAX_PAGE;
use serde_json::{Value, json};

use crate::common::acceptance::Harness;
use crate::common::roles::give_role;

const MAIN: &str = "frontend";
const OTHER: &str = "backend";

async fn main_harness() -> Harness {
    let harness = Harness::start_without_leads().await;
    harness.make_main(MAIN).await;
    harness
}

async fn hook(harness: &Harness, path: &str, agent: &str) -> (StatusCode, Value) {
    let body = json!({"cwd": harness.root(), "agent": agent});
    harness.socket(Method::POST, path, Some(&body)).await
}

async fn session_start(harness: &Harness, agent: &str) -> Value {
    let (status, answer) = hook(harness, "/api/v1/hooks/session-start", agent).await;
    assert_eq!(status, StatusCode::OK, "{answer}");
    answer
}

/// The `(type, item, title)` of each change of the `since_note` field.
fn listed(answer: &Value) -> Vec<(String, String, Value)> {
    answer["since_note"]["changes"]
        .as_array()
        .unwrap()
        .iter()
        .map(|change| {
            (
                change["type"].as_str().unwrap().to_owned(),
                change["item"].as_str().unwrap_or_default().to_owned(),
                change["title"].clone(),
            )
        })
        .collect()
}

/// Appends `count` events of `event_type` by `actor` with `data`, as the commands store them.
async fn append(
    harness: &Harness,
    event_type: fold_core::events::EventType,
    actor: &str,
    data: Value,
    count: usize,
) {
    let now = harness.project.clock().now();
    let event = NewEvent::new(event_type, EventActor::parse(actor).unwrap())
        .unwrap()
        .data(data)
        .unwrap();
    harness
        .handle
        .store
        .write(async |tx| {
            for _ in 0..count {
                fold_store::events::append(tx, &event, now).await?;
            }
            Ok::<_, fold_store::StoreError>(())
        })
        .await
        .unwrap();
}

async fn context(harness: &Harness, agent: &str) -> String {
    let body = json!({"cwd": harness.root(), "agent": agent});
    let (status, answer) = harness
        .socket(Method::POST, "/api/v1/hooks/session-start", Some(&body))
        .await;
    assert_eq!(status, StatusCode::OK, "{answer}");
    answer["context"].as_str().unwrap().to_owned()
}

fn tick(harness: &Harness) {
    harness
        .project
        .clock()
        .advance(Duration::from_secs(1))
        .unwrap();
}

#[tokio::test]
async fn the_context_of_every_source_holds_the_whole_note_under_10000_characters() {
    let harness = main_harness().await;
    for number in 0..6 {
        harness
            .create_task(MAIN, &format!("{number} {}", "é".repeat(200)))
            .await;
    }
    let note = "é".repeat(8000);
    harness
        .call(MAIN, "write_handoff", json!({"text": note}))
        .await;
    for _source in ["startup", "resume", "clear", "compact"] {
        let text = context(&harness, MAIN).await;
        assert!(text.ends_with(&note), "the whole note ends the context");
        assert!(
            text.chars().count() < 10_000,
            "{} characters",
            text.chars().count()
        );
        assert!(text.contains("Main hand-off note, written 2026-01-01 00:00 UTC by session main-"));
        assert!(text.contains("Ready tasks:"), "the usual lines come first");
    }
    let usual = text_before_note(&context(&harness, MAIN).await);
    assert!(
        usual.chars().count() <= fold_daemon::services::agents::MAX_SESSION_CONTEXT,
        "the lines keep their own limit"
    );
}

fn text_before_note(text: &str) -> String {
    text.split("\n\nMain hand-off note")
        .next()
        .unwrap()
        .to_owned()
}

#[tokio::test]
async fn another_agent_keeps_its_context_and_a_note_over_the_limit_is_refused() {
    let harness = main_harness().await;
    harness
        .call(MAIN, "write_handoff", json!({"text": "main only"}))
        .await;
    let other = context(&harness, OTHER).await;
    assert!(!other.contains("hand-off"), "{other}");
    let main = context(&harness, MAIN).await;
    assert!(main.ends_with("main only"), "{main}");

    let too_long = harness
        .refused(MAIN, "write_handoff", json!({"text": "x".repeat(8001)}))
        .await;
    assert_eq!(too_long["code"], codes::INVALID_REQUEST);
    assert!(
        !too_long.to_string().contains("xxxxxxxx"),
        "no note text in the error"
    );
}

#[tokio::test]
async fn a_session_without_the_main_tag_is_refused_with_the_hint_to_ask_main() {
    let harness = main_harness().await;
    let refused = harness
        .refused(OTHER, "write_handoff", json!({"text": "a plan"}))
        .await;
    assert_eq!(refused["code"], codes::HANDOFF_DENIED);
    assert!(refused["hint"].as_str().unwrap().contains("write_handoff"));
    assert!(
        harness
            .handle
            .agents()
            .latest_handoffs()
            .await
            .unwrap()
            .is_empty()
    );
}

#[tokio::test]
async fn the_file_copy_is_the_newest_note_with_mode_0600() {
    let harness = main_harness().await;
    let file = std::path::Path::new(harness.root())
        .join(".fold")
        .join("main-handoff.md");
    assert!(!file.exists());
    let fold_dir_mode = std::fs::metadata(file.parent().unwrap())
        .unwrap()
        .permissions()
        .mode();
    for text in ["first note", "second note"] {
        harness
            .call(MAIN, "write_handoff", json!({"text": text}))
            .await;
        tick(&harness);
    }
    let copy = std::fs::read_to_string(&file).unwrap();
    let stored =
        &harness.handle.agents().latest_handoffs().await.unwrap()[&AgentName::parse(MAIN).unwrap()];
    assert_eq!(stored.body, "second note");
    assert!(copy.ends_with(&format!(":\n{}", stored.body)), "{copy}");
    assert!(copy.contains(&format!("by session {}", stored.session_id)));
    assert_eq!(
        std::fs::metadata(&file).unwrap().permissions().mode() & 0o777,
        0o600
    );
    assert_eq!(
        std::fs::metadata(file.parent().unwrap())
            .unwrap()
            .permissions()
            .mode(),
        fold_dir_mode,
        "the copy leaves the mode of .fold alone"
    );
    let (status, text) = hook(&harness, "/api/v1/hooks/main-handoff-text", MAIN).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(text["text"], json!(copy));
    assert_eq!(text["session"], json!(stored.session_id));
}

#[tokio::test]
async fn the_text_route_answers_null_for_a_main_without_a_note_and_for_another_agent() {
    let harness = main_harness().await;
    for agent in [MAIN, OTHER] {
        let (status, text) = hook(&harness, "/api/v1/hooks/main-handoff-text", agent).await;
        assert_eq!(status, StatusCode::OK);
        assert_eq!(text, json!({"text": null, "at": null, "session": null}));
    }
    harness
        .call(MAIN, "write_handoff", json!({"text": "a plan"}))
        .await;
    let (_, other) = hook(&harness, "/api/v1/hooks/main-handoff-text", OTHER).await;
    assert_eq!(other["text"], Value::Null, "another agent reads no note");
}

#[tokio::test]
async fn main_handoff_names_exact_human_decisions_but_not_terminal_consent() {
    let harness = main_harness().await;
    harness
        .call(MAIN, "write_handoff", json!({"text": "Await review"}))
        .await;
    tick(&harness);
    append(
        &harness,
        types::GOAL_DECIDED,
        "human:ana",
        json!({"goal":"G-2","version":4,"action":"approve"}),
        1,
    )
    .await;
    append(
        &harness,
        types::GOAL_DELEGATION_GRANTED,
        "human:ana",
        json!({"goal":"G-2","version":4}),
        1,
    )
    .await;
    append(
        &harness,
        types::GOAL_DELEGATION_REVOKED,
        "human:bea",
        json!({"goal":"G-2","version":4}),
        1,
    )
    .await;
    append(
        &harness,
        types::PLAN_DECIDED,
        MAIN,
        json!({"plan":"personal","version":1,"action":"terminal_consent"}),
        1,
    )
    .await;
    append(
        &harness,
        types::PLAN_DECIDED,
        "human:bea",
        json!({"plan":"sync","version":2,"action":"request_changes"}),
        1,
    )
    .await;
    assert_eq!(
        listed(&session_start(&harness, MAIN).await),
        [
            (
                "goal.decided".to_owned(),
                "G-2 version 4: approve".to_owned(),
                Value::Null
            ),
            (
                "goal.delegation_granted".to_owned(),
                "G-2 version 4: delegation granted".to_owned(),
                Value::Null
            ),
            (
                "goal.delegation_revoked".to_owned(),
                "G-2 version 4: delegation withdrawn".to_owned(),
                Value::Null
            ),
            (
                "plan.decided".to_owned(),
                "sync version 2: request_changes".to_owned(),
                Value::Null
            ),
        ]
    );
}

#[tokio::test]
async fn main_session_start_lists_the_changes_of_main_and_humans_after_its_newest_note() {
    let harness = main_harness().await;
    give_role(&harness.handle.store, "lead", Role::AreaLead, None).await;
    let early = harness.create_task(MAIN, "Before the note").await;
    tick(&harness);
    harness
        .call(MAIN, "write_handoff", json!({"text": "plan"}))
        .await;
    let note_at = harness.project.clock().now().as_millis();
    let empty = session_start(&harness, MAIN).await;
    assert_eq!(
        empty["since_note"],
        json!({"note_at": note_at, "changes": [], "more": 0})
    );

    tick(&harness);
    let created = harness.create_task(MAIN, "Export the data").await;
    tick(&harness);
    harness.create_task(OTHER, "A task of another agent").await;
    tick(&harness);
    harness
        .call(
            MAIN,
            "set_hold",
            json!({"id": early, "reason": "Wait for the app review"}),
        )
        .await;
    tick(&harness);
    harness.call(MAIN, "clear_hold", json!({"id": early})).await;
    tick(&harness);
    let request = harness
        .call(MAIN, "create_request", json!({"body": "Add a CSV export."}))
        .await["id"]
        .as_str()
        .unwrap()
        .to_owned();
    harness
        .call(
            MAIN,
            "claim_request",
            json!({"id": request, "kind": "feature", "title": "CSV export"}),
        )
        .await;
    harness
        .call(
            MAIN,
            "submit_request_draft",
            json!({"id": request, "cards": [{"key": "c1", "title": "Write the CSV", "description": "Do it.\n\n**Acceptance**: a test shows it."}]}),
        )
        .await;
    let approved = harness
        .call(
            MAIN,
            "approve_request_draft",
            json!({"id": request, "expected_version": 1}),
        )
        .await;
    let card = approved["tasks"][0].as_str().unwrap().to_owned();

    let answer = session_start(&harness, MAIN).await;
    assert_eq!(answer["since_note"]["note_at"], note_at);
    assert_eq!(answer["since_note"]["more"], 0);
    let changes = listed(&answer);
    let position = |event_type: &str, item: &str| {
        changes
            .iter()
            .position(|(kind, id, _)| kind == event_type && id == item)
            .unwrap_or_else(|| panic!("{event_type} {item} in {changes:?}"))
    };
    let created_at = position("task.created", &created);
    let held = position("task.hold_set", &early);
    let cleared = position("task.hold_cleared", &early);
    let request_approved = position("request.approved", &request);
    position("task.created", &card);
    assert!(created_at < held && held < cleared && cleared < request_approved);
    assert_eq!(changes[created_at].2, json!("Export the data"));
    assert_eq!(changes[cleared].2, json!("Before the note"));
    assert_eq!(
        changes[request_approved].2,
        Value::Null,
        "a request has no title"
    );
    assert!(
        !changes
            .iter()
            .any(|(kind, item, _)| kind == "task.created" && item == &early),
        "the task created before the note is left out: {changes:?}"
    );
    assert!(
        changes
            .iter()
            .all(|(_, _, title)| title != &json!("A task of another agent")),
        "another agent's change is left out: {changes:?}"
    );
    let first = &answer["since_note"]["changes"][0];
    assert_eq!(first["actor"], MAIN);
    assert!(first["at"].as_i64().unwrap() > note_at);

    for agent in [OTHER, "lead"] {
        let answer = session_start(&harness, agent).await;
        assert!(answer.get("since_note").is_none(), "{agent}: {answer}");
    }
}

#[tokio::test]
async fn main_without_a_note_gets_every_change_and_the_list_stops_at_200_with_the_count_of_more() {
    let harness = main_harness().await;
    let answer = session_start(&harness, MAIN).await;
    assert_eq!(
        answer["since_note"],
        json!({"note_at": null, "changes": [], "more": 0})
    );

    append(
        &harness,
        types::TASK_UPDATED,
        MAIN,
        json!({}),
        MAX_SINCE_NOTE_CHANGES + 1,
    )
    .await;
    let answer = session_start(&harness, MAIN).await;
    assert_eq!(listed(&answer).len(), MAX_SINCE_NOTE_CHANGES);
    assert_eq!(answer["since_note"]["more"], 1);

    // A full first page goes on by seq, and still leaves out other agents and an integration that is not direct.
    append(&harness, types::TASK_UPDATED, OTHER, json!({}), 50).await;
    append(
        &harness,
        types::INTEGRATION_SUCCEEDED,
        MAIN,
        json!({"kind": "proposal"}),
        MAX_PAGE,
    )
    .await;
    append(&harness, types::TASK_UPDATED, "human:ana", json!({}), 10).await;
    append(
        &harness,
        types::INTEGRATION_SUCCEEDED,
        MAIN,
        json!({"kind": "direct", "changeset": "C-7"}),
        1,
    )
    .await;
    let answer = session_start(&harness, MAIN).await;
    let changes = listed(&answer);
    assert_eq!(changes.len(), MAX_SINCE_NOTE_CHANGES);
    assert_eq!(
        answer["since_note"]["more"],
        1 + 10 + 1,
        "{}",
        answer["since_note"]["more"]
    );
    assert!(changes.iter().all(|(kind, _, _)| kind == "task.updated"));
}

#[tokio::test]
async fn the_removed_hand_off_due_route_answers_404() {
    let harness = main_harness().await;
    let (status, _) = hook(&harness, "/api/v1/hooks/main-handoff-due", MAIN).await;
    assert_eq!(status, StatusCode::NOT_FOUND);
}

#[tokio::test]
async fn a_note_of_the_interactive_main_says_go_on_and_clear_only_after_fold_asked_for_it() {
    let harness = main_harness().await;
    let stored = harness
        .call(MAIN, "write_handoff", json!({"text": "plan"}))
        .await;
    assert_eq!(stored, json!({"stored": true, "next": MAIN_NOTE_NEXT}));
    assert!(MAIN_NOTE_NEXT.starts_with("go on with your work"));
    assert!(MAIN_NOTE_NEXT.contains(
        "Only when fold asked for this note because your context is large, ask the user once to run /clear"
    ));
}

#[tokio::test]
async fn a_note_does_not_touch_messages_or_the_unread_count() {
    let harness = main_harness().await;
    harness.send(OTHER, &[MAIN], "a question").await;
    let before = context(&harness, MAIN).await;
    assert!(before.contains("Unread messages: 1."), "{before}");
    let inbox_before = harness.inbox(MAIN).await;
    harness
        .call(MAIN, "write_handoff", json!({"text": "a plan"}))
        .await;
    let after = context(&harness, MAIN).await;
    assert!(after.contains("Unread messages: 1."), "{after}");
    assert_eq!(harness.inbox(MAIN).await, inbox_before);
    assert_eq!(harness.message_rows().await, 1, "the note is no message");
}
