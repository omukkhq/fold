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
    LEAD, WORKER, agent_actor, control, two_goals,
};
use crate::common::acceptance::{Harness, WAIT};
use crate::turn_waits::{
    areas, fake_with_turn, limit_turn, read_fixture, set_turn, start_lead, until_idle, until_turns,
    worker,
};
use crate::worker_resume::{until_runs, until_state};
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

/// The pause of a goal stops its task worker before the model answered the turn that a message's notice started: the message stays unread and owed, and the turn that the goal's resume runs tells the worker to check its inbox, where it reads the message once.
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
    assert!(
        !marked(&harness, WORKER, &message).await,
        "the stop gave the message back to the wakes"
    );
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

/// Whether `agent`'s row of `message` holds a delivery or push mark, which keeps the wakes and the start of a stopped worker from carrying it.
async fn marked(harness: &Harness, agent: &str, message: &str) -> bool {
    let number: i64 = message.trim_start_matches("m-").parse().unwrap();
    sqlx::query_scalar(
        "SELECT r.delivered_at IS NOT NULL OR r.pushed_at IS NOT NULL
         FROM message_recipients r
         JOIN messages m ON m.id = r.message_id
         JOIN workers w ON w.id = r.worker_id
         JOIN agents a ON a.id = w.agent_id
         WHERE a.name = ?1 AND m.number = ?2",
    )
    .bind(agent)
    .bind(number)
    .fetch_one(harness.handle.store.read())
    .await
    .unwrap()
}

/// The messages fold owes `agent`'s stopped worker, by id.
async fn owed(harness: &Harness, agent: &str) -> Vec<String> {
    fold_store::messages::owed_to_stopped(
        harness.handle.store.read(),
        Some(&AgentName::parse(agent).unwrap()),
    )
    .await
    .unwrap()
    .into_iter()
    .map(|owed| owed.message.to_string())
    .collect()
}

/// How many stdin lines of each run of `agent` name `message` in a turn that fold started for owed messages, oldest run first.
fn told(fake: &FakeClaude, agent: &str, message: &str) -> Vec<usize> {
    fake.runs_of(agent)
        .iter()
        .map(|run| {
            run.stdin
                .iter()
                .filter(|line| {
                    line.contains("fold started you again for a message") && line.contains(message)
                })
                .count()
        })
        .collect()
}

