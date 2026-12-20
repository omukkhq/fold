#![cfg(test)]

use std::fs::OpenOptions;
use std::io::Write as _;
use std::os::unix::fs::OpenOptionsExt as _;
use std::path::{Path, PathBuf};

use axum::http::{Method, StatusCode};
use fold_core::accounts::AccountName;
use fold_core::{Clock as _, HumanName, ManualClock, WorkerState, codes};
use fold_daemon::services::agents::accounts;
use fold_store::testing::eventually;
use serde_json::{Value, json};
use tempfile::TempDir;

use crate::accounts::{TOKEN_A, accounts_with_two, choose, host_accounts, ran_with, until_started};
use crate::common::acceptance::{HUMAN, Harness, WAIT};
use crate::project_pause::{LEAD, lead_running, until_not_running};
use crate::turn_waits::{fake_with_turn, read_fixture, set_turn};
use crate::worker_resume::{MAIN, TASK_WORKER, task_worker_for, until_state, worker};
use crate::workers_support::{FakeClaude, Run};

pub(crate) fn register_native(dir: &Path, name: &str) -> PathBuf {
    let name = AccountName::parse(name).unwrap();
    let home = accounts::prepare_native(dir, &name).unwrap();
    OpenOptions::new()
        .create_new(true)
        .write(true)
        .mode(0o600)
        .open(home.join(".credentials.json"))
        .unwrap()
        .write_all(b"{}")
        .unwrap();
    accounts::register_native(dir, &name, &home, None, ManualClock::new().now()).unwrap();
    home
}

/// The private launch environment excludes test variables. Give the stand-in its fixture paths inside the executable, without relaxing that boundary.
pub(crate) fn wrap_fake(fake: &mut FakeClaude) {
    let wrapper = fake.launcher.claude.with_file_name("wrapped-claude");
    let mut file = OpenOptions::new()
        .create_new(true)
        .write(true)
        .mode(0o700)
        .open(&wrapper)
        .unwrap();
    writeln!(file, "#!/bin/sh").unwrap();
    for (key, value) in &fake.launcher.env {
        if key.starts_with("FOLD_FAKE_") {
            writeln!(file, "export {key}='{}'", value.replace('\'', "'\\''")).unwrap();
        }
    }
    writeln!(file, r#"exec "${{0%/*}}/claude" "$@""#).unwrap();
    fake.launcher.claude = wrapper;
}

async fn listed(harness: &Harness) -> Value {
    let (status, body) = harness
        .http(Method::GET, "/api/v1/projects/demo/workers", None, HUMAN)
        .await;
    assert_eq!(status, StatusCode::OK);
    body
}

fn entry<'a>(list: &'a Value, agent: &str) -> &'a Value {
    list["workers"]
        .as_array()
        .unwrap()
        .iter()
        .find(|row| row["name"] == agent)
        .unwrap()
}

fn fresh(run: &Run, session: &str, previous: &str) {
    assert!(!run.has("--resume"));
    assert_ne!(session, previous);
    assert_eq!(run.flag("--session-id"), Some(session));
}

fn native(run: &Run, home: &Path, name: &str) {
    assert_eq!(Path::new(&run.env["CLAUDE_CONFIG_DIR"]), home);
    assert_eq!(run.env["FOLD_ACCOUNT"], name);
    assert!(run.has("--strict-mcp-config"));
    assert_eq!(run.flag("--setting-sources"), Some(""));
    assert!(ran_with(run, None));
    assert!(!run.env.contains_key("ANTHROPIC_API_KEY"));
    assert!(!run.env.contains_key("CLAUDE_CODE_USE_BEDROCK"));
}

