#![cfg(test)]

use std::path::{Path, PathBuf};
use std::time::Duration;

use axum::http::{Method, StatusCode};
use fold_store::testing::eventually;
use serde_json::{Value, json};

use crate::common::acceptance::{HUMAN, Harness, SLUG};
use crate::worker_resume::MAIN;
#[cfg(feature = "failpoints")]
use crate::workers_failpoints::{arrival, hold};
use crate::workers_support::FakeClaude;

const AREA_LEAD: &str = "web-lead";

/// Long enough for a shell to start on a slow machine.
const SETUP_WAIT: Duration = Duration::from_secs(30);

/// A setup that passes only once `.fold/checks/ready` is there; it runs in fold's check directory `.fold/checks/main`, like a setup that needs a `.env` file the human makes.
const NEEDS_READY: &str =
    "[setup]\nrun = \"test -f ../ready || { echo the ready file is missing >&2; exit 4; }\"\n";

/// A shell loop that a command waits in while a test keeps the file `hold`.
fn waits_while(hold: &Path) -> String {
    format!("while [ -e '{}' ]; do sleep 0.05; done", hold.display())
}

/// The step that the hint of a `setup_preflight_pending` refusal names: a queued start. A wait for `setup.preflight_finished` is no step, since that event has no task and a lead's filtered `wait_for_events` drops it.
fn assert_pending_hint(refused: &Value) {
    let hint = refused["hint"].as_str().unwrap_or_default();
    assert!(
        hint.starts_with("call start_worker again with queue: true"),
        "{refused}"
    );
    assert!(!hint.contains("setup.preflight_finished"), "{refused}");
}

/// The file [`NEEDS_READY`] waits for.
fn ready_file(harness: &Harness) -> PathBuf {
    Path::new(harness.root()).join(".fold/checks/ready")
}

/// A project whose `r1` holds `files`, with the main agent and the lead of area `web`, which has the tasks `T-1` and `T-2`.
async fn project(fake: &FakeClaude, files: &[(&str, &str)]) -> Harness {
    let mut harness = Harness::start_with_files(fake.launcher.clone(), files).await;
    harness.make_main(MAIN).await;
    fold_daemon::services::projects::ensure_human(
        harness.project.registry(),
        harness.project.clock(),
        &fold_core::HumanName::parse(HUMAN).unwrap(),
    )
    .await
    .unwrap();
    harness
        .call(MAIN, "create_label", json!({"name": "ui", "color": "sage"}))
        .await;
    harness
        .call(MAIN, "define_area", json!({"name": "web", "label": "ui"}))
        .await;
    for title in ["Draw the page", "Draw the menu"] {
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
            "start_worker",
            json!({"role": "area_lead", "area": "web"}),
        )
        .await;
    harness.connect(AREA_LEAD).await;
    harness
}

