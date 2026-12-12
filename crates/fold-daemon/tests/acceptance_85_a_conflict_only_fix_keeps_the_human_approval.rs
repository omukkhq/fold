#![cfg(test)]

use std::path::{Path, PathBuf};

use axum::http::{Method, StatusCode};
use fold_core::WorkerState;
use fold_store::testing::eventually;
use serde_json::{Value, json};

use crate::acceptance_48_reviewer_fixes_a_conflict::{
    LEAD, SECOND_REVIEWER, approved_by_a_reviewer, two_conflicting_proposals,
};
use crate::auto_integrate::Running;
use crate::common::acceptance::{HUMAN, Harness, SLUG, WAIT};
use crate::worker_resume::{MAIN, REVIEWER, TASK_WORKER, task_worker_for, until_runs, until_state};
use crate::workers_support::FakeClaude;

const THIRD_REVIEWER: &str = "reviewer-3";
const SCREEN: &str = "# demo: the login screen\n";
const ENDPOINT: &str = "# demo: the login endpoint\n";
/// The reviewer's resolution of `README.md` keeps both changes.
const RESOLVED: &str = "# demo: the login screen and the login endpoint\n";

/// The human `HUMAN` exists and is the one human whose approval the mark on `T-2` accepts.
pub(crate) async fn mark_t2_for_the_human(harness: &Harness) {
    fold_daemon::services::projects::ensure_human(
        harness.project.registry(),
        harness.project.clock(),
        &fold_core::HumanName::parse(HUMAN).unwrap(),
    )
    .await
    .unwrap();
    harness
        .call(
            MAIN,
            "require_human_review",
            json!({"task": "T-2", "reviewer": HUMAN, "reason": "touches auth"}),
        )
        .await;
}

pub(crate) async fn human_approves(harness: &Harness, proposal: &str, version: u32) {
    let (code, body) = harness
        .http(
            Method::POST,
            &format!("/api/v1/projects/{SLUG}/proposals/{proposal}/reviews"),
            Some(&json!({"version": version, "verdict": "approve", "body": "seen"})),
            HUMAN,
        )
        .await;
    assert_eq!(code, StatusCode::CREATED, "{body}");
}

/// The proposals that Needs you shows the human for a review.
async fn waiting_for_the_human(harness: &Harness) -> Vec<Value> {
    let (code, body) = harness
        .http(
            Method::GET,
            &format!("/api/v1/projects/{SLUG}/needs-you"),
            None,
            HUMAN,
        )
        .await;
    assert_eq!(code, StatusCode::OK, "{body}");
    body["items"]
        .as_array()
        .unwrap()
        .iter()
        .filter(|item| item["kind"] == "human_review")
        .cloned()
        .collect()
}

async fn http_summary(harness: &Harness, proposal: &str) -> Value {
    let (code, body) = harness
        .http(
            Method::GET,
            &format!("/api/v1/projects/{SLUG}/proposals/{proposal}"),
            None,
            HUMAN,
        )
        .await;
    assert_eq!(code, StatusCode::OK, "{body}");
    body["summary"].clone()
}

fn gate<'a>(view: &'a Value, name: &str) -> &'a Value {
    view["gates"]
        .as_array()
        .unwrap()
        .iter()
        .find(|gate| gate["gate"] == name)
        .unwrap()
}

/// `P-1` integrates, and `P-2`, which `SECOND_REVIEWER` and the human approved, conflicts with it on `README.md`. fold resumes `SECOND_REVIEWER`, which checks `P-2` out merged onto main; returns the checkout's folder.
async fn conflicted_checkout(harness: &mut Harness, fake: &FakeClaude) -> PathBuf {
    harness
        .call(LEAD, "integrate_proposal", json!({"id": "P-1"}))
        .await;
    let refused = harness
        .refused(LEAD, "integrate_proposal", json!({"id": "P-2"}))
        .await;
    assert_eq!(refused["code"], "integration_conflicted", "{refused}");
    until_runs(fake, SECOND_REVIEWER, 2).await;
    until_state(harness, SECOND_REVIEWER, WorkerState::Idle).await;
    let checkout = harness
        .call(
            SECOND_REVIEWER,
            "create_review_checkout",
            json!({"id": "P-2"}),
        )
        .await;
    Path::new(harness.root()).join(checkout["path"].as_str().unwrap())
}

