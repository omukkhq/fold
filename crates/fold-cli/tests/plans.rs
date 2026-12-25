#![cfg(test)]

use std::collections::BTreeMap;
use std::process::Output;
use std::sync::Arc;

use fold_core::policy::PlanRoute;
use fold_core::tasks::amendments::{CandidateKind, Exposure, Operation};
use fold_core::tasks::goals::{GoalDecisionAction, GoalDraft};
use fold_core::tasks::{PlanRef, PlannedChecklistItem, PlannedTask};
use fold_core::{
    Actor, AgentActor, AgentName, GoalId, HumanName, ManualClock, MilestoneId, Role, Tag,
    TaskDescription, TaskId, TaskKind, TaskTitle, WorkerName,
};
use fold_daemon::http::candidates::{GoalHistoryView, MilestoneReplansView};
use fold_daemon::services::agents::Launcher;
use fold_daemon::services::projects::DEFAULT_SESSION_LIFETIME;
use fold_daemon::services::tasks::{PlanOptions, PlanSource, ReplanInput};
use fold_daemon::{Daemon, DaemonConfig, RunningDaemon};
use fold_store::tasks::candidates::MilestoneScope;
use fold_store::tasks::goals;
use serde_json::{Value, json};

use crate::common::Host;
use crate::roles::{give_main_tag, give_role, lead_frontend_area, work_labels_of};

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
async fn with_main(host: &Host) -> (RunningDaemon, Actor) {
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
    (daemon, main)
}

