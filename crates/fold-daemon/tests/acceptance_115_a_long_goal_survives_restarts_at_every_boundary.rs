#![cfg(test)]

use std::path::Path;

use axum::http::{Method, StatusCode};
use fold_store::testing::eventually;
use serde_json::{Value, json};

use crate::common::acceptance::{HUMAN, Harness, StoredEvent, WAIT};
use crate::common::invariants::assert_consistent;

const MAIN: &str = "main";
const GOAL: &str = "/api/v1/projects/demo/goals/G-1";

/// The proposal check and the integration check each wait until the test creates their gate file, so a restart lands while they run.
fn checks(gates: &Path) -> String {
    let (proposal, integration) = (gates.join("proposal"), gates.join("integration"));
    format!(
        r#"
[[check]]
name = "store-written"
run = "while [ ! -e '{}' ]; do sleep 0.05; done; test -s store.txt"

[[check]]
name = "store-ready"
stage = "integration"
run = "while [ ! -e '{}' ]; do sleep 0.05; done; grep -qx Stored store.txt"
"#,
        proposal.display(),
        integration.display()
    )
}

/// `store` (MS-1) is proven by an integration check; `sync` (MS-2) needs it and is proven by a person.
fn outline() -> Value {
    json!({
        "outcome": "Store an edit offline and confirm its sync.", "rationale": "Work through outages.",
        "constraints": [], "exclusions": [],
        "criteria": [
            {"key": "stored", "required": true, "proof": "check", "expect": "The store file reads Stored", "target": "store"},
            {"key": "synced", "required": true, "proof": "human", "expect": "A person sees the edit on the server", "target": "sync"}
        ],
        "milestones": [
            {"key": "store", "outcome": "Store offline", "criteria": ["stored"], "needs": []},
            {"key": "sync", "outcome": "Sync on reconnect", "criteria": ["synced"], "needs": ["store"]}
        ]
    })
}

fn plan(name: &str, milestone: &str, tasks: Value) -> Value {
    json!({
        "candidate": {
            "name": name, "summary": format!("Build {name}"), "request_key": name, "expected_version": 0,
            "approval": "Proceed with this milestone plan.",
            "scope": {"goal": "G-1", "goal_version": 1, "milestone": milestone, "expected_plan_revision": 0}
        },
        "tasks": tasks
    })
}

async fn progress(h: &Harness) -> Value {
    h.call(MAIN, "get_goal_progress", json!({"goal": "G-1"}))
        .await
}

/// A restart of the daemon, after which the user's main agent opens a new session, as a resumed `fld claude` does.
async fn restart(h: &mut Harness) {
    h.restart().await;
    h.connect_tagged(MAIN, &["main"]).await;
}

async fn until_proposal(h: &Harness, proposal: &str, state: &str) -> Value {
    eventually(WAIT, async || {
        let view = h
            .call("review", "get_proposal", json!({"id": proposal}))
            .await;
        if view["state"] == state {
            Ok(view)
        } else {
            Err(view)
        }
    })
    .await
}

/// The check runs of T-1 of `stage`, as (run, state), in the order they started.
async fn runs(h: &Harness, stage: &str) -> Vec<(String, String)> {
    let runs = h
        .call(MAIN, "list_check_runs", json!({"task": "T-1"}))
        .await;
    let mut runs: Vec<(String, String)> = runs["runs"]
        .as_array()
        .unwrap()
        .iter()
        .filter(|run| run["stage"] == stage)
        .map(|run| {
            (
                run["run"].as_str().unwrap().to_owned(),
                run["state"].as_str().unwrap().to_owned(),
            )
        })
        .collect();
    runs.sort_by_key(|(run, _)| run[3..].parse::<u32>().unwrap());
    runs
}

fn count(events: &[StoredEvent], kind: &str) -> usize {
    events.iter().filter(|event| event.kind == kind).count()
}

