use std::path::Path;
use std::sync::Arc;
use std::time::Duration;

use fold_daemon::services::agents::{LOST_WINDOW_KEEP, LOST_WINDOWS_KEPT, taken_over_notice};
use serde_json::{Value, json};
use sqlx::Row;
use tower::ServiceExt as _;

use crate::mcp_handshake::{
    Client, Host, INBOX_TOKEN, WAIT, handshake, mcp, message_main, next_notice, refused,
    session_inbox, session_start_hook,
};

/// The hello of the interactive main session `fld claude` starts, with its Claude Code inbox at `socket` and its `fld mcp` at `pid`.
#[cfg(test)]
fn main_hello(host: &Host, socket: &Path, pid: u32) -> Value {
    let mut hello = host.hello(&host.root, Some("main"));
    hello["pid"] = json!(pid);
    hello["tags"] = json!(["main"]);
    hello["inbox"] = json!({"socket": socket, "token": INBOX_TOKEN});
    hello
}

#[cfg(test)]
fn open_handle(host: &Host) -> Arc<fold_daemon::projects::ProjectHandle> {
    match host.state().projects.slot("app") {
        Some(fold_daemon::projects::Slot::Open(handle)) => handle,
        other => panic!("project app is not open: {other:?}"),
    }
}

/// The main-role hook of `agent` for the window with the inbox `socket`, through the daemon's socket router.
#[cfg(test)]
async fn main_role(host: &Host, agent: &str, socket: &Path) -> (axum::http::StatusCode, Value) {
    let body = json!({"cwd": host.root, "agent": agent, "socket": socket, "session_id": "8c1f1c4e-0000-4000-8000-000000000001"});
    hook_route(host, "/api/v1/hooks/main-role", &body).await
}

/// The session-start takeover of the omp main window of `main` with the inbox `socket`, as fold's extension asks for it.
#[cfg(test)]
async fn main_window(host: &Host, socket: &Path) -> Value {
    let body = json!({"cwd": host.root, "agent": "main", "socket": socket});
    let (status, answer) = hook_route(host, "/api/v1/hooks/main-window", &body).await;
    assert_eq!(status, axum::http::StatusCode::OK, "{answer}");
    answer
}

/// Posts `body` to the hook route `uri` through the daemon's socket router.
#[cfg(test)]
async fn hook_route(host: &Host, uri: &str, body: &Value) -> (axum::http::StatusCode, Value) {
    let request = axum::http::Request::builder()
        .header(fold_daemon::http::host::CLIENT_HEADER, "test")
        .method(axum::http::Method::POST)
        .uri(uri)
        .header("content-type", "application/json")
        .body(axum::body::Body::from(body.to_string()))
        .unwrap();
    let response = fold_daemon::http::socket_router(host.state())
        .oneshot(request)
        .await
        .unwrap();
    let status = response.status();
    let bytes = http_body_util::BodyExt::collect(response.into_body())
        .await
        .unwrap()
        .to_bytes();
    (status, serde_json::from_slice(&bytes).unwrap())
}

/// The open sessions of the project's agent `main`.
#[cfg(test)]
async fn open_main_sessions(host: &Host) -> i64 {
    sqlx::query(
        "SELECT COUNT(*) FROM sessions JOIN agents ON agents.id = sessions.agent_id \
         WHERE agents.name = 'main' AND sessions.ended_at IS NULL",
    )
    .fetch_one(open_handle(host).store.read())
    .await
    .unwrap()
    .get(0)
}

