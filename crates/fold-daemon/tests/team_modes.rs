#![cfg(test)]

use axum::http::{Method, StatusCode};
use fold_core::policy::TeamMode;
use fold_core::roles::Role;
use fold_core::{Actor, AgentName, WorkerName, WorkerState, codes};
use fold_store::testing::eventually;
use serde_json::{Value, json};

use crate::common::acceptance::{Harness, SLUG, WAIT};
use crate::common::roles::give_role;
use crate::worker_resume::{MAIN, TASK_WORKER, until_runs, until_state};
use crate::workers_support::FakeClaude;

/// Area `web` over label `ui` with no lead, area `api` over label `srv` with its lead, and tasks `T-1` and `T-2` of `web`, `T-3` of `api` and `T-4` without an area label.
async fn two_areas(fake: &FakeClaude) -> Harness {
    let mut harness = Harness::start_with_launcher(fake.launcher.clone()).await;
    harness.make_main(MAIN).await;
    for (area, label) in [("web", "ui"), ("api", "srv")] {
        harness
            .call(
                MAIN,
                "create_label",
                json!({"name": label, "color": "sage"}),
            )
            .await;
        harness
            .call(MAIN, "define_area", json!({"name": area, "label": label}))
            .await;
    }
    for (title, labels) in [
        ("Draw the page", json!(["ui"])),
        ("Draw the card", json!(["ui"])),
        ("Serve the page", json!(["srv"])),
        ("Tidy", json!([])),
    ] {
        harness
            .call(
                MAIN,
                "create_task",
                json!({"title": title, "labels": labels}),
            )
            .await;
    }
    harness
        .call(
            MAIN,
            "start_worker",
            json!({"role": "area_lead", "area": "api"}),
        )
        .await;
    harness.connect("api-lead").await;
    harness
}

