#![cfg(test)]

use std::time::Duration;

use axum::http::{Method, StatusCode};
use fold_core::events::types;
use fold_core::{WorkerState, codes};
use fold_daemon::services::agents::{QUEUE_PASS_EVERY, follow_queued_starts};
use fold_daemon::services::events::BusMessage;
use fold_store::testing::eventually;
use serde_json::{Value, json};
use tokio::sync::broadcast::{Receiver, error::TryRecvError};

use crate::common::acceptance::{Harness, WAIT, body};
use crate::worker_resume::{
    TASK_WORKER, proposed_by_a_task_worker, request_changes, until_state, worker,
};
use crate::workers_support::FakeClaude;

const MAIN: &str = "frontend";
const WEB_LEAD: &str = "web-lead";
const API_LEAD: &str = "api-lead";

/// Two areas: `web` over label `ui` with `T-1` to `T-4`, and `api` over label `srv` with `T-5` to `T-7`, each with its lead, and at most two task workers at once.
async fn two_areas(harness: &mut Harness) {
    harness.make_main(MAIN).await;
    let config = std::path::Path::new(harness.root()).join(".fold/config.toml");
    std::fs::write(&config, "[workers]\ntask_worker = 2\n").unwrap();
    for (area, label, count) in [("web", "ui", 4), ("api", "srv", 3)] {
        harness
            .call(
                MAIN,
                "create_label",
                json!({"name": label, "color": "sage"}),
            )
            .await;
        harness
            .call(MAIN, "define_area", json!({"name": area, "label": label}))
            .await;
        for page in 1..=count {
            harness
                .call(
                    MAIN,
                    "create_task",
                    json!({"title": format!("{area} part {page}"), "labels": [label]}),
                )
                .await;
        }
    }
    for area in ["web", "api"] {
        harness
            .call(
                MAIN,
                "start_worker",
                json!({"role": "area_lead", "area": area}),
            )
            .await;
    }
    harness.connect(WEB_LEAD).await;
    harness.connect(API_LEAD).await;
}

fn task_worker(task: &str, queue: bool) -> Value {
    json!({"role": "task_worker", "tasks": [task], "queue": queue})
}

async fn start(harness: &Harness, lead: &str, task: &str) -> String {
    let started = harness
        .call(lead, "start_worker", task_worker(task, false))
        .await;
    started["worker"]["name"].as_str().unwrap().to_owned()
}

/// The tasks of each queued `worker.started`, in the order fold ran them, once there are `count`.
async fn until_queued_started(harness: &Harness, count: usize) -> Vec<Value> {
    eventually(WAIT, async || {
        let started: Vec<Value> = harness
            .events()
            .await
            .into_iter()
            .filter(|event| event.kind == "worker.started" && event.data["queued"] == true)
            .map(|event| event.data)
            .collect();
        if started.len() == count {
            Ok(started)
        } else {
            Err(started.len())
        }
    })
    .await
}

/// The stored `worker.queued_start_dropped` of the start named `name`, `null` for one without a name, once there is one.
async fn until_dropped(harness: &Harness, name: &Value) -> crate::common::acceptance::StoredEvent {
    eventually(WAIT, async || {
        harness
            .events()
            .await
            .into_iter()
            .find(|event| {
                event.kind == "worker.queued_start_dropped" && event.data["name"] == *name
            })
            .ok_or(())
    })
    .await
}

/// `web-lead`'s `restart_worker` with `arguments`, called again while fold refuses it with `worker_exists`: a queued restart of the same worker that the queue runs at that time holds its new session's start until its launch ends.
async fn restart_when_free(harness: &Harness, arguments: Value) -> Value {
    eventually(WAIT, async || {
        let result = harness
            .call_raw(WEB_LEAD, "restart_worker", arguments.clone())
            .await;
        let answer = body(&result);
        match result.is_error {
            Some(false) => Ok(answer),
            _ if answer["error"]["code"] == codes::WORKER_EXISTS => Err(answer),
            _ => panic!("{WEB_LEAD} restart_worker failed: {answer}"),
        }
    })
    .await
}

#[tokio::test]
async fn queued_starts_of_two_areas_take_the_free_places_in_turn_and_tell_their_lead() {
    let fake = FakeClaude::new("result");
    let mut harness = Harness::start_with_launcher(fake.launcher.clone()).await;
    two_areas(&mut harness).await;
    let first_web = start(&harness, WEB_LEAD, "T-1").await;
    let first_api = start(&harness, API_LEAD, "T-5").await;

    let full = harness
        .refused(WEB_LEAD, "start_worker", task_worker("T-2", false))
        .await;
    assert_eq!(full["code"], codes::WORKER_LIMIT_REACHED);
    assert!(
        full["hint"]
            .as_str()
            .unwrap()
            .contains("without queue: false"),
        "{full}"
    );

    let queued = harness
        .call(WEB_LEAD, "start_worker", task_worker("T-2", true))
        .await;
    assert_eq!(queued["queued"], true);
    assert_eq!(queued["position"], 1);
    assert_eq!(queued["area"], "web");
    let second = harness
        .call(WEB_LEAD, "start_worker", task_worker("T-3", true))
        .await;
    assert_eq!(second["position"], 2);
    let api = harness
        .call(API_LEAD, "start_worker", task_worker("T-6", true))
        .await;
    assert_eq!(api["position"], 2, "one place for each area in a round");

    let listed = harness.call(MAIN, "list_workers", json!({})).await;
    let queue: Vec<(Value, Value)> = listed["queue"]
        .as_array()
        .unwrap()
        .iter()
        .map(|entry| (entry["area"].clone(), entry["tasks"][0].clone()))
        .collect();
    assert_eq!(
        queue,
        [
            (json!("web"), json!("T-2")),
            (json!("api"), json!("T-6")),
            (json!("web"), json!("T-3")),
        ]
    );

    harness
        .call(MAIN, "stop_worker", json!({"name": first_web}))
        .await;
    let started = until_queued_started(&harness, 1).await;
    assert_eq!(started[0]["tasks"], json!(["T-2"]));
    harness
        .call(MAIN, "stop_worker", json!({"name": first_api}))
        .await;
    let started = until_queued_started(&harness, 2).await;
    assert_eq!(
        started[1]["tasks"],
        json!(["T-6"]),
        "the api area gets the next place"
    );
    let second_web = started[0]["agent"].as_str().unwrap().to_owned();
    harness
        .call(MAIN, "stop_worker", json!({"name": second_web}))
        .await;
    let started = until_queued_started(&harness, 3).await;
    assert_eq!(started[2]["tasks"], json!(["T-3"]));

    let stopped = harness
        .events()
        .await
        .into_iter()
        .find(|event| event.kind == "worker.stopped")
        .unwrap();
    assert_eq!(stopped.data["role"], "task_worker");
    assert_eq!(stopped.data["area"], "web");

    let notices = harness.fold_messages(WEB_LEAD).await;
    for agent in [&second_web, started[2]["agent"].as_str().unwrap()] {
        assert!(
            notices
                .iter()
                .any(|body| body.contains(&format!("fold started @{agent}"))),
            "{notices:?}"
        );
    }
    let listed = harness.call(MAIN, "list_workers", json!({})).await;
    assert_eq!(listed["queue"], json!([]));
}

