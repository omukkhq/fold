#![cfg(test)]

use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::mpsc::Receiver;

use fold_core::WorkerState;
use fold_store::testing::eventually;
use serde_json::{Value, json};

use crate::acceptance_48_reviewer_fixes_a_conflict::{
    LEAD, SECOND_REVIEWER, told, two_conflicting_proposals,
};
use crate::acceptance_67_the_approving_reviewer_keeps_its_conflict::{approve, conflict_resumes};
use crate::common::acceptance::{Harness, WAIT};
use crate::worker_resume::{MAIN, REVIEWER, until_state, worker};
use crate::workers_failpoints::hold;
use crate::workers_support::FakeClaude;

/// A pass of the conflict give has its owed conflict and has not yet taken its place or its key.
const READ: &str = "conflict_give_owed_read";
/// A pass of the conflict give is about to take its place in a resume group.
const TICKET: &str = "conflict_give_ticket";
/// A pass of the conflict give holds the key of its version and has not yet read the owed state again.
const KEYED: &str = "conflict_give_keyed";
/// A pass of the conflict give is over, whatever it did.
const ENDED: &str = "conflict_give_ended";

/// Counts the passes that end.
fn count_ended() -> Arc<AtomicUsize> {
    let ended = Arc::new(AtomicUsize::new(0));
    let seen = ended.clone();
    fail::cfg_callback(ENDED, move || {
        seen.fetch_add(1, Ordering::SeqCst);
    })
    .unwrap();
    ended
}

/// Waits until `count` passes have ended, which is the only point where a "told once" count is final.
async fn until_ended(ended: &AtomicUsize, count: usize) {
    eventually(WAIT, async || {
        let seen = ended.load(Ordering::SeqCst);
        if seen == count { Ok(()) } else { Err(seen) }
    })
    .await;
}

/// Waits for the next pass to hold at [`READ`]; the receiver comes back for the next one.
async fn next_arrival(arrivals: Receiver<()>) -> Receiver<()> {
    tokio::task::spawn_blocking(move || {
        arrivals
            .recv_timeout(WAIT)
            .expect("a pass of the conflict give was held");
        arrivals
    })
    .await
    .unwrap()
}

/// The `worker.resumed` events of reason `conflict`.
async fn conflict_events(harness: &Harness) -> Vec<Value> {
    harness
        .events()
        .await
        .into_iter()
        .filter(|event| event.kind == "worker.resumed" && event.data["reason"] == "conflict")
        .map(|event| event.data)
        .collect()
}

/// The notices to the review lead about a conflict.
async fn lead_notices(harness: &Harness) -> usize {
    told(harness, LEAD)
        .await
        .into_iter()
        .filter(|message| message.to_string().contains("conflicts with main"))
        .count()
}

/// `P-2` conflicts with `P-1`; both reviewers approved their version and stopped, and the session of `reviewer-2` is gone. Two passes of the conflict give, the one the conflict event starts and the one a raised worker limit starts, hold at [`READ`] with the same owed conflict. Gives the harness, the sender that releases one pass, and the counter of ended passes.
async fn two_stale_passes(
    fake: &FakeClaude,
) -> (Harness, std::sync::mpsc::Sender<()>, Arc<AtomicUsize>) {
    let (mut harness, _second) = two_conflicting_proposals(fake).await;
    approve(&mut harness, "P-1", REVIEWER).await;
    until_state(&harness, REVIEWER, WorkerState::Stopped).await;
    approve(&mut harness, "P-2", SECOND_REVIEWER).await;
    until_state(&harness, SECOND_REVIEWER, WorkerState::Stopped).await;
    let (arrivals, release) = hold(READ);
    let ended = count_ended();
    harness
        .call(LEAD, "integrate_proposal", json!({"id": "P-1"}))
        .await;
    let refused = harness
        .refused(LEAD, "integrate_proposal", json!({"id": "P-2"}))
        .await;
    assert_eq!(refused["code"], "integration_conflicted", "{refused}");
    let arrivals = next_arrival(arrivals).await;
    harness
        .call(MAIN, "set_worker_limits", json!({"reviewer": 9}))
        .await;
    next_arrival(arrivals).await;
    (harness, release, ended)
}

