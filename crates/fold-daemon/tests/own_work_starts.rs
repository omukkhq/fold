#![cfg(test)]

use axum::http::{Method, StatusCode};
use fold_core::{Actor, HumanName, WorkerState};
use fold_daemon::services::agents::{OWN_WORK_AGAIN, PAUSE_TURN};
use fold_store::testing::eventually;
use serde_json::{Value, json};

use crate::common::acceptance::{Harness, SLUG, WAIT, Work};
use crate::worker_resume::{TASK_WORKER, request_changes, task_worker_for, until_state, worker};
use crate::workers_support::{FakeClaude, Run};

/// The task worker of [`task_worker_for`] with two tasks, which proposes `P-1` for `T-1` and keeps running for `T-2`.
pub async fn running_author(fake: &FakeClaude) -> (Harness, Work) {
    let harness =
        task_worker_for(fake, &["Draw the page", "Draw the menu"], WorkerState::Idle).await;
    let work = harness.start_work(TASK_WORKER, "T-1").await;
    work.write(&[("page.html", "<p>page</p>\n")]);
    assert_eq!(
        harness.propose(TASK_WORKER, &work, "Draw the page").await,
        "P-1"
    );
    until_state(&harness, TASK_WORKER, WorkerState::Idle).await;
    (harness, work)
}

/// The runs of the task worker once there are `count` and the newest has a stdin line with `text`, with that line.
pub async fn until_told(fake: &FakeClaude, count: usize, text: &str) -> (Vec<Run>, String) {
    eventually(WAIT, async || {
        let runs = fake.runs_of(TASK_WORKER);
        let line = runs
            .get(count - 1)
            .filter(|_| runs.len() == count)
            .and_then(|run| run.stdin.iter().find(|line| line.contains(text)).cloned());
        match line {
            Some(line) => Ok((runs, line)),
            None => Err(runs.len()),
        }
    })
    .await
}

/// A daemon start resumes a running task worker whose earlier process may have had the notice of the requested changes, and tells them again with the note that the worker may know them already.
#[tokio::test]
async fn a_daemon_start_tells_a_running_task_worker_its_owed_work_again_with_the_repeat_note() {
    let fake = FakeClaude::new("result");
    let (mut harness, _work) = running_author(&fake).await;
    request_changes(&harness, "P-1", "Split the page.").await;
    until_told(&fake, 1, "P-1 changes requested").await;
    let before = worker(&harness, TASK_WORKER).await;

    harness.restart().await;
    let (runs, turn) = until_told(&fake, 2, "Split the page.").await;
    assert_eq!(runs[1].flag("--resume"), Some(before.session_id.as_str()));
    assert!(turn.contains(OWN_WORK_AGAIN), "{turn}");
    assert!(turn.contains("P-1 v1 for T-1: changes requested"), "{turn}");
    let resumed = worker(&harness, TASK_WORKER).await;
    assert!(resumed.started_at > before.started_at);
}

/// The resume of a pause reads the own work inside each start, so changes requested while the task worker had no process reach it with the pause turn.
#[tokio::test]
async fn the_resume_of_a_pause_tells_the_changes_requested_during_the_pause() {
    let fake = FakeClaude::new("result");
    let (harness, _work) = running_author(&fake).await;
    let human = Actor::human(HumanName::parse("ana").unwrap());
    harness.handle.agents().pause_project(&human).await.unwrap();
    eventually(WAIT, async || {
        let task_worker = fold_core::AgentName::parse(TASK_WORKER).unwrap();
        if harness.handle.workers.is_running(&task_worker) {
            Err(())
        } else {
            Ok(())
        }
    })
    .await;
    request_changes(&harness, "P-1", "Split the page.").await;

    harness
        .handle
        .agents()
        .resume_project(&human)
        .await
        .unwrap();
    let (_, turn) = until_told(&fake, 2, PAUSE_TURN).await;
    assert!(turn.contains("Split the page."), "{turn}");
    assert!(turn.contains(OWN_WORK_AGAIN), "{turn}");
}

