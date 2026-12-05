#![cfg(test)]

use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Duration;

use axum::http::{Method, StatusCode};
use fold_core::{Clock, HumanName, TaskId, WorkerState};
use fold_store::testing::eventually;
use serde_json::{Value, json};

use crate::common::acceptance::{HUMAN, Harness, SLUG, StoredEvent, WAIT};
use crate::worker_resume::{MAIN, TASK_WORKER, task_worker_for, until_runs, until_state, worker};
use crate::workers_support::FakeClaude;

const LEAD: &str = "web-lead";

/// The task worker of `T-1`, stopped idle, with the human tasks `T-2` and `T-3` that the main agent completes, and the human `HUMAN` known.
async fn setup(fake: &FakeClaude) -> Harness {
    let mut harness = task_worker_for(fake, &["Add the report table"], WorkerState::Idle).await;
    fold_daemon::services::projects::ensure_human(
        harness.project.registry(),
        harness.project.clock(),
        &HumanName::parse(HUMAN).unwrap(),
    )
    .await
    .unwrap();
    for title in ["Sign the contract", "Pick the colours"] {
        harness
            .call(
                MAIN,
                "create_task",
                json!({"title": title, "kind": "human"}),
            )
            .await;
    }
    harness.disconnect(TASK_WORKER).await;
    harness
}

async fn park(harness: &Harness, arguments: Value) -> Value {
    let mut arguments = arguments;
    arguments["name"] = json!(TASK_WORKER);
    let parked = harness.call(LEAD, "stop_worker", arguments).await;
    until_state(harness, TASK_WORKER, WorkerState::Stopped).await;
    parked
}

async fn complete(harness: &Harness, task: &str) {
    harness
        .call(MAIN, "complete_task", json!({"id": task}))
        .await;
}

/// fold's messages to the lead that tell it to resume the worker.
async fn notices(harness: &Harness) -> Vec<String> {
    harness
        .fold_messages(LEAD)
        .await
        .into_iter()
        .filter(|body| body.contains("resume web-worker with send_message"))
        .collect()
}

async fn until_notices(harness: &Harness, count: usize) -> Vec<String> {
    eventually(WAIT, async || {
        let notices = notices(harness).await;
        if notices.len() == count {
            Ok(notices)
        } else {
            Err(notices)
        }
    })
    .await
}

/// Runs one pass of the notice now, so a test sees that nothing is due without a fixed sleep.
async fn told_now(harness: &Harness) -> usize {
    harness.handle.agents().tell_met_parks().await.unwrap()
}

/// The lead's open ask to the humans; returns its id.
async fn ask(harness: &Harness) -> String {
    harness
        .send_with(
            LEAD,
            json!({"to": ["humans"], "body": "May the report show costs?", "asks_human": true}),
        )
        .await
}

