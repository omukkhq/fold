#![cfg(test)]

use std::path::{Path, PathBuf};

use axum::http::{Method, StatusCode};
use fold_core::events::types;
use fold_core::{Actor, AgentActor, Tag, WorkerName};
use fold_daemon::services::events::BusMessage;
use fold_daemon::services::reviews::DirectChange;
use serde_json::{Value, json};
use tokio::sync::broadcast;

use crate::common::acceptance::{HUMAN, Harness, WAIT};

const MAIN: &str = "main";

/// The integration check of the gate: it waits while `hold` exists and then fails while `fail` exists.
struct Gate {
    _dir: tempfile::TempDir,
    hold: PathBuf,
    fail: PathBuf,
}

/// Starts a project whose main agent put the gate's integration check on main with a direct change.
async fn gated() -> (Harness, Gate) {
    let mut h = Harness::start().await;
    h.connect_tagged(MAIN, &["main"]).await;
    let dir = tempfile::tempdir().unwrap();
    let hold = dir.path().join("hold");
    let fail = dir.path().join("fail");
    let checks = format!(
        "[[check]]\nname = \"gate\"\nrun = \"while [ -e '{}' ]; do sleep 0.05; done; test ! -e '{}'\"\nstage = \"integration\"\n",
        hold.display(),
        fail.display()
    );
    let changeset = recorded(&h, &[("fold-checks.toml", &checks)], "Add the gate").await;
    assert_eq!(submit(&h, &changeset).await["result"], "succeeded");
    let gate = Gate {
        _dir: dir,
        hold,
        fail,
    };
    (h, gate)
}

/// The main agent writes `files` in its main workspace and records them; returns the changeset.
async fn recorded(h: &Harness, files: &[(&str, &str)], message: &str) -> String {
    let opened = h.call(MAIN, "open_main_workspace", json!({})).await;
    let dir = Path::new(h.root()).join(opened["path"].as_str().unwrap());
    for (path, text) in files {
        let at = dir.join(path);
        std::fs::create_dir_all(at.parent().unwrap()).unwrap();
        std::fs::write(at, text).unwrap();
    }
    let recorded = h
        .call(
            MAIN,
            "record_changes",
            json!({"ws": opened["workspace"], "message": message}),
        )
        .await;
    recorded["changeset"].as_str().unwrap().to_owned()
}

fn submit_arguments(changeset: &str) -> Value {
    json!({"changeset": changeset, "message": "The user's change"})
}

async fn submit(h: &Harness, changeset: &str) -> Value {
    h.call(MAIN, "submit_main_change", submit_arguments(changeset))
        .await
}

/// The main agent as the service sees it.
fn main_agent() -> Actor {
    let worker = WorkerName::parse(MAIN).unwrap();
    Actor::Agent(AgentActor {
        agent: worker.agent(),
        worker,
        tags: vec![Tag::parse("main").unwrap()],
    })
}

/// A submit of `changeset` by the main agent straight through the service, which a test can cancel by dropping it.
fn submit_in_task(h: &Harness, changeset: &str) -> tokio::task::JoinHandle<()> {
    let reviews = h.handle.reviews(&h.state.registry);
    let change = DirectChange {
        changeset: changeset.parse().unwrap(),
        message: "Never integrates".to_owned(),
    };
    tokio::spawn(async move {
        let ended = reviews.integrate_direct(&main_agent(), change).await;
        panic!("the direct change took a turn the test holds: {ended:?}");
    })
}

