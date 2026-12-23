#![cfg(test)]

use std::time::Duration;

use axum::http::{Method, StatusCode};
use fold_core::{Actor, HumanName, MessageId, WorkerState};
use fold_daemon::services::messages::{ASK_NOTICE_WAIT, DismissScope};
use fold_store::testing::eventually;
use serde_json::json;

use crate::common::acceptance::{HUMAN, Harness, SLUG, WAIT};
use crate::worker_resume::{
    MAIN, REVIEWER, TASK_WORKER, task_worker_for, until_runs, until_state, worker,
};
use crate::workers_support::FakeClaude;

pub const LEAD: &str = "review-lead";

/// A reviewer of `P-1` that the review lead started, connected and idle, with the human `HUMAN` known.
pub async fn reviewer_of_p1(fake: &FakeClaude) -> Harness {
    let mut harness = task_worker_for(fake, &["Draw the login page"], WorkerState::Idle).await;
    fold_daemon::services::projects::ensure_human(
        harness.project.registry(),
        harness.project.clock(),
        &HumanName::parse(HUMAN).unwrap(),
    )
    .await
    .unwrap();
    let work = harness.start_work(TASK_WORKER, "T-1").await;
    work.write(&[("login.html", "<form>login</form>\n")]);
    harness
        .propose(TASK_WORKER, &work, "Draw the login page")
        .await;
    until_state(&harness, TASK_WORKER, WorkerState::Stopped).await;
    harness
        .call(MAIN, "start_worker", json!({"role": "review_lead"}))
        .await;
    until_state(&harness, LEAD, WorkerState::Idle).await;
    harness.connect(LEAD).await;
    harness
        .call(
            LEAD,
            "start_worker",
            json!({"role": "reviewer", "proposals": ["P-1"]}),
        )
        .await;
    until_state(&harness, REVIEWER, WorkerState::Idle).await;
    harness.connect(REVIEWER).await;
    harness
        .call(REVIEWER, "create_review_checkout", json!({"id": "P-1"}))
        .await;
    harness
}

/// The reviewer's ask to the humans about `P-1`; returns its id.
pub async fn ask(harness: &Harness, body: &str) -> String {
    harness
        .send_with(
            REVIEWER,
            json!({"to": ["humans"], "body": body, "proposal": "P-1", "asks_human": true}),
        )
        .await
}

/// The reviewer parks itself on its open ask: the review lead's message gives it a turn, whose end finds only the ask open. Returns the session it parked with.
pub async fn park(harness: &mut Harness, from: &str) -> String {
    harness
        .send(from, &[REVIEWER], "Tell me when the human answers.")
        .await;
    let parked = until_state(harness, REVIEWER, WorkerState::Stopped).await;
    let park = parked.park.expect("the reviewer is parked");
    assert_eq!(park.by.as_str(), REVIEWER);
    harness.disconnect(REVIEWER).await;
    parked.session_id
}

pub async fn notices(harness: &Harness) -> usize {
    harness
        .handle
        .messages(harness.project.registry())
        .notice_unanswered_asks()
        .await
        .unwrap()
}

pub fn advance(harness: &Harness, by: Duration) {
    harness.project.clock().advance(by).unwrap();
}

/// The bodies of fold's messages to the reviewer that name an unanswered ask.
async fn notice_bodies(harness: &Harness) -> Vec<String> {
    harness
        .fold_messages(REVIEWER)
        .await
        .into_iter()
        .filter(|body| body.contains("has had no human answer for 30 minutes"))
        .collect()
}

#[tokio::test]
async fn an_unanswered_ask_gets_one_notice_after_30_minutes_and_none_before_or_again() {
    let fake = FakeClaude::new("result");
    let harness = reviewer_of_p1(&fake).await;
    let asked = ask(&harness, "Must the form name the password rules?").await;

    advance(&harness, ASK_NOTICE_WAIT);
    assert_eq!(
        notices(&harness).await,
        0,
        "only more than 30 minutes count"
    );
    advance(&harness, Duration::from_millis(1));
    assert_eq!(notices(&harness).await, 1);
    assert_eq!(notices(&harness).await, 0, "a second tick sends nothing");
    advance(&harness, Duration::from_secs(3600));
    assert_eq!(notices(&harness).await, 0);

    assert_eq!(
        notice_bodies(&harness).await,
        [format!(
            "Your ask {asked} to the humans about P-1 has had no human answer for 30 minutes. You may now ask the review lead with send_message. A person can still answer in the thread of {asked}. When you wait parked again, the review lead's answer resumes you, and so does a person's answer."
        )]
    );
    let sent: Vec<_> = harness
        .events()
        .await
        .into_iter()
        .filter(|event| event.kind == "message.sent" && event.actor == "fold")
        .filter(|event| event.proposal.as_deref() == Some("P-1"))
        .collect();
    assert_eq!(sent.len(), 1, "the notice's own message.sent: {sent:?}");
    assert_eq!(sent[0].data["recipients"], json!([REVIEWER]));

    // The running reviewer hears of the notice in its own process, and fold starts no second one.
    let notice = sent[0].data["message"].as_str().unwrap().to_owned();
    eventually(WAIT, async || {
        let runs = fake.runs_of(REVIEWER);
        let told = runs[0].stdin.iter().any(|line| line.contains(&notice));
        if told {
            Ok(())
        } else {
            Err(runs[0].stdin.clone())
        }
    })
    .await;
    assert_eq!(fake.runs_of(REVIEWER).len(), 1);
    assert!(worker(&harness, REVIEWER).await.state.is_running());
}