#[tokio::test]
async fn a_queued_start_whose_task_was_archived_drops_with_a_notice() {
    let fake = FakeClaude::new("result");
    let mut harness = Harness::start_with_launcher(fake.launcher.clone()).await;
    two_areas(&mut harness).await;
    start(&harness, WEB_LEAD, "T-1").await;
    start(&harness, API_LEAD, "T-5").await;
    harness
        .call(WEB_LEAD, "start_worker", task_worker("T-2", true))
        .await;
    harness
        .call(MAIN, "archive_task", json!({"id": "T-2"}))
        .await;
    let dropped = eventually(WAIT, async || {
        harness
            .events()
            .await
            .into_iter()
            .find(|event| event.kind == "worker.queued_start_dropped")
            .ok_or(())
    })
    .await;
    assert_eq!(dropped.data["reason"], "task_archived");
    assert_eq!(dropped.data["tasks"], json!(["T-2"]));
    let notices = harness.fold_messages(WEB_LEAD).await;
    assert!(
        notices
            .iter()
            .any(|body| body.contains("fold dropped the worker start you queued")),
        "{notices:?}"
    );
    let listed = harness.call(MAIN, "list_workers", json!({})).await;
    assert_eq!(listed["queue"], json!([]));
}

#[tokio::test]
async fn a_queue_refuses_scopes_a_taken_name_and_work_that_is_taken() {
    let fake = FakeClaude::new("result");
    let mut harness = Harness::start_with_launcher(fake.launcher.clone()).await;
    two_areas(&mut harness).await;
    start(&harness, WEB_LEAD, "T-1").await;
    start(&harness, API_LEAD, "T-5").await;
    let named = harness
        .refused(
            WEB_LEAD,
            "start_worker",
            json!({"role": "task_worker", "tasks": ["T-2"], "name": API_LEAD, "queue": true}),
        )
        .await;
    assert_eq!(named["code"], codes::WORKER_EXISTS);
    let claimed = harness
        .refused(WEB_LEAD, "start_worker", task_worker("T-1", true))
        .await;
    assert_eq!(claimed["code"], codes::INVALID_REQUEST);
    assert_eq!(claimed["details"]["reason"], "task_claimed");
    let scoped = harness
        .refused(
            WEB_LEAD,
            "start_worker",
            json!({"role": "reviewer", "proposals": ["P-1"], "queue": true, "scopes": [{"proposal": "P-1", "scope": "full", "reason": "new"}]}),
        )
        .await;
    assert_eq!(scoped["code"], codes::INVALID_REQUEST);
    assert!(
        scoped["hint"]
            .as_str()
            .unwrap()
            .contains("set_review_scope")
    );
    let listed = harness.call(MAIN, "list_workers", json!({})).await;
    assert_eq!(listed["queue"], json!([]));
}

#[tokio::test]
async fn a_queued_restart_runs_in_a_new_session_or_drops_once_its_worker_runs_again() {
    let fake = FakeClaude::new("result");
    let mut harness = Harness::start_with_launcher(fake.launcher.clone()).await;
    two_areas(&mut harness).await;
    let web = start(&harness, WEB_LEAD, "T-1").await;
    harness
        .call(MAIN, "stop_worker", json!({"name": web}))
        .await;
    let busy = start(&harness, WEB_LEAD, "T-2").await;
    start(&harness, API_LEAD, "T-5").await;

    let queued = harness
        .call(
            WEB_LEAD,
            "restart_worker",
            json!({"name": web, "queue": true}),
        )
        .await;
    assert_eq!(queued["queued"], true, "{queued}");
    assert_eq!(queued["name"], web.as_str());
    harness
        .call(MAIN, "stop_worker", json!({"name": busy}))
        .await;
    let refreshed = eventually(WAIT, async || {
        harness
            .events()
            .await
            .into_iter()
            .find(|event| event.kind == "worker.refreshed" && event.data["queued"] == true)
            .ok_or(())
    })
    .await;
    assert_eq!(refreshed.data["agent"], web.as_str());
    assert!(
        harness
            .fold_messages(WEB_LEAD)
            .await
            .iter()
            .any(|body| body.contains(&format!("fold started @{web}"))),
    );

    // Once the restarted worker stops again and its queued restart waits, a restart outside the queue runs it unless the queue gets the free place first.
    harness
        .call(MAIN, "stop_worker", json!({"name": web}))
        .await;
    start(&harness, WEB_LEAD, "T-4").await;
    harness
        .call(
            WEB_LEAD,
            "restart_worker",
            json!({"name": web, "queue": true}),
        )
        .await;
    // The follower runs the queue for one event after the other, so once the start queued behind the restart drops, the restart waited in each run before it.
    harness
        .call(WEB_LEAD, "start_worker", task_worker("T-3", true))
        .await;
    harness
        .call(MAIN, "archive_task", json!({"id": "T-3"}))
        .await;
    until_dropped(&harness, &Value::Null).await;
    let config = std::path::Path::new(harness.root()).join(".fold/config.toml");
    std::fs::write(&config, "[workers]\ntask_worker = 3\n").unwrap();
    // A queue pass that an event before the drop started can still run and take the new place, so the queued restart either drops because the worker runs again or runs first.
    restart_when_free(&harness, json!({"name": web})).await;
    let ended = eventually(WAIT, async || {
        let events = harness.events().await;
        let dropped = events.iter().find(|event| {
            event.kind == "worker.queued_start_dropped" && event.data["name"] == web.as_str()
        });
        let ran = events
            .iter()
            .filter(|event| event.kind == "worker.refreshed" && event.data["queued"] == true)
            .count()
            == 2;
        match dropped {
            Some(event) => Ok(Some(event.clone())),
            None if ran => Ok(None),
            None => Err(()),
        }
    })
    .await;
    if let Some(dropped) = ended {
        assert_eq!(dropped.data["reason"], "cancelled");
        assert!(
            harness
                .fold_messages(WEB_LEAD)
                .await
                .iter()
                .any(|body| body.contains("fold dropped the worker start you queued")),
        );
    }
}

/// A pass that finds no place for a queued restart refuses it before fold marks the worker as starting in a new session, so a restart outside the queue at that time is not refused with `worker_exists`.
#[cfg(feature = "failpoints")]
#[tokio::test]
async fn a_queued_restart_without_a_place_is_never_marked_as_starting() {
    use std::sync::Arc;
    use std::sync::atomic::{AtomicUsize, Ordering};

    let fake = FakeClaude::new("result");
    let mut harness = Harness::start_with_launcher(fake.launcher.clone()).await;
    two_areas(&mut harness).await;
    let web = start(&harness, WEB_LEAD, "T-1").await;
    harness
        .call(MAIN, "stop_worker", json!({"name": web}))
        .await;
    start(&harness, WEB_LEAD, "T-2").await;
    start(&harness, API_LEAD, "T-5").await;
    let queued = harness
        .call(
            WEB_LEAD,
            "restart_worker",
            json!({"name": web, "queue": true}),
        )
        .await;
    assert_eq!(queued["queued"], true, "{queued}");
    let marked = Arc::new(AtomicUsize::new(0));
    let count = Arc::clone(&marked);
    fail::cfg_callback("worker_restart_marked", move || {
        count.fetch_add(1, Ordering::SeqCst);
    })
    .unwrap();
    // Each pass reads the restart before the start queued behind it, so the drop of that start comes after the restart waited in each pass.
    harness
        .call(WEB_LEAD, "start_worker", task_worker("T-3", true))
        .await;
    harness
        .call(MAIN, "archive_task", json!({"id": "T-3"}))
        .await;
    until_dropped(&harness, &Value::Null).await;
    fail::remove("worker_restart_marked");
    assert_eq!(marked.load(Ordering::SeqCst), 0);
}

