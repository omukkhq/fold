#![cfg(test)]

use std::path::Path;

use fold_core::ProposalId;
use fold_store::agents;
use fold_store::testing::eventually;
use serde_json::{Value, json};

use crate::acceptance_50_a_serial_lane_integrates_in_turn::{
    LEAD, SECOND_REVIEWER, approve, integrated_in_order, proposed_with, status,
};
use crate::acceptance_73_a_lane_refresh_goes_to_its_reviewer::refresh_events;
use crate::auto_integrate::Running;
use crate::common::acceptance::{Harness, WAIT};
use crate::worker_resume::{MAIN, REVIEWER, TASK_WORKER, until_runs};
use crate::workers_support::FakeClaude;

/// main's checks: the lane `client` of the generated client, whose `refresh` regenerates it on the new main.
const CHECKS: &str = r#"
[[serial]]
name    = "client"
paths   = ["gen/*.ts"]
refresh = "regenerate the client from the spec"
"#;

/// The main agent changes main directly: it writes `files` and removes `removed` in its main workspace, records them and submits the changeset.
async fn direct_change(h: &Harness, files: &[(&str, &str)], removed: &[&str], message: &str) {
    let opened = h.call(MAIN, "open_main_workspace", json!({})).await;
    let dir = Path::new(h.root()).join(opened["path"].as_str().unwrap());
    for (path, text) in files {
        std::fs::write(dir.join(path), text).unwrap();
    }
    for path in removed {
        std::fs::remove_file(dir.join(path)).unwrap();
    }
    let recorded = h
        .call(
            MAIN,
            "record_changes",
            json!({"ws": opened["workspace"], "message": message}),
        )
        .await;
    let submitted = h
        .call(
            MAIN,
            "submit_main_change",
            json!({"changeset": recorded["changeset"], "message": message}),
        )
        .await;
    assert_eq!(submitted["result"], "succeeded", "{submitted}");
}

/// Two approved members of the lane `client` that write `first` and `second`. `P-1` integrates first; then the lane moved since `P-2`'s base, so `P-2` is held for the lane's refresh and its reviewer is resumed for it. Returns the harness with the automatic integration running.
async fn held_for_the_refresh(
    fake: &FakeClaude,
    first: (&str, &str),
    second: (&str, &str),
) -> (Harness, Running) {
    let mut harness = proposed_with(
        fake,
        CHECKS,
        &["Add the users client", "Add the posts client"],
        &[
            vec![(first.0, first.1.to_owned())],
            vec![(second.0, second.1.to_owned())],
        ],
    )
    .await;
    approve(&mut harness, "P-1", REVIEWER).await;
    approve(&mut harness, "P-2", SECOND_REVIEWER).await;
    let integrate = Running::start(&harness.state);
    until_runs(fake, SECOND_REVIEWER, 2).await;
    assert_eq!(integrated_in_order(&harness, 1).await, ["P-1"]);
    let view = harness
        .call(LEAD, "get_proposal", json!({"id": "P-2"}))
        .await;
    assert!(view["conflicted_reason"]["kind"].is_string(), "{view}");
    (harness, integrate)
}

/// The data of each `proposal.lane_refresh_ended` event.
async fn ended_events(harness: &Harness) -> Vec<Value> {
    harness
        .events()
        .await
        .into_iter()
        .filter(|event| event.kind == "proposal.lane_refresh_ended")
        .map(|event| event.data)
        .collect()
}

/// Whether fold owes the author's task worker a resume for `P-2`.
async fn author_owed_for_p2(harness: &Harness) -> bool {
    let p2 = ProposalId::from_number(2).unwrap();
    agents::owed_starts(harness.handle.store.read())
        .await
        .unwrap()
        .iter()
        .any(|owed| owed.resume.agent.as_str() == TASK_WORKER && owed.resume.proposal == Some(p2))
}

/// Integrates `P-2` after `main_change` drops its lane's refresh from main, and checks the one event that says why.
async fn integrates_once_main_drops_the_refresh(
    harness: &Harness,
    integrate: Running,
    reason: &str,
) {
    assert_eq!(
        integrated_in_order(harness, 3).await,
        ["P-1", "", "P-2"],
        "the direct change, then P-2 without a new version"
    );
    integrate.stop().await;
    let ended = ended_events(harness).await;
    assert_eq!(
        ended,
        [
            json!({"proposal": "P-2", "version": 1, "lane": "client", "reason": reason, "main_revision": "r3"})
        ]
    );
    let view = harness
        .call(LEAD, "get_proposal", json!({"id": "P-2"}))
        .await;
    assert_eq!(view["versions"].as_array().unwrap().len(), 1, "{view}");
    assert!(view["conflicted_reason"].is_null(), "{view}");
    assert!(view["waits_for"].is_null(), "{view}");
    assert_eq!(status(harness, "T-2").await, "done");
    assert_eq!(
        refresh_events(harness).await.len(),
        1,
        "the stored refresh stays"
    );
}

