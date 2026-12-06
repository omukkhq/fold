#![cfg(test)]

use std::path::Path;

use fold_core::{Actor, AgentName, WorkerState};
use fold_daemon::services::reviews::checks::{CancelTarget, Started};
use fold_store::testing::eventually;
use fold_store::{agents, workspaces};
use serde_json::{Value, json};

use crate::common::acceptance::{Harness, WAIT};
use crate::proposal_tools_support::{Fixture, human, t};
use crate::worker_resume::{MAIN, TASK_WORKER, request_changes, task_worker_for, until_state};
use crate::workers_support::FakeClaude;

/// A checks file whose one check passes at once while `fast` exists, and otherwise waits long past any test.
fn checks(fast: &Path) -> String {
    format!(
        "[[check]]\nname = \"slow\"\nrun = \"[ -e '{}' ] || sleep 600\"\n",
        fast.display()
    )
}

/// The status of `T-1` as the main agent reads it.
async fn status(harness: &Harness) -> Value {
    harness.call(MAIN, "get_task", json!({"id": "T-1"})).await["status"].clone()
}

/// The state of `run` as the main agent reads it.
async fn state(harness: &Harness, run: &str) -> Value {
    harness
        .call(MAIN, "get_check_run", json!({"run": run}))
        .await["state"]
        .clone()
}

/// The data of the stored `checks.finished` of `run`, once it is stored.
async fn finished_of(harness: &Harness, run: &str) -> Value {
    eventually(WAIT, async || {
        harness
            .events()
            .await
            .into_iter()
            .find(|event| event.kind == "checks.finished" && event.data["run"] == run)
            .map(|event| event.data)
            .ok_or("the run has not finished")
    })
    .await
}

/// The task worker sent `P-1` of `T-1` with a checks file, `review` asked for changes with a fix in its review checkout, and fold resumed the task worker, which runs idle. Then `review` sends the fix, whose checks run in the checkout, and the task worker runs its checks in its task workspace. Returns the harness, the task worker's run and the reviewer's run, both running.
async fn two_runs_of_one_task(fake: &FakeClaude, fast: &Path) -> (Harness, String, String) {
    let harness = task_worker_for(fake, &["Draw the page"], WorkerState::Idle).await;
    let work = harness.start_work(TASK_WORKER, "T-1").await;
    std::fs::write(fast, "").unwrap();
    work.write(&[("fold-checks.toml", &checks(fast)), ("page.txt", "page\n")]);
    harness
        .call(
            TASK_WORKER,
            "record_changes",
            json!({"ws": work.workspace, "message": "Draw the page"}),
        )
        .await;
    let created = harness
        .call(
            TASK_WORKER,
            "create_proposal",
            json!({"intent": "Make the change the task asks for.", "task": "T-1", "title": "Draw the page"}),
        )
        .await;
    assert_eq!(created["checks"], "running", "{created}");
    eventually(WAIT, async || match status(&harness).await {
        status if status == "review" => Ok(()),
        status => Err(status),
    })
    .await;
    until_state(&harness, TASK_WORKER, WorkerState::Stopped).await;

    harness.give_review("review", "P-1").await;
    let checkout = harness
        .call("review", "create_review_checkout", json!({"id": "P-1"}))
        .await;
    let dir = Path::new(harness.root()).join(checkout["path"].as_str().unwrap());
    std::fs::write(dir.join("page.txt"), "page with a title\n").unwrap();
    request_changes(&harness, "P-1", "the page needs a title").await;
    until_state(&harness, TASK_WORKER, WorkerState::Idle).await;
    std::fs::remove_file(fast).unwrap();

    let fixed = harness
        .call(
            "review",
            "submit_review_fix",
            json!({
                "intent": "Make the change the task asks for.",
                "id": "P-1",
                "version": 1,
                "fixes": [{"path": "page.txt", "reason": "the page had no title"}],
                "checks": "none",
            }),
        )
        .await;
    assert_eq!(fixed["checks"], "running", "{fixed}");
    let review_run = fixed["run"].as_str().unwrap().to_owned();
    let started = harness
        .call(TASK_WORKER, "run_checks", json!({"task": "T-1"}))
        .await;
    assert_eq!(started["checks"], "running", "{started}");
    let worker_run = started["run"].as_str().unwrap().to_owned();
    assert_eq!(state(&harness, &review_run).await, "running");
    assert_eq!(state(&harness, &worker_run).await, "running");
    (harness, worker_run, review_run)
}