#[tokio::test]
async fn a_queued_start_takes_over_an_ended_workers_task_and_the_main_agent_queues_a_restart() {
    let fake = FakeClaude::new("result");
    let mut harness = Harness::start_with_launcher(fake.launcher.clone()).await;
    two_areas(&mut harness).await;
    let ended = start(&harness, WEB_LEAD, "T-1").await;
    harness
        .call(MAIN, "stop_worker", json!({"name": ended}))
        .await;
    let api_ended = start(&harness, API_LEAD, "T-5").await;
    harness
        .call(MAIN, "stop_worker", json!({"name": api_ended}))
        .await;
    let web = start(&harness, WEB_LEAD, "T-2").await;
    let api = start(&harness, API_LEAD, "T-6").await;

    let queued = harness
        .call(WEB_LEAD, "start_worker", task_worker("T-1", true))
        .await;
    assert_eq!(queued["queued"], true, "{queued}");
    let restart = harness
        .call(
            MAIN,
            "restart_worker",
            json!({"name": api_ended, "queue": true}),
        )
        .await;
    assert_eq!(restart["queued"], true, "{restart}");

    harness
        .call(MAIN, "stop_worker", json!({"name": web}))
        .await;
    let started = until_queued_started(&harness, 1).await;
    assert_eq!(started[0]["tasks"], json!(["T-1"]));
    harness
        .call(MAIN, "stop_worker", json!({"name": api}))
        .await;
    let refreshed = eventually(WAIT, async || {
        harness
            .events()
            .await
            .into_iter()
            .find(|event| event.kind == "worker.refreshed" && event.data["queued"] == true)
            .ok_or(())
    })
    .await;
    assert_eq!(refreshed.data["agent"], api_ended.as_str());
    assert!(
        !harness
            .events()
            .await
            .iter()
            .any(|event| event.kind == "worker.queued_start_dropped")
    );
}

#[tokio::test]
async fn a_start_over_the_limit_queues_without_the_flag_and_priority_starts_run_first() {
    let fake = FakeClaude::new("result");
    let mut harness = Harness::start_with_launcher(fake.launcher.clone()).await;
    two_areas(&mut harness).await;
    let ended = start(&harness, WEB_LEAD, "T-4").await;
    harness
        .call(MAIN, "stop_worker", json!({"name": ended}))
        .await;
    let first_web = start(&harness, WEB_LEAD, "T-1").await;
    start(&harness, API_LEAD, "T-5").await;

    let plain = harness
        .call(
            WEB_LEAD,
            "start_worker",
            json!({"role": "task_worker", "tasks": ["T-2"]}),
        )
        .await;
    assert_eq!(plain["queued"], true, "{plain}");
    assert_eq!(plain["position"], 1);
    assert_eq!(plain["priority"], false);
    let urgent = harness
        .call(
            WEB_LEAD,
            "start_worker",
            json!({"role": "task_worker", "tasks": ["T-3"], "priority": true}),
        )
        .await;
    assert_eq!(urgent["queued"], true, "{urgent}");
    assert_eq!(urgent["position"], 1, "a priority start goes first");
    assert_eq!(urgent["priority"], true);
    let restart = harness
        .call(
            MAIN,
            "restart_worker",
            json!({"name": ended, "queue": true, "priority": true}),
        )
        .await;
    assert_eq!(
        restart["position"], 2,
        "an older priority start goes first: {restart}"
    );

    let listed = harness.call(MAIN, "list_workers", json!({})).await;
    let queue: Vec<(Value, Value)> = listed["queue"]
        .as_array()
        .unwrap()
        .iter()
        .map(|entry| (entry["tasks"][0].clone(), entry["priority"].clone()))
        .collect();
    assert_eq!(
        queue,
        [
            (json!("T-3"), json!(true)),
            (json!("T-4"), json!(true)),
            (json!("T-2"), json!(false)),
        ]
    );
    let queued: Vec<(Value, Value)> = harness
        .events()
        .await
        .into_iter()
        .filter(|event| event.kind == "worker.start_queued")
        .map(|event| {
            (
                event.data["tasks"][0].clone(),
                event.data["priority"].clone(),
            )
        })
        .collect();
    assert_eq!(
        queued,
        [
            (json!("T-2"), json!(false)),
            (json!("T-3"), json!(true)),
            (json!("T-4"), json!(true)),
        ]
    );

    harness
        .call(MAIN, "stop_worker", json!({"name": first_web}))
        .await;
    let started = until_queued_started(&harness, 1).await;
    assert_eq!(started[0]["tasks"], json!(["T-3"]));
}

#[tokio::test]
async fn priority_needs_a_start_that_queues_and_a_task_worker_cannot_set_it() {
    let fake = FakeClaude::new("result");
    let mut harness = Harness::start_with_launcher(fake.launcher.clone()).await;
    two_areas(&mut harness).await;
    let worker = start(&harness, WEB_LEAD, "T-1").await;
    start(&harness, API_LEAD, "T-5").await;

    for (agent, tool, arguments) in [
        (
            WEB_LEAD,
            "start_worker",
            json!({"role": "task_worker", "tasks": ["T-2"], "queue": false, "priority": true}),
        ),
        (
            MAIN,
            "start_worker",
            json!({"role": "review_lead", "priority": true}),
        ),
        (
            MAIN,
            "restart_worker",
            json!({"name": worker, "priority": true}),
        ),
    ] {
        let refused = harness.refused(agent, tool, arguments).await;
        assert_eq!(refused["code"], codes::INVALID_REQUEST, "{refused}");
        assert_eq!(refused["details"]["field"], "priority", "{refused}");
    }

    harness.connect(&worker).await;
    let denied = harness
        .refused(
            &worker,
            "start_worker",
            json!({"role": "task_worker", "tasks": ["T-2"], "priority": true}),
        )
        .await;
    assert_eq!(denied["code"], codes::WORKER_START_DENIED, "{denied}");

    harness
        .call(MAIN, "set_worker_limits", json!({"task_worker": 0}))
        .await;
    let zero = harness
        .refused(
            WEB_LEAD,
            "start_worker",
            json!({"role": "task_worker", "tasks": ["T-2"]}),
        )
        .await;
    assert_eq!(
        zero["code"],
        codes::WORKER_LIMIT_REACHED,
        "a limit of 0 refuses a start that leaves queue out: {zero}"
    );
    let listed = harness.call(MAIN, "list_workers", json!({})).await;
    assert_eq!(listed["queue"], json!([]));
}