async fn set_mode(harness: &Harness, mode: &str) -> Value {
    let (status, body) = harness
        .socket(
            Method::PUT,
            &format!("/api/v1/projects/{SLUG}/team-mode"),
            Some(&json!({"mode": mode})),
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    body
}

fn direct(task: &str) -> Value {
    json!({"role": "task_worker", "tasks": [task], "queue": false})
}

pub fn agent_actor(name: &str) -> Actor {
    let worker = WorkerName::parse(name).unwrap();
    Actor::Agent(fold_core::actor::AgentActor {
        agent: worker.agent(),
        worker,
        tags: Vec::new(),
    })
}

#[tokio::test]
async fn the_main_agent_starts_a_task_worker_only_in_the_compact_team_and_only_without_a_lead() {
    let fake = FakeClaude::new("result");
    let harness = two_areas(&fake).await;

    let listed = harness.call(MAIN, "list_workers", json!({})).await;
    assert_eq!(
        listed["team_mode"], "standard",
        "the default is the standard team"
    );
    let refused = harness.refused(MAIN, "start_worker", direct("T-1")).await;
    assert_eq!(refused["code"], codes::WORKER_START_DENIED);
    assert!(
        refused["hint"]
            .as_str()
            .unwrap()
            .contains("Settings → Agents"),
        "{refused}"
    );

    let chosen = set_mode(&harness, "compact").await;
    assert_eq!(chosen["mode"], "compact");
    assert_eq!(chosen["set_by"], "human:ana");
    let (_, workers) = harness
        .socket(
            Method::GET,
            &format!("/api/v1/projects/{SLUG}/workers"),
            None,
        )
        .await;
    assert_eq!(workers["team"]["mode"], "compact");
    let listed = harness.call(MAIN, "list_workers", json!({})).await;
    assert_eq!(listed["team_mode"], "compact");

    let led = harness.refused(MAIN, "start_worker", direct("T-3")).await;
    assert_eq!(led["code"], codes::WORKER_START_DENIED);
    assert_eq!(led["details"]["lead"], "api-lead");
    assert!(led["hint"].as_str().unwrap().contains("send_message"));
    let unlabelled = harness.refused(MAIN, "start_worker", direct("T-4")).await;
    assert_eq!(unlabelled["code"], codes::TASK_OUTSIDE_AREA);
    let mixed = harness
        .refused(
            MAIN,
            "start_worker",
            json!({"role": "task_worker", "tasks": ["T-1", "T-3"], "queue": false}),
        )
        .await;
    assert_eq!(mixed["code"], codes::TASK_OUTSIDE_AREA);
    let named = harness
        .refused(
            MAIN,
            "start_worker",
            json!({"role": "task_worker", "tasks": ["T-1"], "area": "web", "queue": false}),
        )
        .await;
    assert_eq!(named["code"], codes::INVALID_REQUEST);

    let started = harness.call(MAIN, "start_worker", direct("T-1")).await;
    assert_eq!(started["worker"]["name"], TASK_WORKER);
    assert_eq!(started["worker"]["area"], "web");
    let task = harness.call(MAIN, "get_task", json!({"id": "T-1"})).await;
    assert_eq!(
        task["claim"]["holder"], TASK_WORKER,
        "one implementation claim, given at the start"
    );
    let runs = until_runs(&fake, TASK_WORKER, 1).await;
    assert!(
        runs[0].stdin[1].contains("frontend started you in the compact team"),
        "{}",
        runs[0].stdin[1]
    );

    let reviewer = harness
        .refused(
            MAIN,
            "start_worker",
            json!({"role": "reviewer", "proposals": ["P-1"]}),
        )
        .await;
    assert_eq!(
        reviewer["code"],
        codes::WORKER_START_DENIED,
        "review stays with the review lead"
    );
}

#[tokio::test]
async fn only_a_human_chooses_the_team_mode_and_a_repeated_choice_changes_nothing() {
    let fake = FakeClaude::new("result");
    let harness = two_areas(&fake).await;
    let agents = harness.handle.agents();
    for name in [MAIN, "api-lead"] {
        let refused = agents
            .set_team_mode(&agent_actor(name), TeamMode::Compact)
            .await
            .unwrap_err();
        let fold_daemon::services::agents::AgentError::Fold(refused) = refused else {
            panic!("{name}: {refused:?}");
        };
        assert_eq!(refused.code(), codes::HUMAN_REQUIRED, "{name}");
        assert!(
            refused.hint().unwrap().contains("Settings → Agents"),
            "{name}"
        );
    }
    set_mode(&harness, "compact").await;
    set_mode(&harness, "compact").await;
    set_mode(&harness, "standard").await;
    let changes: Vec<Value> = harness
        .events()
        .await
        .into_iter()
        .filter(|event| event.kind == "team_mode.changed")
        .map(|event| event.data)
        .collect();
    assert_eq!(
        changes,
        [
            json!({"mode": "compact", "old": "standard"}),
            json!({"mode": "standard", "old": "compact"}),
        ]
    );
    let rows: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM team_modes")
        .fetch_one(harness.handle.store.read())
        .await
        .unwrap();
    assert_eq!(rows, 2, "each change is kept, a repeated choice adds none");
    let (status, body) = harness
        .socket(
            Method::PUT,
            &format!("/api/v1/projects/{SLUG}/team-mode"),
            Some(&json!({"mode": "solo"})),
        )
        .await;
    assert_eq!(status, StatusCode::BAD_REQUEST, "{body}");
}

#[tokio::test]
async fn a_waiting_direct_start_drops_once_the_team_is_standard_again_and_a_running_worker_keeps_running()
 {
    let fake = FakeClaude::new("result");
    let harness = two_areas(&fake).await;
    let config = std::path::Path::new(harness.root()).join(".fold/config.toml");
    std::fs::write(&config, "[workers]\ntask_worker = 1\n").unwrap();
    set_mode(&harness, "compact").await;
    harness.call(MAIN, "start_worker", direct("T-1")).await;
    until_state(&harness, TASK_WORKER, WorkerState::Idle).await;
    let queued = harness
        .call(
            MAIN,
            "start_worker",
            json!({"role": "task_worker", "tasks": ["T-2"], "queue": true}),
        )
        .await;
    assert_eq!(queued["queued"], true, "{queued}");

    set_mode(&harness, "standard").await;
    let dropped = eventually(WAIT, async || {
        harness
            .events()
            .await
            .into_iter()
            .find(|event| event.kind == "worker.queued_start_dropped")
            .ok_or(())
    })
    .await;
    assert_eq!(dropped.data["tasks"], json!(["T-2"]), "{:?}", dropped.data);
    let listed = harness.call(MAIN, "list_workers", json!({})).await;
    assert_eq!(listed["queue"], json!([]));
    let running = listed["workers"]
        .as_array()
        .unwrap()
        .iter()
        .find(|worker| worker["name"] == TASK_WORKER)
        .unwrap()
        .clone();
    assert_eq!(running["state"], "idle", "{running}");
    let refused = harness.refused(MAIN, "start_worker", direct("T-2")).await;
    assert_eq!(refused["code"], codes::WORKER_START_DENIED);
}

#[tokio::test]
async fn the_compact_team_and_the_coordinator_of_a_direct_worker_outlive_a_daemon_restart() {
    let fake = FakeClaude::new("init").lost_sessions();
    let mut harness = two_areas(&fake).await;
    set_mode(&harness, "compact").await;
    harness.call(MAIN, "start_worker", direct("T-1")).await;
    until_runs(&fake, TASK_WORKER, 1).await;
    harness.stop().await;

    harness.start_again().await;
    harness.connect(MAIN).await;
    let listed = harness.call(MAIN, "list_workers", json!({})).await;
    assert_eq!(listed["team_mode"], "compact");
    let runs = until_runs(&fake, TASK_WORKER, 3).await;
    let fresh = &runs[2];
    assert!(
        !fresh.has("--resume"),
        "the session was gone, so it starts fresh"
    );
    assert!(
        fresh.stdin[1].contains("frontend started you in the compact team"),
        "{}",
        fresh.stdin[1]
    );
    let task = harness.call(MAIN, "get_task", json!({"id": "T-1"})).await;
    assert_eq!(task["claim"]["holder"], TASK_WORKER);
    let started_by = sqlx::query_scalar::<_, String>(
        "SELECT p.started_by FROM worker_processes p JOIN agents a ON a.id = p.agent_id WHERE a.name = ?1",
    )
    .bind(TASK_WORKER)
    .fetch_one(harness.handle.store.read())
    .await
    .unwrap();
    assert_eq!(AgentName::parse(&started_by).unwrap().as_str(), MAIN);
}

#[tokio::test]
async fn the_main_agent_never_claims_the_review_of_work_it_started_and_restarts_it_after_the_team_is_standard_again()
 {
    let fake = FakeClaude::new("result");
    let mut harness = two_areas(&fake).await;
    give_role(&harness.handle.store, "review", Role::Reviewer, None).await;
    set_mode(&harness, "compact").await;
    harness.call(MAIN, "start_worker", direct("T-1")).await;
    until_state(&harness, TASK_WORKER, WorkerState::Idle).await;
    harness.connect(TASK_WORKER).await;
    let work = harness.start_work(TASK_WORKER, "T-1").await;
    work.write(&[("web/page.txt", "Page\n")]);
    let proposal = harness.propose(TASK_WORKER, &work, "Draw the page").await;

    let refused = harness
        .refused(MAIN, "claim_review", json!({"id": proposal}))
        .await;
    assert_eq!(refused["code"], codes::AUTHOR_CANNOT_REVIEW, "{refused}");
    assert!(
        refused["hint"]
            .as_str()
            .unwrap()
            .contains("send_message to the review lead"),
        "{refused}"
    );
    let claims: i64 = sqlx::query_scalar(
        "SELECT COUNT(*) FROM claims WHERE kind = 'review' AND released_at IS NULL",
    )
    .fetch_one(harness.handle.store.read())
    .await
    .unwrap();
    assert_eq!(claims, 0, "the claim stays free for a reviewer");

    set_mode(&harness, "standard").await;
    harness
        .call(MAIN, "restart_worker", json!({"name": TASK_WORKER}))
        .await;
    until_runs(&fake, TASK_WORKER, 2).await;
    let refused = harness
        .refused(
            MAIN,
            "submit_review",
            json!({"id": proposal, "version": 1, "verdict": "approve", "body": "Looks right."}),
        )
        .await;
    assert_eq!(
        refused["code"],
        codes::AUTHOR_CANNOT_REVIEW,
        "a restart keeps who started the worker: {refused}"
    );

    harness.give_review("review", &proposal).await;
    harness.approve(&proposal).await;
}

#[tokio::test]
async fn in_the_standard_team_the_main_agent_approves_the_work_of_a_worker_an_area_lead_started_and_restarted()
 {
    let fake = FakeClaude::new("result");
    let mut harness = two_areas(&fake).await;
    let worker = "api-worker";
    harness
        .call(
            "api-lead",
            "start_worker",
            json!({"role": "task_worker", "tasks": ["T-3"], "name": worker, "queue": false}),
        )
        .await;
    until_state(&harness, worker, WorkerState::Idle).await;
    harness
        .call("api-lead", "restart_worker", json!({"name": worker}))
        .await;
    until_runs(&fake, worker, 2).await;
    harness.connect(worker).await;
    let work = harness.start_work(worker, "T-3").await;
    work.write(&[("api/serve.txt", "Serve\n")]);
    let proposal = harness.propose(worker, &work, "Serve the page").await;

    let refused = harness
        .refused(
            "api-lead",
            "submit_review",
            json!({"id": proposal, "version": 1, "verdict": "approve", "body": "Looks right."}),
        )
        .await;
    assert_eq!(
        refused["code"],
        codes::INTEGRATOR_REQUIRED,
        "an area lead never decided a review, whoever started the worker: {refused}"
    );
    harness
        .call(
            "api-lead",
            "submit_review",
            json!({"id": proposal, "version": 1, "verdict": "comment", "body": "Check the header."}),
        )
        .await;
    let approved = harness
        .call(
            MAIN,
            "submit_review",
            json!({"id": proposal, "version": 1, "verdict": "approve", "body": "Looks right."}),
        )
        .await;
    assert_eq!(approved["verdict"], "approve", "{approved}");
}
