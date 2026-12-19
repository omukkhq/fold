#![cfg(test)]

use axum::http::{Method, StatusCode};
use fold_core::turn_waits::{LIMIT_RERUN_TURN, RESET_MARGIN};
use fold_core::{AgentName, Timestamp, WorkerState};
use fold_daemon::services::agents::{
    GOAL_PAUSE_TURN, PAUSE_TURN, RESTART_TURN, UNREAD_AFTER_RESTART,
};
use fold_store::testing::eventually;
use serde_json::json;
use tempfile::TempDir;

use crate::acceptance_110_a_paused_goal_starts_nothing_until_a_person_resumes_it::{
    LEAD, WORKER, control, two_goals,
};
use crate::common::acceptance::{Harness, WAIT};
use crate::turn_waits::{
    areas, fake_with_turn, limit_turn, read_fixture, set_turn, start_lead, until_idle, until_turns,
    worker,
};
use crate::worker_resume::until_state;
use crate::workers_support::FakeClaude;

pub const MAIN: &str = "frontend";

/// The body of the message the main agent sends the lead.
pub const BODY: &str = "Keep the footer on every page.";

/// A project whose main agent started the area lead of `web`, which runs the turns of `fake`; returns the lead's name.
pub async fn lead_working_on(fake: &FakeClaude) -> (Harness, String) {
    let mut harness = Harness::start_with_launcher(fake.launcher.clone()).await;
    harness.make_main(MAIN).await;
    areas(&harness).await;
    let lead = start_lead(&mut harness, "web").await;
    (harness, lead)
}

/// The main agent's message with [`BODY`] to `lead`; returns its id.
pub async fn send_to(harness: &Harness, lead: &str) -> String {
    harness.send(MAIN, &[lead], BODY).await
}

/// How many stdin lines of each run of `agent` carry [`BODY`], oldest run first.
pub fn carried(fake: &FakeClaude, agent: &str) -> Vec<usize> {
    fake.runs_of(agent)
        .iter()
        .map(|run| run.stdin.iter().filter(|line| line.contains(BODY)).count())
        .collect()
}

/// A notice that a worker's stdin took while a turn was under way proves no more than a queued line: a restart that cuts the process before the turn leaves the message unread, and the resumed turn points to it, so the agent reads it in its inbox and the body goes to stdin only once.
#[tokio::test]
async fn a_message_queued_during_a_turn_that_a_restart_cut_waits_unread_and_the_restart_turn_points_to_it()
 {
    let fake = FakeClaude::new("init");
    let (mut harness, lead) = lead_working_on(&fake).await;
    let message = send_to(&harness, &lead).await;
    eventually(WAIT, async || {
        let seen = carried(&fake, &lead);
        if seen == [1] { Ok(()) } else { Err(seen) }
    })
    .await;

    harness.restart().await;
    let runs = until_turns(&fake, &lead, RESTART_TURN, 1).await;
    let turn = runs[1]
        .stdin
        .iter()
        .find(|line| line.contains(RESTART_TURN))
        .unwrap();
    assert!(turn.contains(UNREAD_AFTER_RESTART), "{turn}");
    assert_eq!(carried(&fake, &lead), [1, 0], "the body went to stdin once");

    harness.connect(&lead).await;
    assert_eq!(harness.inbox(&lead).await, std::slice::from_ref(&message));
    harness
        .call(&lead, "acknowledge_message", json!({"ids": [message]}))
        .await;
    assert!(harness.inbox(&lead).await.is_empty());
}

/// A notice whose turn ended with the model's answer is read: the inbox never lists it again, and a restart tells it no more.
#[tokio::test]
async fn a_message_whose_turn_the_model_answered_is_read_and_a_restart_never_tells_it_again() {
    let fake = FakeClaude::new("result");
    let (mut harness, lead) = lead_working_on(&fake).await;
    until_idle(&harness, &lead, |row| row.turns == 1).await;
    send_to(&harness, &lead).await;
    until_idle(&harness, &lead, |row| row.turns == 2).await;
    assert_eq!(carried(&fake, &lead), [1]);
    assert!(harness.inbox(&lead).await.is_empty());

    harness.restart().await;
    harness.connect(&lead).await;
    assert!(harness.inbox(&lead).await.is_empty());
    let told: usize = carried(&fake, &lead).iter().sum();
    assert_eq!(told, 1, "no start carries the read message again");
    assert!(
        !fake
            .runs_of(&lead)
            .iter()
            .flat_map(|run| run.stdin.iter())
            .any(|line| line.contains(UNREAD_AFTER_RESTART))
    );
}

/// A notice that reached a worker during a usage-limit wait ran into the limit too, so the model never read it: the message stays unread, and the turn that fold runs again after the reset finds it in the inbox, as that turn says.
#[tokio::test]
async fn a_message_sent_during_a_usage_limit_wait_stays_unread_for_the_turn_after_the_reset() {
    let dir = TempDir::new().unwrap();
    let (fake, turn) = fake_with_turn(
        &dir,
        &limit_turn("Claude AI usage limit reached|1789999200"),
    );
    let (harness, lead) = lead_working_on(&fake).await;
    until_idle(&harness, &lead, |row| row.wait.is_some()).await;

    let message = send_to(&harness, &lead).await;
    // The notice's turn meets the limit again and ends: the worker waits once more.
    eventually(WAIT, async || {
        let row = worker(&harness, &lead).await;
        let seen = carried(&fake, &lead);
        if seen == [1] && row.state == WorkerState::Idle && row.wait.is_some() {
            Ok(())
        } else {
            Err((seen, row.state))
        }
    })
    .await;
    assert_eq!(harness.inbox(&lead).await, std::slice::from_ref(&message));

    set_turn(&turn, &read_fixture("result"));
    let reset = Timestamp::from_millis(1_789_999_200_000).unwrap();
    harness
        .project
        .clock()
        .set(reset.checked_add(RESET_MARGIN).unwrap());
    until_turns(&fake, &lead, LIMIT_RERUN_TURN, 1).await;
    until_idle(&harness, &lead, |row| row.wait.is_none()).await;
    assert_eq!(harness.inbox(&lead).await, [message]);
    assert_eq!(carried(&fake, &lead), [1], "the body went to stdin once");
}

