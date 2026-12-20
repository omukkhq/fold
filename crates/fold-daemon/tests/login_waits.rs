#![cfg(test)]

use std::time::Duration;

use axum::http::{Method, StatusCode};
use fold_core::accounts::{AccountName, check_token};
use fold_core::turn_waits::{LOGIN_FIRST_WAIT, LOGIN_RERUN_TURN, WaitReason};
use fold_core::{ManualClock, WorkerState};
use fold_daemon::services::agents::accounts;
use fold_store::testing::eventually;
use serde_json::{Value, json};
use tempfile::TempDir;

use crate::accounts::{
    TOKEN_A, TOKEN_B, accounts_with_two, choose, host_accounts, ran_with, until_started,
};
use crate::common::acceptance::{HUMAN, Harness, WAIT};
use crate::project_pause::{LEAD, lead_running, until_not_running};
use crate::turn_waits::{
    advance, areas, events_of, fake_with_turn, needs_you, read_fixture, reruns_of, set_turn,
    start_lead, until_idle, until_turns,
};
use crate::worker_resume::{MAIN, until_state, worker};
use crate::workers_support::{FakeClaude, Run};

/// The text of Claude Code's own message in the recorded turn that its login was refused.
const RECORDED: &str = "Not logged in · Please run /login";

/// The recorded turn whose login was refused, with Claude Code's message replaced by `text`.
pub fn login_turn(text: &str) -> String {
    let quoted = serde_json::to_string(text).unwrap();
    read_fixture("synthetic_error").replace(&format!("\"{RECORDED}\""), &quoted)
}

fn login_items(items: &[Value]) -> Vec<&Value> {
    items
        .iter()
        .filter(|item| item["kind"] == "login_refused")
        .collect()
}

/// The run of [`LEAD`] that took the `count`th re-run of its waiting turn.
async fn the_rerun(fake: &FakeClaude, count: usize) -> Run {
    until_turns(fake, LEAD, LOGIN_RERUN_TURN, count)
        .await
        .into_iter()
        .rfind(|run| run.stdin.iter().any(|line| line.contains(LOGIN_RERUN_TURN)))
        .unwrap()
}

#[tokio::test]
async fn each_refused_login_waits_with_one_item_for_the_project_and_no_failed_turn() {
    for text in [
        RECORDED,
        "Invalid API key · Please run /login",
        "API Error: 401 {\"type\":\"error\",\"error\":{\"type\":\"authentication_error\",\"message\":\"Invalid bearer token\"}}",
        "Failed to authenticate: OAuth token revoked",
        "OAuth token has expired. Please obtain a new token or refresh your existing token.",
    ] {
        let dir = TempDir::new().unwrap();
        let (fake, _turn) = fake_with_turn(&dir, &login_turn(text));
        let mut harness = Harness::start_with_launcher(fake.launcher.clone()).await;
        harness.make_main("frontend").await;
        areas(&harness).await;
        let web = start_lead(&mut harness, "web").await;
        let api = start_lead(&mut harness, "api").await;
        for lead in [&web, &api] {
            let row = until_idle(&harness, lead, |row| row.wait.is_some()).await;
            let wait = row.wait.unwrap();
            assert_eq!(
                (wait.reason, wait.limit),
                (WaitReason::Login, None),
                "{text}"
            );
            assert_eq!(
                row.failed_turns, 0,
                "{text}: a refused login is no failed turn"
            );
            assert_eq!(row.last_error.as_deref(), Some(text));
        }
        let items = needs_you(&harness).await;
        let refused = login_items(&items);
        assert_eq!(refused.len(), 1, "{text}: {items:?}");
        let item = refused[0];
        assert_eq!(item["agent"], Value::Null, "one item for the project");
        assert_eq!(item["agents"], json!(["api-lead", "web-lead"]));
        assert_eq!(item["account"], "default");
        assert_eq!(item["title"], text);
        assert_eq!(item["screen"], "worker");
        assert!(
            item["reason"].as_str().unwrap().contains("`claude login`"),
            "{item}"
        );
        assert_eq!(item["actions"], json!([{"action": "pause"}]));
        assert!(
            !items
                .iter()
                .any(|item| item["kind"] == "worker_model_unreachable"),
            "{text}"
        );
        assert!(
            events_of(&harness, "worker.model_unreachable")
                .await
                .is_empty()
        );
        // The two leads run at the same time, so their waits can come in either order.
        let mut waiting = events_of(&harness, "worker.waiting").await;
        waiting.sort_by_key(|event| event["agent"].to_string());
        assert_eq!(
            waiting,
            [
                json!({"agent": "api-lead", "reason": "login", "limit": null}),
                json!({"agent": "web-lead", "reason": "login", "limit": null}),
            ],
            "{text}"
        );
        let (_, workers) = harness
            .http(Method::GET, "/api/v1/projects/demo/workers", None, "ana")
            .await;
        for entry in workers["workers"].as_array().unwrap() {
            assert_eq!(entry["waits_for"], "login", "{text}");
            assert_eq!(entry["model_unreachable"], false, "{text}");
        }
        let listed = harness.call("frontend", "list_workers", json!({})).await;
        assert_eq!(listed["workers"][0]["waits_for"], "login");
    }
}

