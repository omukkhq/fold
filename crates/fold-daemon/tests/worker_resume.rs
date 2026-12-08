#![cfg(test)]

use crate::common::roles::give_role;
use fold_core::roles::Role;
use std::time::Duration;

use fold_core::events::types;
use fold_core::reviews::Verdict;
use fold_core::{Actor, AgentName, HumanName, LiveEvent, WorkerState, codes};
use fold_daemon::services::events::EventBus;
use fold_daemon::services::reviews::ReviewService;
use fold_daemon::services::workspaces::WorkspaceService;
use fold_store::agents::WorkerProcessRow;
use fold_store::testing::eventually;
use serde_json::{Value, json};

use crate::common::acceptance::{Harness, SLUG, StoredEvent, WAIT, Work};
use crate::workers_support::{FakeClaude, Run};

pub const MAIN: &str = "frontend";
pub const TASK_WORKER: &str = "web-worker";

pub async fn worker(harness: &Harness, agent: &str) -> WorkerProcessRow {
    harness
        .handle
        .agents()
        .get_worker(&AgentName::parse(agent).unwrap())
        .await
        .unwrap()
}

pub async fn until_state(harness: &Harness, agent: &str, state: WorkerState) -> WorkerProcessRow {
    eventually(WAIT, async || {
        let row = worker(harness, agent).await;
        if row.state == state {
            Ok(row)
        } else {
            Err(row.state)
        }
    })
    .await
}

/// The runs of `agent` once there are `count` of them and the newest has read its first turn.
pub async fn until_runs(fake: &FakeClaude, agent: &str, count: usize) -> Vec<Run> {
    eventually(WAIT, async || {
        let runs = fake.runs_of(agent);
        match runs.last() {
            Some(last) if runs.len() == count && last.stdin.len() >= 2 => Ok(runs),
            _ => Err(runs.len()),
        }
    })
    .await
}

/// The data of every stored `worker.resumed`, once there are `count`.
async fn until_resumed(harness: &Harness, count: usize) -> Vec<(Option<String>, Value)> {
    eventually(WAIT, async || {
        let resumed: Vec<(Option<String>, Value)> = harness
            .events()
            .await
            .into_iter()
            .filter(|event| event.kind == "worker.resumed")
            .map(|event| (event.proposal, event.data))
            .collect();
        if resumed.len() == count {
            Ok(resumed)
        } else {
            Err(resumed.len())
        }
    })
    .await
}

/// Area `web` over label `ui` with one task per title, its lead `web-lead`, and the task worker `web-worker` that the lead started for every task, connected and waiting for work. `review` is a reviewer.
pub async fn task_worker_for(fake: &FakeClaude, titles: &[&str], state: WorkerState) -> Harness {
    let mut harness = Harness::start_with_launcher(fake.launcher.clone()).await;
    harness.make_main(MAIN).await;
    give_role(&harness.handle.store, "review", Role::Reviewer, None).await;
    harness
        .call(MAIN, "create_label", json!({"name": "ui", "color": "sage"}))
        .await;
    harness
        .call(MAIN, "define_area", json!({"name": "web", "label": "ui"}))
        .await;
    let mut tasks = Vec::new();
    for title in titles {
        let created = harness
            .call(
                MAIN,
                "create_task",
                json!({"title": title, "labels": ["ui"]}),
            )
            .await;
        tasks.push(created["id"].clone());
    }
    harness
        .call(
            MAIN,
            "start_worker",
            json!({"role": "area_lead", "area": "web"}),
        )
        .await;
    harness.connect("web-lead").await;
    let started = harness
        .call(
            "web-lead",
            "start_worker",
            json!({"role": "task_worker", "tasks": tasks}),
        )
        .await;
    assert_eq!(started["worker"]["name"], TASK_WORKER);
    until_state(&harness, TASK_WORKER, state).await;
    harness.connect(TASK_WORKER).await;
    harness
}

/// [`task_worker_for`] one task `T-1`, for which the task worker writes `files` in its workspace and proposes `P-1`, after which fold stops it.
pub async fn proposed_by_a_task_worker(
    fake: &FakeClaude,
    files: &[(&str, &str)],
) -> (Harness, Work) {
    let harness = task_worker_for(fake, &["Draw the page"], WorkerState::Idle).await;
    let work = harness.start_work(TASK_WORKER, "T-1").await;
    work.write(files);
    let proposal = harness.propose(TASK_WORKER, &work, "Draw the page").await;
    assert_eq!(proposal, "P-1");
    until_state(&harness, TASK_WORKER, WorkerState::Stopped).await;
    (harness, work)
}

/// `review` reads `proposal` and asks for changes on the version it read.
pub async fn request_changes(harness: &Harness, proposal: &str, body: &str) {
    let version = harness.version_of("review", proposal).await;
    harness
        .call(
            "review",
            "submit_review",
            json!({"id": proposal, "version": version, "verdict": "request_changes", "body": body}),
        )
        .await;
}

/// The position of the first stored event of `kind` for which `pick` holds.
fn position(events: &[StoredEvent], kind: &str, pick: impl Fn(&StoredEvent) -> bool) -> usize {
    events
        .iter()
        .position(|event| event.kind == kind && pick(event))
        .unwrap_or_else(|| panic!("no {kind}"))
}

/// The task worker records its workspace and sends the next version of `P-1`.
pub async fn post_next_version(harness: &Harness, work: &Work) {
    harness
        .call(
            TASK_WORKER,
            "record_changes",
            json!({"ws": work.workspace, "message": "Address the review"}),
        )
        .await;
    let updated = harness
        .call(
            TASK_WORKER,
            "update_proposal",
            json!({"intent": "Make the change the task asks for.", "id": "P-1"}),
        )
        .await;
    assert_eq!(updated["version"], "v2", "{updated}");
}

#[tokio::test]
async fn requested_changes_resume_the_stopped_task_worker_with_the_comments_until_it_posts_version_2()
 {
    let fake = FakeClaude::new("result");
    let (harness, work) = proposed_by_a_task_worker(&fake, &[("page.html", "<p>page</p>\n")]).await;
    let stopped = worker(&harness, TASK_WORKER).await;
    harness
        .call(
            "review",
            "submit_review",
            json!({
                "id": "P-1",
                "version": 1,
                "verdict": "request_changes",
                "body": "Split the page.",
                "comments": [{"path": "page.html", "side": "new", "start_line": 1, "end_line": 1, "body": "Use a heading."}]
            }),
        )
        .await;

    let runs = until_runs(&fake, TASK_WORKER, 2).await;
    let resumed_run = &runs[1];
    assert_eq!(
        resumed_run.flag("--resume"),
        Some(stopped.session_id.as_str())
    );
    let turn = &resumed_run.stdin[1];
    for wanted in [
        "P-1 v1 for T-1: changes requested",
        &format!("Your task workspace is {}", work.workspace),
        "Split the page.",
        "page.html:1 (review): Use a heading.",
        "update_proposal for P-1 to send v2",
    ] {
        assert!(turn.contains(wanted), "{wanted} in {turn}");
    }
    let resumed = until_resumed(&harness, 1).await;
    assert_eq!(resumed[0].0.as_deref(), Some("P-1"));
    assert_eq!(
        resumed[0].1,
        json!({"agent": TASK_WORKER, "proposal": "P-1", "version": 1, "reason": "changes", "resumed": true})
    );
    let running = until_state(&harness, TASK_WORKER, WorkerState::Idle).await;
    assert_eq!(running.tasks.len(), 1);
    assert_eq!(running.session_id, stopped.session_id);

    work.write(&[("page.html", "<h1>Page</h1>\n<p>page</p>\n")]);
    post_next_version(&harness, &work).await;
    let done = until_state(&harness, TASK_WORKER, WorkerState::Stopped).await;
    assert_eq!(done.exit_code, Some(0));
    let view = harness
        .call("review", "get_proposal", json!({"id": "P-1"}))
        .await;
    assert_eq!(view["version"], "v2", "{view}");
    assert_eq!(view["task"]["status"], "review", "{view}");
    assert!(
        view["reviews"]
            .as_array()
            .unwrap()
            .iter()
            .all(|review| review["version"] == "v1"),
        "the new version starts unapproved: {view}"
    );
}

