#![cfg(test)]

use std::time::Duration;

use axum::http::{Method, StatusCode};
use fold_core::WorkerState;
use fold_daemon::services::tasks::{FOLD, HUMANS, WaitKind};
use fold_store::testing::eventually;
use serde_json::{Value, json};

use crate::acceptance_48_reviewer_fixes_a_conflict::{
    LEAD, SECOND_REVIEWER, approved_by_a_reviewer, told, two_conflicting_proposals,
};
use crate::auto_integrate::{approve, reviewer};
use crate::common::acceptance::{HUMAN, Harness, SLUG, WAIT};
use crate::common::intents::Covering as _;
use crate::proposal_tools_support::{Fixture, human, t};
use crate::worker_park::parked_worker;
use crate::worker_resume::{MAIN, REVIEWER, TASK_WORKER, task_worker_for, until_runs, until_state};
use crate::workers_support::{FakeClaude, fixture};

fn path(rest: &str) -> String {
    format!("/api/v1/projects/{SLUG}{rest}")
}

/// The `waits_for` of `task` as `agent` reads it with `get_task`.
async fn waits(h: &Harness, agent: &str, task: &str) -> Value {
    h.call(agent, "get_task", json!({"id": task})).await["waits_for"].clone()
}

/// The `waits_for` of `task` on the task route.
async fn waits_on_route(h: &Harness, task: &str) -> Value {
    let (status, view) = h
        .http(Method::GET, &path(&format!("/tasks/{task}")), None, HUMAN)
        .await;
    assert_eq!(status, StatusCode::OK, "{view}");
    view["waits_for"].clone()
}

/// The kind, item, next and position of a `waits_for`; `since` must be a time.
fn shape(wait: &Value) -> (&str, &str, &str, Value) {
    assert!(wait["since"].as_i64().is_some_and(|at| at > 0), "{wait}");
    (
        wait["kind"].as_str().unwrap(),
        wait["item"].as_str().unwrap(),
        wait["next"].as_str().unwrap(),
        wait["position"].clone(),
    )
}

/// `waits_for` of `task` read by `agent` once its kind is `kind`.
async fn until_kind(h: &Harness, agent: &str, task: &str, kind: &str) -> Value {
    eventually(WAIT, async || {
        let wait = waits(h, agent, task).await;
        if wait["kind"] == kind {
            Ok(wait)
        } else {
            Err(wait)
        }
    })
    .await
}

