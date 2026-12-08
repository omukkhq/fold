#![cfg(test)]

use std::time::Duration;

use fold_daemon::services::messages::ASK_NOTICE_WAIT;
use fold_daemon::services::tasks::sweep_leases;
use serde_json::json;

use crate::ask_notices::{LEAD, advance, ask, notices, park, reviewer_of_p1};
use crate::worker_resume::{MAIN, REVIEWER, until_runs, worker};
use crate::workers_support::FakeClaude;

/// Acceptance 84: a reviewer asks the humans about its proposal and waits parked. 30 minutes pass with no human answer, so fold sends it one notice that names the ask, which resumes it in its own session. The reviewer asks the review lead and waits parked again; the review lead's answer resumes it with that answer, and no second notice goes out.
#[tokio::test]
async fn acceptance_84_a_reviewer_without_a_human_answer_in_30_minutes_asks_the_review_lead_and_its_answer_resumes_it()
 {
    let fake = FakeClaude::new("result");
    let mut harness = reviewer_of_p1(&fake).await;
    let asked = ask(&harness, "Must the form name the password rules?").await;
    let session = park(&mut harness, LEAD).await;

    advance(&harness, Duration::from_secs(29 * 60));
    assert_eq!(notices(&harness).await, 0, "a person may still answer");
    advance(
        &harness,
        ASK_NOTICE_WAIT - Duration::from_secs(29 * 60) + Duration::from_millis(1),
    );
    // The review claim waits on the person, so it never goes stale while the reviewer waits parked.
    assert_eq!(
        sweep_leases(&harness.handle, harness.project.now())
            .await
            .unwrap()
            .len(),
        0
    );
    assert_eq!(notices(&harness).await, 1);
    let runs = until_runs(&fake, REVIEWER, 2).await;
    assert_eq!(runs[1].flag("--resume"), Some(session.as_str()));
    assert!(
        runs[1]
            .stdin
            .iter()
            .any(|line| line.contains(&format!("about your ask {asked} on P-1"))),
        "{:?}",
        runs[1].stdin
    );

    harness.connect(REVIEWER).await;
    let inbox = harness.call(REVIEWER, "get_inbox", json!({})).await;
    assert!(
        inbox["messages"].as_array().unwrap().iter().any(|message| {
            message["body"].as_str().is_some_and(|body| {
                body.contains(&asked) && body.contains("ask the review lead with send_message")
            })
        }),
        "{inbox}"
    );
    let question = harness
        .send_with(
            REVIEWER,
            json!({"to": [LEAD], "body": "The humans did not answer: must the form name the password rules?", "proposal": "P-1"}),
        )
        .await;
    let session = park(&mut harness, MAIN).await;

    let answer = harness
        .send_with(
            LEAD,
            json!({"to": [REVIEWER], "body": "Yes, list them under the field.", "reply_to": question}),
        )
        .await;
    let runs = until_runs(&fake, REVIEWER, 3).await;
    assert_eq!(runs[2].flag("--resume"), Some(session.as_str()));
    assert!(
        runs[2]
            .stdin
            .iter()
            .any(|line| line.contains(&format!("{answer} from {LEAD}"))),
        "{:?}",
        runs[2].stdin
    );
    // Read before the inbox: while the answer is unread, the end of the resumed turn cannot park the reviewer again, but once it is read, the end of a turn parks it again on its human ask, which is still open.
    assert_eq!(worker(&harness, REVIEWER).await.park, None);
    harness.connect(REVIEWER).await;
    let inbox = harness.call(REVIEWER, "get_inbox", json!({})).await;
    assert!(
        inbox["messages"]
            .as_array()
            .unwrap()
            .iter()
            .any(|message| message["body"] == "Yes, list them under the field."),
        "{inbox}"
    );
    advance(&harness, Duration::from_secs(3600));
    assert_eq!(notices(&harness).await, 0, "the ask gets one notice ever");
    let events = harness.events().await;
    assert!(
        events.iter().all(|event| event.kind != "claim.stale"),
        "no claim went stale"
    );
}
