#![cfg(test)]

use fold_core::WorkerState;
use serde_json::json;

use crate::acceptance_23_message_resume::{
    HUMAN, LEAD, feedback, fill_the_area, stopped_task_worker, thread, until_forward_note,
    until_forwarded, until_recipient,
};
use crate::common::acceptance::Harness;
use crate::worker_resume::{MAIN, TASK_WORKER, until_runs, until_state, worker};
use crate::workers_support::FakeClaude;

/// The names of the recipient rows of `message` in its thread, and whether fold wrote a line in that thread.
async fn rows_and_fold_line(harness: &Harness, message: &str) -> (Vec<String>, bool) {
    let thread = thread(harness, message).await;
    let messages = thread["messages"].as_array().unwrap();
    let sent = messages.iter().find(|sent| sent["id"] == message).unwrap();
    let rows = sent["recipients"]
        .as_array()
        .unwrap()
        .iter()
        .map(|row| row["name"].as_str().unwrap().to_owned())
        .collect();
    (rows, messages.iter().any(|sent| sent["sender"] == "fold"))
}

/// A new task of the area; returns its id.
async fn new_task(harness: &Harness) -> String {
    let task = harness
        .call(
            MAIN,
            "create_task",
            json!({"title": "Draw the footer", "labels": ["ui"]}),
        )
        .await;
    task["id"].as_str().unwrap().to_owned()
}

#[tokio::test]
async fn an_author_whose_proposal_is_open_starts_beyond_full_limits_answers_and_stops() {
    let fake = FakeClaude::new("result");
    let (mut harness, _work) = stopped_task_worker(&fake).await;
    let stopped = worker(&harness, TASK_WORKER).await;
    fill_the_area(&harness).await;

    let message = feedback(&harness, "Why a page and not a dialog?").await;
    let runs = until_runs(&fake, TASK_WORKER, 2).await;
    assert_eq!(runs[1].flag("--resume"), Some(stopped.session_id.as_str()));
    assert!(
        runs[1].stdin[1].contains(&format!("- {message} from human:{HUMAN} about T-1")),
        "{}",
        runs[1].stdin[1]
    );
    until_recipient(&harness, &message, TASK_WORKER, |row| {
        !row["pushed_at"].is_null()
    })
    .await;

    harness.connect(TASK_WORKER).await;
    assert_eq!(
        harness.inbox(TASK_WORKER).await,
        std::slice::from_ref(&message)
    );
    harness
        .send_with(
            TASK_WORKER,
            json!({"to": [format!("human:{HUMAN}")], "reply_to": message, "body": "A dialog hides the board."}),
        )
        .await;
    let done = until_state(&harness, TASK_WORKER, WorkerState::Stopped).await;
    assert_eq!(done.session_id, stopped.session_id);
    assert_eq!(fake.runs_of(TASK_WORKER).len(), 2, "one start");

    let row = until_recipient(&harness, &message, TASK_WORKER, |row| {
        !row["delivered_at"].is_null()
    })
    .await;
    assert!(row["forwarded_to"].is_null(), "{row}");
    let (rows, fold_line) = rows_and_fold_line(&harness, &message).await;
    assert_eq!(rows, [TASK_WORKER], "the lead gets no row");
    assert!(!fold_line, "fold writes no forward line");
    assert!(
        !harness.inbox(LEAD).await.contains(&message),
        "the lead gets nothing"
    );
}

#[tokio::test]
async fn the_answering_author_counts_so_the_limits_refuse_other_starts_until_it_stops() {
    let fake = FakeClaude::new("result")
        .resuming_with("resumed")
        .holding_resumed_turns();
    let (mut harness, _work) = stopped_task_worker(&fake).await;
    let other = fill_the_area(&harness).await;

    let message = feedback(&harness, "Why a page?").await;
    until_runs(&fake, TASK_WORKER, 2).await;
    harness
        .call(MAIN, "stop_worker", json!({"name": other}))
        .await;
    until_state(&harness, &other, WorkerState::Stopped).await;
    let footer = new_task(&harness).await;
    let refused = harness
        .refused(
            LEAD,
            "start_worker",
            json!({"role": "task_worker", "tasks": [footer], "queue": false}),
        )
        .await;
    assert_eq!(
        refused["code"], "worker_limit_reached",
        "the answering author alone fills the area: {refused}"
    );

    harness.connect(TASK_WORKER).await;
    harness
        .send_with(
            TASK_WORKER,
            json!({"to": [format!("human:{HUMAN}")], "reply_to": message, "body": "It links better."}),
        )
        .await;
    fake.release(1, None);
    until_state(&harness, TASK_WORKER, WorkerState::Stopped).await;
    assert_eq!(fake.runs_of(TASK_WORKER).len(), 2);
    assert_eq!(
        fake.runs_of(&other).len(),
        1,
        "no start of the other worker"
    );
    let started = harness
        .call(
            LEAD,
            "start_worker",
            json!({"role": "task_worker", "tasks": [footer]}),
        )
        .await;
    assert!(started["worker"]["name"].is_string(), "{started}");
}

#[tokio::test]
async fn an_author_whose_session_is_gone_at_the_start_beyond_the_limits_sends_the_message_on() {
    let fake = FakeClaude::new("result").lost_sessions();
    let (harness, _work) = stopped_task_worker(&fake).await;
    fill_the_area(&harness).await;

    let message = feedback(&harness, "Why a page?").await;
    let row = until_forwarded(&harness, &message, TASK_WORKER).await;
    assert_eq!(row["forwarded_to"], LEAD, "{row}");
    let note = until_forward_note(&harness, &message).await;
    assert_eq!(
        note["body"],
        format!("@{TASK_WORKER} cannot start now, so fold sent {message} on to @{LEAD}.")
    );
    let runs = fake.runs_of(TASK_WORKER);
    assert_eq!(runs.len(), 2, "one resume, no new session");
    assert!(runs[1].has("--resume"));
    let failed = until_state(&harness, TASK_WORKER, WorkerState::Failed).await;
    assert_eq!(failed.failed_reason.as_deref(), Some("session_lost"));
}
