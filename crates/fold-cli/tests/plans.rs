#![cfg(test)]

use std::collections::BTreeMap;
use std::process::Output;
use std::sync::Arc;

use fold_core::tasks::amendments::CandidateKind;
use fold_core::tasks::{PlannedChecklistItem, PlannedTask};
use fold_core::{
    Actor, AgentActor, AgentName, ManualClock, Role, Tag, TaskDescription, TaskKind, TaskTitle,
    WorkerName,
};
use fold_daemon::services::agents::Launcher;
use fold_daemon::services::projects::DEFAULT_SESSION_LIFETIME;
use fold_daemon::services::tasks::{PlanOptions, PlanSource};
use fold_daemon::{Daemon, DaemonConfig, RunningDaemon};
use serde_json::{Value, json};

use crate::common::Host;
use crate::roles::{give_main_tag, give_role};

async fn run(host: &Host, args: &[&str]) -> Output {
    host.fold(args, &host.root)
        .env("FOLD_HUMAN", "ana")
        .output()
        .await
        .unwrap()
}

async fn success(host: &Host, args: &[&str]) -> String {
    let output = run(host, args).await;
    assert!(output.status.success(), "{args:?}: {output:?}");
    String::from_utf8(output.stdout).unwrap()
}

/// The daemon serves real CLI requests. The supervised main has a stopped worker row and
/// prepares its plans through the same service as its adapter, without launching a model.
async fn with_plans(host: &Host) -> RunningDaemon {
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
    give_role(&project.store, "main", Role::Main, None).await;
    give_main_tag(&project.store, "main").await;
    let agent = AgentName::parse("main").unwrap();
    let main = Actor::Agent(AgentActor {
        worker: WorkerName::main(&agent),
        agent,
        tags: vec![Tag::parse("main").unwrap()],
    });
    for name in ["sync", "offline"] {
        let task = PlannedTask {
            key: "save".to_owned(),
            title: TaskTitle::parse("Persist edits").unwrap(),
            description: TaskDescription::new("Acceptance:\nRestart safely"),
            labels: Vec::new(),
            kind: TaskKind::Proposal,
            needs: Vec::new(),
            parent: None,
            human_review: None,
            hold: Some("Confirm storage limit".to_owned()),
            checklist: vec![PlannedChecklistItem {
                text: "Reopen".to_owned(),
                checklist: Some("Recovery".to_owned()),
            }],
            main_approves: false,
            feature: false,
        };
        let preview = project
            .tasks
            .prepare_plan(
                &main,
                PlanSource::Direct(
                    vec![task],
                    BTreeMap::from([("save".to_owned(), "opus".to_owned())]),
                ),
                PlanOptions {
                    name: name.to_owned(),
                    expected_version: 0,
                    request_key: format!("stage-{name}"),
                    draft_digest: None,
                    summary: format!("Work on {name}"),
                    scope: None,
                    thread: None,
                    dry_run: false,
                    approval: None,
                    kind: CandidateKind::Plan,
                    reason: None,
                    criteria: Vec::new(),
                    operations: Vec::new(),
                },
                Some(&daemon.state().registry),
            )
            .await
            .unwrap();
        assert!(preview.candidate.unwrap().decision.is_none());
    }
    daemon
}

#[tokio::test]
async fn plan_commands_keep_the_project_filter_and_exact_decision_receipts() {
    let host = Host::new().await;
    let daemon = with_plans(&host).await;
    let first = success(
        &host,
        &[
            "plan",
            "list",
            "--pending-only",
            "--limit",
            "1",
            "--project",
            ".",
            "--socket",
            daemon.socket_path().to_str().unwrap(),
        ],
    )
    .await;
    assert!(first.contains("offline v1  awaiting approval"), "{first}");
    assert!(
        first.contains("fld plan show offline --version 1 --project . --socket "),
        "{first}"
    );
    assert!(
        first.contains(
            "fld plan list --pending-only --after offline --limit 1 --project . --socket "
        ),
        "{first}"
    );
    assert!(!first.contains("sync v1"), "{first}");
    let last = success(
        &host,
        &[
            "plan",
            "list",
            "--after",
            "offline",
            "--pending-only",
            "--json",
        ],
    )
    .await;
    let page: Value = serde_json::from_str(&last).unwrap();
    assert_eq!(page["plans"][0]["name"], "sync");
    assert!(page["next"].is_null());

    let show = ["plan", "show", "offline", "--version", "1"];
    let frozen = success(&host, &show).await;
    for text in [
        "save (proposal)  Persist edits",
        "Acceptance:\\nRestart safely",
        "hold: Confirm storage limit",
        "model: opus",
        "Recovery: Reopen",
    ] {
        assert!(frozen.contains(text), "{frozen}");
    }
    let approve = ["plan", "approve", "offline", "--version", "1"];
    let receipt = success(&host, &approve).await;
    assert!(receipt.contains("approved and published"), "{receipt}");
    assert!(receipt.contains("decision by @ana"), "{receipt}");
    assert!(receipt.contains("save → T-1"), "{receipt}");
    assert_eq!(success(&host, &approve).await, receipt);
    assert_eq!(success(&host, &show).await, receipt);

    let reason = "Add reconnect checks";
    let returned = success(
        &host,
        &[
            "plan",
            "return",
            "sync",
            "--version",
            "1",
            "--reason",
            reason,
            "--json",
        ],
    )
    .await;
    let view: Value = serde_json::from_str(&returned).unwrap();
    let decision = &view["summary"]["decision"];
    assert_eq!(decision["action"], "request_changes");
    assert_eq!(decision["reason"], reason);
    assert_eq!(decision["tasks"], json!([]));
    let conflict = run(&host, &["plan", "approve", "sync", "--version", "1"]).await;
    assert!(
        !conflict.status.success() && conflict.stdout.is_empty(),
        "{conflict:?}"
    );
    assert!(
        String::from_utf8_lossy(&conflict.stderr).contains("plan_decision_conflict"),
        "{conflict:?}"
    );
    let pending = success(&host, &["plan", "list", "--pending-only", "--json"]).await;
    assert_eq!(
        serde_json::from_str::<Value>(&pending).unwrap(),
        json!({"plans":[], "next":null})
    );
    daemon.shutdown().await;
}

#[tokio::test]
async fn deciding_requires_an_exact_version_and_returning_requires_a_reason() {
    let host = Host::new().await;
    for args in [
        &["plan", "show", "offline"][..],
        &["plan", "approve", "offline"],
        &["plan", "return", "offline", "--version", "1"],
    ] {
        let rejected = run(&host, args).await;
        assert_eq!(rejected.status.code(), Some(2), "{rejected:?}");
        assert!(rejected.stdout.is_empty());
    }
    assert!(!host.default_socket().exists());
}