#[tokio::test]
async fn a_new_adapter_of_the_same_claude_code_process_keeps_the_main_role_without_a_notice() {
    let host = Host::start().await;
    let socket = host.root.parent().unwrap().join("inbox.sock");
    let mut inbox = session_inbox(&socket);
    let (accepted, rest) = handshake(host.state(), &main_hello(&host, &socket, 4242)).await;
    assert!(accepted.ok, "{accepted:?}");
    let first = mcp(rest).await;

    // Claude Code starts a new `fld mcp` in the same process: another pid, the same inbox, no replay mark.
    host.clock.advance(Duration::from_secs(1)).unwrap();
    let (accepted, rest) = handshake(host.state(), &main_hello(&host, &socket, 4343)).await;
    assert!(accepted.ok, "{accepted:?}");
    let second = mcp(rest).await;
    tokio::time::timeout(WAIT, first.waiting())
        .await
        .expect("fold closes the earlier connection")
        .unwrap();

    let handle = open_handle(&host);
    assert_eq!(
        handle
            .main_sessions
            .count(&fold_core::AgentName::parse("main").unwrap()),
        1
    );
    let (status, answer) = main_role(&host, "main", &socket).await;
    assert_eq!(status, axum::http::StatusCode::OK);
    assert_eq!(answer, json!({"lost": false, "lost_at": null}));
    message_main(&host).await;
    let notice = next_notice(&mut inbox).await;
    assert!(
        notice.contains("m-1 arrived"),
        "no takeover notice first: {notice}"
    );

    // A later reconnect of either adapter is accepted too.
    let mut replay = main_hello(&host, &socket, 4242);
    replay["reconnect"] = json!(true);
    let (accepted, rest) = handshake(host.state(), &replay).await;
    assert!(accepted.ok, "{accepted:?}");
    let third = mcp(rest).await;
    assert!(inbox.try_recv().is_err(), "no notice at all");
    second.cancel().await.unwrap();
    third.cancel().await.unwrap();
    host.daemon.shutdown().await;
}

#[tokio::test]
async fn a_new_session_takes_over_and_the_old_one_gets_one_timed_notice_after_its_connection_closed()
 {
    let host = Host::start().await;
    let old_socket = host.root.parent().unwrap().join("old-inbox.sock");
    let new_socket = host.root.parent().unwrap().join("new-inbox.sock");
    let mut old_inbox = session_inbox(&old_socket);
    let mut new_inbox = session_inbox(&new_socket);
    let (accepted, rest) = handshake(host.state(), &main_hello(&host, &old_socket, 4242)).await;
    assert!(accepted.ok, "{accepted:?}");
    let old = mcp(rest).await;
    // The session-start hook of the old process registers its inbox too.
    session_start_hook(&host, "main", &old_socket).await;

    host.clock.advance(Duration::from_secs(60)).unwrap();
    let took_over_at = fold_core::Clock::now(&host.clock);
    let (accepted, rest) = handshake(host.state(), &main_hello(&host, &new_socket, 4343)).await;
    assert!(accepted.ok, "{accepted:?}");
    let new = mcp(rest).await;

    let farewell = next_notice(&mut old_inbox).await;
    assert_eq!(
        open_main_sessions(&host).await,
        1,
        "the old session ended before its notice"
    );
    assert!(
        farewell.contains(&taken_over_notice(took_over_at)),
        "{farewell}"
    );
    assert!(farewell.contains(" UTC. Close this window"), "{farewell}");
    tokio::time::timeout(WAIT, old.waiting())
        .await
        .expect("fold closes the old connection")
        .unwrap();

    let (_, answer) = main_role(&host, "main", &old_socket).await;
    assert_eq!(
        answer,
        json!({"lost": true, "lost_at": took_over_at.as_millis()})
    );
    let (_, answer) = main_role(&host, "main", &new_socket).await;
    assert_eq!(answer, json!({"lost": false, "lost_at": null}));

    // A new `fld mcp` of the taken-over process, without the replay mark, is refused and takes nothing back.
    let line = format!("{}\n", main_hello(&host, &old_socket, 4545));
    let (code, _) = refused(host.state(), line.as_bytes()).await;
    assert_eq!(code, "main_session_taken_over");
    // So is a session-start hook of that process.
    let answer = session_start_hook(&host, "main", &old_socket).await;
    assert_eq!(answer["context"], json!(taken_over_notice(took_over_at)));

    message_main(&host).await;
    assert!(next_notice(&mut new_inbox).await.contains("m-1 arrived"));
    assert!(
        old_inbox.try_recv().is_err(),
        "the old session gets the notice once"
    );
    new.cancel().await.unwrap();
    host.daemon.shutdown().await;
}

#[tokio::test]
async fn the_main_role_route_answers_not_lost_for_a_socket_fold_does_not_know() {
    let host = Host::start().await;
    let unknown = host.root.parent().unwrap().join("unknown.sock");
    let (status, answer) = main_role(&host, "main", &unknown).await;
    assert_eq!(status, axum::http::StatusCode::OK);
    assert_eq!(answer, json!({"lost": false, "lost_at": null}));

    let (status, answer) = main_role(&host, "main", Path::new("relative.sock")).await;
    assert_eq!(status, axum::http::StatusCode::BAD_REQUEST, "{answer}");
    host.daemon.shutdown().await;
}

