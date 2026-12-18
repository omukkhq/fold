#![cfg(test)]

use std::time::Duration;

use fold_core::reviews::checks::{RunReason, RunState};
use fold_core::{Actor, CheckRunId, FoldError, codes};
use fold_daemon::services::reviews::Proposed;
use fold_store::testing::eventually;
use serde_json::json;

use crate::checks::{PASSING, ended, running, workspace_with_checks};
use crate::common::intents::Covering as _;
use crate::reviews_support::{Fixture, by, details, names, p, refusal, register, t};

const WAIT: Duration = Duration::from_secs(30);

const FAILING: &str = "[[check]]\nname = \"unit\"\nrun = \"echo broken; exit 3\"\n";

/// The bodies of fold's messages to the main worker of `agent`, oldest first.
async fn told(fx: &Fixture, agent: &str) -> Vec<String> {
    sqlx::query_scalar(
        "SELECT m.body FROM messages m
         JOIN message_recipients r ON r.message_id = m.id
         JOIN workers w ON w.id = r.worker_id
         WHERE m.sender_kind = 'fold' AND w.name = ?1
         ORDER BY m.number",
    )
    .bind(agent)
    .fetch_all(fx.project.store().read())
    .await
    .unwrap()
}

/// Runs the checks of `T-1` as `frontend` and waits for the run's end.
async fn run_once(fx: &Fixture) -> (CheckRunId, RunState, Option<RunReason>) {
    let run = running(
        fx.reviews
            .run_checks(&by(&fx.frontend.worker), t(1))
            .await
            .unwrap(),
    );
    let view = ended(&fx.reviews, run).await;
    (run, view.run.state, view.run.reason)
}

#[tokio::test]
async fn a_second_identical_failure_tells_and_a_third_run_is_refused_until_the_files_change() {
    let fx = Fixture::new().await;
    register(&fx.agents, "boss", &["main"]).await;
    workspace_with_checks(&fx, FAILING).await;
    let before = fx.last_seq().await;
    let (first, state, reason) = run_once(&fx).await;
    assert_eq!(
        (state, reason),
        (RunState::Failed, Some(RunReason::CheckFailed))
    );
    assert!(!names(&fx.events_after(before).await).contains(&"checks.repeated_failure"));
    let (second, _, _) = run_once(&fx).await;
    let events = fx.events_after(before).await;
    let repeated: Vec<_> = events
        .iter()
        .filter(|event| event.event_type.as_str() == "checks.repeated_failure")
        .collect();
    assert_eq!(repeated.len(), 1);
    assert_eq!(repeated[0].task, Some(t(1)));
    assert_eq!(
        repeated[0].data,
        json!({
            "runs": [first.to_string(), second.to_string()],
            "checks": ["unit"],
            "count": 2,
        })
    );
    let worker = told(&fx, "frontend").await;
    let stop = worker
        .iter()
        .find(|body| body.contains("failed the same way 2 times"))
        .unwrap();
    assert!(
        stop.contains("fold refuses another run of these files by run_checks, create_proposal or update_proposal"),
        "{stop}"
    );
    let lead = told(&fx, "boss").await;
    assert_eq!(lead.len(), 1, "{lead:?}");
    assert!(lead[0].contains("@frontend"), "{}", lead[0]);

    let third = refusal(fx.reviews.run_checks(&by(&fx.frontend.worker), t(1)).await);
    assert_eq!(third.code(), codes::CHECKS_REPEATED_FAILURE);
    assert_eq!(
        details(&third)["runs"],
        json!([first.to_string(), second.to_string()])
    );
    assert_eq!(details(&third)["checks"], json!(["unit"]));
    // `frontend` leads an area in this fixture, so its step is a worker of its own or the humans.
    assert!(third.hint().unwrap().contains("start_worker"), "{third:?}");

    fx.write("src/lib.rs", "pub fn changed() {}\n");
    let (_, state, _) = run_once(&fx).await;
    assert_eq!(state, RunState::Failed);
    let events = fx.events_after(before).await;
    assert_eq!(
        names(&events)
            .iter()
            .filter(|name| **name == "checks.repeated_failure")
            .count(),
        1
    );
}