/// The human's Needs you items.
async fn needs_you(harness: &Harness) -> Vec<Value> {
    let (status, body) = harness
        .http(
            Method::GET,
            &format!("/api/v1/projects/{SLUG}/needs-you"),
            None,
            HUMAN,
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    body["items"].as_array().unwrap().clone()
}

/// The `setup_preflight_failed` item, once Needs you shows it.
async fn failed_item(harness: &Harness) -> Value {
    eventually(SETUP_WAIT, async || {
        let items = needs_you(harness).await;
        items
            .iter()
            .find(|item| item["kind"] == "setup_preflight_failed")
            .cloned()
            .ok_or(items)
    })
    .await
}

/// Waits until Needs you shows no `setup_preflight_failed` item.
async fn until_no_item(harness: &Harness) {
    eventually(SETUP_WAIT, async || {
        let items = needs_you(harness).await;
        if items
            .iter()
            .any(|item| item["kind"] == "setup_preflight_failed")
        {
            Err(items)
        } else {
            Ok(())
        }
    })
    .await;
}

/// The data of each stored event of `kind`, oldest first.
async fn events_of(harness: &Harness, kind: &str) -> Vec<Value> {
    harness
        .events()
        .await
        .into_iter()
        .filter(|event| event.kind == kind)
        .map(|event| event.data)
        .collect()
}

/// A human's POST of `action` on the setup preflight. A run again waits first until the preflight that ended has let go of its mark of a running setup, which happens just after its event commits.
async fn post(harness: &Harness, action: &str) -> (StatusCode, Value) {
    if action == "runs" {
        harness.handle.checks.wait_idle().await;
    }
    harness
        .http(
            Method::POST,
            &format!("/api/v1/projects/{SLUG}/setup-preflight/{action}"),
            None,
            HUMAN,
        )
        .await
}

/// Acceptance 80: main's `[setup]` fails at the project's open, so Needs you shows the item with the end of the setup's log and its two actions, and a task worker start is refused with `setup_preflight_failed`. The lead queues a start; the human makes what the setup needs and runs it again: the pass ends the item, runs the queued start and lets the lead's next start through.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn acceptance_80_a_failed_setup_refuses_task_worker_starts_until_it_passes() {
    let fake = FakeClaude::new("result");
    let harness = project(&fake, &[("fold-checks.toml", NEEDS_READY)]).await;

    let item = failed_item(&harness).await;
    assert_eq!(item["screen"], "repository", "{item}");
    assert_eq!(item["paths"], json!(["fold-checks.toml"]));
    assert!(
        item["title"].as_str().unwrap().contains("r1 (exit 4)"),
        "{item}"
    );
    assert!(
        item["log"]
            .as_str()
            .unwrap()
            .contains("the ready file is missing"),
        "{item}"
    );
    assert_eq!(
        item["actions"],
        json!([{"action": "run_setup_again"}, {"action": "let_starts_continue"}])
    );
    let finished = events_of(&harness, "setup.preflight_finished").await;
    assert_eq!(
        finished,
        vec![json!({"revision": "r1", "result": "failed", "exit_code": 4})]
    );
    harness.handle.checks.wait_idle().await;

    let refused = harness
        .refused(
            AREA_LEAD,
            "start_worker",
            json!({"role": "task_worker", "tasks": ["T-1"], "queue": false}),
        )
        .await;
    assert_eq!(refused["code"], "setup_preflight_failed", "{refused}");
    assert!(
        refused["hint"]
            .as_str()
            .unwrap()
            .contains("run the setup again"),
        "{refused}"
    );
    let task = harness.call(MAIN, "get_task", json!({"id": "T-1"})).await;
    assert!(
        task["claim"].is_null(),
        "a refused start gives no claim: {task}"
    );

    let queued = harness
        .call(
            AREA_LEAD,
            "start_worker",
            json!({"role": "task_worker", "tasks": ["T-2"], "queue": true}),
        )
        .await;
    assert_eq!(queued["queued"], true, "{queued}");

    std::fs::write(ready_file(&harness), "yes\n").unwrap();
    let (status, body) = post(&harness, "runs").await;
    assert_eq!(status, StatusCode::ACCEPTED, "{body}");
    assert_eq!(body["revision"], "r1");
    until_no_item(&harness).await;
    let finished = events_of(&harness, "setup.preflight_finished").await;
    assert_eq!(finished.last().unwrap()["result"], "passed", "{finished:?}");
    eventually(SETUP_WAIT, async || {
        let task = harness.call(MAIN, "get_task", json!({"id": "T-2"})).await;
        if task["claim"]["holder"].is_string() {
            Ok(())
        } else {
            Err(task)
        }
    })
    .await;

    let started = harness
        .call(
            AREA_LEAD,
            "start_worker",
            json!({"role": "task_worker", "tasks": ["T-1"]}),
        )
        .await;
    assert!(started["worker"]["name"].is_string(), "{started}");
}