#[tokio::test]
async fn a_lost_window_stays_lost_across_a_daemon_restart() {
    let host = Host::start().await;
    let old_socket = host.root.parent().unwrap().join("old-inbox.sock");
    let new_socket = host.root.parent().unwrap().join("new-inbox.sock");
    let mut old_inbox = session_inbox(&old_socket);
    let _new_inbox = session_inbox(&new_socket);
    let (accepted, rest) = handshake(host.state(), &main_hello(&host, &old_socket, 4242)).await;
    assert!(accepted.ok, "{accepted:?}");
    let old = mcp(rest).await;
    host.clock.advance(Duration::from_secs(1)).unwrap();
    let took_over_at = fold_core::Clock::now(&host.clock);
    let (accepted, rest) = handshake(host.state(), &main_hello(&host, &new_socket, 4343)).await;
    assert!(accepted.ok, "{accepted:?}");
    let new = mcp(rest).await;
    assert!(next_notice(&mut old_inbox).await.contains("took over"));
    tokio::time::timeout(WAIT, old.waiting())
        .await
        .expect("fold closes the old connection")
        .unwrap();

    let host = host.restart().await;
    drop(new);
    host.clock.advance(Duration::from_secs(1)).unwrap();
    let (_, answer) = main_role(&host, "main", &old_socket).await;
    assert_eq!(
        answer,
        json!({"lost": true, "lost_at": took_over_at.as_millis()})
    );
    // The old adapter replays its line after the restart and is still refused.
    let mut replay = main_hello(&host, &old_socket, 4242);
    replay["reconnect"] = json!(true);
    let (code, _) = refused(host.state(), format!("{replay}\n").as_bytes()).await;
    assert_eq!(code, "main_session_taken_over");
    host.daemon.shutdown().await;
}

#[tokio::test]
async fn an_omp_window_that_entered_before_a_daemon_restart_is_taken_over_and_stays_refused() {
    let host = Host::start().await;
    let dir = host.root.parent().unwrap();
    let omp_socket = dir.join("omp-inbox.sock");
    let claude_socket = dir.join("claude-inbox.sock");
    let _omp_inbox = session_inbox(&omp_socket);
    let _claude_inbox = session_inbox(&claude_socket);
    let entered = main_window(&host, &omp_socket).await;
    assert_eq!(entered["lost"], json!(false), "{entered}");

    // The restarted daemon knows the window from its kept file, so a new Claude Code session takes it over as it would without the restart.
    let host = host.restart().await;
    host.clock.advance(Duration::from_secs(1)).unwrap();
    let took_over_at = fold_core::Clock::now(&host.clock);
    let (accepted, rest) = handshake(host.state(), &main_hello(&host, &claude_socket, 4343)).await;
    assert!(accepted.ok, "{accepted:?}");
    let claude = mcp(rest).await;
    let (_, answer) = main_role(&host, "main", &omp_socket).await;
    assert_eq!(
        answer,
        json!({"lost": true, "lost_at": took_over_at.as_millis()})
    );
    // The omp window's first fold tool call after the restart starts its `fld mcp`, which takes nothing back.
    let first_call = main_hello(&host, &omp_socket, 5555);
    let (code, _) = refused(host.state(), format!("{first_call}\n").as_bytes()).await;
    assert_eq!(code, "main_session_taken_over");
    let again = main_window(&host, &omp_socket).await;
    assert_eq!(again["lost"], json!(true), "{again}");
    drop(claude);
    host.daemon.shutdown().await;
}

#[tokio::test]
async fn an_omp_window_keeps_the_main_role_across_a_daemon_restart() {
    let host = Host::start().await;
    let omp_socket = host.root.parent().unwrap().join("omp-inbox.sock");
    let _omp_inbox = session_inbox(&omp_socket);
    main_window(&host, &omp_socket).await;

    let host = host.restart().await;
    let (_, answer) = main_role(&host, "main", &omp_socket).await;
    assert_eq!(answer, json!({"lost": false, "lost_at": null}));
    let (accepted, rest) = handshake(host.state(), &main_hello(&host, &omp_socket, 5555)).await;
    assert!(accepted.ok, "{accepted:?}");
    let omp = mcp(rest).await;
    let (_, answer) = main_role(&host, "main", &omp_socket).await;
    assert_eq!(answer, json!({"lost": false, "lost_at": null}));
    drop(omp);
    host.daemon.shutdown().await;
}