#[tokio::test]
async fn a_human_reply_mark_answered_or_a_dismissal_in_time_gives_no_notice() {
    let fake = FakeClaude::new("result");
    let harness = reviewer_of_p1(&fake).await;
    let replied = ask(&harness, "Must the form name the password rules?").await;
    let marked = ask(&harness, "Is the button blue?").await;
    let dismissed = ask(&harness, "Is a second field needed?").await;

    advance(&harness, Duration::from_secs(10 * 60));
    let (status, reply) = harness
        .http(
            Method::POST,
            &format!("/api/v1/projects/{SLUG}/feedback"),
            Some(&json!({"reply_to": replied, "body": "Yes, list them."})),
            HUMAN,
        )
        .await;
    assert_eq!(status, StatusCode::CREATED, "{reply}");
    harness
        .call(REVIEWER, "mark_answered", json!({"message": marked}))
        .await;
    let closed = harness
        .handle
        .messages(harness.project.registry())
        .dismiss_asks(
            &Actor::human(HumanName::parse(HUMAN).unwrap()),
            DismissScope::Ask(dismissed.parse::<MessageId>().unwrap()),
        )
        .await
        .unwrap();
    assert_eq!(closed.len(), 1);

    advance(&harness, ASK_NOTICE_WAIT);
    assert_eq!(notices(&harness).await, 0);
    assert!(notice_bodies(&harness).await.is_empty());
}

#[tokio::test]
async fn a_pause_holds_the_notice_and_the_wait_counts_again_from_the_resume() {
    let fake = FakeClaude::new("result");
    let harness = reviewer_of_p1(&fake).await;
    ask(&harness, "Must the form name the password rules?").await;
    harness.call(MAIN, "pause_project", json!({})).await;
    advance(&harness, Duration::from_secs(3600));
    assert_eq!(notices(&harness).await, 0, "nothing goes out while paused");

    harness.call(MAIN, "resume_project", json!({})).await;
    advance(&harness, ASK_NOTICE_WAIT);
    assert_eq!(
        notices(&harness).await,
        0,
        "the reviewer gets the whole wait again after the resume"
    );
    advance(&harness, Duration::from_millis(1));
    assert_eq!(notices(&harness).await, 1);
}

#[tokio::test]
async fn a_notice_sent_before_a_daemon_restart_is_not_sent_again() {
    let fake = FakeClaude::new("result");
    let mut harness = reviewer_of_p1(&fake).await;
    ask(&harness, "Must the form name the password rules?").await;
    advance(&harness, ASK_NOTICE_WAIT + Duration::from_millis(1));
    assert_eq!(notices(&harness).await, 1);

    harness.restart().await;
    advance(&harness, Duration::from_secs(3600));
    assert_eq!(notices(&harness).await, 0);
    assert_eq!(notice_bodies(&harness).await.len(), 1);
}

