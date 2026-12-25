#![cfg(test)]

use std::fs;
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};

use axum::http::{Method, StatusCode};
use fold_core::config::Runtime;
use fold_core::{Clock, ManualClock, ProjectConfig, Role, WorkerState, codes};
use fold_daemon::services::agents::accounts::omp;
use serde_json::{Value, json};

use crate::accounts::{accounts_with_two, host_accounts};
use crate::common::acceptance::{HUMAN, Harness};
use crate::project_pause::{LEAD, lead_running};
use crate::worker_resume::worker;
use crate::workers_support::FakeClaude;

const ACCOUNT: &str = "/api/v1/projects/demo/account";
const SETTINGS: &str = "/api/v1/projects/demo/agent-settings";
const WORKERS: &str = "/api/v1/projects/demo/workers";
const ASTRA: &str = "openai-codex/gpt-6.3-astra";

/// Registers omp logins in the host index without any omp process: `(name, provider, profile)`.
fn omp_logins(dir: &Path, now: fold_core::Timestamp, logins: &[(&str, &str, &str)]) {
    let index = omp::index_path(dir);
    let accounts: Vec<Value> = logins
        .iter()
        .enumerate()
        .map(|(at, (name, provider, profile))| {
            let digit = char::from(b'a' + u8::try_from(at).unwrap());
            json!({
                "name": name, "provider": provider, "profile": profile, "added_at": now,
                "identity": "b".repeat(64), "rpc_identity": digit.to_string().repeat(64),
                "key": digit.to_string().repeat(32)
            })
        })
        .collect();
    fs::write(&index, json!({ "accounts": accounts }).to_string()).unwrap();
    fs::set_permissions(index, fs::Permissions::from_mode(0o600)).unwrap();
}

fn provider<'a>(view: &'a Value, name: &str) -> &'a Value {
    view["providers"]
        .as_array()
        .unwrap()
        .iter()
        .find(|entry| entry["provider"] == name)
        .unwrap_or_else(|| panic!("no {name} in {view}"))
}

fn path(harness: &Harness) -> PathBuf {
    Path::new(harness.root()).join(".fold/config.toml")
}

async fn listed(harness: &Harness) -> Value {
    let (status, mut body) = harness.http(Method::GET, WORKERS, None, HUMAN).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    without_logins(&mut body);
    body
}

/// Drops the login states of each account choice, which the login lifecycle tests cover, so these cases compare the selections alone.
fn without_logins(value: &mut Value) {
    match value {
        Value::Object(map) => {
            if map.contains_key("usable") {
                map.remove("logins");
            }
            map.values_mut().for_each(without_logins);
        }
        Value::Array(items) => items.iter_mut().for_each(without_logins),
        _ => {}
    }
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
        "role": role, "runtime": "claude", "model": model, "effort": null,
        "expected_runtime": "claude", "expected_model": null, "expected_effort": null,
        "expected_account": "default",
    })
}