/// A person who stops a worker before its model answered the turn of a message's notice takes nothing from the sender: the stop gives the message back to the wakes, fold starts the worker again once for it, as for any message to a stopped worker, and the body went to stdin once.
#[tokio::test]
async fn a_person_who_stops_a_worker_before_its_model_read_a_message_leaves_the_message_owed_once()
{
    let dir = TempDir::new().unwrap();
    let (fake, turn) = fake_with_turn(&dir, &read_fixture("result"));
    let (mut harness, lead) = lead_working_on(&fake).await;
    until_idle(&harness, &lead, |row| row.turns == 1).await;
    set_turn(&turn, &read_fixture("init"));
    let message = send_to(&harness, &lead).await;
    eventually(WAIT, async || {
        let row = worker(&harness, &lead).await;
        let seen = carried(&fake, &lead);
        if seen == [1] && row.state == WorkerState::Working {
            Ok(())
        } else {
            Err((seen, row.state))
        }
    })
    .await;
    assert!(
        marked(&harness, &lead, &message).await,
        "the notice marked it"
    );
    // The worker's own session ends with its process.
    harness.disconnect(&lead).await;

    set_turn(&turn, &read_fixture("result"));
    let (status, body) = harness
        .http(
            Method::POST,
            &format!("/api/v1/projects/demo/workers/{lead}/stop"),
            None,
            "ana",
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    let runs = until_runs(&fake, &lead, 2).await;
    assert_eq!(told(&fake, &lead, &message), [0, 1], "{:?}", runs[1].stdin);
    until_idle(&harness, &lead, |row| row.turns >= 1).await;
    assert_eq!(carried(&fake, &lead), [1, 0], "the body went to stdin once");
    harness.connect(&lead).await;
    assert_eq!(harness.inbox(&lead).await, std::slice::from_ref(&message));
    assert!(owed(&harness, &lead).await.is_empty());
    assert_eq!(fake.runs_of(&lead).len(), 2, "one start for the message");
}

/// A notice whose turn the model answered is settled: a person's stop afterwards owes the sender nothing, and fold starts the worker for no message.
#[tokio::test]
async fn a_stop_after_the_model_read_a_message_owes_it_nothing() {
    let fake = FakeClaude::new("result");
    let (mut harness, lead) = lead_working_on(&fake).await;
    until_idle(&harness, &lead, |row| row.turns == 1).await;
    let message = send_to(&harness, &lead).await;
    until_idle(&harness, &lead, |row| row.turns == 2).await;
    assert!(harness.inbox(&lead).await.is_empty());
    harness.disconnect(&lead).await;

    let (status, body) = harness
        .http(
            Method::POST,
            &format!("/api/v1/projects/demo/workers/{lead}/stop"),
            None,
            "ana",
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    until_state(&harness, &lead, WorkerState::Stopped).await;
    assert!(owed(&harness, &lead).await.is_empty());
    assert!(marked(&harness, &lead, &message).await);
    assert_eq!(fake.runs_of(&lead).len(), 1);
    assert_eq!(carried(&fake, &lead), [1]);
}

/// A goal's cancellation that stops a task worker before its model answered a message's turn leaves the message owed to the worker, which only its lead or a person runs again: fold neither starts it nor sends the message on. After the lead's resume the message is still unshown, so the Stop hook of that turn or the next wake carries it, and the body went to stdin once so far.
#[tokio::test]
async fn a_message_whose_turn_a_goal_cancellation_stopped_stays_owed_for_the_leads_resume() {
    let dir = TempDir::new().unwrap();
    let (fake, turn) = fake_with_turn(&dir, &read_fixture("result"));
    let (mut harness, _work) = two_goals(&fake, &["Store drafts"], &["Index notes"]).await;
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
    set_turn(&turn, &read_fixture("result"));
    harness.disconnect(WORKER).await;

    let (status, preview) = harness
        .http(
            Method::GET,
            "/api/v1/projects/demo/goals/G-1/cancel-preview",
            None,
            "ana",
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{preview}");
    let digest = preview["digest"].as_str().unwrap().to_owned();
    let (status, body) = control(
        &harness,
        "G-1",
        "cancel",
        json!({"request_key": "cancel-1", "reason": "Dropped.", "preview_digest": digest}),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    until_state(&harness, WORKER, WorkerState::Stopped).await;
    eventually(WAIT, async || {
        let owed = owed(&harness, WORKER).await;
        if owed == std::slice::from_ref(&message) {
            Ok(())
        } else {
            Err(owed)
        }
    })
    .await;
    assert_eq!(
        fake.runs_of(WORKER).len(),
        1,
        "fold starts no cancelled goal's worker"
    );

    harness
        .handle
        .agents()
        .resume_worker(
            &agent_actor(LEAD),
            &AgentName::parse(WORKER).unwrap(),
            "Finish what you have.".to_owned(),
        )
        .await
        .unwrap();
    until_runs(&fake, WORKER, 2).await;
    until_idle(&harness, WORKER, |row| row.turns >= 1).await;
    assert_eq!(
        carried(&fake, WORKER),
        [1, 0],
        "the body went to stdin once"
    );
    assert!(!marked(&harness, WORKER, &message).await);
    harness.connect(WORKER).await;
    assert_eq!(harness.inbox(WORKER).await, [message]);
}

/// The user lines of `run` that carry an empty text, which no turn of fold may write.
fn empty_turns(run: &crate::workers_support::Run) -> usize {
    run.stdin
        .iter()
        .filter(|line| line.contains(r#""type":"user""#) && line.contains(r#""content":"""#))
        .count()
}

/// Claude Code adds the notices written while a turn runs to that turn, which ends with one result: the turn's next request shows them to the model, whose answer reads every one of them, the worker ends idle with no turn open, and the next message starts a turn of its own.
#[tokio::test]
async fn notices_written_during_a_turn_join_it_and_its_answer_reads_each_once() {
    let dir = TempDir::new().unwrap();
    let (fake, turn) = fake_with_turn(&dir, &read_fixture("held_turn"));
    let fake = fake.waiting_at_gates();
    let (harness, lead) = lead_working_on(&fake).await;
    let mut sent = Vec::new();
    for _ in 0..3 {
        sent.push(send_to(&harness, &lead).await);
    }
    eventually(WAIT, async || {
        let mut unmarked = Vec::new();
        for message in &sent {
            if !marked(&harness, &lead, message).await {
                unmarked.push(message.clone());
            }
        }
        if unmarked.is_empty() {
            Ok(())
        } else {
            Err(unmarked)
        }
    })
    .await;
    assert_eq!(worker(&harness, &lead).await.state, WorkerState::Working);

    fake.open_wait(1, 3);
    let row = until_idle(&harness, &lead, |row| row.turns == 1).await;
    assert_eq!(row.turns, 1, "the four lines ran as one turn");
    assert_eq!(carried(&fake, &lead), [3], "each body went to stdin once");
    assert!(harness.inbox(&lead).await.is_empty(), "the turn read them");

    set_turn(&turn, &read_fixture("result"));
    let next = send_to(&harness, &lead).await;
    until_idle(&harness, &lead, |row| row.turns == 2).await;
    assert!(harness.inbox(&lead).await.is_empty(), "{next} was read");
    assert_eq!(fake.runs_of(&lead).len(), 1);
}

/// A notice that reaches Claude Code as its turn ends misses that turn, and Claude Code starts a new turn for it: the end of the first turn leaves the message unread, and while the new turn has not answered, a person's stop gives it back to the wakes, so fold starts the worker for it once and it is never lost.
#[tokio::test]
async fn a_notice_that_missed_its_turn_stays_unread_until_a_turn_answers_it() {
    let dir = TempDir::new().unwrap();
    let (fake, turn) = fake_with_turn(&dir, &read_fixture("held_turn_end"));
    let fake = fake.waiting_at_gates();
    let (mut harness, lead) = lead_working_on(&fake).await;
    let message = send_to(&harness, &lead).await;
    eventually(WAIT, async || {
        if marked(&harness, &lead, &message).await {
            Ok(())
        } else {
            Err(())
        }
    })
    .await;
    // The turn that Claude Code starts for the notice never answers.
    set_turn(&turn, &read_fixture("init"));
    fake.open_wait(1, 0);
    eventually(WAIT, async || {
        let seen = carried(&fake, &lead);
        let row = worker(&harness, &lead).await;
        if seen == [1] && row.turns == 1 && row.state == WorkerState::Working {
            Ok(())
        } else {
            Err((seen, row.turns, row.state))
        }
    })
    .await;
    assert_eq!(
        harness.inbox(&lead).await,
        std::slice::from_ref(&message),
        "no turn has read it yet"
    );
    // The worker's own session ends with its process.
    harness.disconnect(&lead).await;

    set_turn(&turn, &read_fixture("result"));
    let (status, body) = harness
        .http(
            Method::POST,
            &format!("/api/v1/projects/demo/workers/{lead}/stop"),
            None,
            "ana",
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    let runs = until_runs(&fake, &lead, 2).await;
    assert_eq!(told(&fake, &lead, &message), [0, 1], "{:?}", runs[1].stdin);
    until_idle(&harness, &lead, |row| row.turns >= 1).await;
    assert_eq!(carried(&fake, &lead), [1, 0], "the body went to stdin once");
    harness.connect(&lead).await;
    assert_eq!(harness.inbox(&lead).await, std::slice::from_ref(&message));
}

/// A person's restart of a worker that holds no notice for a stop writes only the restart's turn: no empty user line follows it.
#[tokio::test]
async fn a_restart_without_held_notices_writes_no_empty_turn() {
    let fake = FakeClaude::new("init");
    let (harness, lead) = lead_working_on(&fake).await;
    let (status, body) = harness
        .http(
            Method::POST,
            &format!("/api/v1/projects/demo/workers/{lead}/restart"),
            Some(&json!({})),
            "ana",
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    until_runs(&fake, &lead, 2).await;
    // A later line shows that every line written before it reached the process.
    send_to(&harness, &lead).await;
    eventually(WAIT, async || {
        let seen = carried(&fake, &lead);
        if seen == [0, 1] { Ok(()) } else { Err(seen) }
    })
    .await;
    let runs = fake.runs_of(&lead);
    assert!(runs.iter().all(|run| empty_turns(run) == 0), "{runs:?}");
}