#[tokio::test]
async fn acceptance_101_a_private_login_changes_the_session_not_the_task_or_claim() {
    let (_host, dir) = accounts_with_two(&ManualClock::new());
    let home = register_native(&dir, "studio");
    let mut fake = FakeClaude::new("result");
    host_accounts(&mut fake, &dir, true);
    fake.launcher.env.extend([
        ("ANTHROPIC_API_KEY".into(), "unused".into()),
        ("CLAUDE_CODE_USE_BEDROCK".into(), "1".into()),
    ]);
    wrap_fake(&mut fake);
    let harness = task_worker_for(&fake, &["Draw the page"], WorkerState::Idle).await;
    fold_daemon::services::projects::ensure_human(
        harness.project.registry(),
        harness.project.clock(),
        &HumanName::parse(HUMAN).unwrap(),
    )
    .await
    .unwrap();
    let work = harness.start_work(TASK_WORKER, "T-1").await;
    work.write(&[("page.txt", "draft")]);
    let before = worker(&harness, TASK_WORKER).await;

    let (status, chosen) = choose(&harness, Some("studio")).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(chosen["account"], "studio");
    assert!(!chosen.to_string().contains(home.to_str().unwrap()));
    let runs = until_started(&fake, TASK_WORKER, 2).await;
    let private = until_state(&harness, TASK_WORKER, WorkerState::Idle).await;
    native(&runs[1], &home, "studio");
    fresh(&runs[1], &private.session_id, &before.session_id);
    assert_eq!(private.tasks, before.tasks);
    let list = listed(&harness).await;
    let row = entry(&list, TASK_WORKER);
    assert_eq!(row["route"]["account"], "studio");
    assert_eq!(row["route"]["native"], true);
    assert_eq!(row["route"]["running"], true);
    assert!(!list.to_string().contains(home.to_str().unwrap()));

    assert_eq!(choose(&harness, Some("work-a")).await.0, StatusCode::OK);
    let runs = until_started(&fake, TASK_WORKER, 3).await;
    let back = until_state(&harness, TASK_WORKER, WorkerState::Idle).await;
    fresh(&runs[2], &back.session_id, &private.session_id);
    assert_ne!(back.session_id, before.session_id);
    assert!(ran_with(&runs[2], Some(TOKEN_A)));
    assert_eq!(
        runs[2].env["CLAUDE_CONFIG_DIR"],
        runs[0].env["CLAUDE_CONFIG_DIR"]
    );
    let list = listed(&harness).await;
    let row = entry(&list, TASK_WORKER);
    assert_eq!(row["tasks"], json!(["T-1"]));
    assert_eq!(
        row["previous_sessions"][1]["session_id"],
        private.session_id
    );
    assert_eq!(row["previous_sessions"][1]["reason"], "account_changed");
    assert_eq!(row["previous_sessions"][1]["account"], "studio");
    let task = harness.call(MAIN, "get_task", json!({"id": "T-1"})).await;
    assert_eq!(task["claim"]["holder"], TASK_WORKER);
    assert_eq!(std::fs::read(work.dir.join("page.txt")).unwrap(), b"draft");
}

#[tokio::test]
async fn acceptance_101_a_native_error_keeps_the_profile_private_and_recovery_clears_the_refusal() {
    let host = TempDir::new().unwrap();
    let dir = host.path().join("accounts");
    let home = register_native(&dir, "studio");
    let (mut fake, turn) = fake_with_turn(&host, &read_fixture("result"));
    host_accounts(&mut fake, &dir, true);
    wrap_fake(&mut fake);
    let harness = lead_running(&fake, WorkerState::Idle).await;
    assert_eq!(choose(&harness, Some("studio")).await.0, StatusCode::OK);
    until_started(&fake, LEAD, 2).await;
    let private = until_state(&harness, LEAD, WorkerState::Idle).await;
    let diagnostic = format!("Invalid API key: {}", home.display());
    set_turn(&turn, &crate::login_waits::login_turn(&diagnostic));
    harness
        .call(
            MAIN,
            "send_message",
            json!({"to":[LEAD],"body":"Read your inbox"}),
        )
        .await;
    let refused = crate::turn_waits::until_idle(&harness, LEAD, |row| row.wait.is_some()).await;
    assert_eq!(refused.wait.unwrap().account.unwrap().as_str(), "studio");
    assert!(
        !refused
            .last_error
            .unwrap()
            .contains(accounts::native_key(&home).unwrap())
    );
    assert!(
        !listed(&harness)
            .await
            .to_string()
            .contains(home.to_str().unwrap())
    );
    set_turn(&turn, &read_fixture("result"));
    crate::turn_waits::advance(&harness, fold_core::turn_waits::LOGIN_LONGEST_WAIT);
    let recovered = crate::turn_waits::until_idle(&harness, LEAD, |row| row.wait.is_none()).await;
    assert_eq!(private.session_id, recovered.session_id);
    assert!(
        fold_store::agents::refused_logins(harness.project.store().read())
            .await
            .unwrap()
            .is_empty()
    );
}

