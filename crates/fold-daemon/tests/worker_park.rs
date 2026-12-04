#![cfg(test)]

use std::time::Duration;

use axum::http::{Method, StatusCode};
use fold_core::{TaskId, WorkerState};
use fold_daemon::live::{ActivityState, LiveActivity};
use fold_daemon::services::tasks::sweep_leases;
use fold_daemon::services::workspaces::check_stalls;
use fold_store::tasks::claims;
use fold_store::testing::eventually;
use serde_json::{Value, json};

use crate::common::acceptance::{HUMAN, Harness, SLUG, WAIT, Work};
use crate::worker_resume::{MAIN, TASK_WORKER, task_worker_for, until_runs, until_state, worker};
use crate::workers_support::FakeClaude;

const LEASE: Duration = Duration::from_secs(30 * 60);
const STALL: Duration = Duration::from_secs(5 * 60);
const WAIT_FOR: &str = "my go after the T-2 migration";

/// What fold saw of the worker of `work` after one stall decision now.
pub async fn decide(harness: &Harness, work: &Work) -> Option<LiveActivity> {
    check_stalls(&harness.handle, harness.project.now())
        .await
        .unwrap();
    harness
        .handle
        .live
        .get(work.workspace.parse().unwrap())
        .unwrap()
        .view
        .activity
        .clone()
}

pub async fn sweep(harness: &Harness) -> usize {
    sweep_leases(&harness.handle, harness.project.now())
        .await
        .unwrap()
        .len()
}

