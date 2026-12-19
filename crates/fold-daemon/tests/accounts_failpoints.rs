#![cfg(test)]

use std::path::Path;

use axum::http::StatusCode;
use fold_core::accounts::{AccountName, check_token};
use fold_core::{Clock, ManualClock, WorkerState, codes};
use fold_daemon::services::agents::accounts;
use tempfile::TempDir;

use crate::accounts::{TOKEN_A, TOKEN_B, accounts_with_two, choose};
use crate::project_pause::lead_running;
use crate::workers_support::FakeClaude;

fn name(text: &str) -> AccountName {
    AccountName::parse(text).unwrap()
}

/// The names of the files in `dir` that hold `token`.
fn holding(dir: &Path, token: &str) -> usize {
    std::fs::read_dir(dir)
        .unwrap()
        .filter(|entry| {
            std::fs::read_to_string(entry.as_ref().unwrap().path())
                .is_ok_and(|text| text.contains(token))
        })
        .count()
}

/// A stop of an update or an add after the new token's file and before the index keeps the old account whole; the next change, or the daemon's start, removes the file the stop left, which holds a token.
#[test]
fn a_stop_before_the_index_keeps_the_old_account_and_leaves_no_token_for_long() {
    let scenario = fail::FailScenario::setup();
    let temp = TempDir::new().unwrap();
    let dir = temp.path().join("accounts");
    let clock = ManualClock::new();
    accounts::add(
        &dir,
        &name("work-a"),
        &check_token(TOKEN_A).unwrap(),
        clock.now(),
    )
    .unwrap();
    fail::cfg("accounts_after_token_file", "return").unwrap();
    let stopped = accounts::update(
        &dir,
        &name("work-a"),
        &check_token(TOKEN_B).unwrap(),
        clock.now(),
    );
    assert_eq!(stopped.unwrap_err().code(), codes::ACCOUNTS_IO);
    let new = accounts::add(
        &dir,
        &name("work-b"),
        &check_token(TOKEN_B).unwrap(),
        clock.now(),
    );
    assert!(new.is_err());
    fail::remove("accounts_after_token_file");
    let (_, token) = accounts::token(&dir, &name("work-a")).unwrap().unwrap();
    assert!(token.expose() == TOKEN_A, "the old token stays");
    assert_eq!(
        accounts::token(&dir, &name("work-b")).unwrap(),
        None,
        "nothing of the new account"
    );
    assert_eq!(
        holding(&dir, TOKEN_B),
        1,
        "each change removes what an earlier stop left, and the last stop left its file"
    );
    accounts::remove_leftovers(&dir).unwrap();
    assert_eq!(holding(&dir, TOKEN_B), 0);
    assert_eq!(holding(&dir, TOKEN_A), 1);
    scenario.teardown();
}

/// A stop of an update after the index names the new token, before the old token's file goes, gives the account its new token whole; the old file goes with the next change.
#[test]
fn a_stop_after_the_index_gives_the_new_account_and_the_old_file_goes_next() {
    let scenario = fail::FailScenario::setup();
    let temp = TempDir::new().unwrap();
    let dir = temp.path().join("accounts");
    let clock = ManualClock::new();
    accounts::add(
        &dir,
        &name("work-a"),
        &check_token(TOKEN_A).unwrap(),
        clock.now(),
    )
    .unwrap();
    fail::cfg("accounts_after_index", "return").unwrap();
    assert!(
        accounts::update(
            &dir,
            &name("work-a"),
            &check_token(TOKEN_B).unwrap(),
            clock.now()
        )
        .is_err()
    );
    let (_, token) = accounts::token(&dir, &name("work-a")).unwrap().unwrap();
    assert!(token.expose() == TOKEN_B, "the new token is the account's");
    assert_eq!(holding(&dir, TOKEN_A), 1, "the old file is still there");
    assert!(accounts::remove(&dir, &name("work-a")).is_err());
    assert_eq!(
        accounts::list(&dir).unwrap(),
        Vec::new(),
        "the removal is made"
    );
    fail::remove("accounts_after_index");
    accounts::add(
        &dir,
        &name("work-c"),
        &check_token(TOKEN_A).unwrap(),
        clock.now(),
    )
    .unwrap();
    assert_eq!(
        holding(&dir, TOKEN_B),
        0,
        "the next change removed the files the stops left"
    );
    assert_eq!(holding(&dir, TOKEN_A), 1);
    scenario.teardown();
}