/// Each refusal of `priority` or `scopes` names a start that is not refused: it queues while the limit is full, and a lead starts.
#[tokio::test]
async fn a_refused_priority_or_scope_names_a_start_that_is_not_refused() {
    let fake = FakeClaude::new("result");
    let mut harness = Harness::start_with_launcher(fake.launcher.clone()).await;
    two_areas(&mut harness).await;
    start(&harness, WEB_LEAD, "T-1").await;
    start(&harness, API_LEAD, "T-5").await;
    let scopes = json!([{"proposal": "P-1", "scope": "full", "reason": "new"}]);

    for (task, queue, scoped, field, hint) in [
        (
            "T-2",
            Some(false),
            false,
            "priority",
            "call start_worker again without queue: false, and fold starts it, or queues it with priority when it cannot start yet",
        ),
        (
            "T-3",
            None,
            true,
            "priority",
            "call start_worker again without scopes, and fold starts it, or queues it with priority when it cannot start yet",
        ),
        ("T-4", Some(true), true, "scopes", "leave scopes out"),
    ] {
        let mut plain = json!({"role": "task_worker", "tasks": [task], "priority": true});
        let mut arguments = plain.clone();
        if let Some(queue) = queue {
            arguments["queue"] = json!(queue);
        }
        if scoped {
            arguments["scopes"] = scopes.clone();
        }
        if queue == Some(true) {
            plain["queue"] = json!(true);
        }
        let refused = harness.refused(WEB_LEAD, "start_worker", arguments).await;
        assert_eq!(refused["code"], codes::INVALID_REQUEST, "{refused}");
        assert_eq!(refused["details"]["field"], field, "{refused}");
        assert_eq!(refused["hint"], hint);
        let queued = harness.call(WEB_LEAD, "start_worker", plain).await;
        assert_eq!(queued["queued"], true, "{queued}");
        assert_eq!(queued["priority"], true, "{queued}");
    }

    let lead = harness
        .refused(
            MAIN,
            "start_worker",
            json!({"role": "review_lead", "priority": true, "scopes": scopes}),
        )
        .await;
    assert_eq!(lead["details"]["field"], "priority", "{lead}");
    assert_eq!(lead["hint"], "leave priority and scopes out for this role");
    let started = harness
        .call(MAIN, "start_worker", json!({"role": "review_lead"}))
        .await;
    assert!(started["worker"]["name"].is_string(), "{started}");
}

#[tokio::test]
async fn a_refused_start_or_restart_names_the_call_that_queues() {
    let fake = FakeClaude::new("result");
    let mut harness = Harness::start_with_launcher(fake.launcher.clone()).await;
    two_areas(&mut harness).await;
    let ended = start(&harness, WEB_LEAD, "T-1").await;
    harness
        .call(MAIN, "stop_worker", json!({"name": ended}))
        .await;
    start(&harness, WEB_LEAD, "T-3").await;
    start(&harness, API_LEAD, "T-5").await;

    let refused = harness
        .refused(WEB_LEAD, "start_worker", task_worker("T-2", false))
        .await;
    assert_eq!(refused["code"], codes::WORKER_LIMIT_REACHED, "{refused}");
    assert_eq!(
        refused["hint"],
        "the task_worker limit is 2: wait until a task_worker stops, stop one with stop_worker, or ask the main agent or a human to raise it with set_worker_limits; or call start_worker again without queue: false, and fold runs it when a place frees"
    );
    let queued = harness
        .call(
            WEB_LEAD,
            "start_worker",
            json!({"role": "task_worker", "tasks": ["T-2"]}),
        )
        .await;
    assert_eq!(queued["queued"], true, "{queued}");

    let restart = harness
        .refused(WEB_LEAD, "restart_worker", json!({"name": ended}))
        .await;
    assert_eq!(restart["code"], codes::WORKER_LIMIT_REACHED, "{restart}");
    assert!(
        restart["hint"].as_str().unwrap().ends_with(
            "; or call restart_worker again with queue: true, and fold runs it when a place frees"
        ),
        "{restart}"
    );
    let queued = restart_when_free(&harness, json!({"name": ended, "queue": true})).await;
    assert_eq!(queued["queued"], true, "{queued}");
}

#[tokio::test]
async fn a_lead_starts_under_limits_of_0() {
    let fake = FakeClaude::new("result");
    let mut harness = Harness::start_with_launcher(fake.launcher.clone()).await;
    two_areas(&mut harness).await;
    harness
        .call(
            MAIN,
            "set_worker_limits",
            json!({"task_worker": 0, "reviewer": 0, "max_per_area": 0}),
        )
        .await;
    harness
        .call(
            MAIN,
            "create_label",
            json!({"name": "ops", "color": "sage"}),
        )
        .await;
    harness
        .call(MAIN, "define_area", json!({"name": "ops", "label": "ops"}))
        .await;
    for request in [
        json!({"role": "area_lead", "area": "ops"}),
        json!({"role": "review_lead"}),
    ] {
        let started = harness.call(MAIN, "start_worker", request).await;
        assert!(started["worker"]["name"].is_string(), "{started}");
    }
}

#[tokio::test]
async fn an_area_limit_of_0_with_a_full_role_limit_refuses_and_queues_nothing() {
    let fake = FakeClaude::new("result");
    let mut harness = Harness::start_with_launcher(fake.launcher.clone()).await;
    two_areas(&mut harness).await;
    start(&harness, WEB_LEAD, "T-1").await;
    start(&harness, API_LEAD, "T-5").await;
    harness
        .call(MAIN, "set_worker_limits", json!({"max_per_area": 0}))
        .await;
    let plain = json!({"role": "task_worker", "tasks": ["T-2"]});

    let refused = harness
        .refused(WEB_LEAD, "start_worker", plain.clone())
        .await;
    assert_eq!(refused["code"], codes::WORKER_LIMIT_REACHED, "{refused}");
    assert_eq!(
        refused["details"],
        json!({"role": "task_worker", "area": "web", "max_per_area": 0})
    );
    assert_eq!(
        refused["hint"],
        "ask the main agent or a human to raise max_per_area with set_worker_limits"
    );
    let listed = harness.call(MAIN, "list_workers", json!({})).await;
    assert_eq!(listed["queue"], json!([]));

    harness
        .call(
            MAIN,
            "set_worker_limits",
            json!({"clear_max_per_area": true}),
        )
        .await;
    let queued = harness.call(WEB_LEAD, "start_worker", plain).await;
    assert_eq!(queued["queued"], true, "{queued}");
}

/// The `waiting_for` of each queued start in `list_workers`, in queue order.
async fn waiting_for(harness: &Harness) -> Vec<Value> {
    let listed = harness.call(MAIN, "list_workers", json!({})).await;
    listed["queue"]
        .as_array()
        .unwrap()
        .iter()
        .map(|entry| entry["waiting_for"].clone())
        .collect()
}

/// Writes `.fold/config.toml` without `set_worker_limits`, so no event wakes the queue. The harness clock moves only when a test moves it, so no timer pass runs either until [`next_timer_pass`], and the queue shows what a pass would find.
fn write_config(harness: &Harness, text: &str) {
    std::fs::write(
        std::path::Path::new(harness.root()).join(".fold/config.toml"),
        text,
    )
    .unwrap();
}

