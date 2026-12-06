#![cfg(test)]

use std::time::Duration;

use fold_daemon::services::messages::ASK_NOTICE_WAIT;
use serde_json::json;

use crate::ask_notices::{LEAD, advance, ask, notices, park, reviewer_of_p1};
use crate::worker_resume::{MAIN, REVIEWER, until_runs};
use crate::workers_support::FakeClaude;

/// A daemon that stops after the notice committed and before the parked reviewer resumed resumes it at its next start, from the stored notice that nothing told the reviewer yet.
#[tokio::test]
async fn a_notice_that_a_stop_kept_from_its_parked_reviewer_resumes_it_at_the_next_start() {
    let scenario = fail::FailScenario::setup();
    let fake = FakeClaude::new("result");
    let mut harness = reviewer_of_p1(&fake).await;
    let asked = ask(&harness, "Must the form name the password rules?").await;
    let session = park(&mut harness, LEAD).await;
    fail::cfg("ask_notice_resume", "return").unwrap();
    advance(&harness, ASK_NOTICE_WAIT + Duration::from_millis(1));
    assert_eq!(notices(&harness).await, 1);
    harness.stop().await;
    assert_eq!(fake.runs_of(REVIEWER).len(), 1);
    fail::remove("ask_notice_resume");

    harness.start_again().await;
    let runs = until_runs(&fake, REVIEWER, 2).await;
    assert_eq!(runs[1].flag("--resume"), Some(session.as_str()));
    let turn = runs[1].stdin.join("\n");
    assert!(
        turn.contains(&format!("about your ask {asked} on P-1")),
        "{turn}"
    );
    assert_eq!(notices(&harness).await, 0, "the notice is not sent again");
    scenario.teardown();
}

/// A notice that waits for its parked reviewer while the project is paused resumes the reviewer at the end of the pause.
#[tokio::test]
async fn a_notice_owed_during_a_pause_resumes_its_reviewer_at_the_end_of_the_pause() {
    let scenario = fail::FailScenario::setup();
    let fake = FakeClaude::new("result");
    let mut harness = reviewer_of_p1(&fake).await;
    let asked = ask(&harness, "Must the form name the password rules?").await;
    let session = park(&mut harness, LEAD).await;
    fail::cfg("ask_notice_resume", "return").unwrap();
    advance(&harness, ASK_NOTICE_WAIT + Duration::from_millis(1));
    assert_eq!(notices(&harness).await, 1);
    harness.call(MAIN, "pause_project", json!({})).await;
    fail::remove("ask_notice_resume");
    assert_eq!(fake.runs_of(REVIEWER).len(), 1);

    harness.call(MAIN, "resume_project", json!({})).await;
    let runs = until_runs(&fake, REVIEWER, 2).await;
    assert_eq!(runs[1].flag("--resume"), Some(session.as_str()));
    let turn = runs[1].stdin.join("\n");
    assert!(
        turn.contains(&format!("about your ask {asked} on P-1")),
        "{turn}"
    );
    scenario.teardown();
}