#[tokio::test]
async fn identical_account_names_keep_provider_waits_and_switches_separate() {
    use std::os::unix::fs::PermissionsExt;

    use fold_core::Role;
    use fold_core::config::Runtime;
    const ASTRA: &str = "openai-codex/gpt-6.3-astra";
    use fold_core::turn_waits::{LimitKind, TurnWait};
    use fold_store::agents::{self, routes};

    use crate::common::roles::give_role;

    let (_accounts, dir) = accounts_with_two(&ManualClock::new());
    let mut fake = FakeClaude::new("result");
    host_accounts(&mut fake, &dir, false);
    let harness = Harness::start_with_launcher(fake.launcher.clone()).await;
    harness.make_main(MAIN).await;
    let now = harness.project.now();
    let store = &harness.handle.store;
    // Only local registration metadata is used. No native login or provider process runs.
    let index = accounts::omp::index_path(&dir);
    let key = "a".repeat(32);
    let identity = "c".repeat(64);
    let rpc_identity = "e".repeat(64);
    std::fs::write(&index, json!({"accounts":[
        {"name":"work-a", "provider":"openai-codex", "added_at":now, "key":key, "profile":"fold-work-a", "identity":identity, "rpc_identity":rpc_identity},
        {"name":"backup", "provider":"openai-codex", "added_at":now, "key":"b".repeat(32), "profile":"backup", "identity":"d".repeat(64), "rpc_identity":"f".repeat(64)}
    ]}).to_string()).unwrap();
    std::fs::set_permissions(&index, std::fs::Permissions::from_mode(0o600)).unwrap();
    std::fs::write(
        harness.handle.paths.config(),
        "account = 'work-a'\n[accounts]\nopenai-codex = 'work-a'\n",
    )
    .unwrap();
    // A previous refusal on Claude must not hide an omp switch with the same label.
    let old = AccountName::parse("backup").unwrap();
    store
        .write(async |tx| agents::record_refused_login(tx, &old, now).await)
        .await
        .unwrap();
    let account = AccountName::parse("work-a").unwrap();
    let mut ids = Vec::new();
    for (name, runtime) in [
        ("reviewer-1", Runtime::Claude),
        ("reviewer-2", Runtime::Omp),
    ] {
        give_role(store, name, Role::Reviewer, None).await;
        let row = worker(&harness, name).await;
        let omp = runtime == Runtime::Omp;
        let route = routes::Route {
            runtime,
            account: account.clone(),
            account_added_at: Some(now),
            native: omp,
            native_key: omp.then(|| key.clone()),
            model: omp.then(|| ASTRA.to_owned()),
            advisor: None,
            advisor_disabled: false,
            effort: None,
            experiment_arm: None,
            prompt_fingerprint: None,
            session_id: row.session_id,
            started_at: now,
            pid: None,
        };
        store
            .write(async |tx| {
                agents::restart_worker_process(tx, row.id, now).await?;
                routes::plan(tx, row.id, runtime, route.model.as_deref()).await?;
                routes::record(tx, row.id, &route).await?;
                agents::set_worker_state(tx, row.id, WorkerState::Idle, now).await
            })
            .await
            .unwrap();
        ids.push(row.id);
    }
    for (kind, wait) in [
        ("login_refused", TurnWait::Login),
        (
            "usage_limit",
            TurnWait::UsageLimit {
                kind: LimitKind::Usage,
                reset: None,
                resets_at: None,
            },
        ),
        ("worker_model_unreachable", TurnWait::Network),
    ] {
        store
            .write(async |tx| {
                for id in &ids {
                    agents::record_turn_wait(tx, *id, "retry", &wait, &account, now).await?;
                }
                Ok::<_, fold_store::StoreError>(())
            })
            .await
            .unwrap();
        let items = needs_you(&harness).await;
        let waits: Vec<_> = items.iter().filter(|item| item["kind"] == kind).collect();
        assert_eq!(waits.len(), 2, "{items:?}");
        for (provider, agent, alternates) in [
            ("anthropic", "reviewer-1", vec!["work-b"]),
            ("openai-codex", "reviewer-2", vec!["default", "backup"]),
        ] {
            let item = waits
                .iter()
                .find(|item| item["provider"] == provider)
                .unwrap();
            assert_eq!(item["account"], "work-a");
            assert_eq!(item["agents"], json!([agent]));
            if wait != TurnWait::Network {
                assert_eq!(item["selected_account"], "work-a");
                let mut actions = vec![json!({"action":"pause"})];
                actions.extend(
                    alternates
                        .iter()
                        .map(|name| json!({"action":"switch_account", "account":name})),
                );
                assert_eq!(item["actions"], json!(actions));
            }
            if wait == TurnWait::Login {
                assert_eq!(
                    item["reason"]
                        .as_str()
                        .unwrap()
                        .contains("--provider openai-codex"),
                    provider == "openai-codex"
                );
            }
        }
        let listed = harness.call(MAIN, "get_needs_you", json!({})).await;
        for provider in ["anthropic", "openai-codex"] {
            assert!(
                listed["items"]
                    .as_array()
                    .unwrap()
                    .iter()
                    .any(|item| item["kind"] == kind && item["provider"] == provider),
                "{listed}"
            );
        }
        for private in [&key, &identity, &rpc_identity] {
            assert!(!items.iter().any(|item| item.to_string().contains(private)));
            assert!(!listed.to_string().contains(private));
        }
    }
}