/// Acceptance 80, the first start: while the preflight of the project's open still runs, a task worker start answers at once with `setup_preflight_pending`, and a start with `queue: true` waits in the queue. The setup fails, so the queued start keeps waiting and the item opens.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn acceptance_80_a_start_answers_at_once_while_the_preflight_runs() {
    let gate = tempfile::tempdir().unwrap();
    let hold = gate.path().join("hold");
    std::fs::write(&hold, "").unwrap();
    let checks = format!("[setup]\nrun = \"{}; exit 4\"\n", waits_while(&hold));
    let fake = FakeClaude::new("result");
    let harness = project(&fake, &[("fold-checks.toml", &checks)]).await;

    let asked = std::time::Instant::now();
    let refused = harness
        .refused(
            AREA_LEAD,
            "start_worker",
            json!({"role": "task_worker", "tasks": ["T-1"], "queue": false}),
        )
        .await;
    assert_eq!(refused["code"], "setup_preflight_pending", "{refused}");
    assert_pending_hint(&refused);
    assert!(
        asked.elapsed() < Duration::from_secs(2),
        "the start waited for the preflight: {:?}",
        asked.elapsed()
    );
    assert!(
        events_of(&harness, "setup.preflight_finished")
            .await
            .is_empty()
    );
    let queued = harness
        .call(
            AREA_LEAD,
            "start_worker",
            json!({"role": "task_worker", "tasks": ["T-1"], "queue": true}),
        )
        .await;
    assert_eq!(queued["queued"], true, "{queued}");
    let workers = harness.call(AREA_LEAD, "list_workers", json!({})).await;
    assert_eq!(
        workers["queue"][0]["waiting_for"], "setup_of_main",
        "{workers}"
    );

    std::fs::remove_file(&hold).unwrap();
    failed_item(&harness).await;
    assert_eq!(
        events_of(&harness, "setup.preflight_finished").await,
        vec![json!({"revision": "r1", "result": "failed", "exit_code": 4})]
    );
    let workers = harness.call(AREA_LEAD, "list_workers", json!({})).await;
    assert_eq!(workers["queue"].as_array().unwrap().len(), 1, "{workers}");
    assert_eq!(
        workers["queue"][0]["waiting_for"], "setup_of_main_failed",
        "{workers}"
    );
    let task = harness.call(MAIN, "get_task", json!({"id": "T-1"})).await;
    assert!(task["claim"].is_null(), "{task}");
}

/// Acceptance 80, the override: a start queued while the setup fails waits in the queue; the human lets starts continue, which ends the item, runs the queued start and lets the next start through. A second override has nothing to let pass.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn acceptance_80_a_human_lets_task_workers_start_anyway() {
    let fake = FakeClaude::new("result");
    let harness = project(&fake, &[("fold-checks.toml", NEEDS_READY)]).await;
    failed_item(&harness).await;

    let queued = harness
        .call(
            AREA_LEAD,
            "start_worker",
            json!({"role": "task_worker", "tasks": ["T-1"], "queue": true}),
        )
        .await;
    assert_eq!(queued["queued"], true, "{queued}");

    let (status, body) = post(&harness, "override").await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body["revision"], "r1");
    until_no_item(&harness).await;
    let overridden = events_of(&harness, "setup.preflight_overridden").await;
    assert_eq!(overridden, vec![json!({"revision": "r1"})]);
    eventually(SETUP_WAIT, async || {
        let task = harness.call(MAIN, "get_task", json!({"id": "T-1"})).await;
        if task["claim"]["holder"] == "web-worker" {
            Ok(())
        } else {
            Err(task)
        }
    })
    .await;

    let started = harness
        .call(
            AREA_LEAD,
            "start_worker",
            json!({"role": "task_worker", "tasks": ["T-2"]}),
        )
        .await;
    assert!(started["worker"]["name"].is_string(), "{started}");

    let (status, body) = post(&harness, "override").await;
    assert_eq!(status, StatusCode::BAD_REQUEST, "{body}");
    assert_eq!(body["error"]["details"]["reason"], "no_failed_preflight");
}

/// Acceptance 80, a fix on main: the main agent changes main's `fold-checks.toml` to a setup that passes, and the preflight that the change runs ends the item.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn acceptance_80_a_fixed_checks_file_on_main_clears_the_item() {
    let fake = FakeClaude::new("result");
    let harness = project(&fake, &[("fold-checks.toml", NEEDS_READY)]).await;
    failed_item(&harness).await;

    let recorded = harness
        .record_on_main(
            MAIN,
            &[("fold-checks.toml", "[setup]\nrun = \"true\"\n")],
            "Drop the ready file from the setup",
        )
        .await;
    let submitted = harness
        .call(
            MAIN,
            "submit_main_change",
            json!({"changeset": recorded["changeset"], "message": "Drop the ready file from the setup"}),
        )
        .await;
    assert_eq!(submitted["result"], "succeeded", "{submitted}");

    until_no_item(&harness).await;
    let finished = events_of(&harness, "setup.preflight_finished").await;
    assert_eq!(
        finished.last().unwrap(),
        &json!({"revision": "r2", "result": "passed", "exit_code": null})
    );
}

