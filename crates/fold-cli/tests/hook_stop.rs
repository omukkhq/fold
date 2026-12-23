use std::path::{Path, PathBuf};
use std::process::Output;
use std::sync::Arc;

use fold_core::{Address, AgentName, ManualClock, MessageBody};
use fold_daemon::projects::{ProjectHandle, Slot};
use fold_daemon::services::messages::{MessageService, SendMessage};
use fold_daemon::{Daemon, DaemonConfig, RunningDaemon};
use serde_json::json;

use crate::common::{Host, daemons, feed};

/// A daemon of the host on a socket of its own, with agents `frontend` and `backend` in project `app`.
#[cfg(test)]
async fn start(host: &Host) -> (RunningDaemon, PathBuf, Arc<ProjectHandle>) {
    let dir = host.dir.path().join("elsewhere");
    let socket = dir.join("test.sock");
    let daemon = Daemon::start(
        DaemonConfig {
            listen: "127.0.0.1:0".parse().unwrap(),
            socket: socket.clone(),
            data_dir: host.data_home().join("fold"),
            runtime_dir: dir,
            web_dir: None,
            session_lifetime: fold_daemon::services::projects::DEFAULT_SESSION_LIFETIME,
        },
        Arc::new(ManualClock::new()),
    )
    .await
    .unwrap();
    let Some(Slot::Open(handle)) = daemon.state().projects.slot("app") else {
        panic!("the project app is not open");
    };
    let agents = handle.agents();
    for name in ["frontend", "backend"] {
        let mut ctx = agents.start_session(1).await.unwrap();
        agents
            .register_agent(&mut ctx, &AgentName::parse(name).unwrap(), &[])
            .await
            .unwrap();
    }
    (daemon, socket, handle)
}

#[cfg(test)]
async fn send_to_frontend(daemon: &RunningDaemon, handle: &ProjectHandle) {
    let messages = MessageService::new(
        handle.store.clone(),
        daemon.state().registry.clone(),
        handle.bus.clone(),
        handle.clock.clone(),
    );
    let backend = fold_core::WorkerName::parse("backend").unwrap();
    let actor = fold_core::Actor::Agent(fold_core::AgentActor {
        agent: backend.agent(),
        worker: backend,
        tags: Vec::new(),
    });
    messages
        .send(
            &actor,
            SendMessage {
                to: Address::parse_all(&["frontend"]).unwrap(),
                body: MessageBody::parse("text").unwrap(),
                task: None,
                proposal: None,
                reply_to: None,
            },
        )
        .await
        .unwrap();
}

/// `fld hook stop` with `stdin`, run in the project root; `socket` is passed as `--socket` when given.
#[cfg(test)]
async fn hook(host: &Host, socket: Option<&Path>, agent: Option<&str>, stdin: &str) -> Output {
    let mut args = vec!["hook", "stop"];
    if let Some(socket) = socket {
        args.extend(["--socket", socket.to_str().unwrap()]);
    }
    let mut command = host.fold(&args, &host.root);
    if let Some(agent) = agent {
        command.env("FOLD_AGENT", agent);
    }
    let mut child = command.spawn().unwrap();
    feed(&mut child, stdin).await;
    child.wait_with_output().await.unwrap()
}

#[cfg(test)]
fn text(bytes: &[u8]) -> &str {
    std::str::from_utf8(bytes).unwrap()
}

#[cfg(test)]
fn stop_input(cwd: &Path, active: bool) -> String {
    json!({"session_id": "s", "hook_event_name": "Stop", "stop_hook_active": active, "cwd": cwd})
        .to_string()
}