/// A conflict at integration never goes back to the author: with no reviewer that holds the review claim and no review lead, fold tells the main agent, and the stopped task worker stays stopped.
#[tokio::test]
async fn a_conflict_at_integration_leaves_the_stopped_task_worker_alone() {
    let fake = FakeClaude::new("result");
    let (harness, _work) =
        proposed_by_a_task_worker(&fake, &[("README.md", "# demo: the page\n")]).await;
    let other = harness.create_task(MAIN, "Name the endpoint").await;
    let theirs = harness.start_work(MAIN, &other).await;
    theirs.write(&[("README.md", "# demo: the endpoint\n")]);
    let their_proposal = harness.propose(MAIN, &theirs, "Name the endpoint").await;
    harness.approve(&their_proposal).await;
    harness.approve("P-1").await;
    harness
        .call(
            "review",
            "integrate_proposal",
            json!({"id": their_proposal}),
        )
        .await;
    let refused = harness
        .refused("review", "integrate_proposal", json!({"id": "P-1"}))
        .await;
    assert_eq!(refused["code"], codes::INTEGRATION_CONFLICTED);

    let notice = eventually(WAIT, async || {
        let inbox = harness.call(MAIN, "get_inbox", json!({})).await;
        inbox["messages"]
            .as_array()
            .and_then(|messages| {
                messages
                    .iter()
                    .find(|message| {
                        message
                            .to_string()
                            .contains("P-1 v1 for T-1 conflicts with main")
                    })
                    .cloned()
            })
            .ok_or(())
    })
    .await;
    assert!(
        notice
            .to_string()
            .contains("start one for P-1 with start_worker"),
        "{notice}"
    );
    assert_eq!(fake.runs_of(TASK_WORKER).len(), 1);
    assert_eq!(
        worker(&harness, TASK_WORKER).await.state,
        WorkerState::Stopped
    );
    assert!(
        harness
            .events()
            .await
            .iter()
            .all(|event| event.kind != "worker.resumed")
    );
}

/// The ids of the integration runs that ended with `checks.finished`, oldest first.
async fn ended_integration_runs(harness: &Harness) -> Vec<String> {
    harness
        .events()
        .await
        .into_iter()
        .filter(|event| event.kind == "checks.finished" && event.data["stage"] == "integration")
        .filter_map(|event| event.data["run"].as_str().map(str::to_owned))
        .collect()
}

/// A first setup failure at integration keeps the version with its approvals and owes the author nothing; the second sends it back, and only that one resumes the author.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn only_the_second_setup_failure_at_integration_resumes_the_author() {
    let fake = FakeClaude::new("result");
    let checks = "[setup]\nrun = \"exit 1\"\n\n[[check]]\nname = \"e2e\"\nrun = \"true\"\nstage = \"integration\"\n";
    let (harness, _work) = proposed_by_a_task_worker(
        &fake,
        &[("page.html", "<p>page</p>\n"), ("fold-checks.toml", checks)],
    )
    .await;
    harness.approve("P-1").await;
    let integrate = async |path: &str, body: Value| {
        let (status, answer) = harness
            .http(
                axum::http::Method::POST,
                &format!("/api/v1/projects/{SLUG}/proposals/P-1/{path}"),
                Some(&body),
                crate::common::acceptance::HUMAN,
            )
            .await;
        assert!(status.is_success(), "{path}: {answer}");
    };
    integrate(
        "reviews",
        json!({"version": 1, "verdict": "approve", "body": "Looks right."}),
    )
    .await;
    integrate("integrate", json!({"expected_version": 1})).await;
    eventually(WAIT, async || {
        let view = harness
            .call("review", "get_proposal", json!({"id": "P-1"}))
            .await;
        let ended = ended_integration_runs(&harness).await.len();
        if ended == 1 && view["integration_queued"] == false {
            Ok(())
        } else {
            Err(view)
        }
    })
    .await;
    let view = harness
        .call("review", "get_proposal", json!({"id": "P-1"}))
        .await;
    assert_eq!(view["checks_failed"], false, "{view}");

    integrate("integrate", json!({"expected_version": 1})).await;
    eventually(WAIT, async || {
        let view = harness
            .call("review", "get_proposal", json!({"id": "P-1"}))
            .await;
        if view["checks_failed"] == true {
            Ok(())
        } else {
            Err(view)
        }
    })
    .await;
    let runs = ended_integration_runs(&harness).await;
    assert_eq!(runs.len(), 2, "{runs:?}");
    let resumed = until_runs(&fake, TASK_WORKER, 2).await;
    let turn = resumed[1].stdin.join("\n");
    assert!(
        turn.contains(&runs[1]),
        "the resume names the second run: {turn}"
    );
    assert!(
        !turn.contains(&runs[0]),
        "the first run owes nothing: {turn}"
    );
}

#[tokio::test]
async fn a_task_worker_whose_session_is_gone_starts_fresh_in_a_new_session() {
    let fake = FakeClaude::new("result").lost_sessions();
    let (harness, work) = proposed_by_a_task_worker(&fake, &[("page.html", "<p>page</p>\n")]).await;
    let stopped = worker(&harness, TASK_WORKER).await;
    harness
        .call(
            "review",
            "submit_review",
            json!({"id": "P-1", "version": 1, "verdict": "request_changes", "body": "Split the page."}),
        )
        .await;

    let runs = until_runs(&fake, TASK_WORKER, 3).await;
    assert_eq!(runs[1].flag("--resume"), Some(stopped.session_id.as_str()));
    let fresh = &runs[2];
    assert!(!fresh.has("--resume"));
    let session = fresh.flag("--session-id").unwrap();
    assert_ne!(session, stopped.session_id);
    let turn = &fresh.stdin[1];
    for wanted in [
        "task worker for T-1",
        "Your earlier session is gone",
        "P-1 v1 for T-1: changes requested",
        &format!("Your task workspace is {}", work.workspace),
        "Split the page.",
    ] {
        assert!(turn.contains(wanted), "{wanted} in {turn}");
    }
    let resumed = until_resumed(&harness, 1).await;
    assert_eq!(
        resumed[0].1,
        json!({"agent": TASK_WORKER, "proposal": "P-1", "version": 1, "reason": "changes", "resumed": false})
    );
    let row = until_state(&harness, TASK_WORKER, WorkerState::Idle).await;
    assert_eq!(row.session_id, session);
    assert_eq!(row.turns, stopped.turns + 1, "the lost session ran no turn");
    let kinds: Vec<String> = harness
        .events()
        .await
        .into_iter()
        .map(|event| event.kind)
        .filter(|kind| kind.starts_with("worker."))
        .collect();
    assert!(kinds.contains(&"worker.failed".to_owned()), "{kinds:?}");

    work.write(&[("page.html", "<h1>Page</h1>\n")]);
    post_next_version(&harness, &work).await;
    until_state(&harness, TASK_WORKER, WorkerState::Stopped).await;
}