#[tokio::test]
async fn a_refused_login_runs_again_only_after_its_long_backoff_when_nothing_changes() {
    let dir = TempDir::new().unwrap();
    let (fake, turn) = fake_with_turn(&dir, &login_turn(RECORDED));
    let mut harness = Harness::start_with_launcher(fake.launcher.clone()).await;
    harness.make_main("frontend").await;
    areas(&harness).await;
    let lead = start_lead(&mut harness, "web").await;
    let first = until_idle(&harness, &lead, |row| row.wait.is_some()).await;
    let since = first.wait.as_ref().unwrap().since;
    advance(&harness, LOGIN_FIRST_WAIT - Duration::from_secs(1));
    advance(&harness, Duration::from_secs(1));
    // The refused re-run ends at the project's time; one that ran before the backoff ended would end a second early.
    let again = until_idle(&harness, &lead, |row| {
        row.wait.as_ref().is_some_and(|wait| wait.tries == 1)
    })
    .await;
    assert_eq!(
        again.wait.unwrap().tried_at,
        since.checked_add(LOGIN_FIRST_WAIT).unwrap(),
        "the first re-run comes after LOGIN_FIRST_WAIT, not before"
    );
    set_turn(&turn, &read_fixture("result"));
    advance(&harness, 2 * LOGIN_FIRST_WAIT);
    let runs = until_turns(&fake, &lead, LOGIN_RERUN_TURN, 2).await;
    assert_eq!(runs.len(), 1, "the turn runs again in the same process");
    assert_eq!(
        reruns_of(&fake, &lead, LOGIN_RERUN_TURN),
        2,
        "the backoff doubles"
    );
    let done = until_idle(&harness, &lead, |row| row.wait.is_none()).await;
    assert_eq!(done.session_id, first.session_id);
    assert_eq!(done.last_error, None);
    assert!(login_items(&needs_you(&harness).await).is_empty());
}

/// A lead on `work-a` whose turn waits for a working login, with the next turn set to end well.
async fn lead_refused() -> (
    TempDir,
    std::path::PathBuf,
    TempDir,
    FakeClaude,
    Harness,
    String,
) {
    let clock = ManualClock::new();
    let (accounts, dir) = accounts_with_two(&clock);
    let turns = TempDir::new().unwrap();
    let (mut fake, turn) = fake_with_turn(&turns, &read_fixture("result"));
    host_accounts(&mut fake, &dir, true);
    let harness = lead_running(&fake, WorkerState::Idle).await;
    assert_eq!(choose(&harness, Some("work-a")).await.0, StatusCode::OK);
    until_started(&fake, LEAD, 2).await;
    until_state(&harness, LEAD, WorkerState::Idle).await;
    let session = worker(&harness, LEAD).await.session_id;
    set_turn(&turn, &login_turn("Invalid API key · Please run /login"));
    harness
        .call(
            MAIN,
            "send_message",
            json!({"to": [LEAD], "body": "look at T-1"}),
        )
        .await;
    until_idle(&harness, LEAD, |row| row.wait.is_some()).await;
    set_turn(&turn, &read_fixture("result"));
    (accounts, dir, turns, fake, harness, session)
}

#[tokio::test]
async fn the_item_of_a_named_account_names_its_token_its_update_and_the_other_accounts() {
    let (_accounts, _dir, _turns, _fake, harness, _session) = lead_refused().await;
    let items = needs_you(&harness).await;
    let refused = login_items(&items);
    assert_eq!(refused.len(), 1, "{items:?}");
    let item = refused[0];
    assert_eq!(item["account"], "work-a");
    assert!(
        item["reason"]
            .as_str()
            .unwrap()
            .contains("`fld account update work-a`"),
        "{item}"
    );
    assert_eq!(
        item["actions"],
        json!([
            {"action": "pause"},
            {"action": "switch_account", "account": "default"},
            {"action": "switch_account", "account": "work-b"}
        ])
    );
    let text = serde_json::to_string(&items).unwrap();
    assert!(!text.contains(TOKEN_A) && !text.contains(TOKEN_B));
}

