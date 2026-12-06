#![cfg(test)]

use std::time::Duration;

use fold_core::{AgentName, WorkerState};
use fold_store::agents::{self, TurnTotals};
use fold_store::testing::eventually;
use fold_store::{StoreError, WriteTx};
use serde_json::json;

use crate::acceptance_23_message_resume::{HUMAN, feedback, fill_the_area, stopped_task_worker};
use crate::common::acceptance::{Harness, WAIT};
use crate::message_answer_owed_work::step;
use crate::worker_resume::{TASK_WORKER, request_changes, until_runs, until_state};
use crate::workers_failpoints::{arrival, hold};
use crate::workers_support::FakeClaude;

const ANSWERED: &str = "worker_answered_before_stop";
const SETTLED: &str = "worker_finishing_settled";

/// Longer than the time a finished worker's stop waits for its turn before it decides while the turn runs.
const PAST_SETTLE: Duration = Duration::from_secs(31);

/// Writes `change` on the task worker's row in one transaction.
async fn on_row(
    harness: &Harness,
    change: impl AsyncFnOnce(&mut WriteTx, i64) -> Result<(), StoreError>,
) {
    let row = harness
        .handle
        .agents()
        .get_worker(&AgentName::parse(TASK_WORKER).unwrap())
        .await
        .unwrap();
    harness
        .handle
        .store
        .write(async |tx| change(tx, row.id).await)
        .await
        .unwrap();
}

/// A new turn of the held author starts between the check that it has answered and its stop, and the stop decides while that turn runs. Once the turn has ended, the stop follows the rule of the answer and stops the author, although its requested changes wait.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_held_author_whose_stop_meets_a_new_turn_still_stops_once_it_has_answered() {
    let scenario = fail::FailScenario::setup();
    let fake = FakeClaude::new("result");
    let (mut harness, _work) = stopped_task_worker(&fake).await;
    fill_the_area(&harness).await;
    let question = feedback(&harness, "Why a page?").await;
    until_runs(&fake, TASK_WORKER, 2).await;
    until_state(&harness, TASK_WORKER, WorkerState::Idle).await;
    step(&harness);
    request_changes(&harness, "P-1", "Use a dialog.").await;

    let (answered, stop_goes_on) = hold(ANSWERED);
    let (settled, decision_goes_on) = hold(SETTLED);
    harness.connect(TASK_WORKER).await;
    harness.inbox(TASK_WORKER).await;
    harness
        .send_with(
            TASK_WORKER,
            json!({"to": [format!("human:{HUMAN}")], "reply_to": question, "body": "It links better."}),
        )
        .await;
    arrival(answered).await;
    on_row(&harness, async |tx, id| {
        agents::mark_worker_working(tx, id).await.map(|_| ())
    })
    .await;
    stop_goes_on.send(()).unwrap();
    fail::remove(ANSWERED);
    eventually(WAIT, async || {
        harness.project.clock().advance(PAST_SETTLE).unwrap();
        settled.try_recv().map_err(|_| ())
    })
    .await;
    let now = harness.project.now();
    on_row(&harness, async |tx, id| {
        let totals = TurnTotals {
            reported_micro_usd: 0,
            input_tokens: 0,
            output_tokens: 0,
            cache_read_tokens: 0,
            cache_write_tokens: 0,
            failed: false,
            waited: false,
        };
        agents::record_turn(tx, id, totals, now).await
    })
    .await;
    decision_goes_on.send(()).unwrap();
    fail::remove(SETTLED);

    until_state(&harness, TASK_WORKER, WorkerState::Stopped).await;
    assert_eq!(fake.runs_of(TASK_WORKER).len(), 2);
    scenario.teardown();
}