/// `SECOND_REVIEWER` writes `files` into the checkout `dir`, deletes `removed`, such as main's side that a conflict left beside a file, and sends both as `v2` of `P-2`.
async fn fix(harness: &Harness, dir: &Path, files: &[(&str, &str)], removed: &[&str]) {
    for (path, text) in files {
        std::fs::write(dir.join(path), text).unwrap();
    }
    for path in removed {
        std::fs::remove_file(dir.join(path)).unwrap();
    }
    let fixes: Vec<Value> = files
        .iter()
        .map(|(path, _)| *path)
        .chain(removed.iter().copied())
        .map(|path| json!({"path": path, "reason": "resolve the conflict"}))
        .collect();
    let fixed = harness
        .call(
            SECOND_REVIEWER,
            "submit_review_fix",
            json!({
                "intent": "Make the change the task asks for.",
                "id": "P-2",
                "version": 1,
                "fixes": fixes,
                "checks": "read the merged files",
            }),
        )
        .await;
    assert_eq!(fixed["version"], "v2", "{fixed}");
}

/// Both reviewers and the human approve: `P-1` by `REVIEWER`, `P-2` by `SECOND_REVIEWER` and the human.
async fn approved_by_all(fake: &FakeClaude) -> (Harness, PathBuf) {
    let (mut harness, _second) = two_conflicting_proposals(fake).await;
    mark_t2_for_the_human(&harness).await;
    approved_by_a_reviewer(&mut harness, "P-1", REVIEWER).await;
    approved_by_a_reviewer(&mut harness, "P-2", SECOND_REVIEWER).await;
    human_approves(&harness, "P-2", 1).await;
    let dir = conflicted_checkout(&mut harness, fake).await;
    (harness, dir)
}

/// Acceptance 85: on a task with the human review mark, the human approves `P-2 v1`, which then conflicts at integration. The reviewer that approved it sends a fix that only resolves the conflict, `v2` on the newer main. The human approval of `v1` stands on `v2` for the human review gate: the proposal shows `human_approval_kept` "conflict only", Needs you does not ask the human again, and no review row is copied onto `v2`. The automatic integration still waits for an agent's approval of the fix, and integrates `v2` once the reviewer approves it, with no new human approval.
#[tokio::test]
async fn acceptance_85_a_conflict_only_fix_integrates_on_the_kept_human_approval() {
    let fake = FakeClaude::new("result");
    let (harness, dir) = approved_by_all(&fake).await;
    fix(&harness, &dir, &[("README.md", RESOLVED)], &[]).await;

    let view = harness
        .call(LEAD, "get_proposal", json!({"id": "P-2"}))
        .await;
    assert_eq!(view["human_approval"], "approved", "{view}");
    assert_eq!(view["human_approval_kept"], "conflict only", "{view}");
    assert_eq!(gate(&view, "human_review")["status"], "met", "{view}");
    assert_eq!(gate(&view, "approval")["status"], "unmet", "{view}");
    assert!(
        view["reviews"]
            .as_array()
            .unwrap()
            .iter()
            .all(|review| review["version"] == "v1"),
        "no review row is copied onto v2: {view}"
    );
    let summary = http_summary(&harness, "P-2").await;
    assert_eq!(summary["human_approval"], "approved", "{summary}");
    assert_eq!(summary["human_approval_kept"], true, "{summary}");

    let automatic = Running::start(&harness.state);
    automatic.runs(1).await;
    let waiting = harness
        .call(LEAD, "get_proposal", json!({"id": "P-2"}))
        .await;
    assert_eq!(waiting["state"], "open", "no agent approved v2: {waiting}");

    harness
        .call(
            SECOND_REVIEWER,
            "submit_review",
            json!({"id": "P-2", "version": 2, "verdict": "approve", "body": "The fix keeps both names."}),
        )
        .await;
    assert!(
        waiting_for_the_human(&harness).await.is_empty(),
        "Needs you does not ask the human again"
    );
    eventually(WAIT, async || {
        let read = harness
            .call(LEAD, "get_proposal", json!({"id": "P-2"}))
            .await;
        if read["state"] == "integrated" {
            Ok(())
        } else {
            Err(read)
        }
    })
    .await;
    automatic.stop().await;
    let readme = harness.project.paths().root().join("README.md");
    eventually(WAIT, async || {
        let text = std::fs::read_to_string(&readme).unwrap_or_default();
        if text == RESOLVED { Ok(()) } else { Err(text) }
    })
    .await;
}