#[tokio::test]
async fn a_task_worker_stays_while_a_proposal_has_changes_requested_and_an_integrated_task_counts_as_finished()
 {
    let fake = FakeClaude::new("result");
    let harness = task_worker_for(
        &fake,
        &["Draw the page", "Draw the menu"],
        WorkerState::Idle,
    )
    .await;
    let page = harness.start_work(TASK_WORKER, "T-1").await;
    page.write(&[("page.html", "<p>page</p>\n")]);
    assert_eq!(
        harness.propose(TASK_WORKER, &page, "Draw the page").await,
        "P-1"
    );
    request_changes(&harness, "P-1", "Split the page.").await;
    let menu = harness.start_work(TASK_WORKER, "T-2").await;
    menu.write(&[("menu.html", "<p>menu</p>\n")]);
    assert_eq!(
        harness.propose(TASK_WORKER, &menu, "Draw the menu").await,
        "P-2"
    );
    harness.approve("P-2").await;
    harness
        .call("review", "integrate_proposal", json!({"id": "P-2"}))
        .await;

    page.write(&[("page.html", "<h1>Page</h1>\n")]);
    post_next_version(&harness, &page).await;
    until_state(&harness, TASK_WORKER, WorkerState::Stopped).await;
    let events = harness.events().await;
    let stopped = position(&events, "worker.stopped", |event| {
        event.data["agent"] == TASK_WORKER
    });
    let sent = position(&events, "proposal.version_added", |_| true);
    assert!(
        stopped > sent,
        "the task worker stops only once the requested change is sent"
    );
    assert_eq!(
        fake.runs_of(TASK_WORKER).len(),
        1,
        "a running task worker gets the review as a notice, not a resume"
    );
}

/// A supervisor whose watcher falls behind its bus still tells a running task worker about changes requested while it fell behind, from the stored reviews.
#[tokio::test]
async fn a_running_task_worker_hears_of_changes_its_supervisor_missed() {
    let fake = FakeClaude::new("result");
    let harness = task_worker_for(
        &fake,
        &["Draw the page", "Draw the menu"],
        WorkerState::Idle,
    )
    .await;
    let page = harness.start_work(TASK_WORKER, "T-1").await;
    page.write(&[("page.html", "<p>page</p>\n")]);
    assert_eq!(
        harness.propose(TASK_WORKER, &page, "Draw the page").await,
        "P-1"
    );
    until_state(&harness, TASK_WORKER, WorkerState::Idle).await;
    harness
        .project
        .clock()
        .advance(Duration::from_secs(1))
        .unwrap();
    let handle = &harness.handle;
    let ana = HumanName::parse("ana").unwrap();
    let now = harness.project.now();
    harness
        .state
        .registry
        .write(async |tx| fold_store::projects::ensure_human(tx, &ana, now).await)
        .await
        .unwrap();
    // The review goes out on a bus of its own, so neither the supervisor nor the session push receives its event.
    let reviews = ReviewService::new(
        handle.store.clone(),
        EventBus::new(),
        handle.clock.clone(),
        WorkspaceService::for_project(handle),
        handle.integration.clone(),
    )
    .with_registry(harness.state.registry.clone());
    reviews
        .submit_review(
            &Actor::human(ana),
            "P-1".parse().unwrap(),
            1,
            Verdict::RequestChanges,
            "Split the page.",
            Vec::new(),
        )
        .await
        .unwrap();
    // More messages than the bus holds, sent while the watcher cannot run, so it falls behind.
    for _ in 0..1100 {
        handle
            .bus
            .publish_live(LiveEvent::new(types::WORKER_OUTPUT, None, json!({})).unwrap());
    }
    let runs = eventually(WAIT, async || {
        let runs = fake.runs_of(TASK_WORKER);
        let told = runs[0]
            .stdin
            .iter()
            .any(|line| line.contains("Split the page."));
        if told {
            Ok(runs)
        } else {
            Err(runs[0].stdin.len())
        }
    })
    .await;
    assert_eq!(
        runs.len(),
        1,
        "a running task worker gets a notice, not a resume"
    );
}

#[tokio::test]
async fn a_batch_review_resumes_the_task_worker_once_with_every_member_it_wrote() {
    let fake = FakeClaude::new("result");
    let harness = task_worker_for(
        &fake,
        &["Draw the page", "Draw the menu"],
        WorkerState::Idle,
    )
    .await;
    let page = harness.start_work(TASK_WORKER, "T-1").await;
    page.write(&[("page.html", "<p>page</p>\n")]);
    harness.propose(TASK_WORKER, &page, "Draw the page").await;
    let menu = harness.start_work(TASK_WORKER, "T-2").await;
    menu.write(&[("menu.html", "<p>menu</p>\n")]);
    harness.propose(TASK_WORKER, &menu, "Draw the menu").await;
    until_state(&harness, TASK_WORKER, WorkerState::Stopped).await;
    harness.give_batch("review", &["P-1", "P-2"]).await;
    harness
        .call(
            "review",
            "submit_batch_review",
            json!({
                "id": "rb-1",
                "verdicts": [
                    {"proposal": "P-1", "verdict": "request_changes", "body": "Split the page."},
                    {"proposal": "P-2", "verdict": "request_changes", "body": "Sort the menu."}
                ],
                "comments": [
                    {"members": ["P-1"], "body": "Use a heading."},
                    {"members": ["P-1", "P-2"], "body": "Share the styles."}
                ]
            }),
        )
        .await;

    let resumed = until_resumed(&harness, 2).await;
    let proposals: Vec<Option<&str>> = resumed.iter().map(|(p, _)| p.as_deref()).collect();
    assert_eq!(proposals, [Some("P-1"), Some("P-2")]);
    let runs = fake.runs_of(TASK_WORKER);
    assert_eq!(runs.len(), 2, "one resume for the whole batch");
    let turn = &runs[1].stdin[1];
    for wanted in [
        "P-1 v1 for T-1: changes requested",
        "P-2 v1 for T-2: changes requested",
        "Split the page.",
        "Sort the menu.",
        "Use a heading.",
        "Share the styles.",
        "update_proposal for P-2 to send v2",
    ] {
        assert!(turn.contains(wanted), "{wanted} in {turn}");
    }
}

#[tokio::test]
async fn a_resume_the_worker_limits_refuse_runs_once_a_worker_stops() {
    let fake = FakeClaude::new("result");
    let (harness, _work) =
        proposed_by_a_task_worker(&fake, &[("page.html", "<p>page</p>\n")]).await;
    std::fs::write(
        std::path::Path::new(harness.root()).join(".fold/config.toml"),
        "[workers]\nmax_per_area = 1\n",
    )
    .unwrap();
    harness
        .call(
            MAIN,
            "create_task",
            json!({"title": "Draw the menu", "labels": ["ui"]}),
        )
        .await;
    let other = harness
        .call(
            "web-lead",
            "start_worker",
            json!({"role": "task_worker", "tasks": ["T-2"]}),
        )
        .await;
    let other = other["worker"]["name"].as_str().unwrap().to_owned();
    until_state(&harness, &other, WorkerState::Idle).await;
    harness
        .project
        .clock()
        .advance(Duration::from_secs(1))
        .unwrap();
    request_changes(&harness, "P-1", "Split the page.").await;
    assert_eq!(
        worker(&harness, TASK_WORKER).await.state,
        WorkerState::Stopped,
        "the area holds the other task worker"
    );

    harness
        .call("web-lead", "stop_worker", json!({"name": other}))
        .await;
    let runs = until_runs(&fake, TASK_WORKER, 2).await;
    assert!(runs[1].has("--resume"));
    assert!(
        runs[1].stdin[1].contains("Split the page."),
        "{}",
        runs[1].stdin[1]
    );
    let resumed = until_resumed(&harness, 1).await;
    assert_eq!(resumed[0].1["resumed"], true);
}

