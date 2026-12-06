#![cfg(test)]

use axum::http::Method;
use fold_store::testing::eventually;
use serde_json::json;

use crate::acceptance_23_message_resume::{feedback, stopped_task_worker};
use crate::common::acceptance::{HUMAN, SLUG, WAIT};
use crate::message_answer_owed_work::{stdin_of, step};
use crate::worker_resume::{TASK_WORKER, proposed_by_a_task_worker, request_changes};
use crate::workers_failpoints::{arrival, hold};
use crate::workers_support::FakeClaude;

/// After a review's command checks and before its write transaction.
const REVIEW: &str = "review_before_write";
/// After failed integration checks ended and before the write that records them.
const CHECKS: &str = "integration_checks_failed_before_write";
/// Between the commit of a start and the launch of its process, whose stdin then takes notices.
const COMMITTED: &str = "worker_resume_committed";

/// Waits until a stored event of `kind` names `P-1`.
async fn until_event(harness: &crate::common::acceptance::Harness, kind: &str) {
    eventually(WAIT, async || {
        harness
            .events()
            .await
            .into_iter()
            .find(|event| event.kind == kind && event.proposal.as_deref() == Some("P-1"))
            .ok_or(())
    })
    .await;
}

/// Every stdin line of the author once it holds `wanted`.
async fn until_told(fake: &FakeClaude, wanted: &[&str]) -> String {
    eventually(WAIT, async || {
        let told = stdin_of(fake, TASK_WORKER);
        if wanted.iter().all(|part| told.contains(part)) {
            Ok(told)
        } else {
            Err(told)
        }
    })
    .await
}

/// A request for changes waits for the writer while the stopped author starts for a message, then commits after the start and before the started process's stdin takes notices. Its time comes from inside its transaction, after the start's `started_at`, so the work is owed and fold tells it to the running author.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn requested_changes_that_commit_after_a_start_are_owed_and_told() {
    let scenario = fail::FailScenario::setup();
    let fake = FakeClaude::new("result");
    let (harness, _work) = stopped_task_worker(&fake).await;
    let (review, review_goes_on) = hold(REVIEW);
    let (committed, launch_goes_on) = hold(COMMITTED);

    let drive = async {
        arrival(review).await;
        step(&harness);
        feedback(&harness, "Why a page?").await;
        arrival(committed).await;
        review_goes_on.send(()).unwrap();
        fail::remove(REVIEW);
        until_event(&harness, "review.submitted").await;
        launch_goes_on.send(()).unwrap();
        fail::remove(COMMITTED);
    };
    tokio::join!(request_changes(&harness, "P-1", "Use a dialog."), drive);

    let told = until_told(&fake, &["P-1 v1 for T-1: changes requested"]).await;
    assert!(told.contains("Use a dialog."), "{told}");
    assert_eq!(fake.runs_of(TASK_WORKER).len(), 2, "one start");
    scenario.teardown();
}

/// Failed integration checks wait for the writer while the stopped author starts for a message, then commit after the start and before the started process's stdin takes notices. The time of the ended run comes from inside its transaction, after the start's `started_at`, so the failure is owed and fold tells it to the running author.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn failed_integration_checks_that_commit_after_a_start_are_owed_and_told() {
    let scenario = fail::FailScenario::setup();
    let fake = FakeClaude::new("result");
    let checks = "[[check]]\nname = \"e2e\"\nrun = \"exit 3\"\nstage = \"integration\"\n";
    let (mut harness, _work) = proposed_by_a_task_worker(
        &fake,
        &[("page.html", "<p>page</p>\n"), ("fold-checks.toml", checks)],
    )
    .await;
    harness.disconnect(TASK_WORKER).await;
    let (failed, record_goes_on) = hold(CHECKS);
    let (committed, launch_goes_on) = hold(COMMITTED);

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
                HUMAN,
            )
            .await;
        assert!(status.is_success(), "{path}: {answer}");
    }
    arrival(failed).await;
    step(&harness);
    feedback(&harness, "Why a page and not a dialog?").await;
    arrival(committed).await;
    record_goes_on.send(()).unwrap();
    fail::remove(CHECKS);
    until_event(&harness, "checks.finished").await;
    launch_goes_on.send(()).unwrap();
    fail::remove(COMMITTED);

    let told = until_told(&fake, &["P-1 v1 for T-1: its integration checks failed"]).await;
    assert!(told.contains("e2e"), "{told}");
    assert_eq!(fake.runs_of(TASK_WORKER).len(), 2, "one start");
    scenario.teardown();
}
