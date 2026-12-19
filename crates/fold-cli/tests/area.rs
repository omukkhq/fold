#![cfg(test)]

use std::process::Output;
use std::sync::Arc;

use fold_core::ManualClock;
use fold_daemon::services::agents::Launcher;
use fold_daemon::services::projects::DEFAULT_SESSION_LIFETIME;
use fold_daemon::{Daemon, DaemonConfig};
use serde_json::{Value, json};

use crate::common::Host;
use crate::roles::lead_frontend_area;

async fn run(host: &Host, args: &[&str]) -> Output {
    host.fold(args, &host.root)
        .env("FOLD_HUMAN", "ana")
        .output()
        .await
        .unwrap()
}

async fn shown(host: &Host) -> Value {
    let output = run(host, &["area", "show", "frontend-work", "--json"]).await;
    assert!(output.status.success(), "{output:?}");
    let areas: Value = serde_json::from_slice(&output.stdout).unwrap();
    areas["areas"]
        .as_array()
        .unwrap()
        .iter()
        .find(|area| area["name"] == "frontend-work")
        .unwrap()
        .clone()
}

#[tokio::test]
async fn fld_area_set_sends_its_flags_to_the_areas_route() {
    let host = Host::new().await;
    let daemon = Daemon::start_with(
        DaemonConfig {
            listen: "127.0.0.1:0".parse().unwrap(),
            socket: host.default_socket(),
            data_dir: host.data_home().join("fold"),
            runtime_dir: host.runtime_base().join("fold"),
            web_dir: None,
            session_lifetime: DEFAULT_SESSION_LIFETIME,
        },
        Arc::new(ManualClock::new()),
        Launcher {
            claude: host.dir.path().join("no-claude"),
            ..Launcher::default()
        },
    )
    .await
    .unwrap();
    let project = daemon.state().projects.handles().pop().unwrap();
    lead_frontend_area(&project.store).await;

    let set = run(
        &host,
        &[
            "area",
            "set",
            "frontend-work",
            "--model",
            "openai-codex/gpt-5",
            "--mcp",
            "fold,pencil",
            "--advisor",
            "fable",
        ],
    )
    .await;
    assert!(set.status.success(), "{set:?}");
    let text = String::from_utf8(set.stdout).unwrap();
    assert!(text.contains("  model: openai-codex/gpt-5\n"), "{text}");
    assert!(text.contains("  advisor: fable\n"), "{text}");
    assert!(text.contains("  mcp: fold, pencil\n"), "{text}");
    let area = shown(&host).await;
    assert_eq!(area["model"], "openai-codex/gpt-5", "{area}");
    assert_eq!(area["advisor"], "fable", "{area}");
    assert_eq!(area["mcp"], json!(["fold", "pencil"]), "{area}");

    let cleared = run(
        &host,
        &[
            "area",
            "set",
            "frontend-work",
            "--clear-mcp",
            "--clear-advisor",
        ],
    )
    .await;
    assert!(cleared.status.success(), "{cleared:?}");
    let area = shown(&host).await;
    assert_eq!(area["model"], "openai-codex/gpt-5", "{area}");
    assert!(area["advisor"].is_null(), "{area}");
    assert!(area["mcp"].is_null(), "{area}");

    let show = run(&host, &["area", "show", "frontend-work"]).await;
    assert!(show.status.success(), "{show:?}");
    let text = String::from_utf8(show.stdout).unwrap();
    assert!(text.contains("  mcp: the role's servers\n"), "{text}");
    let missing = run(&host, &["area", "set", "docs", "--model", "opus"]).await;
    assert!(!missing.status.success());
    let error = String::from_utf8_lossy(&missing.stderr);
    assert!(error.contains("area_not_found"), "{error}");
    daemon.shutdown().await;
}
