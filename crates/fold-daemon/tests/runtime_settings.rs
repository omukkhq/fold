#![cfg(test)]

use std::fs;
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};

use axum::http::{Method, StatusCode};
use fold_core::config::{ASTRA, Runtime};
use fold_core::{Clock, ManualClock, ProjectConfig, Role, WorkerState, codes};
use fold_daemon::services::agents::accounts::openai;
use serde_json::{Value, json};

use crate::accounts::{accounts_with_two, host_accounts};
use crate::common::acceptance::{HUMAN, Harness};
use crate::project_pause::{LEAD, lead_running};
use crate::worker_resume::worker;
use crate::workers_support::FakeClaude;

const ACCOUNT: &str = "/api/v1/projects/demo/account";
const SETTINGS: &str = "/api/v1/projects/demo/agent-settings";
const WORKERS: &str = "/api/v1/projects/demo/workers";

fn path(harness: &Harness) -> PathBuf {
    Path::new(harness.root()).join(".fold/config.toml")
}

async fn listed(harness: &Harness) -> Value {
    let (status, body) = harness.http(Method::GET, WORKERS, None, HUMAN).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    body
}

fn role<'a>(rows: &'a Value, name: &str) -> &'a Value {
    rows.as_array()
        .unwrap()
        .iter()
        .find(|row| row["role"] == name)
        .unwrap()
}

fn change(role: &str, model: &str) -> Value {
    json!({
        "role": role, "runtime": "claude", "model": model,
        "expected_runtime": "claude", "expected_model": null,
        "expected_account": "default",
    })
}

#[tokio::test]
async fn competing_account_choices_save_once_and_never_switch_the_other_provider() {
    let clock = ManualClock::new();
    let (_accounts, dir) = accounts_with_two(&clock);
    let mut fake = FakeClaude::new("result");
    host_accounts(&mut fake, &dir, true);
    let harness = Harness::start_with_launcher(fake.launcher.clone()).await;
    let config = path(&harness);
    fs::write(&config, "openai_account = \"codex\" # keep\n").unwrap();
    let index = openai::index_path(&dir);
    fs::write(
        &index,
        json!({"accounts": [{
            "name": "codex", "profile": "private-profile", "added_at": clock.now(),
            "identity": "b".repeat(64), "rpc_identity": "c".repeat(64), "key": "a".repeat(32)
        }]})
        .to_string(),
    )
    .unwrap();
    fs::set_permissions(index, fs::Permissions::from_mode(0o600)).unwrap();

    let before = listed(&harness).await;
    assert_eq!(
        before["openai_account"],
        json!({"account":"codex", "accounts":["codex"]})
    );
    assert_eq!(
        before["runtimes"],
        json!([
            {"runtime":"claude", "provider":"anthropic", "requires_model":false, "example_model":null},
            {"runtime":"omp", "provider":"openai", "requires_model":true, "example_model":ASTRA},
        ])
    );
    let select =
        |name| json!({"provider":"anthropic", "account":name, "expected_account":"default"});
    let a = select("work-a");
    let b = select("work-b");
    let (first, second) = tokio::join!(
        harness.http(Method::PUT, ACCOUNT, Some(&a), HUMAN),
        harness.http(Method::PUT, ACCOUNT, Some(&b), HUMAN),
    );
    let (saved, stale) = if first.0 == StatusCode::OK {
        (first, second)
    } else {
        (second, first)
    };
    assert_eq!(saved.0, StatusCode::OK, "{saved:?}");
    assert_eq!(stale.0, StatusCode::CONFLICT, "{stale:?}");
    assert_eq!(stale.1["error"]["code"], codes::STALE_VERSION);
    let after = listed(&harness).await;
    assert_eq!(after["account"], saved.1);
    assert_eq!(before["openai_account"], after["openai_account"]);
    assert!(
        fs::read_to_string(config)
            .unwrap()
            .contains("openai_account = \"codex\" # keep")
    );
    let events: Vec<_> = harness
        .events()
        .await
        .into_iter()
        .filter(|e| e.kind == "workers.account_changed")
        .collect();
    assert_eq!(events.len(), 1);
    assert_eq!(events[0].data["provider"], "anthropic");
    assert_eq!(events[0].data["new"], saved.1["account"]);
}

