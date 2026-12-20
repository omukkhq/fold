#![cfg(test)]

use std::time::Duration;

use axum::http::Method;
use fold_core::{AgentName, WorkerState};
use fold_daemon::services::messages::StopCarry;
use fold_store::testing::eventually;
use serde_json::{Value, json};

use crate::acceptance_23_message_resume::{
    HUMAN, LEAD, feedback, fill_the_area, stopped_task_worker, until_recipient, write_config,
};
use crate::common::acceptance::{Harness, SLUG, WAIT};
use crate::worker_resume::{
    MAIN, TASK_WORKER, proposed_by_a_task_worker, request_changes, until_runs, until_state,
};
use crate::workers_support::FakeClaude;

/// Owed work counts only when it comes after the start of the worker it is owed to.
const STEP: Duration = Duration::from_secs(1);

pub fn step(harness: &Harness) {
    harness.project.clock().advance(STEP).unwrap();
}

/// Every stdin line of every run of `agent`, joined.
pub fn stdin_of(fake: &FakeClaude, agent: &str) -> String {
    fake.runs_of(agent)
        .iter()
        .flat_map(|run| run.stdin.clone())
        .collect::<Vec<_>>()
        .join("\n")
}

/// A second task worker that the lead starts on the new task `T-2`, which proposes `P-2` and stops; returns its name.
async fn second_author(harness: &mut Harness) -> String {
    harness
        .call(
            MAIN,
            "create_task",
            json!({"title": "Draw the menu", "labels": ["ui"]}),
        )
        .await;
    let started = harness
        .call(
            LEAD,
            "start_worker",
            json!({"role": "task_worker", "tasks": ["T-2"]}),
        )
        .await;
    let name = started["worker"]["name"].as_str().unwrap().to_owned();
    until_state(harness, &name, WorkerState::Idle).await;
    harness.connect(&name).await;
    let work = harness.start_work(&name, "T-2").await;
    work.write(&[("menu.html", "<p>menu</p>\n")]);
    assert_eq!(harness.propose(&name, &work, "Draw the menu").await, "P-2");
    until_state(harness, &name, WorkerState::Stopped).await;
    harness.disconnect(&name).await;
    name
}

/// Fills the area's one place with a task worker on the new task `T-3`; returns its name.
async fn fill_with_a_third_task(harness: &Harness) -> String {
    write_config(harness, "[workers]\nmax_per_area = 1\n");
    harness
        .call(
            MAIN,
            "create_task",
            json!({"title": "Draw the footer", "labels": ["ui"]}),
        )
        .await;
    let started = harness
        .call(
            LEAD,
            "start_worker",
            json!({"role": "task_worker", "tasks": ["T-3"]}),
        )
        .await;
    let name = started["worker"]["name"].as_str().unwrap().to_owned();
    until_state(harness, &name, WorkerState::Idle).await;
    name
}

/// What the Stop hook of the task worker gets now.
async fn stop_hook(harness: &Harness) -> StopCarry {
    harness
        .handle
        .messages(harness.project.registry())
        .carry_for_stop(&AgentName::parse(TASK_WORKER).unwrap())
        .await
        .unwrap()
}

