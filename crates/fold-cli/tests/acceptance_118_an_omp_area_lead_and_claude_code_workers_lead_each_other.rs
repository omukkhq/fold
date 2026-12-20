#![cfg(test)]

// An omp area lead and Claude Code workers work together in both directions. The supervised omp lead runs on the real `fld omp-agent` adapter and the scripted omp of `mixed_review`: it starts a Claude Code task worker (`fld dev stub`) that opens its proposal, and every message to the lead arrives, while its turn runs, while it is idle and after a pause resumed its session. Neither the lead's omp nor any process outside its adapter can act as the lead or as another agent. A Claude Code lead (`fld dev stub`) starts an omp task worker that opens its proposal. `mixed_review::an_omp_area_lead_hands_off_into_a_new_session_with_its_note` holds the lead's hand-off.

use std::fs;

use fold_cli::daemon_client::{self, HandshakeError};
use fold_daemon::mcp::handshake::{Hello, PROTOCOL_VERSION};
use fold_store::testing::eventually;
use serde_json::{Value, json};
use tokio::net::UnixStream;

use crate::mixed_review::{Building, building, get, leading, worker};

/// A lead's turn and its worker's run fold's commands on a loaded test host, so they get longer than one fold step.
const WAIT: std::time::Duration = std::time::Duration::from_secs(90);

/// The messages the omp lead read from its inbox, each with the session that read it.
fn inbox(run: &Building) -> Vec<Value> {
    fs::read_to_string(run.home.join("lead-inbox"))
        .unwrap_or_default()
        .lines()
        .map(|line| serde_json::from_str(line).unwrap())
        .collect()
}

/// Waits until the omp lead has read `body` from its inbox, and gives the session that read it.
async fn read_by_lead(run: &Building, body: &str) -> String {
    eventually(WAIT, async || {
        let errors = run.errors();
        assert!(errors.is_empty(), "{errors}");
        let read = inbox(run);
        read.iter()
            .find(|message| message["body"] == body)
            .map(|message| message["session"].as_str().unwrap().to_owned())
            .ok_or(read)
    })
    .await
}

async fn send_to_lead(run: &Building, body: &str) {
    run.main
        .ok("send_message", json!({"to": ["web-lead"], "body": body}))
        .await;
}

async fn lead_state(run: &Building, state: &str) -> Value {
    eventually(WAIT, async || {
        let errors = run.errors();
        assert!(errors.is_empty(), "{errors}");
        let view = get(&run.api, "/workers").await;
        let lead = worker(&view, "web-lead").clone();
        if lead["state"] == state {
            Ok(lead)
        } else {
            Err(view)
        }
    })
    .await
}

