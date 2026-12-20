#![cfg(test)]

use axum::http::{Method, StatusCode};
use serde_json::{Value, json};

use crate::common::acceptance::{Harness, SLUG};

async fn decide(harness: &Harness, entry: &str, body: Value) -> (StatusCode, Value) {
    harness
        .socket(
            Method::POST,
            &format!("/api/v1/projects/{SLUG}/knowledge/{entry}/decision"),
            Some(&body),
        )
        .await
}

fn agent(name: &str) -> fold_core::Actor {
    let worker = fold_core::WorkerName::parse(name).unwrap();
    fold_core::Actor::Agent(fold_core::AgentActor {
        agent: worker.agent(),
        worker,
        tags: Vec::new(),
    })
}

fn ids(found: &Value) -> Vec<String> {
    found["entries"]
        .as_array()
        .unwrap()
        .iter()
        .map(|entry| entry["id"].as_str().unwrap().to_owned())
        .collect()
}

/// Acceptance 112: a person turns knowledge on, and agents record what their work taught them with its source, scope and revision, and propose a project rule. A search finds both beside the matching task decisions, and the proposed rule is no rule until a person verifies it; no agent can decide it. A newer observation corrects an older unverified one, a person supersedes a verified rule with its replacement, and every entry keeps its origin and history through a daemon restart.
#[tokio::test]
async fn acceptance_112_knowledge_is_reusable_and_correctable() {
    let mut harness = Harness::start().await;
    let (status, on) = harness
        .socket(
            Method::PUT,
            &format!("/api/v1/projects/{SLUG}/knowledge-switch"),
            Some(&json!({"enabled": true})),
        )
        .await;
    assert_eq!(
        status,
        StatusCode::OK,
        "a person turns knowledge on first: {on}"
    );
    let task = harness.create_task("backend", "Add the orders table").await;
    let work = harness.start_work("backend", &task).await;
    work.write(&[("db/orders.sql", "CREATE TABLE orders (id INTEGER);\n")]);
    let proposal = harness
        .propose("backend", &work, "Add the orders table")
        .await;
    harness.give_review("review", &proposal).await;
    let reviewed = harness
        .call(
            "review",
            "submit_review",
            json!({"id": proposal, "version": 1, "verdict": "request_changes", "body": "Name the migration.", "comments": [
                {"path": "db/orders.sql", "start_line": 1, "end_line": 1, "side": "new", "body": "Name migrations by their table."},
            ]}),
        )
        .await;
    let comment = reviewed["comments"][0].as_str().unwrap().to_owned();

    let observed = harness
        .call(
            "backend",
            "record_observation",
            json!({"title": "Migrations run before the seed", "body": "The seed reads the orders table, so run the migrations first.", "task": task, "evidence": "the seed failed on a fresh database"}),
        )
        .await;
    assert_eq!(observed, json!({"id": "K-1", "status": "unverified"}));
    let proposed = harness
        .call(
            "review",
            "propose_project_rule",
            json!({"title": "Name every migration by its table", "body": "Reviews keep asking for it.", "proposal": proposal, "comment": comment}),
        )
        .await;
    assert_eq!(proposed["id"], "K-2");
    assert_eq!(proposed["rule"], false);
    assert!(proposed["hint"].as_str().unwrap().contains("no rule"));

    let found = harness
        .call(
            "frontend",
            "search_knowledge",
            json!({"query": "migration"}),
        )
        .await;
    assert_eq!(ids(&found), ["K-2", "K-1"]);
    let rule = &found["entries"][0];
    assert_eq!(rule["kind"], "rule");
    assert_eq!(rule["status"], "unverified");
    assert_eq!(rule["rule"], false, "a proposed rule binds nobody");
    assert_eq!(rule["scope"], "project");
    assert_eq!(rule["revision"], "r1");
    assert_eq!(
        rule["sources"],
        json!({"proposal": proposal, "comment": comment})
    );
    assert_eq!(found["entries"][1]["sources"], json!({"task": task}));
    assert_eq!(
        found["entries"][1]["evidence"],
        "the seed failed on a fresh database"
    );

    let refused = harness
        .handle
        .tasks
        .decide_knowledge(
            &agent("frontend"),
            "K-2".parse().unwrap(),
            fold_core::tasks::knowledge::KnowledgeAction::Verify,
            None,
            None,
        )
        .await
        .unwrap_err();
    let fold_daemon::services::tasks::TaskError::Fold(refused) = refused else {
        panic!("{refused:?}");
    };
    assert_eq!(refused.code(), "human_required");

    let (status, verified) = decide(&harness, "K-2", json!({"action": "verify"})).await;
    assert_eq!(status, StatusCode::OK, "{verified}");
    assert_eq!(verified["status"], "verified");
    assert_eq!(verified["rule"], true);
    assert_eq!(verified["decisions"][0]["decided_by"], "human:ana");
    let rules = harness
        .call("backend", "search_knowledge", json!({"kind": "rule"}))
        .await;
    assert_eq!(rules["entries"][0]["rule"], true);

    let corrected = harness
        .call(
            "backend",
            "record_observation",
            json!({"title": "Migrations run before the seed and the fixtures", "body": "The fixtures read the orders table too.", "task": task, "supersedes": "K-1"}),
        )
        .await;
    assert_eq!(corrected["id"], "K-3");
    let refused = harness
        .refused(
            "backend",
            "record_observation",
            json!({"title": "No rule", "body": "Drop it.", "task": task, "supersedes": "K-2"}),
        )
        .await;
    assert_eq!(refused["code"], "human_required");
    assert!(refused["hint"].as_str().unwrap().contains("ask a person"));

    let held = harness
        .call("frontend", "search_knowledge", json!({"query": "seed"}))
        .await;
    assert_eq!(ids(&held), ["K-3"], "the superseded entry no longer holds");
    assert_eq!(held["entries"][0]["supersedes"], json!(["K-1"]));
    let all = harness
        .call(
            "frontend",
            "search_knowledge",
            json!({"query": "seed", "include_ended": true}),
        )
        .await;
    assert_eq!(ids(&all), ["K-3", "K-1"]);
    assert_eq!(all["entries"][1]["status"], "superseded");
    assert_eq!(all["entries"][1]["superseded_by"], "K-3");

    harness
        .call(
            "review",
            "propose_project_rule",
            json!({"title": "Name every migration by its table and date", "body": "Two migrations of one table collided.", "proposal": proposal}),
        )
        .await;
    let (status, superseded) = decide(
        &harness,
        "K-2",
        json!({"action": "supersede", "superseded_by": "K-4", "reason": "The date keeps the names apart."}),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{superseded}");
    assert_eq!(superseded["status"], "superseded");
    assert_eq!(superseded["rule"], false);
    let (status, closed) = decide(&harness, "K-2", json!({"action": "verify"})).await;
    assert_eq!(status, StatusCode::CONFLICT, "{closed}");
    assert_eq!(closed["error"]["code"], "knowledge_closed");

    let before = harness
        .socket(
            Method::GET,
            &format!("/api/v1/projects/{SLUG}/knowledge"),
            None,
        )
        .await
        .1;
    harness.restart().await;
    let (status, after) = harness
        .socket(
            Method::GET,
            &format!("/api/v1/projects/{SLUG}/knowledge"),
            None,
        )
        .await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(
        after, before,
        "the entries and their history outlive a restart"
    );
    let entries = after["entries"].as_array().unwrap();
    assert_eq!(entries.len(), 4);
    let old_rule = entries.iter().find(|entry| entry["id"] == "K-2").unwrap();
    let actions: Vec<&str> = old_rule["decisions"]
        .as_array()
        .unwrap()
        .iter()
        .map(|decision| decision["action"].as_str().unwrap())
        .collect();
    assert_eq!(actions, ["verify", "supersede"]);
    assert_eq!(old_rule["decisions"][1]["superseded_by"], "K-4");
    assert_eq!(old_rule["recorded_by"], "review");
    let kinds: Vec<String> = harness
        .events()
        .await
        .into_iter()
        .filter(|event| event.kind.starts_with("knowledge."))
        .map(|event| event.kind)
        .collect();
    assert_eq!(
        kinds,
        [
            "knowledge.switched",
            "knowledge.recorded",
            "knowledge.recorded",
            "knowledge.decided",
            "knowledge.recorded",
            "knowledge.decided",
            "knowledge.recorded",
            "knowledge.decided",
        ]
    );
}
