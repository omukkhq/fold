#![cfg(test)]

use fold_core::events::{EventActor, types};
use fold_core::{NewEvent, ProposalId, WorkerState};
use fold_store::{StoreError, events};
use serde_json::json;

use crate::acceptance_48_reviewer_fixes_a_conflict::{
    LEAD, SECOND_REVIEWER, two_conflicting_proposals,
};
use crate::acceptance_67_the_approving_reviewer_keeps_its_conflict::{approve, conflict_resumes};
use crate::common::acceptance::Harness;
use crate::worker_resume::{MAIN, REVIEWER, until_runs, until_state};
use crate::workers_support::FakeClaude;

/// Stores one page of `checks.finished` events of `proposal` that hand nothing to a reviewer.
async fn page_of_check_ends(harness: &Harness, proposal: &str) {
    let proposal: ProposalId = proposal.parse().unwrap();
    let now = harness.handle.clock.now();
    let end = NewEvent::new(types::CHECKS_FINISHED, EventActor::fold())
        .unwrap()
        .proposal(proposal)
        .data(json!({"version": 1}))
        .unwrap();
    harness
        .handle
        .store
        .write(async |tx| {
            for _ in 0..events::MAX_PAGE {
                events::append(tx, &end, now).await?;
            }
            Ok::<_, StoreError>(())
        })
        .await
        .unwrap();
}

#[tokio::test]
async fn a_held_conflict_is_found_among_more_events_than_one_page() {
    let fake = FakeClaude::new("result");
    let (mut harness, _second) = two_conflicting_proposals(&fake).await;
    approve(&mut harness, "P-1", REVIEWER).await;
    until_state(&harness, REVIEWER, WorkerState::Stopped).await;
    approve(&mut harness, "P-2", SECOND_REVIEWER).await;
    until_state(&harness, SECOND_REVIEWER, WorkerState::Stopped).await;
    page_of_check_ends(&harness, "P-2").await;
    harness
        .call(MAIN, "set_worker_limits", json!({"reviewer": 0}))
        .await;
    harness
        .call(LEAD, "integrate_proposal", json!({"id": "P-1"}))
        .await;
    let refused = harness
        .refused(LEAD, "integrate_proposal", json!({"id": "P-2"}))
        .await;
    assert_eq!(refused["code"], "integration_conflicted", "{refused}");
    page_of_check_ends(&harness, "P-2").await;
    assert_eq!(fake.runs_of(SECOND_REVIEWER).len(), 1);

    harness
        .call(MAIN, "set_worker_limits", json!({"reviewer": 1}))
        .await;
    until_runs(&fake, SECOND_REVIEWER, 2).await;
    conflict_resumes(&harness, 1).await;
}