#[tokio::test]
async fn a_task_waits_for_its_prerequisite_and_then_for_the_hold_upstream() {
    let h = Harness::start().await;
    let api = h.create_task("frontend", "Build the API").await;
    let created = h
        .call(
            "backend",
            "create_task",
            json!({"title": "Show the API", "labels": Harness::work_labels_of("backend"), "needs": [api]}),
        )
        .await;
    let page = created["id"].as_str().unwrap().to_owned();
    assert_eq!(
        waits(&h, "backend", &api).await,
        Value::Null,
        "Todo, nobody started it"
    );

    let wait = waits(&h, "backend", &page).await;
    assert_eq!(
        shape(&wait),
        ("dependency", api.as_str(), "frontend", Value::Null),
        "the lead of the prerequisite's area acts next"
    );
    assert_eq!(
        waits_on_route(&h, &page).await,
        wait,
        "the route says the same"
    );

    let (status, held) = h
        .http(
            Method::PUT,
            &path(&format!("/tasks/{api}/hold")),
            Some(&json!({"reason": "Wait for the schema review"})),
            HUMAN,
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{held}");
    assert_eq!(held["waits_for"]["kind"], "hold", "{held}");
    for task in [&api, &page] {
        let wait = waits(&h, "backend", task).await;
        assert_eq!(
            shape(&wait),
            ("hold", api.as_str(), HUMANS, Value::Null),
            "{task}"
        );
    }
}

#[tokio::test]
async fn an_ask_about_the_task_waits_for_the_human_it_asks() {
    let h = Harness::start().await;
    let task = h.create_task("frontend", "Build the API").await;
    let ask = h
        .send_with(
            "frontend",
            json!({"to": [format!("human:{HUMAN}")], "body": "Which port?", "asks_human": true, "task": task}),
        )
        .await;
    let wait = waits(&h, "frontend", &task).await;
    assert_eq!(
        shape(&wait),
        ("ask", ask.as_str(), "human:ana", Value::Null)
    );
}

#[tokio::test]
async fn a_reviewers_ask_about_the_open_proposal_waits_for_the_human_it_asks() {
    let h = Harness::start().await;
    let task = h.create_task("frontend", "Build the API").await;
    let work = h.start_work("frontend", &task).await;
    work.write(&[("src/api.rs", "pub fn api() {}\n")]);
    let proposal = h.propose("frontend", &work, "Build the API").await;
    h.give_review("review", &proposal).await;
    let ask = h
        .send_with(
            "review",
            json!({"to": [format!("human:{HUMAN}")], "body": "Which port?", "asks_human": true, "proposal": proposal}),
        )
        .await;
    let wait = waits(&h, "frontend", &task).await;
    assert_eq!(
        shape(&wait),
        ("ask", ask.as_str(), "human:ana", Value::Null),
        "the ask names only the proposal, not the task"
    );
}

#[tokio::test]
async fn an_open_proposal_waits_for_its_reviewer_and_after_a_request_for_changes_for_its_author() {
    let h = Harness::start().await;
    let task = h.create_task("frontend", "Build the API").await;
    let work = h.start_work("frontend", &task).await;
    work.write(&[("src/api.rs", "pub fn api() {}\n")]);
    let proposal = h.propose("frontend", &work, "Build the API").await;
    let wait = waits(&h, "frontend", &task).await;
    assert_eq!(
        shape(&wait),
        ("review_turn", proposal.as_str(), HUMANS, Value::Null),
        "no reviewer, review lead or main agent yet"
    );

    h.give_review("review", &proposal).await;
    let wait = waits(&h, "frontend", &task).await;
    assert_eq!(shape(&wait).2, "review", "the review claim holder");

    let version = h.version_of("review", &proposal).await;
    h.call(
        "review",
        "submit_review",
        json!({"id": proposal, "version": version, "verdict": "request_changes", "body": "Name the port."}),
    )
    .await;
    let wait = waits(&h, "frontend", &task).await;
    assert_eq!(
        shape(&wait),
        ("review_turn", proposal.as_str(), "frontend", Value::Null),
        "the author's claim holder"
    );
}

#[tokio::test]
async fn an_approved_proposal_waits_at_its_place_in_the_integration_queue() {
    let fx = Fixture::new().await;
    let review = reviewer(&fx, "review").await;
    let frontend = fx.agent("frontend").await;
    let backend = fx.agent("backend").await;
    fx.proposal(&frontend, 1, "pub fn y() {}\n").await;
    fx.workspaces()
        .create_workspace(&backend, t(2))
        .await
        .unwrap();
    fx.write(2, "README.md", "# demo, exported\n");
    fx.reviews()
        .create_proposal_covering(&backend, t(2), "Export it", None)
        .await
        .unwrap()
        .detail()
        .unwrap();
    approve(&fx, &review, 2).await;
    approve(&fx, &review, 1).await;

    let wait = fx.reviews().waits_for(t(2)).await.unwrap().unwrap();
    assert_eq!(wait.kind, WaitKind::Integration);
    assert_eq!(wait.item, "P-2");
    assert_eq!(wait.next, FOLD);
    assert_eq!(wait.position, Some(2), "number order");
}

#[tokio::test]
async fn a_marked_task_waits_for_the_named_human_after_the_reviewer_approved() {
    let fx = Fixture::new().await;
    let review = reviewer(&fx, "review").await;
    let frontend = fx.agent("frontend").await;
    fx.reviews()
        .require_human_review(
            &human("tanim"),
            t(1),
            Some(fold_core::HumanName::parse("tanim").unwrap()),
            "touches the billing",
        )
        .await
        .unwrap();
    fx.proposal(&frontend, 1, "pub fn y() {}\n").await;
    let before = fx.reviews().waits_for(t(1)).await.unwrap().unwrap();
    assert_eq!(
        (before.kind, before.next.as_str()),
        (WaitKind::ReviewTurn, HUMANS),
        "a reviewer agent approves first"
    );

    approve(&fx, &review, 1).await;
    let wait = fx.reviews().waits_for(t(1)).await.unwrap().unwrap();
    assert_eq!(wait.kind, WaitKind::HumanMark);
    assert_eq!(wait.item, "P-1");
    assert_eq!(wait.next, "human:tanim");
    assert_eq!(wait.position, None);
}

#[tokio::test]
async fn a_task_of_main_waits_for_the_human_mark_and_then_for_the_main_agents_approval() {
    let mut h = Harness::start_without_leads().await;
    h.make_main("frontend").await;
    h.lead_area("backend").await;
    let created = h
        .call(
            "frontend",
            "create_task",
            json!({"title": "Write the agent notes", "labels": ["main"]}),
        )
        .await;
    let task = created["id"].as_str().unwrap().to_owned();
    let work = h.start_work("frontend", &task).await;
    work.write(&[("AGENTS.md", "# Notes\n")]);
    let proposal = h.propose("frontend", &work, "Write the agent notes").await;
    let wait = waits(&h, "frontend", &task).await;
    assert_eq!(
        shape(&wait),
        ("human_mark", proposal.as_str(), HUMANS, Value::Null)
    );

    let (status, cleared) = h
        .http(
            Method::DELETE,
            &path(&format!("/tasks/{task}/human-review")),
            None,
            HUMAN,
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{cleared}");
    let wait = waits(&h, "frontend", &task).await;
    assert_eq!(
        shape(&wait),
        ("main_approval", proposal.as_str(), "frontend", Value::Null)
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_parked_worker_makes_its_task_wait_for_the_agent_that_parked_it() {
    let fake = FakeClaude::new("result");
    let (h, work) = parked_worker(&fake).await;
    let wait = waits(&h, MAIN, &work.task).await;
    assert_eq!(
        shape(&wait),
        ("worker_parked", TASK_WORKER, "web-lead", Value::Null)
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_permission_question_of_the_claim_holder_waits_for_the_humans() {
    let fake = FakeClaude::new("permission_request");
    let h = task_worker_for(&fake, &["Draw the page"], WorkerState::Working).await;
    let wait = until_kind(&h, MAIN, "T-1", "permission_question").await;
    let (status, list) = h
        .socket(Method::GET, &path("/worker-questions"), None)
        .await;
    assert_eq!(status, StatusCode::OK, "{list}");
    let own = list["items"]
        .as_array()
        .unwrap()
        .iter()
        .find(|question| question["worker"] == TASK_WORKER)
        .expect("the task worker's question")["id"]
        .clone();
    assert_eq!(
        shape(&wait),
        (
            "permission_question",
            own.as_str().unwrap(),
            HUMANS,
            Value::Null
        ),
        "the claim holder's question, not its lead's"
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_queued_task_worker_start_waits_at_its_place() {
    let fake = FakeClaude::new("result");
    let h = task_worker_for(&fake, &["Draw the page"], WorkerState::Idle).await;
    let config = std::path::Path::new(h.root()).join(".fold/config.toml");
    std::fs::write(&config, "[workers]\ntask_worker = 1\n").unwrap();
    let created = h
        .call(
            MAIN,
            "create_task",
            json!({"title": "Draw the menu", "labels": ["ui"]}),
        )
        .await;
    let task = created["id"].as_str().unwrap().to_owned();
    let queued = h
        .call(
            "web-lead",
            "start_worker",
            json!({"role": "task_worker", "tasks": [task], "queue": true}),
        )
        .await;
    assert_eq!(queued["queued"], true, "{queued}");
    let wait = waits(&h, MAIN, &task).await;
    assert_eq!(
        shape(&wait),
        ("queue_position", task.as_str(), FOLD, json!(1))
    );
}

/// The case of a reviewer's conflict fix: the approving reviewer of `P-2` fixes its conflict while the author's worker stays stopped. The task waits for that reviewer, not for a resume of the author, and no place of the author's role is held for one. When the reviewer then requests changes, fold resumes the author and the task waits for it.
#[tokio::test]
async fn a_conflict_that_a_reviewer_fixes_waits_for_that_reviewer_and_owes_the_stopped_author_nothing()
 {
    let fake = FakeClaude::new("result");
    let (mut h, _second) = two_conflicting_proposals(&fake).await;
    approved_by_a_reviewer(&mut h, "P-1", REVIEWER).await;
    approved_by_a_reviewer(&mut h, "P-2", SECOND_REVIEWER).await;
    h.project.clock().advance(Duration::from_secs(1)).unwrap();
    h.call(LEAD, "integrate_proposal", json!({"id": "P-1"}))
        .await;
    let refused = h
        .refused(LEAD, "integrate_proposal", json!({"id": "P-2"}))
        .await;
    assert_eq!(refused["code"], "integration_conflicted", "{refused}");
    until_runs(&fake, SECOND_REVIEWER, 2).await;

    for wait in [
        waits(&h, MAIN, "T-2").await,
        waits_on_route(&h, "T-2").await,
    ] {
        assert_eq!(
            shape(&wait),
            ("review_turn", "P-2", SECOND_REVIEWER, Value::Null),
            "the reviewer that fold gave the conflict to"
        );
    }
    assert_eq!(fixer(&h, "P-2").await, json!(SECOND_REVIEWER));

    std::fs::write(
        std::path::Path::new(h.root()).join(".fold/config.toml"),
        "[workers]\ntask_worker = 1\n",
    )
    .unwrap();
    let task = h
        .call(
            MAIN,
            "create_task",
            json!({"title": "Draw the menu", "labels": ["ui"]}),
        )
        .await["id"]
        .clone();
    let started = h
        .call(
            "web-lead",
            "start_worker",
            json!({"role": "task_worker", "tasks": [task], "queue": false}),
        )
        .await;
    let other = started["worker"]["name"].as_str().unwrap().to_owned();
    let listed = h.call(MAIN, "list_workers", json!({})).await;
    assert!(
        listed.to_string().find("owed_resume").is_none(),
        "no resume is owed: {listed}"
    );
    assert_eq!(
        fake.runs_of(TASK_WORKER).len(),
        1,
        "the author never ran again"
    );

    h.call("web-lead", "stop_worker", json!({"name": other}))
        .await;
    until_state(&h, &other, WorkerState::Stopped).await;
    until_state(&h, SECOND_REVIEWER, WorkerState::Idle).await;
    h.call(
        SECOND_REVIEWER,
        "submit_review",
        json!({"id": "P-2", "version": 1, "verdict": "request_changes", "body": "Pick one name."}),
    )
    .await;
    let runs = until_runs(&fake, TASK_WORKER, 2).await;
    assert!(
        runs[1].stdin[1].contains("Pick one name."),
        "{}",
        runs[1].stdin[1]
    );
    let wait = until_kind(&h, MAIN, "T-2", "review_turn").await;
    assert_eq!(
        shape(&wait),
        ("review_turn", "P-2", TASK_WORKER, Value::Null),
        "once its resume ran, the task waits for the author"
    );
}

/// The `fixer` of the `conflicted_reason` of `proposal` as `get_proposal` shows it.
async fn fixer(h: &Harness, proposal: &str) -> Value {
    h.call(MAIN, "get_proposal", json!({"id": proposal})).await["conflicted_reason"]["fixer"]
        .clone()
}

/// The approving reviewer of `P-2` holds the review claim, but fold cannot resume its session at the conflict, so the review lead gets the conflict. The task waits for the review lead, not for the lost reviewer, until a reviewer that the review lead starts takes the claim over.
#[tokio::test]
async fn a_conflict_whose_reviewer_lost_its_session_waits_for_the_review_lead() {
    let fake = FakeClaude::new("result").lost_sessions();
    let (mut h, _second) = two_conflicting_proposals(&fake).await;
    approved_by_a_reviewer(&mut h, "P-1", REVIEWER).await;
    approved_by_a_reviewer(&mut h, "P-2", SECOND_REVIEWER).await;
    h.project.clock().advance(Duration::from_secs(1)).unwrap();
    h.call(LEAD, "integrate_proposal", json!({"id": "P-1"}))
        .await;
    let refused = h
        .refused(LEAD, "integrate_proposal", json!({"id": "P-2"}))
        .await;
    assert_eq!(refused["code"], "integration_conflicted", "{refused}");
    let lost = eventually(WAIT, async || {
        let row = until_state(&h, SECOND_REVIEWER, WorkerState::Failed).await;
        if row.failed_reason.as_deref() == Some("session_lost") {
            Ok(row)
        } else {
            Err(row.failed_reason)
        }
    })
    .await;
    assert_eq!(lost.agent.as_str(), SECOND_REVIEWER);

    for wait in [
        waits(&h, MAIN, "T-2").await,
        waits_on_route(&h, "T-2").await,
    ] {
        assert_eq!(
            shape(&wait),
            ("review_turn", "P-2", LEAD, Value::Null),
            "the review lead got the conflict"
        );
    }
    assert_eq!(fixer(&h, "P-2").await, Value::Null);

    h.project
        .clock()
        .advance(Duration::from_secs(2 * 60 * 60))
        .unwrap();
    let started = h
        .call(
            LEAD,
            "start_worker",
            json!({"role": "reviewer", "proposals": ["P-2"]}),
        )
        .await;
    let new = started["worker"]["name"].clone();
    assert_ne!(new, json!(SECOND_REVIEWER), "{started}");
    let wait = eventually(WAIT, async || {
        let wait = waits(&h, MAIN, "T-2").await;
        if wait["next"] == new {
            Ok(wait)
        } else {
            Err(wait)
        }
    })
    .await;
    assert_eq!(wait["kind"], "review_turn", "{wait}");
    assert_eq!(
        fixer(&h, "P-2").await,
        new,
        "the reviewer that took the claim"
    );
}

/// A human approves and integrates `P-2` while a reviewer that never approved it holds its review claim: the conflict goes to the review lead, and the task waits for the review lead, not for the claim holder.
#[tokio::test]
async fn a_conflict_of_a_human_approval_waits_for_the_review_lead_while_a_reviewer_holds_the_claim()
{
    let fake = FakeClaude::new("result");
    let (h, _second) = two_conflicting_proposals(&fake).await;
    fold_daemon::services::projects::ensure_human(
        h.project.registry(),
        h.project.clock(),
        &fold_core::HumanName::parse(HUMAN).unwrap(),
    )
    .await
    .unwrap();
    let started = h
        .call(
            LEAD,
            "start_worker",
            json!({"role": "reviewer", "proposals": ["P-2"]}),
        )
        .await;
    let holder = started["worker"]["name"].as_str().unwrap().to_owned();
    let claim = h.call(MAIN, "get_proposal", json!({"id": "P-2"})).await["claim"].clone();
    assert!(claim.to_string().contains(&holder), "{claim}");
    h.project.clock().advance(Duration::from_secs(1)).unwrap();
    let integrate = |proposal: &str| path(&format!("/proposals/{proposal}/integrate"));
    let body = json!({"expected_version": 1});
    let (code, first) = h
        .http(Method::POST, &integrate("P-1"), Some(&body), HUMAN)
        .await;
    assert_eq!(code, StatusCode::OK, "{first}");
    let (code, second) = h
        .http(Method::POST, &integrate("P-2"), Some(&body), HUMAN)
        .await;
    assert_eq!(code, StatusCode::CONFLICT, "{second}");

    for wait in [
        waits(&h, MAIN, "T-2").await,
        waits_on_route(&h, "T-2").await,
    ] {
        assert_eq!(
            shape(&wait),
            ("review_turn", "P-2", LEAD, Value::Null),
            "the review lead got the conflict, not {holder}"
        );
    }
    assert_eq!(fixer(&h, "P-2").await, Value::Null);
}

/// How many notices about the conflict of `P-2` the review lead got, once they are `count`.
async fn lead_conflict_notices(h: &Harness, count: usize) -> usize {
    eventually(WAIT, async || {
        let found = told(h, LEAD)
            .await
            .iter()
            .filter(|message| message.to_string().contains("P-2 v1 for T-2 conflicts"))
            .count();
        if found == count {
            Ok(found)
        } else {
            Err(found)
        }
    })
    .await
}

/// The wait of `T-2` and the `fixer` of `P-2` name `agent`, once the task shows it.
async fn names_for_the_conflict(h: &Harness, agent: &str) {
    let wait = eventually(WAIT, async || {
        let wait = waits(h, MAIN, "T-2").await;
        if wait["next"] == agent {
            Ok(wait)
        } else {
            Err(wait)
        }
    })
    .await;
    assert_eq!(wait["kind"], "review_turn", "{wait}");
    assert_eq!(waits_on_route(h, "T-2").await["next"], agent);
    let named = if agent == LEAD {
        Value::Null
    } else {
        json!(agent)
    };
    assert_eq!(fixer(h, "P-2").await, named);
}

/// fold resumed the approving reviewer of `P-2` for the conflict, and a later start for a message finds its session gone. The review lead is told once, and the task and the proposal name the review lead.
#[tokio::test]
async fn a_conflict_whose_reviewer_loses_its_session_after_the_handoff_goes_to_the_review_lead() {
    let fake = FakeClaude::new("result");
    let (mut h, _second) = two_conflicting_proposals(&fake).await;
    approved_by_a_reviewer(&mut h, "P-1", REVIEWER).await;
    approved_by_a_reviewer(&mut h, "P-2", SECOND_REVIEWER).await;
    h.project.clock().advance(Duration::from_secs(1)).unwrap();
    h.call(LEAD, "integrate_proposal", json!({"id": "P-1"}))
        .await;
    let refused = h
        .refused(LEAD, "integrate_proposal", json!({"id": "P-2"}))
        .await;
    assert_eq!(refused["code"], "integration_conflicted", "{refused}");
    until_runs(&fake, SECOND_REVIEWER, 2).await;
    eventually(WAIT, async || {
        let resumed = h
            .events()
            .await
            .into_iter()
            .any(|event| event.kind == "worker.resumed" && event.data["reason"] == "conflict");
        if resumed { Ok(()) } else { Err(()) }
    })
    .await;
    names_for_the_conflict(&h, SECOND_REVIEWER).await;
    assert_eq!(lead_conflict_notices(&h, 0).await, 0);

    h.call(MAIN, "stop_worker", json!({"name": SECOND_REVIEWER}))
        .await;
    until_state(&h, SECOND_REVIEWER, WorkerState::Stopped).await;
    h.disconnect(SECOND_REVIEWER).await;
    names_for_the_conflict(&h, SECOND_REVIEWER).await;
    let mut lost = fake.launcher.clone();
    lost.env.push((
        "FOLD_FAKE_CLAUDE_LOST".to_owned(),
        fixture("error_result").to_string_lossy().into_owned(),
    ));
    h.handle.workers.set_launcher(lost);
    h.call(
        MAIN,
        "send_message",
        json!({"to": [SECOND_REVIEWER], "body": "Which file did you merge first?"}),
    )
    .await;
    eventually(WAIT, async || {
        let row = until_state(&h, SECOND_REVIEWER, WorkerState::Failed).await;
        if row.failed_reason.as_deref() == Some("session_lost") {
            Ok(())
        } else {
            Err(row.failed_reason)
        }
    })
    .await;

    assert_eq!(lead_conflict_notices(&h, 1).await, 1);
    names_for_the_conflict(&h, LEAD).await;
    h.call(MAIN, "stop_worker", json!({"name": LEAD})).await;
    until_state(&h, LEAD, WorkerState::Stopped).await;
    assert_eq!(lead_conflict_notices(&h, 1).await, 1, "told once");
}

/// The approving reviewer of `P-2` is parked by the review lead before the conflict, so fold does not resume it and tells the review lead. The task and the proposal name the review lead, and the parked reviewer never runs.
#[tokio::test]
async fn a_conflict_whose_approving_reviewer_is_parked_goes_to_the_review_lead() {
    let fake = FakeClaude::new("result");
    let (mut h, _second) = two_conflicting_proposals(&fake).await;
    approved_by_a_reviewer(&mut h, "P-1", REVIEWER).await;
    approved_by_a_reviewer(&mut h, "P-2", SECOND_REVIEWER).await;
    let parked = h
        .call(
            LEAD,
            "stop_worker",
            json!({"name": SECOND_REVIEWER, "wait_for": "my go"}),
        )
        .await;
    assert_eq!(parked["worker"]["parked"]["by"], LEAD, "{parked}");
    h.project.clock().advance(Duration::from_secs(1)).unwrap();
    h.call(LEAD, "integrate_proposal", json!({"id": "P-1"}))
        .await;
    let refused = h
        .refused(LEAD, "integrate_proposal", json!({"id": "P-2"}))
        .await;
    assert_eq!(refused["code"], "integration_conflicted", "{refused}");

    assert_eq!(lead_conflict_notices(&h, 1).await, 1);
    names_for_the_conflict(&h, LEAD).await;
    assert_eq!(fake.runs_of(SECOND_REVIEWER).len(), 1, "it never ran again");
    h.call(MAIN, "stop_worker", json!({"name": LEAD})).await;
    until_state(&h, LEAD, WorkerState::Stopped).await;
    assert_eq!(lead_conflict_notices(&h, 1).await, 1, "told once");
}
