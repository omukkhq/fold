#![cfg(test)]

use std::path::Path;

use axum::http::{Method, StatusCode};
use fold_core::accounts::{AccountName, LoginState};
use fold_core::config::{ANTHROPIC, Runtime};
use fold_core::turn_waits::WaitReason;
use fold_core::{Clock as _, ManualClock, WorkerState, codes};
use fold_daemon::services::agents::accounts::{self, lifecycle};
use fold_store::testing::eventually;
use serde_json::{Value, json};

use crate::accounts::{
    TOKEN_A, TOKEN_B, accounts_with_two, choose, host_accounts, ran_with, until_started,
};
use crate::common::acceptance::{HUMAN, Harness, WAIT};
use crate::project_pause::{LEAD, lead_running};
use crate::worker_resume::{MAIN, until_state, worker};
use crate::workers_support::FakeClaude;

const USE: &str = "/api/v1/accounts/use?provider=anthropic&account=work-a&runtime=claude";
const APPLY: &str = "/api/v1/accounts/apply";
const VERIFY: &str = "/api/v1/projects/demo/account/verify";

fn work_a() -> lifecycle::LoginKey {
    lifecycle::LoginKey::new(
        Runtime::Claude,
        ANTHROPIC,
        &AccountName::parse("work-a").unwrap(),
    )
}

/// Fails when `text` holds either test token. The values are compared here and never printed.
fn holds_no_token(what: &str, text: &str) {
    assert!(
        !text.contains(TOKEN_A) && !text.contains(TOKEN_B),
        "{what} holds a token"
    );
}

async fn events_hold_no_token(harness: &Harness) {
    for event in harness.events().await {
        holds_no_token(&event.kind, &event.data.to_string());
    }
}

/// A lead that runs on work-a, its project's selection.
async fn lead_on_work_a(fake: &mut FakeClaude, dir: &Path) -> Harness {
    host_accounts(fake, dir, true);
    let harness = lead_running(fake, WorkerState::Idle).await;
    let (status, body) = choose(&harness, Some("work-a")).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    let runs = until_started(fake, LEAD, 2).await;
    assert!(ran_with(&runs[1], Some(TOKEN_A)));
    until_state(&harness, LEAD, WorkerState::Idle).await;
    harness
}

