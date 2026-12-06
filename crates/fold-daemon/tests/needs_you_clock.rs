#![cfg(test)]

use std::time::Duration;

use axum::http::{Method, StatusCode};
use fold_core::events::types;
use fold_daemon::jobs::{JobProgress, spawn_needs_you_clock, spawn_notify};
use fold_daemon::services::events::BusMessage;
use serde_json::json;
use tokio::sync::{broadcast, watch};

use crate::common::acceptance::{HUMAN, Harness};
use crate::webhook_notices::Receiver;

const MAIN: &str = "frontend";
const WAIT: Duration = Duration::from_secs(20);
const TICK: Duration = Duration::from_millis(10);

/// `frontend` is the main agent, a webhook target with no window wants only `needs_you.opened`, and the notifier and the Needs you clock run. Returns the harness, the receiver, the progress of the two jobs and the sender that stops them.
async fn setup() -> (
    Harness,
    Receiver,
    watch::Receiver<JobProgress>,
    watch::Receiver<JobProgress>,
    watch::Sender<bool>,
) {
    let h = Harness::start_without_leads().await;
    h.make_main(MAIN).await;
    let receiver = Receiver::start(&[]).await;
    let (status, body) = h
        .http(
            Method::POST,
            "/api/v1/projects/demo/notify/targets",
            Some(&json!({"kind": "webhook", "name": "pager", "url": receiver.url, "events": ["needs_you.opened"], "window_seconds": 0})),
            HUMAN,
        )
        .await;
    assert_eq!(status, StatusCode::CREATED, "{body}");
    let (stop, stopped) = watch::channel(false);
    let notify = spawn_notify(h.state.clone(), TICK, stopped.clone()).progress();
    let clock = spawn_needs_you_clock(h.state.clone(), TICK, stopped).progress();
    (h, receiver, notify, clock, stop)
}

/// The main agent builds a task of Main that it approves itself, without the human review mark, and opens its proposal; returns the proposal id.
async fn open_main_proposal(h: &Harness) -> String {
    let planned = h
        .call(
            MAIN,
            "create_task_plan",
            json!({"tasks": [
                {"key": "own", "title": "Write the agent notes", "description": "Acceptance: AGENTS.md exists", "labels": ["main"], "main_approves": true},
            ]}),
        )
        .await;
    let task = planned["tasks"][0]["id"].as_str().unwrap().to_owned();
    let work = h.start_work(MAIN, &task).await;
    work.write(&[("AGENTS.md", "# Notes\n")]);
    h.propose(MAIN, &work, "Write the agent notes").await
}

/// Waits until a job made a look after this call.
async fn look(progress: &mut watch::Receiver<JobProgress>) {
    let checks = progress.borrow().checks;
    tokio::time::timeout(WAIT, progress.wait_for(|seen| seen.checks > checks))
        .await
        .unwrap()
        .unwrap();
}

/// The `needs_you.changed` events the bus carried so far.
fn signals(bus: &mut broadcast::Receiver<BusMessage>) -> Vec<serde_json::Value> {
    let mut found = Vec::new();
    while let Ok(message) = bus.try_recv() {
        if let BusMessage::Live(event) = message
            && event.event_type == types::NEEDS_YOU_CHANGED
        {
            found.push(event.data.clone());
        }
    }
    found
}

/// A pass of the notifier and a look of the Needs you clock, both after this call: a stored event makes each of them look.
async fn settle(
    h: &Harness,
    notify: &mut watch::Receiver<JobProgress>,
    clock: &mut watch::Receiver<JobProgress>,
) {
    let notify_checks = notify.borrow().checks;
    let clock_checks = clock.borrow().checks;
    h.call(
        MAIN,
        "send_message",
        json!({"to": ["humans"], "body": "Status: the notes are in review."}),
    )
    .await;
    tokio::time::timeout(WAIT, notify.wait_for(|seen| seen.checks > notify_checks))
        .await
        .unwrap()
        .unwrap();
    tokio::time::timeout(WAIT, clock.wait_for(|seen| seen.checks > clock_checks))
        .await
        .unwrap()
        .unwrap();
}

#[tokio::test]
async fn an_unapproved_proposal_of_main_reaches_the_target_and_the_stream_at_ten_minutes() {
    let (h, mut receiver, mut notify, mut clock, _stop) = setup().await;
    let mut bus = h.handle.bus.subscribe();
    open_main_proposal(&h).await;
    settle(&h, &mut notify, &mut clock).await;
    h.project
        .clock()
        .advance(Duration::from_secs(10 * 60 - 1))
        .unwrap();
    h.state.projects.notify().unwrap().wake(Some("demo"));
    look(&mut notify).await;
    assert!(receiver.none_waiting(), "the main agent still has time");
    assert!(signals(&mut bus).is_empty());

    h.project.clock().advance(Duration::from_secs(1)).unwrap();
    let post = receiver.next().await;
    assert_eq!(post.types(), ["needs_you.opened"]);
    assert_eq!(post.json()["data"]["notices"][0]["kind"], "human_review");
    tokio::time::timeout(WAIT, clock.wait_for(|seen| seen.cycles >= 1))
        .await
        .unwrap()
        .unwrap();
    assert_eq!(signals(&mut bus), [json!({"project": "demo"})]);

    h.project.clock().advance(Duration::from_secs(60)).unwrap();
    settle(&h, &mut notify, &mut clock).await;
    assert!(signals(&mut bus).is_empty(), "the signal comes once");
    assert_eq!(clock.borrow().cycles, 1);
    assert!(receiver.none_waiting());
}

#[tokio::test]
async fn an_approval_inside_the_ten_minutes_sends_no_signal_and_no_notice() {
    let (h, mut receiver, mut notify, mut clock, _stop) = setup().await;
    let mut bus = h.handle.bus.subscribe();
    let proposal = open_main_proposal(&h).await;
    h.project
        .clock()
        .advance(Duration::from_secs(9 * 60))
        .unwrap();
    let version = h.version_of(MAIN, &proposal).await;
    h.call(
        MAIN,
        "submit_review",
        json!({"id": proposal, "version": version, "verdict": "approve", "body": "Checked."}),
    )
    .await;
    settle(&h, &mut notify, &mut clock).await;

    h.project
        .clock()
        .advance(Duration::from_secs(2 * 60))
        .unwrap();
    settle(&h, &mut notify, &mut clock).await;
    assert!(receiver.none_waiting());
    assert!(signals(&mut bus).is_empty());
    assert_eq!(clock.borrow().cycles, 0);
}