#[tokio::test]
async fn after_the_notice_the_review_lead_resumes_the_parked_reviewer_and_another_agent_does_not() {
    let fake = FakeClaude::new("result");
    let mut harness = reviewer_of_p1(&fake).await;
    let asked = ask(&harness, "Must the form name the password rules?").await;
    let session = park(&mut harness, LEAD).await;
    let wait_for = worker(&harness, REVIEWER).await.park.unwrap().wait_for;
    assert_eq!(
        wait_for,
        "a person's answer to its question about P-1 or, after fold's notice that 30 minutes passed with no answer, the review lead's answer"
    );

    advance(&harness, ASK_NOTICE_WAIT + Duration::from_millis(1));
    assert_eq!(notices(&harness).await, 1);
    let runs = until_runs(&fake, REVIEWER, 2).await;
    assert_eq!(runs[1].flag("--resume"), Some(session.as_str()));
    let turn = runs[1].stdin.join("\n");
    assert!(
        turn.contains("fold resumed you because an ask of yours to the humans had no human answer for 30 minutes"),
        "{turn}"
    );
    assert!(
        turn.contains(&format!("about your ask {asked} on P-1")),
        "{turn}"
    );
    harness.connect(REVIEWER).await;
    harness.inbox(REVIEWER).await;
    harness
        .send(REVIEWER, &[LEAD], "Must the form name the password rules?")
        .await;

    // Parked again on the same ask: another agent's message waits, the review lead's message resumes it with both.
    let session = park(&mut harness, MAIN).await;
    let other = harness.send(MAIN, &[REVIEWER], "Status?").await;
    let answer = harness
        .send(LEAD, &[REVIEWER], "Yes, list them under the field.")
        .await;
    let runs = until_runs(&fake, REVIEWER, 3).await;
    assert_eq!(runs[2].flag("--resume"), Some(session.as_str()));
    // One turn names both: had the other agent's message resumed the reviewer, its turn would name that message alone.
    assert!(
        runs[2].stdin.iter().any(|line| {
            line.contains(&format!("{other} from {MAIN}"))
                && line.contains(&format!("{answer} from {LEAD}"))
        }),
        "{:?}",
        runs[2].stdin
    );
    assert_eq!(fake.runs_of(REVIEWER).len(), 3);
    assert_eq!(worker(&harness, REVIEWER).await.park, None);
}

/// A person's answer that a full reviewer limit sends on to the review lead leaves the reviewer parked without an open ask: the review lead's message then resumes it, as after fold's notice.
#[tokio::test]
async fn after_a_person_answer_went_on_to_the_review_lead_its_message_resumes_the_parked_reviewer()
{
    let fake = FakeClaude::new("result");
    let mut harness = reviewer_of_p1(&fake).await;
    let asked = ask(&harness, "Must the form name the password rules?").await;
    let session = park(&mut harness, LEAD).await;
    harness
        .call(MAIN, "set_worker_limits", json!({"reviewer": 0}))
        .await;

    let (status, reply) = harness
        .http(
            Method::POST,
            &format!("/api/v1/projects/{SLUG}/feedback"),
            Some(&json!({"reply_to": asked, "body": "Yes, list them."})),
            HUMAN,
        )
        .await;
    assert_eq!(status, StatusCode::CREATED, "{reply}");
    let forwarded = format!("@{REVIEWER} cannot start now, so fold sent");
    eventually(WAIT, async || {
        let told = harness.fold_messages(LEAD).await;
        if told.iter().any(|body| body.starts_with(&forwarded)) {
            Ok(())
        } else {
            Err(told)
        }
    })
    .await;
    assert!(worker(&harness, REVIEWER).await.park.is_some());

    harness
        .call(MAIN, "set_worker_limits", json!({"reviewer": 1}))
        .await;
    let go = harness
        .send(LEAD, &[REVIEWER], "The person said yes: list them.")
        .await;
    let runs = until_runs(&fake, REVIEWER, 2).await;
    assert_eq!(runs[1].flag("--resume"), Some(session.as_str()));
    assert!(
        runs[1]
            .stdin
            .iter()
            .any(|line| line.contains(&format!("{go} from {LEAD}"))),
        "{:?}",
        runs[1].stdin
    );
    assert_eq!(worker(&harness, REVIEWER).await.park, None);
}

/// The P-305 shape: the person's answer goes on to the review lead while the reviewer limit is full, and the review lead's go comes while it is still full. The go stays owed, nothing sends it back to the review lead, and the place that frees resumes the reviewer with it.
#[tokio::test]
async fn the_review_lead_go_under_a_full_limit_waits_for_a_place_and_then_resumes_the_reviewer() {
    let fake = FakeClaude::new("result");
    let mut harness = reviewer_of_p1(&fake).await;
    let asked = ask(&harness, "Must the form name the password rules?").await;
    let session = park(&mut harness, LEAD).await;
    harness
        .call(MAIN, "set_worker_limits", json!({"reviewer": 0}))
        .await;
    let (status, reply) = harness
        .http(
            Method::POST,
            &format!("/api/v1/projects/{SLUG}/feedback"),
            Some(&json!({"reply_to": asked, "body": "Yes, list them."})),
            HUMAN,
        )
        .await;
    assert_eq!(status, StatusCode::CREATED, "{reply}");
    let forwarded = format!("@{REVIEWER} cannot start now, so fold sent");
    eventually(WAIT, async || {
        let told = harness.fold_messages(LEAD).await;
        if told.iter().any(|body| body.starts_with(&forwarded)) {
            Ok(())
        } else {
            Err(told)
        }
    })
    .await;

    let go = harness
        .send(LEAD, &[REVIEWER], "The person said yes: list them.")
        .await;
    harness
        .call(MAIN, "set_worker_limits", json!({"reviewer": 1}))
        .await;
    let runs = until_runs(&fake, REVIEWER, 2).await;
    assert_eq!(runs[1].flag("--resume"), Some(session.as_str()));
    assert!(
        runs[1]
            .stdin
            .iter()
            .any(|line| line.contains(&format!("{go} from {LEAD}"))),
        "{:?}",
        runs[1].stdin
    );
    let unread = format!("cannot start now to answer {go}");
    assert!(
        !harness
            .fold_messages(LEAD)
            .await
            .iter()
            .any(|body| body.contains(&unread)),
        "the go went back to the review lead"
    );
    assert_eq!(worker(&harness, REVIEWER).await.park, None);
}