#[tokio::test]
async fn acceptance_ac07_an_emergency_disable_parks_the_agents_and_never_falls_back_to_another_login()
 {
    let clock = ManualClock::new();
    let (_accounts, dir) = accounts_with_two(&clock);
    let mut fake = FakeClaude::new("result");
    let harness = lead_on_work_a(&mut fake, &dir).await;
    let session = worker(&harness, LEAD).await.session_id;

    let (status, used) = harness.socket(Method::GET, USE, None).await;
    assert_eq!(status, StatusCode::OK, "{used}");
    assert_eq!(
        used["uses"],
        json!([{"project": "demo", "running": [LEAD], "waiting": [], "starts": []}])
    );

    lifecycle::set_state(&dir, &work_a(), LoginState::Disabled, clock.now()).unwrap();
    let (status, applied) = harness.socket(Method::POST, APPLY, None).await;
    assert_eq!(status, StatusCode::OK, "{applied}");
    assert_eq!(
        applied["projects"],
        json!([{"project": "demo", "parked": [LEAD], "resumed": []}])
    );
    let row = until_state(&harness, LEAD, WorkerState::Idle).await;
    let wait = row.wait.expect("the lead waits for a login");
    assert_eq!(wait.reason, WaitReason::Login);
    assert_eq!(
        wait.account.as_ref().map(AccountName::as_str),
        Some("work-a")
    );
    assert!(
        !harness.handle.workers.is_running(&row.agent),
        "no process is left"
    );
    let (_, used) = harness.socket(Method::GET, USE, None).await;
    assert_eq!(used["uses"][0]["waiting"], json!([LEAD]));
    let (status, needs) = harness
        .http(Method::GET, "/api/v1/projects/demo/needs-you", None, HUMAN)
        .await;
    assert_eq!(status, StatusCode::OK, "{needs}");
    let item = needs["items"]
        .as_array()
        .unwrap()
        .iter()
        .find(|item| item["kind"] == "login_refused")
        .unwrap_or_else(|| panic!("no login wait in {needs}"));
    assert_eq!(item["agents"], json!([LEAD]));
    assert!(
        item["title"]
            .as_str()
            .unwrap()
            .contains("work-a is disabled"),
        "{item}"
    );
    assert!(
        item["reason"]
            .as_str()
            .unwrap()
            .contains("fld account enable work-a"),
        "{item}"
    );
    holds_no_token("Needs you", &needs.to_string());
    assert_eq!(used["uses"][0]["running"], json!([]));

    // Another apply, a selection of the disabled login and a new selection all keep the lead from any other login.
    let (_, again) = harness.socket(Method::POST, APPLY, None).await;
    assert_eq!(again["projects"], json!([]));
    let (status, refused) = choose(&harness, Some("work-a")).await;
    assert_eq!(
        status,
        StatusCode::OK,
        "the selection in force is no new binding: {refused}"
    );
    assert_eq!(fake.runs_of(LEAD).len(), 2, "no launch after the disable");
    let (status, workers) = harness
        .http(Method::GET, "/api/v1/projects/demo/workers", None, HUMAN)
        .await;
    assert_eq!(status, StatusCode::OK);
    let choice = workers["providers"][0]["choices"]
        .as_array()
        .unwrap()
        .iter()
        .find(|choice| choice["name"] == "work-a")
        .unwrap()
        .clone();
    assert_eq!(choice["usable"], false);
    assert_eq!(choice["logins"][0]["status"]["state"], "disabled");
    assert_eq!(choice["logins"][0]["kind"], "setup_token");
    holds_no_token("the workers view", &workers.to_string());

    // An enable after a new check runs the lead again in its own session, on the same login.
    lifecycle::set_state(&dir, &work_a(), LoginState::Active, clock.now()).unwrap();
    let (_, applied) = harness.socket(Method::POST, APPLY, None).await;
    assert_eq!(applied["projects"][0]["resumed"], json!([LEAD]));
    let runs = until_started(&fake, LEAD, 3).await;
    assert!(
        ran_with(&runs[2], Some(TOKEN_A)),
        "the same login, no other"
    );
    assert_eq!(runs[2].flag("--resume"), Some(session.as_str()));
    for run in &runs {
        assert!(
            ran_with(run, None) || ran_with(run, Some(TOKEN_A)),
            "no run used work-b"
        );
    }
    holds_no_token("the use", &used.to_string());
    holds_no_token("the apply", &applied.to_string());
    events_hold_no_token(&harness).await;
}

#[tokio::test]
async fn acceptance_ac07_a_drained_login_keeps_its_running_agent_and_takes_no_new_selection() {
    let clock = ManualClock::new();
    let (_accounts, dir) = accounts_with_two(&clock);
    let mut fake = FakeClaude::new("result");
    let harness = lead_on_work_a(&mut fake, &dir).await;

    lifecycle::set_state(&dir, &work_a(), LoginState::Draining, clock.now()).unwrap();
    let (_, applied) = harness.socket(Method::POST, APPLY, None).await;
    assert_eq!(applied["projects"], json!([]), "a drain ends no process");
    assert!(
        harness
            .handle
            .workers
            .is_running(&fold_core::AgentName::parse(LEAD).unwrap())
    );

    let (status, body) = choose(&harness, Some("work-b")).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    let runs = until_started(&fake, LEAD, 3).await;
    assert!(ran_with(&runs[2], Some(TOKEN_B)));
    until_state(&harness, LEAD, WorkerState::Idle).await;
    let (status, refused) = choose(&harness, Some("work-a")).await;
    assert_eq!(status, StatusCode::CONFLICT, "{refused}");
    assert_eq!(refused["error"]["code"], codes::ACCOUNT_DRAINING);
    assert!(
        refused["error"]["details"]["hint"]
            .as_str()
            .unwrap()
            .contains("fld account enable work-a"),
        "{refused}"
    );
    let (_, used) = harness.socket(Method::GET, USE, None).await;
    assert_eq!(used["uses"], json!([]), "nothing depends on work-a now");
}

