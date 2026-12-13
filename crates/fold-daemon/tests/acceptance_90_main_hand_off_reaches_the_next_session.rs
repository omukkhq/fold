#![cfg(test)]

use std::os::unix::fs::PermissionsExt;
use std::path::Path;
use std::time::Duration;

use axum::body::Body;
use axum::http::{Method, Request, StatusCode};
use fold_daemon::http::host::CLIENT_HEADER;
use http_body_util::BodyExt;
use rmcp::model::CallToolRequestParams;
use serde_json::{Value, json};
use tower::ServiceExt;

use crate::mcp_handshake::{
    Client, Host, INBOX_TOKEN, handshake, mcp, message_main, next_notice, session_inbox,
    session_start_hook,
};

const OLD_NOTE: &str = "Plan: ship T-433 first. Decision: the note stays after /clear.";
const NEW_NOTE: &str = "Plan: T-433 is in review. Next: T-434.";

/// The hello of the interactive main session `fld claude` starts, with its Claude Code inbox at `socket`.
fn main_hello(host: &Host, socket: &Path) -> Value {
    let mut hello = host.hello(&host.root, Some("main"));
    hello["tags"] = json!(["main"]);
    hello["inbox"] = json!({"socket": socket, "token": INBOX_TOKEN});
    hello
}

async fn tool(client: &Client, name: &'static str, arguments: Value) -> Value {
    let Value::Object(arguments) = arguments else {
        panic!("arguments must be an object");
    };
    let result = client
        .call_tool(CallToolRequestParams::new(name).with_arguments(arguments))
        .await
        .unwrap();
    assert_ne!(result.is_error, Some(true), "{result:?}");
    serde_json::from_str(&result.content[0].as_text().unwrap().text).unwrap()
}

async fn post(host: &Host, path: &str, body: Value) -> (StatusCode, Value) {
    let request = Request::builder()
        .header(CLIENT_HEADER, "test")
        .method(Method::POST)
        .uri(path)
        .header("content-type", "application/json")
        .body(Body::from(body.to_string()))
        .unwrap();
    let response = fold_daemon::http::socket_router(host.state())
        .oneshot(request)
        .await
        .unwrap();
    let status = response.status();
    let bytes = response.into_body().collect().await.unwrap().to_bytes();
    (status, serde_json::from_slice(&bytes).unwrap())
}

fn hook_body(host: &Host) -> Value {
    json!({"cwd": host.root, "agent": "main"})
}

/// Main writes a note; every new main session reads its whole text at its start; acknowledging every message leaves it; a takeover asks the old session for a newer note first.
#[tokio::test]
async fn acceptance_90_main_writes_a_note_and_the_next_sessions_read_it() {
    let host = Host::start().await;
    let old_socket = host.root.parent().unwrap().join("old-inbox.sock");
    let new_socket = host.root.parent().unwrap().join("new-inbox.sock");
    let mut old_inbox = session_inbox(&old_socket);
    let _new_inbox = session_inbox(&new_socket);
    let (accepted, rest) = handshake(host.state(), &main_hello(&host, &old_socket)).await;
    assert!(accepted.ok, "{accepted:?}");
    let old = mcp(rest).await;

    let before = session_start_hook(&host, "main", &new_socket).await;
    assert!(
        !before["context"]
            .as_str()
            .unwrap()
            .contains("hand-off note"),
        "a main agent without a note gets only the usual lines: {before}"
    );
    assert_eq!(
        before["since_note"],
        json!({"note_at": null, "changes": [], "more": 0}),
        "the interactive main gets the changes field: {before}"
    );

    host.clock.advance(Duration::from_secs(5)).unwrap();
    let stored = tool(&old, "write_handoff", json!({"text": OLD_NOTE})).await;
    assert_eq!(stored["stored"], true);
    assert_eq!(stored["next"], fold_daemon::mcp::agents::MAIN_NOTE_NEXT);

    // The file copy is the note with its time and session, mode 0600.
    let file = host.root.join(".fold").join("main-handoff.md");
    let copy = std::fs::read_to_string(&file).unwrap();
    assert!(
        copy.starts_with("Main hand-off note, written 2026-01-01 00:00 UTC by session main-4242-"),
        "{copy}"
    );
    assert!(copy.ends_with(&format!(":\n{OLD_NOTE}")), "{copy}");
    assert_eq!(
        std::fs::metadata(&file).unwrap().permissions().mode() & 0o777,
        0o600
    );

    // A new session's hook gets the full note after the usual lines, whatever the source.
    for _ in ["startup", "resume", "clear", "compact"] {
        let context = session_start_hook(&host, "main", &new_socket).await["context"]
            .as_str()
            .unwrap()
            .to_owned();
        assert!(context.ends_with(&copy), "{context}");
        assert!(context.starts_with("fold project "), "{context}");
    }
    let (status, text) = post(&host, "/api/v1/hooks/main-handoff-text", hook_body(&host)).await;
    assert_eq!(status, StatusCode::OK, "{text}");
    assert_eq!(text["text"], json!(copy));

    // Reading and acknowledging every message leaves the note.
    message_main(&host).await;
    assert!(next_notice(&mut old_inbox).await.contains("m-1 arrived"));
    let inbox = tool(&old, "get_inbox", json!({})).await;
    let ids = ["m-1"];
    tool(
        &old,
        "acknowledge_message",
        json!({"ids": ids, "up_to": true}),
    )
    .await;
    assert_eq!(
        tool(&old, "get_inbox", json!({})).await,
        inbox,
        "the note is no message: the inbox is the same after it"
    );
    let after = session_start_hook(&host, "main", &new_socket).await["context"]
        .as_str()
        .unwrap()
        .to_owned();
    assert!(after.contains("Unread messages: 0."), "{after}");
    assert!(after.ends_with(&copy), "{after}");

    // A takeover asks the live session first; its newer note ends the wait.
    let request = asking(&host).await;
    let asked = next_notice(&mut old_inbox).await;
    assert!(asked.contains("write_handoff"), "{asked}");
    host.clock.advance(Duration::from_secs(1)).unwrap();
    tool(&old, "write_handoff", json!({"text": NEW_NOTE})).await;
    let answer = request.await.unwrap();
    assert_eq!(answer["outcome"], "written", "{answer}");

    host.clock.advance(Duration::from_secs(1)).unwrap();
    let (accepted, rest) = handshake(host.state(), &main_hello(&host, &new_socket)).await;
    assert!(accepted.ok, "{accepted:?}");
    let new = mcp(rest).await;
    let context = session_start_hook(&host, "main", &new_socket).await["context"]
        .as_str()
        .unwrap()
        .to_owned();
    assert!(context.contains(NEW_NOTE), "{context}");
    assert!(!context.contains(OLD_NOTE), "{context}");

    // The old window, which the new session took over, gets the notice and no changes.
    let taken_over = session_start_hook(&host, "main", &old_socket).await;
    assert!(taken_over.get("since_note").is_none(), "{taken_over}");
    new.cancel().await.unwrap();
    host.daemon.shutdown().await;
}

