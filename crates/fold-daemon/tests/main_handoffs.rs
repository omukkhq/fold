#![cfg(test)]

use std::os::unix::fs::PermissionsExt;
use std::time::Duration;

use axum::http::{Method, StatusCode};
use fold_core::{AgentName, codes};
use serde_json::{Value, json};

use crate::common::acceptance::Harness;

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

async fn due(harness: &Harness, agent: &str) -> Value {
    let (status, answer) = hook(harness, "/api/v1/hooks/main-handoff-due", agent).await;
    assert_eq!(status, StatusCode::OK, "{answer}");
    answer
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
async fn a_note_is_due_after_a_plan_change_by_main_and_not_after_one_by_another_agent() {
    let harness = main_harness().await;
    assert_eq!(
        due(&harness, MAIN).await,
        json!({"due": false, "newest_note_at": null})
    );

    tick(&harness);
    harness.create_task(MAIN, "Plan the first step").await;
    assert_eq!(due(&harness, MAIN).await["due"], true, "no note yet");
    assert_eq!(
        due(&harness, OTHER).await["due"],
        false,
        "not the main agent"
    );

    tick(&harness);
    harness
        .call(MAIN, "write_handoff", json!({"text": "plan"}))
        .await;
    let after_note = due(&harness, MAIN).await;
    assert_eq!(after_note["due"], false);
    assert!(after_note["newest_note_at"].is_i64(), "{after_note}");

    tick(&harness);
    harness.create_task(OTHER, "A task of another agent").await;
    assert_eq!(
        due(&harness, MAIN).await["due"],
        false,
        "another agent's change"
    );

    tick(&harness);
    harness.create_task(MAIN, "Plan the next step").await;
    assert_eq!(due(&harness, MAIN).await["due"], true);

    tick(&harness);
    harness
        .call(MAIN, "write_handoff", json!({"text": "plan two"}))
        .await;
    assert_eq!(due(&harness, MAIN).await["due"], false);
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
