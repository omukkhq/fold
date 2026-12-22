#![cfg(test)]

use std::path::Path;

use axum::http::{Method, StatusCode};
use fold_core::WorkerState;
use fold_daemon::services::agents::claude::ClaudeVersion;
use fold_store::testing::eventually;
use serde_json::{Value, json};

use crate::common::acceptance::{HUMAN, Harness, SLUG, WAIT};
use crate::worker_models::write_config;
use crate::worker_resume::until_state;
use crate::workers_support::FakeClaude;

const MAIN: &str = "frontend";

/// Area `web` over label `ui`, then a human starts its lead over HTTP; the answer is the started worker.
async fn start_lead(harness: &Harness) -> Value {
    harness.make_main(MAIN).await;
    harness
        .call(MAIN, "create_label", json!({"name": "ui", "color": "sage"}))
        .await;
    let (status, area) = harness
        .socket(
            Method::POST,
            &format!("/api/v1/projects/{SLUG}/areas"),
            Some(&json!({"name": "web", "label": "ui"})),
        )
        .await;
    assert_eq!(status, StatusCode::CREATED, "{area}");
    let (status, started) = harness
        .socket(
            Method::POST,
            &format!("/api/v1/projects/{SLUG}/workers"),
            Some(&json!({"role": "area_lead", "area": "web", "name": "ui-lead"})),
        )
        .await;
    assert_eq!(status, StatusCode::CREATED, "{started}");
    started
}

