#![cfg(test)]

use axum::http::{Method, StatusCode};
use fold_store::testing::eventually;
use serde_json::{Value, json};

use crate::common::acceptance::{HUMAN, Harness, WAIT, body};
use crate::common::invariants::assert_consistent;
use crate::delegation_support::{
    BASE, MAIN, approve_and_grant, bounded, digest, first_plan, graph, outline, plan, read_plan,
    reasons, replan, revision, submit, task, terms,
};
use crate::supervised_main::connect_main;
use crate::workers_support::FakeClaude;

/// A child of T-2 that inherits its area and its need of T-1.
fn child(key: &str) -> Value {
    let mut child = task(key, "frontend");
    child["parent"] = json!("T-2");
    child["needs"] = json!(["T-1"]);
    child
}

async fn created(h: &Harness) -> usize {
    h.events()
        .await
        .iter()
        .filter(|e| e.kind == "task.created")
        .count()
}

async fn ready(h: &Harness) -> Vec<String> {
    h.call(MAIN, "get_ready_tasks", json!({})).await["tasks"]
        .as_array()
        .unwrap()
        .iter()
        .map(|task| task["id"].as_str().unwrap().to_owned())
        .collect()
}

/// The first plan and a split of an unstarted task are published by main under the person's delegation: no person approved either, and the decision names the granted terms.
#[tokio::test]
async fn acceptance_103_supervised_main_publishes_the_first_plan_and_a_split_under_the_delegation()
{
    let fake = FakeClaude::new("result");
    let h = bounded(&fake).await;
    let digest = digest(&h, 1).await;
    first_plan(&h).await;
    let view = read_plan(&h, "offline", 1).await;
    let summary = &view["summary"];
    assert_eq!(summary["route"], "delegated");
    assert_eq!(summary["kind"], "plan");
    assert_eq!(summary["criteria"], json!(["saved"]));
    assert_eq!(summary["decision"]["action"], "delegated");
    assert_eq!(summary["decision"]["actor"], MAIN);
    assert_eq!(summary["decision"]["delegation_digest"], digest);
    assert_eq!(view["escalations"], json!([]));
    assert_eq!(revision(&h).await, 1);

    let split = replan(
        "split-editor",
        1,
        json!([{"op": "split", "task": "T-2", "into": ["ui", "logic"]}]),
        json!([child("ui"), child("logic")]),
    );
    let answer = h.call(MAIN, "propose_replan", split).await;
    assert_eq!(answer["state"], "published", "{answer}");
    assert_eq!(answer["route"], "delegated");
    assert_eq!(answer["kind"], "amendment");
    assert_eq!(
        answer["tasks"],
        json!([{"key": "ui", "id": "T-4"}, {"key": "logic", "id": "T-5"}])
    );
    for id in ["T-4", "T-5"] {
        let child = h.call(MAIN, "get_task", json!({"id": id})).await;
        assert_eq!(child["labels"], json!(["frontend-work"]), "{child}");
        assert_eq!(child["needs"][0]["id"], "T-1", "{child}");
    }
    let source = h.call(MAIN, "get_task", json!({"id": "T-2"})).await;
    assert_ne!(source["status"], "done");
    let linked = source["checklists"][0]["items"].as_array().unwrap();
    assert_eq!(linked.len(), 2, "the source is a container: {source}");
    let ready = ready(&h).await;
    for id in ["T-2", "T-4", "T-5"] {
        assert!(!ready.contains(&id.to_owned()), "{id} waits: {ready:?}");
    }
    let view = read_plan(&h, "split-editor", 1).await;
    assert_eq!(view["summary"]["kind"], "amendment");
    assert_eq!(
        view["summary"]["operations"],
        json!([{"op": "split", "task": "T-2", "into": ["ui", "logic"]}])
    );
    assert_eq!(view["summary"]["route"], "delegated");
    assert_eq!(revision(&h).await, 2);

    let events = h.events().await;
    let decided: Vec<_> = events.iter().filter(|e| e.kind == "plan.decided").collect();
    assert_eq!(decided.len(), 2);
    for event in decided {
        assert_eq!(event.data["action"], "delegated");
        assert!(!event.actor.starts_with("human:"), "{}", event.actor);
    }
    let published: Vec<_> = events
        .iter()
        .filter(|e| e.kind == "milestone.plan_published")
        .map(|e| (e.data["kind"].clone(), e.data["route"].clone()))
        .collect();
    assert_eq!(
        published,
        [
            (json!("plan"), json!("delegated")),
            (json!("amendment"), json!("delegated"))
        ]
    );
    assert_consistent(&h.project).await;
}

