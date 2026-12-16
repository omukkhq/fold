#![cfg(test)]

use axum::http::{Method, StatusCode};
use serde_json::json;

use crate::common::acceptance::{HUMAN, Harness, SLUG, assert_in_order};
use crate::flow_tests::{copy_report, human_start};

const MAIN: &str = "frontend";
const LEAD: &str = "backend";
const REVIEWER: &str = "review";

async fn integrate(h: &Harness, task: &str, path: &str, contents: &str, title: &str) {
    let work = h.start_work(LEAD, task).await;
    work.write(&[(path, contents)]);
    let proposal = h.propose(LEAD, &work, title).await;
    h.give_review(REVIEWER, &proposal).await;
    h.approve(&proposal).await;
    let result = h
        .call(
            REVIEWER,
            "integrate_proposal",
            json!({"id": proposal, "expected_version": 1}),
        )
        .await;
    assert_eq!(result["result"], "succeeded", "{result}");
}

/// Both testers start on r3. A replacement integration for the first of two
/// children invalidates both runs. A later sign-off advances only the completion
/// boundary, so even a copy of r4 can be too old. The clock never advances.
#[tokio::test]
async fn acceptance_98_only_a_test_covering_every_current_child_can_complete_the_feature() {
    let mut h = Harness::start_without_leads().await;
    h.make_main(MAIN).await;
    h.lead_area(LEAD).await;
    let labels = Harness::work_labels_of(LEAD);
    h.call(
        MAIN,
        "create_task",
        json!({"title": "Manage a session", "labels": labels, "feature": true}),
    )
    .await;
    for title in ["Start a session", "End the session"] {
        h.call(
            MAIN,
            "create_task",
            json!({"title": title, "labels": labels, "parent": "T-1"}),
        )
        .await;
    }
    integrate(&h, "T-2", "src/login", "Allow sign-in", "Add sign-in").await;
    integrate(&h, "T-3", "src/logout", "Sign out", "Add sign-out").await;
    let before = h.call(MAIN, "create_main_copy", json!({})).await;
    let human = human_start(&h, "T-1").await;
    assert_eq!(before["revision"], "r3");
    assert_eq!(human["revision"], "r3");

    let (status, reopened) = h
        .http(
            Method::POST,
            &format!("/api/v1/projects/{SLUG}/tasks/T-2/reopen"),
            Some(&json!({
                "defect": "Expired invites work",
                "how_found": "Tried an old invitation",
                "evidence": "An expired invite started a session",
                "description": "Reject expired invitations.\n\n**Decisions**\n- 2026-12-11: expired invitations must not start a session. By: the user. Source: the main agent's conversation."
            })),
            HUMAN,
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{reopened}");
    let report = copy_report("T-1", &before, true, "Tested r4: signed in and out");
    let open = h.refused(MAIN, "record_flow_test", report.clone()).await;
    assert_eq!(open["code"], "feature_children_not_done", "{open}");
    integrate(
        &h,
        "T-2",
        "src/login",
        "Allow sign-in only with a valid invite",
        "Reject expired invites",
    )
    .await;

    // A revision written in prose cannot upgrade the old checkout.
    let stale = h.refused(MAIN, "record_flow_test", report).await;
    assert_eq!(stale["code"], "flow_origin_stale", "{stale}");
    assert!(stale["hint"].as_str().unwrap().contains("create_main_copy"));
    let (status, stale) = h
        .http(
            Method::POST,
            &format!("/api/v1/projects/{SLUG}/tasks/T-1/flow-tests"),
            Some(&json!({
                "origin": human["origin"], "passed": true, "evidence": "Signed in and out"
            })),
            HUMAN,
        )
        .await;
    assert_eq!(status, StatusCode::CONFLICT, "{stale}");
    assert_eq!(stale["error"]["code"], "flow_origin_stale");

    let pending = h.call(MAIN, "create_main_copy", json!({})).await;
    assert_eq!(pending["revision"], "r4");
    h.call(
        MAIN,
        "create_task",
        json!({"title": "Approve the invitation policy", "parent": "T-1", "kind": "human"}),
    )
    .await;
    h.call(MAIN, "complete_task", json!({"id": "T-4"})).await;
    let stale = h
        .refused(
            MAIN,
            "record_flow_test",
            copy_report("T-1", &pending, true, "Signed in and out"),
        )
        .await;
    assert_eq!(stale["code"], "flow_origin_stale", "{stale}");
    let parent = h.call(MAIN, "get_task", json!({"id": "T-1"})).await;
    assert_eq!(parent["flow_tests"], json!([]), "{parent}");
    assert_eq!(parent["waits_for"]["kind"], "flow_test", "{parent}");
    assert_eq!(h.completions("T-1").await, 0);
    assert!(!h.events().await.iter().any(|e| {
        e.task.as_deref() == Some("T-1")
            && (matches!(e.kind.as_str(), "flow_test.recorded" | "task.completed")
                || (e.kind == "task.status_changed" && e.data["to"] == "done"))
    }));

    let fresh = h.call(MAIN, "create_main_copy", json!({})).await;
    assert_eq!(fresh["revision"], pending["revision"]);
    let accepted = h
        .call(
            MAIN,
            "record_flow_test",
            copy_report(
                "T-1",
                &fresh,
                true,
                "Expired invite refused; signed in with a valid invite, then signed out",
            ),
        )
        .await;
    assert_eq!(accepted["done"], true, "{accepted}");
    let (status, view) = h
        .http(
            Method::GET,
            &format!("/api/v1/projects/{SLUG}/tasks/T-1"),
            None,
            HUMAN,
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{view}");
    assert_eq!(view["status"], "done");
    assert_eq!(view["flow_test_state"], "passed");
    let tests = view["flow_tests"].as_array().unwrap();
    assert_eq!(tests.len(), 1);
    assert_eq!(tests[0]["origin"], fresh["origin"]);
    assert_eq!(tests[0]["revision"], "r4");
    assert_eq!(tests[0]["current"], true);
    let events: Vec<_> = h
        .events()
        .await
        .into_iter()
        .filter(|e| e.task.as_deref() == Some("T-1"))
        .collect();
    assert_in_order(
        &events,
        &[
            "flow_test.recorded",
            "task.completed",
            "task.status_changed",
        ],
    );
}