#[tokio::test]
async fn the_item_keeps_naming_the_refused_account_through_a_pause_and_a_switch() {
    let (_accounts, dir, _turns, fake, harness, session) = lead_refused().await;
    let paused = harness.call(MAIN, "pause_project", json!({})).await;
    assert_eq!(paused["paused"], true, "{paused}");
    until_not_running(&harness, LEAD).await;
    let (status, body) = choose(&harness, Some("work-b")).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    let items = needs_you(&harness).await;
    let refused = login_items(&items);
    assert_eq!(refused.len(), 1, "{items:?}");
    let item = refused[0];
    assert_eq!(
        item["account"], "work-a",
        "the refused account, not the project's"
    );
    assert_eq!(item["selected_account"], "work-b");
    assert!(
        item["reason"]
            .as_str()
            .unwrap()
            .contains("`fld account update work-a`"),
        "{item}"
    );
    assert_eq!(
        item["actions"],
        json!([
            {"action": "pause"},
            {"action": "switch_account", "account": "default"}
        ]),
        "the switches go to every account other than the project's and the refused one"
    );
    // A new token of the refused account makes it a fix again.
    let later = ManualClock::new();
    later.advance(Duration::from_secs(24 * 60 * 60)).unwrap();
    accounts::update(
        &dir,
        &AccountName::parse("work-a").unwrap(),
        &check_token(TOKEN_A).unwrap(),
        fold_core::Clock::now(&later),
    )
    .unwrap();
    let items = needs_you(&harness).await;
    assert_eq!(
        login_items(&items)[0]["actions"],
        json!([
            {"action": "pause"},
            {"action": "switch_account", "account": "default"},
            {"action": "switch_account", "account": "work-a"}
        ]),
        "{items:?}"
    );

    let resumed = harness.call(MAIN, "resume_project", json!({})).await;
    assert_eq!(resumed["paused"], false, "{resumed}");
    until_idle(&harness, LEAD, |row| row.wait.is_none()).await;
    let resumed = fake.runs_of(LEAD).pop().unwrap();
    assert!(
        ran_with(&resumed, Some(TOKEN_B)),
        "the resume runs on work-b"
    );
    assert_eq!(resumed.flag("--resume"), Some(session.as_str()));
    assert!(login_items(&needs_you(&harness).await).is_empty());
}

#[tokio::test]
async fn a_new_token_of_the_account_runs_the_refused_turn_again_at_once_in_its_session() {
    use fold_core::Clock as _;
    let (_accounts, dir, _turns, fake, harness, session) = lead_refused().await;
    let later = ManualClock::new();
    later.advance(Duration::from_secs(60)).unwrap();
    accounts::update(
        &dir,
        &AccountName::parse("work-a").unwrap(),
        &check_token(TOKEN_B).unwrap(),
        later.now(),
    )
    .unwrap();
    let rerun = the_rerun(&fake, 1).await;
    assert!(
        ran_with(&rerun, Some(TOKEN_B)),
        "the turn runs on the new token"
    );
    assert_eq!(rerun.flag("--resume"), Some(session.as_str()));
    let done = until_idle(&harness, LEAD, |row| row.wait.is_none()).await;
    assert_eq!(done.session_id, session);
    assert!(login_items(&needs_you(&harness).await).is_empty());
    assert_eq!(
        events_of(&harness, "worker.wait_ended").await,
        [json!({"agent": LEAD, "reason": "login", "limit": null})]
    );
}

#[tokio::test]
async fn a_switch_of_the_account_runs_the_refused_turn_again_at_once_on_the_new_one() {
    let (_accounts, _dir, _turns, fake, harness, session) = lead_refused().await;
    let (status, body) = choose(&harness, Some("work-b")).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    let rerun = the_rerun(&fake, 1).await;
    assert!(ran_with(&rerun, Some(TOKEN_B)), "the turn runs on work-b");
    assert_eq!(rerun.flag("--resume"), Some(session.as_str()));
    until_idle(&harness, LEAD, |row| row.wait.is_none()).await;
    assert!(login_items(&needs_you(&harness).await).is_empty());
}

