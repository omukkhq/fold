#![cfg(test)]

use fold_core::WorkerState;
use serde_json::json;

use crate::own_work_starts::{running_author, until_told};
use crate::worker_resume::{TASK_WORKER, request_changes, worker};
use crate::workers_failpoints::{arrival, hold};
use crate::workers_support::FakeClaude;

const OWED_READ: &str = "worker_restart_owed_read";

/// A restart in a new session reads what the task worker owes on its proposals before its transaction. Changes requested after that read, whose notice went to the process the restart ended, are read again inside the transaction and reach the first turn of the new session.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn changes_requested_while_a_restart_reads_the_owed_work_reach_the_new_session() {
    let scenario = fail::FailScenario::setup();
    let fake = FakeClaude::new("result");
    let (harness, _work) = running_author(&fake).await;
    let before = worker(&harness, TASK_WORKER).await;
    let (arrived, goes_on) = hold(OWED_READ);
    let restart = harness.call("web-lead", "restart_worker", json!({"name": TASK_WORKER}));
    let window = async {
        arrival(arrived).await;
        request_changes(&harness, "P-1", "Split the page.").await;
        goes_on.send(()).unwrap();
    };
    let (restarted, ()) = tokio::join!(restart, window);
    fail::remove(OWED_READ);
    assert_eq!(restarted["worker"]["name"], TASK_WORKER, "{restarted}");

    let (runs, turn) = until_told(&fake, 2, "Split the page.").await;
    assert!(!runs[1].has("--resume"), "the restart starts a new session");
    assert!(turn.contains("P-1 v1 for T-1: changes requested"), "{turn}");
    let fresh = worker(&harness, TASK_WORKER).await;
    assert_ne!(fresh.session_id, before.session_id);
    assert!(matches!(
        fresh.state,
        WorkerState::Starting | WorkerState::Working | WorkerState::Idle
    ));
    scenario.teardown();
}