/// Acceptance 85: a fix that also changes a file outside the conflict is new work the human has not seen, so the human approval of `v1` does not stand on it: the agent's approval alone cannot integrate it, and Needs you asks the human.
#[tokio::test]
async fn acceptance_85_a_fix_with_another_change_needs_a_new_human_approval() {
    let fake = FakeClaude::new("result");
    let (harness, dir) = approved_by_all(&fake).await;
    fix(
        &harness,
        &dir,
        &[("README.md", RESOLVED), ("NOTES.md", "# notes\n")],
        &[],
    )
    .await;
    harness
        .call(
            SECOND_REVIEWER,
            "submit_review",
            json!({"id": "P-2", "version": 2, "verdict": "approve", "body": "Read."}),
        )
        .await;

    let view = harness
        .call(LEAD, "get_proposal", json!({"id": "P-2"}))
        .await;
    assert_eq!(view["human_approval"], "waiting", "{view}");
    assert!(view.get("human_approval_kept").is_none(), "{view}");
    let refused = harness
        .refused(
            LEAD,
            "integrate_proposal",
            json!({"id": "P-2", "expected_version": 2}),
        )
        .await;
    assert_eq!(refused["code"], "human_approval_missing", "{refused}");
    let waiting = waiting_for_the_human(&harness).await;
    assert_eq!(waiting.len(), 1, "{waiting:?}");
    assert!(waiting[0].to_string().contains("P-2"), "{waiting:?}");

    human_approves(&harness, "P-2", 2).await;
    let integrated = harness
        .call(
            LEAD,
            "integrate_proposal",
            json!({"id": "P-2", "expected_version": 2}),
        )
        .await;
    assert_eq!(integrated["result"], "succeeded", "{integrated}");
}

/// Acceptance 85: main moves past the main of the recorded conflict: `P-3` adds `NOTES.md`, which `P-2 v1` adds too, after `P-2` conflicted on `README.md` alone. The fix resolves `README.md` and keeps `v1`'s side of `NOTES.md`, which drops main's change without showing it in the change since `v1`. That path conflicts in the carry but was not in the recorded conflict, so the fix is not conflict-only and the human approval does not stand.
#[tokio::test]
async fn acceptance_85_a_fix_that_keeps_the_old_side_of_a_later_conflict_is_not_conflict_only() {
    let fake = FakeClaude::new("result");
    let mut harness = task_worker_for(
        &fake,
        &[
            "Name the login screen",
            "Name the login endpoint",
            "Write the screen notes",
        ],
        WorkerState::Idle,
    )
    .await;
    let first = harness.start_work(TASK_WORKER, "T-1").await;
    let second = harness.start_work(TASK_WORKER, "T-2").await;
    let third = harness.start_work(TASK_WORKER, "T-3").await;
    first.write(&[("README.md", SCREEN)]);
    second.write(&[("README.md", ENDPOINT), ("NOTES.md", "endpoint notes\n")]);
    third.write(&[("NOTES.md", "screen notes\n")]);
    for (work, title) in [
        (&first, "Name the login screen"),
        (&second, "Name the login endpoint"),
        (&third, "Write the screen notes"),
    ] {
        harness.propose(TASK_WORKER, work, title).await;
    }
    until_state(&harness, TASK_WORKER, WorkerState::Stopped).await;
    harness
        .call(MAIN, "start_worker", json!({"role": "review_lead"}))
        .await;
    until_state(&harness, LEAD, WorkerState::Idle).await;
    harness.connect(LEAD).await;
    mark_t2_for_the_human(&harness).await;
    approved_by_a_reviewer(&mut harness, "P-1", REVIEWER).await;
    approved_by_a_reviewer(&mut harness, "P-2", SECOND_REVIEWER).await;
    approved_by_a_reviewer(&mut harness, "P-3", THIRD_REVIEWER).await;
    human_approves(&harness, "P-2", 1).await;

    harness
        .call(LEAD, "integrate_proposal", json!({"id": "P-1"}))
        .await;
    let refused = harness
        .refused(LEAD, "integrate_proposal", json!({"id": "P-2"}))
        .await;
    assert_eq!(refused["code"], "integration_conflicted", "{refused}");
    let conflict = harness
        .call(LEAD, "get_proposal", json!({"id": "P-2"}))
        .await["conflict"]
        .to_string();
    assert!(!conflict.contains("NOTES.md"), "{conflict}");
    let integrated = harness
        .call(LEAD, "integrate_proposal", json!({"id": "P-3"}))
        .await;
    assert_eq!(integrated["revision"], "r3", "{integrated}");

    until_runs(&fake, SECOND_REVIEWER, 2).await;
    until_state(&harness, SECOND_REVIEWER, WorkerState::Idle).await;
    let checkout = harness
        .call(
            SECOND_REVIEWER,
            "create_review_checkout",
            json!({"id": "P-2"}),
        )
        .await;
    let dir = Path::new(harness.root()).join(checkout["path"].as_str().unwrap());
    let kept_side = std::fs::read_to_string(dir.join("NOTES.md")).unwrap();
    assert_eq!(kept_side, "endpoint notes\n", "the merge keeps v1's side");
    fix(
        &harness,
        &dir,
        &[("README.md", RESOLVED)],
        &["NOTES.md.fold-main"],
    )
    .await;

    let view = harness
        .call(LEAD, "get_proposal", json!({"id": "P-2"}))
        .await;
    assert_eq!(view["versions"][1]["base"], "r3", "{view}");
    assert_eq!(view["human_approval"], "waiting", "{view}");
    assert!(view.get("human_approval_kept").is_none(), "{view}");
    assert_eq!(gate(&view, "human_review")["status"], "unmet", "{view}");
}