/// Two passes read the same owed conflict of a reviewer whose session is gone. The first gives the review lead its notice; the second, which comes after it with the same stale read, sends nothing.
#[tokio::test(flavor = "multi_thread", worker_threads = 6)]
async fn a_second_pass_with_a_stale_read_sends_the_review_lead_no_second_notice() {
    let scenario = fail::FailScenario::setup();
    let fake = FakeClaude::new("result").lost_sessions();
    let (harness, release, ended) = two_stale_passes(&fake).await;

    release.send(()).unwrap();
    until_ended(&ended, 1).await;
    assert_eq!(lead_notices(&harness).await, 1);
    assert_eq!(conflict_events(&harness).await.len(), 1);

    release.send(()).unwrap();
    until_ended(&ended, 2).await;
    fail::remove(READ);
    assert_eq!(lead_notices(&harness).await, 1, "no second notice");
    let events = conflict_events(&harness).await;
    assert_eq!(events.len(), 1, "one worker.resumed for the version");
    assert_eq!(events[0]["resumed"], false);
    scenario.teardown();
}

/// Two passes that start together with the same owed conflict give one notice and one `worker.resumed`.
#[tokio::test(flavor = "multi_thread", worker_threads = 6)]
async fn two_passes_that_start_together_send_the_review_lead_one_notice() {
    let scenario = fail::FailScenario::setup();
    let fake = FakeClaude::new("result").lost_sessions();
    let (harness, release, ended) = two_stale_passes(&fake).await;

    release.send(()).unwrap();
    release.send(()).unwrap();
    until_ended(&ended, 2).await;
    fail::remove(READ);
    assert_eq!(lead_notices(&harness).await, 1);
    assert_eq!(conflict_events(&harness).await.len(), 1);
    scenario.teardown();
}

/// `P-2 v1` conflicts again on a newer main while the pass of its first conflict holds the key: the pass of the new handoff ends at once, so the holder gives the new handoff, and the review lead gets one notice for it.
#[tokio::test(flavor = "multi_thread", worker_threads = 6)]
async fn a_later_handoff_of_the_version_that_comes_while_a_pass_holds_the_key_is_given() {
    let scenario = fail::FailScenario::setup();
    let fake = FakeClaude::new("result").lost_sessions();
    let (mut harness, _second) = two_conflicting_proposals(&fake).await;
    approve(&mut harness, "P-1", REVIEWER).await;
    until_state(&harness, REVIEWER, WorkerState::Stopped).await;
    approve(&mut harness, "P-2", SECOND_REVIEWER).await;
    until_state(&harness, SECOND_REVIEWER, WorkerState::Stopped).await;
    let (arrivals, release) = hold(KEYED);
    let ended = count_ended();
    harness
        .call(LEAD, "integrate_proposal", json!({"id": "P-1"}))
        .await;
    let refused = harness
        .refused(LEAD, "integrate_proposal", json!({"id": "P-2"}))
        .await;
    assert_eq!(refused["code"], "integration_conflicted", "{refused}");
    next_arrival(arrivals).await;

    let recorded = harness
        .record_on_main(MAIN, &[("NOTES.md", "notes\n")], "Add the notes")
        .await;
    let submitted = harness
        .call(
            MAIN,
            "submit_main_change",
            json!({"changeset": recorded["changeset"], "message": "Add the notes"}),
        )
        .await;
    assert_eq!(submitted["result"], "succeeded", "{submitted}");
    let refused = harness
        .refused(LEAD, "integrate_proposal", json!({"id": "P-2"}))
        .await;
    assert_eq!(refused["code"], "integration_conflicted", "{refused}");
    eventually(WAIT, async || {
        let handoffs = harness
            .events()
            .await
            .into_iter()
            .filter(|event| {
                event.kind == "integration.conflicted" && event.data["fixer"] == SECOND_REVIEWER
            })
            .count();
        if handoffs == 2 { Ok(()) } else { Err(handoffs) }
    })
    .await;
    until_ended(&ended, 1).await;
    assert_eq!(lead_notices(&harness).await, 0);

    // The lost resume ends its process, whose own retry pass may also end, so the count of ended passes is no sign that the holder is done: the notice is.
    release.send(()).unwrap();
    eventually(WAIT, async || {
        let notices = lead_notices(&harness).await;
        if notices == 1 { Ok(()) } else { Err(notices) }
    })
    .await;
    fail::remove(KEYED);
    let events = conflict_events(&harness).await;
    assert_eq!(events.len(), 1, "{events:?}");
    assert_eq!(events[0]["resumed"], false);
    scenario.teardown();
}

