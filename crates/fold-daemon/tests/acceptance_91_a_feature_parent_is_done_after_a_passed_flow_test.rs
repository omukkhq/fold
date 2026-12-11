#![cfg(test)]

use std::time::Duration;

use axum::http::{Method, StatusCode};
use serde_json::{Value, json};

use crate::common::acceptance::{HUMAN, Harness, SLUG};
use crate::worker_resume::MAIN;
use crate::workers_support::FakeClaude;

const PREVIEW: &str =
    "[preview]\nup = \"make up\"\nseed = \"make seed\"\nurl = \"http://localhost:8080\"\n";
const WAIT: Duration = Duration::from_secs(20);

fn notice(task: &str) -> String {
    format!(
        "#{task} is ready to test. Every child is Done. Start the preview with `make up`. Seed it with `make seed`. Open it at http://localhost:8080. Run the whole user flow, then call record_flow_test with the result and the evidence."
    )
}

async fn notices(h: &Harness, task: &str) -> usize {
    let head = format!("#{task} is ready to test.");
    h.fold_messages(MAIN)
        .await
        .iter()
        .filter(|body| body.starts_with(&head))
        .count()
}

/// Waits until the main agent has `count` ready-to-test notices of `task`; the notice comes after the commit of the completion that makes the parent ready.
async fn until_notices(h: &Harness, task: &str, count: usize) {
    tokio::time::timeout(WAIT, async {
        while notices(h, task).await < count {
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
    })
    .await
    .unwrap_or_else(|_| panic!("{count} notices of {task} within the wait"));
}

/// The human marks the human task `task` Done.
async fn done_by_human(h: &Harness, task: &str) {
    let (status, body) = h
        .http(
            Method::POST,
            &format!("/api/v1/projects/{SLUG}/tasks/{task}/complete"),
            None,
            HUMAN,
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{body}");
}

async fn child(h: &Harness, title: &str) -> String {
    let created = h
        .call(
            MAIN,
            "create_task",
            json!({"title": title, "kind": "human", "parent": "T-1"}),
        )
        .await;
    created["id"].as_str().unwrap().to_owned()
}

fn later(h: &Harness) {
    h.project.clock().advance(Duration::from_secs(1)).unwrap();
}

async fn parent(h: &Harness) -> Value {
    h.call(MAIN, "get_task", json!({"id": "T-1"})).await
}

#[tokio::test]
async fn acceptance_91_a_feature_parent_is_done_after_a_passed_flow_test() {
    let fake = FakeClaude::new("result");
    let h =
        Harness::start_with_files(fake.launcher.clone(), &[("fold-checks.toml", PREVIEW)]).await;
    h.make_main(MAIN).await;
    let created = h
        .call(
            MAIN,
            "create_task",
            json!({"title": "Sign in and out", "feature": true}),
        )
        .await;
    assert_eq!(created["id"], "T-1");
    let first = child(&h, "Sign-in screen").await;
    let second = child(&h, "Sign-out button").await;
    assert_eq!((first.as_str(), second.as_str()), ("T-2", "T-3"));
    let view = parent(&h).await;
    assert_eq!(view["feature"], true, "{view}");
    assert_eq!(view["waits_for"]["kind"], "dependency", "{view}");

    // The flow test is refused while a child is open.
    let early = h
        .refused(
            MAIN,
            "record_flow_test",
            json!({"task": "T-1", "passed": true, "evidence": "ran it"}),
        )
        .await;
    assert_eq!(early["code"], "feature_children_not_done", "{early}");

    later(&h);
    done_by_human(&h, "T-2").await;
    assert_eq!(notices(&h, "T-1").await, 0);
    later(&h);
    done_by_human(&h, "T-3").await;

    // The last child is Done: the main agent gets one notice and the parent waits for the flow test.
    until_notices(&h, "T-1", 1).await;
    assert_eq!(h.fold_messages(MAIN).await.last().unwrap(), &notice("T-1"));
    let view = parent(&h).await;
    assert_ne!(view["status"], "done", "{view}");
    assert_eq!(view["waits_for"]["kind"], "flow_test", "{view}");
    assert_eq!(view["waits_for"]["item"], "T-1", "{view}");
    assert_eq!(view["waits_for"]["next"], MAIN, "{view}");

    // A failed test keeps the parent open, sends no second notice and keeps the wait.
    later(&h);
    let failed = h
        .call(
            MAIN,
            "record_flow_test",
            json!({"task": "T-1", "passed": false, "evidence": "Sign-out left the session open"}),
        )
        .await;
    assert_eq!(
        failed,
        json!({"task": "T-1", "result": "failed", "done": false})
    );
    let view = parent(&h).await;
    assert_ne!(view["status"], "done", "{view}");
    assert_eq!(view["waits_for"]["kind"], "flow_test", "{view}");
    assert_eq!(notices(&h, "T-1").await, 1);

    // A fix child makes the parent wait for it; when it is Done the main agent gets a second notice.
    let fix = child(&h, "Close the session on sign-out").await;
    assert_eq!(fix, "T-4");
    assert_eq!(parent(&h).await["waits_for"]["kind"], "dependency");
    later(&h);
    done_by_human(&h, "T-4").await;
    until_notices(&h, "T-1", 2).await;

    // A pass recorded after the fix completes the parent.
    later(&h);
    let passed = h
        .call(
            MAIN,
            "record_flow_test",
            json!({"task": "T-1", "passed": true, "evidence": "Signed in, out and in again"}),
        )
        .await;
    assert_eq!(
        passed,
        json!({"task": "T-1", "result": "passed", "done": true})
    );
    let view = parent(&h).await;
    assert_eq!(view["status"], "done", "{view}");
    assert_eq!(view["waits_for"], Value::Null, "{view}");
    assert_eq!(h.completions("T-1").await, 1);
    let tests = view["flow_tests"].as_array().unwrap();
    assert_eq!(
        tests
            .iter()
            .map(|test| test["result"].clone())
            .collect::<Vec<_>>(),
        [json!("passed"), json!("failed")],
        "newest first"
    );
    assert_eq!(tests[0]["by"], MAIN);

    // The events name the result and never the evidence text.
    let recorded: Vec<_> = h
        .events()
        .await
        .into_iter()
        .filter(|event| event.kind == "flow_test.recorded")
        .collect();
    assert_eq!(
        recorded
            .iter()
            .map(|event| event.data.clone())
            .collect::<Vec<_>>(),
        [json!({"result": "failed"}), json!({"result": "passed"})]
    );
    assert!(
        recorded
            .iter()
            .all(|event| event.task.as_deref() == Some("T-1"))
    );
}