/// Acceptance 85: the author can answer the conflict too. `backend` syncs its workspace onto the newer main, resolves the conflict and sends `v2` with `update_proposal`; the human approval of `v1` stands on it, and the reviewer's approval of `v2` integrates it.
#[tokio::test]
async fn acceptance_85_the_authors_conflict_only_update_keeps_the_human_approval() {
    let harness = Harness::start().await;
    let screen = harness
        .create_task("frontend", "Name the login screen")
        .await;
    let endpoint = harness
        .create_task("backend", "Name the login endpoint")
        .await;
    assert_eq!(endpoint, "T-2");
    mark_t2_for_the_human(&harness).await;
    let first = harness.start_work("frontend", &screen).await;
    let second = harness.start_work("backend", &endpoint).await;
    first.write(&[("README.md", SCREEN)]);
    second.write(&[("README.md", ENDPOINT)]);
    let screen_proposal = harness
        .propose("frontend", &first, "Name the login screen")
        .await;
    let endpoint_proposal = harness
        .propose("backend", &second, "Name the login endpoint")
        .await;
    for proposal in [&screen_proposal, &endpoint_proposal] {
        harness.give_review("review", proposal).await;
        harness.approve(proposal).await;
    }
    human_approves(&harness, &endpoint_proposal, 1).await;
    harness
        .call(
            "review",
            "integrate_proposal",
            json!({"id": screen_proposal}),
        )
        .await;
    let refused = harness
        .refused(
            "review",
            "integrate_proposal",
            json!({"id": endpoint_proposal}),
        )
        .await;
    assert_eq!(refused["code"], "integration_conflicted", "{refused}");

    let synced = harness
        .call("backend", "sync_workspace", json!({"ws": second.workspace}))
        .await;
    assert_eq!(synced["conflicted"], json!(["README.md"]), "{synced}");
    second.write(&[("README.md", RESOLVED)]);
    harness
        .call(
            "backend",
            "record_changes",
            json!({"ws": second.workspace, "message": "Keep both names"}),
        )
        .await;
    let updated = harness
        .call(
            "backend",
            "update_proposal",
            json!({"id": endpoint_proposal, "intent": "Make the change the task asks for."}),
        )
        .await;
    assert_eq!(updated["version"], "v2", "{updated}");

    let view = harness
        .call("review", "get_proposal", json!({"id": endpoint_proposal}))
        .await;
    assert_eq!(view["human_approval"], "approved", "{view}");
    assert_eq!(view["human_approval_kept"], "conflict only", "{view}");
    harness.approve(&endpoint_proposal).await;
    let integrated = harness
        .call(
            "review",
            "integrate_proposal",
            json!({"id": endpoint_proposal, "expected_version": 2}),
        )
        .await;
    assert_eq!(integrated["result"], "succeeded", "{integrated}");
}