/// Takes the main role over with a new window at each of `sockets` in turn, each process with its own pid, and keeps every adapter connected until the next one takes it over.
#[cfg(test)]
async fn take_over_in_turn(host: &Host, sockets: &[&Path]) -> Client {
    let mut live = None;
    for (n, socket) in sockets.iter().enumerate() {
        host.clock.advance(Duration::from_secs(1)).unwrap();
        let pid = 5000 + u32::try_from(n).unwrap();
        let (accepted, rest) = handshake(host.state(), &main_hello(host, socket, pid)).await;
        assert!(accepted.ok, "{accepted:?}");
        let client = mcp(rest).await;
        if let Some(old) = live.replace(client) {
            tokio::time::timeout(WAIT, old.waiting())
                .await
                .expect("fold closes the old connection")
                .unwrap();
        }
    }
    live.expect("at least one window")
}

#[tokio::test]
async fn a_lost_window_is_forgotten_when_its_socket_goes_or_it_gets_too_old() {
    let host = Host::start().await;
    let dir = host.root.parent().unwrap();
    let rebound = dir.join("rebound-inbox.sock");
    let removed = dir.join("removed-inbox.sock");
    let aged = dir.join("aged-inbox.sock");
    let live = dir.join("live-inbox.sock");
    let _inboxes: Vec<_> = [&rebound, &removed, &aged, &live]
        .into_iter()
        .map(|socket| session_inbox(socket))
        .collect();
    let newest = take_over_in_turn(&host, &[&rebound, &removed, &aged, &live]).await;
    for socket in [&rebound, &removed, &aged] {
        let (_, answer) = main_role(&host, "main", socket).await;
        assert_eq!(answer["lost"], json!(true), "{}", socket.display());
    }

    // The process ended and a new process got the same path: its socket is another file, so it is another window.
    std::fs::remove_file(&rebound).unwrap();
    let _again = session_inbox(&rebound);
    let (_, answer) = main_role(&host, "main", &rebound).await;
    assert_eq!(answer, json!({"lost": false, "lost_at": null}));

    // The process ended and removed its socket.
    std::fs::remove_file(&removed).unwrap();
    let (_, answer) = main_role(&host, "main", &removed).await;
    assert_eq!(answer, json!({"lost": false, "lost_at": null}));

    let (_, answer) = main_role(&host, "main", &aged).await;
    assert_eq!(answer["lost"], json!(true));
    host.clock
        .advance(LOST_WINDOW_KEEP + Duration::from_secs(1))
        .unwrap();
    let (_, answer) = main_role(&host, "main", &aged).await;
    assert_eq!(answer, json!({"lost": false, "lost_at": null}));

    // None comes back from the kept file after a restart.
    let host = host.restart().await;
    drop(newest);
    for socket in [&rebound, &removed, &aged] {
        let (_, answer) = main_role(&host, "main", socket).await;
        assert_eq!(answer, json!({"lost": false, "lost_at": null}));
    }
    host.daemon.shutdown().await;
}

#[tokio::test]
async fn an_agent_keeps_only_its_newest_lost_windows() {
    let host = Host::start().await;
    let dir = host.root.parent().unwrap();
    let sockets: Vec<_> = (0..=LOST_WINDOWS_KEPT + 1)
        .map(|n| dir.join(format!("inbox-{n}.sock")))
        .collect();
    let _inboxes: Vec<_> = sockets.iter().map(|socket| session_inbox(socket)).collect();
    let windows: Vec<&Path> = sockets.iter().map(|socket| socket.as_path()).collect();
    let newest = take_over_in_turn(&host, &windows).await;

    // One more lost window than fold keeps: the oldest one is forgotten, the others stay lost.
    let (_, answer) = main_role(&host, "main", windows[0]).await;
    assert_eq!(answer, json!({"lost": false, "lost_at": null}));
    for socket in &windows[1..=LOST_WINDOWS_KEPT] {
        let (_, answer) = main_role(&host, "main", socket).await;
        assert_eq!(answer["lost"], json!(true), "{}", socket.display());
    }
    let host = host.restart().await;
    drop(newest);
    let (_, answer) = main_role(&host, "main", windows[0]).await;
    assert_eq!(answer, json!({"lost": false, "lost_at": null}));
    let (_, answer) = main_role(&host, "main", windows[1]).await;
    assert_eq!(answer["lost"], json!(true));
    host.daemon.shutdown().await;
}
