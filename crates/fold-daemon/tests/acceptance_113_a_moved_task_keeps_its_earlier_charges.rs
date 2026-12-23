#![cfg(test)]

use std::collections::BTreeMap;

use axum::http::{Method, StatusCode};
use fold_core::{
    Actor, AgentActor, AgentName, MilestoneId, Tag, TaskId, WorkerName, WorkerState, codes,
};
use fold_daemon::services::tasks::TransferCommand;
use fold_store::agents::WorkerProcessRow;
use fold_store::testing::eventually;
use serde_json::{Value, json};

use crate::common::acceptance::{HUMAN, Harness, SLUG, WAIT};
use crate::common::invariants::assert_consistent;
use crate::worker_resume::until_state;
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

async fn post(h: &Harness, path: &str, body: Value) -> (StatusCode, Value) {
    h.http(
        Method::POST,
        &format!("/api/v1/projects/{SLUG}{path}"),
        Some(&body),
        HUMAN,
    )
    .await
}

fn micro(value: &Value) -> u64 {
    value["cost_micro_usd"].as_u64().unwrap()
}

fn actor(name: &str, tags: &[&str]) -> Actor {
    let worker = WorkerName::parse(name).unwrap();
    Actor::Agent(AgentActor {
        agent: worker.agent(),
        worker,
        tags: tags.iter().map(|tag| Tag::parse(tag).unwrap()).collect(),
    })
}

