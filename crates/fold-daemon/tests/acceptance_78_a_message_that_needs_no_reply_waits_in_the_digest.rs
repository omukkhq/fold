#![cfg(test)]

use fold_store::testing::eventually;
use serde_json::json;

use crate::common::acceptance::{Harness, WAIT};

const MAIN: &str = "frontend";

/// Acceptance 78, a message that needs no reply: a lead tells the main agent something with `no_reply`. It starts no turn of the main agent: it waits in the digest of notices that need no action, and stays unread. A message without the mark is pushed at once and takes the digest with it, which names the first message's id, sender and first line, but not the rest of its text.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn acceptance_78_a_no_reply_message_to_the_main_agent_waits_in_its_digest() {
    let h = Harness::start_without_leads().await;
    h.make_main(MAIN).await;
    let mut inbox = h.register_inbox(MAIN).await;
    let quiet = h
        .send_with(
            "backend",
            json!({"to": [MAIN], "body": "Noted: the rebase of T-4 is done.\nThe details follow here.", "no_reply": true}),
        )
        .await;
    let main = fold_core::AgentName::parse(MAIN).unwrap();
    eventually(WAIT, async || {
        match h.handle.push.waiting_in_digest(&main) {
            1 => Ok(()),
            waiting => Err(waiting),
        }
    })
    .await;
    assert_eq!(inbox.try_next(), None, "a no_reply message posts nothing");

    let plain = h
        .send("backend", &[MAIN], "Please approve the plan of T-5.")
        .await;
    let post = tokio::time::timeout(WAIT, async {
        loop {
            let post = inbox.next().await;
            if post.contains(&plain) {
                return post;
            }
        }
    })
    .await
    .expect("the plain message is pushed at once");
    assert!(post.contains("Please approve the plan of T-5."), "{post}");
    assert!(
        post.contains(&format!(
            "fold digest, no action needed (1): {quiet} from backend needs no reply: Noted: the rebase of T-4 is done. Call get_thread."
        )),
        "{post}"
    );
    assert!(!post.contains("The details follow here."), "{post}");
    assert_eq!(h.handle.push.waiting_in_digest(&main), 0);
    assert_eq!(h.inbox(MAIN).await, vec![quiet.clone()]);
    let thread = h
        .call(MAIN, "get_thread", json!({"thread": quiet}))
        .await
        .to_string();
    assert!(thread.contains("The details follow here."), "{thread}");
}

/// Acceptance 78, a message without the mark: the main agent gets it at once, as before.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn acceptance_78_a_message_without_no_reply_is_pushed_to_the_main_agent_at_once() {
    let h = Harness::start_without_leads().await;
    h.make_main(MAIN).await;
    let mut inbox = h.register_inbox(MAIN).await;
    let sent = h
        .send("backend", &[MAIN], "Please set the worker limit to 3.")
        .await;
    let post = inbox.next().await;
    assert!(post.contains(&sent), "{post}");
    assert!(post.contains("Please set the worker limit to 3."), "{post}");
    let main = fold_core::AgentName::parse(MAIN).unwrap();
    assert_eq!(h.handle.push.waiting_in_digest(&main), 0);
}

/// Acceptance 78, another recipient: an agent that is not the main agent gets a `no_reply` message as any message.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn acceptance_78_a_no_reply_message_to_another_agent_is_pushed_as_usual() {
    let h = Harness::start_without_leads().await;
    h.make_main(MAIN).await;
    let mut inbox = h.register_inbox("review").await;
    let sent = h
        .send_with(
            "backend",
            json!({"to": ["review"], "body": "FYI: the fixture moved.", "no_reply": true}),
        )
        .await;
    let post = inbox.next().await;
    assert!(post.contains(&sent), "{post}");
    assert!(post.contains("FYI: the fixture moved."), "{post}");
}

/// Acceptance 78, an ask with the mark: `no_reply` with `asks_human`, `choices` or `questions` is refused, and no message is stored.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn acceptance_78_an_ask_marked_no_reply_is_refused() {
    let h = Harness::start_without_leads().await;
    let before = h.message_rows().await;
    for ask in [
        json!({"to": ["humans"], "body": "Is it fine?", "asks_human": true, "no_reply": true}),
        json!({"to": ["humans"], "body": "Which?", "choices": ["A", "B"], "no_reply": true}),
        json!({"to": ["humans"], "body": "Two points", "questions": [{"text": "Is it fine?"}], "no_reply": true}),
    ] {
        let error = h.refused("backend", "send_message", ask.clone()).await;
        assert_eq!(error["code"], "invalid_request", "{ask} {error}");
        assert_eq!(error["details"]["reason"], "no_reply_ask", "{ask} {error}");
        assert!(
            error["hint"].as_str().unwrap().contains("send_message"),
            "{error}"
        );
    }
    assert_eq!(h.message_rows().await, before);
}

/// Acceptance 78, waiting: a `no_reply` message does not end the main agent's `wait_for_events`, and the wait result does not show it; the next message without the mark ends the wait and is the only one it gives. The `no_reply` message stays unread for `get_inbox`.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn acceptance_78_a_no_reply_message_does_not_end_the_main_agents_wait() {
    let h = Harness::start_without_leads().await;
    h.make_main(MAIN).await;
    h.drain_events(MAIN).await;
    let (woken, (quiet, plain)) = tokio::join!(
        h.call(
            MAIN,
            "wait_for_events",
            json!({"types": ["proposal.opened"], "timeout_s": 60})
        ),
        async {
            h.until_waiting(1).await;
            let quiet = h
                .send_with(
                    "backend",
                    json!({"to": [MAIN], "body": "Noted: the fixture moved.", "no_reply": true}),
                )
                .await;
            let plain = h
                .send("backend", &[MAIN], "Please set the worker limit to 3.")
                .await;
            (quiet, plain)
        },
    );
    let text = woken.to_string();
    assert!(text.contains(&plain), "{text}");
    assert!(text.contains("Please set the worker limit to 3."), "{text}");
    assert!(!text.contains(&quiet), "{text}");
    assert!(!text.contains("the fixture moved"), "{text}");
    assert_eq!(h.inbox(MAIN).await, vec![quiet]);
}