async fn with_plans(host: &Host) -> RunningDaemon {
    let (daemon, main) = with_main(host).await;
    let project = daemon.state().projects.handles().pop().unwrap();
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
            expected_paths: Vec::new(),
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
                    exposure: Default::default(),
                    preview_digest: None,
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

fn frontend_task(key: &str, parent: Option<TaskId>) -> PlannedTask {
    PlannedTask {
        key: key.to_owned(),
        title: TaskTitle::parse(&format!("Build {key}")).unwrap(),
        description: TaskDescription::new(format!("Implement the {key} part.")),
        labels: work_labels_of("frontend"),
        kind: TaskKind::Proposal,
        needs: Vec::new(),
        parent: parent.map(PlanRef::Existing),
        human_review: None,
        hold: None,
        checklist: Vec::new(),
        main_approves: false,
        feature: false,
        expected_paths: Vec::new(),
    }
}

fn milestone_options(name: &str, revision: u32) -> PlanOptions {
    PlanOptions {
        name: name.to_owned(),
        expected_version: 0,
        request_key: name.to_owned(),
        draft_digest: None,
        summary: format!("Work on {name}"),
        scope: Some(MilestoneScope {
            goal: "G-1".parse().unwrap(),
            goal_version: 1,
            milestone: "MS-1".parse().unwrap(),
            expected_plan_revision: revision,
        }),
        thread: None,
        dry_run: false,
        approval: None,
        kind: CandidateKind::Plan,
        reason: None,
        exposure: Default::default(),
        criteria: Vec::new(),
        operations: Vec::new(),
        preview_digest: None,
    }
}

/// `fld plan show` of a split that supervised main published under the goal's delegation names its kind, route, reason, served criteria and operation, and no person as the approver.
#[tokio::test]
async fn showing_a_delegated_split_names_its_route_and_operations() {
    let host = Host::new().await;
    let (daemon, main) = with_main(&host).await;
    let project = daemon.state().projects.handles().pop().unwrap();
    lead_frontend_area(&project.store).await;
    let draft: GoalDraft = serde_json::from_value(json!({
        "outcome": "Keep an offline edit",
        "rationale": "Work through network outages.", "constraints": [], "exclusions": [],
        "criteria": [{"key": "saved", "required": true, "proof": "human", "expect": "The edit survives a restart", "target": "editor"}],
        "milestones": [{"key": "local", "outcome": "Save offline", "criteria": ["saved"], "needs": []}],
        "delegation": {
            "operations": ["publish", "split"], "areas": ["frontend-work"], "kinds": ["proposal"],
            "human_review_areas": [], "allow_main_approves": false,
            "limits": {"max_tasks_per_revision": 4, "max_revisions": 10, "max_retries": 1},
            "payers": ["work"], "max_spend_micro_usd": 5_000_000, "external_resources": ["hosted queue"]
        }
    }))
    .unwrap();
    let goal: GoalId = "G-1".parse().unwrap();
    project
        .tasks
        .draft_goal(&main, None, 0, "draft", &draft)
        .await
        .unwrap();
    project
        .tasks
        .submit_goal(&main, goal, 1, "submit")
        .await
        .unwrap();
    let ana = Actor::human(HumanName::parse("ana").unwrap());
    let mut conn = project.store.read().acquire().await.unwrap();
    let digest = goals::delegation(&mut conn, goal, 1)
        .await
        .unwrap()
        .expect("the version proposes terms")
        .digest;
    drop(conn);
    project
        .tasks
        .decide_goal(
            &ana,
            goal,
            1,
            "approve",
            GoalDecisionAction::ApproveWithDelegation { digest },
            None,
        )
        .await
        .unwrap();
    let registry = Some(&daemon.state().registry);
    let first = project
        .tasks
        .prepare_plan(
            &main,
            PlanSource::Direct(vec![frontend_task("store", None)], BTreeMap::new()),
            milestone_options("offline", 0),
            registry,
        )
        .await
        .unwrap();
    assert_eq!(first.route, Some(PlanRoute::Delegated));
    let store: TaskId = "T-1".parse().unwrap();
    let split = project
        .tasks
        .propose_replan(
            &main,
            ReplanInput {
                scope: milestone_options("split", 1).scope.unwrap(),
                name: "split".to_owned(),
                expected_version: 0,
                request_key: "split".to_owned(),
                summary: "Split the store".to_owned(),
                reason: "The store has two parts.".to_owned(),
                criteria: vec!["saved".to_owned()],
                operations: vec![Operation::Split {
                    task: store,
                    into: vec!["disk".to_owned()],
                }],
                tasks: vec![frontend_task("disk", Some(store))],
                models: BTreeMap::new(),
                exposure: Exposure {
                    payers: ["work".to_owned()].into(),
                    spend_micro_usd: Some(2_500_000),
                    external_resources: ["hosted queue".to_owned()].into(),
                    ..Exposure::default()
                },
                thread: None,
                dry_run: false,
                approval: None,
                preview_digest: None,
            },
            registry,
        )
        .await
        .unwrap();
    assert_eq!(split.route, Some(PlanRoute::Delegated));

    let show = success(&host, &["plan", "show", "split", "--version", "1"]).await;
    for text in [
        "split v1  published under the goal's delegation",
        "G-1 v1 · MS-1 · based on plan revision 1",
        "amendment · route: delegated under G-1 v1",
        "why: The store has two parts.",
        "serves: saved",
        "1. split T-1 into disk",
        "brings in: payers work · external resources hosted queue · spending $2.50",
        "published under the delegation by @main",
        "reason: The delegation of G-1 v1 covers an amendment of MS-1 (split).",
        "disk → T-2",
    ] {
        assert!(show.contains(text), "{text}: {show}");
    }
    assert!(!show.contains("beyond the delegation"), "{show}");
    assert!(!show.contains("@ana"), "{show}");

    // The CLI reads the milestone's revisions and the goal's history as HTTP and MCP serve them.
    let milestone: MilestoneId = "MS-1".parse().unwrap();
    let (revision, revisions) = project.tasks.milestone_replans(milestone).await.unwrap();
    let served =
        serde_json::to_value(MilestoneReplansView::new(milestone, revision, revisions).unwrap())
            .unwrap();
    let read: Value =
        serde_json::from_str(&success(&host, &["milestone", "replans", "MS-1", "--json"]).await)
            .unwrap();
    assert_eq!(read, served);
    let replans = success(&host, &["milestone", "replans", "MS-1"]).await;
    for text in [
        "MS-1  revision 2",
        "revision 1  offline v1 · plan · delegated",
        "revision 2  split v1 · amendment · delegated",
        "published by @main",
        "reason: The store has two parts.",
        "brings in: payers work · external resources hosted queue · spending $2.50",
        "split T-1 into disk",
        "tasks: T-2",
    ] {
        assert!(replans.contains(text), "{text}: {replans}");
    }
    let (rows, next) = project.tasks.goal_history(goal, None, None).await.unwrap();
    let served = serde_json::to_value(GoalHistoryView::new(goal, rows, next).unwrap()).unwrap();
    let read: Value =
        serde_json::from_str(&success(&host, &["goal", "history", "G-1", "--json"]).await).unwrap();
    assert_eq!(read, served);
    let kinds: Vec<&str> = read["entries"]
        .as_array()
        .unwrap()
        .iter()
        .map(|entry| entry["kind"].as_str().unwrap())
        .collect();
    assert_eq!(
        kinds,
        [
            "version",
            "submitted",
            "approved",
            "delegation_granted",
            "plan_published",
            "plan_published"
        ]
    );
    let history = success(&host, &["goal", "history", "G-1"]).await;
    for text in [
        "v1 saved",
        "v1 approved",
        "v1 delegation granted",
        "by @ana",
        "MS-1 revision 1 published (delegated) · offline v1",
        "MS-1 revision 2 published (delegated) · split v1",
    ] {
        assert!(history.contains(text), "{text}: {history}");
    }
    let page = success(&host, &["goal", "history", "G-1", "--limit", "2"]).await;
    assert!(
        page.contains("more: fld goal history G-1 --after 2 --limit 2"),
        "{page}"
    );
    daemon.shutdown().await;
}

/// `fld goal adopt` prints the preview of exactly the named tasks, asks before it adopts them, refuses a revision that is no longer the milestone's, and gives the same receipt on a retry.
#[tokio::test]
async fn adopting_tasks_shows_their_preview_and_asks_first() {
    let host = Host::new().await;
    let (daemon, main) = with_main(&host).await;
    let project = daemon.state().projects.handles().pop().unwrap();
    lead_frontend_area(&project.store).await;
    let ana = Actor::human(HumanName::parse("ana").unwrap());
    // Thirty tasks, so the list of their ids is longer than a request key may be.
    for part in 1..=30 {
        let title = if part == 1 {
            "Write the export".to_owned()
        } else {
            format!("Write export part {part}")
        };
        project
            .tasks
            .create_task(
                &ana,
                fold_daemon::services::tasks::CreateTask {
                    title: TaskTitle::parse(&title).unwrap(),
                    description: TaskDescription::new("Export the edits."),
                    labels: work_labels_of("frontend"),
                },
            )
            .await
            .unwrap();
    }
    let all: Vec<String> = (1..=30).map(|n| format!("T-{n}")).collect();
    let all = all.join(",");
    let draft: GoalDraft = serde_json::from_value(json!({
        "outcome": "Export the edits", "rationale": "", "constraints": [], "exclusions": [],
        "criteria": [{"key": "export", "required": true, "proof": "human", "expect": "The file opens", "target": "export"}],
        "milestones": [{"key": "export", "outcome": "Export", "criteria": ["export"], "needs": []}]
    }))
    .unwrap();
    let goal: GoalId = "G-1".parse().unwrap();
    project
        .tasks
        .draft_goal(&main, None, 0, "draft", &draft)
        .await
        .unwrap();
    project
        .tasks
        .submit_goal(&main, goal, 1, "submit")
        .await
        .unwrap();
    project
        .tasks
        .decide_goal(&ana, goal, 1, "approve", GoalDecisionAction::Approve, None)
        .await
        .unwrap();

    let adopt = [
        "goal",
        "adopt",
        "MS-1",
        "--tasks",
        &all,
        "--revision",
        "0",
        "--reason",
        "The export serves the goal.",
    ];
    let mut preview = adopt.to_vec();
    preview[4] = "T-1";
    preview.push("--preview");
    let shown = success(&host, &preview).await;
    assert!(
        shown.contains("Adopt into MS-1 of G-1 v1 at plan revision 0"),
        "{shown}"
    );
    assert!(shown.contains("T-1  Write the export · to do"), "{shown}");
    assert!(shown.contains("area frontend-work"), "{shown}");

    let asked = run(&host, &adopt).await;
    assert!(!asked.status.success(), "{asked:?}");
    let error = String::from_utf8_lossy(&asked.stderr);
    assert!(error.contains("records a person's approval"), "{error}");
    let mut stale = adopt.to_vec();
    stale[6] = "4";
    stale.push("--yes");
    let refused = run(&host, &stale).await;
    assert!(!refused.status.success(), "{refused:?}");
    let error = String::from_utf8_lossy(&refused.stderr);
    assert!(error.contains("plan_version_stale"), "{error}");

    let mut yes = adopt.to_vec();
    yes.push("--yes");
    let adopted = success(&host, &yes).await;
    for text in [
        "approved and published  Adopt T-1, T-2, T-3, T-4, T-5 and 25 more tasks into MS-1",
        "adoption · route: a person decides",
        "why: The export serves the goal.",
        "1. adopt T-1",
        "30. adopt T-30",
        "T-1 → T-1",
        "T-30 → T-30",
    ] {
        assert!(adopted.contains(text), "{text}: {adopted}");
    }
    // A retry prints the new preview, which shows the task as owned, then the same receipt.
    let receipt = |text: &str| text[text.find("adopt-MS-1-").unwrap()..].to_owned();
    let again = success(&host, &yes).await;
    assert!(
        again.contains("owned by MS-1: cannot be adopted"),
        "{again}"
    );
    assert_eq!(receipt(&again), receipt(&adopted));
    drop(daemon);
}