/// Acceptance 80, no `[setup]`: fold runs no preflight, stores no result and starts task workers as before; a run again has no setup to run.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn acceptance_80_no_setup_means_no_preflight() {
    let fake = FakeClaude::new("result");
    let harness = project(&fake, &[]).await;
    harness.handle.checks.wait_idle().await;

    let started = harness
        .call(
            AREA_LEAD,
            "start_worker",
            json!({"role": "task_worker", "tasks": ["T-1"]}),
        )
        .await;
    assert_eq!(started["worker"]["name"], "web-worker", "{started}");
    assert!(
        events_of(&harness, "setup.preflight_finished")
            .await
            .is_empty()
    );
    let rows: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM setup_preflights")
        .fetch_one(harness.handle.store.read())
        .await
        .unwrap();
    assert_eq!(rows, 0);
    let (status, body) = post(&harness, "runs").await;
    assert_eq!(status, StatusCode::BAD_REQUEST, "{body}");
    assert_eq!(body["error"]["details"]["reason"], "no_setup");
}

/// Acceptance 80, one preflight at a time: a run again while one runs is refused with `setup_preflight_running`.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn acceptance_80_one_preflight_runs_at_a_time() {
    let gate = tempfile::tempdir().unwrap();
    let hold = gate.path().join("hold");
    let checks = format!("[setup]\nrun = \"{}\"\n", waits_while(&hold));
    let fake = FakeClaude::new("result");
    let harness = project(&fake, &[("fold-checks.toml", &checks)]).await;
    eventually(SETUP_WAIT, async || {
        let finished = events_of(&harness, "setup.preflight_finished").await;
        if finished.is_empty() {
            Err(finished)
        } else {
            Ok(())
        }
    })
    .await;

    std::fs::write(&hold, "").unwrap();
    let (status, body) = post(&harness, "runs").await;
    assert_eq!(status, StatusCode::ACCEPTED, "{body}");
    let (status, body) = harness
        .http(
            Method::POST,
            &format!("/api/v1/projects/{SLUG}/setup-preflight/runs"),
            None,
            HUMAN,
        )
        .await;
    assert_eq!(status, StatusCode::CONFLICT, "{body}");
    assert_eq!(body["error"]["code"], "setup_preflight_running");
    std::fs::remove_file(&hold).unwrap();
    eventually(SETUP_WAIT, async || {
        let finished = events_of(&harness, "setup.preflight_finished").await;
        if finished.len() == 2 {
            Ok(())
        } else {
            Err(finished)
        }
    })
    .await;
}