#[tokio::test]
async fn acceptance_118_an_omp_area_lead_starts_a_claude_code_task_worker_and_gets_every_message() {
    let run = leading("lead", &[]).await;
    let session = eventually(WAIT, async || {
        let errors = run.errors();
        assert!(errors.is_empty(), "{errors}");
        fs::read_to_string(run.home.join("lead-busy")).map_err(|_| ())
    })
    .await;
    // A message that comes while the lead's turn runs reaches that turn.
    send_to_lead(&run, "Busy hello").await;
    fs::write(run.home.join("lead-go"), "").unwrap();
    assert_eq!(read_by_lead(&run, "Busy hello").await, session);

    // The Claude Code task worker that the omp lead started opens its proposal and ends.
    let proposal = eventually(WAIT, async || {
        let errors = run.errors();
        assert!(errors.is_empty(), "{errors}");
        let task = get(&run.api, &format!("/tasks/{}", run.task)).await;
        let view = get(&run.api, "/workers").await;
        match task["proposal"]["id"].as_str() {
            Some(id) if worker(&view, "builder")["state"] == "stopped" => Ok(id.to_owned()),
            _ => Err((task, view)),
        }
    })
    .await;
    let view = get(&run.api, "/workers").await;
    let builder = worker(&view, "builder");
    assert_eq!(builder["route"]["runtime"], "claude");
    assert_eq!(builder["started_by"], "web-lead");
    let lead = worker(&view, "web-lead");
    assert_eq!(lead["route"]["runtime"], "omp");
    assert_eq!(lead["route"]["account"], "checker");
    assert_eq!(lead["session_id"], session.as_str());
    let detail = get(&run.api, &format!("/proposals/{proposal}")).await;
    assert_eq!(detail["summary"]["author"], "builder");

    // The lead's tools: its shell runs in its start folder, it reads the project folder, and fold refuses the project folder to its shell and its writes with the reasons a Claude Code lead's hook gives.
    let log = run.log();
    assert_eq!(log["lead_shell"], "exit status 0\nlead\n");
    assert!(
        log["lead_main_shell"].as_str().unwrap().starts_with(
            "fold runs your shell commands only in your own workspaces or in your start folder "
        ),
        "{log}"
    );
    assert!(
        log["lead_read"].as_str().unwrap().contains("[[check]]"),
        "{log}"
    );
    assert_eq!(
        log["lead_write"],
        "the project folder is fold main and changes only through integration; edit the file in your own workspace under .fold/ws/"
    );
    // The lead's omp reaches fold only through its adapter's private client: on its own connection it can act neither as the lead nor as another agent.
    assert_eq!(log["as_self"], "worker_peer_refused");
    assert_eq!(log["as_other"], "worker_peer_refused");
    // Nor can a process outside the lead's process tree.
    let stream = UnixStream::connect(run.home.join("run/fold/fold.sock"))
        .await
        .unwrap();
    let hello = Hello {
        fold: PROTOCOL_VERSION,
        cwd: run.root.clone(),
        pid: std::process::id(),
        agent: Some("web-lead".to_owned()),
        tags: Vec::new(),
        inbox: None,
    };
    match daemon_client::handshake(stream, &hello.into()).await {
        Err(HandshakeError::Refused { code, .. }) => assert_eq!(code, "worker_peer_refused"),
        Err(other) => panic!("{other:?}"),
        Ok(_) => panic!("an outside connection acted as the omp lead"),
    }

    // A message to the idle lead starts a turn of its own.
    lead_state(&run, "idle").await;
    send_to_lead(&run, "Idle hello").await;
    assert_eq!(read_by_lead(&run, "Idle hello").await, session);

    // A pause stops the lead and keeps its session; a message that comes meanwhile reaches it once the resume runs it again in that session.
    lead_state(&run, "idle").await;
    run.main.ok("pause_project", json!({})).await;
    eventually(WAIT, async || {
        let view = get(&run.api, "/workers").await;
        if worker(&view, "web-lead")["route"]["running"] == false {
            Ok(())
        } else {
            Err(view)
        }
    })
    .await;
    send_to_lead(&run, "Resumed hello").await;
    run.main.ok("resume_project", json!({})).await;
    assert_eq!(read_by_lead(&run, "Resumed hello").await, session);
    let prompts: Vec<Value> = fs::read_to_string(run.home.join("prompts"))
        .unwrap()
        .lines()
        .map(|line| serde_json::from_str(line).unwrap())
        .collect();
    assert!(
        prompts
            .iter()
            .all(|turn| turn["session"] == session.as_str()),
        "{prompts:?}"
    );
    let resumed = prompts
        .iter()
        .find(|turn| turn["resumed"] == true)
        .unwrap_or_else(|| panic!("{prompts:?}"));
    assert_ne!(resumed["process"], prompts[0]["process"], "{prompts:?}");
    let errors = run.errors();
    assert!(errors.is_empty(), "{errors}");
}

#[tokio::test]
async fn acceptance_118_a_claude_code_lead_starts_an_omp_task_worker() {
    let run = building("build").await;
    let proposal = eventually(WAIT, async || {
        let errors = run.errors();
        assert!(errors.is_empty(), "{errors}");
        let task = get(&run.api, &format!("/tasks/{}", run.task)).await;
        task["proposal"]["id"]
            .as_str()
            .map(str::to_owned)
            .ok_or(task)
    })
    .await;
    let detail = get(&run.api, &format!("/proposals/{proposal}")).await;
    assert_eq!(detail["summary"]["author"], "builder");
    let view = get(&run.api, "/workers").await;
    assert_eq!(worker(&view, "build-lead")["route"]["runtime"], "claude");
    let builder = worker(&view, "builder");
    assert_eq!(builder["route"]["runtime"], "omp");
    assert_eq!(builder["started_by"], "build-lead");
    let errors = run.errors();
    assert!(errors.is_empty(), "{errors}");
}