#[tokio::test]
async fn a_new_login_of_claude_code_restarts_the_refused_turn_in_its_session() {
    let clock = ManualClock::new();
    let (_accounts, dir) = accounts_with_two(&clock);
    let turns = TempDir::new().unwrap();
    let (mut fake, turn) = fake_with_turn(&turns, &read_fixture("result"));
    host_accounts(&mut fake, &dir, true);
    let harness = lead_running(&fake, WorkerState::Idle).await;
    let session = worker(&harness, LEAD).await.session_id;
    set_turn(&turn, &login_turn("OAuth token has expired"));
    harness
        .call(
            MAIN,
            "send_message",
            json!({"to": [LEAD], "body": "look at T-1"}),
        )
        .await;
    until_idle(&harness, LEAD, |row| row.wait.is_some()).await;
    let items = needs_you(&harness).await;
    let item = login_items(&items)[0];
    assert_eq!(item["account"], "default");
    assert!(item["reason"].as_str().unwrap().contains("`claude login`"));
    assert_eq!(
        item["actions"],
        json!([
            {"action": "pause"},
            {"action": "switch_account", "account": "work-a"},
            {"action": "switch_account", "account": "work-b"}
        ])
    );
    let before = fake.runs_of(LEAD).len();
    assert_eq!(reruns_of(&fake, LEAD, LOGIN_RERUN_TURN), 0);

    set_turn(&turn, &read_fixture("result"));
    // `claude login` writes a new credentials file and renames it into place.
    let config = dir.parent().unwrap().join("claude-config");
    let fresh = config.join("credentials.new");
    std::fs::write(&fresh, "{\"login\": 2}\n").unwrap();
    std::fs::rename(&fresh, config.join(".credentials.json")).unwrap();
    let rerun = the_rerun(&fake, 1).await;
    assert_eq!(
        fake.runs_of(LEAD).len(),
        before + 1,
        "the process starts again to read the new login"
    );
    assert_eq!(rerun.flag("--resume"), Some(session.as_str()));
    assert!(ran_with(&rerun, None), "default passes no token");
    until_idle(&harness, LEAD, |row| row.wait.is_none()).await;
    assert!(login_items(&needs_you(&harness).await).is_empty());
    let (_, workers) = harness
        .http(Method::GET, "/api/v1/projects/demo/workers", None, HUMAN)
        .await;
    assert_eq!(workers["workers"][0]["waits_for"], Value::Null);
}

#[tokio::test]
async fn a_daemon_start_runs_a_refused_turn_again_once_its_process_is_up() {
    let clock = ManualClock::new();
    let (_accounts, dir) = accounts_with_two(&clock);
    let turns = TempDir::new().unwrap();
    let (mut fake, turn) = fake_with_turn(&turns, &read_fixture("result"));
    host_accounts(&mut fake, &dir, true);
    let mut harness = lead_running(&fake, WorkerState::Idle).await;
    let session = worker(&harness, LEAD).await.session_id;
    set_turn(&turn, &login_turn(RECORDED));
    harness
        .call(
            MAIN,
            "send_message",
            json!({"to": [LEAD], "body": "look at T-1"}),
        )
        .await;
    until_idle(&harness, LEAD, |row| row.wait.is_some()).await;

    // The person signs Claude Code in while the daemon is down.
    set_turn(&turn, &read_fixture("result"));
    harness.restart().await;
    let rerun = the_rerun(&fake, 1).await;
    assert_eq!(rerun.flag("--resume"), Some(session.as_str()));
    until_idle(&harness, LEAD, |row| row.wait.is_none()).await;
}

#[tokio::test]
async fn a_worker_that_waits_is_never_one_that_cannot_reach_the_model() {
    let dir = TempDir::new().unwrap();
    let (fake, turn) = fake_with_turn(&dir, &read_fixture("result"));
    let harness = lead_running(&fake, WorkerState::Idle).await;
    set_turn(&turn, &login_turn("API Error: 529 Overloaded"));
    for count in 1..=3 {
        harness
            .call(
                MAIN,
                "send_message",
                json!({"to": [LEAD], "body": format!("look at T-{count}")}),
            )
            .await;
        until_idle(&harness, LEAD, |row| row.failed_turns == count).await;
    }
    let failing = |items: &[Value]| {
        items
            .iter()
            .any(|item| item["kind"] == "worker_model_unreachable" && item["agent"] == LEAD)
    };
    assert!(failing(&needs_you(&harness).await));

    set_turn(&turn, &login_turn(RECORDED));
    harness
        .call(
            MAIN,
            "send_message",
            json!({"to": [LEAD], "body": "look at T-4"}),
        )
        .await;
    let row = until_idle(&harness, LEAD, |row| row.wait.is_some()).await;
    assert_eq!(row.failed_turns, 0, "a wait ends the run of failed turns");
    let items = needs_you(&harness).await;
    assert!(!failing(&items), "{items:?}");
    assert_eq!(login_items(&items).len(), 1);
    let (_, workers) = harness
        .http(Method::GET, "/api/v1/projects/demo/workers", None, HUMAN)
        .await;
    let entry = workers["workers"]
        .as_array()
        .unwrap()
        .iter()
        .find(|entry| entry["name"] == LEAD)
        .unwrap();
    assert_eq!(entry["model_unreachable"], false, "{entry}");
    assert_eq!(entry["waits_for"], "login");
    let (_, overview) = harness
        .http(Method::GET, "/api/v1/projects/demo/agents", None, HUMAN)
        .await;
    assert!(
        !serde_json::to_string(&overview)
            .unwrap()
            .contains("\"model_unreachable\":true"),
        "{overview}"
    );
}

