#![cfg(test)]

use axum::http::{Method, StatusCode};
use serde_json::{Value, json};

use crate::common::acceptance::{HUMAN, Harness};
use crate::common::invariants::assert_consistent;
use crate::delegation_support::{self as delegation, BASE, GOAL, MAIN, reasons};
use crate::workers_support::FakeClaude;

/// The words the user said in main's conversation.
const WORDS: &str = "Yes, that work belongs to this goal.";

/// `get_adoption_preview` of exactly `tasks` for `milestone` of G-1.
async fn preview(h: &Harness, milestone: &str, tasks: &[&str]) -> Value {
    h.call(
        MAIN,
        "get_adoption_preview",
        json!({"goal": "G-1", "milestone": milestone, "tasks": tasks}),
    )
    .await
}

/// Main's adoption of `tasks` into `milestone` as `seen` showed them, with `extra` fields such as `approval`.
fn adoption(name: &str, milestone: &str, tasks: &[&str], seen: &Value, extra: Value) -> Value {
    let operations: Vec<Value> = tasks
        .iter()
        .map(|task| json!({"op": "adopt", "task": task}))
        .collect();
    let mut input = json!({
        "goal": "G-1", "expected_goal_version": 1, "milestone": milestone,
        "expected_plan_revision": seen["revision"], "name": name, "expected_version": 0,
        "request_key": name, "summary": format!("Adopt {}", tasks.join(", ")),
        "reason": "This work already serves the goal.", "operations": operations,
        "preview_digest": seen["digest"]
    });
    for (key, value) in extra.as_object().unwrap() {
        input[key] = value.clone();
    }
    input
}

/// Main's move of `task` to `milestone`, with `extra` fields such as `approval`.
fn transfer(task: &str, milestone: &str, key: &str, extra: Value) -> Value {
    let mut input = json!({
        "task": task, "milestone": milestone, "reason": "Its work belongs to the other milestone.",
        "request_key": key
    });
    for (key, value) in extra.as_object().unwrap() {
        input[key] = value.clone();
    }
    input
}

/// The milestone that owns `task` now and who made its newest record, as main reads them.
async fn owner(h: &Harness, task: &str) -> (Value, Value, Value) {
    let ownership = h
        .call(MAIN, "get_task_ownership", json!({"task": task}))
        .await;
    let newest = ownership["records"].as_array().unwrap().last().unwrap();
    (
        ownership["milestone"].clone(),
        newest["kind"].clone(),
        newest["by"].clone(),
    )
}