pub async fn get(harness: &Harness, path: &str) -> Value {
    let (status, body) = harness
        .http(
            Method::GET,
            &format!("/api/v1/projects/{SLUG}/{path}"),
            None,
            HUMAN,
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    body
}

/// The attention items of `task` on the task read.
pub async fn attention(harness: &Harness, task: &str) -> Vec<Value> {
    get(harness, &format!("tasks/{task}")).await["attention"]
        .as_array()
        .unwrap()
        .clone()
}

pub async fn needs_you(harness: &Harness, kind: &str) -> Option<Value> {
    get(harness, "needs-you").await["items"]
        .as_array()
        .unwrap()
        .iter()
        .find(|item| item["kind"] == kind)
        .cloned()
}

pub async fn stale_at(harness: &Harness) -> Option<fold_core::Timestamp> {
    claims::unreleased_for_task(
        harness.project.store().read(),
        TaskId::from_number(1).unwrap(),
    )
    .await
    .unwrap()
    .unwrap()
    .stale_at
}

/// A task worker of `web-lead` that holds `T-1` with its workspace and stopped idle, which `web-lead` parks to wait for its go; its session has ended with its process.
pub async fn parked_worker(fake: &FakeClaude) -> (Harness, Work) {
    let mut harness = task_worker_for(fake, &["Add the report table"], WorkerState::Idle).await;
    let work = harness.start_work(TASK_WORKER, "T-1").await;
    let parked = harness
        .call(
            "web-lead",
            "stop_worker",
            json!({"name": TASK_WORKER, "wait_for": format!("  {WAIT_FOR} ")}),
        )
        .await;
    assert_eq!(parked["worker"]["parked"]["by"], "web-lead");
    assert_eq!(parked["worker"]["parked"]["wait_for"], WAIT_FOR, "trimmed");
    until_state(&harness, TASK_WORKER, WorkerState::Stopped).await;
    harness.disconnect(TASK_WORKER).await;
    (harness, work)
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_parked_worker_keeps_its_claim_past_the_lease_and_its_leads_go_resumes_it_in_its_session()
{
    let fake = FakeClaude::new("result");
    let (harness, work) = parked_worker(&fake).await;
    let stopped = worker(&harness, TASK_WORKER).await;
    let park = stopped.park.clone().expect("the row records the park");
    assert_eq!(park.by.as_str(), "web-lead");
    assert_eq!(park.wait_for, WAIT_FOR);
    let parked = harness
        .events()
        .await
        .into_iter()
        .find(|event| event.kind == "worker.parked")
        .expect("worker.parked is stored");
    assert_eq!(parked.actor, "web-lead");
    assert_eq!(
        parked.data,
        json!({"agent": TASK_WORKER, "by": "web-lead", "wait_for": WAIT_FOR})
    );

    let seen = decide(&harness, &work).await.expect("the wait shows");
    assert_eq!(seen.state, ActivityState::Parked);
    assert_eq!(seen.since, park.at);
    assert_eq!(seen.parked_by.as_deref(), Some("web-lead"));
    assert_eq!(seen.wait_for.as_deref(), Some(WAIT_FOR));
    assert_eq!(
        seen.text(TASK_WORKER, harness.project.now()).as_deref(),
        Some("Waits for @web-lead's go")
    );

    for _ in 0..3 {
        harness.project.clock().advance(LEASE).unwrap();
        assert_eq!(
            sweep(&harness).await,
            0,
            "the lead runs, so the lease holds"
        );
        assert_eq!(stale_at(&harness).await, None);
        assert_eq!(
            decide(&harness, &work).await.map(|seen| seen.state),
            Some(ActivityState::Parked),
            "never silent"
        );
    }
    assert!(attention(&harness, "T-1").await.is_empty());
    assert!(needs_you(&harness, "stale_claim").await.is_none());
    assert!(needs_you(&harness, "worker_stalled").await.is_none());
    let events = harness.events().await;
    assert!(
        !events
            .iter()
            .any(|event| event.kind == "worker.stalled" || event.kind == "claim.stale"),
        "nobody is told of a planned wait"
    );

    harness
        .send(
            "web-lead",
            &[TASK_WORKER],
            "Go: the T-2 migration is in main",
        )
        .await;
    let runs = until_runs(&fake, TASK_WORKER, 2).await;
    assert_eq!(
        runs[1].flag("--resume"),
        Some(stopped.session_id.as_str()),
        "the go resumes it in its own session"
    );
    let resumed = eventually(WAIT, async || {
        let row = worker(&harness, TASK_WORKER).await;
        if row.park.is_none() {
            Ok(row)
        } else {
            Err(row.state)
        }
    })
    .await;
    assert_eq!(resumed.session_id, stopped.session_id);
    assert_ne!(
        decide(&harness, &work).await.map(|seen| seen.state),
        Some(ActivityState::Parked),
        "the start ends the park"
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_worker_that_ended_already_is_parked_without_a_stop() {
    let fake = FakeClaude::new("result");
    let harness = task_worker_for(&fake, &["Add the report table"], WorkerState::Idle).await;
    harness
        .call("web-lead", "stop_worker", json!({"name": TASK_WORKER}))
        .await;
    let stopped = until_state(&harness, TASK_WORKER, WorkerState::Stopped).await;
    assert_eq!(stopped.park, None, "a plain stop parks nothing");
    let parked = harness
        .call(
            "web-lead",
            "stop_worker",
            json!({"name": TASK_WORKER, "wait_for": WAIT_FOR}),
        )
        .await;
    assert_eq!(parked["worker"]["state"], "stopped");
    assert_eq!(parked["worker"]["parked"]["by"], "web-lead");
    let agents = get(&harness, "agents").await;
    let entry = agents["agents"]
        .as_array()
        .unwrap()
        .iter()
        .find(|agent| agent["name"] == TASK_WORKER)
        .expect("the parked worker's agent");
    assert_eq!(
        entry["process"]["parked_by"], "web-lead",
        "the agents answer names whose go it waits for"
    );
    let row = worker(&harness, TASK_WORKER).await;
    assert_eq!(row.stopped_at, stopped.stopped_at, "no second stop");
    assert!(row.park.is_some());
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_park_without_words_is_refused_and_changes_nothing() {
    let fake = FakeClaude::new("result");
    let harness = task_worker_for(&fake, &["Add the report table"], WorkerState::Idle).await;
    let long = "x".repeat(201);
    for wait_for in ["", "   ", "my go\nafter T-2", long.as_str()] {
        let error = harness
            .refused(
                "web-lead",
                "stop_worker",
                json!({"name": TASK_WORKER, "wait_for": wait_for}),
            )
            .await;
        assert_eq!(error["code"], "invalid_request", "{wait_for:?}");
        assert!(
            error["hint"].as_str().unwrap().contains("wait_for"),
            "{error}"
        );
    }
    let row = worker(&harness, TASK_WORKER).await;
    assert_eq!(row.state, WorkerState::Idle, "the refusal stops nothing");
    assert_eq!(row.park, None);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn once_the_lead_ends_the_parked_claim_goes_stale_to_the_running_main_agent_first_and_names_the_persons_action()
 {
    let fake = FakeClaude::new("result");
    let (mut harness, work) = parked_worker(&fake).await;
    harness
        .call(MAIN, "stop_worker", json!({"name": "web-lead"}))
        .await;
    until_state(&harness, "web-lead", WorkerState::Stopped).await;
    harness.disconnect("web-lead").await;

    harness.project.clock().advance(LEASE).unwrap();
    assert_eq!(sweep(&harness).await, 1, "the lease counts again");
    let stale = harness
        .events()
        .await
        .into_iter()
        .find(|event| event.kind == "claim.stale")
        .unwrap();
    assert_eq!(
        stale.data["told"],
        json!(["frontend"]),
        "the lead does not run, so the main agent hears first"
    );
    assert!(
        attention(&harness, "T-1").await.is_empty(),
        "the lead gets one stall window"
    );
    assert!(needs_you(&harness, "stale_claim").await.is_none());
    assert_eq!(
        decide(&harness, &work).await.map(|seen| seen.state),
        Some(ActivityState::Parked),
        "the worker still waits for the go"
    );

    harness.project.clock().advance(STALL).unwrap();
    sweep(&harness).await;
    let needs_person = harness
        .events()
        .await
        .into_iter()
        .filter(|event| event.kind == "claim.needs_person")
        .count();
    assert_eq!(needs_person, 1);
    assert_eq!(
        attention(&harness, "T-1").await,
        [json!({"kind": "stale_claim", "closable": false, "action": "message_worker"})]
    );
    let item = needs_you(&harness, "stale_claim")
        .await
        .expect("the stale claim waits for a person");
    assert_eq!(item["agent"], TASK_WORKER);
    assert_eq!(item["task"], "T-1");
    assert_eq!(item["screen"], "task");
    assert_eq!(item["action"], "message_worker");
    assert_eq!(
        item["reason"],
        "its process ended; message @web-worker to resume it in its session, or restart it in a new session: `fld worker restart web-worker`"
    );

    harness.connect(TASK_WORKER).await;
    harness.inbox(TASK_WORKER).await;
    assert!(
        attention(&harness, "T-1").await.is_empty(),
        "any fold call of the holder renews the claim and ends the item"
    );
    assert!(needs_you(&harness, "stale_claim").await.is_none());
    let renewed: Vec<serde_json::Value> = harness
        .events()
        .await
        .into_iter()
        .filter(|event| event.kind == "claim.renewed")
        .map(|event| event.data)
        .collect();
    assert_eq!(
        renewed,
        [json!({"task": "T-1", "agent": TASK_WORKER})],
        "the renewal that clears the mark says so once"
    );
    harness.inbox(TASK_WORKER).await;
    assert_eq!(
        harness
            .events()
            .await
            .iter()
            .filter(|event| event.kind == "claim.renewed")
            .count(),
        1,
        "a renewal of an unmarked claim adds no event"
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_stale_claim_needs_a_person_at_once_when_no_agent_that_can_act_runs() {
    let fake = FakeClaude::new("result");
    let (mut harness, _work) = parked_worker(&fake).await;
    harness
        .call(MAIN, "stop_worker", json!({"name": "web-lead"}))
        .await;
    until_state(&harness, "web-lead", WorkerState::Stopped).await;
    harness.disconnect("web-lead").await;
    harness.disconnect(MAIN).await;

    harness.project.clock().advance(LEASE).unwrap();
    assert_eq!(sweep(&harness).await, 1);
    let stale = harness
        .events()
        .await
        .into_iter()
        .find(|event| event.kind == "claim.stale")
        .unwrap();
    assert_eq!(stale.data["told"], json!([]), "no agent runs to hear of it");
    assert_eq!(
        attention(&harness, "T-1").await,
        [json!({"kind": "stale_claim", "closable": false, "action": "message_worker"})]
    );
    assert!(needs_you(&harness, "stale_claim").await.is_some());
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_claim_whose_holder_waits_on_others_never_goes_stale_or_reaches_a_person() {
    let fake = FakeClaude::new("result");
    let (harness, _work) =
        crate::worker_resume::proposed_by_a_task_worker(&fake, &[("page.html", "<p>page</p>\n")])
            .await;
    for _ in 0..3 {
        harness.project.clock().advance(LEASE + STALL).unwrap();
        assert_eq!(sweep(&harness).await, 0, "the proposal waits for review");
    }
    assert_eq!(stale_at(&harness).await, None);
    assert!(attention(&harness, "T-1").await.is_empty());
    assert!(needs_you(&harness, "stale_claim").await.is_none());

    crate::worker_resume::request_changes(&harness, "P-1", "Use a dialog.").await;
    let back = harness.events().await;
    assert!(back.iter().any(|event| event.kind == "review.submitted"));
    harness.project.clock().advance(LEASE).unwrap();
    sweep(&harness).await;
    let stale: Vec<_> = harness
        .events()
        .await
        .into_iter()
        .filter(|event| event.kind == "claim.stale")
        .collect();
    assert!(
        stale.iter().all(|event| event.data["worker"] != "review"),
        "the reviewer gave its verdict, so its claim waits on others"
    );
    assert!(
        stale
            .iter()
            .any(|event| event.data["worker"] == TASK_WORKER),
        "once the proposal is back with its author, the author's silence counts again"
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_claim_whose_holders_turn_waits_for_the_network_keeps_its_lease_and_counts_again_from_the_end()
 {
    use crate::turn_waits::{fake_with_turn, read_fixture, set_turn};
    let dir = tempfile::TempDir::new().unwrap();
    let (fake, turn) = fake_with_turn(&dir, &read_fixture("result"));
    let mut harness = task_worker_for(&fake, &["Add the report table"], WorkerState::Idle).await;
    harness.start_work(TASK_WORKER, "T-1").await;
    harness.disconnect(TASK_WORKER).await;
    set_turn(&turn, &read_fixture("network_error"));
    harness
        .send("web-lead", &[TASK_WORKER], "Add the totals row too")
        .await;
    eventually(WAIT, async || {
        let row = worker(&harness, TASK_WORKER).await;
        if row.wait.is_some() && row.state == WorkerState::Idle {
            Ok(())
        } else {
            Err((row.state, row.wait))
        }
    })
    .await;

    for _ in 0..3 {
        harness.project.clock().advance(LEASE).unwrap();
        assert_eq!(sweep(&harness).await, 0, "the turn waits for the network");
        assert_eq!(stale_at(&harness).await, None);
    }
    assert!(attention(&harness, "T-1").await.is_empty());

    // The model answers again; fold runs the waiting turn on its own schedule, while the sweeper keeps renewing the claim.
    set_turn(&turn, &read_fixture("result"));
    let answered_at = harness.project.now();
    eventually(WAIT, async || {
        harness
            .project
            .clock()
            .advance(Duration::from_secs(30))
            .unwrap();
        let row = worker(&harness, TASK_WORKER).await;
        if row.wait.is_none() {
            return Ok(());
        }
        sweep(&harness).await;
        Err(row.wait)
    })
    .await;
    let renewed = claims::unreleased_for_task(
        harness.project.store().read(),
        TaskId::from_number(1).unwrap(),
    )
    .await
    .unwrap()
    .unwrap()
    .renewed_at;
    assert!(renewed >= answered_at, "renewed while the wait lasted");
    let lapse = renewed
        .checked_add(LEASE)
        .unwrap()
        .duration_since(harness.project.now())
        .unwrap();
    harness
        .project
        .clock()
        .advance(lapse - Duration::from_millis(1))
        .unwrap();
    assert_eq!(
        sweep(&harness).await,
        0,
        "a full lease from the end of the wait"
    );
    harness
        .project
        .clock()
        .advance(Duration::from_millis(1))
        .unwrap();
    assert_eq!(sweep(&harness).await, 1, "then the lease counts again");
}

/// The runs of the task worker so far.
fn runs_of(fake: &FakeClaude) -> usize {
    fake.runs()
        .iter()
        .filter(|run| run.agent() == TASK_WORKER)
        .count()
}

/// The `worker.stalled` events stored so far.
async fn stalls(harness: &Harness) -> usize {
    harness
        .events()
        .await
        .iter()
        .filter(|event| event.kind == "worker.stalled")
        .count()
}

/// The order of events that made fold call a parked worker stalled: the worker asks the main agent a question and starts a check run, `web-lead` parks it, its process exits with code 1, and the run ends with a failure one stall window after the park. fold's message with the result goes to the worker and resumes nobody. Returns the time of the park and the question.
async fn parked_while_its_checks_run(
    fake: &FakeClaude,
) -> (Harness, Work, fold_core::Timestamp, String) {
    let mut harness = task_worker_for(fake, &["Add the report table"], WorkerState::Idle).await;
    let work = harness.start_work(TASK_WORKER, "T-1").await;
    let gate = tempfile::tempdir().unwrap();
    let gate = gate.path().join("go");
    let checks = format!(
        "[[check]]\nname = \"slow\"\nrun = \"until [ -e '{}' ]; do sleep 0.05; done; exit 1\"\n",
        gate.display()
    );
    work.write(&[("fold-checks.toml", &checks)]);
    let started = harness
        .call(TASK_WORKER, "run_checks", json!({"task": "T-1"}))
        .await;
    assert_eq!(started["checks"], "running", "{started}");
    let question = harness
        .send(TASK_WORKER, &[MAIN], "T-1: may I update that expectation?")
        .await;

    harness
        .call(
            "web-lead",
            "stop_worker",
            json!({"name": TASK_WORKER, "wait_for": WAIT_FOR}),
        )
        .await;
    let stopped = until_state(&harness, TASK_WORKER, WorkerState::Stopped).await;
    assert_eq!(
        stopped.exit_code,
        Some(1),
        "Claude Code exits 1 on the stop"
    );
    let park = stopped.park.expect("the row records the park");
    harness.disconnect(TASK_WORKER).await;

    harness.project.clock().advance(STALL).unwrap();
    std::fs::write(&gate, "").unwrap();
    let finished = eventually(WAIT, async || {
        harness
            .events()
            .await
            .into_iter()
            .find(|event| event.kind == "checks.finished")
            .map(|event| event.data)
            .ok_or(())
    })
    .await;
    assert_eq!(finished["state"], "failed", "{finished}");
    eventually(WAIT, async || {
        let live = harness
            .handle
            .live
            .get(work.workspace.parse().unwrap())
            .unwrap();
        live.view.check_run.map_or(Ok(()), Err)
    })
    .await;
    assert_eq!(
        harness.fold_messages(TASK_WORKER).await.len(),
        1,
        "fold tells the worker the result"
    );
    (harness, work, park.at, question)
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_parked_worker_whose_check_run_ends_after_the_park_or_that_another_agent_messages_never_stalls()
 {
    let fake = FakeClaude::new("result").exiting_on_eof_with(1);
    let (harness, work, parked_at, question) = parked_while_its_checks_run(&fake).await;
    for window in 0..4 {
        harness.project.clock().advance(STALL).unwrap();
        let seen = decide(&harness, &work).await.expect("the wait shows");
        assert_eq!(seen.state, ActivityState::Parked, "window {window}");
        assert_eq!(seen.since, parked_at);
    }
    assert_eq!(
        stalls(&harness).await,
        0,
        "the check end gives no turn while parked"
    );
    assert_eq!(runs_of(&fake), 1, "fold's result message resumes nobody");
    assert_eq!(
        worker(&harness, TASK_WORKER).await.park.map(|park| park.at),
        Some(parked_at)
    );

    let note = harness
        .send_with(
            MAIN,
            json!({"to": [TASK_WORKER], "body": "go: update that expectation", "reply_to": question}),
        )
        .await;
    for window in 0..4 {
        harness.project.clock().advance(STALL).unwrap();
        let seen = decide(&harness, &work).await.expect("the wait shows");
        assert_eq!(
            seen.state,
            ActivityState::Parked,
            "window {window} after the note"
        );
        assert_eq!(seen.since, parked_at);
    }
    assert_eq!(
        stalls(&harness).await,
        0,
        "another agent's message is no go"
    );

    harness
        .send(
            "web-lead",
            &[TASK_WORKER],
            "Go: the T-2 migration is in main",
        )
        .await;
    let runs = until_runs(&fake, TASK_WORKER, 2).await;
    let turn = runs[1].stdin.join("\n");
    assert!(
        turn.contains(&note) && turn.contains("from web-lead"),
        "the note did not resume the worker, and the go's turn names it with the go: {turn}"
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn the_parkers_go_ends_the_park_and_resumes_the_worker_in_its_session() {
    let fake = FakeClaude::new("result").exiting_on_eof_with(1);
    let (harness, work, _, _) = parked_while_its_checks_run(&fake).await;
    let session = worker(&harness, TASK_WORKER).await.session_id;
    harness.project.clock().advance(STALL).unwrap();
    assert_eq!(
        decide(&harness, &work).await.map(|seen| seen.state),
        Some(ActivityState::Parked)
    );

    harness
        .send(
            "web-lead",
            &[TASK_WORKER],
            "Go: the T-2 migration is in main",
        )
        .await;
    let runs = until_runs(&fake, TASK_WORKER, 2).await;
    assert_eq!(
        runs[1].flag("--resume"),
        Some(session.as_str()),
        "the go resumes it in its own session"
    );
    eventually(WAIT, async || {
        let row = worker(&harness, TASK_WORKER).await;
        if row.park.is_none() {
            Ok(())
        } else {
            Err(row.state)
        }
    })
    .await;
    assert_ne!(
        decide(&harness, &work).await.map(|seen| seen.state),
        Some(ActivityState::Parked),
        "the start ends the park first"
    );
    assert_eq!(stalls(&harness).await, 0);
}

/// The task worker of `T-1` that proposed `P-1` with `files` and stopped, which `web-lead` parks to wait for its go.
async fn parked_author(fake: &FakeClaude, files: &[(&str, &str)]) -> Harness {
    let (mut harness, _work) = crate::worker_resume::proposed_by_a_task_worker(fake, files).await;
    let parked = harness
        .call(
            "web-lead",
            "stop_worker",
            json!({"name": TASK_WORKER, "wait_for": WAIT_FOR}),
        )
        .await;
    assert_eq!(parked["worker"]["parked"]["by"], "web-lead", "{parked}");
    harness.disconnect(TASK_WORKER).await;
    // The owed work counts only when it comes after the worker's start.
    harness.project.clock().advance(STALL).unwrap();
    harness
}

/// Asserts that the parked task worker had no turn since its proposal, also after a daemon start, whose sweeps serve every owed resume before it returns, then gives it the go and returns the go's turn.
async fn go_turn(harness: &mut Harness, fake: &FakeClaude) -> String {
    harness.restart().await;
    harness.connect("web-lead").await;
    let row = worker(harness, TASK_WORKER).await;
    assert_eq!(row.state, WorkerState::Stopped, "no new turn while parked");
    assert!(row.park.is_some(), "the park holds");
    assert_eq!(runs_of(fake), 1, "nothing but the go resumes it");
    harness
        .send(
            "web-lead",
            &[TASK_WORKER],
            "Go: the T-2 migration is in main",
        )
        .await;
    until_runs(fake, TASK_WORKER, 2).await[1].stdin.join("\n")
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn failed_integration_checks_leave_the_parked_author_parked_until_the_go() {
    let fake = FakeClaude::new("result");
    let checks = "[[check]]\nname = \"e2e\"\nrun = \"exit 3\"\nstage = \"integration\"\n";
    let mut harness = parked_author(
        &fake,
        &[("page.html", "<p>page</p>\n"), ("fold-checks.toml", checks)],
    )
    .await;
    harness.approve("P-1").await;
    for (path, body) in [
        (
            "reviews",
            json!({"version": 1, "verdict": "approve", "body": "Looks right."}),
        ),
        ("integrate", json!({"expected_version": 1})),
    ] {
        let (status, answer) = harness
            .http(
                Method::POST,
                &format!("/api/v1/projects/{SLUG}/proposals/P-1/{path}"),
                Some(&body),
                HUMAN,
            )
            .await;
        assert!(status.is_success(), "{path}: {answer}");
    }
    let finished = eventually(WAIT, async || {
        harness
            .events()
            .await
            .into_iter()
            .find(|event| event.kind == "checks.finished" && event.data["stage"] == "integration")
            .map(|event| event.data)
            .ok_or(())
    })
    .await;
    assert_eq!(finished["state"], "failed", "{finished}");
    eventually(WAIT, async || {
        let view = harness
            .call("review", "get_proposal", json!({"id": "P-1"}))
            .await;
        if view["checks_failed"] == true {
            Ok(())
        } else {
            Err(view)
        }
    })
    .await;

    let turn = go_turn(&mut harness, &fake).await;
    assert!(
        turn.contains("P-1 v1 for T-1: its integration checks failed"),
        "the go's turn names the failed run: {turn}"
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn requested_changes_leave_the_parked_author_parked_until_the_go() {
    let fake = FakeClaude::new("result");
    let mut harness = parked_author(&fake, &[("page.html", "<p>page</p>\n")]).await;
    crate::worker_resume::request_changes(&harness, "P-1", "Split the page.").await;

    let turn = go_turn(&mut harness, &fake).await;
    assert!(
        turn.contains("P-1 v1 for T-1: changes requested") && turn.contains("Split the page."),
        "the go's turn names the review: {turn}"
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_persons_resume_of_the_parked_author_also_tells_the_requested_changes_it_marks_served() {
    let fake = FakeClaude::new("result");
    let harness = parked_author(&fake, &[("page.html", "<p>page</p>\n")]).await;
    crate::worker_resume::request_changes(&harness, "P-1", "Split the page.").await;
    assert_eq!(runs_of(&fake), 1, "the park holds the owed resume");

    let human = fold_core::Actor::human(fold_core::HumanName::parse("ana").unwrap());
    harness
        .handle
        .agents()
        .resume_worker(
            &human,
            &fold_core::AgentName::parse(TASK_WORKER).unwrap(),
            "Go on with T-1.".to_owned(),
        )
        .await
        .unwrap();
    let turn = until_runs(&fake, TASK_WORKER, 2).await[1].stdin.join("\n");
    assert!(turn.contains("Go on with T-1."), "{turn}");
    assert!(
        turn.contains("P-1 v1 for T-1: changes requested") && turn.contains("Split the page."),
        "the start tells the own work it marks served: {turn}"
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_persons_resume_of_the_parked_author_also_tells_the_failed_proposal_checks_it_marks_served()
 {
    let fake = FakeClaude::new("result");
    let mut harness = task_worker_for(&fake, &["Add the report table"], WorkerState::Idle).await;
    let work = harness.start_work(TASK_WORKER, "T-1").await;
    work.write(&[
        ("table.html", "<table></table>\n"),
        (
            "fold-checks.toml",
            "[[check]]\nname = \"unit\"\nrun = \"exit 1\"\n",
        ),
    ]);
    harness
        .call(
            TASK_WORKER,
            "record_changes",
            json!({"ws": work.workspace, "message": "Add the table"}),
        )
        .await;
    harness
        .call(
            "web-lead",
            "stop_worker",
            json!({"name": TASK_WORKER, "wait_for": WAIT_FOR}),
        )
        .await;
    until_state(&harness, TASK_WORKER, WorkerState::Stopped).await;
    harness.disconnect(TASK_WORKER).await;
    harness.project.clock().advance(STALL).unwrap();
    harness.connect(TASK_WORKER).await;
    let created = harness
        .call(
            TASK_WORKER,
            "create_proposal",
            json!({
                "task": "T-1",
                "title": "Add the table",
                "intent": {
                    "summary": "Adds the report table.",
                    "parts": [{"name": "Table", "does": "Adds the table and its check.", "files": ["table.html", "fold-checks.toml"]}],
                },
            }),
        )
        .await;
    assert_eq!(created["checks"], "running", "{created}");
    harness.disconnect(TASK_WORKER).await;
    let finished = eventually(WAIT, async || {
        harness
            .events()
            .await
            .into_iter()
            .find(|event| event.kind == "checks.finished")
            .map(|event| event.data)
            .ok_or(())
    })
    .await;
    assert_eq!(finished["state"], "failed", "{finished}");
    assert_eq!(runs_of(&fake), 1, "the park holds the resume");

    let human = fold_core::Actor::human(fold_core::HumanName::parse("ana").unwrap());
    harness
        .handle
        .agents()
        .resume_worker(
            &human,
            &fold_core::AgentName::parse(TASK_WORKER).unwrap(),
            "Go on with T-1.".to_owned(),
        )
        .await
        .unwrap();
    let turn = until_runs(&fake, TASK_WORKER, 2).await[1].stdin.join("\n");
    assert!(turn.contains("Go on with T-1."), "{turn}");
    assert!(
        turn.contains("The checks of T-1") && turn.contains("fold made no proposal: unit failed"),
        "the start tells the failed proposal checks it marks served: {turn}"
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_persons_resume_of_the_parked_reviewer_also_tells_the_new_version_it_marks_served() {
    use crate::worker_resume::{REVIEWER, post_next_version, reviewed_by_a_started_reviewer};

    let fake = FakeClaude::new("result");
    let (harness, work) = reviewed_by_a_started_reviewer(&fake).await;
    harness
        .call(
            "review-lead",
            "stop_worker",
            json!({"name": REVIEWER, "wait_for": "my go after the T-2 review"}),
        )
        .await;
    assert!(worker(&harness, REVIEWER).await.park.is_some());
    harness
        .project
        .clock()
        .advance(Duration::from_secs(1))
        .unwrap();
    work.write(&[("page.html", "<h1>page</h1>\n")]);
    post_next_version(&harness, &work).await;
    let row = worker(&harness, REVIEWER).await;
    assert_eq!(row.state, WorkerState::Stopped, "the park holds the resume");
    assert_eq!(fake.runs_of(REVIEWER).len(), 1, "the park holds the resume");

    let human = fold_core::Actor::human(fold_core::HumanName::parse("ana").unwrap());
    harness
        .handle
        .agents()
        .resume_worker(
            &human,
            &fold_core::AgentName::parse(REVIEWER).unwrap(),
            "Go on with your review.".to_owned(),
        )
        .await
        .unwrap();
    let turn = until_runs(&fake, REVIEWER, 2).await[1].stdin.join("\n");
    for wanted in [
        "Go on with your review.",
        "P-1 v2",
        "You still hold the review claim",
    ] {
        assert!(
            turn.contains(wanted),
            "the start tells the new version it marks served, {wanted}: {turn}"
        );
    }
}
