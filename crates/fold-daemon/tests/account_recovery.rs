#![cfg(test)]

use std::path::Path;
use std::time::Duration;

use axum::http::{Method, StatusCode};
use fold_core::accounts::{AccountName, check_token};
use fold_core::turn_waits::{
    LIMIT_FIRST_WAIT, LIMIT_LONGEST_WAIT, LIMIT_RERUN_TURN, LOGIN_LONGEST_WAIT, LOGIN_RERUN_TURN,
    NETWORK_RERUN_TURN,
};
use fold_core::{Clock as _, ManualClock, WorkerState};
use fold_daemon::services::agents::{PAUSE_TURN, accounts};
use serde_json::json;
use tempfile::TempDir;

use crate::accounts::{
    TOKEN_A, TOKEN_B, accounts_with_two, choose, host_accounts, ran_with, until_started,
};
use crate::common::acceptance::{HUMAN, Harness};
use crate::login_waits::login_turn;
use crate::project_pause::{LEAD, lead_running, until_not_running};
use crate::turn_waits::{
    advance, fake_with_turn, read_fixture, reruns_of, set_turn, until_idle, until_turns,
};
use crate::worker_resume::{MAIN, until_state};
use crate::workers_support::FakeClaude;

async fn on_a(fake: &FakeClaude) -> Harness {
    let harness = lead_running(fake, WorkerState::Idle).await;
    assert_eq!(choose(&harness, Some("work-a")).await.0, StatusCode::OK);
    until_started(fake, LEAD, 2).await;
    until_state(&harness, LEAD, WorkerState::Idle).await;
    harness
}

async fn tell_lead(harness: &Harness, text: &str) {
    harness
        .call(MAIN, "send_message", json!({"to": [LEAD], "body": text}))
        .await;
}

fn replace(dir: &Path, name: &str, token: &str, clock: &ManualClock) {
    clock.advance(Duration::from_secs(60)).unwrap();
    accounts::update(
        dir,
        &AccountName::parse(name).unwrap(),
        &check_token(token).unwrap(),
        clock.now(),
    )
    .unwrap();
}

#[tokio::test]
async fn a_restart_observes_only_a_change_to_the_binding_that_hit_the_limit() {
    let clock = ManualClock::new();
    let (_accounts, dir) = accounts_with_two(&clock);
    let turns = TempDir::new().unwrap();
    let (mut fake, turn) = fake_with_turn(&turns, &read_fixture("result"));
    host_accounts(&mut fake, &dir, true);
    let mut harness = on_a(&fake).await;
    set_turn(&turn, &read_fixture("usage_limit"));
    tell_lead(&harness, "read the work queue").await;
    let original = until_idle(&harness, LEAD, |row| row.wait.is_some()).await;

    harness.stop().await;
    replace(&dir, "work-b", TOKEN_A, &clock);
    harness.start_again().await;
    until_started(&fake, LEAD, 3).await;
    let still_waiting = until_idle(&harness, LEAD, |_| true).await;
    assert_eq!(still_waiting.wait, original.wait);
    assert_eq!(reruns_of(&fake, LEAD, LIMIT_RERUN_TURN), 0);

    harness.stop().await;
    replace(&dir, "work-a", TOKEN_B, &clock);
    set_turn(&turn, &read_fixture("result"));
    harness.start_again().await;
    let runs = until_turns(&fake, LEAD, LIMIT_RERUN_TURN, 1).await;
    assert!(ran_with(runs.last().unwrap(), Some(TOKEN_B)));
    let done = until_idle(&harness, LEAD, |row| row.wait.is_none()).await;
    assert_eq!(done.session_id, original.session_id);
    assert_eq!(reruns_of(&fake, LEAD, LIMIT_RERUN_TURN), 1);
}

