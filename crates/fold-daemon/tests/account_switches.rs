#![cfg(test)]

use std::fs;
use std::path::Path;

use axum::http::{Method, StatusCode};
use fold_core::{ManualClock, WorkerState, codes};
use fold_store::testing::eventually;
use serde_json::{Value, json};

use crate::accounts::{
    TOKEN_A, TOKEN_B, accounts_with_two, host_accounts, ran_with, until_started,
};
use crate::common::acceptance::{HUMAN, Harness, WAIT};
use crate::project_pause::{LEAD, lead_running};
use crate::worker_resume::{MAIN, until_state};
use crate::workers_support::FakeClaude;

const ACCOUNT: &str = "/api/v1/projects/demo/account";
const WORKERS: &str = "/api/v1/projects/demo/workers";

pub(crate) async fn select(
    harness: &Harness,
    account: &str,
    expected: &str,
) -> (StatusCode, Value) {
    let body = json!({"provider": "anthropic", "account": account, "expected_account": expected});
    harness.http(Method::PUT, ACCOUNT, Some(&body), HUMAN).await
}

/// Anthropic's selection and what its latest saved selection achieved, as the workers route lists them.
pub(crate) async fn anthropic(harness: &Harness) -> Value {
    let (status, body) = harness.http(Method::GET, WORKERS, None, HUMAN).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    body["providers"]
        .as_array()
        .unwrap()
        .iter()
        .find(|entry| entry["provider"] == "anthropic")
        .cloned()
        .unwrap()
}

/// Anthropic's entry once its switch reports `result`.
pub(crate) async fn until_result(harness: &Harness, result: &str) -> Value {
    eventually(WAIT, async || {
        let view = anthropic(harness).await;
        if view["switch"]["result"] == result {
            Ok(view)
        } else {
            Err(view)
        }
    })
    .await
}

pub(crate) fn account_changes(events: &[crate::common::acceptance::StoredEvent]) -> usize {
    events
        .iter()
        .filter(|event| event.kind == "workers.account_changed")
        .count()
}

#[tokio::test]
async fn a_selection_whose_answer_was_lost_saves_once_and_moves_no_worker_again() {
    let clock = ManualClock::new();
    let (_accounts, dir) = accounts_with_two(&clock);
    let mut fake = FakeClaude::new("result");
    host_accounts(&mut fake, &dir, true);
    let harness = lead_running(&fake, WorkerState::Idle).await;
    assert!(anthropic(&harness).await["switch"].is_null());

    let (status, first) = select(&harness, "work-a", "default").await;
    assert_eq!(status, StatusCode::OK, "{first}");
    assert_eq!(first["switch"]["previous"], "default");
    assert_eq!(first["switch"]["by"], "human:ana");
    until_started(&fake, LEAD, 2).await;
    let applied = until_result(&harness, "applied").await;
    assert_eq!(
        applied["switch"]["agents"],
        json!([{"name": LEAD, "outcome": "applied", "reason": null}])
    );

    // The client never saw the answer and sends the same request again.
    let (status, again) = select(&harness, "work-a", "default").await;
    assert_eq!(status, StatusCode::OK, "{again}");
    assert_eq!(again["account"], "work-a");
    assert_eq!(again["switch"]["result"], "applied");
    tokio::task::yield_now().await;
    assert_eq!(fake.runs_of(LEAD).len(), 2, "no second restart");
    assert_eq!(account_changes(&harness.events().await), 1);

    // A blind change to another login from the selection that was replaced is refused.
    let (status, stale) = select(&harness, "work-b", "default").await;
    assert_eq!(status, StatusCode::CONFLICT, "{stale}");
    assert_eq!(stale["error"]["code"], codes::STALE_VERSION);
    assert_eq!(anthropic(&harness).await["account"], "work-a");
    assert_eq!(account_changes(&harness.events().await), 1);
}