/// The `direct_integration` of the main workspace in the waiting-changes route.
async fn state(h: &Harness) -> Value {
    let (status, body) = h
        .http(
            Method::GET,
            "/api/v1/projects/demo/waiting-changes",
            None,
            HUMAN,
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    let main = &body["workspaces"][0];
    assert_eq!(main["kind"], "main", "{body}");
    main["direct_integration"].clone()
}

/// Waits for the next live `direct_change.queue_changed` event of `changeset`.
async fn queue_changed(events: &mut broadcast::Receiver<BusMessage>, changeset: &str) {
    let wait = async {
        loop {
            match events.recv().await {
                Ok(BusMessage::Live(event))
                    if event.event_type == types::DIRECT_CHANGE_QUEUE_CHANGED =>
                {
                    assert_eq!(event.data, json!({"changeset": changeset}));
                    return;
                }
                Ok(_) => {}
                Err(error) => panic!("the bus ended: {error}"),
            }
        }
    };
    tokio::time::timeout(WAIT, wait)
        .await
        .expect("direct_change.queue_changed within the wait");
}

/// Reads the route until the queued mark of `changeset` is released, and asserts that each read gives `queued` or `running`; then gives the read after the release.
async fn until_released(
    h: &Harness,
    events: &mut broadcast::Receiver<BusMessage>,
    changeset: &str,
) -> Value {
    let released = queue_changed(events, changeset);
    tokio::pin!(released);
    loop {
        tokio::select! {
            () = &mut released => break,
            read = state(h) => {
                let state = read["state"].as_str().unwrap().to_owned();
                assert!(state == "queued" || state == "running", "{read}");
            }
        }
    }
    state(h).await
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_submitted_direct_change_is_queued_until_its_run_is_stored_and_then_runs() {
    let (h, gate) = gated().await;
    std::fs::write(&gate.hold, "").unwrap();
    let changeset = recorded(&h, &[("docs/notes.md", "notes\n")], "Add the notes").await;
    assert_eq!(state(&h).await, json!({"state": "none"}));
    let turn = h.handle.integration.lock().await;
    let mut events = h.handle.bus.subscribe();

    let watch = async {
        queue_changed(&mut events, &changeset).await;
        assert_eq!(state(&h).await, json!({"state": "queued"}));
        drop(turn);
        let running = until_released(&h, &mut events, &changeset).await;
        assert_eq!(running["state"], "running", "{running}");
        std::fs::remove_file(&gate.hold).unwrap();
    };
    let (submitted, ()) = tokio::join!(submit(&h, &changeset), watch);
    assert_eq!(submitted["result"], "succeeded", "{submitted}");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_new_submit_after_failed_checks_is_queued_and_then_runs() {
    let (h, gate) = gated().await;
    std::fs::write(&gate.fail, "").unwrap();
    let changeset = recorded(&h, &[("docs/notes.md", "notes\n")], "Add the notes").await;
    let failed = submit(&h, &changeset).await;
    assert_eq!(failed["result"], "checks_failed", "{failed}");
    let failed_run = failed["run"].clone();
    assert_eq!(
        state(&h).await,
        json!({"state": "failed", "reason": "checks_failed", "check_run": failed_run})
    );
    std::fs::remove_file(&gate.fail).unwrap();
    std::fs::write(&gate.hold, "").unwrap();
    let turn = h.handle.integration.lock().await;
    let mut events = h.handle.bus.subscribe();

    let watch = async {
        queue_changed(&mut events, &changeset).await;
        assert_eq!(state(&h).await, json!({"state": "queued"}));
        drop(turn);
        let running = until_released(&h, &mut events, &changeset).await;
        assert_eq!(running["state"], "running", "{running}");
        assert_ne!(running["check_run"], failed_run);
        std::fs::remove_file(&gate.hold).unwrap();
    };
    let (submitted, ()) = tokio::join!(submit(&h, &changeset), watch);
    assert_eq!(submitted["result"], "succeeded", "{submitted}");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_conflicting_direct_change_releases_its_mark_and_shows_none() {
    let mut h = Harness::start().await;
    h.connect_tagged(MAIN, &["main"]).await;
    let changeset = recorded(&h, &[("docs/notes.md", "main\n")], "Add the notes").await;
    let task = h.create_task("backend", "Write the notes").await;
    let work = h.start_work("backend", &task).await;
    work.write(&[("docs/notes.md", "task\n")]);
    let proposal = h.propose("backend", &work, "Write the notes").await;
    h.give_review("review", &proposal).await;
    h.approve(&proposal).await;
    let integrated = h
        .call(
            "review",
            "integrate_proposal",
            json!({"id": proposal, "expected_version": 1}),
        )
        .await;
    assert_eq!(integrated["result"], "succeeded", "{integrated}");
    let turn = h.handle.integration.lock().await;
    let mut events = h.handle.bus.subscribe();

    let watch = async {
        queue_changed(&mut events, &changeset).await;
        assert_eq!(state(&h).await, json!({"state": "queued"}));
        drop(turn);
        queue_changed(&mut events, &changeset).await;
        assert_eq!(state(&h).await, json!({"state": "none"}));
    };
    let (refused, ()) = tokio::join!(
        h.refused(MAIN, "submit_main_change", submit_arguments(&changeset)),
        watch
    );
    assert_eq!(refused["code"], "integration_conflicted", "{refused}");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_cancelled_submit_releases_only_its_own_mark() {
    let mut h = Harness::start().await;
    h.connect_tagged(MAIN, &["main"]).await;
    let changeset = recorded(&h, &[("docs/notes.md", "notes\n")], "Add the notes").await;
    let turn = h.handle.integration.lock().await;
    let mut events = h.handle.bus.subscribe();

    let first = submit_in_task(&h, &changeset);
    queue_changed(&mut events, &changeset).await;
    assert_eq!(state(&h).await, json!({"state": "queued"}));
    let second = submit_in_task(&h, &changeset);
    queue_changed(&mut events, &changeset).await;

    first.abort();
    assert!(first.await.unwrap_err().is_cancelled());
    queue_changed(&mut events, &changeset).await;
    assert_eq!(
        state(&h).await,
        json!({"state": "queued"}),
        "the other submit still waits"
    );

    second.abort();
    assert!(second.await.unwrap_err().is_cancelled());
    queue_changed(&mut events, &changeset).await;
    assert_eq!(state(&h).await, json!({"state": "none"}));
    assert_eq!(h.handle.integration.waiting_first(), 0);
    drop(turn);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_restart_forgets_a_queued_submit() {
    let mut h = Harness::start().await;
    h.connect_tagged(MAIN, &["main"]).await;
    let changeset = recorded(&h, &[("docs/notes.md", "notes\n")], "Add the notes").await;
    let turn = h.handle.integration.lock().await;
    let mut events = h.handle.bus.subscribe();
    let waiting = submit_in_task(&h, &changeset);
    queue_changed(&mut events, &changeset).await;
    assert_eq!(state(&h).await, json!({"state": "queued"}));

    h.restart().await;

    assert_eq!(state(&h).await, json!({"state": "none"}));
    waiting.abort();
    drop(turn);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_submit_by_another_agent_is_refused_without_a_mark() {
    let mut h = Harness::start().await;
    h.connect_tagged(MAIN, &["main"]).await;
    let changeset = recorded(&h, &[("docs/notes.md", "notes\n")], "Add the notes").await;
    let turn = h.handle.integration.lock().await;
    let mut events = h.handle.bus.subscribe();

    let refused = tokio::time::timeout(
        WAIT,
        h.refused(
            "backend",
            "submit_main_change",
            submit_arguments(&changeset),
        ),
    )
    .await
    .expect("the refusal does not wait for the integration turn");
    assert_eq!(refused["code"], "main_agent_required", "{refused}");
    while let Ok(message) = events.try_recv() {
        if let BusMessage::Live(event) = message {
            assert_ne!(
                event.event_type,
                types::DIRECT_CHANGE_QUEUE_CHANGED,
                "a refused submit publishes no queue change"
            );
        }
    }
    assert_eq!(state(&h).await, json!({"state": "none"}));
    drop(turn);
}
