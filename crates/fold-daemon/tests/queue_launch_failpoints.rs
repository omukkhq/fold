#![cfg(test)]

use std::time::Duration;

use axum::http::{Method, StatusCode};
use fold_core::HumanName;
use fold_daemon::services::agents::QUEUE_PASS_EVERY;
use fold_store::testing::eventually;
use serde_json::{Value, json};

use crate::common::acceptance::{HUMAN, Harness, SLUG, WAIT};
use crate::workers_support::FakeClaude;

const MAIN: &str = "frontend";
const LEAD: &str = "web-lead";
const FILES_WRITE: &str = "worker_files_write";

/// One area `web` with its lead, `T-1` to `T-11`, and one task worker at a time.
async fn one_area(harness: &mut Harness) {
    harness.make_main(MAIN).await;
    fold_daemon::services::projects::ensure_human(
        harness.project.registry(),
        harness.project.clock(),
        &HumanName::parse(HUMAN).unwrap(),
    )
    .await
    .unwrap();
    let config = std::path::Path::new(harness.root()).join(".fold/config.toml");
    std::fs::write(&config, "[workers]\ntask_worker = 1\n").unwrap();
    harness
        .call(MAIN, "create_label", json!({"name": "ui", "color": "sage"}))
        .await;
    harness
        .call(MAIN, "define_area", json!({"name": "web", "label": "ui"}))
        .await;
    for page in 1..=11 {
        harness
            .call(
                MAIN,
                "create_task",
                json!({"title": format!("page {page}"), "labels": ["ui"]}),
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
    harness.connect(LEAD).await;
}

async fn failed_reasons(harness: &Harness) -> Vec<Value> {
    harness
        .events()
        .await
        .into_iter()
        .filter(|event| event.kind == "worker.failed")
        .map(|event| event.data["reason"].clone())
        .collect()
}

async fn queue(harness: &Harness) -> Vec<Value> {
    harness.call(MAIN, "list_workers", json!({})).await["queue"]
        .as_array()
        .unwrap()
        .clone()
}

/// The `worker.start_queued` events that fold wrote when it put a failed launch's start back in the queue.
async fn requeued(harness: &Harness) -> Vec<Value> {
    harness
        .events()
        .await
        .into_iter()
        .filter(|event| event.kind == "worker.start_queued" && event.data["requeued"] == true)
        .map(|event| {
            assert_eq!(event.actor, "fold", "{:?}", event.data);
            event.data
        })
        .collect()
}

/// The workers `list_workers` shows, by name.
async fn workers(harness: &Harness) -> Vec<Value> {
    harness.call(MAIN, "list_workers", json!({})).await["workers"]
        .as_array()
        .unwrap()
        .clone()
}

/// Ten starts wait in the queue when the disk fills: the first launch fails on its files, its start goes back in its place, and no other start runs and fails while fold cannot write a worker's files. One Needs you item names the cause. Once a write works again, the queue starts the next worker by itself, and the failed worker counts as ended because another worker took its task.
#[tokio::test]
async fn a_full_disk_holds_the_queued_starts_instead_of_failing_each_and_they_start_once_it_clears()
{
    let scenario = fail::FailScenario::setup();
    let fake = FakeClaude::new("result");
    let mut harness = Harness::start_with_launcher(fake.launcher.clone()).await;
    one_area(&mut harness).await;
    let first = harness
        .call(
            LEAD,
            "start_worker",
            json!({"role": "task_worker", "tasks": ["T-1"], "queue": false}),
        )
        .await["worker"]["name"]
        .as_str()
        .unwrap()
        .to_owned();
    for page in 2..=11 {
        // A start keeps its place by the time it was queued.
        harness
            .project
            .clock()
            .advance(Duration::from_millis(1))
            .unwrap();
        harness
            .call(
                LEAD,
                "start_worker",
                json!({"role": "task_worker", "tasks": [format!("T-{page}")], "queue": true}),
            )
            .await;
    }
    assert_eq!(queue(&harness).await.len(), 10);

    fail::cfg(FILES_WRITE, "return").unwrap();
    harness
        .call(MAIN, "stop_worker", json!({"name": first}))
        .await;
    eventually(WAIT, async || {
        let reasons = failed_reasons(&harness).await;
        if reasons == [json!("disk_full")] {
            Ok(())
        } else {
            Err(reasons)
        }
    })
    .await;
    // The timer passes that follow find the workers' folder still unwritable and start nobody.
    for _ in 0..4 {
        harness
            .project
            .clock()
            .advance(Duration::from_secs(10 * 60))
            .unwrap();
        eventually(WAIT, async || {
            let waiting = queue(&harness).await;
            if waiting.len() == 10 && waiting.iter().all(|entry| entry["waiting_for"] == "retry") {
                Ok(())
            } else {
                Err(waiting)
            }
        })
        .await;
    }
    assert_eq!(failed_reasons(&harness).await, [json!("disk_full")]);
    let events = requeued(&harness).await;
    assert_eq!(events.len(), 1, "{events:?}");
    assert_eq!(events[0]["tasks"], json!(["T-2"]));
    assert_eq!(events[0]["position"], 1);
    assert_eq!(events[0]["restart"], false);
    assert!(
        harness
            .fold_messages(LEAD)
            .await
            .iter()
            .any(|body| body.contains("the disk is full")
                && body.contains("waits in the queue again")),
        "the lead hears that its start waits again"
    );
    let (status, needs) = harness
        .http(
            Method::GET,
            &format!("/api/v1/projects/{SLUG}/needs-you"),
            None,
            HUMAN,
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{needs}");
    let disk: Vec<&Value> = needs["items"]
        .as_array()
        .unwrap()
        .iter()
        .filter(|item| {
            item["reason"]
                .as_str()
                .is_some_and(|reason| reason.contains("disk or the quota"))
        })
        .collect();
    assert_eq!(disk.len(), 1, "{needs}");
    let failed = disk[0]["agent"].as_str().unwrap().to_owned();

    fail::remove(FILES_WRITE);
    harness
        .project
        .clock()
        .advance(Duration::from_secs(10 * 60) + QUEUE_PASS_EVERY)
        .unwrap();
    eventually(WAIT, async || {
        let shown = workers(&harness).await;
        let started = shown.iter().any(|worker| {
            worker["tasks"] == json!(["T-2"])
                && worker["name"] != failed.as_str()
                && worker["state"] != "failed"
        });
        if started && queue(&harness).await.len() == 9 {
            Ok(())
        } else {
            Err(shown)
        }
    })
    .await;
    assert_eq!(failed_reasons(&harness).await, [json!("disk_full")]);
    let ended = workers(&harness)
        .await
        .into_iter()
        .find(|worker| worker["name"] == failed.as_str())
        .expect("the failed worker is among the newest ended");
    assert_eq!(ended["work_moved_on"], true, "{ended}");
    scenario.teardown();
}

/// A queued restart whose launch fails on a full disk goes back in the queue too, and the hold keeps it waiting until fold can write the worker's files again.
#[tokio::test]
async fn a_queued_restart_that_fails_on_a_full_disk_waits_in_the_queue_again() {
    let scenario = fail::FailScenario::setup();
    let fake = FakeClaude::new("result");
    let mut harness = Harness::start_with_launcher(fake.launcher.clone()).await;
    one_area(&mut harness).await;
    let start = async |task: &str| {
        harness
            .call(
                LEAD,
                "start_worker",
                json!({"role": "task_worker", "tasks": [task], "queue": false}),
            )
            .await["worker"]["name"]
            .as_str()
            .unwrap()
            .to_owned()
    };
    let restarted = start("T-1").await;
    harness
        .call(MAIN, "stop_worker", json!({"name": restarted}))
        .await;
    let busy = start("T-2").await;
    let queued = harness
        .call(
            LEAD,
            "restart_worker",
            json!({"name": restarted, "queue": true}),
        )
        .await;
    assert_eq!(queued["queued"], true, "{queued}");

    fail::cfg(FILES_WRITE, "return").unwrap();
    harness
        .call(MAIN, "stop_worker", json!({"name": busy}))
        .await;
    eventually(WAIT, async || {
        let reasons = failed_reasons(&harness).await;
        let waiting = queue(&harness).await;
        if reasons == [json!("disk_full")]
            && waiting.len() == 1
            && waiting[0]["name"] == restarted.as_str()
            && waiting[0]["waiting_for"] == "retry"
        {
            Ok(())
        } else {
            Err((reasons, waiting))
        }
    })
    .await;
    for _ in 0..2 {
        harness
            .project
            .clock()
            .advance(Duration::from_secs(10 * 60))
            .unwrap();
        eventually(WAIT, async || {
            let waiting = queue(&harness).await;
            if waiting.len() == 1 && waiting[0]["waiting_for"] == "retry" {
                Ok(())
            } else {
                Err(waiting)
            }
        })
        .await;
    }
    assert_eq!(failed_reasons(&harness).await, [json!("disk_full")]);
    let events = requeued(&harness).await;
    assert_eq!(events.len(), 1, "{events:?}");
    assert_eq!(events[0]["name"], restarted.as_str());
    assert_eq!(events[0]["restart"], true);

    fail::remove(FILES_WRITE);
    harness
        .project
        .clock()
        .advance(Duration::from_secs(10 * 60) + QUEUE_PASS_EVERY)
        .unwrap();
    eventually(WAIT, async || {
        let shown = workers(&harness).await;
        let running = shown
            .iter()
            .any(|worker| worker["name"] == restarted.as_str() && worker["state"] != "failed");
        if running && queue(&harness).await.is_empty() {
            Ok(())
        } else {
            Err(shown)
        }
    })
    .await;
    assert_eq!(failed_reasons(&harness).await, [json!("disk_full")]);
    scenario.teardown();
}