async fn listed_worker(harness: &Harness) -> Value {
    let (status, listed) = harness
        .socket(
            Method::GET,
            &format!("/api/v1/projects/{SLUG}/workers"),
            None,
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{listed}");
    listed["workers"][0].clone()
}

#[tokio::test]
async fn a_worker_shows_its_session_and_the_transcript_path_in_its_claude_folder() {
    let config = tempfile::TempDir::new().unwrap();
    let mut fake = FakeClaude::new("result");
    fake.launcher.env.push((
        "CLAUDE_CONFIG_DIR".to_owned(),
        config.path().to_string_lossy().into_owned(),
    ));
    let harness = Harness::start_with_launcher(fake.launcher.clone()).await;
    let started = start_lead(&harness).await;
    let run = eventually(WAIT, async || {
        fake.runs_of("ui-lead").into_iter().next().ok_or(())
    })
    .await;
    let session = run.flag("--session-id").unwrap().to_owned();
    assert_eq!(started["session_id"], session.as_str());
    // A worker runs in its start folder, after which Claude Code names the folder of its transcripts.
    let start = Path::new(harness.root())
        .canonicalize()
        .unwrap()
        .join(".fold/workers/ui-lead/start");
    let folder: String = start
        .to_string_lossy()
        .chars()
        .map(|c| if c.is_ascii_alphanumeric() { c } else { '-' })
        .collect();
    let expected = config
        .path()
        .join("projects")
        .join(folder)
        .join(format!("{session}.jsonl"));
    assert_eq!(started["transcript"], expected.to_string_lossy().as_ref());
    let listed = listed_worker(&harness).await;
    assert_eq!(listed["session_id"], session.as_str());
    assert_eq!(listed["transcript"], started["transcript"]);
}

#[tokio::test]
async fn the_workers_route_keeps_the_launch_settings_when_the_model_changes_or_the_process_detaches()
 {
    let mut fake = FakeClaude::new("result");
    fake.launcher.claude_version = Some(ClaudeVersion::new(2, 1, 337));
    let harness = Harness::start_with_launcher(fake.launcher.clone()).await;
    // An old config's advisor keys open and change nothing.
    write_config(
        &harness,
        "[roles.area_lead]\nmodel = \"sonnet\"\nadvisor = \"fable\"\n",
    );
    let started = start_lead(&harness).await;
    let expected = json!({
        "runtime": "claude",
        "account": "default",
        "native": false,
        "model": "sonnet",
        "running": true,
    });
    assert_eq!(started["route"], expected);
    let idle = until_state(&harness, "ui-lead", WorkerState::Idle).await;
    write_config(
        &harness,
        "[roles.area_lead]\nmodel = \"opus\"\nadvisor_enabled = false\n",
    );
    let (status, list) = harness
        .http(Method::GET, "/api/v1/projects/demo/workers", None, HUMAN)
        .await;
    assert_eq!(status, StatusCode::OK);
    let lead = &list["workers"][0];
    assert_eq!(lead["model"], idle.model.unwrap());
    assert_ne!(lead["model"], lead["route"]["model"]);
    assert_eq!(lead["route"], expected);

    let (status, _) = harness
        .http(Method::POST, "/api/v1/projects/demo/pause", None, HUMAN)
        .await;
    assert_eq!(status, StatusCode::OK);
    let paused = listed_worker(&harness).await;
    assert_eq!(paused["state"], "idle");
    assert_eq!(paused["route"]["account"], "default");
    assert_eq!(paused["route"]["running"], false);
}

#[cfg(target_os = "linux")]
async fn socket_worker_for(harness: &Harness, pid: u32) -> Value {
    use axum::body::Body;
    use axum::http::Request;
    use fold_daemon::http::socket_router;
    use fold_daemon::socket::SocketPeer;
    use http_body_util::BodyExt as _;
    use tower::ServiceExt as _;

    let request = Request::get("/api/v1/projects/demo/workers")
        .extension(SocketPeer { pid: Some(pid) })
        .body(Body::empty())
        .unwrap();
    let response = socket_router(harness.state.clone())
        .oneshot(request)
        .await
        .unwrap();
    assert_eq!(response.status(), StatusCode::OK);
    let bytes = response.into_body().collect().await.unwrap().to_bytes();
    let mut body: Value = serde_json::from_slice(&bytes).unwrap();
    body["workers"][0].take()
}

#[cfg(target_os = "linux")]
#[tokio::test]
async fn a_native_transcript_follows_its_launch_not_a_new_selection_or_a_reused_account_name() {
    use fold_core::accounts::AccountName;
    use fold_daemon::services::agents::accounts;

    use crate::acceptance_101_native_accounts::{register_native, wrap_fake};
    use crate::accounts::{choose, host_accounts};

    let host = tempfile::TempDir::new().unwrap();
    let dir = host.path().join("accounts");
    let home = register_native(&dir, "studio");
    let key = accounts::native_key(&home).unwrap();
    let mut fake = FakeClaude::new("init");
    host_accounts(&mut fake, &dir, true);
    wrap_fake(&mut fake);
    let harness = Harness::start_with_launcher(fake.launcher.clone()).await;
    write_config(&harness, "account = \"studio\"\n");
    let started = start_lead(&harness).await;
    assert_eq!(started["transcript"], Value::Null);
    let lead = until_state(&harness, "ui-lead", WorkerState::Working).await;

    assert_eq!(choose(&harness, None).await.0, StatusCode::OK);
    let (status, list) = harness
        .http(Method::GET, "/api/v1/projects/demo/workers", None, HUMAN)
        .await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(list["account"]["account"], "default");
    let row = &list["workers"][0];
    assert_eq!(row["route"]["account"], "studio");
    assert_eq!(row["route"]["running"], true);
    assert_eq!(row["transcript"], Value::Null);
    assert!(!list.to_string().contains(key));
    let mcp = harness.call(MAIN, "list_workers", json!({})).await;
    assert!(!mcp.to_string().contains(key));
    assert!(mcp["workers"][0].get("transcript").is_none());
    let worker = socket_worker_for(&harness, u32::try_from(lead.pid.unwrap()).unwrap()).await;
    assert_eq!(worker["transcript"], Value::Null);

    let owner = socket_worker_for(&harness, std::process::id()).await;
    let transcript = Path::new(owner["transcript"].as_str().unwrap());
    assert!(transcript.starts_with(home.join("projects")));
    assert!(transcript.ends_with(format!("{}.jsonl", lead.session_id)));

    let (status, stopped) = harness
        .http(
            Method::POST,
            "/api/v1/projects/demo/workers/ui-lead/stop",
            None,
            HUMAN,
        )
        .await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(stopped["route"]["account"], "studio");
    assert_eq!(stopped["route"]["running"], false);
    assert_eq!(stopped["transcript"], Value::Null);
    assert_eq!(
        socket_worker_for(&harness, std::process::id()).await["transcript"],
        owner["transcript"]
    );

    let projects = home.join("projects");
    std::os::unix::fs::symlink(host.path().join("claude-config"), &projects).unwrap();
    assert_eq!(
        socket_worker_for(&harness, std::process::id()).await["transcript"],
        Value::Null
    );
    std::fs::remove_file(projects).unwrap();
    accounts::remove(&dir, &AccountName::parse("studio").unwrap()).unwrap();
    register_native(&dir, "studio");
    let replaced = socket_worker_for(&harness, std::process::id()).await;
    assert_eq!(replaced["transcript"], Value::Null);
    assert_eq!(replaced["route"]["account"], "studio");
    assert_eq!(replaced["route"]["running"], false);
}

#[tokio::test]
async fn a_worker_whose_claude_folder_is_unknown_has_no_transcript_path() {
    let fake = FakeClaude::new("result");
    let harness = Harness::start_with_launcher(fake.launcher.clone()).await;
    let started = start_lead(&harness).await;
    assert!(
        started["session_id"]
            .as_str()
            .is_some_and(|id| id.len() == 36)
    );
    assert_eq!(started["transcript"], Value::Null);
    assert_eq!(listed_worker(&harness).await["transcript"], Value::Null);
}
