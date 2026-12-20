#![cfg(test)]

use std::time::Duration;

use axum::http::{Method, StatusCode};
use fold_core::{AgentName, WorkerState};
use fold_store::agents::WorkerProcessRow;
use fold_store::testing::eventually;
use serde_json::{Value, json};

use crate::common::acceptance::{HUMAN, Harness, SLUG, WAIT};
use crate::common::invariants::assert_consistent;
use crate::workers_support::FakeClaude;

const MAIN: &str = "frontend";
const LEAD: &str = "web-lead";
const REVIEW_LEAD: &str = "review-lead";

async fn worker(h: &Harness, agent: &str) -> WorkerProcessRow {
    h.handle
        .agents()
        .get_worker(&AgentName::parse(agent).unwrap())
        .await
        .unwrap()
}

/// Waits until `agent` has ended at least `turns` turns and waits for the next one, or fold stopped it.
async fn settled(h: &Harness, agent: &str, turns: u64) -> WorkerProcessRow {
    eventually(WAIT, async || {
        let row = worker(h, agent).await;
        if row.turns >= turns && matches!(row.state, WorkerState::Idle | WorkerState::Stopped) {
            Ok(row)
        } else {
            Err((agent.to_owned(), row.state, row.turns))
        }
    })
    .await
}