/// Acceptance 80, a busy check folder: while the integration check of a direct change holds fold's check directory, a human's run again waits for it; meanwhile a task worker start answers at once with `setup_preflight_pending` and a start with `queue: true` waits. When the check ends, the preflight passes and the queued start runs.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn acceptance_80_a_start_answers_at_once_while_the_preflight_waits_for_the_check_folder() {
    let gate = tempfile::tempdir().unwrap();
    let hold = gate.path().join("hold");
    let busy = gate.path().join("busy");
    let checks = format!(
        "[setup]\nrun = \"true\"\n\n[[check]]\nname = \"e2e\"\nrun = \"touch '{}'; {}\"\nstage = \"integration\"\n",
        busy.display(),
        waits_while(&hold)
    );
    let fake = FakeClaude::new("result");
    let harness = project(&fake, &[("fold-checks.toml", &checks)]).await;
    eventually(SETUP_WAIT, async || {
        let finished = events_of(&harness, "setup.preflight_finished").await;
        if finished.is_empty() {
            Err(finished)
        } else {
            Ok(())
        }
    })
    .await;
    harness.handle.checks.wait_idle().await;

    std::fs::write(&hold, "").unwrap();
    let recorded = harness
        .record_on_main(MAIN, &[("notes.md", "notes\n")], "Add the notes")
        .await;
    let submit = harness.call(
        MAIN,
        "submit_main_change",
        json!({"changeset": recorded["changeset"], "message": "Add the notes"}),
    );
    let while_busy = async {
        eventually(SETUP_WAIT, async || {
            if busy.exists() {
                Ok(())
            } else {
                Err("the direct change's integration check does not run yet")
            }
        })
        .await;
        let (status, body) = harness
            .http(
                Method::POST,
                &format!("/api/v1/projects/{SLUG}/setup-preflight/runs"),
                None,
                HUMAN,
            )
            .await;
        assert_eq!(status, StatusCode::ACCEPTED, "{body}");

        let asked = std::time::Instant::now();
        let refused = harness
            .refused(
                AREA_LEAD,
                "start_worker",
                json!({"role": "task_worker", "tasks": ["T-1"], "queue": false}),
            )
            .await;
        assert_eq!(refused["code"], "setup_preflight_pending", "{refused}");
        assert_pending_hint(&refused);
        assert!(
            asked.elapsed() < Duration::from_secs(2),
            "the start waited for the preflight: {:?}",
            asked.elapsed()
        );
        let queued = harness
            .call(
                AREA_LEAD,
                "start_worker",
                json!({"role": "task_worker", "tasks": ["T-2"], "queue": true}),
            )
            .await;
        assert_eq!(queued["queued"], true, "{queued}");
        assert_eq!(
            events_of(&harness, "setup.preflight_finished").await.len(),
            1,
            "the run again waits for the check directory"
        );
        std::fs::remove_file(&hold).unwrap();
    };
    let (submitted, ()) = tokio::join!(submit, while_busy);
    assert_eq!(submitted["result"], "succeeded", "{submitted}");

    eventually(SETUP_WAIT, async || {
        let finished = events_of(&harness, "setup.preflight_finished").await;
        if finished.len() == 2 {
            Ok(finished)
        } else {
            Err(finished)
        }
    })
    .await;
    eventually(SETUP_WAIT, async || {
        let task = harness.call(MAIN, "get_task", json!({"id": "T-2"})).await;
        if task["claim"]["holder"].is_string() {
            Ok(())
        } else {
            Err(task)
        }
    })
    .await;
}

/// Acceptance 80, a change of main that keeps the checks file: its preflight finds the result stored, holds the preflight lock meanwhile and commits nothing. A queued start that a human's override wakes meets the held lock and runs once the lock is free.
#[cfg(feature = "failpoints")]
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn acceptance_80_a_queued_start_that_meets_a_check_of_the_stored_result_runs_after_it() {
    let scenario = fail::FailScenario::setup();
    let fake = FakeClaude::new("result");
    let harness = project(&fake, &[("fold-checks.toml", NEEDS_READY)]).await;
    failed_item(&harness).await;
    harness.handle.checks.wait_idle().await;
    let queued = harness
        .call(
            AREA_LEAD,
            "start_worker",
            json!({"role": "task_worker", "tasks": ["T-1"], "queue": true}),
        )
        .await;
    assert_eq!(queued["queued"], true, "{queued}");

    let (checking, end_check) = hold("setup_preflight_before_unlock");
    let recorded = harness
        .record_on_main(MAIN, &[("notes.md", "notes\n")], "Add the notes")
        .await;
    let submitted = harness
        .call(
            MAIN,
            "submit_main_change",
            json!({"changeset": recorded["changeset"], "message": "Add the notes"}),
        )
        .await;
    assert_eq!(submitted["result"], "succeeded", "{submitted}");
    arrival(checking).await;

    let (met, go_on) = hold("queued_start_met_the_preflight");
    let (status, body) = post(&harness, "override").await;
    assert_eq!(status, StatusCode::OK, "{body}");
    arrival(met).await;
    end_check.send(()).unwrap();
    go_on.send(()).unwrap();

    eventually(SETUP_WAIT, async || {
        let task = harness.call(MAIN, "get_task", json!({"id": "T-1"})).await;
        if task["claim"]["holder"].is_string() {
            Ok(())
        } else {
            Err(task)
        }
    })
    .await;
    scenario.teardown();
}

/// A human's POST of a run again, at once.
#[cfg(feature = "failpoints")]
async fn run_again(harness: &Harness) -> (StatusCode, Value) {
    harness
        .http(
            Method::POST,
            &format!("/api/v1/projects/{SLUG}/setup-preflight/runs"),
            None,
            HUMAN,
        )
        .await
}

/// A start of a task worker for `task` that answers at once instead of queueing.
#[cfg(feature = "failpoints")]
fn start_now(task: &str) -> Value {
    json!({"role": "task_worker", "tasks": [task], "queue": false})
}