/// One approved goal of two dependent milestones, interrupted by a daemon restart at each boundary of its work: while the proposal's checks run, after the review verdict, while the integration's check runs, and between two main sessions that hand the goal over. The same goal version ends achieved on evidence that names the work that proved it, and each retry after a restart gives back the stored result: one integration, one completion per task, one task per plan entry, one verification per milestone and one achievement.
#[tokio::test]
async fn acceptance_115_a_long_goal_survives_restarts_at_every_boundary() {
    let gates = tempfile::TempDir::new().unwrap();
    let mut h =
        Harness::start_with_main_files(&[("fold-checks.toml", &checks(gates.path()))]).await;
    h.connect_tagged(MAIN, &["main"]).await;
    h.call(
        MAIN,
        "draft_goal",
        json!({"request_key": "draft-1", "expected_goal_version": 0, "draft": outline()}),
    )
    .await;
    h.call(
        MAIN,
        "submit_goal",
        json!({"goal": "G-1", "expected_goal_version": 1, "request_key": "submit-1"}),
    )
    .await;
    let (status, decided) = h
        .http(
            Method::POST,
            &format!("{GOAL}/versions/1/decision"),
            Some(&json!({"action": "approve", "request_key": "approve-1"})),
            HUMAN,
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{decided}");
    let store = json!([{
        "key": "store", "title": "Store the edit", "description": "Write the store file.",
        "labels": Harness::work_labels_of("frontend")
    }]);
    let published = h
        .call(MAIN, "create_task_plan", plan("store", "MS-1", store))
        .await;
    assert_eq!(published["tasks"], json!([{"key": "store", "id": "T-1"}]));

    // The check boundary: the daemon stops while the proposal's checks run. The run ends as stopped with no result, the worker is told to ask again, and its second request opens the one proposal.
    let work = h.start_work("frontend", "T-1").await;
    work.write(&[("store.txt", "Stored\n")]);
    let recorded = h
        .call(
            "frontend",
            "record_changes",
            json!({"ws": work.workspace, "message": "Store the edit"}),
        )
        .await;
    assert!(recorded["changeset"].is_string(), "{recorded}");
    let request = json!({"intent": "Make the change the task asks for.", "task": "T-1", "title": "Store the edit", "evidence": "The store file reads Stored."});
    let checking = h.call("frontend", "create_proposal", request.clone()).await;
    assert_eq!(checking["checks"], "running", "{checking}");
    restart(&mut h).await;
    let stopped = runs(&h, "proposal").await;
    assert_eq!(stopped, [("cr-1".to_owned(), "stopped".to_owned())]);
    let task = h.call(MAIN, "get_task", json!({"id": "T-1"})).await;
    assert_eq!(task["proposal"], Value::Null, "{task}");
    std::fs::write(gates.path().join("proposal"), "").unwrap();
    let checking = h.call("frontend", "create_proposal", request).await;
    assert_eq!(checking["checks"], "running", "{checking}");
    let proposal = eventually(WAIT, async || {
        let task = h.call(MAIN, "get_task", json!({"id": "T-1"})).await;
        match task["proposal"]["id"].as_str() {
            Some(id) => Ok(id.to_owned()),
            None => Err(task),
        }
    })
    .await;
    assert_eq!(proposal, "P-1");
    assert_eq!(
        runs(&h, "proposal").await,
        [
            ("cr-1".to_owned(), "stopped".to_owned()),
            ("cr-2".to_owned(), "passed".to_owned())
        ]
    );

    // The review boundary: the verdict is stored before the restart and counts after it.
    h.give_review("review", &proposal).await;
    h.approve(&proposal).await;
    restart(&mut h).await;
    let reviewed = h
        .call("review", "get_proposal", json!({"id": proposal}))
        .await;
    assert_eq!(reviewed["state"], "open", "{reviewed}");

    // The integration boundary: the daemon stops while the integration's check runs on the merged tree. That run ends as stopped, main stays where it was and nothing completes; the restarted daemon runs the queued integration again by itself, and the proposal integrates once.
    let before = h.head().await;
    h.call(
        "review",
        "integrate_proposal",
        json!({"id": proposal, "expected_version": 1}),
    )
    .await;
    eventually(WAIT, async || {
        let running = runs(&h, "integration").await;
        if running.iter().any(|(_, state)| state == "running") {
            Ok(())
        } else {
            Err(running)
        }
    })
    .await;
    restart(&mut h).await;
    let again = eventually(WAIT, async || {
        let runs = runs(&h, "integration").await;
        match runs.as_slice() {
            [(_, first), (_, second)] if first == "stopped" && second == "running" => Ok(runs),
            _ => Err(runs),
        }
    })
    .await;
    assert_eq!(again.len(), 2, "{again:?}");
    assert_eq!(h.head().await.number, before.number);
    assert_eq!(h.completions("T-1").await, 0);
    assert_eq!(
        h.call("review", "get_proposal", json!({"id": proposal}))
            .await["state"],
        "open"
    );
    std::fs::write(gates.path().join("integration"), "").unwrap();
    let integrated = until_proposal(&h, &proposal, "integrated").await;
    assert_eq!(integrated["state"], "integrated");
    assert_eq!(h.completions("T-1").await, 1);
    let integration: Vec<_> = runs(&h, "integration")
        .await
        .into_iter()
        .filter(|(_, state)| state == "passed")
        .collect();
    assert_eq!(integration.len(), 1, "{integration:?}");
    let head = h.head().await;
    assert_ne!(head.number, before.number);

    let inspected = progress(&h).await;
    let link = json!({
        "goal": "G-1", "key": "stored", "expected_goal_version": 1, "request_key": "stored-check",
        "expected_scope": inspected["criteria"][0]["scope"], "task": "T-1", "check": integration[0].0,
        "note": "The store-ready check read Stored from the merged store file."
    });
    let linked = h.call(MAIN, "link_goal_evidence", link.clone()).await;
    assert_eq!(linked["milestones"][0]["state"], "verified", "{linked}");
    assert_eq!(linked["milestones"][1]["state"], "needs_plan");

    // The handoff boundary: the main session ends; the next one reads the goal from fold and goes on, and a retried write gives back what is stored.
    restart(&mut h).await;
    assert_eq!(h.call(MAIN, "link_goal_evidence", link).await, linked);
    let resumed = progress(&h).await;
    assert_eq!(resumed["milestones"][1]["state"], "needs_plan", "{resumed}");
    let sync = plan(
        "sync",
        "MS-2",
        json!([{"key": "confirm", "kind": "human", "title": "Confirm the sync", "description": "See the edit on the server."}]),
    );
    let published = h.call(MAIN, "create_task_plan", sync.clone()).await;
    assert_eq!(published["tasks"], json!([{"key": "confirm", "id": "T-2"}]));
    restart(&mut h).await;
    assert_eq!(
        h.call(MAIN, "create_task_plan", sync).await["tasks"],
        published["tasks"]
    );
    h.call(MAIN, "complete_task", json!({"id": "T-2"})).await;

    // A person's attestation of the last criterion ends the goal; its retry after a restart changes nothing.
    let waiting = progress(&h).await;
    let attestation = json!({
        "expected_goal_version": 1, "expected_human": HUMAN, "request_key": "synced",
        "expected_scope": waiting["criteria"][1]["scope"], "revision": head.number.to_string(), "passed": true,
        "note": "I saw the offline edit on the server once."
    });
    let (status, achieved) = h
        .http(
            Method::POST,
            &format!("{GOAL}/criteria/synced/evidence"),
            Some(&attestation),
            HUMAN,
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{achieved}");
    assert_eq!(achieved["health"], "verified", "{achieved}");
    restart(&mut h).await;
    let (status, retry) = h
        .http(
            Method::POST,
            &format!("{GOAL}/criteria/synced/evidence"),
            Some(&attestation),
            HUMAN,
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{retry}");
    assert_eq!(retry, achieved);
    let proof = &achieved["criteria"][0]["history"][0];
    assert_eq!(
        (&proof["task"], &proof["actor"]),
        (&json!("T-1"), &json!(MAIN))
    );

    let events = h.events().await;
    for (kind, expected) in [
        ("proposal.integrated", 1),
        ("milestone.verified", 2),
        ("goal.achieved", 1),
        ("milestone.plan_published", 2),
    ] {
        assert_eq!(count(&events, kind), expected, "{kind}");
    }
    assert_eq!(h.completions("T-2").await, 1);
    let graph = h
        .call(MAIN, "get_task_graph", json!({"include_done": true}))
        .await;
    assert_eq!(graph["tasks"].as_array().unwrap().len(), 2, "{graph}");
    assert_consistent(&h.project).await;
    h.stop().await;
}