#[tokio::test]
async fn changed_rows_commit_together_without_moving_an_existing_assignment() {
    let (_accounts, dir) = accounts_with_two(&ManualClock::new());
    let mut fake = FakeClaude::new("result");
    host_accounts(&mut fake, &dir, true);
    let harness = lead_running(&fake, WorkerState::Idle).await;
    let before = worker(&harness, LEAD).await;
    let config = path(&harness);
    let original = "# owner\n[workers]\ntask_worker = 7 # keep\n\n[roles.reviewer]\nmodel = \"opus\" # choice\nidle_minutes = 2\n";
    fs::write(&config, original).unwrap();
    let mut request = json!({
        "roles":[change("area_lead", "haiku"), change("reviewer", "sonnet")],
        "confirm_provider_change":false
    });
    let (status, body) = harness
        .http(Method::PUT, SETTINGS, Some(&request), HUMAN)
        .await;
    assert_eq!(status, StatusCode::CONFLICT, "{body}");
    assert_eq!(body["error"]["code"], codes::STALE_VERSION);
    assert_eq!(fs::read_to_string(&config).unwrap(), original);

    request["roles"][1]["expected_model"] = json!("opus");
    let (status, roles) = harness
        .http(Method::PUT, SETTINGS, Some(&request), HUMAN)
        .await;
    assert_eq!(status, StatusCode::OK, "{roles}");
    assert_eq!(role(&roles, "reviewer")["model"], "sonnet");
    assert_eq!(role(&roles, "area_lead")["model"], "haiku");
    let saved = fs::read_to_string(&config).unwrap();
    assert!(
        saved.starts_with(&original.replace("opus", "sonnet")),
        "{saved}"
    );
    let listed = listed(&harness).await;
    assert_eq!(listed["roles"], roles);
    let lead = &listed["workers"][0];
    assert_eq!(lead["session_id"], before.session_id);
    assert_eq!(lead["planned_runtime"], "claude");
    assert!(lead["planned_model"].is_null());
    assert_eq!(lead["route"]["runtime"], "claude");
    assert_ne!(lead["route"]["model"], "haiku");
    let stale = json!({
        "expected_session":"a-previous-session", "expected_runtime":"claude",
        "expected_model":"haiku", "expected_account":"default",
    });
    let (status, body) = harness
        .http(
            Method::POST,
            &format!("{WORKERS}/{LEAD}/apply-settings"),
            Some(&stale),
            HUMAN,
        )
        .await;
    assert_eq!(status, StatusCode::CONFLICT, "{body}");
    assert_eq!(body["error"]["code"], codes::WORKER_BUSY);
    assert_eq!(worker(&harness, LEAD).await.session_id, before.session_id);
    assert_eq!(fake.runs_of(LEAD).len(), 1);

    request["roles"][0]["expected_model"] = json!("haiku");
    request["roles"][1]["expected_model"] = json!("sonnet");
    let (status, body) = harness
        .http(Method::PUT, SETTINGS, Some(&request), HUMAN)
        .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(fs::read_to_string(config).unwrap(), saved);
    let events: Vec<_> = harness
        .events()
        .await
        .into_iter()
        .filter(|e| e.kind == "workers.roles_changed")
        .collect();
    assert_eq!(events.len(), 1);
    assert_eq!(events[0].actor, "human:ana");
    assert_eq!(events[0].data["roles"][1]["old"]["model"], "opus");
    assert_eq!(events[0].data["roles"][1]["new"]["model"], "sonnet");

    let mut confirmed = stale;
    confirmed["expected_session"] = json!(before.session_id);
    let apply = format!("{WORKERS}/{LEAD}/apply-settings");
    let (status, body) = harness
        .http(Method::POST, &apply, Some(&confirmed), HUMAN)
        .await;
    assert_eq!(status, StatusCode::NO_CONTENT, "{body}");
    let runs = crate::accounts::until_started(&fake, LEAD, 2).await;
    assert!(runs[1].has("--resume"));
    assert_eq!(runs[1].flag("--model"), Some("haiku"));
    let after = worker(&harness, LEAD).await;
    assert_eq!(after.id, before.id);
    assert_eq!(after.session_id, before.session_id);
    assert_eq!(after.planned_model.as_deref(), Some("haiku"));
    let (status, _) = harness
        .http(Method::POST, &apply, Some(&confirmed), HUMAN)
        .await;
    assert_eq!(status, StatusCode::NO_CONTENT);
    assert_eq!(worker(&harness, LEAD).await.pid, after.pid);
}