/// The main agent changes `path` on main to `text` by a direct change, which runs the check of main's setup preflight.
#[cfg(feature = "failpoints")]
async fn change_main(harness: &Harness, path: &str, text: &str) {
    let recorded = harness
        .record_on_main(MAIN, &[(path, text)], "Change main")
        .await;
    let submitted = harness
        .call(
            MAIN,
            "submit_main_change",
            json!({"changeset": recorded["changeset"], "message": "Change main"}),
        )
        .await;
    assert_eq!(submitted["result"], "succeeded", "{submitted}");
}

/// Waits until `count` `setup.preflight_finished` events are stored and gives them.
#[cfg(feature = "failpoints")]
async fn finished(harness: &Harness, count: usize) -> Vec<Value> {
    eventually(SETUP_WAIT, async || {
        let finished = events_of(harness, "setup.preflight_finished").await;
        if finished.len() == count {
            Ok(finished)
        } else {
            Err(finished)
        }
    })
    .await
}

/// Waits until `path` exists.
#[cfg(feature = "failpoints")]
async fn until_exists(path: &Path) {
    eventually(SETUP_WAIT, async || {
        if path.exists() {
            Ok(())
        } else {
            Err(path.display().to_string())
        }
    })
    .await;
}

/// Acceptance 80, no `[setup]`: while the check of main holds the preflight lock after a change of main, a task worker start goes through, since no setup runs and none is due.
#[cfg(feature = "failpoints")]
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn acceptance_80_a_held_check_of_main_without_setup_refuses_no_start() {
    let scenario = fail::FailScenario::setup();
    let fake = FakeClaude::new("result");
    let harness = project(&fake, &[]).await;
    harness.handle.checks.wait_idle().await;

    let (checking, end_check) = hold("setup_preflight_before_unlock");
    change_main(&harness, "notes.md", "notes\n").await;
    arrival(checking).await;
    let started = harness
        .call(AREA_LEAD, "start_worker", start_now("T-1"))
        .await;
    assert_eq!(started["worker"]["name"], "web-worker", "{started}");
    end_check.send(()).unwrap();
    drop(end_check);
    assert!(
        events_of(&harness, "setup.preflight_finished")
            .await
            .is_empty()
    );
    scenario.teardown();
}

/// Acceptance 80, a stored result: while the check of main holds the preflight lock after a change of main that keeps the checks file, a task worker start goes through and a run again is taken. The run again waits for the lock and refuses a second one meanwhile; while its setup runs, a start answers `setup_preflight_pending` and a run again `setup_preflight_running`; once its result is stored, a start goes through.
#[cfg(feature = "failpoints")]
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn acceptance_80_a_held_check_of_a_stored_result_refuses_no_start_and_no_run_again() {
    let scenario = fail::FailScenario::setup();
    let gate = tempfile::tempdir().unwrap();
    let hold_file = gate.path().join("hold");
    let busy = gate.path().join("busy");
    let checks = format!(
        "[setup]\nrun = \"touch '{}'; {}\"\n",
        busy.display(),
        waits_while(&hold_file)
    );
    let fake = FakeClaude::new("result");
    let harness = project(&fake, &[("fold-checks.toml", &checks)]).await;
    finished(&harness, 1).await;
    harness.handle.checks.wait_idle().await;
    std::fs::remove_file(&busy).unwrap();

    let (checking, end_check) = hold("setup_preflight_before_unlock");
    change_main(&harness, "notes.md", "notes\n").await;
    arrival(checking).await;
    let started = harness
        .call(AREA_LEAD, "start_worker", start_now("T-1"))
        .await;
    assert!(started["worker"]["name"].is_string(), "{started}");
    std::fs::write(&hold_file, "").unwrap();
    let (status, body) = run_again(&harness).await;
    assert_eq!(status, StatusCode::ACCEPTED, "{body}");
    let (status, body) = run_again(&harness).await;
    assert_eq!(status, StatusCode::CONFLICT, "{body}");
    assert_eq!(body["error"]["code"], "setup_preflight_running");
    end_check.send(()).unwrap();
    drop(end_check);

    until_exists(&busy).await;
    let refused = harness
        .refused(AREA_LEAD, "start_worker", start_now("T-2"))
        .await;
    assert_eq!(refused["code"], "setup_preflight_pending", "{refused}");
    let (status, body) = run_again(&harness).await;
    assert_eq!(status, StatusCode::CONFLICT, "{body}");
    assert_eq!(body["error"]["code"], "setup_preflight_running");

    std::fs::remove_file(&hold_file).unwrap();
    finished(&harness, 2).await;
    harness.handle.checks.wait_idle().await;
    let started = harness
        .call(AREA_LEAD, "start_worker", start_now("T-2"))
        .await;
    assert!(started["worker"]["name"].is_string(), "{started}");
    scenario.teardown();
}