fn task(id: &str) -> TaskId {
    id.parse().unwrap()
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_park_on_two_tasks_tells_the_parker_once_both_are_done() {
    let fake = FakeClaude::new("result");
    let harness = setup(&fake).await;
    let parked = park(&harness, json!({"wait_for_tasks": ["T-3", "T-2", "T-3"]})).await;
    assert_eq!(
        parked["worker"]["parked"]["wait_for"], "T-2, T-3 Done",
        "{parked}"
    );
    assert_eq!(
        parked["worker"]["parked"]["wait_for_tasks"],
        json!(["T-2", "T-3"])
    );
    let event = harness
        .events()
        .await
        .into_iter()
        .find(|event| event.kind == "worker.parked")
        .expect("worker.parked is stored");
    assert_eq!(
        event.data,
        json!({"agent": TASK_WORKER, "by": LEAD, "wait_for": "T-2, T-3 Done", "wait_for_tasks": ["T-2", "T-3"]})
    );

    complete(&harness, "T-2").await;
    assert_eq!(told_now(&harness).await, 0, "T-3 is not Done");
    assert!(notices(&harness).await.is_empty());

    complete(&harness, "T-3").await;
    let told = until_notices(&harness, 1).await;
    assert_eq!(
        told[0],
        "T-2, T-3 are Done: resume web-worker with send_message."
    );
    assert_eq!(told_now(&harness).await, 0, "each park is told once");
    let row = worker(&harness, TASK_WORKER).await;
    assert_eq!(
        row.state,
        WorkerState::Stopped,
        "fold does not resume the worker"
    );
    let park = row.park.expect("the park holds until the go");
    assert!(park.tasks.is_empty(), "the told waits are gone");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_park_on_an_ask_tells_the_parker_on_its_answer_and_on_its_closure() {
    let fake = FakeClaude::new("result");
    let harness = setup(&fake).await;
    let replied = ask(&harness).await;
    let parked = park(
        &harness,
        json!({"wait_for": "the cost answer", "wait_for_ask": replied}),
    )
    .await;
    assert_eq!(
        parked["worker"]["parked"]["wait_for_ask"], replied,
        "{parked}"
    );
    assert_eq!(told_now(&harness).await, 0, "the ask is open");
    let (status, reply) = harness
        .http(
            Method::POST,
            &format!("/api/v1/projects/{SLUG}/feedback"),
            Some(&json!({"reply_to": replied, "body": "Yes, show them."})),
            HUMAN,
        )
        .await;
    assert_eq!(status, StatusCode::CREATED, "{reply}");
    let told = until_notices(&harness, 1).await;
    assert_eq!(
        told[0],
        format!("{replied} is answered or closed: resume web-worker with send_message.")
    );

    let marked = ask(&harness).await;
    park(&harness, json!({"wait_for_ask": marked})).await;
    assert_eq!(
        worker(&harness, TASK_WORKER).await.park.unwrap().wait_for,
        format!("the answer to {marked}")
    );
    harness
        .call(LEAD, "mark_answered", json!({"message": marked}))
        .await;
    let told = until_notices(&harness, 2).await;
    assert_eq!(
        told[1],
        format!("{marked} is answered or closed: resume web-worker with send_message.")
    );

    // The notice deleted the waits, so a reopen and a second answer of the ask tell nobody again.
    harness
        .call(LEAD, "reopen_ask", json!({"message": marked}))
        .await;
    assert_eq!(told_now(&harness).await, 0);
    harness
        .call(LEAD, "mark_answered", json!({"message": marked}))
        .await;
    assert_eq!(told_now(&harness).await, 0);
    assert_eq!(notices(&harness).await.len(), 2);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_task_that_is_done_already_counts_at_once() {
    let fake = FakeClaude::new("result");
    let harness = setup(&fake).await;
    complete(&harness, "T-2").await;
    park(&harness, json!({"wait_for_tasks": ["T-2"]})).await;
    let told = until_notices(&harness, 1).await;
    assert_eq!(told[0], "T-2 is Done: resume web-worker with send_message.");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn no_notice_comes_after_the_go_resumed_the_worker() {
    let fake = FakeClaude::new("result");
    let harness = setup(&fake).await;
    park(&harness, json!({"wait_for_tasks": ["T-2"]})).await;
    harness
        .send(LEAD, &[TASK_WORKER], "Go: the report table can start")
        .await;
    until_runs(&fake, TASK_WORKER, 2).await;
    assert!(worker(&harness, TASK_WORKER).await.park.is_none());

    complete(&harness, "T-2").await;
    assert_eq!(told_now(&harness).await, 0);
    assert!(notices(&harness).await.is_empty());
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_new_park_replaces_the_waits_of_the_last() {
    let fake = FakeClaude::new("result");
    let harness = setup(&fake).await;
    park(&harness, json!({"wait_for_tasks": ["T-2"]})).await;
    park(&harness, json!({"wait_for_tasks": ["T-3"]})).await;
    complete(&harness, "T-2").await;
    assert_eq!(told_now(&harness).await, 0, "only T-3 counts");

    park(&harness, json!({"wait_for": "my go"})).await;
    complete(&harness, "T-3").await;
    assert_eq!(
        told_now(&harness).await,
        0,
        "a plain park waits for the go only"
    );
    assert!(notices(&harness).await.is_empty());
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn the_waits_survive_a_daemon_restart() {
    let fake = FakeClaude::new("result");
    let mut harness = setup(&fake).await;
    park(&harness, json!({"wait_for_tasks": ["T-2"]})).await;
    harness.restart().await;
    let park = worker(&harness, TASK_WORKER)
        .await
        .park
        .expect("the park holds");
    assert_eq!(park.tasks, vec![task("T-2")]);

    complete(&harness, "T-2").await;
    let told = until_notices(&harness, 1).await;
    assert_eq!(told[0], "T-2 is Done: resume web-worker with send_message.");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_park_on_an_unknown_closed_or_empty_wait_is_refused_and_parks_nothing() {
    let fake = FakeClaude::new("result");
    let harness = setup(&fake).await;
    harness
        .call(MAIN, "archive_task", json!({"id": "T-3"}))
        .await;
    let answered = ask(&harness).await;
    harness
        .call(LEAD, "mark_answered", json!({"message": answered}))
        .await;
    let too_many: Vec<String> = (1..=101).map(|number| format!("T-{number}")).collect();
    for (arguments, code) in [
        (json!({"wait_for_tasks": []}), "invalid_request"),
        (json!({"wait_for_tasks": too_many}), "invalid_request"),
        (json!({"wait_for_tasks": ["T-9"]}), "task_not_found"),
        (json!({"wait_for_tasks": ["T-3"]}), "task_closed"),
        (json!({"wait_for_ask": "m-999"}), "message_not_found"),
        (json!({"wait_for_ask": answered}), "ask_not_open"),
    ] {
        let mut arguments = arguments;
        arguments["name"] = json!(TASK_WORKER);
        let refused = harness
            .refused(LEAD, "stop_worker", arguments.clone())
            .await;
        assert_eq!(refused["code"], code, "{arguments} {refused}");
    }
    let row = worker(&harness, TASK_WORKER).await;
    assert!(row.park.is_none(), "a refused park leaves nothing");
}

/// The `worker.stopped` events of the task worker, oldest first.
async fn stop_events(harness: &Harness) -> Vec<StoredEvent> {
    harness
        .events()
        .await
        .into_iter()
        .filter(|event| event.kind == "worker.stopped" && event.data["agent"] == TASK_WORKER)
        .collect()
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_plain_stop_ends_a_park_on_a_task_and_its_wait() {
    let fake = FakeClaude::new("result");
    let harness = setup(&fake).await;
    park(&harness, json!({"wait_for_tasks": ["T-2"]})).await;
    let before = stop_events(&harness).await.len();
    let stopped = harness
        .call(LEAD, "stop_worker", json!({"name": TASK_WORKER}))
        .await;
    assert_eq!(stopped["park_ended"], true, "{stopped}");
    assert!(stopped["worker"].get("parked").is_none(), "{stopped}");
    let row = worker(&harness, TASK_WORKER).await;
    assert_eq!(
        row.state,
        WorkerState::Stopped,
        "the stop starts no process"
    );
    assert_eq!(until_runs(&fake, TASK_WORKER, 1).await.len(), 1);
    assert!(row.park.is_none(), "the plain stop ends the park");
    let stops = stop_events(&harness).await;
    assert_eq!(stops.len(), before + 1, "one event says the park ended");
    let event = stops.last().unwrap();
    assert_eq!(event.actor, LEAD);
    assert_eq!(event.data["park_ended"], true, "{}", event.data);
    assert_eq!(event.data["exit_code"], Value::Null);

    complete(&harness, "T-2").await;
    assert_eq!(told_now(&harness).await, 0, "the waits are gone");
    assert!(notices(&harness).await.is_empty());

    let again = harness
        .call(LEAD, "stop_worker", json!({"name": TASK_WORKER}))
        .await;
    assert!(again.get("park_ended").is_none(), "{again}");
    assert_eq!(
        stop_events(&harness).await.len(),
        before + 1,
        "the stop of a worker that is not parked appends nothing"
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_plain_stop_ends_a_park_on_wait_for_only() {
    let fake = FakeClaude::new("result");
    let harness = setup(&fake).await;
    park(&harness, json!({"wait_for": "my go"})).await;
    let stopped = harness
        .call(LEAD, "stop_worker", json!({"name": TASK_WORKER}))
        .await;
    assert_eq!(stopped["park_ended"], true, "{stopped}");
    assert!(stopped["worker"].get("parked").is_none(), "{stopped}");
    assert!(worker(&harness, TASK_WORKER).await.park.is_none());
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_plain_stop_of_a_parked_worker_that_still_stops_ends_its_park_at_the_exit() {
    let fake = FakeClaude::new("result").stubborn();
    let harness = setup(&fake).await;
    let clock = harness.project.clock().clone();
    let parked = AtomicBool::new(false);
    let stopped = AtomicBool::new(false);
    let (_, plain, ()) = tokio::join!(
        async {
            let result = harness
                .call(
                    LEAD,
                    "stop_worker",
                    json!({"name": TASK_WORKER, "wait_for_tasks": ["T-2"]}),
                )
                .await;
            parked.store(true, Ordering::SeqCst);
            result
        },
        async {
            let row = until_state(&harness, TASK_WORKER, WorkerState::Stopping).await;
            assert!(row.park.is_some(), "the park is in the stopping row");
            let result = harness
                .call(LEAD, "stop_worker", json!({"name": TASK_WORKER}))
                .await;
            stopped.store(true, Ordering::SeqCst);
            result
        },
        async {
            // The stubborn process exits only as the clock moves, so the plain stop finds the row stopping.
            eventually(WAIT, async || {
                let row = worker(&harness, TASK_WORKER).await;
                if row.state == WorkerState::Stopping && row.park.is_none() {
                    Ok(())
                } else {
                    Err(row.state)
                }
            })
            .await;
            eventually(WAIT, async || {
                if parked.load(Ordering::SeqCst) && stopped.load(Ordering::SeqCst) {
                    Ok(())
                } else {
                    clock.advance(Duration::from_secs(6)).unwrap();
                    Err(clock.now())
                }
            })
            .await;
        },
    );
    assert_eq!(plain["park_ended"], true, "{plain}");
    let row = worker(&harness, TASK_WORKER).await;
    assert_eq!(row.state, WorkerState::Stopped);
    assert!(row.park.is_none());
    let stops = stop_events(&harness).await;
    let exit = stops.last().expect("the exit appends worker.stopped");
    assert_eq!(
        exit.actor, "fold",
        "the exit's event, not a stop of an ended row"
    );
    assert_eq!(exit.data["park_ended"], true, "{}", exit.data);
    assert!(
        stops[..stops.len() - 1]
            .iter()
            .all(|event| event.data.get("park_ended").is_none()),
        "only the exit after the plain stop says so"
    );

    complete(&harness, "T-2").await;
    assert_eq!(told_now(&harness).await, 0);
    assert!(notices(&harness).await.is_empty());
}

#[test]
fn the_stop_worker_fields_name_the_plain_stop_rule() {
    let tools = fold_daemon::mcp::agents::tools();
    let stop = tools
        .iter()
        .find(|tool| tool.name == "stop_worker")
        .unwrap();
    let rule = "plain stop";
    for field in ["wait_for", "wait_for_tasks", "wait_for_ask"] {
        let text = stop.input_schema["properties"][field]["description"]
            .as_str()
            .unwrap();
        assert!(text.contains(rule), "{field}: {text}");
        assert!(
            !text.contains("Leave it out for a plain stop"),
            "{field}: {text}"
        );
        for other in ["wait_for", "wait_for_tasks", "wait_for_ask"]
            .into_iter()
            .filter(|other| other != &field)
        {
            assert!(text.contains(other), "{field} names {other}: {text}");
        }
    }
    let description = stop.description.as_deref().unwrap();
    assert!(
        description.contains("a plain stop (no wait_for, wait_for_tasks or wait_for_ask) of a parked worker also ends its park"),
        "{description}"
    );
    assert!(description.contains("park_ended"), "{description}");
}