#[tokio::test]
async fn a_new_task_worker_is_refused_on_a_held_login_before_it_takes_a_place() {
    let clock = ManualClock::new();
    let (_accounts, dir) = accounts_with_two(&clock);
    let mut fake = FakeClaude::new("result");
    let mut harness = lead_on_work_a(&mut fake, &dir).await;
    harness
        .call(
            MAIN,
            "create_task",
            json!({"title": "Page", "labels": ["ui"]}),
        )
        .await;
    harness.connect(LEAD).await;
    for (state, code) in [
        (LoginState::Draining, codes::ACCOUNT_DRAINING),
        (LoginState::Disabled, codes::ACCOUNT_DISABLED),
    ] {
        lifecycle::set_state(&dir, &work_a(), state, clock.now()).unwrap();
        let refused = harness
            .refused(
                LEAD,
                "start_worker",
                json!({"role": "task_worker", "tasks": ["T-1"]}),
            )
            .await;
        assert_eq!(refused["code"], code, "{refused}");
        assert!(
            refused["hint"]
                .as_str()
                .unwrap()
                .starts_with("ask a human to run `fld account enable work-a` on the host"),
            "an agent asks a human: {refused}"
        );
        let task = harness.call(MAIN, "get_task", json!({"id": "T-1"})).await;
        assert!(
            task["claim"].is_null(),
            "a refused start gives no claim: {task}"
        );
    }
    let listed = harness.call(MAIN, "list_workers", json!({})).await;
    assert_eq!(
        listed["workers"].as_array().map(Vec::len),
        Some(1),
        "no row holds a place: {listed}"
    );

    let (status, body) = choose(&harness, Some("work-b")).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    let started = harness
        .call(
            LEAD,
            "start_worker",
            json!({"role": "task_worker", "tasks": ["T-1"]}),
        )
        .await;
    let name = started["worker"]["name"].as_str().unwrap().to_owned();
    let runs = until_started(&fake, &name, 1).await;
    assert!(ran_with(&runs[0], Some(TOKEN_B)), "only the selected login");
}

#[tokio::test]
async fn a_disabled_login_takes_no_paid_check_from_settings() {
    let clock = ManualClock::new();
    let (_accounts, dir) = accounts_with_two(&clock);
    let mut fake = FakeClaude::new("result");
    host_accounts(&mut fake, &dir, true);
    let marker = dir.parent().unwrap().join("checked");
    let wrapper = dir.parent().unwrap().join("claude-check");
    std::fs::write(
        &wrapper,
        format!(
            "#!/bin/sh\ntouch {}\nprintf '%s\\n' '{{\"type\":\"result\",\"is_error\":false,\"result\":\"ok\",\"usage\":{{\"input_tokens\":3}}}}'\n",
            marker.display()
        ),
    )
    .unwrap();
    use std::os::unix::fs::PermissionsExt as _;
    std::fs::set_permissions(&wrapper, std::fs::Permissions::from_mode(0o755)).unwrap();
    fake.launcher.claude = wrapper;
    let harness = Harness::start_with_launcher(fake.launcher.clone()).await;
    fold_daemon::services::projects::ensure_human(
        harness.project.registry(),
        harness.project.clock(),
        &fold_core::HumanName::parse(HUMAN).unwrap(),
    )
    .await
    .unwrap();
    lifecycle::set_state(&dir, &work_a(), LoginState::Disabled, clock.now()).unwrap();
    let confirmed = json!({"provider": "anthropic", "account": "work-a", "runtime": "claude", "confirm_paid": true});
    let (status, refused) = harness
        .http(Method::POST, VERIFY, Some(&confirmed), HUMAN)
        .await;
    assert_eq!(status, StatusCode::CONFLICT, "{refused}");
    assert_eq!(refused["error"]["code"], codes::ACCOUNT_DISABLED);
    assert!(
        refused["error"]["details"]["hint"]
            .as_str()
            .unwrap()
            .starts_with("run `fld account enable work-a` on the host"),
        "a person runs the enable: {refused}"
    );
    assert!(!marker.exists(), "no check ran on the disabled login");
    assert_eq!(
        choice_of(&harness, "work-a").await["logins"][0]["status"]["state"],
        "disabled"
    );
}

#[tokio::test]
async fn the_host_login_routes_are_refused_off_the_socket() {
    let clock = ManualClock::new();
    let (_accounts, dir) = accounts_with_two(&clock);
    let mut fake = FakeClaude::new("result");
    host_accounts(&mut fake, &dir, true);
    let harness = Harness::start_with_launcher(fake.launcher.clone()).await;
    for (method, path) in [(Method::GET, USE), (Method::POST, APPLY)] {
        let (status, _) = harness.http(method, path, None, HUMAN).await;
        assert_eq!(status, StatusCode::NOT_FOUND, "{path} over TCP");
    }
}