/// Main drafts goal `goal` with `milestones` as `(key, needs)`, each serving the one human criterion, submits it, and a person approves version 1.
async fn approved_goal(h: &Harness, goal: &str, outcome: &str, milestones: &[(&str, &[&str])]) {
    let milestones: Vec<Value> = milestones
        .iter()
        .map(|(key, needs)| json!({"key": key, "outcome": format!("{outcome}: {key}"), "criteria": ["works"], "needs": needs}))
        .collect();
    let draft = json!({
        "outcome": outcome, "rationale": "", "constraints": [], "exclusions": [],
        "criteria": [{"key": "works", "required": true, "proof": "human", "expect": outcome, "target": "editor"}],
        "milestones": milestones
    });
    let saved = h
        .call(
            MAIN,
            "draft_goal",
            json!({"request_key": format!("draft-{goal}"), "expected_goal_version": 0, "draft": draft}),
        )
        .await;
    assert_eq!(saved["summary"]["goal"], goal, "{saved}");
    h.call(
        MAIN,
        "submit_goal",
        json!({"goal": goal, "expected_goal_version": 1, "request_key": format!("submit-{goal}")}),
    )
    .await;
    let (status, decided) = post(
        h,
        &format!("/goals/{goal}/versions/1/decision"),
        json!({"action": "approve", "request_key": format!("approve-{goal}")}),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{decided}");
}

/// The first plan of `milestone` of `goal` v1, with the user's words.
async fn first_plan(h: &Harness, goal: &str, milestone: &str, tasks: Value) -> Value {
    let published = h
        .call(
            MAIN,
            "create_task_plan",
            json!({
                "candidate": {
                    "name": format!("plan-{milestone}"), "summary": "Build the milestone",
                    "request_key": format!("plan-{milestone}"), "expected_version": 0,
                    "approval": "Yes, publish this milestone plan.",
                    "scope": {"goal": goal, "goal_version": 1, "milestone": milestone, "expected_plan_revision": 0}
                },
                "tasks": tasks
            }),
        )
        .await;
    assert_eq!(published["state"], "published", "{published}");
    published
}

fn task(key: &str) -> Value {
    json!({"key": key, "title": format!("Build {key}"), "description": format!("Implement {key}."), "labels": ["ui"]})
}

async fn web_area(fake: &FakeClaude) -> Harness {
    let h = Harness::start_with_launcher(fake.launcher.clone()).await;
    h.make_main(MAIN).await;
    h.call(MAIN, "create_label", json!({"name": "ui", "color": "sage"}))
        .await;
    h.call(MAIN, "define_area", json!({"name": "web", "label": "ui"}))
        .await;
    h
}

async fn start_lead(h: &mut Harness) {
    h.call(
        MAIN,
        "start_worker",
        json!({"role": "area_lead", "area": "web"}),
    )
    .await;
    h.connect(LEAD).await;
    settled(h, LEAD, 1).await;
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

/// The lead resumes the stopped task worker `agent` in its own session and waits for the turn that follows; gives the worker's total cost after it.
async fn resume(h: &Harness, agent: &str, turns: u64) -> u64 {
    h.handle
        .agents()
        .resume_worker(
            &actor(LEAD, &[]),
            &AgentName::parse(agent).unwrap(),
            "Go on with the task.".to_owned(),
        )
        .await
        .unwrap();
    settled(h, agent, turns).await.cost_micro_usd
}

/// The owned cost of each goal, the shared and the unattributed cost of one snapshot of the project, which must add up to its total, each charge once.
async fn project_cost(h: &Harness) -> (BTreeMap<String, u64>, u64, u64) {
    let project = get(h, "/cost").await;
    let attribution = &project["attribution"];
    let mut by_goal = BTreeMap::<String, u64>::new();
    for part in attribution["owned"].as_array().unwrap() {
        *by_goal
            .entry(part["goal"].as_str().unwrap().to_owned())
            .or_default() += micro(&part["amount"]);
    }
    let shared = micro(&attribution["shared"]);
    let unattributed = micro(&attribution["unattributed"]);
    let total = micro(&project["total"]);
    assert_eq!(
        by_goal.values().sum::<u64>() + shared + unattributed,
        total,
        "{project}"
    );
    let measured: u64 = project["measurements"]
        .as_array()
        .unwrap()
        .iter()
        .map(micro)
        .sum();
    assert_eq!(measured, total, "each charge once: {project}");
    (by_goal, shared, unattributed)
}

async fn ownership(h: &Harness, task: &str) -> Value {
    h.call(MAIN, "get_task_ownership", json!({"task": task}))
        .await
}

/// A prerequisite of G-1 that G-2's work needs, a review of both goals' proposals in one batch, and a stopped worker whose task a person moves from G-1 to G-2 before its lead resumes it. Every charge counts once: the moved task's turns before the move stay with G-1, so its total does not change, and its turns after the move count for G-2. Agents read the move but cannot make it, and a move that would reverse the milestone order is refused.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn acceptance_113_a_moved_task_keeps_its_earlier_charges_and_charges_its_new_goal_after_the_move()
 {
    let fake = FakeClaude::new("result").resuming_with("resumed");
    let mut h = web_area(&fake).await;
    approved_goal(&h, "G-1", "Keep an edit offline", &[("local", &[])]).await;
    approved_goal(
        &h,
        "G-2",
        "Send the edit once online",
        &[("share", &[]), ("polish", &["share"])],
    )
    .await;
    first_plan(&h, "G-1", "MS-1", json!([task("store"), task("cache")])).await;
    let mut sync = task("sync");
    sync["needs"] = json!(["T-1", "T-2"]);
    let published = first_plan(&h, "G-2", "MS-2", json!([sync])).await;
    assert_eq!(published["tasks"][0]["id"], "T-3", "{published}");
    start_lead(&mut h).await;

    let store = build(&h, "T-1").await;
    let first = propose(&mut h, &store, "T-1", "src/store.txt").await;
    let cache = build(&h, "T-2").await;
    let syncer = build(&h, "T-3").await;
    let second = propose(&mut h, &syncer, "T-3", "src/sync.txt").await;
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
    h.call(LEAD, "stop_worker", json!({"name": cache})).await;
    until_state(&h, &cache, WorkerState::Stopped).await;

    let store = settled(&h, &store, 1).await.cost_micro_usd;
    let cache_before = worker(&h, &cache).await.cost_micro_usd;
    let sync_cost = settled(&h, &syncer, 1).await.cost_micro_usd;
    let one = get(&h, "/goals/G-1/cost").await;
    assert_eq!(micro(&one["total"]), store + cache_before, "{one}");
    let two = get(&h, "/goals/G-2/cost").await;
    assert_eq!(micro(&two["total"]), sync_cost, "{two}");
    let (before, shared_before, _) = project_cost(&h).await;
    assert!(shared_before >= worker(&h, &reviewer).await.cost_micro_usd);

    // Agents read who owns the task. Without the user's words or a goal's delegation only a person moves it, and each agent's refusal names its own step.
    let owned = ownership(&h, "T-2").await;
    assert_eq!(owned["milestone"], "MS-1", "{owned}");
    assert_eq!(owned["records"][0]["kind"], "receipt");
    let command = || TransferCommand {
        task: TaskId::from_number(2).unwrap(),
        to: MilestoneId::from_number(2).unwrap(),
        reason: "The cache belongs to the sync work.",
        request_key: "agent-move",
        approval: None,
    };
    for (agent, code, hint) in [
        (
            actor(MAIN, &["main"]),
            codes::INVALID_REQUEST,
            "show the move to the user and pass their words as approval",
        ),
        (
            actor(LEAD, &[]),
            codes::HUMAN_REQUIRED,
            "call send_message to ask the main agent to ask a person in Goals",
        ),
    ] {
        let refused = fold_core::FoldError::from(
            h.handle
                .tasks
                .transfer_task(&agent, command())
                .await
                .unwrap_err(),
        );
        assert_eq!(refused.code(), code);
        assert_eq!(refused.hint(), Some(hint));
    }

    // A move into the milestone after MS-2 would put T-2 after the work that needs it.
    let (status, reversed) = post(
        &h,
        "/milestones/MS-3/transfers",
        json!({"task": "T-2", "reason": "Polish it later.", "request_key": "move-late"}),
    )
    .await;
    assert_eq!(status, StatusCode::CONFLICT, "{reversed}");
    assert_eq!(reversed["error"]["code"], codes::DEPENDENCY_CYCLE);
    let (status, same) = post(
        &h,
        "/milestones/MS-2/transfers",
        json!({"task": "T-3", "reason": "It is here.", "request_key": "move-same"}),
    )
    .await;
    assert_eq!(status, StatusCode::BAD_REQUEST, "{same}");
    assert_eq!(same["error"]["details"]["reason"], "same_milestone");

    let body = json!({"task": "T-2", "reason": "The cache belongs to the sync work.", "request_key": "move-1"});
    let (status, moved) = post(&h, "/milestones/MS-2/transfers", body.clone()).await;
    assert_eq!(status, StatusCode::OK, "{moved}");
    assert_eq!(
        (&moved["from"], &moved["to"], &moved["goal"], &moved["by"]),
        (
            &json!("MS-1"),
            &json!("MS-2"),
            &json!("G-2"),
            &json!("human:ana")
        )
    );
    let (status, again) = post(&h, "/milestones/MS-2/transfers", body).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(again, moved, "a retry gives the same move");
    let (status, other) = post(
        &h,
        "/milestones/MS-2/transfers",
        json!({"task": "T-2", "reason": "Another reason.", "request_key": "move-1"}),
    )
    .await;
    assert_eq!(status, StatusCode::CONFLICT, "{other}");
    assert_eq!(other["error"]["code"], codes::GOAL_REQUEST_CONFLICT);
    let moves: Vec<_> = h
        .events()
        .await
        .into_iter()
        .filter(|event| event.kind == "milestone.task_transferred")
        .collect();
    assert_eq!(moves.len(), 1, "{moves:?}");
    assert_eq!(moves[0].data["milestone"], "MS-2");

    let owned = ownership(&h, "T-2").await;
    assert_eq!(
        (&owned["milestone"], &owned["goal"]),
        (&json!("MS-2"), &json!("G-2"))
    );
    let kinds: Vec<_> = owned["records"]
        .as_array()
        .unwrap()
        .iter()
        .map(|record| {
            (
                record["kind"].clone(),
                record["milestone"].clone(),
                record["from"].clone(),
            )
        })
        .collect();
    assert_eq!(
        kinds,
        [
            (json!("receipt"), json!("MS-1"), Value::Null),
            (json!("transfer"), json!("MS-2"), json!("MS-1")),
        ]
    );
    // The history of each goal shows the move, the one it left and the one it joined.
    for goal in ["G-1", "G-2"] {
        let history = h.call(MAIN, "get_replan", json!({"goal": goal})).await;
        let moved: Vec<_> = history["entries"]
            .as_array()
            .unwrap()
            .iter()
            .filter(|entry| entry["kind"] == "task_transferred")
            .collect();
        assert_eq!(moved.len(), 1, "{goal}: {history}");
        assert_eq!(
            moved[0]["transfer"],
            json!({"task": "T-2", "from": "MS-1", "to": "MS-2"}),
            "{goal}"
        );
        assert_eq!(moved[0]["reason"], "The cache belongs to the sync work.");
        assert_eq!(moved[0]["actor"], "human:ana");
    }
    let progress = h
        .call(MAIN, "get_goal_progress", json!({"goal": "G-1"}))
        .await;
    assert_eq!(
        progress["milestones"][0]["tasks"],
        json!(["T-1"]),
        "{progress}"
    );
    let progress = h
        .call(MAIN, "get_goal_progress", json!({"goal": "G-2"}))
        .await;
    assert_eq!(
        progress["milestones"][0]["tasks"],
        json!(["T-2", "T-3"]),
        "{progress}"
    );

    // Earlier charges stay where they were recorded; the resumed session's turn counts for G-2.
    let after_move = get(&h, "/goals/G-1/cost").await;
    assert_eq!(
        micro(&after_move["total"]),
        store + cache_before,
        "{after_move}"
    );
    let cache_after = resume(&h, &cache, 2).await;
    assert!(cache_after > cache_before);
    let one = get(&h, "/goals/G-1/cost").await;
    assert_eq!(micro(&one["total"]), store + cache_before, "{one}");
    let two = get(&h, "/goals/G-2/cost").await;
    assert_eq!(
        micro(&two["total"]),
        sync_cost + cache_after - cache_before,
        "{two}"
    );
    let (after, shared_after, _) = project_cost(&h).await;
    assert_eq!(after["G-1"], before["G-1"]);
    assert_eq!(after["G-2"], before["G-2"] + cache_after - cache_before);
    assert!(shared_after >= shared_before, "shared work stays visible");
    assert_consistent(&h.project).await;
}

/// A task that a cancelled goal released is a normal task: its turns count for no goal, and a person adopts it into a milestone of another goal, which owns its later turns. The cancelled goal keeps its earlier charges and its record of the task, and a released task cannot be moved, only adopted.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn acceptance_113_a_task_a_cancelled_goal_released_joins_another_goal_by_adoption() {
    let fake = FakeClaude::new("result").resuming_with("resumed");
    let mut h = web_area(&fake).await;
    approved_goal(&h, "G-1", "Keep an edit offline", &[("local", &[])]).await;
    approved_goal(&h, "G-2", "Send the edit once online", &[("share", &[])]).await;
    first_plan(&h, "G-1", "MS-1", json!([task("store"), task("cache")])).await;
    first_plan(&h, "G-2", "MS-2", json!([task("sync")])).await;
    start_lead(&mut h).await;
    let store = build(&h, "T-1").await;
    let cache = build(&h, "T-2").await;
    let first =
        settled(&h, &store, 1).await.cost_micro_usd + settled(&h, &cache, 1).await.cost_micro_usd;

    let preview = get(&h, "/goals/G-1/cancel-preview").await;
    let (status, cancelled) = post(
        &h,
        "/goals/G-1/cancel",
        json!({"request_key": "cancel-1", "reason": "Offline edits are out.", "preview_digest": preview["digest"]}),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{cancelled}");
    until_state(&h, &store, WorkerState::Stopped).await;
    until_state(&h, &cache, WorkerState::Stopped).await;
    let released = ownership(&h, "T-1").await;
    assert_eq!(released["milestone"], Value::Null, "{released}");
    assert_eq!(released["records"].as_array().unwrap().len(), 1);
    let (status, back) = post(
        &h,
        "/milestones/MS-2/transfers",
        json!({"task": "T-1", "reason": "Move it.", "request_key": "move-released"}),
    )
    .await;
    assert_eq!(status, StatusCode::BAD_REQUEST, "{back}");
    assert_eq!(back["error"]["details"]["reason"], "not_owned");

    // A released task's next turn counts for no goal.
    let (_, _, unattributed_before) = project_cost(&h).await;
    let cache_before = worker(&h, &cache).await.cost_micro_usd;
    let cache_after = resume(&h, &cache, 2).await;
    assert!(cache_after > cache_before);
    let one = get(&h, "/goals/G-1/cost").await;
    assert_eq!(micro(&one["total"]), first, "{one}");
    let (_, _, unattributed) = project_cost(&h).await;
    assert_eq!(
        unattributed,
        unattributed_before + cache_after - cache_before
    );

    // A person adopts T-1 into G-2: the adoption preview lists it as a task no milestone owns.
    let preview = get(&h, "/goals/G-2/adoption-preview?milestone=MS-2&tasks=T-1").await;
    assert_eq!(preview["tasks"][0]["owned"], false, "{preview}");
    let (status, adopted) = post(
        &h,
        "/milestones/MS-2/adoptions",
        json!({
            "tasks": ["T-1"], "expected_plan_revision": preview["revision"],
            "preview_digest": preview["digest"], "reason": "Sync needs the store.", "request_key": "adopt-1"
        }),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{adopted}");
    let owned = ownership(&h, "T-1").await;
    assert_eq!(
        (&owned["milestone"], &owned["goal"]),
        (&json!("MS-2"), &json!("G-2"))
    );
    let kinds: Vec<_> = owned["records"]
        .as_array()
        .unwrap()
        .iter()
        .map(|record| (record["kind"].clone(), record["goal"].clone()))
        .collect();
    assert_eq!(
        kinds,
        [
            (json!("receipt"), json!("G-1")),
            (json!("adoption"), json!("G-2"))
        ]
    );
    let (status, twice) = post(
        &h,
        "/milestones/MS-2/adoptions",
        json!({
            "tasks": ["T-1"], "expected_plan_revision": preview["revision"].as_u64().unwrap() + 1,
            "preview_digest": preview["digest"], "reason": "Again.", "request_key": "adopt-2"
        }),
    )
    .await;
    assert_eq!(status, StatusCode::CONFLICT, "{twice}");
    assert_eq!(twice["error"]["code"], codes::ADOPTION_CONFLICT);

    // Its next turn counts for G-2; the earlier turns stay where they were recorded.
    let store_before = worker(&h, &store).await.cost_micro_usd;
    let store_after = resume(&h, &store, 2).await;
    assert!(store_after > store_before);
    let one = get(&h, "/goals/G-1/cost").await;
    assert_eq!(micro(&one["total"]), first, "{one}");
    let two = get(&h, "/goals/G-2/cost").await;
    assert_eq!(micro(&two["total"]), store_after - store_before, "{two}");
    let (by_goal, _, after) = project_cost(&h).await;
    assert_eq!(by_goal["G-1"], first);
    assert_eq!(after, unattributed, "the adoption moves no earlier charge");
    let progress = h
        .call(MAIN, "get_goal_progress", json!({"goal": "G-2"}))
        .await;
    assert_eq!(
        progress["milestones"][0]["tasks"],
        json!(["T-1", "T-3"]),
        "{progress}"
    );
    assert_consistent(&h.project).await;
}