#[tokio::test]
async fn a_refusal_at_the_same_clock_instant_as_a_switch_still_gets_its_timed_probe() {
    let clock = ManualClock::new();
    let (_accounts, dir) = accounts_with_two(&clock);
    let turns = TempDir::new().unwrap();
    let (mut fake, turn) = fake_with_turn(&turns, &read_fixture("result"));
    host_accounts(&mut fake, &dir, true);
    let harness = on_a(&fake).await;
    set_turn(&turn, &login_turn("Invalid API key"));
    tell_lead(&harness, "check the inbox").await;
    let first = until_idle(&harness, LEAD, |row| row.wait.is_some()).await;
    accounts::update(
        &dir,
        &AccountName::parse("work-a").unwrap(),
        &check_token(TOKEN_B).unwrap(),
        clock.now(),
    )
    .unwrap();
    let retry = until_idle(&harness, LEAD, |row| {
        row.wait.as_ref().is_some_and(|wait| wait.tries == 1)
    })
    .await;
    assert_eq!(retry.wait.unwrap().tried_at, first.wait.unwrap().tried_at);
    assert!(ran_with(fake.runs_of(LEAD).last().unwrap(), Some(TOKEN_B)));
    replace(&dir, "work-b", TOKEN_A, &clock);
    set_turn(&turn, &read_fixture("result"));
    advance(&harness, LOGIN_LONGEST_WAIT);
    until_idle(&harness, LEAD, |row| row.wait.is_none()).await;
    assert_eq!(reruns_of(&fake, LEAD, LOGIN_RERUN_TURN), 2);
    assert_eq!(fake.runs_of(LEAD).len(), 3);
}

#[tokio::test]
async fn resume_uses_a_replaced_token_once_and_restart_preserves_backoff() {
    let clock = ManualClock::new();
    let (_accounts, dir) = accounts_with_two(&clock);
    let turns = TempDir::new().unwrap();
    let (mut fake, turn) = fake_with_turn(&turns, &read_fixture("result"));
    host_accounts(&mut fake, &dir, true);
    let mut harness = on_a(&fake).await;
    set_turn(&turn, &login_turn("Invalid API key"));
    tell_lead(&harness, "read the board").await;
    until_idle(&harness, LEAD, |row| row.wait.is_some()).await;
    harness.call(MAIN, "pause_project", json!({})).await;
    until_not_running(&harness, LEAD).await;
    replace(&dir, "work-a", TOKEN_B, &clock);
    harness.stop().await;
    harness.start_again().await;
    assert_eq!(fake.runs_of(LEAD).len(), 2);

    let (status, _) = harness
        .http(Method::POST, "/api/v1/projects/demo/resume", None, HUMAN)
        .await;
    assert_eq!(status, StatusCode::OK);
    let refused = until_idle(&harness, LEAD, |row| {
        row.wait.as_ref().is_some_and(|wait| wait.tries == 1)
    })
    .await;
    assert!(ran_with(fake.runs_of(LEAD).last().unwrap(), Some(TOKEN_B)));
    assert_eq!(reruns_of(&fake, LEAD, PAUSE_TURN), 1);

    harness.stop().await;
    replace(&dir, "work-b", TOKEN_A, &clock);
    harness.start_again().await;
    until_started(&fake, LEAD, 4).await;
    let unchanged = until_idle(&harness, LEAD, |_| true).await;
    assert_eq!(unchanged.wait, refused.wait);
    assert_eq!(reruns_of(&fake, LEAD, LOGIN_RERUN_TURN), 0);
    set_turn(&turn, &read_fixture("result"));
    advance(&harness, LOGIN_LONGEST_WAIT);
    until_idle(&harness, LEAD, |row| row.wait.is_none()).await;
    assert_eq!(reruns_of(&fake, LEAD, LOGIN_RERUN_TURN), 1);
}