#[tokio::test]
async fn a_reviewer_whose_login_is_refused_waits_and_runs_its_turn_again_in_its_session() {
    use crate::worker_resume::{REVIEWER, proposed_by_a_task_worker};
    let dir = TempDir::new().unwrap();
    let (fake, turn) = fake_with_turn(&dir, &read_fixture("result"));
    let (mut harness, _work) =
        proposed_by_a_task_worker(&fake, &[("page.html", "<p>page</p>\n")]).await;
    harness
        .call(MAIN, "start_worker", json!({"role": "review_lead"}))
        .await;
    until_state(&harness, "review-lead", WorkerState::Idle).await;
    harness.connect("review-lead").await;
    set_turn(&turn, &login_turn("OAuth token has expired"));
    let started = harness
        .call(
            "review-lead",
            "start_worker",
            json!({"role": "reviewer", "proposals": ["P-1"]}),
        )
        .await;
    assert_eq!(started["worker"]["name"], REVIEWER, "{started}");
    let row = until_idle(&harness, REVIEWER, |row| row.wait.is_some()).await;
    assert_eq!(row.wait.unwrap().reason, WaitReason::Login);
    assert_eq!(row.failed_turns, 0);
    let items = needs_you(&harness).await;
    let refused = login_items(&items);
    assert_eq!(refused.len(), 1, "{items:?}");
    assert!(
        refused[0]["agents"]
            .as_array()
            .unwrap()
            .contains(&json!(REVIEWER)),
        "{items:?}"
    );

    set_turn(&turn, &read_fixture("result"));
    advance(&harness, LOGIN_FIRST_WAIT);
    let runs = until_turns(&fake, REVIEWER, LOGIN_RERUN_TURN, 1).await;
    assert_eq!(
        runs.len(),
        1,
        "the reviewer's turn runs again in its process"
    );
    let done = until_idle(&harness, REVIEWER, |row| row.wait.is_none()).await;
    assert_eq!(done.session_id, row.session_id);
}

/// The lines of all runs of `agent` that hold `text`, one per turn that carried it.
fn turns_with(fake: &FakeClaude, agent: &str, text: &str) -> usize {
    reruns_of(fake, agent, text)
}

#[tokio::test]
async fn a_resume_on_a_refused_account_gives_each_waiting_worker_one_turn() {
    use crate::worker_resume::{TASK_WORKER, task_worker_for};
    use fold_core::turn_waits::LOGIN_LONGEST_WAIT;
    use fold_daemon::services::agents::PAUSE_TURN;
    let clock = ManualClock::new();
    let (_accounts, dir) = accounts_with_two(&clock);
    let turns = TempDir::new().unwrap();
    let (mut fake, _turn) = fake_with_turn(&turns, &login_turn(RECORDED));
    host_accounts(&mut fake, &dir, true);
    let harness = task_worker_for(&fake, &["Draw the page"], WorkerState::Idle).await;
    harness
        .start_work(crate::worker_resume::TASK_WORKER, "T-1")
        .await;
    let agents = [LEAD, TASK_WORKER];
    for agent in agents {
        until_idle(&harness, agent, |row| row.wait.is_some()).await;
    }
    let paused = harness.call(MAIN, "pause_project", json!({})).await;
    assert_eq!(paused["paused"], true, "{paused}");
    for agent in agents {
        until_not_running(&harness, agent).await;
    }
    // A switch during the pause releases the login waits, and work-a is refused too.
    let (status, body) = choose(&harness, Some("work-a")).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    let mut before = Vec::new();
    for agent in agents {
        before.push((
            worker(&harness, agent).await.wait.unwrap().tries,
            turns_with(&fake, agent, LOGIN_RERUN_TURN),
        ));
    }

    let resumed = harness.call(MAIN, "resume_project", json!({})).await;
    assert_eq!(resumed["paused"], false, "{resumed}");
    for (agent, (tries, _)) in agents.iter().zip(&before) {
        until_idle(&harness, agent, |row| {
            row.wait.as_ref().is_some_and(|wait| wait.tries > *tries)
                && ran_with(fake.runs_of(agent).last().unwrap(), Some(TOKEN_A))
        })
        .await;
        assert_eq!(turns_with(&fake, agent, PAUSE_TURN), 1, "{agent}");
    }
    // The next re-run is the timed one, of the oldest wait alone; a re-run that the resume or the switch owed would have come first.
    let total = |fake: &FakeClaude| {
        agents
            .iter()
            .map(|agent| turns_with(fake, agent, LOGIN_RERUN_TURN))
            .sum::<usize>()
    };
    let owed_before: usize = before.iter().map(|(_, reruns)| reruns).sum();
    advance(&harness, LOGIN_LONGEST_WAIT);
    eventually(WAIT, async || {
        let seen = total(&fake);
        if seen > owed_before && one_more_refused(&harness, &agents, &before).await {
            Ok(())
        } else {
            let mut rows = Vec::new();
            for agent in agents {
                let row = worker(&harness, agent).await;
                rows.push((
                    row.state,
                    row.wait.map(|wait| (wait.tries, wait.since, wait.tried_at)),
                ));
            }
            Err((
                seen,
                owed_before,
                before.clone(),
                rows,
                harness.project.now(),
            ))
        }
    })
    .await;
    assert_eq!(
        total(&fake),
        owed_before + 1,
        "the resume's own turn is the re-run of each waiting turn"
    );
}