/// A choice whose commit fails after the config's rename puts the old config back and stores no event, so no worker switches.
#[tokio::test]
async fn a_choice_that_cannot_commit_leaves_the_config_as_it_was() {
    let scenario = fail::FailScenario::setup();
    let clock = ManualClock::new();
    let (_accounts, dir) = accounts_with_two(&clock);
    let mut fake = FakeClaude::new("result");
    crate::accounts::host_accounts(&mut fake, &dir, true);
    let harness = lead_running(&fake, WorkerState::Idle).await;
    let config = Path::new(harness.root()).join(".fold/config.toml");
    let before = std::fs::read_to_string(&config).ok();
    fail::cfg("account_before_commit", "return").unwrap();
    let (status, body) = choose(&harness, Some("work-a")).await;
    fail::remove("account_before_commit");
    assert_eq!(status, StatusCode::INTERNAL_SERVER_ERROR, "{body}");
    assert_eq!(std::fs::read_to_string(&config).ok(), before);
    assert!(
        !harness
            .events()
            .await
            .iter()
            .any(|event| event.kind == "workers.account_changed")
    );
    assert_eq!(fake.runs_of(crate::project_pause::LEAD).len(), 1);
    let view = crate::account_switches::anthropic(&harness).await;
    assert_eq!(view["account"], "default", "the selection is unchanged");
    assert!(view["switch"].is_null(), "no selection was saved");
    scenario.teardown();
}