/// A `claude` for the paid check: `-p` prints the result in `answer`, anything else runs the worker fake.
fn checking_claude(fake: &mut FakeClaude, answer: &str) {
    let dir = fake.launcher.claude.parent().unwrap().to_path_buf();
    let wrapper = dir.join("claude-check");
    let worker = fake.launcher.claude.display().to_string();
    std::fs::write(
        &wrapper,
        format!(
            "#!/bin/sh\nif [ \"$1\" = \"-p\" ]; then printf '%s\\n' '{answer}'; exit 0; fi\nexec {worker} \"$@\"\n"
        ),
    )
    .unwrap();
    use std::os::unix::fs::PermissionsExt as _;
    std::fs::set_permissions(&wrapper, std::fs::Permissions::from_mode(0o755)).unwrap();
    fake.launcher.claude = wrapper;
}

async fn choice_of(harness: &Harness, name: &str) -> Value {
    let (_, workers) = harness
        .http(Method::GET, "/api/v1/projects/demo/workers", None, HUMAN)
        .await;
    workers["providers"][0]["choices"]
        .as_array()
        .unwrap()
        .iter()
        .find(|choice| choice["name"] == name)
        .unwrap()
        .clone()
}

#[tokio::test]
async fn a_login_is_not_verified_until_a_person_confirms_the_paid_check() {
    let clock = ManualClock::new();
    let (_accounts, dir) = accounts_with_two(&clock);
    let mut fake = FakeClaude::new("result");
    host_accounts(&mut fake, &dir, true);
    checking_claude(
        &mut fake,
        r#"{"type":"result","is_error":false,"result":"ok","usage":{"input_tokens":3,"output_tokens":1}}"#,
    );
    let harness = Harness::start_with_launcher(fake.launcher.clone()).await;
    fold_daemon::services::projects::ensure_human(
        harness.project.registry(),
        harness.project.clock(),
        &fold_core::HumanName::parse(HUMAN).unwrap(),
    )
    .await
    .unwrap();
    let before = choice_of(&harness, "work-a").await;
    assert_eq!(before["logins"][0]["status"]["verified_at"], Value::Null);
    assert_eq!(before["logins"][0]["paid_check"], true);

    let body = json!({"provider": "anthropic", "account": "work-a", "runtime": "claude"});
    let (status, refused) = harness.http(Method::POST, VERIFY, Some(&body), HUMAN).await;
    assert_eq!(status, StatusCode::BAD_REQUEST, "{refused}");
    assert_eq!(refused["error"]["code"], codes::PAID_CHECK_UNCONFIRMED);
    assert_eq!(
        choice_of(&harness, "work-a").await["logins"][0]["status"]["verified_at"],
        Value::Null
    );

    let confirmed = json!({"provider": "anthropic", "account": "work-a", "runtime": "claude", "confirm_paid": true});
    let (status, verified) = harness
        .http(Method::POST, VERIFY, Some(&confirmed), HUMAN)
        .await;
    assert_eq!(status, StatusCode::OK, "{verified}");
    assert!(verified["status"]["verified_at"].is_i64(), "{verified}");
    assert_eq!(verified["unchecked"], Value::Null);
    holds_no_token("the verify answer", &verified.to_string());
    let after = choice_of(&harness, "work-a").await;
    assert!(after["logins"][0]["status"]["verified_at"].is_i64());
    assert_eq!(
        choice_of(&harness, "work-b").await["logins"][0]["status"]["verified_at"],
        Value::Null,
        "only the checked login"
    );

    // A new token is a new registration, Not verified again.
    accounts::update(
        &dir,
        &AccountName::parse("work-a").unwrap(),
        &fold_core::accounts::check_token(TOKEN_B).unwrap(),
        clock.now(),
    )
    .unwrap();
    eventually(WAIT, async || {
        let status =
            choice_of(&harness, "work-a").await["logins"][0]["status"]["verified_at"].clone();
        if status.is_null() {
            Ok(())
        } else {
            Err(status)
        }
    })
    .await;
    events_hold_no_token(&harness).await;
}