/// With one task worker place, a lead's start of a new task worker while fold owes a resume is refused with the reason `owed_resume_waits`, which names the waiting worker, and the stop of the running worker resumes the owed one first.
#[tokio::test]
async fn an_owed_resume_goes_before_a_leads_new_start() {
    let fake = FakeClaude::new("result");
    let (harness, _work) =
        proposed_by_a_task_worker(&fake, &[("page.html", "<p>page</p>\n")]).await;
    std::fs::write(
        std::path::Path::new(harness.root()).join(".fold/config.toml"),
        "[workers]\ntask_worker = 1\n",
    )
    .unwrap();
    for title in ["Draw the menu", "Draw the footer"] {
        harness
            .call(
                MAIN,
                "create_task",
                json!({"title": title, "labels": ["ui"]}),
            )
            .await;
    }
    let other = harness
        .call(
            "web-lead",
            "start_worker",
            json!({"role": "task_worker", "tasks": ["T-2"]}),
        )
        .await;
    let other = other["worker"]["name"].as_str().unwrap().to_owned();
    until_state(&harness, &other, WorkerState::Idle).await;
    harness
        .project
        .clock()
        .advance(Duration::from_secs(1))
        .unwrap();
    request_changes(&harness, "P-1", "Split the page.").await;
    assert_eq!(
        worker(&harness, TASK_WORKER).await.state,
        WorkerState::Stopped,
        "the other task worker holds the only place"
    );

    let refused = harness
        .refused(
            "web-lead",
            "start_worker",
            json!({"role": "task_worker", "tasks": ["T-3"], "queue": false}),
        )
        .await;
    assert_eq!(refused["code"], codes::WORKER_LIMIT_REACHED, "{refused}");
    assert_eq!(refused["details"]["reason"], "owed_resume_waits");
    assert_eq!(refused["details"]["agent"], TASK_WORKER);
    assert_eq!(refused["details"]["proposal"], "P-1");
    let message = refused["message"].as_str().unwrap();
    assert!(message.contains("@web-worker"), "{message}");
    assert_eq!(
        refused["hint"],
        "fold resumes @web-worker first: call start_worker again without queue: false, and fold runs it when a place frees, then end the turn; or ask the main agent or a human to raise the task_worker limit with set_worker_limits"
    );
    let queued = harness
        .call(
            "web-lead",
            "start_worker",
            json!({"role": "task_worker", "tasks": ["T-3"]}),
        )
        .await;
    assert_eq!(queued["queued"], true, "{queued}");
    let listed = harness.call(MAIN, "list_workers", json!({})).await;
    assert_eq!(listed["queue"][0]["waiting_for"], "owed_resume", "{listed}");
    assert_eq!(listed["queue"][0]["owed_agent"], TASK_WORKER, "{listed}");

    harness
        .call("web-lead", "stop_worker", json!({"name": other}))
        .await;
    let runs = until_runs(&fake, TASK_WORKER, 2).await;
    assert!(runs[1].has("--resume"));
    assert!(runs[1].stdin[1].contains("Split the page."));
    let listed = harness.call(MAIN, "list_workers", json!({})).await;
    assert_eq!(
        listed["queue"][0]["waiting_for"], "role_limit",
        "the resumed worker holds the place: {listed}"
    );
    assert_eq!(listed["queue"][0]["owed_agent"], Value::Null);
    let full = harness
        .refused(
            "web-lead",
            "start_worker",
            json!({"role": "task_worker", "tasks": ["T-3"], "queue": false}),
        )
        .await;
    assert_eq!(full["code"], codes::WORKER_LIMIT_REACHED);
    assert!(
        full["details"].get("reason").is_none(),
        "the resumed worker holds the place: {full}"
    );
}

/// With one task worker place, a lead's priority start while fold owes a resume waits in the queue, and the stop of the running worker resumes the owed worker, not the priority start.
#[tokio::test]
async fn an_owed_resume_goes_before_a_queued_priority_start() {
    let fake = FakeClaude::new("result");
    let (harness, _work) =
        proposed_by_a_task_worker(&fake, &[("page.html", "<p>page</p>\n")]).await;
    std::fs::write(
        std::path::Path::new(harness.root()).join(".fold/config.toml"),
        "[workers]\ntask_worker = 1\n",
    )
    .unwrap();
    for title in ["Draw the menu", "Draw the footer"] {
        harness
            .call(
                MAIN,
                "create_task",
                json!({"title": title, "labels": ["ui"]}),
            )
            .await;
    }
    let other = harness
        .call(
            "web-lead",
            "start_worker",
            json!({"role": "task_worker", "tasks": ["T-2"]}),
        )
        .await;
    let other = other["worker"]["name"].as_str().unwrap().to_owned();
    until_state(&harness, &other, WorkerState::Idle).await;
    harness
        .project
        .clock()
        .advance(Duration::from_secs(1))
        .unwrap();
    request_changes(&harness, "P-1", "Split the page.").await;
    assert_eq!(
        worker(&harness, TASK_WORKER).await.state,
        WorkerState::Stopped,
        "the other task worker holds the only place"
    );

    let urgent = harness
        .call(
            "web-lead",
            "start_worker",
            json!({"role": "task_worker", "tasks": ["T-3"], "priority": true}),
        )
        .await;
    assert_eq!(urgent["queued"], true, "{urgent}");
    assert_eq!(urgent["priority"], true, "{urgent}");

    harness
        .call("web-lead", "stop_worker", json!({"name": other}))
        .await;
    let runs = until_runs(&fake, TASK_WORKER, 2).await;
    assert!(runs[1].has("--resume"), "the owed resume took the place");
    let listed = harness.call(MAIN, "list_workers", json!({})).await;
    let queue = listed["queue"].as_array().unwrap();
    assert_eq!(queue.len(), 1, "{listed}");
    assert_eq!(queue[0]["tasks"], json!(["T-3"]));
    assert_eq!(queue[0]["priority"], true);
    assert!(
        !harness
            .events()
            .await
            .iter()
            .any(|event| event.kind == "worker.started" && event.data["queued"] == true),
        "the priority start still waits"
    );
}

#[tokio::test]
async fn a_daemon_start_serves_a_resume_the_worker_limits_refused() {
    let fake = FakeClaude::new("result");
    let (mut harness, _work) =
        proposed_by_a_task_worker(&fake, &[("page.html", "<p>page</p>\n")]).await;
    let config = std::path::Path::new(harness.root()).join(".fold/config.toml");
    std::fs::write(&config, "[workers]\ntask_worker = 1\n").unwrap();
    harness
        .call(
            MAIN,
            "create_task",
            json!({"title": "Draw the menu", "labels": ["ui"]}),
        )
        .await;
    let other = harness
        .call(
            "web-lead",
            "start_worker",
            json!({"role": "task_worker", "tasks": ["T-2"]}),
        )
        .await;
    let other = other["worker"]["name"].as_str().unwrap().to_owned();
    until_state(&harness, &other, WorkerState::Idle).await;
    harness
        .project
        .clock()
        .advance(Duration::from_secs(1))
        .unwrap();
    request_changes(&harness, "P-1", "Split the page.").await;
    harness.stop().await;
    assert_eq!(
        fake.runs_of(TASK_WORKER).len(),
        1,
        "the other task worker holds the only place"
    );
    std::fs::write(&config, "[workers]\ntask_worker = 2\n").unwrap();

    harness.start_again().await;
    let runs = until_runs(&fake, TASK_WORKER, 2).await;
    assert!(runs[1].has("--resume"));
    assert!(runs[1].stdin[1].contains("Split the page."));
    until_resumed(&harness, 1).await;
}

#[tokio::test]
async fn a_daemon_start_that_finds_a_task_workers_session_gone_starts_it_fresh() {
    let fake = FakeClaude::new("init").lost_sessions();
    let mut harness = task_worker_for(&fake, &["Draw the page"], WorkerState::Working).await;
    let working = worker(&harness, TASK_WORKER).await;
    until_runs(&fake, TASK_WORKER, 1).await;
    harness.stop().await;

    harness.start_again().await;
    let runs = until_runs(&fake, TASK_WORKER, 3).await;
    assert_eq!(runs[1].flag("--resume"), Some(working.session_id.as_str()));
    let fresh = &runs[2];
    assert!(!fresh.has("--resume"));
    let session = fresh.flag("--session-id").unwrap();
    assert_ne!(session, working.session_id);
    for wanted in ["task worker for T-1", "your earlier session is gone"] {
        assert!(
            fresh.stdin[1].contains(wanted),
            "{wanted} in {}",
            fresh.stdin[1]
        );
    }
    let row = until_state(&harness, TASK_WORKER, WorkerState::Working).await;
    assert_eq!(row.session_id, session);
    let started: Vec<Value> = harness
        .events()
        .await
        .into_iter()
        .filter(|event| event.kind == "worker.started" && event.data["agent"] == TASK_WORKER)
        .map(|event| event.data["resumed"].clone())
        .collect();
    assert_eq!(
        started,
        [Value::Null, json!(false)],
        "the first start and the new session"
    );
}