/// The recipient row of `name` on `message`.
async fn row_of(harness: &Harness, message: &str, name: &str) -> Value {
    until_recipient(harness, message, name, |_| true).await
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn requested_changes_during_an_answer_beyond_the_limits_wait_in_the_queue_after_it() {
    let fake = FakeClaude::new("result")
        .resuming_with("resumed")
        .holding_resumed_turns();
    let (mut harness, _work) = stopped_task_worker(&fake).await;
    let earlier = second_author(&mut harness).await;
    let filler = fill_with_a_third_task(&harness).await;
    step(&harness);
    request_changes(&harness, "P-2", "Shorter labels.").await;
    step(&harness);

    let question = feedback(&harness, "Why a page and not a dialog?").await;
    until_runs(&fake, TASK_WORKER, 2).await;
    assert_eq!(
        fake.runs_of(&earlier).len(),
        1,
        "the owed resume of P-2 waits for a place"
    );
    step(&harness);
    request_changes(&harness, "P-1", "Use a dialog.").await;
    // The notice of a later message goes out after the review's, so its push shows that the review's notice was held.
    let later = feedback(&harness, "And the footer?").await;
    until_recipient(&harness, &later, TASK_WORKER, |row| {
        !row["pushed_at"].is_null()
    })
    .await;
    fake.release(1, None);
    fake.release(2, None);
    harness.connect(TASK_WORKER).await;
    // The later message's notice carried both messages whole, so once the model answered its turn the inbox has nothing more.
    eventually(WAIT, async || {
        let inbox = harness.inbox(TASK_WORKER).await;
        if inbox.is_empty() { Ok(()) } else { Err(inbox) }
    })
    .await;
    harness
        .send_with(
            TASK_WORKER,
            json!({"to": [format!("human:{HUMAN}")], "reply_to": question, "body": "A dialog hides the board."}),
        )
        .await;
    until_state(&harness, TASK_WORKER, WorkerState::Stopped).await;
    harness.disconnect(TASK_WORKER).await;
    let told = stdin_of(&fake, TASK_WORKER);
    assert!(
        !told.contains("changes requested"),
        "no notice of the requested changes: {told}"
    );
    assert_eq!(fake.runs_of(TASK_WORKER).len(), 2);
    assert_eq!(
        fake.runs_of(&earlier).len(),
        1,
        "the filler still holds the place"
    );

    harness
        .call(MAIN, "stop_worker", json!({"name": filler}))
        .await;
    let runs = until_runs(&fake, &earlier, 2).await;
    assert!(
        runs[1].stdin[1].contains("P-2 v1 for T-2: changes requested"),
        "{}",
        runs[1].stdin[1]
    );
    assert_eq!(
        fake.runs_of(TASK_WORKER).len(),
        2,
        "the resume owed first takes the free place"
    );

    harness
        .call(MAIN, "stop_worker", json!({"name": earlier}))
        .await;
    let runs = until_runs(&fake, TASK_WORKER, 3).await;
    assert!(runs[2].has("--resume"));
    assert!(
        runs[2].stdin[1].contains("P-1 v1 for T-1: changes requested")
            && runs[2].stdin[1].contains("Use a dialog."),
        "{}",
        runs[2].stdin[1]
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn failed_integration_checks_during_an_answer_beyond_the_limits_wait_for_the_owed_resume() {
    let fake = FakeClaude::new("result")
        .resuming_with("resumed")
        .holding_resumed_turns();
    let checks = "[[check]]\nname = \"e2e\"\nrun = \"exit 3\"\nstage = \"integration\"\n";
    let (mut harness, _work) = proposed_by_a_task_worker(
        &fake,
        &[("page.html", "<p>page</p>\n"), ("fold-checks.toml", checks)],
    )
    .await;
    harness.disconnect(TASK_WORKER).await;
    let filler = fill_the_area(&harness).await;

    let question = feedback(&harness, "Why a page and not a dialog?").await;
    let runs = until_runs(&fake, TASK_WORKER, 2).await;
    assert!(
        runs[1].stdin[1].contains("Answer only and do not work on your task now"),
        "{}",
        runs[1].stdin[1]
    );
    step(&harness);
    harness.approve("P-1").await;
    for (path, body) in [
        (
            "reviews",
            json!({"version": 1, "verdict": "approve", "body": "Looks right."}),
        ),
        ("integrate", json!({"expected_version": 1})),
    ] {
        let (status, answer) = harness
            .http(
                Method::POST,
                &format!("/api/v1/projects/{SLUG}/proposals/P-1/{path}"),
                Some(&body),
                crate::common::acceptance::HUMAN,
            )
            .await;
        assert!(status.is_success(), "{path}: {answer}");
    }
    let note = eventually(WAIT, async || {
        let events = harness.events().await;
        events
            .into_iter()
            .find(|event| {
                event.kind == "message.sent"
                    && event.actor == "fold"
                    && event.proposal.as_deref() == Some("P-1")
                    && event.data["recipients"].as_array().is_some_and(|names| {
                        names.iter().any(|name| name.as_str() == Some(TASK_WORKER))
                    })
            })
            .and_then(|event| event.data["message"].as_str().map(str::to_owned))
            .ok_or(())
    })
    .await;
    let hook = stop_hook(&harness).await;
    assert!(
        hook.messages == [question.parse().unwrap()] && hook.unread == 1,
        "the Stop hook carries the question and not the note while the author answers: {:?} {:?}",
        hook.text,
        hook.messages
    );
    harness.connect(TASK_WORKER).await;
    let read = harness.inbox(TASK_WORKER).await;
    assert_eq!(
        read,
        std::slice::from_ref(&question),
        "get_inbox leaves out the note"
    );
    let author = crate::worker_resume::worker(&harness, TASK_WORKER).await;
    let unread = harness
        .handle
        .messages(harness.project.registry())
        .unread_count(author.agent_id, &author.agent)
        .await
        .unwrap();
    assert_eq!(unread, 1, "the footer does not count the note");
    let row = row_of(&harness, &note, TASK_WORKER).await;
    assert!(
        row["delivered_at"].is_null(),
        "the read leaves the note undelivered: {row}"
    );
    // The notice of a later message goes out after fold's note, so its push shows that the note was held.
    let later = feedback(&harness, "And the footer?").await;
    until_recipient(&harness, &later, TASK_WORKER, |row| {
        !row["pushed_at"].is_null()
    })
    .await;
    fake.release(1, None);
    fake.release(2, None);
    until_state(&harness, TASK_WORKER, WorkerState::Stopped).await;
    harness.disconnect(TASK_WORKER).await;
    let told = stdin_of(&fake, TASK_WORKER);
    assert!(
        !told.contains(&note) && !told.contains("integration checks"),
        "no notice and no carry of fold's note: {told}"
    );
    let row = row_of(&harness, &note, TASK_WORKER).await;
    assert!(
        row["delivered_at"].is_null() && row["acknowledged_at"].is_null(),
        "the note stays unread: {row}"
    );
    assert_eq!(fake.runs_of(TASK_WORKER).len(), 2);

    harness
        .call(MAIN, "stop_worker", json!({"name": filler}))
        .await;
    let runs = until_runs(&fake, TASK_WORKER, 3).await;
    assert!(runs[2].has("--resume"));
    assert!(
        runs[2].stdin[1].contains("P-1 v1 for T-1: its integration checks failed")
            && runs[2].stdin[1].contains("e2e"),
        "the owed resume tells the failed checks: {}",
        runs[2].stdin[1]
    );
    let row = row_of(&harness, &note, TASK_WORKER).await;
    assert!(
        row["acknowledged_at"].is_null(),
        "the note waits in the resumed worker's inbox: {row}"
    );
    let hook = stop_hook(&harness).await;
    assert_eq!(
        hook.messages,
        [note.parse().unwrap()],
        "the resumed worker's Stop hook carries the note: {:?} {:?}",
        hook.text,
        hook.messages
    );
    assert!(
        hook.text
            .as_deref()
            .is_some_and(|text| text.contains("The integration checks of P-1 v1")),
        "{:?} {:?}",
        hook.text,
        hook.messages
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn an_author_answering_inside_the_limits_still_gets_the_notice_of_requested_changes() {
    let fake = FakeClaude::new("result");
    let (mut harness, _work) = stopped_task_worker(&fake).await;

    let question = feedback(&harness, "Why a page?").await;
    until_runs(&fake, TASK_WORKER, 2).await;
    until_state(&harness, TASK_WORKER, WorkerState::Idle).await;
    step(&harness);
    request_changes(&harness, "P-1", "Use a dialog.").await;
    let told = eventually(WAIT, async || {
        let told = stdin_of(&fake, TASK_WORKER);
        if told.contains("P-1 changes requested") {
            Ok(told)
        } else {
            Err(told)
        }
    })
    .await;
    assert!(
        told.contains(&format!("- {question} from human:{HUMAN}")),
        "{told}"
    );

    harness.connect(TASK_WORKER).await;
    assert!(harness.inbox(TASK_WORKER).await.contains(&question));
    harness
        .send_with(
            TASK_WORKER,
            json!({"to": [format!("human:{HUMAN}")], "reply_to": question, "body": "It links better."}),
        )
        .await;
    let row = crate::worker_resume::worker(&harness, TASK_WORKER).await;
    assert!(
        row.state.is_running(),
        "the requested changes keep it running: {:?}",
        row.state
    );
    assert_eq!(fake.runs_of(TASK_WORKER).len(), 2);
}