/// Two agents move to a new login and one of them cannot start on it: the result is partial, the agent that moved keeps its process through a daemon restart, and a retry starts only the failed one, once, however often the retry is sent.
#[tokio::test]
async fn a_failed_activation_is_partial_and_a_retry_starts_only_the_failed_agent_once() {
    use crate::account_switches::{account_changes, anthropic, select, until_result};
    use crate::project_pause::LEAD;
    use crate::worker_resume::until_state;
    use axum::http::Method;
    use serde_json::json;

    const REVIEWS: &str = "reviews";
    let scenario = fail::FailScenario::setup();
    let clock = ManualClock::new();
    let (_accounts, dir) = accounts_with_two(&clock);
    let mut fake = FakeClaude::new("result");
    crate::accounts::host_accounts(&mut fake, &dir, true);
    let mut harness = lead_running(&fake, WorkerState::Idle).await;
    let (status, body) = harness
        .http(
            Method::POST,
            "/api/v1/projects/demo/workers",
            Some(&json!({"role": "review_lead", "name": REVIEWS})),
            crate::common::acceptance::HUMAN,
        )
        .await;
    assert_eq!(status, StatusCode::CREATED, "{body}");
    until_state(&harness, REVIEWS, WorkerState::Idle).await;
    crate::accounts::until_started(&fake, REVIEWS, 1).await;

    fail::cfg("account_switch_launch", "1*off->1*return").unwrap();
    let (status, body) = select(&harness, "work-a", "default").await;
    assert_eq!(status, StatusCode::OK, "{body}");
    let partial = until_result(&harness, "partially_applied").await;
    fail::remove("account_switch_launch");
    let agents = partial["switch"]["agents"].as_array().unwrap().clone();
    let failed: Vec<&str> = agents
        .iter()
        .filter(|agent| agent["outcome"] == "failed")
        .map(|agent| agent["name"].as_str().unwrap())
        .collect();
    let moved: Vec<&str> = agents
        .iter()
        .filter(|agent| agent["outcome"] == "applied")
        .map(|agent| agent["name"].as_str().unwrap())
        .collect();
    assert_eq!((failed.len(), moved.len()), (1, 1), "{partial}");
    let (failed, moved) = (failed[0].to_owned(), moved[0].to_owned());
    assert!([LEAD, REVIEWS].contains(&failed.as_str()));
    assert_eq!(
        agents.iter().find(|agent| agent["name"] == failed).unwrap()["reason"],
        "spawn"
    );
    assert_eq!(partial["account"], "work-a", "the selection holds");

    // A restart rebuilds the outcome from the saved selection and the processes.
    harness.restart().await;
    until_state(&harness, &moved, WorkerState::Idle).await;
    let view = until_result(&harness, "partially_applied").await;
    assert_eq!(view["switch"]["previous"], "default");
    let failed_runs = fake.runs_of(&failed).len();
    let moved_runs = fake.runs_of(&moved).len();
    let moved_row = crate::worker_resume::worker(&harness, &moved).await;

    let retry = json!({"provider": "anthropic", "expected_account": "work-a", "agents": [failed]});
    let path = "/api/v1/projects/demo/account/retry";
    let (status, body) = harness
        .http(
            Method::POST,
            path,
            Some(&retry),
            crate::common::acceptance::HUMAN,
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    crate::accounts::until_started(&fake, &failed, failed_runs + 1).await;
    let applied = until_result(&harness, "applied").await;
    assert!(
        applied["switch"]["agents"]
            .as_array()
            .unwrap()
            .iter()
            .all(|agent| agent["outcome"] == "applied"),
        "{applied}"
    );
    // The answer was lost and the retry comes again: nothing starts twice.
    let (status, body) = harness
        .http(
            Method::POST,
            path,
            Some(&retry),
            crate::common::acceptance::HUMAN,
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    tokio::task::yield_now().await;
    assert_eq!(fake.runs_of(&failed).len(), failed_runs + 1);
    assert_eq!(
        fake.runs_of(&moved).len(),
        moved_runs,
        "the moved agent kept its process"
    );
    let kept = crate::worker_resume::worker(&harness, &moved).await;
    assert_eq!(
        (kept.pid, kept.turns, kept.cost_micro_usd),
        (moved_row.pid, moved_row.turns, moved_row.cost_micro_usd),
        "no turn or cost was added to the agent that moved"
    );
    until_state(&harness, &failed, WorkerState::Idle).await;
    assert_eq!(account_changes(&harness.events().await), 1);
    let view = anthropic(&harness).await;
    assert_eq!(view["account"], "work-a");
    // A retry against a selection that changed since is refused.
    let mut stale = retry;
    stale["expected_account"] = json!("default");
    let (status, body) = harness
        .http(
            Method::POST,
            path,
            Some(&stale),
            crate::common::acceptance::HUMAN,
        )
        .await;
    assert_eq!(status, StatusCode::CONFLICT, "{body}");
    assert_eq!(body["error"]["code"], codes::STALE_VERSION);
    scenario.teardown();
}

/// A disable that lands after a launch passed the login gate, before its process runs, ends that process and holds the worker in a login wait; no turn of it runs on the disabled login.
#[tokio::test]
async fn acceptance_ac07_a_disable_during_a_launch_holds_the_new_process() {
    use fold_core::config::{ANTHROPIC, Runtime};
    use fold_core::turn_waits::WaitReason;
    use fold_daemon::services::agents::accounts::lifecycle::{self, LoginKey};

    let scenario = fail::FailScenario::setup();
    let clock = ManualClock::new();
    let (_accounts, dir) = accounts_with_two(&clock);
    let mut fake = FakeClaude::new("result");
    crate::accounts::host_accounts(&mut fake, &dir, true);
    let harness = lead_running(&fake, WorkerState::Idle).await;
    let key = LoginKey::new(Runtime::Claude, ANTHROPIC, &name("work-a"));
    let (gate_dir, gate_key, now) = (dir.clone(), key.clone(), clock.now());
    fail::cfg_callback("launch_after_login_gate", move || {
        lifecycle::set_state(
            &gate_dir,
            &gate_key,
            fold_core::accounts::LoginState::Disabled,
            now,
        )
        .unwrap();
    })
    .unwrap();
    let (status, body) = choose(&harness, Some("work-a")).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    let lead = fold_core::AgentName::parse(crate::project_pause::LEAD).unwrap();
    let row = fold_store::testing::eventually(crate::common::acceptance::WAIT, async || {
        let row = crate::worker_resume::worker(&harness, crate::project_pause::LEAD).await;
        let held = row
            .wait
            .as_ref()
            .is_some_and(|wait| wait.reason == WaitReason::Login);
        if held && !harness.handle.workers.is_running(&lead) {
            Ok(row)
        } else {
            Err((row.state, row.wait.is_some()))
        }
    })
    .await;
    fail::remove("launch_after_login_gate");
    assert_eq!(row.state, WorkerState::Idle);
    assert_eq!(row.last_error.as_deref(), Some(codes::ACCOUNT_DISABLED));
    for run in fake.runs_of(crate::project_pause::LEAD).iter().skip(1) {
        assert!(
            run.stdin.len() <= 1,
            "the process on the disabled login got no turn beyond its initialize line"
        );
    }
    scenario.teardown();
}
