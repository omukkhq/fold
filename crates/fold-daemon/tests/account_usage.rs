#![cfg(test)]

use std::collections::BTreeMap;
use std::fs;
use std::path::{Path, PathBuf};

use axum::http::{Method, StatusCode};
use fold_core::accounts::AccountName;
use fold_core::config::Runtime;
use fold_core::tree::FlatTree;
use fold_core::turn_waits::{LIMIT_UNKNOWN_RESET_HINT, LIMIT_WAIT_HINT, LimitKind, TurnWait};
use fold_core::{ManualClock, Role, Timestamp, WorkerState};
use fold_daemon::services::agents::accounts;
use fold_store::agents::{self, NewWorkerProcess, TurnTotals, routes};
use fold_store::projects::{self as registry, ProjectRow};
use fold_store::testing::TestProject;
use fold_store::workspaces::{create_initial_revision, initial_revision};
use fold_vcs::objects::ObjectStore;
use fold_vcs::revision_store::{write_initial_tree, write_revision};
use serde_json::{Value, json};
use tempfile::TempDir;

use crate::accounts::{accounts_with_two, choose, host_accounts, until_started};
use crate::common::acceptance::{HUMAN, Harness};
use crate::common::roles::give_role;
use crate::project_pause::{LEAD, lead_running};
use crate::turn_waits::{fake_with_turn, limit_turn, read_fixture, set_turn, until_idle};
use crate::worker_resume::{MAIN, until_state, worker};

const ASTRA: &str = "openai-codex/gpt-6.3-astra";

/// Every file below `dir` with its bytes and time of change, without following a link.
fn snapshot(dir: &Path) -> BTreeMap<PathBuf, (Vec<u8>, Option<std::time::SystemTime>)> {
    let mut found = BTreeMap::new();
    let mut pending = vec![dir.to_path_buf()];
    while let Some(folder) = pending.pop() {
        for entry in fs::read_dir(&folder).unwrap() {
            let path = entry.unwrap().path();
            let meta = fs::symlink_metadata(&path).unwrap();
            if meta.is_dir() {
                pending.push(path.clone());
            }
            let bytes = if meta.is_file() {
                fs::read(&path).unwrap()
            } else {
                Vec::new()
            };
            found.insert(path, (bytes, meta.modified().ok()));
        }
    }
    found
}

/// A switch of the account, a turn at a usage limit and its re-run on another account run every worker on fold's own login choice, and Claude Code's own folder of the person, with its login and settings, stays as it was.
#[tokio::test]
async fn a_switch_and_a_wait_leave_the_personal_claude_code_login_as_it_is() {
    let clock = ManualClock::new();
    let (_accounts, dir) = accounts_with_two(&clock);
    let turns = TempDir::new().unwrap();
    let (mut fake, turn) = fake_with_turn(&turns, &read_fixture("result"));
    host_accounts(&mut fake, &dir, true);
    let personal = dir.parent().unwrap().join("claude-config");
    fs::write(
        personal.join("settings.json"),
        "{\"model\": \"personal\"}\n",
    )
    .unwrap();
    fs::write(personal.join(".claude.json"), "{\"projects\": {}}\n").unwrap();
    let before = snapshot(&personal);
    let harness = lead_running(&fake, WorkerState::Idle).await;
    assert_eq!(choose(&harness, Some("work-a")).await.0, StatusCode::OK);
    until_started(&fake, LEAD, 2).await;
    until_state(&harness, LEAD, WorkerState::Idle).await;
    set_turn(
        &turn,
        &limit_turn("You've hit your weekly limit · resets Mon 12:00am"),
    );
    harness
        .call(MAIN, "send_message", json!({"to": [LEAD], "body": "look"}))
        .await;
    until_idle(&harness, LEAD, |row| row.wait.is_some()).await;
    set_turn(&turn, &read_fixture("result"));
    assert_eq!(choose(&harness, Some("work-b")).await.0, StatusCode::OK);
    until_idle(&harness, LEAD, |row| row.wait.is_none()).await;
    assert_eq!(choose(&harness, None).await.0, StatusCode::OK);
    until_started(&fake, LEAD, 4).await;
    until_state(&harness, LEAD, WorkerState::Idle).await;
    assert_eq!(
        snapshot(&personal),
        before,
        "no file of the person's own Claude Code folder was added, changed or removed"
    );
}

