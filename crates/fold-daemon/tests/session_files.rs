#![cfg(test)]

use std::path::{Path, PathBuf};
use std::time::Duration;

use axum::http::{Method, StatusCode};
use fold_core::{AgentName, ProjectPaths, WorkerState};
use fold_daemon::services::agents::accounts;
use fold_daemon::services::agents::claude::transcript_path;
use fold_store::testing::eventually;
use serde_json::{Value, json};

use crate::acceptance_101_native_accounts::{register_native, wrap_fake};
use crate::accounts::host_accounts;
use crate::common::acceptance::{HUMAN, Harness, SLUG, WAIT};
use crate::worker_models::write_config;
use crate::worker_resume::until_state;
use crate::workers_support::FakeClaude;

const MAIN: &str = "frontend";
const LEAD: &str = "ui-lead";
const NOTE: &str = "The page split waits for the design review.";
const DAY: Duration = Duration::from_secs(24 * 60 * 60);

async fn gc(harness: &Harness, dry_run: bool) -> Value {
    let (status, report) = harness
        .socket(
            Method::POST,
            &format!("/api/v1/projects/{SLUG}/gc"),
            Some(&json!({ "dry_run": dry_run })),
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{report}");
    report
}

fn sessions_of(report: &Value) -> Vec<Value> {
    report["sessions"].as_array().unwrap().clone()
}

/// The transcript a session of the lead keeps in the native login's folder, and the folder of the same name beside it.
fn transcript_files(harness: &Harness, home: &Path, session: &str) -> (PathBuf, PathBuf) {
    let root = Path::new(harness.root()).canonicalize().unwrap();
    let start = ProjectPaths::new(&root).worker_start_dir(&AgentName::parse(LEAD).unwrap());
    let file = transcript_path(home, &start, session).unwrap();
    let folder = file.with_extension("");
    (file, folder)
}

/// The main agent, the area `web` over the label `ui`, and its lead started over the socket.
async fn start_lead(harness: &Harness) {
    harness.make_main(MAIN).await;
    harness
        .call(MAIN, "create_label", json!({"name": "ui", "color": "sage"}))
        .await;
    harness
        .call(MAIN, "define_area", json!({"name": "web", "label": "ui"}))
        .await;
    let (status, started) = harness
        .socket(
            Method::POST,
            &format!("/api/v1/projects/{SLUG}/workers"),
            Some(&json!({"role": "area_lead", "area": "web", "name": LEAD})),
        )
        .await;
    assert_eq!(status, StatusCode::CREATED, "{started}");
}

async fn stop_lead(harness: &Harness) {
    let (status, _) = harness
        .http(
            Method::POST,
            &format!("/api/v1/projects/{SLUG}/workers/{LEAD}/stop"),
            None,
            HUMAN,
        )
        .await;
    assert_eq!(status, StatusCode::OK);
    until_state(harness, LEAD, WorkerState::Stopped).await;
}

#[tokio::test]
async fn gc_removes_the_files_of_an_unused_native_session_and_the_next_start_begins_a_new_one() {
    let host = tempfile::TempDir::new().unwrap();
    let dir = host.path().join("accounts");
    let home = register_native(&dir, "studio");
    assert!(accounts::native_key(&home).is_some());
    let mut fake = FakeClaude::new("result");
    host_accounts(&mut fake, &dir, true);
    wrap_fake(&mut fake);
    let harness = Harness::start_with_launcher(fake.launcher.clone()).await;
    write_config(&harness, "account = \"studio\"\n");
    start_lead(&harness).await;
    let lead = until_state(&harness, LEAD, WorkerState::Idle).await;
    let old = lead.session_id.clone();
    let (file, folder) = transcript_files(&harness, &home, &old);
    std::fs::create_dir_all(folder.join("subagents")).unwrap();
    std::fs::write(&file, "{}\n").unwrap();
    std::fs::write(folder.join("subagents/agent-1.jsonl"), "{}\n").unwrap();
    // A link inside the session's folder is removed, never followed.
    let outside = host.path().join("outside.txt");
    std::fs::write(&outside, "keep").unwrap();
    std::os::unix::fs::symlink(&outside, folder.join("link")).unwrap();

    // A running agent keeps its session, however old.
    harness.project.clock().advance(DAY * 5).unwrap();
    let report = gc(&harness, false).await;
    assert_eq!(sessions_of(&report), Vec::<Value>::new());
    assert!(file.is_file());

    let (status, _) = harness
        .http(
            Method::POST,
            &format!("/api/v1/projects/{SLUG}/workers/{LEAD}/stop"),
            None,
            HUMAN,
        )
        .await;
    assert_eq!(status, StatusCode::OK);
    until_state(&harness, LEAD, WorkerState::Stopped).await;
    assert!(sessions_of(&gc(&harness, true).await).is_empty());

    // The window comes from the configuration.
    harness.project.clock().advance(DAY * 4).unwrap();
    write_config(&harness, "account = \"studio\"\nsession_days = 10\n");
    assert!(sessions_of(&gc(&harness, true).await).is_empty());
    write_config(&harness, "account = \"studio\"\n");

    // A dry run lists the session and removes nothing.
    let planned = gc(&harness, true).await;
    let listed = sessions_of(&planned);
    assert_eq!(listed.len(), 1, "{planned}");
    assert_eq!(listed[0]["agent"], LEAD);
    assert_eq!(listed[0]["sessions"], 1);
    assert_eq!(listed[0]["action"], "remove");
    assert_eq!(listed[0]["reason"], "unused");
    assert!(listed[0]["bytes"].as_u64().unwrap() > 0);
    assert_eq!(planned["sessions_removed"], 1);
    assert!(file.is_file() && folder.is_dir());

    // The newest main session stays, so `fld claude` can continue it.
    let records = Path::new(harness.root()).join(".fold/sessions");
    std::fs::create_dir_all(&records).unwrap();
    std::fs::write(records.join(MAIN), format!("{old}\n")).unwrap();
    let kept = gc(&harness, false).await;
    assert_eq!(sessions_of(&kept)[0]["action"], "keep", "{kept}");
    assert_eq!(sessions_of(&kept)[0]["reason"], "main_session");
    assert_eq!(kept["sessions_removed"], 0);
    assert!(file.is_file());
    std::fs::remove_file(records.join(MAIN)).unwrap();

    let removed = gc(&harness, false).await;
    assert_eq!(removed["sessions_removed"], 1, "{removed}");
    assert_eq!(sessions_of(&removed)[0]["action"], "remove");
    assert!(!file.exists() && !folder.exists());
    assert_eq!(std::fs::read_to_string(&outside).unwrap(), "keep");
    assert!(sessions_of(&gc(&harness, true).await).is_empty());

    // The lead's hand-off note reaches the new session.
    harness
        .handle
        .store
        .write(async |tx| {
            fold_store::agents::insert_handoff(tx, lead.agent_id, &old, NOTE, lead.started_at).await
        })
        .await
        .unwrap();
    // A message starts the lead again, in a new session instead of the one whose files are gone.
    harness
        .call(
            MAIN,
            "send_message",
            json!({"to": [LEAD], "body": "the plan changed"}),
        )
        .await;
    let fresh = eventually(WAIT, async || {
        let row = crate::turn_waits::worker(&harness, LEAD).await;
        if row.session_id != old && row.state.is_running() {
            Ok(row)
        } else {
            Err((row.state, row.session_id))
        }
    })
    .await;
    let runs = crate::turn_waits::until_turns(
        &fake,
        LEAD,
        "a message sent to you while you were stopped",
        1,
    )
    .await;
    let last = runs.last().unwrap();
    assert_eq!(last.flag("--session-id"), Some(fresh.session_id.as_str()));
    assert_eq!(last.flag("--resume"), None);
    assert!(
        last.stdin.iter().any(|line| line
            .contains("fold removed the files of your earlier session")
            && line.contains("Your latest hand-off note")
            && line.contains(NOTE)),
        "{:?}",
        last.stdin
    );
    let (status, workers) = harness
        .http(
            Method::GET,
            &format!("/api/v1/projects/{SLUG}/workers"),
            None,
            HUMAN,
        )
        .await;
    assert_eq!(status, StatusCode::OK);
    let previous = &workers["workers"][0]["previous_sessions"];
    assert!(
        previous
            .as_array()
            .unwrap()
            .iter()
            .any(|session| session["session_id"] == old.as_str() && session["reason"] == "lost"),
        "{previous}"
    );
}

#[tokio::test]
async fn gc_removes_only_a_worker_session_of_this_project_from_the_persons_own_claude_folder() {
    let host = tempfile::TempDir::new().unwrap();
    let config = host.path().join("claude-config");
    std::fs::create_dir_all(&config).unwrap();
    let mut fake = FakeClaude::new("result");
    fake.launcher.env.push((
        "CLAUDE_CONFIG_DIR".to_owned(),
        config.to_string_lossy().into_owned(),
    ));
    let harness = Harness::start_with_launcher(fake.launcher.clone()).await;
    start_lead(&harness).await;
    let lead = until_state(&harness, LEAD, WorkerState::Idle).await;
    let (file, folder) = transcript_files(&harness, &config, &lead.session_id);
    std::fs::create_dir_all(&folder).unwrap();
    std::fs::write(&file, "{}\n").unwrap();
    // A session no fold row names, in the same folder, and the person's own session of another project, under the lead's session id too.
    let stranger = file.with_file_name("11111111-2222-4333-8444-555555555555.jsonl");
    std::fs::write(&stranger, "{}\n").unwrap();
    let own = config
        .join("projects/-home-ana-ledger")
        .join(format!("{}.jsonl", lead.session_id));
    std::fs::create_dir_all(own.parent().unwrap()).unwrap();
    std::fs::write(&own, "{}\n").unwrap();
    let settings = config.join("settings.json");
    std::fs::write(&settings, "{}\n").unwrap();

    stop_lead(&harness).await;
    harness.project.clock().advance(DAY * 4).unwrap();
    let removed = gc(&harness, false).await;
    assert_eq!(removed["sessions_removed"], 1, "{removed}");
    assert_eq!(sessions_of(&removed)[0]["agent"], LEAD);
    assert!(!file.exists() && !folder.exists());
    assert!(stranger.is_file() && own.is_file() && settings.is_file());
}

#[tokio::test]
async fn gc_keeps_the_session_of_a_worker_that_waits_for_a_usage_limit() {
    let host = tempfile::TempDir::new().unwrap();
    let config = host.path().join("claude-config");
    std::fs::create_dir_all(&config).unwrap();
    let (mut fake, _turn) = crate::turn_waits::fake_with_turn(
        &host,
        &crate::turn_waits::limit_turn("You've hit your weekly limit · resets Mon 12:00am"),
    );
    fake.launcher.env.push((
        "CLAUDE_CONFIG_DIR".to_owned(),
        config.to_string_lossy().into_owned(),
    ));
    let harness = Harness::start_with_launcher(fake.launcher.clone()).await;
    start_lead(&harness).await;
    let lead = crate::turn_waits::until_idle(&harness, LEAD, |row| row.wait.is_some()).await;
    let (file, _) = transcript_files(&harness, &config, &lead.session_id);
    std::fs::create_dir_all(file.parent().unwrap()).unwrap();
    std::fs::write(&file, "{}\n").unwrap();

    stop_lead(&harness).await;
    assert!(
        crate::turn_waits::worker(&harness, LEAD)
            .await
            .wait
            .is_some()
    );
    harness.project.clock().advance(DAY * 4).unwrap();
    let kept = gc(&harness, false).await;
    let listed = sessions_of(&kept);
    assert_eq!(listed.len(), 1, "{kept}");
    assert_eq!(listed[0]["action"], "keep");
    assert_eq!(listed[0]["reason"], "waiting");
    assert_eq!(kept["sessions_removed"], 0);
    assert!(file.is_file());
}

#[tokio::test]
async fn a_removal_that_failed_after_its_record_is_tried_again_on_the_next_run() {
    use std::os::unix::fs::PermissionsExt;

    let host = tempfile::TempDir::new().unwrap();
    let config = host.path().join("claude-config");
    std::fs::create_dir_all(&config).unwrap();
    let mut fake = FakeClaude::new("result");
    fake.launcher.env.push((
        "CLAUDE_CONFIG_DIR".to_owned(),
        config.to_string_lossy().into_owned(),
    ));
    let harness = Harness::start_with_launcher(fake.launcher.clone()).await;
    start_lead(&harness).await;
    let lead = until_state(&harness, LEAD, WorkerState::Idle).await;
    let (file, _) = transcript_files(&harness, &config, &lead.session_id);
    let folder = file.parent().unwrap().to_owned();
    std::fs::create_dir_all(&folder).unwrap();
    std::fs::write(&file, "{}\n").unwrap();
    stop_lead(&harness).await;
    harness.project.clock().advance(DAY * 4).unwrap();

    std::fs::set_permissions(&folder, std::fs::Permissions::from_mode(0o500)).unwrap();
    let failed = gc(&harness, false).await;
    std::fs::set_permissions(&folder, std::fs::Permissions::from_mode(0o700)).unwrap();
    assert_eq!(sessions_of(&failed)[0]["reason"], "failed", "{failed}");
    assert_eq!(failed["sessions_removed"], 0);
    assert!(file.is_file());

    let removed = gc(&harness, false).await;
    assert_eq!(removed["sessions_removed"], 1, "{removed}");
    assert!(!file.exists());
    assert!(sessions_of(&gc(&harness, false).await).is_empty());
}