#[tokio::test]
async fn a_provider_change_requires_consent_a_supported_role_and_the_selected_login() {
    let (_accounts, dir) = accounts_with_two(&ManualClock::new());
    let mut fake = FakeClaude::new("result");
    host_accounts(&mut fake, &dir, true);
    let harness = Harness::start_with_launcher(fake.launcher.clone()).await;
    let config = path(&harness);
    let original =
        "openai_account = \"unregistered\"\n[roles.reviewer]\nmcp = [\"fold\", \"draw\"]\n";
    fs::write(&config, original).unwrap();
    let view = listed(&harness).await;
    assert!(role(&view["roles"], "reviewer")["omp_blocked"].is_string());
    assert_eq!(
        view["openai_account"],
        json!({"account":"unregistered", "accounts":[]})
    );
    let openai = json!({
        "role":"reviewer", "runtime":"omp", "model":ASTRA,
        "expected_runtime":"claude", "expected_model":null, "expected_account":"unregistered"
    });
    let mut request = json!({"roles":[openai], "confirm_provider_change":false});
    let refused = async |request: &Value, want: &str| {
        let (_, body) = harness
            .http(Method::PUT, SETTINGS, Some(request), HUMAN)
            .await;
        assert_eq!(body["error"]["code"], want, "{body}");
    };
    refused(&request, codes::INVALID_REQUEST).await;
    let mut missing_guard = change("task_worker", "sonnet");
    missing_guard
        .as_object_mut()
        .unwrap()
        .remove("expected_model");
    refused(
        &json!({"roles":[missing_guard], "confirm_provider_change":false}),
        codes::INVALID_REQUEST,
    )
    .await;
    request["confirm_provider_change"] = json!(true);
    refused(&request, codes::INVALID_CONFIG).await;
    request["roles"][0]["role"] = json!("task_worker");
    refused(&request, codes::INVALID_CONFIG).await;
    request["roles"][0]["role"] = json!("reviewer");
    request["roles"][0]["expected_account"] = json!("elsewhere");
    refused(&request, codes::STALE_VERSION).await;
    assert_eq!(fs::read_to_string(&config).unwrap(), original);
    fs::write(&config, "openai_account = \"unregistered\"\n").unwrap();
    request["roles"][0]
        .as_object_mut()
        .unwrap()
        .remove("expected_account");
    refused(&request, codes::INVALID_REQUEST).await;
    request["roles"][0]["expected_account"] = json!("unregistered");
    refused(&request, codes::ACCOUNT_NOT_FOUND).await;
    fs::write(&config, "").unwrap();
    request["roles"][0]["expected_account"] = json!("");
    refused(&request, codes::INVALID_CONFIG).await;
    for name in ["default", "system-default", "sk-test"] {
        let select = json!({"provider":"openai", "account":name});
        let (status, body) = harness
            .http(Method::PUT, ACCOUNT, Some(&select), HUMAN)
            .await;
        assert_eq!(status, StatusCode::BAD_REQUEST, "{body}");
        assert_eq!(body["error"]["code"], codes::INVALID_ACCOUNT_NAME);
    }
    let select = json!({"provider":"openai", "account":"work-a"});
    let (status, body) = harness
        .http(Method::PUT, ACCOUNT, Some(&select), HUMAN)
        .await;
    assert_eq!(status, StatusCode::NOT_FOUND, "{body}");
    assert_eq!(body["error"]["code"], codes::ACCOUNT_NOT_FOUND);
    assert_eq!(fs::read_to_string(config).unwrap(), "");
    assert!(!harness.events().await.iter().any(|e| matches!(
        e.kind.as_str(),
        "workers.roles_changed" | "workers.account_changed"
    )));
}

#[tokio::test]
async fn a_missing_openai_login_does_not_prevent_a_confirmed_return_to_claude() {
    let (_accounts, dir) = accounts_with_two(&ManualClock::new());
    let mut fake = FakeClaude::new("result");
    host_accounts(&mut fake, &dir, true);
    let harness = Harness::start_with_launcher(fake.launcher.clone()).await;
    let config = path(&harness);
    fs::write(&config, format!("account = \"work-a\"\nopenai_account = \"gone\"\nroles = {{ reviewer = {{ runtime = \"omp\", model = \"{ASTRA}\", idle_minutes = 3 }} }} # keep\n")).unwrap();
    let clear = json!({"provider":"openai", "account":null, "expected_account":"gone"});
    let (status, body) = harness
        .http(Method::PUT, ACCOUNT, Some(&clear), HUMAN)
        .await;
    assert_eq!(status, StatusCode::CONFLICT, "{body}");
    assert_eq!(body["error"]["code"], codes::ACCOUNT_IN_USE);
    let mut change = json!({"roles":[{
        "role":"reviewer", "runtime":"claude", "model":null,
        "expected_runtime":"omp", "expected_model":ASTRA, "expected_account":null
    }], "confirm_provider_change":true});
    let (status, body) = harness
        .http(Method::PUT, SETTINGS, Some(&change), HUMAN)
        .await;
    assert_eq!(status, StatusCode::BAD_REQUEST, "{body}");
    assert_eq!(body["error"]["code"], codes::INVALID_REQUEST);
    change["roles"][0]["expected_account"] = json!("work-a");
    let (status, roles) = harness
        .http(Method::PUT, SETTINGS, Some(&change), HUMAN)
        .await;
    assert_eq!(status, StatusCode::OK, "{roles}");
    assert_eq!(role(&roles, "reviewer")["runtime"], "claude");
    let (status, body) = harness
        .http(Method::PUT, ACCOUNT, Some(&clear), HUMAN)
        .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body, json!({"account":null, "accounts":[]}));
    let text = fs::read_to_string(config).unwrap();
    assert!(text.contains("# keep"));
    let config = ProjectConfig::from_toml(&text).unwrap();
    assert_eq!(config.account.unwrap().as_str(), "work-a");
    assert!(config.openai_account.is_none());
    let reviewer = &config.roles[Role::Reviewer.as_str()];
    assert_eq!(reviewer.runtime, Some(Runtime::Claude));
    assert_eq!(reviewer.idle_minutes, Some(3));
    assert_eq!(reviewer.model, None);
    let events = harness.events().await;
    let cleared = events
        .iter()
        .find(|e| e.kind == "workers.account_changed")
        .unwrap();
    assert_eq!(
        cleared.data,
        json!({"provider":"openai", "old":"gone", "new":null})
    );
}