/// Acceptance 89: `P-2` is held for the refresh of the lane `client`, and then the main agent removes the lane from main's `fold-checks.toml`. main no longer asks for the refresh, so fold ends the hold with `proposal.lane_refresh_ended` and the reason `lane_gone`, and the automatic integration takes `P-2 v1` without a new version.
#[tokio::test]
async fn acceptance_89_a_hold_ends_when_main_removes_the_lane() {
    let fake = FakeClaude::new("result");
    let (harness, integrate) = held_for_the_refresh(
        &fake,
        ("gen/users.ts", "export const users = 1;\n"),
        ("gen/posts.ts", "export const posts = 1;\n"),
    )
    .await;
    direct_change(
        &harness,
        &[("fold-checks.toml", "# no lanes\n")],
        &[],
        "Remove the client lane",
    )
    .await;
    integrates_once_main_drops_the_refresh(&harness, integrate, "lane_gone").await;
}

/// Acceptance 89: the main agent keeps the lane `client` but removes its `refresh`, so the hold ends with the reason `no_refresh`, and `P-2`, now the front of the lane, integrates.
#[tokio::test]
async fn acceptance_89_a_hold_ends_when_the_lane_loses_its_refresh() {
    let fake = FakeClaude::new("result");
    let (harness, integrate) = held_for_the_refresh(
        &fake,
        ("gen/users.ts", "export const users = 1;\n"),
        ("gen/posts.ts", "export const posts = 1;\n"),
    )
    .await;
    direct_change(
        &harness,
        &[(
            "fold-checks.toml",
            "[[serial]]\nname  = \"client\"\npaths = [\"gen/*.ts\"]\n",
        )],
        &[],
        "Keep the client lane without a refresh",
    )
    .await;
    integrates_once_main_drops_the_refresh(&harness, integrate, "no_refresh").await;
}

/// Acceptance 89: with the automatic integration off, the main agent removes the file `P-1` added, so main no longer differs from `P-2`'s base in a path of the lane. The hold ends with the reason `not_moved` all the same: `P-2` stops showing `lane_refresh`, fold owes its author no resume for it, and the review lead's integrate takes `v1`.
#[tokio::test]
async fn acceptance_89_a_hold_ends_when_main_did_not_move_in_the_lane() {
    let fake = FakeClaude::new("result");
    let (harness, integrate) = held_for_the_refresh(
        &fake,
        ("gen/users.ts", "export const users = 1;\n"),
        ("gen/posts.ts", "export const posts = 1;\n"),
    )
    .await;
    std::fs::write(
        harness.project.paths().config(),
        "[integration]\nautomatic = false\n",
    )
    .unwrap();
    direct_change(&harness, &[], &["gen/users.ts"], "Remove the users client").await;
    eventually(WAIT, async || match ended_events(&harness).await.len() {
        1 => Ok(()),
        other => Err(other),
    })
    .await;
    assert_eq!(
        ended_events(&harness).await[0]["reason"],
        "not_moved",
        "main r3 holds the lane as P-2's base r1 does"
    );
    let view = harness
        .call(LEAD, "get_proposal", json!({"id": "P-2"}))
        .await;
    assert!(view["conflicted_reason"].is_null(), "{view}");
    assert_eq!(
        view["waits_for"],
        json!({"reason": "automatic_off"}),
        "{view}"
    );
    assert!(!author_owed_for_p2(&harness).await);
    let integrated = harness
        .call(
            LEAD,
            "integrate_proposal",
            json!({"id": "P-2", "expected_version": 1}),
        )
        .await;
    assert_eq!(integrated["result"], "succeeded", "{integrated}");
    integrate.stop().await;
    assert_eq!(status(&harness, "T-2").await, "done");
}

/// Acceptance 89: a content conflict keeps its flag. `P-2` writes the file `P-1` wrote, with other content, so its merge onto main conflicts in that file as well as needing the lane's refresh. When the main agent removes the lane, the hold stays: `P-2` still waits for its conflict, and no `proposal.lane_refresh_ended` is stored.
#[tokio::test]
async fn acceptance_89_a_content_conflict_keeps_its_flag_when_the_lane_goes() {
    let fake = FakeClaude::new("result");
    let (harness, integrate) = held_for_the_refresh(
        &fake,
        ("gen/users.ts", "export const users = 1;\n"),
        ("gen/users.ts", "export const users = 2;\n"),
    )
    .await;
    let before = integrate.checks();
    direct_change(
        &harness,
        &[("fold-checks.toml", "# no lanes\n")],
        &[],
        "Remove the client lane",
    )
    .await;
    integrate.runs(before + 1).await;
    let reviews = harness.handle.reviews(&harness.state.registry);
    assert!(reviews.end_lane_refreshes().await.unwrap().is_empty());
    integrate.stop().await;
    assert!(ended_events(&harness).await.is_empty());
    let view = harness
        .call(LEAD, "get_proposal", json!({"id": "P-2"}))
        .await;
    assert_eq!(
        view["conflicted_reason"]["kind"], "merge_conflict",
        "{view}"
    );
    assert_eq!(view["waits_for"], json!({"reason": "conflict"}), "{view}");
    assert_eq!(status(&harness, "T-2").await, "review");
}
