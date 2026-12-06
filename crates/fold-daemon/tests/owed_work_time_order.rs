#![cfg(test)]

use fold_core::WorkerState;
use fold_store::agents;
use serde_json::json;

use crate::worker_resume::{
    TASK_WORKER, proposed_by_a_task_worker, until_runs, until_state, worker,
};
use crate::workers_support::FakeClaude;

/// With a clock that does not move, a request for changes still lands after the author's last start, so it is owed and resumes the author; the resume's start lands at or after the review, so the review is served and owed no more.
#[tokio::test]
async fn requested_changes_at_a_frozen_clock_resume_the_author_once() {
    let fake = FakeClaude::new("result");
    let (harness, _work) =
        proposed_by_a_task_worker(&fake, &[("page.html", "<p>page</p>\n")]).await;
    let stopped = worker(&harness, TASK_WORKER).await;
    assert!(
        harness.project.now() <= stopped.started_at,
        "the clock has not passed the author's start"
    );
    harness
        .call(
            "review",
            "submit_review",
            json!({"id": "P-1", "version": 1, "verdict": "request_changes", "body": "Split the page."}),
        )
        .await;

    let runs = until_runs(&fake, TASK_WORKER, 2).await;
    assert!(
        runs[1].stdin[1].contains("P-1 v1 for T-1: changes requested"),
        "{}",
        runs[1].stdin[1]
    );
    let resumed = until_state(&harness, TASK_WORKER, WorkerState::Idle).await;
    assert!(resumed.started_at > stopped.started_at);
    let store = harness.project.store();
    let owed = agents::pending_resumes(
        store.read(),
        &[
            WorkerState::Idle,
            WorkerState::Working,
            WorkerState::Stopped,
            WorkerState::Failed,
        ],
    )
    .await
    .unwrap();
    assert!(owed.is_empty(), "{owed:?}");
}
