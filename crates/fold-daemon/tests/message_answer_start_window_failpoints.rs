#![cfg(test)]

use axum::http::Method;
use fold_core::AgentName;
use fold_store::testing::eventually;
use serde_json::json;

use crate::acceptance_23_message_resume::{feedback, fill_the_area, stopped_task_worker};
use crate::common::acceptance::{SLUG, WAIT};
use crate::message_answer_owed_work::{stdin_of, step};
use crate::worker_resume::{
    MAIN, TASK_WORKER, proposed_by_a_task_worker, request_changes, until_runs,
};
use crate::workers_failpoints::{arrival, hold};
use crate::workers_support::FakeClaude;

/// Between the read of a stopped worker's own owed work and the start for its messages.
const READ: &str = "worker_answer_owed_work_read";
/// Between the decision to start an author beyond full limits and that start.
const DECIDED: &str = "worker_answer_beyond_limits_decided";
/// Between the commit of a start and the launch of its process, whose stdin then takes notices.
const COMMITTED: &str = "worker_resume_committed";

/// A request for changes commits after fold read that the stopped author owes no own work and before its start for a message. The start finds the changes on the writer and starts nothing, so the owed resume tells them.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn requested_changes_between_the_read_and_the_answer_start_are_told_by_the_owed_resume() {
    let scenario = fail::FailScenario::setup();
    let fake = FakeClaude::new("result");
    let (harness, _work) = stopped_task_worker(&fake).await;
    let (read, start_goes_on) = hold(READ);

    step(&harness);
    feedback(&harness, "Why a page?").await;
    arrival(read).await;
    request_changes(&harness, "P-1", "Use a dialog.").await;
    start_goes_on.send(()).unwrap();
    fail::remove(READ);

    let runs = until_runs(&fake, TASK_WORKER, 2).await;
    assert!(
        runs[1].stdin[1].contains("P-1 v1 for T-1: changes requested")
            && runs[1].stdin[1].contains("Use a dialog."),
        "the resume tells the requested changes: {}",
        runs[1].stdin[1]
    );
    scenario.teardown();
}

/// Failed integration checks commit after fold read that the stopped author owes no own work and before its start for a message. The start finds them on the writer and starts nothing, so the owed resume tells them.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn failed_integration_checks_between_the_read_and_the_answer_start_are_told_by_the_owed_resume()
 {
    let scenario = fail::FailScenario::setup();
    let fake = FakeClaude::new("result");
    let checks = "[[check]]\nname = \"e2e\"\nrun = \"exit 3\"\nstage = \"integration\"\n";
    let (mut harness, _work) = proposed_by_a_task_worker(
        &fake,
        &[("page.html", "<p>page</p>\n"), ("fold-checks.toml", checks)],
    )
    .await;
    harness.disconnect(TASK_WORKER).await;
    let (read, start_goes_on) = hold(READ);

    step(&harness);
    feedback(&harness, "Why a page and not a dialog?").await;
    arrival(read).await;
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
    eventually(WAIT, async || {
        harness
            .events()
            .await
            .into_iter()
            .find(|event| {
                event.kind == "message.sent"
                    && event.actor == "fold"
                    && event.proposal.as_deref() == Some("P-1")
                    && event.data["recipients"].as_array().is_some_and(|names| {
                        names.iter().any(|name| name.as_str() == Some(TASK_WORKER))
                    })
            })
            .ok_or(())
    })
    .await;
    start_goes_on.send(()).unwrap();
    fail::remove(READ);

    let runs = until_runs(&fake, TASK_WORKER, 2).await;
    assert!(runs[1].has("--resume"));
    assert!(
        runs[1].stdin[1].contains("P-1 v1 for T-1: its integration checks failed")
            && runs[1].stdin[1].contains("e2e"),
        "the owed resume tells the failed checks: {}",
        runs[1].stdin[1]
    );
    scenario.teardown();
}

/// Under full limits a request for changes commits after fold decided to start the author beyond the limits and before that start. The start finds the changes on the writer, starts nothing and ends the hold of owed work, and the owed resume tells them once a place frees.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn requested_changes_before_the_start_beyond_the_limits_stay_owed_for_the_resume() {
    let scenario = fail::FailScenario::setup();
    let fake = FakeClaude::new("result");
    let (harness, _work) = stopped_task_worker(&fake).await;
    let filler = fill_the_area(&harness).await;
    let (decided, start_goes_on) = hold(DECIDED);

    step(&harness);
    feedback(&harness, "Why a page?").await;
    arrival(decided).await;
    request_changes(&harness, "P-1", "Use a dialog.").await;
    start_goes_on.send(()).unwrap();
    fail::remove(DECIDED);

    let author = AgentName::parse(TASK_WORKER).unwrap();
    eventually(WAIT, async || {
        if harness.handle.push.holds_owed_work(&author) {
            Err(())
        } else {
            Ok(())
        }
    })
    .await;
    assert_eq!(
        fake.runs_of(TASK_WORKER).len(),
        1,
        "no start beyond the limits"
    );
    harness
        .call(MAIN, "stop_worker", json!({"name": filler}))
        .await;
    let runs = until_runs(&fake, TASK_WORKER, 2).await;
    assert!(
        runs[1].stdin[1].contains("P-1 v1 for T-1: changes requested")
            && !runs[1].stdin[1].contains("Answer only"),
        "the owed resume tells the requested changes: {}",
        runs[1].stdin[1]
    );
    scenario.teardown();
}

/// A request for changes commits after the start for a message and before the started process's stdin takes notices, so its push notice finds no target. fold tells it to the running author after the launch.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn requested_changes_between_the_start_and_the_launch_are_told_to_the_running_author() {
    let scenario = fail::FailScenario::setup();
    let fake = FakeClaude::new("result");
    let (harness, _work) = stopped_task_worker(&fake).await;
    let (committed, launch_goes_on) = hold(COMMITTED);

    feedback(&harness, "Why a page?").await;
    arrival(committed).await;
    step(&harness);
    request_changes(&harness, "P-1", "Use a dialog.").await;
    launch_goes_on.send(()).unwrap();
    fail::remove(COMMITTED);

    let told = eventually(WAIT, async || {
        let told = stdin_of(&fake, TASK_WORKER);
        if told.contains("Work you proposed needs you again.")
            && told.contains("P-1 v1 for T-1: changes requested")
        {
            Ok(told)
        } else {
            Err(told)
        }
    })
    .await;
    assert!(told.contains("Use a dialog."), "{told}");
    assert_eq!(fake.runs_of(TASK_WORKER).len(), 2, "one start");
    scenario.teardown();
}