const LEAD: &str = "web-lead";

/// Area `web` over label `ui` and its lead, started by the main agent and in `state`.
async fn lead_in(fake: &FakeClaude, state: WorkerState) -> (Harness, WorkerProcessRow) {
    let harness = Harness::start_with_launcher(fake.launcher.clone()).await;
    harness.make_main(MAIN).await;
    harness
        .call(MAIN, "create_label", json!({"name": "ui", "color": "sage"}))
        .await;
    harness
        .call(MAIN, "define_area", json!({"name": "web", "label": "ui"}))
        .await;
    harness
        .call(
            MAIN,
            "start_worker",
            json!({"role": "area_lead", "area": "web"}),
        )
        .await;
    until_runs(fake, LEAD, 1).await;
    let row = until_state(&harness, LEAD, state).await;
    (harness, row)
}

/// The data of every stored `worker.resumed` of reason `session_lost`, once there is one.
async fn until_session_lost(harness: &Harness) -> Vec<Value> {
    eventually(WAIT, async || {
        let lost: Vec<Value> = harness
            .events()
            .await
            .into_iter()
            .filter(|event| {
                event.kind == "worker.resumed" && event.data["reason"] == "session_lost"
            })
            .map(|event| {
                assert_eq!(event.proposal, None);
                event.data
            })
            .collect();
        if lost.is_empty() { Err(0) } else { Ok(lost) }
    })
    .await
}

#[tokio::test]
async fn a_daemon_start_that_finds_a_leads_session_gone_starts_it_fresh_with_its_note() {
    let fake = FakeClaude::new("init").lost_sessions();
    let (mut harness, working) = lead_in(&fake, WorkerState::Working).await;
    let now = harness.project.now();
    harness
        .handle
        .store
        .write(async |tx| {
            fold_store::agents::insert_handoff(
                tx,
                working.agent_id,
                &working.session_id,
                "Split the menu task next.",
                now,
            )
            .await
        })
        .await
        .unwrap();
    harness.stop().await;

    harness.start_again().await;
    let runs = until_runs(&fake, LEAD, 3).await;
    assert_eq!(runs[1].flag("--resume"), Some(working.session_id.as_str()));
    let fresh = &runs[2];
    assert!(!fresh.has("--resume"));
    let session = fresh.flag("--session-id").unwrap();
    assert_ne!(session, working.session_id);
    let turn = &fresh.stdin[1];
    for wanted in [
        "the area lead of area web",
        "Your earlier session is gone",
        "Your latest hand-off note:",
        "Split the menu task next.",
    ] {
        assert!(turn.contains(wanted), "{wanted} in {turn}");
    }
    assert_eq!(
        until_session_lost(&harness).await,
        [json!({"agent": LEAD, "reason": "session_lost", "resumed": false})]
    );
    let row = until_state(&harness, LEAD, WorkerState::Working).await;
    assert_eq!(row.session_id, session);
}

#[tokio::test]
async fn a_start_of_a_stopped_lead_whose_session_is_gone_starts_it_fresh() {
    let fake = FakeClaude::new("result").lost_sessions();
    let (harness, idle) = lead_in(&fake, WorkerState::Idle).await;
    harness
        .call(MAIN, "stop_worker", json!({"name": LEAD}))
        .await;
    until_state(&harness, LEAD, WorkerState::Stopped).await;

    harness
        .call(
            MAIN,
            "start_worker",
            json!({"role": "area_lead", "area": "web", "instructions": "Plan the menu first."}),
        )
        .await;
    let runs = until_runs(&fake, LEAD, 3).await;
    assert_eq!(runs[1].flag("--resume"), Some(idle.session_id.as_str()));
    let fresh = &runs[2];
    assert!(!fresh.has("--resume"));
    let session = fresh.flag("--session-id").unwrap();
    assert_ne!(session, idle.session_id);
    let turn = &fresh.stdin[1];
    for wanted in [
        "the area lead of area web",
        "Your earlier session is gone",
        "Plan the menu first.",
    ] {
        assert!(turn.contains(wanted), "{wanted} in {turn}");
    }
    assert!(!turn.contains("hand-off note"), "{turn}");
    assert_eq!(
        until_session_lost(&harness).await,
        [json!({"agent": LEAD, "reason": "session_lost", "resumed": false})]
    );
    let row = until_state(&harness, LEAD, WorkerState::Idle).await;
    assert_eq!(row.session_id, session);
}

#[tokio::test]
async fn a_daemon_start_that_finds_a_reviewers_session_gone_starts_it_fresh() {
    let fake = FakeClaude::new("init").lost_sessions();
    let mut harness = Harness::start_with_launcher(fake.launcher.clone()).await;
    harness.make_main(MAIN).await;
    let task = harness.create_task(MAIN, "Draw the page").await;
    let work = harness.start_work(MAIN, &task).await;
    work.write(&[("page.html", "<p>page</p>\n")]);
    let proposal = harness.propose(MAIN, &work, "Draw the page").await;
    harness
        .call(MAIN, "start_worker", json!({"role": "review_lead"}))
        .await;
    harness.connect("review-lead").await;
    harness
        .call(
            "review-lead",
            "start_worker",
            json!({"role": "reviewer", "proposals": [proposal]}),
        )
        .await;
    let reviewer = "reviewer";
    until_runs(&fake, reviewer, 1).await;
    let working = until_state(&harness, reviewer, WorkerState::Working).await;
    harness.stop().await;

    harness.start_again().await;
    let runs = until_runs(&fake, reviewer, 3).await;
    assert_eq!(runs[1].flag("--resume"), Some(working.session_id.as_str()));
    let fresh = &runs[2];
    assert!(!fresh.has("--resume"));
    let session = fresh.flag("--session-id").unwrap();
    assert_ne!(session, working.session_id);
    let turn = &fresh.stdin[1];
    for wanted in [
        "reviewer for P-1",
        "Your earlier session is gone",
        "give a verdict only to those that have none from you",
    ] {
        assert!(turn.contains(wanted), "{wanted} in {turn}");
    }
    assert!(
        until_session_lost(&harness)
            .await
            .contains(&json!({"agent": reviewer, "reason": "session_lost", "resumed": false}))
    );
    let row = until_state(&harness, reviewer, WorkerState::Working).await;
    assert_eq!(row.session_id, session);
    assert_eq!(
        row.proposals,
        [fold_core::ProposalId::from_number(1).unwrap()]
    );
}

#[tokio::test]
async fn a_raised_limit_serves_a_resume_the_worker_limits_refused() {
    let fake = FakeClaude::new("result");
    let (harness, _work) =
        proposed_by_a_task_worker(&fake, &[("page.html", "<p>page</p>\n")]).await;
    harness
        .call(MAIN, "set_worker_limits", json!({"max_per_area": 1}))
        .await;
    harness
        .call(
            MAIN,
            "create_task",
            json!({"title": "Draw the menu", "labels": ["ui"]}),
        )
        .await;
    let other = harness
        .call(
            "web-lead",
            "start_worker",
            json!({"role": "task_worker", "tasks": ["T-2"]}),
        )
        .await;
    let other = other["worker"]["name"].as_str().unwrap().to_owned();
    until_state(&harness, &other, WorkerState::Idle).await;
    harness
        .project
        .clock()
        .advance(Duration::from_secs(1))
        .unwrap();
    request_changes(&harness, "P-1", "Split the page.").await;
    assert_eq!(
        worker(&harness, TASK_WORKER).await.state,
        WorkerState::Stopped,
        "the area holds the other task worker"
    );

    harness
        .call(MAIN, "set_worker_limits", json!({"max_per_area": 2}))
        .await;
    let runs = until_runs(&fake, TASK_WORKER, 2).await;
    assert!(runs[1].has("--resume"));
    assert!(
        runs[1].stdin[1].contains("Split the page."),
        "{}",
        runs[1].stdin[1]
    );
    assert_eq!(worker(&harness, &other).await.state, WorkerState::Idle);
    until_resumed(&harness, 1).await;
}