/// `P-2` conflicts with `P-1` and `reviewer-2` takes the conflict in its own session; fold then stops it, so no process runs.
async fn conflict_taken_by_a_stopped_reviewer(fake: &FakeClaude) -> Harness {
    let (mut harness, _second) = two_conflicting_proposals(fake).await;
    approve(&mut harness, "P-1", REVIEWER).await;
    until_state(&harness, REVIEWER, WorkerState::Stopped).await;
    approve(&mut harness, "P-2", SECOND_REVIEWER).await;
    until_state(&harness, SECOND_REVIEWER, WorkerState::Stopped).await;
    harness
        .call(LEAD, "integrate_proposal", json!({"id": "P-1"}))
        .await;
    let refused = harness
        .refused(LEAD, "integrate_proposal", json!({"id": "P-2"}))
        .await;
    assert_eq!(refused["code"], "integration_conflicted", "{refused}");
    let resumed = conflict_resumes(&harness, 1).await;
    assert_eq!(resumed[0]["resumed"], true);
    harness
        .call(MAIN, "stop_worker", json!({"name": SECOND_REVIEWER}))
        .await;
    until_state(&harness, SECOND_REVIEWER, WorkerState::Stopped).await;
    harness
}

/// A conflict that its reviewer took waits for nothing at a daemon start, so it takes no place in a resume group.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_daemon_start_takes_no_resume_place_for_a_conflict_its_reviewer_took() {
    let scenario = fail::FailScenario::setup();
    let fake = FakeClaude::new("result");
    let mut harness = conflict_taken_by_a_stopped_reviewer(&fake).await;
    harness.stop().await;
    let tickets = Arc::new(AtomicUsize::new(0));
    let seen = tickets.clone();
    fail::cfg_callback(TICKET, move || {
        seen.fetch_add(1, Ordering::SeqCst);
    })
    .unwrap();
    // The start returns once each sweep has taken its first place or ended.
    harness.start_again().await;
    assert_eq!(
        tickets.load(Ordering::SeqCst),
        0,
        "no resume place for the taken conflict"
    );
    scenario.teardown();
}

/// A conflict that its reviewer took still reaches the review lead when that reviewer's session is found gone; the check before the resume place leaves that case to the pass.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_taken_conflict_whose_session_is_gone_still_reaches_the_review_lead() {
    let scenario = fail::FailScenario::setup();
    let fake = FakeClaude::new("result");
    let harness = conflict_taken_by_a_stopped_reviewer(&fake).await;
    let id = worker(&harness, SECOND_REVIEWER).await.id;
    harness
        .handle
        .store
        .write(async |tx| {
            sqlx::query(
                "UPDATE worker_processes SET state = 'failed', failed_reason = 'session_lost' WHERE id = ?1",
            )
            .bind(id)
            .execute(tx.conn())
            .await?;
            Ok::<_, fold_store::StoreError>(())
        })
        .await
        .unwrap();
    assert_eq!(lead_notices(&harness).await, 0);
    harness
        .call(MAIN, "stop_worker", json!({"name": LEAD}))
        .await;
    eventually(WAIT, async || {
        let notices = lead_notices(&harness).await;
        if notices == 1 { Ok(()) } else { Err(notices) }
    })
    .await;
    scenario.teardown();
}