#[tokio::test(flavor = "multi_thread")]
async fn unread_messages_keep_the_turn_going_once() {
    let host = Host::new().await;
    let (daemon, socket, handle) = start(&host).await;
    let input = stop_input(&host.root, false);
    let output = hook(&host, Some(&socket), Some("frontend"), &input).await;
    assert_eq!(output.status.code(), Some(0));
    assert!(
        output.stdout.is_empty() && output.stderr.is_empty(),
        "no unread messages, no output"
    );

    send_to_frontend(&daemon, &handle).await;
    send_to_frontend(&daemon, &handle).await;
    let output = hook(&host, Some(&socket), Some("frontend"), &input).await;
    assert_eq!(output.status.code(), Some(0));
    assert_eq!(text(&output.stderr), "");
    let answer: serde_json::Value = serde_json::from_str(text(&output.stdout)).unwrap();
    assert_eq!(
        answer,
        json!({
            "decision": "block",
            "reason": "fold: 2 new messages. [m-1 from backend] \"text\" [m-2 from backend] \"text\"",
        }),
        "the reason carries the messages, so the agent needs no get_inbox call"
    );
    let output = hook(&host, Some(&socket), Some("frontend"), &input).await;
    assert_eq!(output.status.code(), Some(0));
    assert!(
        output.stdout.is_empty() && output.stderr.is_empty(),
        "a stop keeps the turn going once for a message: the carried ones are delivered and named, so they keep no later turn going while unacknowledged"
    );
    send_to_frontend(&daemon, &handle).await;
    let output = hook(&host, Some(&socket), Some("frontend"), &input).await;
    let answer: serde_json::Value = serde_json::from_str(text(&output.stdout)).unwrap();
    assert_eq!(
        answer,
        json!({"decision": "block", "reason": "fold: 1 new message. [m-3 from backend] \"text\""}),
        "a new message keeps the turn going again"
    );
    let output = hook(&host, Some(&socket), Some("frontend"), &input).await;
    assert!(output.stdout.is_empty() && output.stderr.is_empty());

    let continued = stop_input(&host.root, true);
    let output = hook(&host, Some(&socket), Some("frontend"), &continued).await;
    assert_eq!(output.status.code(), Some(0));
    assert!(output.stdout.is_empty() && output.stderr.is_empty());

    let output = hook(&host, Some(&socket), None, &input).await;
    assert_eq!(output.status.code(), Some(0));
    assert!(
        output.stdout.is_empty() && output.stderr.is_empty(),
        "without FOLD_AGENT the hook does nothing"
    );
    daemon.shutdown().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn the_hooks_of_an_agent_with_a_main_record_reach_the_daemon_and_stop_blocks_once_for_unread()
{
    let host = Host::new().await;
    let (daemon, socket, handle) = start(&host).await;
    let record = fold_core::ProjectPaths::new(&host.root)
        .main_session(&AgentName::parse("frontend").unwrap());
    std::fs::create_dir_all(record.parent().unwrap()).unwrap();
    std::fs::write(&record, "11111111-1111-4111-8111-111111111111\n").unwrap();
    let input = stop_input(&host.root, false);

    // Without unread messages the Stop hook lets the turn end, and frontend, which is not the main agent, has no note to give; an empty stderr shows that each route took the path and the body.
    let output = hook(&host, Some(&socket), Some("frontend"), &input).await;
    assert_eq!(output.status.code(), Some(0));
    assert_eq!(text(&output.stderr), "");
    assert_eq!(text(&output.stdout), "");
    let mut command = host.fold(
        &["hook", "pre-compact", "--socket", socket.to_str().unwrap()],
        &host.root,
    );
    command.env("FOLD_AGENT", "frontend");
    let mut child = command.spawn().unwrap();
    feed(&mut child, &input).await;
    let output = child.wait_with_output().await.unwrap();
    assert_eq!(output.status.code(), Some(0));
    assert_eq!(text(&output.stderr), "");
    assert_eq!(text(&output.stdout), "");

    // The Stop hook of an agent with a record blocks once for a message from another agent, and the stop that the block caused ends the turn.
    send_to_frontend(&daemon, &handle).await;
    let output = hook(&host, Some(&socket), Some("frontend"), &input).await;
    assert_eq!(text(&output.stderr), "");
    let answer: serde_json::Value = serde_json::from_str(text(&output.stdout)).unwrap();
    assert_eq!(answer["decision"], "block");
    let continued = stop_input(&host.root, true);
    let output = hook(&host, Some(&socket), Some("frontend"), &continued).await;
    assert_eq!(output.status.code(), Some(0));
    assert!(output.stdout.is_empty() && output.stderr.is_empty());
    daemon.shutdown().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn malformed_input_and_unknown_agents_exit_0_with_one_line() {
    let host = Host::new().await;
    let (daemon, socket, _handle) = start(&host).await;
    for (agent, stdin, code) in [
        ("frontend", "not json".to_owned(), "invalid_request"),
        (
            "frontend",
            "{\"stop_hook_active\": false}".to_owned(),
            "invalid_request",
        ),
        (
            "ghost",
            stop_input(&host.root, false),
            "agent_not_registered",
        ),
    ] {
        let output = hook(&host, Some(&socket), Some(agent), &stdin).await;
        assert_eq!(output.status.code(), Some(0), "{stdin}");
        assert!(output.stdout.is_empty(), "{stdin}");
        assert_eq!(text(&output.stderr), format!("fld hook stop: {code}\n"));
    }
    daemon.shutdown().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn without_a_running_daemon_the_hook_starts_none() {
    let host = Host::new().await;
    let output = hook(
        &host,
        None,
        Some("frontend"),
        &stop_input(&host.root, false),
    )
    .await;
    assert_eq!(output.status.code(), Some(0));
    assert!(output.stdout.is_empty());
    assert_eq!(text(&output.stderr), "fld hook stop: daemon_unreachable\n");
    assert!(!host.default_socket().exists());
    assert!(daemons(&host.default_socket()).is_empty());
}