/// A full reviewer limit refuses the notice's resume and leaves the notice owed: a worker stop does not start the reviewer, and the raised limit resumes it in its own session with the notice.
#[tokio::test]
async fn a_full_reviewer_limit_keeps_the_notice_owed_until_the_limit_rises() {
    let fake = FakeClaude::new("result");
    let mut harness = reviewer_of_p1(&fake).await;
    let asked = ask(&harness, "Must the form name the password rules?").await;
    let session = park(&mut harness, LEAD).await;
    harness
        .call(MAIN, "set_worker_limits", json!({"reviewer": 0}))
        .await;

    advance(&harness, ASK_NOTICE_WAIT + Duration::from_millis(1));
    assert_eq!(notices(&harness).await, 1);
    // A worker stop is one of the events that serve owed notices; the limit still holds this one back.
    harness
        .call(MAIN, "stop_worker", json!({"name": LEAD}))
        .await;
    until_state(&harness, LEAD, WorkerState::Stopped).await;
    assert_eq!(
        fake.runs_of(REVIEWER).len(),
        1,
        "the limit holds the resume"
    );
    let owed = fold_store::messages::ask_notices_owed_to_parked(harness.handle.store.read())
        .await
        .unwrap();
    assert_eq!(owed.len(), 1, "the refused resume leaves the notice owed");

    harness
        .call(MAIN, "set_worker_limits", json!({"reviewer": 1}))
        .await;
    let runs = until_runs(&fake, REVIEWER, 2).await;
    assert_eq!(runs[1].flag("--resume"), Some(session.as_str()));
    let turn = runs[1].stdin.join("\n");
    assert!(
        turn.contains(&format!("about your ask {asked} on P-1")),
        "{turn}"
    );
}

/// A parked reviewer whose session is gone gets the notice's turn in a new session.
#[tokio::test]
async fn a_parked_reviewer_whose_session_is_gone_gets_the_notice_in_a_new_session() {
    let fake = FakeClaude::new("result").lost_sessions();
    let mut harness = reviewer_of_p1(&fake).await;
    let asked = ask(&harness, "Must the form name the password rules?").await;
    let session = park(&mut harness, LEAD).await;

    advance(&harness, ASK_NOTICE_WAIT + Duration::from_millis(1));
    assert_eq!(notices(&harness).await, 1);
    let runs = until_runs(&fake, REVIEWER, 3).await;
    assert_eq!(runs[1].flag("--resume"), Some(session.as_str()));
    let fresh = &runs[2];
    assert!(!fresh.has("--resume"));
    let turn = fresh.stdin.join("\n");
    assert!(
        turn.contains(&format!("about your ask {asked} on P-1")),
        "{turn}"
    );
    until_state(&harness, REVIEWER, WorkerState::Idle).await;
    assert_eq!(fake.runs_of(REVIEWER).len(), 3);
}

#[tokio::test]
async fn the_ask_job_sends_each_due_notice_once_by_the_projects_clock() {
    let fake = FakeClaude::new("result");
    let harness = reviewer_of_p1(&fake).await;
    ask(&harness, "Must the form name the password rules?").await;
    advance(&harness, ASK_NOTICE_WAIT + Duration::from_millis(1));
    let (stop, stopped) = tokio::sync::watch::channel(false);
    let job = fold_daemon::jobs::spawn_ask_notices(
        harness.state.clone(),
        Duration::from_millis(5),
        stopped,
    );
    let mut progress = job.progress();
    tokio::time::timeout(
        WAIT,
        progress.wait_for(|seen: &fold_daemon::jobs::JobProgress| seen.checks >= 3),
    )
    .await
    .expect("the job looks at the clock within the timeout")
    .unwrap();
    stop.send(true).unwrap();
    job.stopped(WAIT).await;
    assert_eq!(progress.borrow().cycles, 1);
    assert_eq!(notice_bodies(&harness).await.len(), 1);
}