/// Whether every agent of `agents` is idle and one of them ended one more refused turn after the one of the resume.
async fn one_more_refused(harness: &Harness, agents: &[&str], before: &[(u32, usize)]) -> bool {
    let mut more = 0;
    for (agent, (tries, _)) in agents.iter().zip(before) {
        let row = worker(harness, agent).await;
        if row.state != WorkerState::Idle {
            return false;
        }
        if row.wait.as_ref().is_some_and(|wait| wait.tries > tries + 1) {
            more += 1;
        }
    }
    more == 1
}

#[tokio::test]
async fn another_workers_answer_after_a_resume_gives_a_refused_worker_no_extra_turn() {
    use fold_core::turn_waits::LOGIN_LONGEST_WAIT;
    use fold_daemon::services::agents::PAUSE_TURN;
    let dir = TempDir::new().unwrap();
    let (mut fake, _turn) = fake_with_turn(&dir, &read_fixture("result"));
    // Every resumed session's turn is refused; a worker in a new session is answered.
    let refused = dir.path().join("refused.jsonl");
    std::fs::write(&refused, login_turn(RECORDED)).unwrap();
    fake.launcher.env.push((
        "FOLD_FAKE_CLAUDE_RESUME_TURN".to_owned(),
        refused.to_string_lossy().into_owned(),
    ));
    let harness = lead_running(&fake, WorkerState::Idle).await;
    let pause_and_resume = async || {
        let paused = harness.call(MAIN, "pause_project", json!({})).await;
        assert_eq!(paused["paused"], true, "{paused}");
        until_not_running(&harness, LEAD).await;
        let resumed = harness.call(MAIN, "resume_project", json!({})).await;
        assert_eq!(resumed["paused"], false, "{resumed}");
    };
    pause_and_resume().await;
    let tries = until_idle(&harness, LEAD, |row| row.wait.is_some())
        .await
        .wait
        .unwrap()
        .tries;
    pause_and_resume().await;
    let refused_at = until_idle(&harness, LEAD, |row| {
        row.wait.as_ref().is_some_and(|wait| wait.tries > tries)
    })
    .await
    .wait
    .unwrap()
    .tried_at;
    assert_eq!(turns_with(&fake, LEAD, PAUSE_TURN), 2);

    // A worker in its own new session is answered after the resume, while the lead's login stays refused.
    harness
        .call(MAIN, "start_worker", json!({"role": "review_lead"}))
        .await;
    until_idle(&harness, "review-lead", |row| row.turns > 0).await;
    // The timed re-run ends at the moved clock; a re-run for the answer would have come before it.
    advance(&harness, LOGIN_LONGEST_WAIT);
    let timed = refused_at.checked_add(LOGIN_LONGEST_WAIT).unwrap();
    until_idle(&harness, LEAD, |row| {
        row.wait.as_ref().is_some_and(|wait| wait.tried_at == timed)
    })
    .await;
    assert_eq!(
        turns_with(&fake, LEAD, LOGIN_RERUN_TURN),
        1,
        "only the timed re-run: an answer of another worker shows nothing of the lead's refused login"
    );
}