/// fold's omp runs with a home of fold's own whose settings are empty, and making it for omp's own login and for a profile leaves the person's omp folder, its settings, its login store and the profile's, as they were.
#[test]
fn folds_omp_leaves_the_personal_omp_folder_as_it_is() {
    let scratch = TempDir::new().unwrap();
    let home = scratch.path().canonicalize().unwrap().join("home");
    let agent = home.join(".omp/agent");
    let profile = home.join(".omp/profiles/work/agent");
    for folder in [&agent, &profile] {
        fs::create_dir_all(folder).unwrap();
        fs::write(folder.join("config.yml"), "session:\n  maxCost: 5\n").unwrap();
        fs::write(folder.join("agent.db"), b"the person's login").unwrap();
    }
    fs::write(agent.join("models.yml"), "providers: {}\n").unwrap();
    let before = snapshot(&home.join(".omp"));
    // SAFETY: nextest runs each test in a process of its own, and this one starts no thread before it sets these.
    unsafe {
        std::env::set_var("HOME", &home);
        std::env::set_var("XDG_DATA_HOME", scratch.path().join("data"));
    }
    let runtime = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .unwrap();
    for profile in [None, Some("work".to_owned()), None] {
        let binding = accounts::omp::Binding {
            provider: "openai-codex".to_owned(),
            stamp: None,
            key: "probe".to_owned(),
            profile,
            identity: None,
            rpc_identity: String::new(),
        };
        let command = runtime.block_on(accounts::omp::command(&binding)).unwrap();
        let env: BTreeMap<String, String> = command
            .as_std()
            .get_envs()
            .filter_map(|(key, value)| {
                Some((key.to_str()?.to_owned(), value?.to_str()?.to_owned()))
            })
            .collect();
        let own_home = PathBuf::from(&env["HOME"]);
        assert!(
            !own_home.starts_with(&home),
            "fold's omp reads no setting of the person: {own_home:?}"
        );
        let settings = fs::read_dir(own_home.join(".omp"))
            .unwrap()
            .flatten()
            .count();
        assert!(settings > 0);
    }
    assert_eq!(
        snapshot(&home.join(".omp")),
        before,
        "no file of the person's omp folder was added, changed or removed"
    );
}

/// A project `slug` at the folder of `project`, with its first revision, in the registry of `harness`.
async fn second_project(harness: &Harness, project: &TestProject, slug: &str) -> ProjectRow {
    let objects = ObjectStore::open(&project.paths().fold_dir()).unwrap();
    let tree = write_initial_tree(&objects, FlatTree::default()).unwrap();
    let stored = write_revision(&objects, &initial_revision(tree, project.now()).unwrap()).unwrap();
    create_initial_revision(project.store(), &stored, None)
        .await
        .unwrap();
    let row = ProjectRow {
        slug: slug.to_owned(),
        name: format!("Project {slug}"),
        root: project.paths().root().to_string_lossy().into_owned(),
    };
    let inserted = row.clone();
    let now = harness.project.now();
    harness
        .project
        .registry()
        .write(async move |tx| registry::insert_project(tx, &inserted, now).await)
        .await
        .unwrap();
    row
}

/// One reviewer of `project` whose launch ran on `account` with Claude Code and one turn that cost `cost`.
async fn turn_on(project: &TestProject, account: &AccountName, added_at: Timestamp, cost: u64) {
    let store = project.store();
    let now = project.now();
    store
        .write(async |tx| {
            sqlx::query("INSERT INTO agents (id, name, created_at) VALUES (1, 'reviewer-9', 0)")
                .execute(tx.conn())
                .await?;
            let id = agents::insert_worker_process(
                tx,
                &NewWorkerProcess {
                    agent_id: 1,
                    role: Role::Reviewer,
                    area_id: None,
                    model: Some("sonnet"),
                    session_id: "s-beta",
                    started_by: "human:ana",
                    now,
                },
            )
            .await?;
            routes::record(
                tx,
                id,
                &routes::Route {
                    runtime: Runtime::Claude,
                    account: account.clone(),
                    account_added_at: Some(added_at),
                    native: false,
                    native_key: None,
                    model: Some("sonnet".to_owned()),
                    advisor: None,
                    advisor_disabled: false,
                    effort: None,
                    experiment_arm: None,
                    prompt_fingerprint: None,
                    session_id: "s-beta".to_owned(),
                    started_at: now,
                    pid: None,
                },
            )
            .await?;
            agents::mark_worker_working(tx, id).await?;
            agents::record_turn(
                tx,
                id,
                TurnTotals {
                    reported_micro_usd: cost,
                    output_tokens: 10,
                    cost_reported: true,
                    tokens_reported: true,
                    ..TurnTotals::default()
                },
                now,
            )
            .await?;
            // A stopped worker, so opening the project resumes no process of it.
            agents::set_worker_state(tx, id, WorkerState::Stopped, now).await
        })
        .await
        .unwrap();
}