#[tokio::test]
async fn a_known_flaky_check_never_refuses_a_run() {
    let fx = Fixture::new().await;
    let gate = tempfile::tempdir().unwrap();
    let gate = gate.path().join("pass");
    let flaky = format!(
        "[[check]]\nname = \"unit\"\nrun = \"test -e '{}'\"\n",
        gate.display()
    );
    workspace_with_checks(&fx, &flaky).await;
    let before = fx.last_seq().await;
    assert_eq!(run_once(&fx).await.1, RunState::Failed);
    std::fs::write(&gate, "").unwrap();
    assert_eq!(run_once(&fx).await.1, RunState::Passed);
    std::fs::remove_file(&gate).unwrap();
    assert_eq!(run_once(&fx).await.1, RunState::Failed);
    assert_eq!(run_once(&fx).await.1, RunState::Failed);
    let events = fx.events_after(before).await;
    let kinds = names(&events);
    assert!(kinds.contains(&"checks.flaky"));
    assert!(!kinds.contains(&"checks.repeated_failure"));
    assert_eq!(run_once(&fx).await.1, RunState::Failed);
}

#[tokio::test]
async fn a_failed_setup_is_an_outage_that_never_refuses_a_run() {
    let fx = Fixture::new().await;
    workspace_with_checks(
        &fx,
        "[setup]\nrun = \"exit 1\"\n[[check]]\nname = \"unit\"\nrun = \"exit 3\"\n",
    )
    .await;
    for _ in 0..3 {
        let (_, state, reason) = run_once(&fx).await;
        assert_eq!(
            (state, reason),
            (RunState::Failed, Some(RunReason::SetupFailed))
        );
    }
}

#[tokio::test]
async fn only_the_owning_worker_reaches_the_repeat_refusal() {
    let fx = Fixture::new().await;
    workspace_with_checks(&fx, FAILING).await;
    run_once(&fx).await;
    run_once(&fx).await;
    let refused = refusal(fx.reviews.run_checks(&by(&fx.frontend.worker), t(1)).await);
    assert_eq!(refused.code(), codes::CHECKS_REPEATED_FAILURE);
    // A human never owns a task workspace, so the owner rule refuses it before the repeat rule.
    let human = refusal(
        fx.reviews
            .run_checks(&crate::reviews_support::human(), t(1))
            .await,
    );
    assert_eq!(human.code(), codes::NOT_WORKSPACE_OWNER);
    let system = refusal(fx.reviews.run_checks(&Actor::System, t(1)).await);
    assert_eq!(system.code(), codes::NOT_WORKSPACE_OWNER);
}

fn checking(proposed: Proposed) -> CheckRunId {
    match proposed {
        Proposed::Checking { run, .. } => run,
        Proposed::Made(detail) => panic!("expected a run, got {}", detail.summary.id),
    }
}

/// The repeat refusal of a call that started no run: it names `runs` and the failed `unit`, and the project still holds only `runs`.
async fn assert_refused_without_a_run(fx: &Fixture, refused: &FoldError, runs: &[CheckRunId]) {
    assert_eq!(
        refused.code(),
        codes::CHECKS_REPEATED_FAILURE,
        "{refused:?}"
    );
    let named: Vec<String> = runs.iter().map(ToString::to_string).collect();
    assert_eq!(details(refused)["runs"], json!(named));
    assert_eq!(details(refused)["checks"], json!(["unit"]));
    assert!(
        refused.hint().unwrap().contains("start_worker"),
        "{refused:?}"
    );
    let stored = fx.count("SELECT COUNT(*) FROM check_runs").await;
    assert_eq!(stored, i64::try_from(runs.len()).unwrap());
    let started = fx
        .count("SELECT COUNT(*) FROM events WHERE type = 'checks.started'")
        .await;
    assert_eq!(started, stored);
}

#[tokio::test]
async fn create_proposal_cannot_run_files_that_run_checks_failed_twice() {
    let fx = Fixture::new().await;
    workspace_with_checks(&fx, FAILING).await;
    let (first, _, _) = run_once(&fx).await;
    let (second, _, _) = run_once(&fx).await;
    let refused = refusal(
        fx.reviews
            .create_proposal_covering(&by(&fx.frontend.worker), t(1), "Add checks", None)
            .await,
    );
    assert_refused_without_a_run(&fx, &refused, &[first, second]).await;
}

#[tokio::test]
async fn two_failed_proposal_gates_refuse_a_third_create_proposal_and_run_checks() {
    let fx = Fixture::new().await;
    workspace_with_checks(&fx, FAILING).await;
    let author = by(&fx.frontend.worker);
    let before = fx.last_seq().await;
    let mut runs = Vec::new();
    for _ in 0..2 {
        let run = checking(
            fx.reviews
                .create_proposal_covering(&author, t(1), "Add checks", None)
                .await
                .unwrap(),
        );
        assert_eq!(ended(&fx.reviews, run).await.run.state, RunState::Failed);
        runs.push(run);
    }
    let events = fx.events_after(before).await;
    let repeated: Vec<_> = events
        .iter()
        .filter(|event| event.event_type.as_str() == "checks.repeated_failure")
        .collect();
    assert_eq!(repeated.len(), 1);
    assert_eq!(repeated[0].data["count"], 2);
    let worker = told(&fx, "frontend").await;
    assert!(
        worker
            .iter()
            .any(|body| body.contains("failed the same way 2 times")),
        "{worker:?}"
    );

    let refused = refusal(
        fx.reviews
            .create_proposal_covering(&author, t(1), "Add checks", None)
            .await,
    );
    assert_refused_without_a_run(&fx, &refused, &runs).await;
    let refused = refusal(fx.reviews.run_checks(&author, t(1)).await);
    assert_refused_without_a_run(&fx, &refused, &runs).await;
}