#[tokio::test]
async fn every_refused_account_stays_out_of_the_switches_until_it_gets_a_newer_token() {
    let clock = ManualClock::new();
    let (_accounts, dir) = accounts_with_two(&clock);
    let turns = TempDir::new().unwrap();
    let (mut fake, turn) = fake_with_turn(&turns, &read_fixture("result"));
    // No login of Claude Code on the host, so the accounts are work-a and work-b alone.
    host_accounts(&mut fake, &dir, false);
    let harness = lead_running(&fake, WorkerState::Idle).await;
    assert_eq!(choose(&harness, Some("work-a")).await.0, StatusCode::OK);
    until_started(&fake, LEAD, 2).await;
    until_state(&harness, LEAD, WorkerState::Idle).await;
    set_turn(&turn, &login_turn("Invalid API key · Please run /login"));
    harness
        .call(
            MAIN,
            "send_message",
            json!({"to": [LEAD], "body": "look at T-1"}),
        )
        .await;
    until_idle(&harness, LEAD, |row| row.wait.is_some()).await;
    let item = |items: Vec<Value>| login_items(&items)[0].clone();
    let first = item(needs_you(&harness).await);
    assert_eq!(first["account"], "work-a");
    assert_eq!(
        first["actions"],
        json!([{"action": "pause"}, {"action": "switch_account", "account": "work-b"}])
    );
    assert!(
        first["reason"]
            .as_str()
            .unwrap()
            .contains("or switch the account"),
        "{first}"
    );

    // work-b is refused too: the worker's wait names work-b now, and work-a stays refused.
    assert_eq!(choose(&harness, Some("work-b")).await.0, StatusCode::OK);
    until_idle(&harness, LEAD, |row| {
        row.wait
            .as_ref()
            .and_then(|wait| wait.account.as_ref())
            .is_some_and(|account| account.as_str() == "work-b")
    })
    .await;
    let second = item(needs_you(&harness).await);
    assert_eq!(second["account"], "work-b");
    assert_eq!(
        second["actions"],
        json!([{"action": "pause"}]),
        "neither the project's account nor the refused work-a"
    );
    let reason = second["reason"].as_str().unwrap();
    assert!(
        reason.contains("`fld account update work-b`") && !reason.contains("switch"),
        "the fix offers no switch the item does not offer: {reason}"
    );

    // A newer token of work-a makes it a fix again.
    let later = ManualClock::new();
    later.advance(Duration::from_secs(24 * 60 * 60)).unwrap();
    accounts::update(
        &dir,
        &AccountName::parse("work-a").unwrap(),
        &check_token(TOKEN_A).unwrap(),
        fold_core::Clock::now(&later),
    )
    .unwrap();
    let third = item(needs_you(&harness).await);
    assert_eq!(
        third["actions"],
        json!([{"action": "pause"}, {"action": "switch_account", "account": "work-a"}])
    );
    assert!(
        third["reason"]
            .as_str()
            .unwrap()
            .contains("or switch the account")
    );
}

#[tokio::test]
async fn a_new_token_refused_again_stays_out_of_the_switches_after_a_switch_and_an_answer() {
    let clock = ManualClock::new();
    let (_accounts, dir) = accounts_with_two(&clock);
    let turns = TempDir::new().unwrap();
    let (mut fake, _turn) = fake_with_turn(&turns, &read_fixture("result"));
    // Every resumed session's turn is refused; a worker in a new session is answered.
    let refused = turns.path().join("refused.jsonl");
    std::fs::write(&refused, login_turn("Invalid API key · Please run /login")).unwrap();
    fake.launcher.env.push((
        "FOLD_FAKE_CLAUDE_RESUME_TURN".to_owned(),
        refused.to_string_lossy().into_owned(),
    ));
    host_accounts(&mut fake, &dir, false);
    let harness = lead_running(&fake, WorkerState::Idle).await;
    assert_eq!(choose(&harness, Some("work-a")).await.0, StatusCode::OK);
    until_started(&fake, LEAD, 2).await;
    until_state(&harness, LEAD, WorkerState::Idle).await;
    harness
        .call(
            MAIN,
            "send_message",
            json!({"to": [LEAD], "body": "look at T-1"}),
        )
        .await;
    let tries = until_idle(&harness, LEAD, |row| row.wait.is_some())
        .await
        .wait
        .unwrap()
        .tries;

    // work-a gets a new token, which is refused too, while the lead already waits.
    advance(&harness, Duration::from_secs(2 * 24 * 60 * 60));
    let token_c = format!("sk-ant-oat01-{}", "c".repeat(40));
    let added = ManualClock::new();
    added.advance(Duration::from_secs(24 * 60 * 60)).unwrap();
    accounts::update(
        &dir,
        &AccountName::parse("work-a").unwrap(),
        &check_token(&token_c).unwrap(),
        fold_core::Clock::now(&added),
    )
    .unwrap();
    until_idle(&harness, LEAD, |row| {
        row.wait.as_ref().is_some_and(|wait| wait.tries > tries)
            && fake
                .runs_of(LEAD)
                .last()
                .is_some_and(|run| ran_with(run, Some(&token_c)))
    })
    .await;
    // A worker in a new session is answered on work-a's new token; that shows nothing of the lead's refusal.
    harness
        .call(MAIN, "start_worker", json!({"role": "review_lead"}))
        .await;
    until_idle(&harness, "review-lead", |row| row.turns > 0).await;

    // The switch to work-b is refused as well.
    assert_eq!(choose(&harness, Some("work-b")).await.0, StatusCode::OK);
    until_idle(&harness, LEAD, |row| {
        row.wait
            .as_ref()
            .and_then(|wait| wait.account.as_ref())
            .is_some_and(|account| account.as_str() == "work-b")
    })
    .await;
    let items = needs_you(&harness).await;
    let item = login_items(&items)[0].clone();
    assert_eq!(item["account"], "work-b");
    assert_eq!(
        item["actions"],
        json!([{"action": "pause"}]),
        "work-a's new token was refused after it was added: {items:?}"
    );
    assert!(
        !item["reason"].as_str().unwrap().contains("switch"),
        "{item}"
    );
}
