#![cfg(test)]

use std::time::Duration;

use fold_core::WorkerState;
use fold_core::roles::Role;
use fold_daemon::live::WorkspaceLive;
use fold_daemon::services::workspaces::check_stalls;
use fold_store::testing::eventually;
use serde_json::{Value, json};

use crate::common::acceptance::{HUMAN, Harness, StoredEvent, WAIT};
use crate::common::roles::give_role;
use crate::worker_resume::{request_changes, until_runs, until_state, worker};
use crate::workers_support::FakeClaude;

const MAIN: &str = "frontend";
const LEAD: &str = "web-lead";
const AUTHOR: &str = "web-worker";

/// Area `web` with `T-1` to `T-4`, where `T-2` needs `T-1`, at most two task workers at once, and the reviewer `review`. `web-worker` holds `T-1` and `T-2`, and a second task worker holds `T-3`, so both places are taken. Returns the harness and the second worker's name.
async fn two_places_taken(fake: &FakeClaude) -> (Harness, String) {
    let mut harness = Harness::start_with_launcher(fake.launcher.clone()).await;
    harness.make_main(MAIN).await;
    std::fs::write(
        std::path::Path::new(harness.root()).join(".fold/config.toml"),
        "[workers]\ntask_worker = 2\n",
    )
    .unwrap();
    give_role(&harness.handle.store, "review", Role::Reviewer, None).await;
    harness
        .call(MAIN, "create_label", json!({"name": "ui", "color": "sage"}))
        .await;
    harness
        .call(MAIN, "define_area", json!({"name": "web", "label": "ui"}))
        .await;
    for title in [
        "Draw the page",
        "Link the page",
        "Draw the menu",
        "Draw the footer",
    ] {
        harness
            .call(
                MAIN,
                "create_task",
                json!({"title": title, "labels": ["ui"]}),
            )
            .await;
    }
    harness
        .call(
            MAIN,
            "add_dependency",
            json!({"task": "T-2", "needs": "T-1"}),
        )
        .await;
    harness
        .call(
            MAIN,
            "start_worker",
            json!({"role": "area_lead", "area": "web"}),
        )
        .await;
    harness.connect(LEAD).await;
    let author = harness
        .call(
            LEAD,
            "start_worker",
            json!({"role": "task_worker", "tasks": ["T-1", "T-2"]}),
        )
        .await;
    assert_eq!(author["worker"]["name"], AUTHOR);
    until_state(&harness, AUTHOR, WorkerState::Idle).await;
    harness.connect(AUTHOR).await;
    let other = harness
        .call(
            LEAD,
            "start_worker",
            json!({"role": "task_worker", "tasks": ["T-3"]}),
        )
        .await;
    let other = other["worker"]["name"].as_str().unwrap().to_owned();
    until_state(&harness, &other, WorkerState::Idle).await;
    harness.connect(&other).await;
    (harness, other)
}

/// The lead queues a task worker for `T-4`; returns the queue entry.
async fn queue_footer(harness: &Harness) -> Value {
    let queued = harness
        .call(
            LEAD,
            "start_worker",
            json!({"role": "task_worker", "tasks": ["T-4"], "queue": true}),
        )
        .await;
    assert_eq!(queued["queued"], true, "{queued}");
    queued
}

/// The agent of the queued `worker.started`, once fold ran the queued start.
async fn until_queued_started(harness: &Harness) -> String {
    eventually(WAIT, async || {
        harness
            .events()
            .await
            .into_iter()
            .find(|event| event.kind == "worker.started" && event.data["queued"] == true)
            .and_then(|event| event.data["agent"].as_str().map(str::to_owned))
            .ok_or(())
    })
    .await
}

#[tokio::test]
async fn acceptance_77_a_worker_whose_proposal_waits_for_review_frees_its_place_for_a_queued_start()
{
    let fake = FakeClaude::new("result");
    let (harness, _other) = two_places_taken(&fake).await;
    queue_footer(&harness).await;

    let page = harness.start_work(AUTHOR, "T-1").await;
    page.write(&[("page.html", "<p>page</p>\n")]);
    assert_eq!(harness.propose(AUTHOR, &page, "Draw the page").await, "P-1");

    let stopped = until_state(&harness, AUTHOR, WorkerState::Stopped).await;
    assert_eq!(stopped.tasks.len(), 2, "the worker keeps its binding");
    let footer = until_queued_started(&harness).await;
    assert_ne!(footer, AUTHOR);
    let claims = harness.call(MAIN, "get_task", json!({"id": "T-2"})).await;
    assert_eq!(
        claims["claim"]["holder"], AUTHOR,
        "the worker keeps its claims"
    );
    assert_eq!(fake.runs_of(AUTHOR).len(), 1);
}