/// Each change outside the terms waits for a person and creates no task, no edge and no ready work.
#[tokio::test]
async fn acceptance_103_each_out_of_bounds_change_waits_for_a_person_and_creates_no_work() {
    let fake = FakeClaude::new("result");
    let h = bounded(&fake).await;
    first_plan(&h).await;
    let before = graph(&h, MAIN).await;
    let ready_before = ready(&h).await;
    let tasks_before = created(&h).await;
    let mut no_area = task("outside", "frontend");
    no_area["labels"] = json!([]);
    let mut model = task("tuned", "frontend");
    model["model"] = json!("opus");
    let mut main_approves = task("self", "frontend");
    main_approves["labels"] = json!(["main"]);
    main_approves["main_approves"] = json!(true);
    let unreviewed = task("schema", "backend");
    let mut under_store = task("cache", "frontend");
    under_store["parent"] = json!("T-1");
    for (name, new, reason) in [
        ("outside-areas", no_area, "area_not_permitted"),
        ("new-model", model, "model_not_permitted"),
        (
            "self-approved",
            main_approves,
            "main_approves_not_permitted",
        ),
        ("unreviewed", unreviewed, "review_obligation_missing"),
        ("under-store", under_store, "parent_not_permitted"),
    ] {
        let key = new["key"].clone();
        let change = replan(
            name,
            1,
            json!([{"op": "add_prerequisite", "task": "T-3", "needs": key}]),
            json!([new]),
        );
        let mut dry = change.clone();
        dry["dry_run"] = json!(true);
        let preview = h.call(MAIN, "propose_replan", dry).await;
        assert_eq!(preview["ready"], true, "{name}: {preview}");
        assert_eq!(preview["route"], "human", "{name}: {preview}");
        let staged = h.call(MAIN, "propose_replan", change).await;
        assert_eq!(staged["state"], "awaiting_approval", "{name}: {staged}");
        assert_eq!(staged["route"], "human");
        assert!(
            reasons(&staged).contains(&reason.to_owned()),
            "{name}: {staged}"
        );
        let hints = staged["escalations"][0]["hint"].as_str().unwrap();
        assert!(
            hints.ends_with("a person decides the staged change in Plan reviews"),
            "{hints}"
        );
        let view = read_plan(&h, name, 1).await;
        assert!(
            view["escalations"]
                .as_array()
                .unwrap()
                .iter()
                .any(|e| e["reason"] == reason),
            "{name}: {view}"
        );
        assert!(view["summary"]["decision"].is_null());
    }
    let second = h
        .call(
            MAIN,
            "create_task_plan",
            plan("more", 1, json!([task("extra", "frontend")])),
        )
        .await;
    assert_eq!(second["state"], "awaiting_approval", "{second}");
    assert_eq!(reasons(&second), ["additional_plan"]);
    assert_eq!(graph(&h, MAIN).await, before);
    assert_eq!(ready(&h).await, ready_before);
    assert_eq!(created(&h).await, tasks_before);
    assert_eq!(revision(&h).await, 1);

    // Plan reviews mark each staged change that goes beyond the delegation; a plan outside the goal's work stays unmarked.
    let (status, pending) = h
        .http(
            Method::GET,
            &format!("{BASE}/main/plans?pending_only=true"),
            None,
            HUMAN,
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{pending}");
    let rows = pending["plans"].as_array().unwrap();
    assert!(
        rows.iter()
            .any(|row| row["name"] == "new-model" && row["beyond_delegation"] == true),
        "{pending}"
    );
    assert!(
        rows.iter()
            .all(|row| row["decision"].is_null() && row["beyond_delegation"].is_boolean()),
        "{pending}"
    );

    // A person decides the exact change; its operations apply with its tasks.
    let (status, decided) = h
        .http(
            Method::POST,
            &format!("{BASE}/main/plans/new-model/versions/1/decision"),
            Some(&json!({"action": "approve_and_publish", "expected_human": HUMAN})),
            HUMAN,
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{decided}");
    assert_eq!(decided["summary"]["route"], "human");
    assert_eq!(
        decided["summary"]["decision"]["action"],
        "approve_and_publish"
    );
    let new = decided["summary"]["decision"]["tasks"][0]["id"].clone();
    let api = h.call(MAIN, "get_task", json!({"id": "T-3"})).await;
    assert_eq!(api["needs"][0]["id"], new, "{api}");
    assert_eq!(revision(&h).await, 2);
    assert_consistent(&h.project).await;
}

/// Two changes on one base revision: the writer publishes one, the other is stale, and the winner's key returns the same mapping after a restart.
#[tokio::test]
async fn acceptance_103_two_changes_race_on_one_base_and_the_winner_replays_after_a_restart() {
    let fake = FakeClaude::new("result");
    let mut h = bounded(&fake).await;
    first_plan(&h).await;
    let order = replan(
        "order-api",
        1,
        json!([{"op": "order", "task": "T-3", "after": "T-1"}]),
        json!([]),
    );
    let split = replan(
        "split-editor",
        1,
        json!([{"op": "split", "task": "T-2", "into": ["ui", "logic"]}]),
        json!([child("ui"), child("logic")]),
    );
    let (one, two) = tokio::join!(
        h.call_raw(MAIN, "propose_replan", order.clone()),
        h.call_raw(MAIN, "propose_replan", split.clone()),
    );
    let outcomes = [(order, one), (split, two)];
    let winners: Vec<_> = outcomes
        .iter()
        .filter(|(_, result)| result.is_error == Some(false))
        .collect();
    assert_eq!(winners.len(), 1, "{outcomes:?}");
    let (input, result) = winners[0];
    let won = body(result);
    assert_eq!(won["state"], "published", "{won}");
    let (_, lost) = outcomes
        .iter()
        .find(|(_, result)| result.is_error == Some(true))
        .unwrap();
    assert_eq!(body(lost)["error"]["code"], "plan_version_stale");
    assert_eq!(revision(&h).await, 2);

    h.disconnect(MAIN).await;
    h.restart().await;
    eventually(WAIT, async || match fake.runs_of(MAIN).len() {
        2 => Ok(()),
        runs => Err(runs),
    })
    .await;
    connect_main(&mut h, &fake).await;
    let replayed = h.call(MAIN, "propose_replan", input.clone()).await;
    assert_eq!(replayed["state"], "published");
    assert_eq!(replayed["tasks"], won["tasks"]);
    assert_eq!(replayed["version"], won["version"]);
    let mut changed = input.clone();
    changed["reason"] = json!("Another reason.");
    let conflict = h.refused(MAIN, "propose_replan", changed).await;
    assert_eq!(conflict["code"], "plan_request_conflict", "{conflict}");
    assert_eq!(revision(&h).await, 2);
    assert_consistent(&h.project).await;
}

/// Personal main publishes inside the delegation alone, and beyond it only with the user's words.
#[tokio::test]
async fn acceptance_103_personal_main_needs_the_users_words_beyond_the_delegation() {
    let mut h = Harness::start().await;
    h.connect_tagged(MAIN, &["main"]).await;
    submit(&h, MAIN, 1, outline(terms())).await;
    approve_and_grant(&h, 1).await;
    first_plan(&h).await;
    let mut tuned = task("tuned", "frontend");
    tuned["model"] = json!("opus");
    let mut change = replan(
        "tuned",
        1,
        json!([{"op": "add_prerequisite", "task": "T-3", "needs": "tuned"}]),
        json!([tuned]),
    );
    let before = graph(&h, MAIN).await;
    let refused = h.refused(MAIN, "propose_replan", change.clone()).await;
    assert_eq!(refused["code"], "delegation_exceeded", "{refused}");
    assert_eq!(
        refused["hint"],
        "show the plan to the user and pass their words as approval, or ask for a new goal version"
    );
    assert_eq!(
        refused["details"]["escalations"],
        json!(["model_not_permitted"])
    );
    assert_eq!(graph(&h, MAIN).await, before);
    change["approval"] = json!("Yes, use opus for the tuned task.");
    let published = h.call(MAIN, "propose_replan", change).await;
    assert_eq!(published["state"], "published", "{published}");
    assert_eq!(published["route"], "terminal");
    assert_eq!(published["decision"]["action"], "terminal_consent");
    assert_eq!(revision(&h).await, 2);
    assert_consistent(&h.project).await;
}

/// The source of a delegated split is a container: it is Done by the container rule once its children are done, with no proposal of its own.
#[tokio::test]
async fn acceptance_103_a_split_source_completes_when_its_children_are_done() {
    let mut h = Harness::start().await;
    h.connect_tagged(MAIN, &["main"]).await;
    let mut wide = terms();
    wide["kinds"] = json!(["proposal", "no_proposal", "human"]);
    submit(&h, MAIN, 1, outline(wide)).await;
    approve_and_grant(&h, 1).await;
    let part = |key: &str| {
        let mut part = task(key, "frontend");
        part["kind"] = json!("no_proposal");
        part
    };
    let first = h
        .call(
            MAIN,
            "create_task_plan",
            plan("offline", 0, json!([part("store")])),
        )
        .await;
    assert_eq!(first["route"], "delegated", "{first}");
    let mut disk = part("disk");
    disk["parent"] = json!("T-1");
    let mut index = part("index");
    index["parent"] = json!("T-1");
    let split = replan(
        "split-store",
        1,
        json!([{"op": "split", "task": "T-1", "into": ["disk", "index"]}]),
        json!([disk, index]),
    );
    let answer = h.call(MAIN, "propose_replan", split).await;
    assert_eq!(answer["route"], "delegated", "{answer}");
    let status =
        async |id: &str| h.call(MAIN, "get_task", json!({"id": id})).await["status"].clone();
    let finish = async |id: &str| {
        h.call("frontend", "claim_task", json!({"id": id})).await;
        h.call(
            "frontend",
            "report_task",
            json!({"id": id, "note": "Done."}),
        )
        .await;
        h.call(MAIN, "complete_task", json!({"id": id})).await;
    };
    finish("T-2").await;
    assert_ne!(status("T-1").await, "done");
    finish("T-3").await;
    assert_eq!(status("T-1").await, "done");
    assert_consistent(&h.project).await;
}