#[tokio::test]
async fn two_failed_updates_refuse_a_third_update_proposal() {
    let fx = Fixture::new().await;
    workspace_with_checks(&fx, &PASSING.replace("\"test\"", "\"unit\"")).await;
    let author = by(&fx.frontend.worker);
    let run = checking(
        fx.reviews
            .create_proposal_covering(&author, t(1), "Add checks", None)
            .await
            .unwrap(),
    );
    assert_eq!(ended(&fx.reviews, run).await.run.state, RunState::Passed);
    eventually(WAIT, async || {
        fx.reviews
            .get_proposal(p(1), None)
            .await
            .map(|_| ())
            .map_err(|_| "no proposal")
    })
    .await;
    std::fs::remove_file(fx.task_dir().join("src/lib.rs")).unwrap();
    let mut runs = vec![run];
    for _ in 0..2 {
        let run = checking(
            fx.reviews
                .update_proposal_covering(&author, p(1), None)
                .await
                .unwrap(),
        );
        assert_eq!(ended(&fx.reviews, run).await.run.state, RunState::Failed);
        runs.push(run);
    }
    let refused = refusal(
        fx.reviews
            .update_proposal_covering(&author, p(1), None)
            .await,
    );
    assert_eq!(
        refused.code(),
        codes::CHECKS_REPEATED_FAILURE,
        "{refused:?}"
    );
    assert_eq!(
        details(&refused)["runs"],
        json!([runs[1].to_string(), runs[2].to_string()])
    );
    assert_eq!(fx.count("SELECT COUNT(*) FROM check_runs").await, 3);
    let detail = fx.reviews.get_proposal(p(1), None).await.unwrap();
    assert_eq!(detail.summary.current_version, 1);
}

#[tokio::test]
async fn a_chain_is_told_when_its_check_stops_counting_as_flaky_during_a_run() {
    let fx = Fixture::new().await;
    let gates = tempfile::tempdir().unwrap();
    let (go, pass) = (gates.path().join("go"), gates.path().join("pass"));
    let checks = format!(
        "[[check]]\nname = \"unit\"\nrun = \"until [ -e '{}' ]; do sleep 0.05; done; test -e '{}'\"\n",
        go.display(),
        pass.display()
    );
    workspace_with_checks(&fx, &checks).await;
    std::fs::write(&go, "").unwrap();
    assert_eq!(run_once(&fx).await.1, RunState::Failed);
    std::fs::write(&pass, "").unwrap();
    assert_eq!(run_once(&fx).await.1, RunState::Passed);
    std::fs::remove_file(&pass).unwrap();
    fx.write("src/lib.rs", "pub fn other() {}\n");
    let before = fx.last_seq().await;
    let (first, _, _) = run_once(&fx).await;
    let (second, _, _) = run_once(&fx).await;
    assert!(!names(&fx.events_after(before).await).contains(&"checks.repeated_failure"));

    std::fs::remove_file(&go).unwrap();
    let third = running(
        fx.reviews
            .run_checks(&by(&fx.frontend.worker), t(1))
            .await
            .unwrap(),
    );
    fx.advance(15 * 24 * 60);
    std::fs::write(&go, "").unwrap();
    assert_eq!(ended(&fx.reviews, third).await.run.state, RunState::Failed);
    let events = fx.events_after(before).await;
    let repeated: Vec<_> = events
        .iter()
        .filter(|event| event.event_type.as_str() == "checks.repeated_failure")
        .collect();
    assert_eq!(repeated.len(), 1);
    assert_eq!(
        repeated[0].data,
        json!({
            "runs": [first.to_string(), second.to_string(), third.to_string()],
            "checks": ["unit"],
            "count": 3,
        })
    );
    let refused = refusal(fx.reviews.run_checks(&by(&fx.frontend.worker), t(1)).await);
    assert_eq!(refused.code(), codes::CHECKS_REPEATED_FAILURE);
}
