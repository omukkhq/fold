#![cfg(test)]

use axum::http::{Method, StatusCode};
use fold_core::{AgentName, TaskId, WorkerState, codes};
use fold_daemon::services::agents::GOAL_PAUSE_TURN;
use fold_store::testing::eventually;
use serde_json::{Value, json};

use crate::common::acceptance::{HUMAN, Harness, WAIT, Work};
use crate::common::invariants::assert_consistent;
use crate::delegation_support::{
    MAIN as SUPERVISED_MAIN, bounded, first_tasks, plan as milestone_plan,
};
use crate::project_pause::until_not_running;
use crate::worker_resume::{until_runs, until_state, worker};
use crate::workers_support::FakeClaude;

const MAIN: &str = "frontend";
const LEAD: &str = "web-lead";
const WORKER: &str = "web-worker";
const BASE: &str = "/api/v1/projects/demo";

fn outline(outcome: &str, proof: &str) -> Value {
    json!({
        "outcome": outcome, "rationale": "Users asked for it.", "constraints": [], "exclusions": [],
        "criteria": [{"key": "works", "required": true, "proof": proof, "expect": "A person sees it work", "target": "the app"}],
        "milestones": [{"key": "build", "outcome": "Build it", "criteria": ["works"], "needs": []}]
    })
}