#[tokio::test]
async fn each_queued_start_shows_why_it_waits_as_a_pass_finds_it() {
    let fake = FakeClaude::new("result");
    let mut harness = Harness::start_with_launcher(fake.launcher.clone()).await;
    two_areas(&mut harness).await;
    start(&harness, WEB_LEAD, "T-1").await;
    start(&harness, API_LEAD, "T-5").await;
    for task in ["T-2", "T-3"] {
        let queued = harness
            .call(WEB_LEAD, "start_worker", task_worker(task, true))
            .await;
        assert_eq!(queued["queued"], true, "{queued}");
    }
    quiet_pump(&harness, 2).await;
    assert_eq!(
        waiting_for(&harness).await,
        [json!("role_limit"), json!("role_limit")],
        "the second start waits for the role the first one waits for"
    );
    let (status, listed) = harness
        .http(
            Method::GET,
            "/api/v1/projects/demo/workers",
            None,
            crate::common::acceptance::HUMAN,
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{listed}");
    let entry = &listed["queue"][0];
    assert_eq!(entry["waiting_for"], "role_limit", "{listed}");
    assert_eq!(entry["owed_agent"], Value::Null);
    assert_eq!(entry["position"], 1);
    assert_eq!(entry["role"], "task_worker");
    assert_eq!(entry["area"], "web");
    assert_eq!(entry["tasks"], json!(["T-2"]));
    assert_eq!(entry["queued_by"], WEB_LEAD);

    write_config(&harness, "[workers]\ntask_worker = 4\nmax_per_area = 1\n");
    assert_eq!(
        waiting_for(&harness).await,
        [json!("area_limit"), json!("area_limit")],
        "a full area holds no other start of the role"
    );

    write_config(&harness, "[workers]\ntask_worker = 3\n");
    assert_eq!(
        waiting_for(&harness).await,
        [json!("next"), json!("next")],
        "a free place and no pass yet"
    );

    harness
        .handle
        .store
        .write(async |tx| {
            sqlx::query("UPDATE tasks SET archived_at = 1 WHERE number = 3")
                .execute(tx.conn())
                .await?;
            Ok::<_, fold_store::StoreError>(())
        })
        .await
        .unwrap();
    assert_eq!(
        waiting_for(&harness).await,
        [json!("next"), json!("drops")],
        "the next pass drops the start of an archived task"
    );

    write_config(&harness, "[workers]\ntask_worker = -1\n");
    assert_eq!(
        waiting_for(&harness).await,
        [json!("retry"), json!("drops")],
        "fold cannot read the limits"
    );

    write_config(&harness, "[workers]\ntask_worker = 2\n");
    harness.call(MAIN, "pause_project", json!({})).await;
    harness
        .call(MAIN, "set_worker_limits", json!({"task_worker": 3}))
        .await;
    until_dropped(&harness, &Value::Null).await;
    assert_eq!(waiting_for(&harness).await, [json!("project_paused")]);

    harness.call(MAIN, "resume_project", json!({})).await;
    let started = until_queued_started(&harness, 1).await;
    assert_eq!(started[0]["tasks"], json!(["T-2"]));
    assert_eq!(waiting_for(&harness).await, Vec::<Value>::new());
}

/// The waiting starts as `list_workers` shows them: each entry's proposals, tasks, name and priority.
async fn queue_of(harness: &Harness) -> Vec<Value> {
    let listed = harness.call(MAIN, "list_workers", json!({})).await;
    listed["queue"]
        .as_array()
        .unwrap()
        .iter()
        .map(|entry| {
            json!({
                "proposals": entry["proposals"],
                "tasks": entry["tasks"],
                "name": entry["name"],
                "priority": entry["priority"],
            })
        })
        .collect()
}

#[tokio::test]
async fn a_second_queued_start_for_the_same_proposal_merges_and_one_for_part_of_it_is_refused() {
    let fake = FakeClaude::new("result");
    let mut harness = Harness::start_with_launcher(fake.launcher.clone()).await;
    harness.make_main(MAIN).await;
    write_config(&harness, "[workers]\nreviewer = 1\n");
    harness
        .call(MAIN, "start_worker", json!({"role": "review_lead"}))
        .await;
    harness.connect("review-lead").await;
    let mut proposals = Vec::new();
    for title in ["Add the form", "Add the route", "Add the page"] {
        let task = harness.create_task(MAIN, title).await;
        let work = harness.start_work(MAIN, &task).await;
        work.write(&[(&format!("src/{}.txt", proposals.len()), "text\n")]);
        proposals.push(harness.propose(MAIN, &work, title).await);
    }
    let reviewer = |proposals: Value| json!({"role": "reviewer", "proposals": proposals});
    harness
        .call("review-lead", "start_worker", reviewer(json!(["P-1"])))
        .await;

    let page = harness
        .call("review-lead", "start_worker", reviewer(json!(["P-3"])))
        .await;
    assert_eq!(page["position"], 1, "{page}");
    let route = harness
        .call("review-lead", "start_worker", reviewer(json!(["P-2"])))
        .await;
    assert_eq!(route["position"], 2, "{route}");
    assert_eq!(route.get("merged"), None);
    let again = harness
        .call(
            "review-lead",
            "start_worker",
            json!({"role": "reviewer", "proposals": ["P-2"], "priority": true}),
        )
        .await;
    assert_eq!(again["queued"], true, "{again}");
    assert_eq!(again["merged"], true, "{again}");
    assert_eq!(again["priority"], true);
    assert_eq!(
        again["position"], 1,
        "the merged entry goes first with priority"
    );
    let plain = harness
        .call("review-lead", "start_worker", reviewer(json!(["P-2"])))
        .await;
    assert_eq!(plain["merged"], true, "{plain}");
    assert_eq!(plain["priority"], true, "a merge keeps the higher priority");
    assert_eq!(
        queue_of(&harness).await,
        [
            json!({"proposals": ["P-2"], "tasks": [], "name": null, "priority": true}),
            json!({"proposals": ["P-3"], "tasks": [], "name": null, "priority": false}),
        ]
    );

    let partial = harness
        .refused(
            "review-lead",
            "start_worker",
            reviewer(json!(["P-1", "P-2"])),
        )
        .await;
    assert_eq!(partial["code"], codes::INVALID_REQUEST, "{partial}");
    assert_eq!(partial["details"]["reason"], "queued_start_overlaps");
    assert_eq!(partial["details"]["proposals"], json!(["P-2"]));
    assert!(
        partial["hint"]
            .as_str()
            .unwrap()
            .contains("exactly its tasks, proposals and name"),
        "{partial}"
    );
    let both = harness
        .refused(
            "review-lead",
            "start_worker",
            reviewer(json!(["P-3", "P-2"])),
        )
        .await;
    assert_eq!(both["details"]["reason"], "queued_start_overlaps", "{both}");
    assert_eq!(queue_of(&harness).await.len(), 2);

    let queued: Vec<(Value, Value, Value)> = harness
        .events()
        .await
        .into_iter()
        .filter(|event| event.kind == "worker.start_queued")
        .map(|event| {
            (
                event.data["proposals"].clone(),
                event.data["priority"].clone(),
                event.data["merged"].clone(),
            )
        })
        .collect();
    assert_eq!(
        queued,
        [
            (json!(["P-3"]), json!(false), Value::Null),
            (json!(["P-2"]), json!(false), Value::Null),
            (json!(["P-2"]), json!(true), json!(true)),
            (json!(["P-2"]), json!(true), json!(true)),
        ]
    );
}

#[tokio::test]
async fn a_second_queued_restart_merges_and_a_restart_of_work_another_start_waits_for_is_refused() {
    let fake = FakeClaude::new("result");
    let mut harness = Harness::start_with_launcher(fake.launcher.clone()).await;
    two_areas(&mut harness).await;
    let web = start(&harness, WEB_LEAD, "T-1").await;
    harness
        .call(MAIN, "stop_worker", json!({"name": web}))
        .await;
    let other = start(&harness, WEB_LEAD, "T-4").await;
    harness
        .call(MAIN, "stop_worker", json!({"name": other}))
        .await;
    start(&harness, WEB_LEAD, "T-2").await;
    start(&harness, API_LEAD, "T-5").await;

    let first = harness
        .call(
            WEB_LEAD,
            "restart_worker",
            json!({"name": web, "queue": true, "instructions": "read the notes"}),
        )
        .await;
    assert_eq!(first["queued"], true, "{first}");
    assert_eq!(first.get("merged"), None);
    let second = harness
        .call(
            WEB_LEAD,
            "restart_worker",
            json!({"name": web, "queue": true, "priority": true}),
        )
        .await;
    assert_eq!(second["merged"], true, "{second}");
    assert_eq!(second["priority"], true);
    assert_eq!(second["position"], 1);
    assert_eq!(second["name"], web.as_str());
    assert_eq!(
        queue_of(&harness).await,
        [json!({"proposals": [], "tasks": ["T-1"], "name": web, "priority": true})]
    );

    // A plain start for the same task is another start: the restart names its worker.
    let unnamed = harness
        .refused(WEB_LEAD, "start_worker", task_worker("T-1", true))
        .await;
    assert_eq!(
        unnamed["details"]["reason"], "queued_start_overlaps",
        "{unnamed}"
    );
    assert_eq!(unnamed["details"]["name"], web.as_str());

    // A plain start waits for T-4; the restart of the worker that held it is refused.
    harness
        .call(WEB_LEAD, "start_worker", task_worker("T-4", true))
        .await;
    let restart = harness
        .refused(
            WEB_LEAD,
            "restart_worker",
            json!({"name": other, "queue": true}),
        )
        .await;
    assert_eq!(restart["code"], codes::INVALID_REQUEST, "{restart}");
    assert_eq!(restart["details"]["reason"], "queued_start_overlaps");
    assert_eq!(restart["details"]["tasks"], json!(["T-4"]));
    assert!(
        restart["hint"]
            .as_str()
            .unwrap()
            .contains("wait until it runs or drops, then restart the worker"),
        "{restart}"
    );
    let main_restart = harness
        .refused(
            MAIN,
            "restart_worker",
            json!({"name": other, "queue": true}),
        )
        .await;
    assert_eq!(main_restart["details"]["reason"], "queued_start_overlaps");
    assert_eq!(queue_of(&harness).await.len(), 2);

    // The merged restart goes first and runs once.
    harness
        .call(MAIN, "set_worker_limits", json!({"task_worker": 3}))
        .await;
    let refreshed = eventually(WAIT, async || {
        harness
            .events()
            .await
            .into_iter()
            .find(|event| event.kind == "worker.refreshed" && event.data["queued"] == true)
            .ok_or(())
    })
    .await;
    assert_eq!(refreshed.data["agent"], web.as_str());
    assert_eq!(
        queue_of(&harness).await,
        [json!({"proposals": [], "tasks": ["T-4"], "name": null, "priority": false})]
    );
}

/// Moves the project clock past [`QUEUE_PASS_EVERY`], so the queue pump runs its next timer pass while a start waits.
fn next_timer_pass(harness: &Harness) {
    harness.project.clock().advance(QUEUE_PASS_EVERY).unwrap();
}

/// The data of the next live `worker.queue_changed` on `live`.
async fn next_queue_changed(live: &mut Receiver<BusMessage>) -> Value {
    tokio::time::timeout(WAIT, async {
        loop {
            if let Ok(BusMessage::Live(event)) = live.recv().await
                && event.event_type == types::WORKER_QUEUE_CHANGED
            {
                return event.data.clone();
            }
        }
    })
    .await
    .expect("a worker.queue_changed")
}

/// Replaces the project's queue pump with a new one and returns, with the live events after its pass at the open, once that pass has told of `count` waiting starts. The old pump can owe a pass for an event it has not read yet, and that pass would run behind a state change of the test. The new pump subscribed after every event so far, so it owes none: no pass runs until the test moves the clock, runs a pass itself or commits an event that moves the queue.
async fn quiet_pump(harness: &Harness, count: usize) -> Receiver<BusMessage> {
    harness.handle.stop_queued_starts().await;
    let mut live = harness.handle.bus.subscribe();
    tokio::spawn(follow_queued_starts(
        harness.handle.agents(),
        harness.handle.bus.clone(),
        harness.handle.bus.subscribe(),
    ));
    while next_queue_changed(&mut live).await != json!({"count": count}) {}
    live
}

/// Every live `worker.queue_changed` that `live` holds now.
fn queue_changes_sent(live: &mut Receiver<BusMessage>) -> Vec<Value> {
    let mut sent = Vec::new();
    loop {
        match live.try_recv() {
            Ok(BusMessage::Live(event)) if event.event_type == types::WORKER_QUEUE_CHANGED => {
                sent.push(event.data.clone());
            }
            Ok(_) => {}
            Err(TryRecvError::Empty | TryRecvError::Closed) => return sent,
            Err(TryRecvError::Lagged(_)) => panic!("the test lagged behind the bus"),
        }
    }
}

async fn never_stored(harness: &Harness) {
    assert!(
        harness
            .events()
            .await
            .iter()
            .all(|event| event.kind != "worker.queue_changed"),
        "worker.queue_changed is live only"
    );
}

#[tokio::test]
async fn a_hand_raised_limit_starts_the_waiting_start_at_the_next_timer_pass() {
    let fake = FakeClaude::new("result");
    let mut harness = Harness::start_with_launcher(fake.launcher.clone()).await;
    two_areas(&mut harness).await;
    start(&harness, WEB_LEAD, "T-1").await;
    start(&harness, API_LEAD, "T-5").await;
    let queued = harness
        .call(WEB_LEAD, "start_worker", task_worker("T-2", true))
        .await;
    assert_eq!(queued["queued"], true, "{queued}");
    let mut live = quiet_pump(&harness, 1).await;
    assert_eq!(waiting_for(&harness).await, [json!("role_limit")]);

    write_config(&harness, "[workers]\ntask_worker = 3\n");
    assert_eq!(
        waiting_for(&harness).await,
        [json!("next")],
        "a free place, and no pass has run since the edit"
    );
    next_timer_pass(&harness);
    let started = until_queued_started(&harness, 1).await;
    assert_eq!(started[0]["tasks"], json!(["T-2"]));
    assert_eq!(
        next_queue_changed(&mut live).await,
        json!({"count": 0}),
        "the timer pass tells of the queue it emptied, with a count and no content"
    );
    assert_eq!(waiting_for(&harness).await, Vec::<Value>::new());
    never_stored(&harness).await;
}

#[tokio::test]
async fn a_start_whose_try_failed_for_a_passing_cause_shows_retry_and_starts_once_the_cause_ends() {
    let fake = FakeClaude::new("result");
    let mut harness = Harness::start_with_launcher(fake.launcher.clone()).await;
    two_areas(&mut harness).await;
    start(&harness, WEB_LEAD, "T-1").await;
    start(&harness, API_LEAD, "T-5").await;
    harness
        .call(WEB_LEAD, "start_worker", task_worker("T-2", true))
        .await;
    let mut live = quiet_pump(&harness, 1).await;

    write_config(&harness, "[workers]\ntask_worker = -1\n");
    next_timer_pass(&harness);
    assert_eq!(
        next_queue_changed(&mut live).await,
        json!({"count": 1}),
        "the timer pass found the start's reason changed"
    );
    assert_eq!(waiting_for(&harness).await, [json!("retry")]);

    write_config(&harness, "[workers]\ntask_worker = 3\n");
    assert_eq!(
        waiting_for(&harness).await,
        [json!("retry")],
        "a place is free, but the last try of the start failed"
    );
    next_timer_pass(&harness);
    let started = until_queued_started(&harness, 1).await;
    assert_eq!(started[0]["tasks"], json!(["T-2"]));
    assert!(
        harness
            .events()
            .await
            .iter()
            .all(|event| event.kind != "worker.queued_start_dropped"),
        "a passing failure never drops the start"
    );
}

#[tokio::test]
async fn a_queued_start_for_a_task_on_hold_shows_drops_and_drops_at_the_next_pass_while_the_role_is_full()
 {
    let fake = FakeClaude::new("result");
    let mut harness = Harness::start_with_launcher(fake.launcher.clone()).await;
    two_areas(&mut harness).await;
    start(&harness, WEB_LEAD, "T-1").await;
    start(&harness, API_LEAD, "T-5").await;
    for task in ["T-2", "T-3"] {
        harness
            .call(WEB_LEAD, "start_worker", task_worker(task, true))
            .await;
    }
    quiet_pump(&harness, 2).await;
    harness
        .call(
            MAIN,
            "set_hold",
            json!({"id": "T-2", "reason": "Wait for the data owner"}),
        )
        .await;
    assert_eq!(
        waiting_for(&harness).await,
        [json!("drops"), json!("role_limit")],
        "the start's own refusal comes before its place, and holds no role"
    );

    next_timer_pass(&harness);
    let dropped = until_dropped(&harness, &Value::Null).await;
    assert_eq!(dropped.data["tasks"], json!(["T-2"]));
    assert_eq!(dropped.data["refusal"], codes::TASK_ON_HOLD);
    assert_eq!(waiting_for(&harness).await, [json!("role_limit")]);
    assert!(
        harness
            .fold_messages(WEB_LEAD)
            .await
            .iter()
            .any(
                |notice| notice.contains("fold dropped the worker start you queued")
                    && notice.contains("T-2")
                    && notice.contains(codes::TASK_ON_HOLD)
            ),
        "the starter hears of the drop"
    );
}

#[tokio::test]
async fn a_pass_tells_of_a_changed_queue_view_only_and_never_stores_it() {
    let fake = FakeClaude::new("result");
    let mut harness = Harness::start_with_launcher(fake.launcher.clone()).await;
    two_areas(&mut harness).await;
    start(&harness, WEB_LEAD, "T-1").await;
    start(&harness, API_LEAD, "T-5").await;
    let mut live = harness.handle.bus.subscribe();
    harness
        .call(WEB_LEAD, "start_worker", task_worker("T-2", true))
        .await;
    assert_eq!(
        next_queue_changed(&mut live).await,
        json!({"count": 1}),
        "the pump's pass after the queued start"
    );
    queue_changes_sent(&mut live);

    let service = harness.handle.agents();
    let mut published = Vec::new();
    let pass = service.pass_queue(&mut published).await;
    assert!(pass.waiting);
    assert!(!pass.met_preflight);
    assert_eq!(published.len(), 1);
    assert_eq!(queue_changes_sent(&mut live), [json!({"count": 1})]);

    let again = service.pass_queue(&mut published).await;
    assert!(again.waiting);
    assert_eq!(
        queue_changes_sent(&mut live),
        Vec::<Value>::new(),
        "the same view tells nothing"
    );
    never_stored(&harness).await;
}

/// The `waiting_for` and `owed_agent` of each queued start in `list_workers`, with its tasks, in queue order.
async fn waits_of(harness: &Harness) -> Vec<Value> {
    let listed = harness.call(MAIN, "list_workers", json!({})).await;
    listed["queue"]
        .as_array()
        .unwrap()
        .iter()
        .map(|entry| {
            json!({
                "tasks": entry["tasks"],
                "waiting_for": entry["waiting_for"],
                "owed_agent": entry["owed_agent"],
            })
        })
        .collect()
}

/// `web-worker` of area `web` is owed a resume for `P-1` of `T-1` while a second web task worker holds the only task worker place. Area `api` has its lead, and `web-lead` and `api-lead` each queued a start, `T-3` of `web` before `T-4` of `api`.
async fn an_owed_resume_and_a_queued_start_of_each_area(fake: &FakeClaude) -> Harness {
    let (mut harness, _work) =
        proposed_by_a_task_worker(fake, &[("page.html", "<p>page</p>\n")]).await;
    write_config(&harness, "[workers]\ntask_worker = 1\n");
    for title in ["Draw the menu", "Draw the footer"] {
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
            "create_label",
            json!({"name": "srv", "color": "sage"}),
        )
        .await;
    harness
        .call(MAIN, "define_area", json!({"name": "api", "label": "srv"}))
        .await;
    harness
        .call(
            MAIN,
            "create_task",
            json!({"title": "Serve the page", "labels": ["srv"]}),
        )
        .await;
    harness
        .call(
            MAIN,
            "start_worker",
            json!({"role": "area_lead", "area": "api"}),
        )
        .await;
    harness.connect(API_LEAD).await;
    let other = start(&harness, WEB_LEAD, "T-2").await;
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
        "the other web task worker holds the only place"
    );
    for (lead, task) in [(WEB_LEAD, "T-3"), (API_LEAD, "T-4")] {
        let queued = harness
            .call(lead, "start_worker", task_worker(task, true))
            .await;
        assert_eq!(queued["queued"], true, "{queued}");
        harness
            .project
            .clock()
            .advance(Duration::from_millis(1))
            .unwrap();
    }
    quiet_pump(&harness, 2).await;
    harness
}