/// The cost of the measurements of project `slug` that ran on `account`.
async fn cost_on(harness: &Harness, slug: &str, account: &str) -> u64 {
    let (status, cost) = harness
        .http(
            Method::GET,
            &format!("/api/v1/projects/{slug}/cost"),
            None,
            HUMAN,
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{cost}");
    cost["measurements"]
        .as_array()
        .unwrap()
        .iter()
        .filter(|row| row["account"] == account)
        .map(|row| row["cost_micro_usd"].as_u64().unwrap_or(0))
        .sum()
}

/// The Claude Code account that project `slug` selects for its next launches.
async fn selected(harness: &Harness, slug: &str) -> String {
    let (status, list) = harness
        .http(
            Method::GET,
            &format!("/api/v1/projects/{slug}/workers"),
            None,
            HUMAN,
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{list}");
    list["account"]["account"].as_str().unwrap().to_owned()
}

/// The recorded turn with the session's running total at `usd`.
fn costing(usd: f64) -> String {
    read_fixture("result").replace(
        "\"total_cost_usd\":0.00297035",
        &format!("\"total_cost_usd\":{usd}"),
    )
}

fn connection<'a>(usage: &'a Value, account: &str) -> &'a Value {
    usage["connections"]
        .as_array()
        .unwrap()
        .iter()
        .find(|entry| entry["account"] == account)
        .unwrap_or_else(|| panic!("no connection {account}: {usage}"))
}