/// A stand-in for Claude Code that records whether the daemon's socket exists as it starts, which is when its `fld mcp` looks for the daemon, then reads its input until fold closes it.
const SOCKET_PROBE: &str = r#"#!/bin/sh
if [ -S "$FOLD_TEST_SOCKET" ]; then state=bound; else state=missing; fi
printf '%s\n' "$state" > "$FOLD_TEST_PROBE.tmp" && mv "$FOLD_TEST_PROBE.tmp" "$FOLD_TEST_PROBE"
cat > /dev/null
"#;

#[tokio::test]
async fn a_daemon_start_resumes_a_working_task_worker_once_its_socket_is_bound() {
    use std::os::unix::fs::PermissionsExt;
    use std::sync::Arc;

    use fold_daemon::services::agents::Launcher;
    use fold_daemon::services::projects::DEFAULT_SESSION_LIFETIME;
    use fold_daemon::{Daemon, DaemonConfig};
    use fold_store::projects::{self, ProjectRow};
    use fold_store::{Store, StoreError};

    let fake = FakeClaude::new("init");
    let mut harness = task_worker_for(&fake, &["Draw the page"], WorkerState::Working).await;
    until_runs(&fake, TASK_WORKER, 1).await;
    harness.stop().await;

    let dir = tempfile::TempDir::new().unwrap();
    let program = dir.path().join("claude");
    std::fs::write(&program, SOCKET_PROBE).unwrap();
    std::fs::set_permissions(&program, std::fs::Permissions::from_mode(0o755)).unwrap();
    let probe = dir.path().join("probe");
    let config = DaemonConfig {
        listen: "127.0.0.1:0".parse().unwrap(),
        socket: dir.path().join("run").join("fold.sock"),
        data_dir: dir.path().join("data"),
        runtime_dir: dir.path().join("run"),
        web_dir: None,
        session_lifetime: DEFAULT_SESSION_LIFETIME,
    };
    let registry = Store::open_registry(&config.registry_path()).await.unwrap();
    let row = ProjectRow {
        slug: SLUG.to_owned(),
        name: "Demo".to_owned(),
        root: harness.root().to_owned(),
    };
    let now = harness.project.now();
    registry
        .write(async |tx| {
            projects::insert_project(tx, &row, now).await?;
            Ok::<_, StoreError>(())
        })
        .await
        .unwrap();
    registry.close().await.unwrap();
    let launcher = Launcher {
        claude: program,
        fold: fake.launcher.fold.clone(),
        env: vec![
            (
                "FOLD_TEST_SOCKET".to_owned(),
                config.socket.to_string_lossy().into_owned(),
            ),
            (
                "FOLD_TEST_PROBE".to_owned(),
                probe.to_string_lossy().into_owned(),
            ),
        ],
        ..Launcher::default()
    };
    let clock = Arc::new(harness.project.clock().clone());
    let daemon = Daemon::start_with(config, clock, launcher).await.unwrap();
    let seen = eventually(WAIT, async || {
        std::fs::read_to_string(&probe).map_err(|error| error.kind())
    })
    .await;
    assert_eq!(
        seen, "bound\n",
        "the resumed task worker found the daemon's socket"
    );
    daemon.shutdown().await;
}

/// A stand-in for Claude Code that ignores SIGINT and SIGTERM, so only the last step of a stop ends it, and writes the time in nanoseconds at which fold closed its input.
const STUBBORN: &str = r#"#!/bin/sh
trap '' INT TERM
: > "$FOLD_TEST_DIR/started.$$"
cat > /dev/null
date +%s%N > "$FOLD_TEST_DIR/closed.$$.tmp" && mv "$FOLD_TEST_DIR/closed.$$.tmp" "$FOLD_TEST_DIR/closed.$$"
while :; do sleep 1; done
"#;

#[tokio::test]
async fn a_daemon_stop_ends_the_workers_of_every_project_at_the_same_time() {
    use std::os::unix::fs::PermissionsExt;
    use std::sync::Arc;

    use fold_daemon::services::agents::{Launcher, StopTimeouts};
    use fold_daemon::services::projects::DEFAULT_SESSION_LIFETIME;
    use fold_daemon::{Daemon, DaemonConfig, SystemClock};
    use fold_store::projects::{self, ProjectRow};
    use fold_store::{Store, StoreError};

    let dir = tempfile::TempDir::new().unwrap();
    let marks = dir.path().join("marks");
    std::fs::create_dir_all(&marks).unwrap();
    let count = |prefix: &str| {
        std::fs::read_dir(&marks)
            .unwrap()
            .filter_map(Result::ok)
            .filter(|entry| {
                let name = entry.file_name();
                let name = name.to_string_lossy();
                name.starts_with(prefix) && !name.ends_with(".tmp")
            })
            .count()
    };
    let config = DaemonConfig {
        listen: "127.0.0.1:0".parse().unwrap(),
        socket: dir.path().join("run").join("fold.sock"),
        data_dir: dir.path().join("data"),
        runtime_dir: dir.path().join("run"),
        web_dir: None,
        session_lifetime: DEFAULT_SESSION_LIFETIME,
    };
    let registry = Store::open_registry(&config.registry_path()).await.unwrap();
    let fake = FakeClaude::new("init");
    let mut harnesses = Vec::new();
    let mut resumed = 0;
    for slug in [SLUG, "second"] {
        let mut harness = task_worker_for(&fake, &["Draw the page"], WorkerState::Working).await;
        for agent in ["web-lead", TASK_WORKER] {
            if matches!(
                worker(&harness, agent).await.state,
                WorkerState::Working | WorkerState::Idle
            ) {
                resumed += 1;
            }
        }
        harness.stop().await;
        let row = ProjectRow {
            slug: slug.to_owned(),
            name: slug.to_owned(),
            root: harness.root().to_owned(),
        };
        let now = harness.project.now();
        registry
            .write(async |tx| {
                projects::insert_project(tx, &row, now).await?;
                Ok::<_, StoreError>(())
            })
            .await
            .unwrap();
        harnesses.push(harness);
    }
    registry.close().await.unwrap();
    assert!(resumed >= 2, "each project has a worker to resume");

    let program = dir.path().join("claude");
    std::fs::write(&program, STUBBORN).unwrap();
    std::fs::set_permissions(&program, std::fs::Permissions::from_mode(0o755)).unwrap();
    let launcher = Launcher {
        claude: program,
        fold: fake.launcher.fold.clone(),
        env: vec![(
            "FOLD_TEST_DIR".to_owned(),
            marks.to_string_lossy().into_owned(),
        )],
        ..Launcher::default()
    };
    let daemon = Daemon::start_with(config, Arc::new(SystemClock), launcher)
        .await
        .unwrap();
    eventually(WAIT, async || {
        let started = count("started.");
        if started == resumed {
            Ok(())
        } else {
            Err(started)
        }
    })
    .await;
    let handles = daemon.state().projects.handles();
    assert_eq!(handles.len(), 2);
    // Each project's stop takes the whole ladder of about four seconds, so one project after the other would close the second project's workers that much later.
    for handle in &handles {
        handle.workers.set_stop_timeouts(StopTimeouts {
            interrupt: Duration::from_secs(2),
            sigint: Duration::from_secs(1),
            sigterm: Duration::from_secs(1),
        });
    }
    daemon.shutdown().await;

    let closed: Vec<u128> = std::fs::read_dir(&marks)
        .unwrap()
        .filter_map(Result::ok)
        .filter(|entry| {
            let name = entry.file_name();
            let name = name.to_string_lossy();
            name.starts_with("closed.") && !name.ends_with(".tmp")
        })
        .map(|entry| {
            std::fs::read_to_string(entry.path())
                .unwrap()
                .trim()
                .parse()
                .unwrap()
        })
        .collect();
    assert_eq!(
        closed.len(),
        resumed,
        "fold closed the input of every worker"
    );
    let spread = closed.iter().max().unwrap() - closed.iter().min().unwrap();
    assert!(
        spread < Duration::from_secs(2).as_nanos(),
        "the projects began their stops {spread} ns apart"
    );
    drop(harnesses);
}