/// When a review asks for changes while both places are taken, the stopped worker waits for a place, and the first place that frees resumes it in its old session.
#[tokio::test]
async fn acceptance_77_requested_changes_resume_the_worker_in_its_old_session_in_the_first_free_place()
 {
    let fake = FakeClaude::new("result");
    let (harness, _other) = two_places_taken(&fake).await;
    queue_footer(&harness).await;
    let page = harness.start_work(AUTHOR, "T-1").await;
    page.write(&[("page.html", "<p>page</p>\n")]);
    harness.propose(AUTHOR, &page, "Draw the page").await;
    let stopped = until_state(&harness, AUTHOR, WorkerState::Stopped).await;
    let footer = until_queued_started(&harness).await;
    // A review owes a resume only when it comes after the worker's last start.
    harness
        .project
        .clock()
        .advance(Duration::from_secs(1))
        .unwrap();
    request_changes(&harness, "P-1", "Split the page.").await;
    assert_eq!(
        worker(&harness, AUTHOR).await.state,
        WorkerState::Stopped,
        "both places are taken"
    );
    harness
        .call(LEAD, "stop_worker", json!({"name": footer}))
        .await;
    let runs = until_runs(&fake, AUTHOR, 2).await;
    assert_eq!(runs[1].flag("--resume"), Some(stopped.session_id.as_str()));
    assert!(
        runs[1].stdin[1].contains("Split the page."),
        "{}",
        runs[1].stdin[1]
    );
    let resumed = until_state(&harness, AUTHOR, WorkerState::Idle).await;
    assert_eq!(resumed.session_id, stopped.session_id);
}

/// An open ask and then a running check run of its own keep the worker's place after its proposal opens; it gives the place up once the last of them ends.
#[tokio::test]
async fn acceptance_77_a_worker_with_an_open_ask_or_a_running_check_run_keeps_its_place() {
    let fake = FakeClaude::new("result");
    let (harness, _other) = two_places_taken(&fake).await;
    fold_daemon::services::projects::ensure_human(
        harness.project.registry(),
        harness.project.clock(),
        &fold_core::HumanName::parse(HUMAN).unwrap(),
    )
    .await
    .unwrap();
    let page = harness.start_work(AUTHOR, "T-1").await;
    let ask = harness
        .send_with(
            AUTHOR,
            json!({"to": [format!("human:{HUMAN}")], "body": "Which colour?", "task": "T-1", "asks_human": true}),
        )
        .await;
    page.write(&[("page.html", "<p>page</p>\n")]);
    harness.propose(AUTHOR, &page, "Draw the page").await;

    let marks = tempfile::TempDir::new().unwrap();
    let started = marks.path().join("started");
    page.write(&[(
        "fold-checks.toml",
        &format!(
            "[[check]]\nname = \"slow\"\nrun = \"touch '{}'; sleep 600\"\n",
            started.display()
        ),
    )]);
    harness
        .call(
            AUTHOR,
            "record_changes",
            json!({"ws": page.workspace, "message": "Add a slow check"}),
        )
        .await;
    let run = harness
        .call(AUTHOR, "run_checks", json!({"task": "T-1"}))
        .await;
    assert_eq!(run["checks"], "running", "{run}");
    let run = run["run"].as_str().unwrap().to_owned();
    eventually(
        WAIT,
        async || if started.exists() { Ok(()) } else { Err(()) },
    )
    .await;

    harness
        .call(AUTHOR, "mark_answered", json!({"message": ask}))
        .await;
    harness
        .call(AUTHOR, "cancel_check_run", json!({"run": run}))
        .await;
    until_state(&harness, AUTHOR, WorkerState::Stopped).await;
    let events = harness.events().await;
    let at = |pick: &dyn Fn(&StoredEvent) -> bool| {
        events
            .iter()
            .position(pick)
            .unwrap_or_else(|| panic!("no such event"))
    };
    let opened = at(&|event| event.kind == "proposal.opened");
    let closed = at(&|event| event.kind == "message.ask_closed");
    let finished = at(&|event| event.kind == "checks.finished");
    let stop = at(&|event| event.kind == "worker.stopped" && event.data["agent"] == AUTHOR);
    assert!(
        opened < closed && closed < finished,
        "the ask ends first, then the run"
    );
    assert!(
        stop > finished,
        "the worker keeps its place until its check run ends"
    );
}

/// A stopped worker whose proposal waits for review is quiet: never shown as stopped or stalled, its lead is told nothing, and Needs you does not list it.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn acceptance_77_a_worker_that_waits_for_review_is_never_stopped_or_stalled() {
    let fake = FakeClaude::new("result");
    let (mut harness, _other) = two_places_taken(&fake).await;
    let page = harness.start_work(AUTHOR, "T-1").await;
    page.write(&[("page.html", "<p>page</p>\n")]);
    harness.propose(AUTHOR, &page, "Draw the page").await;
    until_state(&harness, AUTHOR, WorkerState::Stopped).await;
    harness.disconnect(AUTHOR).await;

    for _ in 0..3 {
        harness
            .project
            .clock()
            .advance(Duration::from_secs(5 * 60))
            .unwrap();
        check_stalls(&harness.handle, harness.project.now())
            .await
            .unwrap();
        let workspace = page.workspace.parse().unwrap();
        let view = WorkspaceLive::clone(&harness.handle.live.get(workspace).unwrap()).view;
        assert_eq!(view.activity, None, "the review wait is quiet");
        assert!(!view.stalled);
    }
    let stalled = harness
        .events()
        .await
        .into_iter()
        .filter(|event| event.kind == "worker.stalled")
        .count();
    assert_eq!(stalled, 0, "fold tells nobody");
    let needs = harness.call(MAIN, "get_needs_you", json!({})).await;
    assert!(!needs.to_string().contains(AUTHOR), "{needs}");
    let task = harness.call(MAIN, "get_task", json!({"id": "T-1"})).await;
    assert_eq!(task["status"], "review");
}