#[tokio::test]
async fn a_login_change_before_the_first_refusal_is_seen_from_the_process_start() {
    let (_accounts, dir) = accounts_with_two(&ManualClock::new());
    let turns = TempDir::new().unwrap();
    let (mut fake, turn) = fake_with_turn(&turns, &read_fixture("result"));
    host_accounts(&mut fake, &dir, true);
    let fake = fake.resuming_with("result");
    let harness = lead_running(&fake, WorkerState::Idle).await;
    let config = dir.parent().unwrap().join("claude-config");
    let fresh = config.join("credentials.new");
    std::fs::write(&fresh, "{}\n").unwrap();
    std::fs::rename(fresh, config.join(".credentials.json")).unwrap();
    set_turn(&turn, &login_turn("OAuth token has expired"));
    tell_lead(&harness, "check the inbox").await;
    let runs = until_turns(&fake, LEAD, LOGIN_RERUN_TURN, 1).await;
    assert_eq!(runs.len(), 2);
    assert!(runs[1].has("--resume"));
    until_idle(&harness, LEAD, |row| row.wait.is_none()).await;
    assert_eq!(reruns_of(&fake, LEAD, LOGIN_RERUN_TURN), 1);
}

#[tokio::test]
async fn a_late_probe_and_switch_on_a_do_not_retry_an_already_refused_limit_on_b() {
    let (_accounts, dir) = accounts_with_two(&ManualClock::new());
    let turns = TempDir::new().unwrap();
    let (mut fake, turn) = fake_with_turn(&turns, &read_fixture("result"));
    host_accounts(&mut fake, &dir, true);
    let fake = fake.holding_resumed_turns();
    let harness = on_a(&fake).await;
    fake.release(1, Some("result"));
    tell_lead(&harness, "read the board").await;
    until_idle(&harness, LEAD, |row| row.turns >= 2).await;
    fake.release(2, Some("usage_limit"));
    tell_lead(&harness, "read the work queue").await;
    until_idle(&harness, LEAD, |row| row.wait.is_some()).await;
    advance(&harness, LIMIT_FIRST_WAIT);
    until_turns(&fake, LEAD, LIMIT_RERUN_TURN, 1).await;

    // The lead's probe is still on A. The review lead moves to B and hits the same kind of limit there.
    let review = "review-lead";
    set_turn(&turn, &read_fixture("usage_limit"));
    harness
        .call(MAIN, "start_worker", json!({"role": "review_lead"}))
        .await;
    until_idle(&harness, review, |row| row.wait.is_some()).await;
    fake.release(1, Some("usage_limit"));
    assert_eq!(choose(&harness, Some("work-b")).await.0, StatusCode::OK);
    until_idle(&harness, review, |row| {
        row.wait.as_ref().is_some_and(|wait| wait.tries == 1)
    })
    .await;
    assert!(ran_with(
        fake.runs_of(review).last().unwrap(),
        Some(TOKEN_B)
    ));

    // The network wait is the positive signal that the model answered. The quota must stay blocked.
    harness
        .call(
            MAIN,
            "create_label",
            json!({"name": "server", "color": "sage"}),
        )
        .await;
    harness
        .call(
            MAIN,
            "define_area",
            json!({"name": "api", "label": "server"}),
        )
        .await;
    set_turn(&turn, &read_fixture("network_error"));
    harness
        .call(
            MAIN,
            "start_worker",
            json!({"role": "area_lead", "area": "api"}),
        )
        .await;
    until_idle(&harness, "api-lead", |row| row.wait.is_some()).await;
    set_turn(&turn, &read_fixture("result"));
    fake.release(3, Some("result"));
    until_turns(&fake, "api-lead", NETWORK_RERUN_TURN, 1).await;
    until_idle(&harness, "api-lead", |row| row.wait.is_none()).await;
    until_started(&fake, LEAD, 3).await;
    assert_eq!(reruns_of(&fake, review, LIMIT_RERUN_TURN), 1);
    advance(&harness, LIMIT_LONGEST_WAIT);
    let timed = until_idle(&harness, review, |row| {
        row.wait.as_ref().is_none_or(|wait| wait.tries >= 2)
    })
    .await;
    assert_eq!(timed.wait.unwrap().tried_at, harness.project.now());
    assert_eq!(reruns_of(&fake, review, LIMIT_RERUN_TURN), 2);
}