#[tokio::test]
async fn each_role_offers_the_runtimes_that_fold_supports_for_it() {
    let (_accounts, dir) = accounts_with_two(&ManualClock::new());
    let mut fake = FakeClaude::new("result");
    host_accounts(&mut fake, &dir, true);
    let harness = Harness::start_with_launcher(fake.launcher.clone()).await;
    let want = |rows: &Value| {
        for role_of in Role::ALL {
            let choices: Vec<Value> = Runtime::ALL
                .into_iter()
                .filter(|runtime| runtime.supports(role_of))
                .map(|runtime| json!(runtime.as_str()))
                .collect();
            assert_eq!(
                role(rows, role_of.as_str())["runtime_choices"],
                Value::Array(choices),
                "{role_of}"
            );
        }
    };
    let view = listed(&harness).await;
    want(&view["roles"]);
    let (status, saved) = harness
        .http(
            Method::PUT,
            SETTINGS,
            Some(&json!({"roles": [change("task_worker", "sonnet")], "confirm_provider_change": false})),
            HUMAN,
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{saved}");
    want(&saved);
}

#[tokio::test]
async fn competing_account_choices_save_once_and_never_switch_the_other_provider() {
    let clock = ManualClock::new();
    let (_accounts, dir) = accounts_with_two(&clock);
    let mut fake = FakeClaude::new("result");
    host_accounts(&mut fake, &dir, true);
    let harness = Harness::start_with_launcher(fake.launcher.clone()).await;
    let config = path(&harness);
    fs::write(&config, "[accounts]\nopenai-codex = \"codex\" # keep\n").unwrap();
    omp_logins(
        &dir,
        clock.now(),
        &[("codex", "openai-codex", "private-profile")],
    );

    let before = listed(&harness).await;
    assert_eq!(
        *provider(&before, "openai-codex"),
        json!({"provider":"openai-codex", "account":"codex", "runtimes":[], "choices":[
            {"name":"default", "runtimes":[], "usable":true},
            {"name":"codex", "runtimes":["omp"], "usable":true},
        ], "accounts":["default", "codex"]})
    );
    assert_eq!(
        provider(&before, "anthropic")["runtimes"],
        json!(["claude"])
    );
    assert_eq!(
        before["runtimes"],
        json!([
            {"runtime":"claude", "provider":"anthropic", "requires_model":false,
             "efforts":["low", "medium", "high", "xhigh", "max"]},
            {"runtime":"omp", "provider":null, "requires_model":true,
             "efforts":["minimal", "low", "medium", "high", "xhigh", "max"]},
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
    let (mut saved, stale) = if first.0 == StatusCode::OK {
        (first, second)
    } else {
        (second, first)
    };
    without_logins(&mut saved.1);
    assert_eq!(saved.0, StatusCode::OK, "{saved:?}");
    assert_eq!(stale.0, StatusCode::CONFLICT, "{stale:?}");
    assert_eq!(stale.1["error"]["code"], codes::STALE_VERSION);
    let after = listed(&harness).await;
    assert_eq!(provider(&after, "anthropic"), &saved.1);
    assert_eq!(after["account"]["account"], saved.1["account"]);
    assert_eq!(
        provider(&before, "openai-codex"),
        provider(&after, "openai-codex")
    );
    assert!(
        fs::read_to_string(config)
            .unwrap()
            .contains("openai-codex = \"codex\" # keep")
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
async fn a_stopped_assignment_takes_the_role_settings_for_its_next_start_and_stays_stopped() {
    let (_accounts, dir) = accounts_with_two(&ManualClock::new());
    let mut fake = FakeClaude::new("result");
    host_accounts(&mut fake, &dir, true);
    let harness = lead_running(&fake, WorkerState::Idle).await;
    let (status, body) = harness
        .http(Method::POST, &format!("{WORKERS}/{LEAD}/stop"), None, HUMAN)
        .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    let stopped = crate::worker_resume::until_state(&harness, LEAD, WorkerState::Stopped).await;
    let request = json!({"roles":[change("area_lead", "haiku")], "confirm_provider_change":false});
    let (status, body) = harness
        .http(Method::PUT, SETTINGS, Some(&request), HUMAN)
        .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(
        worker(&harness, LEAD).await.planned_model,
        None,
        "no silent move"
    );

    let apply = format!("{WORKERS}/{LEAD}/apply-settings");
    let confirmed = json!({
        "expected_session": stopped.session_id, "expected_runtime":"claude",
        "expected_model":"haiku", "expected_account":"default",
    });
    let (status, body) = harness
        .http(Method::POST, &apply, Some(&confirmed), HUMAN)
        .await;
    assert_eq!(status, StatusCode::NO_CONTENT, "{body}");
    let row = worker(&harness, LEAD).await;
    assert_eq!(row.state, WorkerState::Stopped, "it stays stopped");
    assert_eq!(row.planned_model.as_deref(), Some("haiku"));
    assert_eq!(row.session_id, stopped.session_id);
    assert_eq!(fake.runs_of(LEAD).len(), 1, "nothing started");
    let planned: Vec<_> = harness
        .events()
        .await
        .into_iter()
        .filter(|e| e.kind == "worker.route_planned")
        .collect();
    assert_eq!(planned.len(), 1);
    assert_eq!(planned[0].actor, "human:ana");
    assert_eq!(
        planned[0].data,
        json!({"agent": LEAD, "role": "area_lead",
            "old": {"runtime": "claude", "model": null},
            "new": {"runtime": "claude", "model": "haiku"}})
    );
    // A confirmation sent again finds the settings in place.
    let (status, _) = harness
        .http(Method::POST, &apply, Some(&confirmed), HUMAN)
        .await;
    assert_eq!(status, StatusCode::NO_CONTENT);
    assert_eq!(
        harness
            .events()
            .await
            .iter()
            .filter(|e| e.kind == "worker.route_planned")
            .count(),
        1
    );
}

#[tokio::test]
async fn an_idle_assignment_in_a_paused_project_refuses_the_role_settings_and_keeps_its_route() {
    let (_accounts, dir) = accounts_with_two(&ManualClock::new());
    let mut fake = FakeClaude::new("result");
    host_accounts(&mut fake, &dir, true);
    let harness = lead_running(&fake, WorkerState::Idle).await;
    let (status, body) = harness
        .http(Method::POST, "/api/v1/projects/demo/pause", None, HUMAN)
        .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    crate::project_pause::until_not_running(&harness, LEAD).await;
    let paused = worker(&harness, LEAD).await;
    assert_eq!(paused.state, WorkerState::Idle, "a pause keeps the row");
    let request = json!({"roles":[change("area_lead", "haiku")], "confirm_provider_change":false});
    let (status, body) = harness
        .http(Method::PUT, SETTINGS, Some(&request), HUMAN)
        .await;
    assert_eq!(status, StatusCode::OK, "{body}");

    // The resume would start it without a hand-off note, so no move is pinned to it.
    let confirmed = json!({
        "expected_session": paused.session_id, "expected_runtime":"claude",
        "expected_model":"haiku", "expected_account":"default",
    });
    let (status, body) = harness
        .http(
            Method::POST,
            &format!("{WORKERS}/{LEAD}/apply-settings"),
            Some(&confirmed),
            HUMAN,
        )
        .await;
    assert_eq!(status, StatusCode::CONFLICT, "{body}");
    assert_eq!(body["error"]["code"], codes::WORKER_BUSY);
    let row = worker(&harness, LEAD).await;
    assert_eq!(row.planned_model, None);
    assert_eq!(row.session_id, paused.session_id);
    assert!(
        harness
            .events()
            .await
            .iter()
            .all(|e| e.kind != "worker.route_planned")
    );
}

#[tokio::test]
async fn a_provider_change_requires_consent_a_supported_role_and_the_selected_login() {
    let (_accounts, dir) = accounts_with_two(&ManualClock::new());
    let mut fake = FakeClaude::new("result");
    host_accounts(&mut fake, &dir, true);
    let harness = Harness::start_with_launcher(fake.launcher.clone()).await;
    let config = path(&harness);
    let original = "[accounts]\nopenai-codex = \"unregistered\"\n[roles.reviewer]\nmcp = [\"fold\", \"draw\"]\n";
    fs::write(&config, original).unwrap();
    let view = listed(&harness).await;
    assert!(role(&view["roles"], "reviewer")["omp_blocked"].is_string());
    assert_eq!(
        provider(&view, "openai-codex")["choices"],
        json!([{"name":"default", "runtimes":[], "usable":true}])
    );
    assert_eq!(provider(&view, "openai-codex")["account"], "unregistered");
    let openai = json!({
        "role":"reviewer", "runtime":"omp", "model":ASTRA, "effort":null,
        "expected_runtime":"claude", "expected_model":null, "expected_effort":null, "expected_account":"unregistered"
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
    // The person's own main session takes no role settings at all; only the supervised main runs on omp.
    request["roles"][0]["role"] = json!("main");
    refused(&request, codes::MAIN_NOT_SUPERVISED).await;
    request["roles"][0]["role"] = json!("reviewer");
    request["roles"][0]["expected_account"] = json!("elsewhere");
    refused(&request, codes::STALE_VERSION).await;
    assert_eq!(fs::read_to_string(&config).unwrap(), original);
    fs::write(&config, "[accounts]\nopenai-codex = \"unregistered\"\n").unwrap();
    request["roles"][0]
        .as_object_mut()
        .unwrap()
        .remove("expected_account");
    refused(&request, codes::INVALID_REQUEST).await;
    request["roles"][0]["expected_account"] = json!("unregistered");
    refused(&request, codes::ACCOUNT_NOT_FOUND).await;
    fs::write(&config, "").unwrap();
    for (select, status, code) in [
        (
            json!({"provider":"openai-codex", "account":"sk-test"}),
            StatusCode::BAD_REQUEST,
            codes::INVALID_ACCOUNT_NAME,
        ),
        (
            json!({"provider":"Open AI", "account":"work-a"}),
            StatusCode::BAD_REQUEST,
            codes::INVALID_REQUEST,
        ),
    ] {
        let (got, body) = harness
            .http(Method::PUT, ACCOUNT, Some(&select), HUMAN)
            .await;
        assert_eq!(got, status, "{body}");
        assert_eq!(body["error"]["code"], code);
    }
    // A Claude Code login is no login of another provider.
    let select = json!({"provider":"openai-codex", "account":"work-a"});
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
async fn a_missing_omp_login_does_not_prevent_a_confirmed_return_to_claude() {
    let (_accounts, dir) = accounts_with_two(&ManualClock::new());
    let mut fake = FakeClaude::new("result");
    host_accounts(&mut fake, &dir, true);
    let harness = Harness::start_with_launcher(fake.launcher.clone()).await;
    let config = path(&harness);
    fs::write(&config, format!("account = \"work-a\"\nroles = {{ reviewer = {{ runtime = \"omp\", model = \"{ASTRA}\", idle_minutes = 3 }} }} # keep\n[accounts]\nopenai-codex = \"gone\"\n")).unwrap();
    let mut change = json!({"roles":[{
        "role":"reviewer", "runtime":"claude", "model":null, "effort":null,
        "expected_runtime":"omp", "expected_model":ASTRA, "expected_effort":null, "expected_account":null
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
    // No role uses the provider any more, so its own login needs no check.
    let clear = json!({"provider":"openai-codex", "account":null, "expected_account":"gone"});
    let (status, body) = harness
        .http(Method::PUT, ACCOUNT, Some(&clear), HUMAN)
        .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    let mut body = body;
    without_logins(&mut body);
    let switch = body.as_object_mut().unwrap().remove("switch").unwrap();
    assert_eq!(
        body,
        json!({"provider":"openai-codex", "account":"default", "runtimes":[],
               "choices":[{"name":"default", "runtimes":[], "usable":true}],
               "accounts":["default"]})
    );
    assert_eq!(switch["previous"], "gone");
    assert_eq!(switch["result"], "applied", "no agent uses the provider");
    assert_eq!(switch["agents"], json!([]));
    let text = fs::read_to_string(config).unwrap();
    assert!(text.contains("# keep"));
    assert!(!text.contains("[accounts]"), "{text}");
    let config = ProjectConfig::from_toml(&text).unwrap();
    assert_eq!(config.account.unwrap().as_str(), "work-a");
    assert!(config.accounts.is_empty());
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
        json!({"provider":"openai-codex", "old":"gone", "new":"default"})
    );
}

#[tokio::test]
async fn a_login_of_the_other_harness_is_refused_and_never_borrowed() {
    let clock = ManualClock::new();
    let (_accounts, dir) = accounts_with_two(&clock);
    let mut fake = FakeClaude::new("result");
    host_accounts(&mut fake, &dir, true);
    let harness = Harness::start_with_launcher(fake.launcher.clone()).await;
    let config = path(&harness);
    omp_logins(&dir, clock.now(), &[("omp-a", "anthropic", "fold-omp-a")]);
    let view = listed(&harness).await;
    let anthropic = provider(&view, "anthropic");
    assert!(
        anthropic["choices"]
            .as_array()
            .unwrap()
            .contains(&json!({"name":"omp-a", "runtimes":["omp"], "usable":false})),
        "{anthropic}"
    );
    assert!(
        anthropic["choices"]
            .as_array()
            .unwrap()
            .contains(&json!({"name":"work-a", "runtimes":["claude"], "usable":true})),
        "{anthropic}"
    );
    // Every Claude Code role uses Anthropic, and Claude Code cannot run on an omp login.
    let select = json!({"provider":"anthropic", "account":"omp-a", "expected_account":"default"});
    let (status, body) = harness
        .http(Method::PUT, ACCOUNT, Some(&select), HUMAN)
        .await;
    assert_eq!(status, StatusCode::CONFLICT, "{body}");
    assert_eq!(body["error"]["code"], codes::ACCOUNT_RUNTIME_MISMATCH);
    assert!(
        body["error"]["details"]["hint"]
            .as_str()
            .unwrap()
            .contains("Settings → Accounts"),
        "{body}"
    );
    // An omp reviewer on Anthropic cannot run on a Claude Code login either.
    fs::write(
        &config,
        "[roles.reviewer]\nruntime = \"omp\"\nmodel = \"anthropic/claude-opus-5-5\"\n",
    )
    .unwrap();
    let select = json!({"provider":"anthropic", "account":"work-a", "expected_account":"default"});
    let (status, body) = harness
        .http(Method::PUT, ACCOUNT, Some(&select), HUMAN)
        .await;
    assert_eq!(status, StatusCode::CONFLICT, "{body}");
    assert_eq!(body["error"]["code"], codes::ACCOUNT_RUNTIME_MISMATCH);
    assert_eq!(body["error"]["details"]["runtime"], "omp");
    let view = listed(&harness).await;
    assert_eq!(
        provider(&view, "anthropic")["runtimes"],
        json!(["claude", "omp"])
    );
    assert!(
        !harness
            .events()
            .await
            .iter()
            .any(|e| e.kind == "workers.account_changed")
    );
}

#[tokio::test]
async fn one_anthropic_account_holds_a_login_of_each_harness_and_each_role_needs_its_own() {
    let clock = ManualClock::new();
    let (_accounts, dir) = accounts_with_two(&clock);
    let mut fake = FakeClaude::new("result");
    host_accounts(&mut fake, &dir, true);
    let harness = Harness::start_with_launcher(fake.launcher.clone()).await;
    let config = path(&harness);
    omp_logins(&dir, clock.now(), &[("work-a", "anthropic", "fold-work-a")]);
    let view = listed(&harness).await;
    let anthropic = provider(&view, "anthropic");
    let choices = anthropic["choices"].as_array().unwrap();
    assert!(
        choices.contains(&json!({"name":"work-a", "runtimes":["claude", "omp"], "usable":true})),
        "{anthropic}"
    );
    assert_eq!(
        choices.iter().filter(|c| c["name"] == "work-a").count(),
        1,
        "one choice per account: {anthropic}"
    );
    // Once a reviewer runs omp on Anthropic, only an account with an omp login serves every role.
    fs::write(
        &config,
        "[roles.reviewer]\nruntime = \"omp\"\nmodel = \"anthropic/claude-opus-5-5\"\n",
    )
    .unwrap();
    let view = listed(&harness).await;
    let anthropic = provider(&view, "anthropic");
    assert!(
        anthropic["choices"]
            .as_array()
            .unwrap()
            .contains(&json!({"name":"work-b", "runtimes":["claude"], "usable":false})),
        "{anthropic}"
    );
    assert_eq!(anthropic["accounts"], json!(["default", "work-a"]));
    let select = json!({"provider":"anthropic", "account":"work-b", "expected_account":"default"});
    let (status, body) = harness
        .http(Method::PUT, ACCOUNT, Some(&select), HUMAN)
        .await;
    assert_eq!(status, StatusCode::CONFLICT, "{body}");
    assert_eq!(body["error"]["code"], codes::ACCOUNT_RUNTIME_MISMATCH);
    // A person takes the step itself.
    assert_eq!(
        body["error"]["details"]["hint"],
        "add an omp login to work-b (`fld account login work-b --provider anthropic --runtime omp` on the host) or select default (omp's own login) in Settings → Accounts"
    );
}

#[tokio::test]
async fn an_omp_login_added_to_the_account_leaves_its_claude_code_worker_in_its_process() {
    use crate::accounts::{TOKEN_A, choose, ran_with, until_started};
    use crate::worker_resume::{MAIN, until_state};

    let clock = ManualClock::new();
    let (_accounts, dir) = accounts_with_two(&clock);
    let mut fake = FakeClaude::new("result");
    host_accounts(&mut fake, &dir, true);
    let harness = lead_running(&fake, WorkerState::Idle).await;
    assert_eq!(choose(&harness, Some("work-a")).await.0, StatusCode::OK);
    until_started(&fake, LEAD, 2).await;
    until_state(&harness, LEAD, WorkerState::Idle).await;
    omp_logins(&dir, clock.now(), &[("work-a", "anthropic", "fold-work-a")]);
    harness
        .call(
            MAIN,
            "send_message",
            json!({"to": [LEAD], "body": "look at T-1"}),
        )
        .await;
    let runs = crate::turn_waits::until_turns(&fake, LEAD, "look at T-1", 1).await;
    assert_eq!(runs.len(), 2, "the Claude Code login did not change");
    assert!(ran_with(&runs[1], Some(TOKEN_A)));
    assert!(
        runs[1]
            .stdin
            .iter()
            .any(|line| line.contains("look at T-1"))
    );
}

#[tokio::test]
async fn a_broken_omp_index_never_stops_a_claude_code_worker_on_a_named_account() {
    use crate::accounts::{TOKEN_A, choose, ran_with, until_started};
    use crate::worker_resume::{MAIN, until_state};

    let clock = ManualClock::new();
    let (_accounts, dir) = accounts_with_two(&clock);
    let mut fake = FakeClaude::new("result");
    host_accounts(&mut fake, &dir, true);
    let harness = lead_running(&fake, WorkerState::Idle).await;
    assert_eq!(choose(&harness, Some("work-a")).await.0, StatusCode::OK);
    until_started(&fake, LEAD, 2).await;
    until_state(&harness, LEAD, WorkerState::Idle).await;
    omp_logins(&dir, clock.now(), &[("work-a", "anthropic", "fold-work-a")]);
    // fold refuses to read an index that other users can read.
    fs::set_permissions(omp::index_path(&dir), fs::Permissions::from_mode(0o644)).unwrap();
    harness
        .call(
            MAIN,
            "send_message",
            json!({"to": [LEAD], "body": "look at T-1"}),
        )
        .await;
    let runs = crate::turn_waits::until_turns(&fake, LEAD, "look at T-1", 1).await;
    assert_eq!(runs.len(), 2);
    assert!(ran_with(&runs[1], Some(TOKEN_A)));
    // A Claude Code selection does not read the omp index either.
    let select = json!({"provider":"anthropic", "account":"work-b", "expected_account":"work-a"});
    let (status, body) = harness
        .http(Method::PUT, ACCOUNT, Some(&select), HUMAN)
        .await;
    assert_eq!(status, StatusCode::OK, "{body}");
}

#[tokio::test]
async fn a_claude_code_role_never_starts_on_an_account_that_has_only_an_omp_login() {
    use crate::worker_resume::{MAIN, until_state};

    let clock = ManualClock::new();
    let (_accounts, dir) = accounts_with_two(&clock);
    let mut fake = FakeClaude::new("result");
    host_accounts(&mut fake, &dir, true);
    let mut harness = Harness::start_with_launcher(fake.launcher.clone()).await;
    harness.make_main(MAIN).await;
    harness
        .call(MAIN, "create_label", json!({"name": "ui", "color": "sage"}))
        .await;
    harness
        .call(MAIN, "define_area", json!({"name": "web", "label": "ui"}))
        .await;
    let task = harness
        .call(
            MAIN,
            "create_task",
            json!({"title": "Draw the page", "labels": ["ui"]}),
        )
        .await["id"]
        .clone();
    harness
        .call(
            MAIN,
            "start_worker",
            json!({"role": "area_lead", "area": "web"}),
        )
        .await;
    until_state(&harness, LEAD, WorkerState::Idle).await;
    harness.connect(LEAD).await;
    omp_logins(&dir, clock.now(), &[("omp-a", "anthropic", "fold-omp-a")]);
    // Settings would refuse this selection; a hand edit of the file bypasses it.
    fs::write(path(&harness), "account = \"omp-a\"\n").unwrap();
    let step = "add a Claude Code login to omp-a (`fld account login omp-a` on the host) or select default (Claude Code's own login) in Settings → Accounts";
    // A person takes the step itself.
    let (status, body) = harness
        .http(
            Method::POST,
            WORKERS,
            Some(&json!({"role": "review_lead", "name": "reviews"})),
            HUMAN,
        )
        .await;
    assert_eq!(status, StatusCode::CONFLICT, "{body}");
    assert_eq!(body["error"]["code"], codes::ACCOUNT_RUNTIME_MISMATCH);
    assert_eq!(body["error"]["details"]["hint"], step);
    // The main agent and an area lead ask a person to take it.
    let asks = format!("ask a human to {step}");
    let refused = harness
        .refused(
            MAIN,
            "start_worker",
            json!({"role": "review_lead", "name": "reviews"}),
        )
        .await;
    assert_eq!(refused["code"], codes::ACCOUNT_RUNTIME_MISMATCH);
    assert_eq!(refused["hint"], asks);
    let refused = harness
        .refused(
            LEAD,
            "start_worker",
            json!({"role": "task_worker", "tasks": [task], "name": "web-worker"}),
        )
        .await;
    assert_eq!(refused["code"], codes::ACCOUNT_RUNTIME_MISMATCH);
    assert_eq!(refused["hint"], asks);
    for name in ["reviews", "web-worker"] {
        assert!(fake.runs_of(name).is_empty(), "{name} never ran");
    }
    assert!(
        listed(&harness).await["workers"]
            .as_array()
            .unwrap()
            .iter()
            .all(|row| row["name"] != "reviews" && row["name"] != "web-worker"),
        "no worker row was made"
    );
}

#[tokio::test]
async fn an_effort_saves_alone_into_the_role_section_and_a_runtime_that_does_not_take_it_is_refused()
 {
    let (_accounts, dir) = accounts_with_two(&ManualClock::new());
    let mut fake = FakeClaude::new("result");
    host_accounts(&mut fake, &dir, true);
    let harness = lead_running(&fake, WorkerState::Idle).await;
    let config = path(&harness);
    let original = "[roles.task_worker]\nmodel = \"sonnet\" # builder\n";
    fs::write(&config, original).unwrap();
    let listed_before = listed(&harness).await;
    let claude = listed_before["runtimes"]
        .as_array()
        .unwrap()
        .iter()
        .find(|row| row["runtime"] == "claude")
        .unwrap();
    assert_eq!(
        claude["efforts"],
        json!(["low", "medium", "high", "xhigh", "max"])
    );
    assert!(role(&listed_before["roles"], "task_worker")["effort"].is_null());

    let mut row = change("task_worker", "sonnet");
    row["expected_model"] = json!("sonnet");
    row["effort"] = json!("minimal");
    let request = |row: &Value| json!({"roles":[row], "confirm_provider_change":false});
    let (status, body) = harness
        .http(Method::PUT, SETTINGS, Some(&request(&row)), HUMAN)
        .await;
    assert_eq!(status, StatusCode::CONFLICT, "{body}");
    assert_eq!(body["error"]["code"], codes::INVALID_CONFIG);
    assert_eq!(fs::read_to_string(&config).unwrap(), original);

    row["effort"] = json!("medium");
    let (status, roles) = harness
        .http(Method::PUT, SETTINGS, Some(&request(&row)), HUMAN)
        .await;
    assert_eq!(status, StatusCode::OK, "{roles}");
    assert_eq!(role(&roles, "task_worker")["effort"], "medium");
    assert_eq!(
        fs::read_to_string(&config).unwrap(),
        format!("{original}effort = \"medium\"\n")
    );
    // The effort the person saw is part of the guard.
    let (status, body) = harness
        .http(Method::PUT, SETTINGS, Some(&request(&row)), HUMAN)
        .await;
    assert_eq!(status, StatusCode::CONFLICT, "{body}");
    assert_eq!(body["error"]["code"], codes::STALE_VERSION);

    // A client that knows no effort leaves both fields out and keeps the role's effort.
    let mut old = change("task_worker", "opus");
    old["expected_model"] = json!("sonnet");
    let object = old.as_object_mut().unwrap();
    object.remove("effort");
    object.remove("expected_effort");
    let (status, roles) = harness
        .http(Method::PUT, SETTINGS, Some(&request(&old)), HUMAN)
        .await;
    assert_eq!(status, StatusCode::OK, "{roles}");
    assert_eq!(role(&roles, "task_worker")["effort"], "medium");
    assert_eq!(
        fs::read_to_string(&config).unwrap(),
        format!(
            "{}effort = \"medium\"\n",
            original.replace("sonnet", "opus")
        )
    );
    // One of the two alone is refused, so a change never skips the guard of the effort it sets.
    let mut half = change("task_worker", "sonnet");
    half["expected_model"] = json!("opus");
    half.as_object_mut().unwrap().remove("expected_effort");
    half["effort"] = json!("low");
    let (status, body) = harness
        .http(Method::PUT, SETTINGS, Some(&request(&half)), HUMAN)
        .await;
    assert_eq!(status, StatusCode::BAD_REQUEST, "{body}");
    assert_eq!(body["error"]["code"], codes::INVALID_REQUEST);
    assert!(
        fs::read_to_string(&config)
            .unwrap()
            .contains("model = \"opus\"")
    );
}
