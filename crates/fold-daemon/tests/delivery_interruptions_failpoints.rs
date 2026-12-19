#![cfg(test)]

use fold_daemon::services::agents::{RESTART_TURN, UNREAD_AFTER_RESTART};
use serde_json::json;

use crate::delivery_interruptions::{BODY, MAIN, carried, lead_working_on, send_to};
use crate::turn_waits::{until_idle, until_turns};
use crate::workers_support::FakeClaude;

const AFTER_COMMIT: &str = "send_message_after_commit";

/// A stop between the send's commit and its notice leaves the message stored and unread: the notice never reached the worker, and the restart turn points to the inbox, where the worker reads it once.
#[tokio::test]
async fn a_message_whose_notice_never_went_out_waits_unread_for_the_restart_turn() {
    let scenario = fail::FailScenario::setup();
    let fake = FakeClaude::new("init");
    let (mut harness, lead) = lead_working_on(&fake).await;
    fail::cfg(AFTER_COMMIT, "return").unwrap();
    let refused = harness
        .refused(
            MAIN,
            "send_message",
            json!({"to": [lead.clone()], "body": BODY}),
        )
        .await;
    fail::remove(AFTER_COMMIT);
    assert_eq!(refused["code"], "failpoint", "{refused}");
    assert_eq!(carried(&fake, &lead), [0], "no notice went out");

    harness.restart().await;
    let runs = until_turns(&fake, &lead, RESTART_TURN, 1).await;
    let turn = runs[1]
        .stdin
        .iter()
        .find(|line| line.contains(RESTART_TURN))
        .unwrap();
    assert!(turn.contains(UNREAD_AFTER_RESTART), "{turn}");
    harness.connect(&lead).await;
    let inbox = harness.call(&lead, "get_inbox", json!({})).await;
    let bodies: Vec<&str> = inbox["messages"]
        .as_array()
        .unwrap()
        .iter()
        .filter_map(|message| message["body"].as_str())
        .collect();
    assert_eq!(bodies, [BODY], "{inbox}");
    scenario.teardown();
}

/// A stop after the worker's reply committed and before the reply reached it keeps the reply once and the answered message read: the stored result is what the worker reads before it sends again.
#[tokio::test]
async fn a_reply_that_committed_before_its_answer_was_lost_is_stored_once_and_its_message_stays_read()
 {
    let scenario = fail::FailScenario::setup();
    let fake = FakeClaude::new("result");
    let (mut harness, lead) = lead_working_on(&fake).await;
    until_idle(&harness, &lead, |row| row.turns == 1).await;
    let message = send_to(&harness, &lead).await;
    until_idle(&harness, &lead, |row| row.turns == 2).await;
    assert!(harness.inbox(&lead).await.is_empty());

    fail::cfg(AFTER_COMMIT, "return").unwrap();
    let refused = harness
        .refused(
            &lead,
            "send_message",
            json!({"to": [MAIN], "reply_to": message, "body": "The footer stays."}),
        )
        .await;
    fail::remove(AFTER_COMMIT);
    assert_eq!(refused["code"], "failpoint", "{refused}");

    harness.restart().await;
    harness.connect(&lead).await;
    assert!(harness.inbox(&lead).await.is_empty());
    let thread = harness
        .call(&lead, "get_thread", json!({"thread": message}))
        .await;
    let replies = thread["messages"]
        .as_array()
        .unwrap()
        .iter()
        .filter(|entry| entry["body"] == "The footer stays.")
        .count();
    assert_eq!(replies, 1, "{thread}");
    let inbox = harness.call(MAIN, "get_inbox", json!({})).await;
    let told = inbox["messages"]
        .as_array()
        .unwrap()
        .iter()
        .filter(|entry| entry["body"] == "The footer stays.")
        .count();
    assert_eq!(told, 1, "the reply waits once for the main agent: {inbox}");
    assert_eq!(carried(&fake, &lead).iter().sum::<usize>(), 1);
    scenario.teardown();
}