/// A person pauses or resumes G-1 in Goals.
async fn control(h: &Harness, action: &str) {
    let (status, body) = h
        .http(
            Method::POST,
            &format!("{GOAL}/{action}"),
            Some(&json!({"request_key": format!("{action}-1"), "reason": "Wait for the storage review."})),
            HUMAN,
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{body}");
}

/// Supervised main adopts tasks into a milestone and moves a task between milestones itself while the goal's granted delegation holds, whatever operations its terms name; a paused goal stages its adoption for a person and refuses its move, and once the delegation is withdrawn its adoption waits for a person and its move names a person's step. A lead still asks main.
#[tokio::test]
async fn acceptance_117_supervised_main_adopts_and_moves_under_the_goals_delegation() {
    let fake = FakeClaude::new("result");
    let mut h = delegation::bounded(&fake).await;
    let cache = h
        .create_task_for("frontend", "frontend", "Keep the cache")
        .await;
    let queue = h
        .create_task_for("frontend", "frontend", "Queue the edits")
        .await;
    let banner = h
        .create_task_for("frontend", "frontend", "Show the offline banner")
        .await;

    // The adoption needs the preview it adopts by.
    let seen = preview(&h, "MS-1", &[&cache]).await;
    assert_eq!(seen["revision"], 0, "{seen}");
    let mut blind = adoption("adopt-cache", "MS-1", &[&cache], &seen, json!({}));
    blind.as_object_mut().unwrap().remove("preview_digest");
    let refused = h.refused(MAIN, "propose_replan", blind).await;
    assert_eq!(refused["code"], "invalid_request", "{refused}");
    assert_eq!(refused["details"]["reason"], "preview_required");
    assert_eq!(
        refused["hint"],
        "call get_adoption_preview with exactly these tasks and pass its digest as preview_digest"
    );

    // Under the granted delegation main adopts at once; the decision names main and the delegation.
    let adopted = h
        .call(
            MAIN,
            "propose_replan",
            adoption("adopt-cache", "MS-1", &[&cache], &seen, json!({})),
        )
        .await;
    assert_eq!(adopted["state"], "published", "{adopted}");
    assert_eq!(adopted["kind"], "adoption");
    assert_eq!(adopted["route"], "delegated");
    assert_eq!(adopted["decision"]["action"], "delegated");
    assert_eq!(adopted["decision"]["actor"], MAIN);
    assert_eq!(adopted["tasks"], json!([{"key": cache, "id": cache}]));
    assert_eq!(
        owner(&h, &cache).await,
        (json!("MS-1"), json!("adoption"), Value::Null)
    );
    let progress = h
        .call(MAIN, "get_goal_progress", json!({"goal": "G-1"}))
        .await;
    assert_eq!(
        progress["delegation"]["usage"]["revisions"], 0,
        "an adoption uses no revision of the terms: {progress}"
    );

    // Main moves the adopted task to the next milestone of the goal itself.
    let moved = h
        .call(
            MAIN,
            "transfer_task",
            transfer(&cache, "MS-2", "move-cache", json!({})),
        )
        .await;
    assert_eq!(
        (&moved["from"], &moved["to"], &moved["by"]),
        (&json!("MS-1"), &json!("MS-2"), &json!(MAIN)),
        "{moved}"
    );
    assert_eq!(
        owner(&h, &cache).await,
        (json!("MS-2"), json!("transfer"), json!(MAIN))
    );
    let events = h.events().await;
    let route = events
        .iter()
        .rev()
        .find(|event| event.kind == "milestone.task_transferred")
        .map(|event| event.data["route"].clone());
    assert_eq!(route, Some(json!("delegated")));

    // A lead still asks main.
    let lead = h
        .refused(
            "frontend",
            "transfer_task",
            transfer(&cache, "MS-1", "lead-move", json!({})),
        )
        .await;
    assert_eq!(lead["code"], "human_required", "{lead}");
    assert_eq!(
        lead["hint"],
        "call send_message to ask the main agent to ask a person in Goals"
    );

    // While a person paused the goal, main's adoption waits for a person and its move is refused.
    control(&h, "pause").await;
    let seen = preview(&h, "MS-1", &[&banner]).await;
    let staged = h
        .call(
            MAIN,
            "propose_replan",
            adoption("adopt-banner", "MS-1", &[&banner], &seen, json!({})),
        )
        .await;
    assert_eq!(staged["state"], "awaiting_approval", "{staged}");
    assert_eq!(staged["route"], "human");
    assert_eq!(reasons(&staged), ["goal_paused"]);
    assert_eq!(
        staged["escalations"][0]["hint"],
        "a person paused the goal, so its delegation publishes nothing; a person decides the staged change in Plan reviews"
    );
    let paused = h
        .refused(
            MAIN,
            "transfer_task",
            transfer(&cache, "MS-1", "move-paused", json!({})),
        )
        .await;
    assert_eq!(paused["code"], "goal_paused", "{paused}");
    assert_eq!(
        paused["hint"],
        "ask a person to move the task in Goals or with fld goal transfer, or to resume the goal"
    );
    control(&h, "resume").await;

    // Once a person withdraws the delegation, main's adoption waits for a person, the user's words do not stand in for it, and its move names a person's step.
    delegation::revoke(&h, 1).await;
    let seen = preview(&h, "MS-1", &[&queue]).await;
    let waiting = h
        .call(
            MAIN,
            "propose_replan",
            adoption(
                "adopt-queue-later",
                "MS-1",
                &[&queue],
                &seen,
                json!({"approval": WORDS}),
            ),
        )
        .await;
    assert_eq!(waiting["state"], "awaiting_approval", "{waiting}");
    assert_eq!(waiting["route"], "human");
    let ended = h
        .refused(
            MAIN,
            "transfer_task",
            transfer(&cache, "MS-1", "move-ended", json!({"approval": WORDS})),
        )
        .await;
    assert_eq!(ended["code"], "human_required", "{ended}");
    assert_eq!(
        ended["hint"],
        "ask a person to move the task in Goals or with fld goal transfer, or to grant the goal's delegation"
    );
    let (status, decided) = h
        .http(
            Method::POST,
            &format!("{BASE}/main/plans/adopt-queue-later/versions/1/decision"),
            Some(&json!({"action": "approve_and_publish", "expected_human": HUMAN})),
            HUMAN,
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{decided}");
    assert_eq!(decided["summary"]["decision"]["actor"], "human:ana");
    assert_eq!(
        owner(&h, &queue).await,
        (json!("MS-1"), json!("adoption"), Value::Null)
    );
    assert_consistent(&h.project).await;
    h.stop().await;
}

/// The user's personal main adopts and moves tasks with the user's words, which fold records with the change; without them its adoption waits for a person and its move is refused with the step to ask the user. A stale preview is refused with main's step, and a task no milestone owns is adopted rather than moved.
#[tokio::test]
async fn acceptance_117_personal_main_adopts_and_moves_with_the_users_words() {
    let mut h = Harness::start().await;
    h.connect_tagged(MAIN, &["main"]).await;
    let export = h.create_task("frontend", "Write the export").await;
    let import = h.create_task("frontend", "Write the import").await;
    let report = h.create_task("frontend", "Write the report").await;
    let mut outline = delegation::outline(Value::Null);
    outline.as_object_mut().unwrap().remove("delegation");
    delegation::submit(&h, MAIN, 1, outline).await;
    delegation::approve(&h, 1).await;

    let seen = preview(&h, "MS-1", &[&export]).await;
    let adopted = h
        .call(
            MAIN,
            "propose_replan",
            adoption(
                "adopt-export",
                "MS-1",
                &[&export],
                &seen,
                json!({"approval": WORDS}),
            ),
        )
        .await;
    assert_eq!(adopted["state"], "published", "{adopted}");
    assert_eq!(adopted["route"], "terminal");
    assert_eq!(adopted["decision"]["action"], "terminal_consent");
    assert_eq!(adopted["decision"]["actor"], MAIN);
    assert_eq!(adopted["decision"]["reason"], WORDS);
    assert_eq!(
        owner(&h, &export).await,
        (json!("MS-1"), json!("adoption"), Value::Null)
    );

    // A task that changed after its preview is refused with main's step.
    let stale = preview(&h, "MS-1", &[&report]).await;
    h.call("frontend", "claim_task", json!({"id": report}))
        .await;
    let refused = h
        .refused(
            MAIN,
            "propose_replan",
            adoption(
                "adopt-report",
                "MS-1",
                &[&report],
                &stale,
                json!({"approval": WORDS}),
            ),
        )
        .await;
    assert_eq!(refused["code"], "adoption_conflict", "{refused}");
    assert_eq!(refused["details"]["reason"], "preview_changed");
    assert_eq!(refused["hint"], "call get_adoption_preview again");

    // Without the user's words the adoption waits for a person.
    let seen = preview(&h, "MS-2", &[&import]).await;
    let staged = h
        .call(
            MAIN,
            "propose_replan",
            adoption("adopt-import", "MS-2", &[&import], &seen, json!({})),
        )
        .await;
    assert_eq!(staged["state"], "awaiting_approval", "{staged}");
    assert_eq!(staged["route"], "human");

    // A move needs the user's words for it, and a task no milestone owns is adopted instead.
    let asked = h
        .refused(
            MAIN,
            "transfer_task",
            transfer(&export, "MS-2", "move-export", json!({})),
        )
        .await;
    assert_eq!(asked["code"], "invalid_request", "{asked}");
    assert_eq!(asked["details"]["reason"], "approval_required");
    assert_eq!(
        asked["hint"],
        "show the move to the user and pass their words as approval"
    );
    let unowned = h
        .refused(
            MAIN,
            "transfer_task",
            transfer(&import, "MS-1", "move-import", json!({"approval": WORDS})),
        )
        .await;
    assert_eq!(unowned["details"]["reason"], "not_owned", "{unowned}");
    assert_eq!(
        unowned["hint"],
        "adopt the task instead: call get_adoption_preview, then propose_replan with only adopt operations"
    );
    let moved = h
        .call(
            MAIN,
            "transfer_task",
            transfer(&export, "MS-2", "move-export", json!({"approval": WORDS})),
        )
        .await;
    assert_eq!(moved["by"], MAIN, "{moved}");
    let again = h
        .call(
            MAIN,
            "transfer_task",
            transfer(&export, "MS-2", "move-export", json!({"approval": WORDS})),
        )
        .await;
    assert_eq!(again, moved, "a retry gives the same move");
    assert_eq!(
        owner(&h, &export).await,
        (json!("MS-2"), json!("transfer"), json!(MAIN))
    );
    let (approval, digest): (Option<String>, Option<String>) = sqlx::query_as(
        "SELECT approval, delegation_digest FROM milestone_task_moves WHERE kind = 'transfer'",
    )
    .fetch_one(h.handle.store.read())
    .await
    .unwrap();
    assert_eq!((approval.as_deref(), digest), (Some(WORDS), None));
    let events = h.events().await;
    let route = events
        .iter()
        .rev()
        .find(|event| event.kind == "milestone.task_transferred")
        .map(|event| event.data["route"].clone());
    assert_eq!(route, Some(json!("terminal")));
    assert_consistent(&h.project).await;
    h.stop().await;
}