/// A turn that queued no notice holds no receipt: the restart turn of a worker with nothing unread names no inbox.
#[tokio::test]
async fn a_restart_turn_points_to_the_inbox_only_while_messages_wait_unread() {
    let fake = FakeClaude::new("init");
    let (mut harness, lead) = lead_working_on(&fake).await;
    harness.restart().await;
    let runs = until_turns(&fake, &lead, RESTART_TURN, 1).await;
    let turn = runs[1]
        .stdin
        .iter()
        .find(|line| line.contains(RESTART_TURN))
        .unwrap();
    assert!(!turn.contains(UNREAD_AFTER_RESTART), "{turn}");
}

/// A pause of every agent stops the worker before the turn that its stdin queued for a message: the message stays unread, and the turn that the resume runs tells the worker to check its inbox, where it reads the message once.
#[tokio::test]
async fn a_message_queued_before_a_pause_waits_unread_for_the_turn_of_the_resume() {
    let fake = FakeClaude::new("init");
    let (harness, lead) = lead_working_on(&fake).await;
    let message = send_to(&harness, &lead).await;
    eventually(WAIT, async || {
        let seen = carried(&fake, &lead);
        if seen == [1] { Ok(()) } else { Err(seen) }
    })
    .await;

    for action in ["pause", "resume"] {
        let (status, body) = harness
            .http(
                Method::POST,
                &format!("/api/v1/projects/demo/{action}"),
                None,
                "ana",
            )
            .await;
        assert_eq!(status, StatusCode::OK, "{body}");
    }
    let runs = until_turns(&fake, &lead, PAUSE_TURN, 1).await;
    assert_eq!(carried(&fake, &lead), [1, 0], "the body went to stdin once");
    assert_eq!(runs.len(), 2);
    assert_eq!(harness.inbox(&lead).await, [message]);
}

/// The pause of a goal stops its task worker before the model answered the turn that a message's notice started: the message stays unread, and the turn that the goal's resume runs tells the worker to check its inbox, where it reads the message once.
#[tokio::test]
async fn a_message_whose_turn_a_goal_pause_stopped_waits_unread_for_the_turn_of_the_goals_resume() {
    let dir = TempDir::new().unwrap();
    let (fake, turn) = fake_with_turn(&dir, &read_fixture("result"));
    let (harness, _work) = two_goals(&fake, &["Store drafts"], &["Index notes"]).await;
    set_turn(&turn, &read_fixture("init"));
    let message = harness.send(LEAD, &[WORKER], BODY).await;
    eventually(WAIT, async || {
        let row = worker(&harness, WORKER).await;
        let seen = carried(&fake, WORKER);
        if seen == [1] && row.state == WorkerState::Working {
            Ok(())
        } else {
            Err((seen, row.state))
        }
    })
    .await;

    let (status, body) = control(
        &harness,
        "G-1",
        "pause",
        json!({"request_key": "pause-1", "reason": "Wait for the storage review."}),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    until_state(&harness, WORKER, WorkerState::Stopped).await;
    set_turn(&turn, &read_fixture("result"));
    let (status, body) = control(
        &harness,
        "G-1",
        "resume",
        json!({"request_key": "resume-1", "reason": "Go on."}),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    let runs = until_turns(&fake, WORKER, GOAL_PAUSE_TURN, 1).await;
    assert_eq!(runs.len(), 2);
    assert_eq!(
        carried(&fake, WORKER),
        [1, 0],
        "the body went to stdin once"
    );
    assert_eq!(harness.inbox(WORKER).await, [message]);
}

/// The model's first answer in the turn that a notice queued has read the notice: the message is read before the turn ends, so the Stop hook of that turn finds nothing unread and keeps no turn going for it.
#[tokio::test]
async fn the_models_first_answer_in_a_notices_turn_reads_its_message_before_the_stop_hook_counts() {
    let dir = TempDir::new().unwrap();
    let (fake, turn) = fake_with_turn(&dir, &read_fixture("result"));
    let (harness, lead) = lead_working_on(&fake).await;
    until_idle(&harness, &lead, |row| row.turns == 1).await;
    let answering: String = read_fixture("result")
        .lines()
        .filter(|line| !line.contains(r#""type":"result""#))
        .map(|line| format!("{line}\n"))
        .collect();
    set_turn(&turn, &answering);
    send_to(&harness, &lead).await;
    let agent = AgentName::parse(&lead).unwrap();
    eventually(WAIT, async || {
        let row = worker(&harness, &lead).await;
        let stop = harness
            .handle
            .messages(harness.project.registry())
            .carry_for_stop(&agent)
            .await
            .unwrap();
        if row.state == WorkerState::Working && stop.unread == 0 && carried(&fake, &lead) == [1] {
            Ok(())
        } else {
            Err((row.state, stop.unread))
        }
    })
    .await;
    assert!(harness.inbox(&lead).await.is_empty());
}