/// Two projects run on one connection. A switch in one changes only its own selection, its earlier turns stay under the connection that ran them, and the usage of the connection names each project's share and their total.
#[tokio::test]
async fn two_projects_on_one_connection_show_each_share_and_the_total_after_a_switch_in_one() {
    let clock = ManualClock::new();
    let (_accounts, dir) = accounts_with_two(&clock);
    let turns = TempDir::new().unwrap();
    let (mut fake, turn) = fake_with_turn(&turns, &read_fixture("result"));
    host_accounts(&mut fake, &dir, true);
    let harness = lead_running(&fake, WorkerState::Idle).await;
    assert_eq!(choose(&harness, Some("work-a")).await.0, StatusCode::OK);
    until_started(&fake, LEAD, 2).await;
    until_state(&harness, LEAD, WorkerState::Idle).await;
    // The session's running total grows with each turn, so each turn costs what it grew by.
    set_turn(&turn, &costing(0.5));
    harness
        .call(MAIN, "send_message", json!({"to": [LEAD], "body": "one"}))
        .await;
    until_idle(&harness, LEAD, |row| row.turns >= 2).await;

    let work_a = AccountName::parse("work-a").unwrap();
    let added = accounts::stamp(&dir, &work_a).unwrap().unwrap().added_at;
    let beta = TestProject::new().await;
    turn_on(&beta, &work_a, added, 700).await;
    let row = second_project(&harness, &beta, "beta").await;
    harness
        .state
        .projects
        .open(&row, harness.state.clock.clone())
        .await
        .unwrap();
    let gamma = TempDir::new().unwrap();
    let gamma_row = ProjectRow {
        slug: "gamma".to_owned(),
        name: "Gamma".to_owned(),
        root: gamma.path().to_string_lossy().into_owned(),
    };
    let now = harness.project.now();
    harness
        .project
        .registry()
        .write(async move |tx| registry::insert_project(tx, &gamma_row, now).await)
        .await
        .unwrap();
    let (status, body) = harness
        .http(
            Method::PUT,
            "/api/v1/projects/beta/account",
            Some(&json!({"account": "work-a"})),
            HUMAN,
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(selected(&harness, "beta").await, "work-a");

    assert_eq!(choose(&harness, Some("work-b")).await.0, StatusCode::OK);
    until_started(&fake, LEAD, 3).await;
    until_state(&harness, LEAD, WorkerState::Idle).await;
    set_turn(&turn, &costing(0.9));
    harness
        .call(MAIN, "send_message", json!({"to": [LEAD], "body": "two"}))
        .await;
    until_idle(&harness, LEAD, |row| row.turns >= 3).await;
    assert_eq!(selected(&harness, "demo").await, "work-b");
    assert_eq!(
        selected(&harness, "beta").await,
        "work-a",
        "the switch changed only its own project's selection"
    );

    let (status, usage) = harness
        .http(Method::GET, "/api/v1/connections/usage", None, HUMAN)
        .await;
    assert_eq!(status, StatusCode::OK, "{usage}");
    assert_eq!(usage["not_counted"], json!(["gamma"]));
    let demo_on_a = cost_on(&harness, "demo", "work-a").await;
    let demo_on_b = cost_on(&harness, "demo", "work-b").await;
    let shared = connection(&usage, "work-a");
    assert_eq!(shared["runtime"], "claude");
    assert_eq!(shared["provider"], "anthropic");
    assert_eq!(shared["account_added_at"], json!(added.as_millis()));
    let shares: BTreeMap<String, u64> = shared["projects"]
        .as_array()
        .unwrap()
        .iter()
        .map(|share| {
            (
                share["slug"].as_str().unwrap().to_owned(),
                share["cost_micro_usd"].as_u64().unwrap(),
            )
        })
        .collect();
    assert_eq!(
        shares,
        BTreeMap::from([("beta".to_owned(), 700), ("demo".to_owned(), demo_on_a)]),
        "each project's turns on the connection, the earlier ones of demo too"
    );
    assert!(demo_on_a > 0, "the turn before the switch ran on work-a");
    assert_eq!(shared["cost_micro_usd"], json!(700 + demo_on_a));
    assert_eq!(shared["cost_reported"], true);
    assert!(
        shared["projects"]
            .as_array()
            .unwrap()
            .iter()
            .all(|share| share["cost_reported"] == true),
        "{shared}"
    );
    assert_eq!(shared["workers"], 2, "a worker of each project");
    let switched = connection(&usage, "work-b");
    assert_eq!(switched["projects"].as_array().unwrap().len(), 1);
    assert_eq!(switched["projects"][0]["slug"], "demo");
    assert_eq!(switched["cost_micro_usd"], json!(demo_on_b));
    assert!(demo_on_b > 0, "the turn after the switch ran on work-b");
}

async fn paused(harness: &Harness) -> Value {
    harness.call(MAIN, "list_workers", json!({})).await["pause"]["paused"].clone()
}

/// omp's errors carry no reset field, so a wait whose message named none says so and one that named a reset shows it; both, with a human pause, stay as they were across a daemon restart.
#[tokio::test]
async fn an_omp_wait_shows_its_reset_or_says_it_is_unknown_across_a_pause_and_a_restart() {
    let mut harness =
        Harness::start_with_launcher(crate::workers_support::FakeClaude::new("result").launcher)
            .await;
    harness.make_main(MAIN).await;
    let now = harness.project.now();
    let store = harness.handle.store.clone();
    give_role(&store, "reviewer-2", Role::Reviewer, None).await;
    let row = worker(&harness, "reviewer-2").await;
    let account = AccountName::default_account();
    let route = routes::Route {
        runtime: Runtime::Omp,
        account: account.clone(),
        account_added_at: None,
        native: true,
        native_key: Some("a".repeat(32)),
        model: Some(ASTRA.to_owned()),
        advisor: None,
        advisor_disabled: false,
        effort: None,
        experiment_arm: None,
        prompt_fingerprint: None,
        session_id: row.session_id.clone(),
        started_at: now,
        pid: None,
    };
    store
        .write(async |tx| {
            agents::restart_worker_process(tx, row.id, now).await?;
            routes::plan(tx, row.id, Runtime::Omp, Some(ASTRA)).await?;
            routes::record(tx, row.id, &route).await?;
            agents::set_worker_state(tx, row.id, WorkerState::Idle, now).await
        })
        .await
        .unwrap();
    let wait = |resets_at| TurnWait::UsageLimit {
        kind: LimitKind::Usage,
        reset: None,
        resets_at,
    };
    let limit_item = async |harness: &Harness| {
        let items = crate::turn_waits::needs_you(harness).await;
        items
            .into_iter()
            .find(|item| item["kind"] == "usage_limit")
            .unwrap_or_else(|| panic!("no usage limit"))
    };
    store
        .write(async |tx| {
            agents::record_turn_wait(tx, row.id, "limit", &wait(None), &account, now).await
        })
        .await
        .unwrap();
    let unknown = limit_item(&harness).await;
    assert_eq!(unknown["provider"], "openai-codex");
    assert_eq!(unknown["resets_at"], Value::Null);
    assert_eq!(unknown["reason"], LIMIT_UNKNOWN_RESET_HINT);
    let (status, body) = harness
        .http(Method::POST, "/api/v1/projects/demo/pause", None, HUMAN)
        .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    harness.restart().await;
    let kept = limit_item(&harness).await;
    assert_eq!(kept["reason"], LIMIT_UNKNOWN_RESET_HINT);
    assert_eq!(paused(&harness).await, true, "the pause stays");
    assert!(worker(&harness, "reviewer-2").await.wait.is_some());

    let reset = Timestamp::from_millis(now.as_millis() + 90 * 60 * 1000).unwrap();
    let store = harness.handle.store.clone();
    store
        .write(async |tx| {
            agents::record_turn_wait(tx, row.id, "limit", &wait(Some(reset)), &account, now).await
        })
        .await
        .unwrap();
    harness.restart().await;
    let known = limit_item(&harness).await;
    assert_eq!(known["resets_at"], json!(reset.as_millis()));
    assert_eq!(known["reason"], LIMIT_WAIT_HINT);
    assert_eq!(
        known["reset_seen_at"],
        json!(now.as_millis()),
        "the time fold read the message that named the reset"
    );
    assert_eq!(paused(&harness).await, true);
}
