#![cfg(test)]

use axum::http::{Method, StatusCode};
use fold_core::{FoldError, MilestoneId, TaskId, codes};
use fold_daemon::services::tasks::TransferCommand;
use serde_json::{Value, json};

use crate::common::acceptance::{HUMAN, Harness};
use crate::delegation_support::{self as delegation, BASE, MAIN};
use crate::supervised_main::main_worker;
use crate::workers_support::FakeClaude;

/// G-2, a second goal of the same outline without delegation terms, which a person approves; gives the id of its first milestone.
async fn second_goal(h: &Harness) -> MilestoneId {
    let mut draft = delegation::outline(Value::Null);
    draft.as_object_mut().unwrap().remove("delegation");
    let drafted = h
        .call(
            MAIN,
            "draft_goal",
            json!({"request_key": "draft-g2", "expected_goal_version": 0, "draft": draft}),
        )
        .await;
    let goal = drafted["summary"]["goal"].as_str().unwrap().to_owned();
    h.call(
        MAIN,
        "submit_goal",
        json!({"goal": goal, "expected_goal_version": 1, "request_key": "submit-g2"}),
    )
    .await;
    let (status, approved) = h
        .http(
            Method::POST,
            &format!("{BASE}/goals/{goal}/versions/1/decision"),
            Some(&json!({"action": "approve", "request_key": "approve-g2"})),
            HUMAN,
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{approved}");
    approved["milestone_ids"]["local"]
        .as_str()
        .unwrap()
        .parse()
        .unwrap()
}

/// Supervised main moves a task under a delegation only when every goal the move touches has one: within G-1 it records the digest of G-1's grant, and into G-2, which has none, it is refused with a person's step.
#[tokio::test]
async fn supervised_main_moves_a_task_only_under_the_delegation_of_each_goal_it_touches() {
    let fake = FakeClaude::new("result");
    let mut h = delegation::bounded(&fake).await;
    let granted = delegation::digest(&h, 1).await;
    let task = h
        .create_task_for("frontend", "frontend", "Keep the cache")
        .await;
    let seen = h
        .call(
            MAIN,
            "get_adoption_preview",
            json!({"goal": "G-1", "milestone": "MS-1", "tasks": [task]}),
        )
        .await;
    let adopted = h
        .call(
            MAIN,
            "propose_replan",
            json!({
                "goal": "G-1", "expected_goal_version": 1, "milestone": "MS-1",
                "expected_plan_revision": seen["revision"], "name": "adopt-cache", "expected_version": 0,
                "request_key": "adopt-cache", "summary": "Adopt the cache", "reason": "It serves the goal.",
                "operations": [{"op": "adopt", "task": task}], "preview_digest": seen["digest"]
            }),
        )
        .await;
    assert_eq!(adopted["route"], "delegated", "{adopted}");
    let other = second_goal(&h).await;
    let actor = h
        .handle
        .agents()
        .actor_of(&main_worker(&h).await)
        .await
        .unwrap();
    let task: TaskId = task.parse().unwrap();
    let command = |to: MilestoneId, key: &'static str| TransferCommand {
        task,
        to,
        reason: "Its work belongs to the other milestone.",
        request_key: key,
        approval: Some("The user's words do not move it for supervised main."),
    };

    let refused = FoldError::from(
        h.handle
            .tasks
            .transfer_task(&actor, command(other, "into-g2"))
            .await
            .unwrap_err(),
    );
    assert_eq!(refused.code(), codes::HUMAN_REQUIRED);
    assert_eq!(
        refused.hint(),
        Some(
            "ask a person to move the task in Goals or with fld goal transfer, or to grant the goal's delegation"
        )
    );

    let moved = h
        .handle
        .tasks
        .transfer_task(&actor, command("MS-2".parse().unwrap(), "within-g1"))
        .await
        .unwrap();
    assert_eq!((moved.from.as_str(), moved.to.as_str()), ("MS-1", "MS-2"));
    assert_eq!(moved.by, MAIN);
    let stored: (String, Option<String>, Option<String>) = sqlx::query_as(
        "SELECT actor, approval, delegation_digest FROM milestone_task_moves WHERE kind = 'transfer'",
    )
    .fetch_one(h.handle.store.read())
    .await
    .unwrap();
    assert_eq!(stored, (MAIN.to_owned(), None, Some(granted)));
    h.stop().await;
}