async fn asking(host: &Host) -> tokio::task::JoinHandle<Value> {
    let state = host.state();
    let body = hook_body(host);
    tokio::spawn(async move {
        let request = Request::builder()
            .header(CLIENT_HEADER, "test")
            .method(Method::POST)
            .uri("/api/v1/hooks/main-handoff-request")
            .header("content-type", "application/json")
            .body(Body::from(body.to_string()))
            .unwrap();
        let response = fold_daemon::http::socket_router(state)
            .oneshot(request)
            .await
            .unwrap();
        let bytes = response.into_body().collect().await.unwrap().to_bytes();
        serde_json::from_slice::<Value>(&bytes).unwrap()
    })
}

#[tokio::test]
async fn acceptance_90_a_takeover_with_no_live_main_session_asks_nobody() {
    let host = Host::start().await;
    let answer = asking(&host).await.await.unwrap();
    assert_eq!(
        answer,
        json!({"outcome": "no_live_session", "waited_ms": 0})
    );
    host.daemon.shutdown().await;
}

#[tokio::test]
async fn acceptance_90_a_main_session_without_an_inbox_socket_cannot_be_asked() {
    let host = Host::start().await;
    let mut hello = host.hello(&host.root, Some("main"));
    hello["tags"] = json!(["main"]);
    let (accepted, rest) = handshake(host.state(), &hello).await;
    assert!(accepted.ok, "{accepted:?}");
    let session = mcp(rest).await;
    let answer = asking(&host).await.await.unwrap();
    assert_eq!(answer["outcome"], "unreachable", "{answer}");
    session.cancel().await.unwrap();
    host.daemon.shutdown().await;
}

#[tokio::test]
async fn acceptance_90_a_takeover_waits_60_seconds_by_the_clock_for_a_note() {
    let host = Host::start().await;
    let socket = host.root.parent().unwrap().join("old-inbox.sock");
    let mut inbox = session_inbox(&socket);
    let (accepted, rest) = handshake(host.state(), &main_hello(&host, &socket)).await;
    assert!(accepted.ok, "{accepted:?}");
    let old = mcp(rest).await;
    let request = asking(&host).await;
    assert!(next_notice(&mut inbox).await.contains("write_handoff"));
    host.clock.advance(Duration::from_secs(60)).unwrap();
    let answer = request.await.unwrap();
    assert_eq!(answer["outcome"], "timed_out", "{answer}");
    assert_eq!(answer["waited_ms"], 60_000, "{answer}");
    old.cancel().await.unwrap();
    host.daemon.shutdown().await;
}

#[tokio::test]
async fn acceptance_90_a_takeover_ends_its_wait_when_the_old_session_ends() {
    let host = Host::start().await;
    let socket = host.root.parent().unwrap().join("old-inbox.sock");
    let mut inbox = session_inbox(&socket);
    let (accepted, rest) = handshake(host.state(), &main_hello(&host, &socket)).await;
    assert!(accepted.ok, "{accepted:?}");
    let old = mcp(rest).await;
    let request = asking(&host).await;
    assert!(next_notice(&mut inbox).await.contains("write_handoff"));
    old.cancel().await.unwrap();
    let answer = request.await.unwrap();
    assert_eq!(answer["outcome"], "session_ended", "{answer}");
    host.daemon.shutdown().await;
}