#[tokio::test]
async fn acceptance_101_a_switch_waits_for_the_original_permission_answer() {
    let host = TempDir::new().unwrap();
    let dir = host.path().join("accounts");
    let home = register_native(&dir, "studio");
    let (mut fake, turn) = fake_with_turn(&host, &read_fixture("permission_request"));
    host_accounts(&mut fake, &dir, true);
    wrap_fake(&mut fake);
    let harness = lead_running(&fake, WorkerState::Working).await;
    let question = eventually(WAIT, async || {
        let items = crate::turn_waits::needs_you(&harness).await;
        items
            .iter()
            .find(|item| item["kind"] == "permission" && item["agent"] == LEAD)
            .and_then(|item| item["question"].as_str())
            .map(str::to_owned)
            .ok_or("waiting for permission")
    })
    .await;
    let before = worker(&harness, LEAD).await;
    set_turn(&turn, &read_fixture("result"));
    assert_eq!(choose(&harness, Some("studio")).await.0, StatusCode::OK);
    let list = listed(&harness).await;
    assert_eq!(list["account"]["account"], "studio");
    assert_eq!(entry(&list, LEAD)["route"]["account"], "default");
    assert_eq!(entry(&list, LEAD)["route"]["running"], true);
    assert_eq!(worker(&harness, LEAD).await.pid, before.pid);
    let path = format!("/api/v1/projects/demo/worker-questions/{question}/answer");
    let (status, _) = harness
        .http(
            Method::POST,
            &path,
            Some(&json!({"behavior": "allow"})),
            HUMAN,
        )
        .await;
    assert_eq!(status, StatusCode::OK);
    let runs = until_started(&fake, LEAD, 2).await;
    let after = until_state(&harness, LEAD, WorkerState::Idle).await;
    native(&runs[1], &home, "studio");
    fresh(&runs[1], &after.session_id, &before.session_id);
    let answered = |run: &Run| {
        run.stdin
            .iter()
            .any(|line| line.contains("control_response"))
    };
    assert!(answered(&runs[0]));
    assert!(!answered(&runs[1]));
    let (status, stale) = harness
        .http(
            Method::POST,
            &path,
            Some(&json!({"behavior": "deny"})),
            HUMAN,
        )
        .await;
    assert_eq!(status, StatusCode::CONFLICT);
    assert_eq!(stale["error"]["code"], codes::PERMISSION_QUESTION_CLOSED);
}

#[tokio::test]
async fn acceptance_101_a_paused_switch_survives_restart_and_a_lost_login_never_falls_back() {
    let host = TempDir::new().unwrap();
    let dir = host.path().join("accounts");
    let first = register_native(&dir, "studio");
    let second = register_native(&dir, "field");
    let mut fake = FakeClaude::new("result");
    host_accounts(&mut fake, &dir, true);
    wrap_fake(&mut fake);
    let mut harness = lead_running(&fake, WorkerState::Idle).await;
    assert_eq!(choose(&harness, Some("studio")).await.0, StatusCode::OK);
    let runs = until_started(&fake, LEAD, 2).await;
    native(&runs[1], &first, "studio");
    let before = until_state(&harness, LEAD, WorkerState::Idle).await;
    harness.call(MAIN, "pause_project", json!({})).await;
    until_not_running(&harness, LEAD).await;
    assert_eq!(choose(&harness, Some("field")).await.0, StatusCode::OK);
    harness.stop().await;
    harness.start_again().await;
    let list = listed(&harness).await;
    assert!(list["pause"]["paused_since"].is_i64());
    assert_eq!(list["account"]["account"], "field");
    assert_eq!(fake.runs_of(LEAD).len(), 2);
    let (status, _) = harness
        .http(Method::POST, "/api/v1/projects/demo/resume", None, HUMAN)
        .await;
    assert_eq!(status, StatusCode::OK);
    let runs = until_started(&fake, LEAD, 3).await;
    let after = until_state(&harness, LEAD, WorkerState::Idle).await;
    native(&runs[2], &second, "field");
    fresh(&runs[2], &after.session_id, &before.session_id);

    std::fs::remove_file(second.join(".credentials.json")).unwrap();
    let list = listed(&harness).await;
    assert_eq!(list["account"]["account"], "field");
    assert_eq!(list["account"]["accounts"], json!(["default", "studio"]));
    harness.connect_tagged(MAIN, &["main"]).await;
    harness
        .call(
            MAIN,
            "start_worker",
            json!({"role": "review_lead", "name": "reviews"}),
        )
        .await;
    until_state(&harness, "reviews", WorkerState::Failed).await;
    assert!(fake.runs_of("reviews").is_empty());
    assert_eq!(listed(&harness).await["account"]["account"], "field");
}