#[tokio::test]
async fn red_proposal_checks_resume_a_stopped_task_worker_with_the_failed_check() {
    let fake = FakeClaude::new("result");
    let harness = task_worker_for(&fake, &["Draw the page"], WorkerState::Idle).await;
    let work = harness.start_work(TASK_WORKER, "T-1").await;
    let outside = tempfile::tempdir().unwrap();
    let gate = outside.path().join("go");
    work.write(&[
        ("page.html", "<p>page</p>\n"),
        (
            "fold-checks.toml",
            &format!(
                "[[check]]\nname = \"render\"\nrun = \"until [ -e '{}' ]; do sleep 0.05; done; exit 1\"\n",
                gate.display()
            ),
        ),
    ]);
    // A stop cancels the runs that run at that time, so the worker stops before its session starts the run.
    harness
        .call("web-lead", "stop_worker", json!({"name": TASK_WORKER}))
        .await;
    until_state(&harness, TASK_WORKER, WorkerState::Stopped).await;
    let created = harness
        .call(
            TASK_WORKER,
            "create_proposal",
            json!({"intent": "Make the change the task asks for.", "task": "T-1", "title": "Draw the page"}),
        )
        .await;
    assert_eq!(created["checks"], "running", "{created}");
    std::fs::write(&gate, "").unwrap();

    let runs = until_runs(&fake, TASK_WORKER, 2).await;
    assert!(runs[1].has("--resume"));
    let turn = &runs[1].stdin[1];
    for wanted in [
        "The checks of T-1 (cr-1) did not pass, so fold made no proposal: render failed.",
        "call create_proposal again",
    ] {
        assert!(turn.contains(wanted), "{wanted} in {turn}");
    }
    let resumed = until_resumed(&harness, 1).await;
    assert_eq!(resumed[0].1["reason"], "checks");
    assert_eq!(resumed[0].1["stage"], "proposal");
    assert_eq!(resumed[0].1["run"], "cr-1");
}

/// The reviewer that the review lead starts for `P-1`.
pub const REVIEWER: &str = "reviewer";

/// [`proposed_by_a_task_worker`] with the review lead running and its reviewer for `P-1`, which asked for changes on v1, so fold stopped it with the review claim and resumed the task worker, which waits idle.
pub async fn reviewed_by_a_started_reviewer(fake: &FakeClaude) -> (Harness, Work) {
    let (mut harness, work) =
        proposed_by_a_task_worker(fake, &[("page.html", "<p>page</p>\n")]).await;
    harness
        .call(MAIN, "start_worker", json!({"role": "review_lead"}))
        .await;
    until_state(&harness, "review-lead", WorkerState::Idle).await;
    harness.connect("review-lead").await;
    let started = harness
        .call(
            "review-lead",
            "start_worker",
            json!({"role": "reviewer", "proposals": ["P-1"]}),
        )
        .await;
    assert_eq!(started["worker"]["name"], REVIEWER, "{started}");
    until_state(&harness, REVIEWER, WorkerState::Idle).await;
    harness.connect(REVIEWER).await;
    harness
        .call(REVIEWER, "create_review_checkout", json!({"id": "P-1"}))
        .await;
    harness
        .call(
            REVIEWER,
            "submit_review",
            json!({"id": "P-1", "version": 1, "verdict": "request_changes", "body": "Split the page."}),
        )
        .await;
    until_state(&harness, REVIEWER, WorkerState::Stopped).await;
    until_runs(fake, TASK_WORKER, 2).await;
    until_state(&harness, TASK_WORKER, WorkerState::Idle).await;
    (harness, work)
}

/// The holder of the review claim of `P-1`, as `get_proposal` shows it.
pub async fn review_claim_holder(harness: &Harness) -> Value {
    harness
        .call(MAIN, "get_proposal", json!({"id": "P-1"}))
        .await["claim"]["holder"]
        .clone()
}

/// A new version of a proposal whose reviewer fold stopped after its verdict goes back to that reviewer at once, in its own session and with the claim it holds: nobody waits for the claim's lease to run out, and the review lead starts nobody.
#[tokio::test]
async fn a_new_version_resumes_the_stopped_reviewer_that_holds_its_claim() {
    let fake = FakeClaude::new("result");
    let (harness, work) = reviewed_by_a_started_reviewer(&fake).await;
    let stopped = worker(&harness, REVIEWER).await;
    assert_eq!(review_claim_holder(&harness).await, REVIEWER);

    work.write(&[("page.html", "<h1>page</h1>\n")]);
    post_next_version(&harness, &work).await;

    let runs = until_runs(&fake, REVIEWER, 2).await;
    assert_eq!(runs[1].flag("--resume"), Some(stopped.session_id.as_str()));
    let turn = &runs[1].stdin[1];
    for wanted in [
        "P-1 v2",
        "You still hold the review claim",
        "create_review_checkout",
    ] {
        assert!(turn.contains(wanted), "{wanted}: {turn}");
    }
    let resumed = until_resumed(&harness, 2).await;
    let (proposal, data) = resumed.last().unwrap();
    assert_eq!(proposal.as_deref(), Some("P-1"));
    assert_eq!(data["agent"], REVIEWER);
    assert_eq!(data["reason"], "new_version");
    assert_eq!(data["version"], 2);
    assert_eq!(review_claim_holder(&harness).await, REVIEWER);
    let started: usize = harness
        .events()
        .await
        .iter()
        .filter(|event| event.kind == "worker.started" && event.data["role"] == "reviewer")
        .count();
    assert_eq!(
        started, 2,
        "the reviewer's start and its resume, no new reviewer"
    );

    until_state(&harness, REVIEWER, WorkerState::Idle).await;
    harness
        .call(REVIEWER, "create_review_checkout", json!({"id": "P-1"}))
        .await;
    harness
        .call(
            REVIEWER,
            "submit_review",
            json!({"id": "P-1", "version": 2, "verdict": "approve", "body": "Split now."}),
        )
        .await;
    until_state(&harness, REVIEWER, WorkerState::Stopped).await;
    assert_eq!(fake.runs_of(REVIEWER).len(), 2);
}