#[tokio::test]
async fn a_selection_is_pending_for_a_working_worker_and_switch_back_selects_the_previous_login() {
    let clock = ManualClock::new();
    let (_accounts, dir) = accounts_with_two(&clock);
    let mut fake = FakeClaude::new("result").holding_resumed_turns();
    host_accounts(&mut fake, &dir, true);
    let harness = lead_running(&fake, WorkerState::Idle).await;
    assert_eq!(
        select(&harness, "work-a", "default").await.0,
        StatusCode::OK
    );
    until_started(&fake, LEAD, 2).await;
    until_state(&harness, LEAD, WorkerState::Idle).await;
    harness
        .call(
            MAIN,
            "send_message",
            json!({"to": [LEAD], "body": "look at T-1"}),
        )
        .await;
    until_state(&harness, LEAD, WorkerState::Working).await;

    let (status, body) = select(&harness, "work-b", "work-a").await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body["account"], "work-b", "selected");
    assert_eq!(body["switch"]["result"], "pending", "not yet running on it");
    assert_eq!(
        body["switch"]["agents"],
        json!([{"name": LEAD, "outcome": "pending", "reason": null}])
    );
    let (_, list) = harness.http(Method::GET, WORKERS, None, HUMAN).await;
    assert_eq!(list["workers"][0]["route"]["account"], "work-a");
    assert_eq!(list["workers"][0]["route"]["running"], true);

    fake.release(1, None);
    let runs = until_started(&fake, LEAD, 3).await;
    assert!(ran_with(&runs[2], Some(TOKEN_B)));
    let moved = until_result(&harness, "applied").await;
    assert_eq!(moved["switch"]["previous"], "work-a");

    // Switch back is a new selection of the previous login, at the next safe boundary.
    until_state(&harness, LEAD, WorkerState::Idle).await;
    let (status, back) = select(&harness, "work-a", "work-b").await;
    assert_eq!(status, StatusCode::OK, "{back}");
    assert_eq!(back["switch"]["previous"], "work-b");
    until_started(&fake, LEAD, 4).await;
    until_result(&harness, "applied").await;
    assert_eq!(account_changes(&harness.events().await), 3);

    // A hand edit of the config is no saved selection: no outcome is claimed for it.
    fs::write(
        Path::new(harness.root()).join(".fold/config.toml"),
        "account = \"work-b\"\n",
    )
    .unwrap();
    assert!(anthropic(&harness).await["switch"].is_null());
}

#[tokio::test]
async fn a_login_refused_after_the_launch_bound_it_is_a_failed_activation_until_a_retry_moves_the_agent()
 {
    let clock = ManualClock::new();
    let (_accounts, dir) = accounts_with_two(&clock);
    let mut fake = FakeClaude::new("result").rejecting_tokens();
    host_accounts(&mut fake, &dir, true);
    let harness = lead_running(&fake, WorkerState::Idle).await;
    fake.reject_token(Some(TOKEN_A));

    let (status, body) = select(&harness, "work-a", "default").await;
    assert_eq!(status, StatusCode::OK, "{body}");
    let failed = until_result(&harness, "failed").await;
    assert_eq!(
        failed["switch"]["agents"],
        json!([{"name": LEAD, "outcome": "failed", "reason": "exited"}]),
        "the launch bound work-a, but no turn ran on it"
    );
    let (_, list) = harness.http(Method::GET, WORKERS, None, HUMAN).await;
    assert_eq!(list["workers"][0]["route"]["account"], "work-a");
    let runs = fake.runs_of(LEAD).len();

    // The login is repaired on the host; a retry starts the agent again on it.
    fake.reject_token(None);
    let retry = json!({"provider": "anthropic", "expected_account": "work-a", "agents": [LEAD]});
    let (status, body) = harness
        .http(
            Method::POST,
            "/api/v1/projects/demo/account/retry",
            Some(&retry),
            HUMAN,
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    let started = until_started(&fake, LEAD, runs + 1).await;
    assert!(ran_with(started.last().unwrap(), Some(TOKEN_A)));
    let applied = until_result(&harness, "applied").await;
    assert_eq!(
        applied["switch"]["agents"],
        json!([{"name": LEAD, "outcome": "applied", "reason": null}])
    );
}

#[tokio::test]
async fn an_agent_that_ran_a_turn_on_the_selected_login_and_crashed_later_is_no_failure_of_the_switch()
 {
    let clock = ManualClock::new();
    let (_accounts, dir) = accounts_with_two(&clock);
    let mut fake = FakeClaude::new("result");
    host_accounts(&mut fake, &dir, true);
    let harness = lead_running(&fake, WorkerState::Idle).await;
    assert_eq!(
        select(&harness, "work-a", "default").await.0,
        StatusCode::OK
    );
    until_started(&fake, LEAD, 2).await;
    until_result(&harness, "applied").await;
    let turns = crate::worker_resume::worker(&harness, LEAD).await.turns;
    harness
        .call(
            MAIN,
            "send_message",
            json!({"to": [LEAD], "body": "look at T-1"}),
        )
        .await;
    let row = eventually(WAIT, async || {
        let row = crate::worker_resume::worker(&harness, LEAD).await;
        if row.turns > turns && row.state == WorkerState::Idle {
            Ok(row)
        } else {
            Err(row.turns)
        }
    })
    .await;

    let killed = std::process::Command::new("kill")
        .args(["-KILL", &row.pid.unwrap().to_string()])
        .status()
        .unwrap();
    assert!(killed.success());
    until_state(&harness, LEAD, WorkerState::Failed).await;
    let view = anthropic(&harness).await;
    assert_eq!(view["switch"]["result"], "applied", "{view}");
    assert_eq!(
        view["switch"]["agents"],
        json!([]),
        "it moved before it failed"
    );
}