/// A task worker that waits for a human's answer through a daemon start has no process; the delivery of the answer starts it with the answer, then the own work owed since its start with the repeat note.
#[tokio::test]
async fn the_delivery_of_an_answer_tells_the_own_work_owed_since_the_start() {
    let fake = FakeClaude::new("permission_request");
    let mut harness = task_worker_for(
        &fake,
        &["Draw the page", "Draw the menu"],
        WorkerState::Working,
    )
    .await;
    let question = eventually(WAIT, async || {
        let (status, list) = harness
            .socket(
                Method::GET,
                &format!("/api/v1/projects/{SLUG}/worker-questions"),
                None,
            )
            .await;
        assert_eq!(status, StatusCode::OK, "{list}");
        let items = list["items"].as_array().cloned().unwrap_or_default();
        match items.iter().find(|item| item["worker"] == TASK_WORKER) {
            Some(item) => Ok(item["id"].as_str().unwrap().to_owned()),
            None => Err(items.len()),
        }
    })
    .await;
    let work = harness.start_work(TASK_WORKER, "T-1").await;
    work.write(&[("page.html", "<p>page</p>\n")]);
    assert_eq!(
        harness.propose(TASK_WORKER, &work, "Draw the page").await,
        "P-1"
    );
    harness.stop().await;
    harness.start_again().await;
    harness.connect("review").await;
    request_changes(&harness, "P-1", "Split the page.").await;
    let waiting = worker(&harness, TASK_WORKER).await;
    assert_eq!(waiting.state, WorkerState::Working);
    assert_eq!(
        fake.runs_of(TASK_WORKER).len(),
        1,
        "the worker waits for its answer"
    );

    let (status, answered): (StatusCode, Value) = harness
        .socket(
            Method::POST,
            &format!("/api/v1/projects/{SLUG}/worker-questions/{question}/answer"),
            Some(&json!({"behavior": "allow"})),
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{answered}");
    let (runs, turn) = until_told(&fake, 2, "Split the page.").await;
    assert_eq!(runs[1].flag("--resume"), Some(waiting.session_id.as_str()));
    assert!(turn.contains(OWN_WORK_AGAIN), "{turn}");
    assert!(
        turn.contains("The human allowed it."),
        "the answer comes first: {turn}"
    );
    assert!(worker(&harness, TASK_WORKER).await.started_at > waiting.started_at);
}

/// The own work that a daemon start adds to the `--resume` turn of a session that turns out to be gone goes to the first turn of the new session, which never read that turn.
#[tokio::test]
async fn a_lost_session_hands_the_own_work_of_its_turn_to_the_new_session() {
    let fake = FakeClaude::new("result").lost_sessions();
    let (mut harness, work) = running_author(&fake).await;
    request_changes(&harness, "P-1", "Split the page.").await;
    until_told(&fake, 1, "P-1 changes requested").await;

    harness.restart().await;
    let (runs, turn) = until_told(&fake, 3, "Split the page.").await;
    assert!(
        runs[1].has("--resume"),
        "the daemon start resumed the session first"
    );
    assert!(!runs[2].has("--resume"));
    for wanted in [
        "restarted and your earlier session is gone",
        "P-1 v1 for T-1: changes requested",
        &format!("Your task workspace is {}", work.workspace),
    ] {
        assert!(turn.contains(wanted), "{wanted} in {turn}");
    }
    let line: Value = serde_json::from_str(&turn).unwrap();
    let text = line["message"]["content"].as_str().unwrap();
    let summary = text
        .split("\n\n")
        .find(|part| part.starts_with("Your tasks, from fold records:"))
        .unwrap_or_else(|| panic!("no summary in {text}"));
    assert!(
        summary.contains(&format!("\n- workspace {} on r1", work.workspace)),
        "{summary}"
    );
    assert!(
        !summary.contains("- P-1 v1:") && !summary.contains("changes requested on v1"),
        "the turn tells the requested changes of P-1 once: {summary}"
    );
}

/// The own work that a daemon start adds to a `--resume` turn that its session runs is not kept for a later new session, so a restart in a new session after the worker handled it does not tell it again.
#[tokio::test]
async fn a_restart_in_a_new_session_does_not_tell_the_own_work_a_resumed_session_read() {
    use crate::worker_resume::post_next_version;
    let fake = FakeClaude::new("result");
    let (mut harness, work) = running_author(&fake).await;
    request_changes(&harness, "P-1", "Split the page.").await;
    until_told(&fake, 1, "P-1 changes requested").await;
    harness.restart().await;
    until_told(&fake, 2, "Split the page.").await;
    until_state(&harness, TASK_WORKER, WorkerState::Idle).await;
    harness.connect(TASK_WORKER).await;
    harness.connect("web-lead").await;
    work.write(&[("page.html", "<p>split page</p>\n")]);
    post_next_version(&harness, &work).await;

    let restarted = harness
        .call("web-lead", "restart_worker", json!({"name": TASK_WORKER}))
        .await;
    assert_eq!(restarted["worker"]["name"], TASK_WORKER, "{restarted}");
    let runs = eventually(WAIT, async || {
        let runs = fake.runs_of(TASK_WORKER);
        match runs.get(2) {
            Some(run) if !run.stdin.is_empty() => Ok(runs),
            _ => Err(runs.len()),
        }
    })
    .await;
    assert!(!runs[2].has("--resume"), "the restart starts a new session");
    assert!(
        runs[2]
            .stdin
            .iter()
            .all(|line| !line.contains("changes requested") && !line.contains(OWN_WORK_AGAIN)),
        "{:?}",
        runs[2].stdin
    );
}

/// An account switch ends the process of an idle worker that was alive since its start and holds every notice from the moment the switch begins, so changes whose notice the old process had are not told again.
#[tokio::test]
async fn an_account_switch_tells_no_owed_work_the_old_process_had() {
    use crate::accounts::{TOKEN_A, accounts_with_two, choose, host_accounts, ran_with};
    let clock = fold_core::ManualClock::new();
    let (_accounts, dir) = accounts_with_two(&clock);
    let mut fake = FakeClaude::new("result");
    host_accounts(&mut fake, &dir, true);
    let (harness, _work) = running_author(&fake).await;
    request_changes(&harness, "P-1", "Split the page.").await;
    until_told(&fake, 1, "P-1 changes requested").await;
    until_state(&harness, TASK_WORKER, WorkerState::Idle).await;
    let before = worker(&harness, TASK_WORKER).await;

    let (status, body) = choose(&harness, Some("work-a")).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    let runs = crate::accounts::until_started(&fake, TASK_WORKER, 2).await;
    assert!(ran_with(&runs[1], Some(TOKEN_A)));
    assert_eq!(runs[1].flag("--resume"), Some(before.session_id.as_str()));
    let resumed = until_state(&harness, TASK_WORKER, WorkerState::Idle).await;
    assert!(resumed.started_at > before.started_at);
    assert!(
        fake.runs_of(TASK_WORKER)[1]
            .stdin
            .iter()
            .all(|line| !line.contains("Split the page.")),
        "the new process is not told again"
    );
}

/// A daemon start reads the reviews owed to a running reviewer in its row's own state, so a new version whose notice the earlier process may have missed comes again with the repeat note.
#[tokio::test]
async fn a_daemon_start_tells_a_running_reviewer_the_new_version_again() {
    use crate::worker_resume::{REVIEWER, post_next_version, reviewed_by_a_started_reviewer};
    let fake = FakeClaude::new("result");
    let (mut harness, work) = reviewed_by_a_started_reviewer(&fake).await;
    work.write(&[("page.html", "<h1>page</h1>\n")]);
    post_next_version(&harness, &work).await;
    until_state(&harness, REVIEWER, WorkerState::Idle).await;
    work.write(&[("page.html", "<h1>Page</h1>\n")]);
    harness
        .call(
            TASK_WORKER,
            "record_changes",
            json!({"ws": work.workspace, "message": "Name the page"}),
        )
        .await;
    let updated = harness
        .call(
            TASK_WORKER,
            "update_proposal",
            json!({"intent": "Make the change the task asks for.", "id": "P-1"}),
        )
        .await;
    assert_eq!(updated["version"], "v3", "{updated}");
    let before = until_state(&harness, REVIEWER, WorkerState::Idle).await;

    harness.restart().await;
    let turn = eventually(WAIT, async || {
        let runs = fake.runs_of(REVIEWER);
        match runs
            .get(2)
            .and_then(|run| run.stdin.iter().find(|line| line.contains("P-1 v3")))
        {
            Some(line) => Ok(line.clone()),
            None => Err(runs.len()),
        }
    })
    .await;
    assert!(turn.contains(OWN_WORK_AGAIN), "{turn}");
    assert!(turn.contains("You still hold the review claim"), "{turn}");
    assert!(worker(&harness, REVIEWER).await.started_at > before.started_at);
}