#[tokio::test]
async fn an_owed_resume_of_one_area_holds_only_that_area_and_one_of_the_role_holds_both() {
    let fake = FakeClaude::new("result");
    let harness = an_owed_resume_and_a_queued_start_of_each_area(&fake).await;
    assert_eq!(
        waits_of(&harness).await,
        [
            json!({"tasks": ["T-3"], "waiting_for": "owed_resume", "owed_agent": TASK_WORKER}),
            json!({"tasks": ["T-4"], "waiting_for": "owed_resume", "owed_agent": TASK_WORKER}),
        ],
        "the owed resume takes the only place of the role, so it holds both areas"
    );
    let met_preflight = harness.handle.agents().run_queued_starts().await.unwrap();
    assert!(!met_preflight);
    assert!(
        harness
            .events()
            .await
            .iter()
            .all(|event| !(event.kind == "worker.started" && event.data["queued"] == true)),
        "a hold of the role starts neither area's start"
    );

    write_config(&harness, "[workers]\ntask_worker = 3\nmax_per_area = 2\n");
    assert_eq!(
        waits_of(&harness).await,
        [
            json!({"tasks": ["T-3"], "waiting_for": "owed_resume", "owed_agent": TASK_WORKER}),
            json!({"tasks": ["T-4"], "waiting_for": "next", "owed_agent": null}),
        ],
        "the owed resume takes the last free place of web only, and api has a place of its own"
    );
    harness.handle.agents().run_queued_starts().await.unwrap();
    let started = until_queued_started(&harness, 1).await;
    assert_eq!(
        started[0]["tasks"],
        json!(["T-4"]),
        "the api start starts in the pass that holds the web start"
    );
    assert_eq!(started[0]["area"], "api");
}