/// Acceptance 80, a failure and then no `[setup]`: after main's checks file loses its `[setup]` following a stored failure, a task worker start answers `setup_preflight_pending` while the check of main holds the lock and has stored nothing, and goes through once `no_setup` is stored.
#[cfg(feature = "failpoints")]
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn acceptance_80_a_start_after_a_failure_waits_until_no_setup_is_stored() {
    let scenario = fail::FailScenario::setup();
    let fake = FakeClaude::new("result");
    let harness = project(&fake, &[("fold-checks.toml", NEEDS_READY)]).await;
    failed_item(&harness).await;
    harness.handle.checks.wait_idle().await;

    let (locked, go_on) = hold("setup_preflight_locked");
    change_main(&harness, "fold-checks.toml", "# no setup\n").await;
    arrival(locked).await;
    let refused = harness
        .refused(AREA_LEAD, "start_worker", start_now("T-1"))
        .await;
    assert_eq!(refused["code"], "setup_preflight_pending", "{refused}");
    go_on.send(()).unwrap();
    drop(go_on);

    let stored = finished(&harness, 2).await;
    assert_eq!(
        stored[1],
        json!({"revision": "r2", "result": "no_setup", "exit_code": null})
    );
    harness.handle.checks.wait_idle().await;
    let started = harness
        .call(AREA_LEAD, "start_worker", start_now("T-1"))
        .await;
    assert!(started["worker"]["name"].is_string(), "{started}");
    scenario.teardown();
}

/// Acceptance 80, the gap before the mark: a change of main's `[setup]` leaves no stored result, and the check of main holds the preflight lock before it marks a running setup. A queued start that meets the lock in that gap waits, and runs only after the new result is stored.
#[cfg(feature = "failpoints")]
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn acceptance_80_a_queued_start_in_the_gap_before_the_mark_runs_after_the_result() {
    let scenario = fail::FailScenario::setup();
    let fake = FakeClaude::new("result");
    let harness = project(&fake, &[("fold-checks.toml", "[setup]\nrun = \"true\"\n")]).await;
    finished(&harness, 1).await;
    harness.handle.checks.wait_idle().await;

    let (locked, go_on) = hold("setup_preflight_locked");
    change_main(
        &harness,
        "fold-checks.toml",
        "[setup]\nrun = \"true; true\"\n",
    )
    .await;
    arrival(locked).await;
    let (met, met_go_on) = hold("queued_start_met_the_preflight");
    let queued = harness
        .call(
            AREA_LEAD,
            "start_worker",
            json!({"role": "task_worker", "tasks": ["T-1"], "queue": true}),
        )
        .await;
    assert_eq!(queued["queued"], true, "{queued}");
    arrival(met).await;
    met_go_on.send(()).unwrap();
    drop(met_go_on);
    let task = harness.call(MAIN, "get_task", json!({"id": "T-1"})).await;
    assert!(task["claim"].is_null(), "{task}");
    assert_eq!(
        events_of(&harness, "setup.preflight_finished").await.len(),
        1
    );
    go_on.send(()).unwrap();
    drop(go_on);

    eventually(SETUP_WAIT, async || {
        let task = harness.call(MAIN, "get_task", json!({"id": "T-1"})).await;
        if task["claim"]["holder"].is_string() {
            Ok(())
        } else {
            Err(task)
        }
    })
    .await;
    let events = harness.events().await;
    let stored = events
        .iter()
        .rposition(|event| event.kind == "setup.preflight_finished")
        .unwrap();
    let claimed = events
        .iter()
        .position(|event| event.kind == "claim.acquired" && event.task.as_deref() == Some("T-1"))
        .unwrap();
    assert_eq!(events[stored].data["revision"], "r2");
    assert!(
        stored < claimed,
        "the start ran before the result was stored"
    );
    scenario.teardown();
}