/// A version whose reviewer fold cannot resume because the reviewer limit is full waits only until a reviewer stops.
#[tokio::test]
async fn a_reviewer_resume_the_limits_refuse_runs_once_a_reviewer_stops() {
    let fake = FakeClaude::new("result");
    let (mut harness, work) = reviewed_by_a_started_reviewer(&fake).await;
    let config = std::path::Path::new(harness.root()).join(".fold/config.toml");
    std::fs::write(&config, "[workers]\nreviewer = 1\n").unwrap();
    harness
        .call(
            MAIN,
            "create_task",
            json!({"title": "Draw the menu", "labels": ["ui"]}),
        )
        .await;
    let other = harness
        .call(
            "web-lead",
            "start_worker",
            json!({"role": "task_worker", "tasks": ["T-2"]}),
        )
        .await;
    let other = other["worker"]["name"].as_str().unwrap().to_owned();
    until_state(&harness, &other, WorkerState::Idle).await;
    harness.connect(&other).await;
    let menu = harness.start_work(&other, "T-2").await;
    menu.write(&[("menu.html", "<p>menu</p>\n")]);
    harness.propose(&other, &menu, "Draw the menu").await;
    harness
        .call(
            "review-lead",
            "start_worker",
            json!({"role": "reviewer", "proposals": ["P-2"]}),
        )
        .await;
    until_state(&harness, "reviewer-2", WorkerState::Idle).await;
    harness
        .project
        .clock()
        .advance(Duration::from_secs(1))
        .unwrap();

    work.write(&[("page.html", "<h1>page</h1>\n")]);
    post_next_version(&harness, &work).await;
    assert_eq!(
        worker(&harness, REVIEWER).await.state,
        WorkerState::Stopped,
        "the other reviewer holds the only place"
    );
    assert_eq!(fake.runs_of(REVIEWER).len(), 1);

    harness
        .call("review-lead", "stop_worker", json!({"name": "reviewer-2"}))
        .await;
    let runs = until_runs(&fake, REVIEWER, 2).await;
    assert!(runs[1].has("--resume"));
    assert!(runs[1].stdin[1].contains("P-1 v2"), "{}", runs[1].stdin[1]);
}

/// A limit of 0 with an owed resume names only the raise of the limit, and after the raise the same start queues behind the owed resume.
#[tokio::test]
async fn a_limit_of_0_with_an_owed_resume_names_only_the_raise_of_the_limit() {
    let fake = FakeClaude::new("result");
    let (harness, _work) =
        proposed_by_a_task_worker(&fake, &[("page.html", "<p>page</p>\n")]).await;
    harness
        .call(MAIN, "set_worker_limits", json!({"task_worker": 0}))
        .await;
    harness
        .call(
            MAIN,
            "create_task",
            json!({"title": "Draw the menu", "labels": ["ui"]}),
        )
        .await;
    request_changes(&harness, "P-1", "Split the page.").await;
    let start = json!({"role": "task_worker", "tasks": ["T-2"]});

    let refused = harness
        .refused("web-lead", "start_worker", start.clone())
        .await;
    assert_eq!(refused["code"], codes::WORKER_LIMIT_REACHED, "{refused}");
    assert_eq!(refused["details"]["max"], 0, "{refused}");
    assert_eq!(
        refused["hint"],
        "ask the main agent or a human to raise the task_worker limit with set_worker_limits"
    );

    harness
        .call(MAIN, "set_worker_limits", json!({"task_worker": 1}))
        .await;
    until_runs(&fake, TASK_WORKER, 2).await;
    let queued = harness.call("web-lead", "start_worker", start).await;
    assert_eq!(queued["queued"], true, "{queued}");
}

/// [`reviewed_by_a_started_reviewer`] with a reviewer limit of 1, which `reviewer-2` takes: it waits idle with its review of `P-2`, the proposal of a second task.
async fn with_the_one_reviewer_place_taken(fake: &FakeClaude) -> (Harness, Work) {
    let (mut harness, work) = reviewed_by_a_started_reviewer(fake).await;
    let config = std::path::Path::new(harness.root()).join(".fold/config.toml");
    std::fs::write(&config, "[workers]\nreviewer = 1\n").unwrap();
    harness
        .call(
            MAIN,
            "create_task",
            json!({"title": "Draw the menu", "labels": ["ui"]}),
        )
        .await;
    let other = harness
        .call(
            "web-lead",
            "start_worker",
            json!({"role": "task_worker", "tasks": ["T-2"]}),
        )
        .await;
    let other = other["worker"]["name"].as_str().unwrap().to_owned();
    until_state(&harness, &other, WorkerState::Idle).await;
    harness.connect(&other).await;
    let menu = harness.start_work(&other, "T-2").await;
    menu.write(&[("menu.html", "<p>menu</p>\n")]);
    harness.propose(&other, &menu, "Draw the menu").await;
    harness
        .call(
            "review-lead",
            "start_worker",
            json!({"role": "reviewer", "proposals": ["P-2"]}),
        )
        .await;
    until_state(&harness, "reviewer-2", WorkerState::Idle).await;
    (harness, work)
}

/// A reviewer start with `scopes` and `priority` does not queue, so its refusal names the same start without `scopes`, which queues with priority, and `set_review_scope`.
#[tokio::test]
async fn a_scoped_reviewer_start_with_priority_names_the_start_that_queues() {
    let fake = FakeClaude::new("result");
    let (harness, _work) = with_the_one_reviewer_place_taken(&fake).await;
    let plain = json!({"role": "reviewer", "proposals": ["P-1"], "priority": true});
    let mut scoped = plain.clone();
    scoped["scopes"] = json!([{"proposal": "P-1", "scope": "full", "reason": "new"}]);

    for (queue, call) in [
        (None, "start_worker again without scopes"),
        (
            Some(false),
            "start_worker again without queue: false and without scopes",
        ),
    ] {
        let mut arguments = scoped.clone();
        if let Some(queue) = queue {
            arguments["queue"] = json!(queue);
        }
        let refused = harness
            .refused("review-lead", "start_worker", arguments)
            .await;
        assert_eq!(refused["code"], codes::INVALID_REQUEST, "{refused}");
        assert_eq!(refused["details"]["field"], "priority", "{refused}");
        assert_eq!(
            refused["hint"],
            format!(
                "call {call}, and fold starts it, or queues it with priority when it cannot start yet (choose the scope with set_review_scope)"
            )
        );
    }
    let queued = harness.call("review-lead", "start_worker", plain).await;
    assert_eq!(queued["queued"], true, "{queued}");
    assert_eq!(queued["priority"], true, "{queued}");
}

/// A reviewer start with `scopes` that the limit refuses, plain or for an owed resume, names the same start without `scopes`, which queues, and `set_review_scope`.
#[tokio::test]
async fn a_scoped_reviewer_start_over_the_limit_names_the_start_that_queues() {
    let fake = FakeClaude::new("result");
    let (harness, work) = with_the_one_reviewer_place_taken(&fake).await;
    let reviewer = |proposal: &str| json!({"role": "reviewer", "proposals": [proposal]});
    let scoped = |proposal: &str| json!({"role": "reviewer", "proposals": [proposal], "scopes": [{"proposal": proposal, "scope": "full", "reason": "new"}]});

    let full = harness
        .refused("review-lead", "start_worker", scoped("P-2"))
        .await;
    assert_eq!(full["code"], codes::WORKER_LIMIT_REACHED, "{full}");
    assert!(
        full["hint"].as_str().unwrap().ends_with(
            "; or call start_worker again without scopes, and fold runs it when a place frees (choose the scope with set_review_scope)"
        ),
        "{full}"
    );
    let queued = harness
        .call("review-lead", "start_worker", reviewer("P-2"))
        .await;
    assert_eq!(queued["queued"], true, "{queued}");

    harness
        .project
        .clock()
        .advance(Duration::from_secs(1))
        .unwrap();
    work.write(&[("page.html", "<h1>page</h1>\n")]);
    post_next_version(&harness, &work).await;
    let mut both = scoped("P-1");
    both["queue"] = json!(false);
    let owed = harness.refused("review-lead", "start_worker", both).await;
    assert_eq!(owed["details"]["reason"], "owed_resume_waits", "{owed}");
    assert_eq!(
        owed["hint"],
        "fold resumes @reviewer first: call start_worker again without queue: false and without scopes, and fold runs it when a place frees (choose the scope with set_review_scope), then end the turn; or ask the main agent or a human to raise the reviewer limit with set_worker_limits"
    );
    let queued = harness
        .call("review-lead", "start_worker", reviewer("P-1"))
        .await;
    assert_eq!(queued["queued"], true, "{queued}");
    harness
        .call(
            "review-lead",
            "set_review_scope",
            json!({"id": "P-1", "version": 2, "scope": "full", "reason": "the page is new"}),
        )
        .await;
}