#[tokio::test]
async fn a_queued_restart_of_the_owed_worker_starts_behind_a_start_that_its_owed_resume_holds() {
    let fake = FakeClaude::new("result");
    let harness = an_owed_resume_and_a_queued_start_of_each_area(&fake).await;
    let queued = harness
        .call(
            WEB_LEAD,
            "restart_worker",
            json!({"name": TASK_WORKER, "queue": true}),
        )
        .await;
    assert_eq!(queued["queued"], true, "{queued}");
    let mut live = quiet_pump(&harness, 3).await;
    let owed = json!({"tasks": ["T-3"], "waiting_for": "owed_resume", "owed_agent": TASK_WORKER});
    let owed_api =
        json!({"tasks": ["T-4"], "waiting_for": "owed_resume", "owed_agent": TASK_WORKER});
    let restart = |waiting_for: &str| json!({"tasks": ["T-1"], "waiting_for": waiting_for, "owed_agent": null});
    assert_eq!(
        waits_of(&harness).await,
        [owed.clone(), owed_api.clone(), restart("role_limit")],
        "the owed worker's restart waits for the full role, not for its own resume"
    );

    write_config(&harness, "[workers]\ntask_worker = 2\n");
    assert_eq!(
        waits_of(&harness).await,
        [owed, owed_api, restart("next")],
        "the place owed to the worker is free for its own restart"
    );
    harness.handle.agents().run_queued_starts().await.unwrap();
    let refreshed: Vec<Value> = harness
        .events()
        .await
        .into_iter()
        .filter(|event| event.kind == "worker.refreshed" && event.data["queued"] == true)
        .map(|event| event.data["agent"].clone())
        .collect();
    assert_eq!(
        refreshed,
        [json!(TASK_WORKER)],
        "the pass that skips the starts its owed resume holds restarts the owed worker"
    );
    assert_eq!(
        waits_of(&harness).await,
        [
            json!({"tasks": ["T-4"], "waiting_for": "role_limit", "owed_agent": null}),
            json!({"tasks": ["T-3"], "waiting_for": "role_limit", "owed_agent": null}),
        ],
        "the restarted worker took the place it was owed, and api goes first since web just ran a queued start"
    );
    tokio::time::timeout(WAIT, async {
        while next_queue_changed(&mut live).await != json!({"count": 2}) {}
    })
    .await
    .expect("a worker.queue_changed for the queue without the restart");
}