/// Asserts that the stop cancelled only the task worker's own run, with the stop of the task worker by the web lead as its cause, and that the reviewer's run of the same task still runs; then cancels the reviewer's run.
async fn only_the_workers_run_cancelled(harness: &Harness, worker_run: &str, review_run: &str) {
    assert_eq!(state(harness, review_run).await, "running");
    let data = finished_of(harness, worker_run).await;
    assert_eq!(data["reason"], "cancelled", "{data}");
    assert_eq!(data["by"], "web-lead", "{data}");
    assert_eq!(data["cause"], "worker_stop", "{data}");
    assert_eq!(data["stopped_worker"], TASK_WORKER, "{data}");
    let messages = harness.fold_messages(TASK_WORKER).await;
    let told = format!("({worker_run}) were cancelled by the stop of {TASK_WORKER} by web-lead");
    assert!(
        messages.iter().any(|message| message.contains(&told)),
        "{messages:?}"
    );

    harness
        .call(MAIN, "cancel_check_run", json!({"run": review_run}))
        .await;
    let data = finished_of(harness, review_run).await;
    assert_eq!(data["by"], MAIN, "{data}");
    assert!(data.get("cause").is_none(), "{data}");
}

/// The web lead's stop of a task worker cancels the worker's run in its task workspace and leaves the run of a reviewer's checkout of the same task running.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_stop_cancels_only_the_workers_own_run() {
    let fake = FakeClaude::new("result");
    let outside = tempfile::TempDir::new().unwrap();
    let (harness, worker_run, review_run) =
        two_runs_of_one_task(&fake, &outside.path().join("fast")).await;

    harness
        .call("web-lead", "stop_worker", json!({"name": TASK_WORKER}))
        .await;
    until_state(&harness, TASK_WORKER, WorkerState::Stopped).await;
    only_the_workers_run_cancelled(&harness, &worker_run, &review_run).await;
}

/// The web lead's park of a task worker cancels only the worker's own run, as a stop does.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_park_cancels_only_the_workers_own_run() {
    let fake = FakeClaude::new("result");
    let outside = tempfile::TempDir::new().unwrap();
    let (harness, worker_run, review_run) =
        two_runs_of_one_task(&fake, &outside.path().join("fast")).await;

    let parked = harness
        .call(
            "web-lead",
            "stop_worker",
            json!({"name": TASK_WORKER, "wait_for": "my go after the review"}),
        )
        .await;
    assert_eq!(
        parked["worker"]["parked"]["wait_for"],
        "my go after the review"
    );
    until_state(&harness, TASK_WORKER, WorkerState::Stopped).await;
    only_the_workers_run_cancelled(&harness, &worker_run, &review_run).await;
}

/// A run in a task workspace that another agent's worker owns now, as after an adoption, is a run of the owner's stop though the owner did not ask for it; the stop of an agent that neither asked for a run nor owns its workspace names no run.
#[tokio::test]
async fn a_stop_names_a_run_of_the_workspace_its_worker_owns_and_no_other() {
    let fx = Fixture::new().await;
    let author = fx.agent("frontend").await;
    let owner = fx.agent("backend").await;
    let bystander = AgentName::parse("review").unwrap();
    fx.agent(bystander.as_str()).await;
    fx.workspaces()
        .create_workspace(&author, t(1))
        .await
        .unwrap();
    fx.write(
        1,
        "fold-checks.toml",
        "[[check]]\nname = \"slow\"\nrun = \"sleep 600\"\n",
    );
    fx.write(1, "src/lib.rs", "pub fn a() {}\n");
    let Started::Running { run, workspace, .. } =
        fx.reviews().run_checks(&author, t(1)).await.unwrap()
    else {
        panic!("expected a run");
    };
    let Actor::Agent(owning) = &owner else {
        panic!("expected an agent");
    };
    let adopted = fx
        .handle
        .store
        .write(async |tx| {
            let agent = agents::find_agent(tx.conn(), &owning.agent).await?.unwrap();
            let worker = agents::find_worker(tx.conn(), agent.id, &owning.worker)
                .await?
                .unwrap();
            workspaces::set_worker(tx, workspace, worker.id).await
        })
        .await
        .unwrap();
    assert!(adopted);
    let lead = human("tanim");

    let none = fx
        .reviews()
        .cancel_check_runs(&lead, CancelTarget::Worker(bystander))
        .await
        .unwrap();
    assert!(none.is_empty(), "{none:?}");
    let cancelled = fx
        .reviews()
        .cancel_check_runs(&lead, CancelTarget::Worker(owning.agent.clone()))
        .await
        .unwrap();
    assert_eq!(cancelled, vec![run]);
}
