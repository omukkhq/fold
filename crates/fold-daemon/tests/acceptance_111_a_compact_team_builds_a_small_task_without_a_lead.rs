#![cfg(test)]

use axum::http::{Method, StatusCode};
use fold_core::WorkerState;
use fold_core::roles::Role;
use serde_json::json;

use crate::common::acceptance::{Harness, SLUG};
use crate::common::roles::give_role;
use crate::worker_resume::{MAIN, TASK_WORKER, until_state};
use crate::workers_support::FakeClaude;

/// Acceptance 111: a person turns on the compact team for a small project. The main agent starts the task worker of an isolated task itself, without an area lead; the worker reports to the main agent, and its proposal still waits for an independent reviewer, which neither its author nor the main agent replaces. The team mode and the work outlive a daemon restart, and the reviewed proposal integrates and completes the task.
#[tokio::test]
async fn acceptance_111_a_compact_team_builds_a_small_task_without_a_lead() {
    let fake = FakeClaude::new("result");
    let mut harness = Harness::start_with_launcher(fake.launcher.clone()).await;
    harness.make_main(MAIN).await;
    give_role(&harness.handle.store, "review", Role::Reviewer, None).await;
    harness
        .call(MAIN, "create_label", json!({"name": "ui", "color": "sage"}))
        .await;
    harness
        .call(MAIN, "define_area", json!({"name": "web", "label": "ui"}))
        .await;
    harness
        .call(
            MAIN,
            "create_task",
            json!({"title": "Fix the page title", "description": "Acceptance: the title reads Demo", "labels": ["ui"]}),
        )
        .await;

    let standard = harness
        .refused(
            MAIN,
            "start_worker",
            json!({"role": "task_worker", "tasks": ["T-1"]}),
        )
        .await;
    assert!(
        standard["hint"].as_str().unwrap().contains("compact team"),
        "{standard}"
    );
    let (status, chosen) = harness
        .socket(
            Method::PUT,
            &format!("/api/v1/projects/{SLUG}/team-mode"),
            Some(&json!({"mode": "compact"})),
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{chosen}");

    let started = harness
        .call(
            MAIN,
            "start_worker",
            json!({"role": "task_worker", "tasks": ["T-1"]}),
        )
        .await;
    assert_eq!(started["worker"]["name"], TASK_WORKER);
    until_state(&harness, TASK_WORKER, WorkerState::Idle).await;
    harness.connect(TASK_WORKER).await;
    let report = harness
        .send(TASK_WORKER, &[MAIN], "Starting on the page title.")
        .await;
    assert!(
        harness.inbox(MAIN).await.contains(&report),
        "the worker reports to the main agent"
    );

    let work = harness.start_work(TASK_WORKER, "T-1").await;
    work.write(&[("web/title.txt", "Demo\n")]);
    let proposal = harness
        .propose(TASK_WORKER, &work, "Fix the page title")
        .await;
    for agent in [TASK_WORKER, MAIN] {
        let refused = harness
            .refused(
                agent,
                "submit_review",
                json!({"id": proposal, "version": 1, "verdict": "approve", "body": "Looks right."}),
            )
            .await;
        assert_eq!(
            refused["code"], "author_cannot_review",
            "{agent}: {refused}"
        );
    }
    let refused = harness
        .refused(
            MAIN,
            "submit_review",
            json!({"id": proposal, "version": 1, "verdict": "approve", "body": "Looks right."}),
        )
        .await;
    assert!(
        refused["hint"].as_str().unwrap().contains("review lead"),
        "the main agent that started the worker asks for an independent review: {refused}"
    );
    harness
        .call(
            MAIN,
            "submit_review",
            json!({"id": proposal, "version": 1, "verdict": "comment", "body": "Check the tab title too."}),
        )
        .await;

    harness.restart().await;
    let listed = harness.call(MAIN, "list_workers", json!({})).await;
    assert_eq!(listed["team_mode"], "compact");
    let task = harness.call(MAIN, "get_task", json!({"id": "T-1"})).await;
    assert_eq!(task["status"], "review");

    harness.give_review("review", &proposal).await;
    harness.approve(&proposal).await;
    let integrated = harness
        .call(
            "review",
            "integrate_proposal",
            json!({"id": proposal, "expected_version": 1}),
        )
        .await;
    assert_eq!(integrated["result"], "succeeded", "{integrated}");
    assert_eq!(harness.completions("T-1").await, 1);
}