/// Stores a failed setup preflight of main for `r1` without a check and without an event, so the newest preflight refuses task worker starts and no queue pass runs until the test runs one.
async fn a_failed_setup_of_main(harness: &Harness) {
    use fold_store::reviews::preflight::{NewPreflight, PreflightResult, insert_preflight};
    let at = fold_core::Timestamp::from_millis(1).unwrap();
    harness
        .handle
        .store
        .write(async |tx| {
            insert_preflight(
                tx,
                &NewPreflight {
                    revision: fold_core::RevisionId::from_number(1).unwrap(),
                    checks_file: None,
                    result: PreflightResult::Failed,
                    exit_code: Some(4),
                    log: "",
                    started_at: at,
                    finished_at: at,
                },
            )
            .await
        })
        .await
        .unwrap();
}

#[tokio::test]
async fn a_queued_restart_behind_a_start_that_the_setup_of_main_holds_starts_in_the_same_pass() {
    let fake = FakeClaude::new("result");
    let mut harness = Harness::start_with_launcher(fake.launcher.clone()).await;
    two_areas(&mut harness).await;
    let web = start(&harness, WEB_LEAD, "T-1").await;
    harness
        .call(MAIN, "stop_worker", json!({"name": web}))
        .await;
    start(&harness, WEB_LEAD, "T-2").await;
    start(&harness, API_LEAD, "T-5").await;
    harness
        .call(WEB_LEAD, "start_worker", task_worker("T-3", true))
        .await;
    harness
        .project
        .clock()
        .advance(Duration::from_millis(1))
        .unwrap();
    let queued = harness
        .call(
            WEB_LEAD,
            "restart_worker",
            json!({"name": web, "queue": true}),
        )
        .await;
    assert_eq!(queued["queued"], true, "{queued}");
    let mut live = quiet_pump(&harness, 2).await;

    a_failed_setup_of_main(&harness).await;
    let held = json!({"tasks": ["T-3"], "waiting_for": "setup_of_main_failed", "owed_agent": null});
    assert_eq!(
        waits_of(&harness).await,
        [
            held.clone(),
            json!({"tasks": ["T-1"], "waiting_for": "role_limit", "owed_agent": null}),
        ],
        "the restart waits for the full role only"
    );
    write_config(&harness, "[workers]\ntask_worker = 3\n");
    assert_eq!(
        waits_of(&harness).await,
        [
            held.clone(),
            json!({"tasks": ["T-1"], "waiting_for": "next", "owed_agent": null}),
        ],
        "the setup of main holds only the new start"
    );
    let met_preflight = harness.handle.agents().run_queued_starts().await.unwrap();
    assert!(!met_preflight);
    let events = harness.events().await;
    let refreshed: Vec<Value> = events
        .iter()
        .filter(|event| event.kind == "worker.refreshed" && event.data["queued"] == true)
        .map(|event| event.data["agent"].clone())
        .collect();
    assert_eq!(
        refreshed,
        [json!(web)],
        "the pass that skips the held start restarts the worker"
    );
    assert!(
        events
            .iter()
            .all(|event| !(event.kind == "worker.started" && event.data["queued"] == true)),
        "the failed setup of main still holds the new start"
    );
    assert_eq!(waits_of(&harness).await, [held]);
    tokio::time::timeout(WAIT, async {
        while next_queue_changed(&mut live).await != json!({"count": 1}) {}
    })
    .await
    .expect("a worker.queue_changed for the queue without the restart");
}