/// Main drafts and submits `goal`, whose one criterion takes `proof`, and a person approves version 1 of it.
async fn approve_goal(h: &Harness, goal: &str, outcome: &str, proof: &str) {
    let drafted = h
        .call(
            MAIN,
            "draft_goal",
            json!({"request_key": format!("draft-{goal}"), "expected_goal_version": 0, "draft": outline(outcome, proof)}),
        )
        .await;
    assert_eq!(drafted["summary"]["goal"], goal, "{drafted}");
    h.call(
        MAIN,
        "submit_goal",
        json!({"goal": goal, "expected_goal_version": 1, "request_key": format!("submit-{goal}")}),
    )
    .await;
    let (status, decided) = h
        .http(
            Method::POST,
            &format!("{BASE}/goals/{goal}/versions/1/decision"),
            Some(&json!({"action": "approve", "request_key": format!("approve-{goal}")})),
            HUMAN,
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{decided}");
}

/// The milestone plan of `goal` and `milestone` with one task of the area `web` for each title, which main publishes with the user's words.
fn plan(goal: &str, milestone: &str, titles: &[&str]) -> Value {
    let tasks: Vec<Value> = titles
        .iter()
        .enumerate()
        .map(|(at, title)| {
            json!({"key": format!("{goal}-{at}"), "title": title, "description": format!("{title}."), "labels": ["ui"]})
        })
        .collect();
    json!({
        "candidate": {
            "name": format!("plan-{goal}"), "summary": format!("Build {goal}"), "request_key": format!("plan-{goal}"),
            "expected_version": 0, "approval": "Proceed with this milestone plan.",
            "scope": {"goal": goal, "goal_version": 1, "milestone": milestone, "expected_plan_revision": 0}
        },
        "tasks": tasks
    })
}

/// Area `web` with two places for task workers. G-1 owns a task for each title of `first`, from T-1, and G-2 one for each title of `second` after them. `web-worker` works on `T-1` in its workspace, which holds one unrecorded file.
async fn two_goals(fake: &FakeClaude, first: &[&str], second: &[&str]) -> (Harness, Work) {
    let mut h = Harness::start_with_launcher(fake.launcher.clone()).await;
    h.make_main(MAIN).await;
    std::fs::write(
        std::path::Path::new(h.root()).join(".fold/config.toml"),
        "[workers]\ntask_worker = 2\n",
    )
    .unwrap();
    h.call(MAIN, "create_label", json!({"name": "ui", "color": "sage"}))
        .await;
    h.call(MAIN, "define_area", json!({"name": "web", "label": "ui"}))
        .await;
    approve_goal(&h, "G-1", "Save drafts offline", "human").await;
    approve_goal(&h, "G-2", "Search the notes", "human").await;
    let published = h
        .call(MAIN, "create_task_plan", plan("G-1", "MS-1", first))
        .await;
    assert_eq!(published["tasks"][0]["id"], "T-1", "{published}");
    let published = h
        .call(MAIN, "create_task_plan", plan("G-2", "MS-2", second))
        .await;
    assert!(published["tasks"].is_array(), "{published}");
    h.call(
        MAIN,
        "start_worker",
        json!({"role": "area_lead", "area": "web"}),
    )
    .await;
    h.connect(LEAD).await;
    let started = start(&h, "T-1").await;
    assert_eq!(started, WORKER);
    h.connect(WORKER).await;
    let work = h.start_work(WORKER, "T-1").await;
    work.write(&[("drafts.txt", "kept offline\n")]);
    (h, work)
}

/// The lead starts a task worker for `task`; gives its name once it is idle.
async fn start(h: &Harness, task: &str) -> String {
    let started = h
        .call(
            LEAD,
            "start_worker",
            json!({"role": "task_worker", "tasks": [task]}),
        )
        .await;
    let name = started["worker"]["name"]
        .as_str()
        .unwrap_or_else(|| panic!("{started}"))
        .to_owned();
    until_state(h, &name, WorkerState::Idle).await;
    name
}

/// The task worker processes that run now.
fn running_task_workers(h: &Harness, names: &[&str]) -> usize {
    names
        .iter()
        .filter(|name| {
            h.handle
                .workers
                .is_running(&AgentName::parse(name).unwrap())
        })
        .count()
}

async fn control(h: &Harness, goal: &str, action: &str, body: Value) -> (StatusCode, Value) {
    h.http(
        Method::POST,
        &format!("{BASE}/goals/{goal}/{action}"),
        Some(&body),
        HUMAN,
    )
    .await
}

async fn queue(h: &Harness, task: &str) -> Value {
    let queued = h
        .call(
            LEAD,
            "start_worker",
            json!({"role": "task_worker", "tasks": [task], "queue": true}),
        )
        .await;
    assert_eq!(queued["queued"], true, "{queued}");
    queued
}

/// The queue as list_workers shows it, as (tasks, waiting_for).
async fn waiting(h: &Harness) -> Vec<(Value, Value)> {
    let listed = h.call(MAIN, "list_workers", json!({})).await;
    listed["queue"]
        .as_array()
        .cloned()
        .unwrap_or_default()
        .into_iter()
        .map(|entry| (entry["tasks"].clone(), entry["waiting_for"].clone()))
        .collect()
}

/// The agent fold started for the queued start of `task`, once it ran.
async fn until_started_for(h: &Harness, task: &str) -> String {
    eventually(WAIT, async || {
        h.events()
            .await
            .into_iter()
            .find(|event| {
                event.kind == "worker.started"
                    && event.data["queued"] == true
                    && event.data["tasks"] == json!([task])
            })
            .and_then(|event| event.data["agent"].as_str().map(str::to_owned))
            .ok_or(())
    })
    .await
}

async fn until_waiting(h: &Harness, expected: Vec<(Value, Value)>) {
    eventually(WAIT, async || {
        let now = waiting(h).await;
        if now == expected { Ok(()) } else { Err(now) }
    })
    .await;
}

fn task(number: i64) -> TaskId {
    TaskId::try_from_db(number).unwrap()
}

/// A paused goal starts none of its work across a daemon restart while an unrelated goal runs on; its worker keeps one claim, its files and its place, and the resume runs the same worker again within the limits and gives the queued start its place in the queue.
#[tokio::test]
async fn acceptance_110_a_paused_goal_holds_its_queue_across_a_restart_and_the_resume_restores_it()
{
    let fake = FakeClaude::new("result");
    let (mut h, work) = two_goals(
        &fake,
        &["Store drafts", "Sync drafts"],
        &["Index notes", "Rank notes"],
    )
    .await;
    let session = worker(&h, WORKER).await.session_id;
    let index = start(&h, "T-3").await;
    queue(&h, "T-2").await;
    queue(&h, "T-4").await;
    until_waiting(
        &h,
        vec![
            (json!(["T-2"]), json!("role_limit")),
            (json!(["T-4"]), json!("role_limit")),
        ],
    )
    .await;

    let (status, paused) = control(
        &h,
        "G-1",
        "pause",
        json!({"request_key": "pause-1", "reason": "Wait for the storage review."}),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{paused}");
    assert_eq!(paused["control"]["control"], "paused");
    assert_eq!(paused["control"]["by"], format!("human:{HUMAN}"));
    assert_eq!(paused["impact"]["tasks"], json!(["T-1", "T-2"]));
    assert_eq!(
        paused["impact"]["claims"],
        json!([{"task": "T-1", "holder": WORKER}])
    );
    until_not_running(&h, WORKER).await;
    let parked = worker(&h, WORKER).await;
    assert_eq!(parked.state, WorkerState::Idle, "the row keeps its state");
    assert_eq!(parked.session_id, session);
    // The paused goal's start waits for the goal; the other goal's start waits only for a place.
    until_waiting(
        &h,
        vec![
            (json!(["T-2"]), json!("goal_paused")),
            (json!(["T-4"]), json!("role_limit")),
        ],
    )
    .await;
    let ready: Vec<TaskId> = h
        .handle
        .tasks
        .ready()
        .await
        .unwrap()
        .into_iter()
        .map(|ready| ready.id)
        .collect();
    assert!(!ready.contains(&task(2)), "{ready:?}");
    let refused = h
        .refused(
            LEAD,
            "start_worker",
            json!({"role": "task_worker", "tasks": ["T-2"], "queue": false}),
        )
        .await;
    assert_eq!(refused["code"], codes::GOAL_PAUSED, "{refused}");
    assert_eq!(refused["details"]["goal"], "G-1");
    assert!(
        refused["hint"]
            .as_str()
            .is_some_and(|hint| hint.contains("queue: true")),
        "{refused}"
    );
    let claimed = h.refused(MAIN, "claim_task", json!({"id": "T-2"})).await;
    assert_eq!(claimed["code"], codes::GOAL_PAUSED, "{claimed}");
    let progress = h
        .call(MAIN, "get_goal_progress", json!({"goal": "G-1"}))
        .await;
    assert_eq!(progress["lifecycle"]["state"], "paused", "{progress}");
    assert_eq!(progress["lifecycle"]["next_actor"], "person");
    assert_eq!(
        progress["lifecycle"]["control"]["reason"],
        "Wait for the storage review."
    );
    let unrelated = h
        .call(MAIN, "get_goal_progress", json!({"goal": "G-2"}))
        .await;
    assert_eq!(unrelated["lifecycle"]["state"], "active", "{unrelated}");
    assert_eq!(unrelated["lifecycle"]["control"]["control"], "runs");

    // Past the idle and stall times the other goal's idle worker stops and its place passes to the other goal's queued start; the parked worker neither stops nor stalls.
    h.project
        .clock()
        .advance(std::time::Duration::from_secs(30 * 60))
        .unwrap();
    fold_daemon::services::workspaces::check_stalls(&h.handle, h.project.now())
        .await
        .unwrap();
    let swept = h.handle.workers.sweep_idle(h.project.now()).await.unwrap();
    assert_eq!(swept, [AgentName::parse(&index).unwrap()]);
    assert_eq!(worker(&h, WORKER).await.state, WorkerState::Idle);
    assert!(
        !h.events()
            .await
            .iter()
            .any(|event| event.kind == "worker.stalled"),
        "the parked worker never stalls"
    );
    let rank = until_started_for(&h, "T-4").await;
    until_waiting(&h, vec![(json!(["T-2"]), json!("goal_paused"))]).await;

    // A restart runs the other goal's worker again, never the parked one, and keeps the queue.
    let runs = fake.runs_of(WORKER).len();
    let rank_runs = fake.runs_of(&rank).len();
    h.restart().await;
    h.connect(LEAD).await;
    // The other goal's worker was idle, so its new process gets no turn.
    eventually(WAIT, async || {
        let now = fake.runs_of(&rank).len();
        if now > rank_runs { Ok(()) } else { Err(now) }
    })
    .await;
    until_waiting(&h, vec![(json!(["T-2"]), json!("goal_paused"))]).await;
    assert_eq!(fake.runs_of(WORKER).len(), runs, "no new process");
    assert_eq!(running_task_workers(&h, &[WORKER, &rank]), 1);
    let held = h.call(MAIN, "get_task", json!({"id": "T-1"})).await;
    assert_eq!(held["claim"]["holder"], WORKER, "{held}");
    assert_eq!(
        std::fs::read_to_string(work.dir.join("drafts.txt")).unwrap(),
        "kept offline\n"
    );

    let (status, resumed) = control(
        &h,
        "G-1",
        "resume",
        json!({"request_key": "resume-1", "reason": "The storage review passed."}),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{resumed}");
    assert_eq!(resumed["control"]["control"], "runs");
    let again = until_runs(&fake, WORKER, runs + 1).await;
    let last = again.last().unwrap();
    assert_eq!(last.flag("--resume"), Some(session.as_str()));
    assert!(last.stdin[1].contains(GOAL_PAUSE_TURN), "{}", last.stdin[1]);
    assert_eq!(
        running_task_workers(&h, &[WORKER, &rank]),
        2,
        "the resumed worker takes the place it kept, within the limit"
    );
    until_waiting(&h, vec![(json!(["T-2"]), json!("role_limit"))]).await;
    h.call(MAIN, "set_worker_limits", json!({"task_worker": 3}))
        .await;
    until_started_for(&h, "T-2").await;
    let progress = h
        .call(MAIN, "get_goal_progress", json!({"goal": "G-1"}))
        .await;
    assert_eq!(progress["lifecycle"]["state"], "active", "{progress}");
    let kinds: Vec<String> = h
        .events()
        .await
        .into_iter()
        .map(|event| event.kind)
        .filter(|kind| kind.starts_with("goal.") && kind != "goal.drafted")
        .collect();
    assert!(
        kinds.ends_with(&["goal.paused".to_owned(), "goal.resumed".to_owned()]),
        "{kinds:?}"
    );
    assert_consistent(&h.project).await;
}

/// The cancel preview lists the open proposal, the claims, the queued start and the stopped worker; a cancellation confirms that exact impact, ends the goal's task workers with their claims kept, starts the goal's work no more and keeps every record.
#[tokio::test]
async fn acceptance_110_a_cancellation_confirms_its_preview_and_keeps_the_history() {
    let fake = FakeClaude::new("result");
    let (h, work) = two_goals(
        &fake,
        &["Store drafts", "Sync drafts", "Export drafts"],
        &["Index notes"],
    )
    .await;
    assert_eq!(h.propose(WORKER, &work, "Store drafts").await, "P-1");
    until_state(&h, WORKER, WorkerState::Stopped).await;
    let sync = start(&h, "T-2").await;
    let (status, _) = control(
        &h,
        "G-1",
        "pause",
        json!({"request_key": "pause-1", "reason": "Rethink the storage."}),
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    until_not_running(&h, &sync).await;
    queue(&h, "T-3").await;
    until_waiting(&h, vec![(json!(["T-3"]), json!("goal_paused"))]).await;

    let (status, preview) = h
        .http(
            Method::GET,
            &format!("{BASE}/goals/G-1/cancel-preview"),
            None,
            HUMAN,
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{preview}");
    assert_eq!(preview["proposals"], json!(["P-1"]));
    assert_eq!(
        preview["claims"],
        json!([{"task": "T-1", "holder": WORKER}, {"task": "T-2", "holder": sync}])
    );
    assert_eq!(preview["queued_starts"][0]["tasks"], json!(["T-3"]));
    assert_eq!(preview["workspaces"][0]["task"], "T-1");
    assert_eq!(preview["workers"], json!([sync]));
    let digest = preview["digest"].as_str().unwrap().to_owned();

    let (status, stale) = control(
        &h,
        "G-1",
        "cancel",
        json!({"request_key": "cancel-0", "reason": "Dropped.", "preview_digest": "0".repeat(64)}),
    )
    .await;
    assert_eq!(status, StatusCode::CONFLICT, "{stale}");
    assert_eq!(stale["error"]["code"], codes::GOAL_VERSION_STALE);
    assert_eq!(stale["error"]["details"]["reason"], "impact_changed");

    let (status, cancelled) = control(
        &h,
        "G-1",
        "cancel",
        json!({"request_key": "cancel-1", "reason": "The product dropped offline drafts.", "preview_digest": digest}),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{cancelled}");
    assert_eq!(cancelled["control"]["control"], "cancelled");
    assert_eq!(cancelled["impact"]["proposals"], json!(["P-1"]));
    assert_eq!(cancelled["impact"]["digest"], Value::Null);

    // The goal's worker ends and gives up its place; nothing is archived, closed or released.
    until_state(&h, &sync, WorkerState::Stopped).await;
    for (task, holder) in [("T-1", WORKER), ("T-2", sync.as_str())] {
        let kept = h.call(MAIN, "get_task", json!({"id": task})).await;
        assert_eq!(kept["claim"]["holder"], holder, "{kept}");
        assert_eq!(kept["archived"], false, "{kept}");
    }
    let proposal = h.call(MAIN, "get_proposal", json!({"id": "P-1"})).await;
    assert_eq!(proposal["state"], "open", "{proposal}");
    let goal = h.call(MAIN, "get_goal", json!({"id": "G-1"})).await;
    assert_eq!(goal["summary"]["review"]["active_version"], 1);
    let dropped = eventually(WAIT, async || {
        h.events()
            .await
            .into_iter()
            .find(|event| event.kind == "worker.queued_start_dropped")
            .ok_or(())
    })
    .await;
    assert_eq!(dropped.data["refusal"], codes::GOAL_CANCELLED);

    let (status, resumed) = control(
        &h,
        "G-1",
        "resume",
        json!({"request_key": "resume-1", "reason": "Back on."}),
    )
    .await;
    assert_eq!(status, StatusCode::CONFLICT, "{resumed}");
    assert_eq!(resumed["error"]["code"], codes::GOAL_CANCELLED);
    let restart = h
        .refused(LEAD, "restart_worker", json!({"name": sync}))
        .await;
    assert_eq!(restart["code"], codes::GOAL_CANCELLED, "{restart}");
    let mut more = plan("G-1", "MS-1", &["Import drafts"]);
    more["candidate"]["name"] = json!("plan-G-1-more");
    more["candidate"]["request_key"] = json!("plan-G-1-more");
    more["candidate"]["scope"]["expected_plan_revision"] = json!(1);
    let published = h.refused(MAIN, "create_task_plan", more).await;
    assert_eq!(published["code"], codes::GOAL_CANCELLED, "{published}");
    let progress = h
        .call(MAIN, "get_goal_progress", json!({"goal": "G-1"}))
        .await;
    assert_eq!(progress["lifecycle"]["state"], "cancelled", "{progress}");
    assert_eq!(progress["lifecycle"]["next_actor"], "person");

    // The other goal runs on in the freed places.
    let other = start(&h, "T-4").await;
    assert_eq!(running_task_workers(&h, &[WORKER, &sync, &other]), 1);
    assert_consistent(&h.project).await;
}

/// A cancelled goal takes no derived write: completing its last task neither asks main to verify it nor verifies a milestone, while the same completion in a running goal does.
#[tokio::test]
async fn acceptance_110_a_cancelled_goal_derives_no_verification_from_completed_work() {
    let fake = FakeClaude::new("result");
    let h = Harness::start_with_launcher(fake.launcher.clone()).await;
    h.make_main(MAIN).await;
    approve_goal(&h, "G-1", "Save drafts offline", "check").await;
    approve_goal(&h, "G-2", "Search the notes", "check").await;
    for (goal, milestone) in [("G-1", "MS-1"), ("G-2", "MS-2")] {
        let human = json!({
            "candidate": {
                "name": format!("plan-{goal}"), "summary": format!("Build {goal}"), "request_key": format!("plan-{goal}"),
                "expected_version": 0, "approval": "Proceed with this milestone plan.",
                "scope": {"goal": goal, "goal_version": 1, "milestone": milestone, "expected_plan_revision": 0}
            },
            "tasks": [{"key": "switch", "title": "Turn it on", "description": "Turn the setting on.", "kind": "human"}]
        });
        h.call(MAIN, "create_task_plan", human).await;
    }
    let (status, preview) = h
        .http(
            Method::GET,
            &format!("{BASE}/goals/G-1/cancel-preview"),
            None,
            HUMAN,
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{preview}");
    let (status, cancelled) = control(
        &h,
        "G-1",
        "cancel",
        json!({"request_key": "cancel-1", "reason": "Dropped.", "preview_digest": preview["digest"]}),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{cancelled}");
    let before = h.events().await.len();
    h.call(MAIN, "complete_task", json!({"id": "T-1"})).await;
    h.call(MAIN, "complete_task", json!({"id": "T-2"})).await;
    let derived: Vec<(String, Value)> = h
        .events()
        .await
        .into_iter()
        .skip(before)
        .filter(|event| {
            [
                "goal.verification_needed",
                "milestone.verified",
                "goal.achieved",
            ]
            .contains(&event.kind.as_str())
        })
        .map(|event| (event.kind, event.data["goal"].clone()))
        .collect();
    assert_eq!(
        derived,
        [("goal.verification_needed".to_owned(), json!("G-2"))],
        "only the running goal asks for proof"
    );
}

/// A pause holds main's delegated publications too: the plan is refused with the step main can take, a dry run shows the refusal as a problem, and the same plan publishes after the resume.
#[tokio::test]
async fn acceptance_110_a_paused_goal_publishes_no_delegated_plan_until_it_resumes() {
    let fake = FakeClaude::new("result");
    let h = bounded(&fake).await;
    let (status, _) = control(
        &h,
        "G-1",
        "pause",
        json!({"request_key": "pause-1", "reason": "Hold planning for the demo."}),
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    let mut first = milestone_plan("offline", 0, first_tasks());
    first["candidate"]["criteria"] = json!(["saved"]);
    let refused = h
        .refused(SUPERVISED_MAIN, "create_task_plan", first.clone())
        .await;
    assert_eq!(refused["code"], codes::GOAL_PAUSED, "{refused}");
    assert!(
        refused["hint"]
            .as_str()
            .is_some_and(|hint| hint.starts_with("ask a person to resume G-1")),
        "{refused}"
    );
    let mut dry = first.clone();
    dry["candidate"]["dry_run"] = json!(true);
    let previewed = h.call(SUPERVISED_MAIN, "create_task_plan", dry).await;
    assert_eq!(previewed["ready"], false, "{previewed}");
    assert!(
        previewed["problems"]
            .as_array()
            .unwrap()
            .iter()
            .any(|problem| problem["code"] == codes::GOAL_PAUSED),
        "{previewed}"
    );
    let (status, _) = control(
        &h,
        "G-1",
        "resume",
        json!({"request_key": "resume-1", "reason": "Planning may go on."}),
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    let published = h.call(SUPERVISED_MAIN, "create_task_plan", first).await;
    assert_eq!(published["state"], "published", "{published}");
    assert_eq!(published["route"], "delegated");
}