async fn get(h: &Harness, path: &str) -> Value {
    let (status, body) = h
        .http(
            Method::GET,
            &format!("/api/v1/projects/{SLUG}{path}"),
            None,
            HUMAN,
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    body
}

fn micro(value: &Value) -> u64 {
    value["cost_micro_usd"].as_u64().unwrap()
}

/// Main drafts goal `G-<number>` with one milestone `key` that serves one human criterion, submits it, and a person approves it in Goals.
async fn approved_goal(h: &Harness, number: u32, key: &str, outcome: &str) {
    let goal = format!("G-{number}");
    let draft = json!({
        "outcome": outcome, "rationale": "", "constraints": [], "exclusions": [],
        "criteria": [{"key": "works", "required": true, "proof": "human", "expect": outcome, "target": "editor"}],
        "milestones": [{"key": key, "outcome": outcome, "criteria": ["works"], "needs": []}]
    });
    let saved = h
        .call(
            MAIN,
            "draft_goal",
            json!({"request_key": format!("draft-{goal}"), "expected_goal_version": 0, "draft": draft}),
        )
        .await;
    assert_eq!(saved["summary"]["goal"], goal.as_str(), "{saved}");
    h.call(
        MAIN,
        "submit_goal",
        json!({"goal": goal, "expected_goal_version": 1, "request_key": format!("submit-{goal}")}),
    )
    .await;
    let (status, decided) = h
        .http(
            Method::POST,
            &format!("/api/v1/projects/{SLUG}/goals/{goal}/versions/1/decision"),
            Some(&json!({"action": "approve", "request_key": format!("approve-{goal}")})),
            HUMAN,
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{decided}");
}

/// The first plan of milestone `MS-<number>` of `G-<number>` v1, with the user's words.
async fn first_plan(h: &Harness, number: u32, tasks: Value) -> Value {
    let published = h
        .call(
            MAIN,
            "create_task_plan",
            json!({
                "candidate": {
                    "name": format!("plan-{number}"), "summary": "Build the milestone",
                    "request_key": format!("plan-{number}"), "expected_version": 0,
                    "approval": "Yes, publish this milestone plan.",
                    "scope": {"goal": format!("G-{number}"), "goal_version": 1,
                              "milestone": format!("MS-{number}"), "expected_plan_revision": 0}
                },
                "tasks": tasks
            }),
        )
        .await;
    assert_eq!(published["state"], "published", "{published}");
    published
}

/// The lead starts a task worker for `task` and waits for its first turn; gives the worker's name.
async fn build(h: &Harness, task: &str) -> String {
    let started = h
        .call(
            LEAD,
            "start_worker",
            json!({"role": "task_worker", "tasks": [task]}),
        )
        .await;
    let name = started["worker"]["name"].as_str().unwrap().to_owned();
    settled(h, &name, 1).await;
    name
}

/// The task worker `agent` records a change of its task and sends it as a proposal; gives its id.
async fn propose(h: &mut Harness, agent: &str, task: &str, file: &str) -> String {
    h.connect(agent).await;
    let work = h.start_work(agent, task).await;
    work.write(&[(file, "done\n")]);
    h.propose(agent, &work, &format!("Build {task}")).await
}

/// Two goals share a prerequisite, a lead splits a goal's task, one reviewer reviews a batch of both goals' proposals, and a task of no goal is built. Each charge counts once: the prerequisite in the goal that owns it, the lead's child in the goal of its parent, the batch, the leads and main nowhere but shared, and the task of no goal in no goal. The goals' own costs, the other goals', the shared work and the unattributed work add up to the project's total.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn acceptance_107_two_goals_a_shared_batch_and_a_split_child_add_up_to_the_project_total() {
    let fake = FakeClaude::new("result");
    let mut h = Harness::start_with_launcher(fake.launcher.clone()).await;
    h.make_main(MAIN).await;
    h.call(MAIN, "create_label", json!({"name": "ui", "color": "sage"}))
        .await;
    h.call(MAIN, "define_area", json!({"name": "web", "label": "ui"}))
        .await;
    approved_goal(&h, 1, "local", "Keep an edit offline").await;
    approved_goal(&h, 2, "share", "Send the edit once online").await;
    let task = |key: &str| json!({"key": key, "title": format!("Build {key}"), "description": format!("Implement {key}."), "labels": ["ui"]});
    first_plan(&h, 1, json!([task("store")])).await;
    let mut sync = task("sync");
    sync["needs"] = json!(["T-1"]);
    first_plan(&h, 2, json!([sync])).await;
    let footer = h
        .call(
            MAIN,
            "create_task",
            json!({"title": "Fix the footer", "labels": ["ui"]}),
        )
        .await;
    assert_eq!(footer["id"], "T-3");

    h.call(
        MAIN,
        "start_worker",
        json!({"role": "area_lead", "area": "web"}),
    )
    .await;
    h.connect(LEAD).await;
    settled(&h, LEAD, 1).await;
    let child = h
        .call(
            LEAD,
            "create_task",
            json!({"title": "Send the header", "labels": ["ui"], "parent": "T-2"}),
        )
        .await;
    assert_eq!(child["id"], "T-4");

    let store = build(&h, "T-1").await;
    let first = propose(&mut h, &store, "T-1", "src/store.txt").await;
    let header = build(&h, "T-4").await;
    let second = propose(&mut h, &header, "T-4", "src/header.txt").await;
    let footer = build(&h, "T-3").await;

    h.call(MAIN, "start_worker", json!({"role": "review_lead"}))
        .await;
    h.connect(REVIEW_LEAD).await;
    let started = h
        .call(
            REVIEW_LEAD,
            "start_worker",
            json!({"role": "reviewer", "proposals": [first, second]}),
        )
        .await;
    let reviewer = started["worker"]["name"].as_str().unwrap().to_owned();
    settled(&h, &reviewer, 1).await;

    // Each worker's own total, after its turns have ended.
    let store = settled(&h, &store, 1).await.cost_micro_usd;
    let header = settled(&h, &header, 1).await.cost_micro_usd;
    let footer = settled(&h, &footer, 1).await.cost_micro_usd;
    let batch = settled(&h, &reviewer, 1).await.cost_micro_usd;
    for cost in [store, header, footer, batch] {
        assert!(cost > 0);
    }

    // The prerequisite belongs to the goal whose plan holds it; the second goal's milestone only needs it.
    let one = get(&h, "/goals/G-1/cost").await;
    assert_eq!(micro(&one["total"]), store, "{one}");
    assert_eq!(micro(&one["owned_total"]), store);
    assert_eq!(micro(&one["unattributed_total"]), 0);
    let two = get(&h, "/goals/G-2/cost").await;
    assert_eq!(micro(&two["total"]), header, "{two}");
    assert_eq!(micro(&two["unattributed_total"]), 0);
    let owned: Vec<_> = two["owned"]
        .as_array()
        .unwrap()
        .iter()
        .map(|part| {
            (
                part["goal_version"].clone(),
                part["milestone"].clone(),
                part["phase"].clone(),
            )
        })
        .collect();
    assert_eq!(
        owned,
        [(json!(1), json!("MS-2"), json!("build"))],
        "the split child charges its parent's milestone"
    );
    let progress = h
        .call(MAIN, "get_goal_progress", json!({"goal": "G-2"}))
        .await;
    assert_eq!(progress["milestones"][0]["tasks"], json!(["T-2"]));
    assert_eq!(
        progress["milestones"][0]["work"]["done"].as_u64().unwrap()
            + progress["milestones"][0]["work"]["todo"].as_u64().unwrap()
            + progress["milestones"][0]["work"]["blocked"]
                .as_u64()
                .unwrap()
            + progress["milestones"][0]["work"]["in_progress"]
                .as_u64()
                .unwrap()
            + progress["milestones"][0]["work"]["review"]
                .as_u64()
                .unwrap(),
        1,
        "the prerequisite counts in its own milestone only: {progress}"
    );
    let compact = h.call(MAIN, "get_goal_cost", json!({"goal": "G-2"})).await;
    assert_eq!(compact["total_micro_usd"], header);
    assert_eq!(compact["owned"][0]["milestone"], "MS-2");

    // One snapshot of the project: owned by each goal, shared and unattributed add up to its total. The leads may take more turns meanwhile, so their totals before the snapshot are a lower bound.
    let leads =
        worker(&h, LEAD).await.cost_micro_usd + worker(&h, REVIEW_LEAD).await.cost_micro_usd;
    let project = get(&h, "/cost").await;
    let attribution = &project["attribution"];
    let mut by_goal = std::collections::BTreeMap::<String, u64>::new();
    for part in attribution["owned"].as_array().unwrap() {
        *by_goal
            .entry(part["goal"].as_str().unwrap().to_owned())
            .or_default() += micro(&part["amount"]);
    }
    assert_eq!(
        by_goal,
        std::collections::BTreeMap::from([("G-1".to_owned(), store), ("G-2".to_owned(), header)])
    );
    let shared = micro(&attribution["shared"]);
    let unattributed = micro(&attribution["unattributed"]);
    assert_eq!(unattributed, footer, "the task of no goal is in no goal");
    assert!(
        shared >= batch + leads,
        "the batch and the leads are shared: {project}"
    );
    let total = micro(&project["total"]);
    for goal in ["G-1", "G-2"] {
        let own = by_goal[goal];
        let other: u64 = by_goal
            .iter()
            .filter(|(name, _)| name.as_str() != goal)
            .map(|(_, cost)| cost)
            .sum();
        assert_eq!(
            own + shared + unattributed + other,
            total,
            "{goal}: {project}"
        );
    }
    let measured: u64 = project["measurements"]
        .as_array()
        .unwrap()
        .iter()
        .map(micro)
        .sum();
    assert_eq!(measured, total, "each charge once");
    let batch_rows: Vec<_> = project["measurements"]
        .as_array()
        .unwrap()
        .iter()
        .filter(|row| row["worker"] == reviewer.as_str())
        .collect();
    assert!(!batch_rows.is_empty());
    for row in batch_rows {
        assert_eq!(row["phase"], "shared", "{row}");
    }

    // A parent link made after the turns never moves them: the task of no goal becomes a child of the second goal's task, and its turns stay in no goal.
    h.project.clock().advance(Duration::from_secs(1)).unwrap();
    h.call(
        LEAD,
        "add_checklist_item",
        json!({"task": "T-2", "linked_task": "T-3"}),
    )
    .await;
    let later = get(&h, "/goals/G-2/cost").await;
    assert_eq!(micro(&later["total"]), header, "{later}");
    assert_eq!(micro(&later["unattributed_total"]), 0);
    let after = get(&h, "/cost").await;
    assert_eq!(micro(&after["attribution"]["unattributed"]), footer);

    // The owner of a turn is fixed when the turn is recorded: removing the split child's link, then deleting its parent, moves none of its turns. The leads may take more turns meanwhile, so only the shared work grows.
    let parent = h.call(LEAD, "get_task", json!({"id": "T-2"})).await;
    let link = parent["checklists"]
        .as_array()
        .unwrap()
        .iter()
        .flat_map(|list| list["items"].as_array().unwrap())
        .find(|item| item["linked_task"] == "T-4")
        .unwrap_or_else(|| panic!("{parent}"))["id"]
        .clone();
    h.call(LEAD, "remove_checklist_item", json!({"id": link}))
        .await;
    let unlinked = get(&h, "/goals/G-2/cost").await;
    assert_eq!(micro(&unlinked["total"]), header, "{unlinked}");
    assert_eq!(unlinked["owned"], two["owned"]);
    assert_eq!(micro(&unlinked["unattributed_total"]), 0);
    let project = get(&h, "/cost").await;
    assert_eq!(
        project["attribution"]["owned"],
        after["attribution"]["owned"]
    );
    assert_eq!(
        project["attribution"]["unattributed"],
        after["attribution"]["unattributed"]
    );
    h.call(MAIN, "delete_task", json!({"id": "T-2"})).await;
    let deleted = get(&h, "/goals/G-2/cost").await;
    assert_eq!(micro(&deleted["total"]), header, "{deleted}");
    assert_eq!(deleted["owned"], two["owned"]);
    assert_eq!(micro(&deleted["unattributed_total"]), 0);
    let project = get(&h, "/cost").await;
    assert_eq!(
        project["attribution"]["owned"],
        after["attribution"]["owned"]
    );
    assert_eq!(
        project["attribution"]["unattributed"],
        after["attribution"]["unattributed"]
    );
    assert_consistent(&h.project).await;
}
