use crate::common::{exec, open};
use fold_core::{AgentName, MessageId, Timestamp};
use fold_store::Store;
use fold_store::messages::{
    ask_notices_owed_to_parked, noticed_open_asks, record_ask_notice, unanswered_reviewer_asks,
};
use fold_store::testing::assert_append_only;
use tempfile::TempDir;

/// Five agents with one worker each: `reviewer-1` runs, `web-worker` is a task worker that runs, `reviewer-2` stopped, `reviewer-3` stopped parked by itself, and `review-lead`. Asks to the humans: `m-1` of reviewer-1 at 100, `m-2` of reviewer-1 at 500, `m-3` of web-worker, `m-4` of reviewer-2, `m-5` of reviewer-3, the `AskUserQuestion` message `m-6` of reviewer-1 and `m-7` of reviewer-1 that a human answered with `m-8`, each at 100 unless named.
#[cfg(test)]
async fn seeded() -> (TempDir, Store) {
    let (dir, _paths, store) = open().await;
    for sql in [
        "INSERT INTO agents (id, name, created_at) VALUES
             (1, 'reviewer-1', 0), (2, 'web-worker', 0), (3, 'reviewer-2', 0), (4, 'reviewer-3', 0), (5, 'review-lead', 0)",
        "INSERT INTO workers (id, agent_id, name, created_at) VALUES
             (1, 1, 'reviewer-1', 0), (2, 2, 'web-worker', 0), (3, 3, 'reviewer-2', 0), (4, 4, 'reviewer-3', 0), (5, 5, 'review-lead', 0)",
        "INSERT INTO labels (id, name, color, created_at) VALUES (91, 'ask-area', 'sage', 0)",
        "INSERT INTO areas (id, name, label_id, created_by, created_at) VALUES (91, 'ask-web', 91, 'main', 0)",
        "INSERT INTO worker_processes (id, agent_id, role, area_id, session_id, state, started_by, started_at, stopped_at) VALUES
             (1, 1, 'reviewer', NULL, 's-1', 'working', 'review-lead', 0, NULL),
             (2, 2, 'task_worker', 91, 's-2', 'working', 'web-lead', 0, NULL),
             (3, 3, 'reviewer', NULL, 's-3', 'stopped', 'review-lead', 0, 50),
             (4, 4, 'reviewer', NULL, 's-4', 'stopped', 'review-lead', 0, 50),
             (5, 5, 'review_lead', NULL, 's-5', 'working', 'main', 0, NULL)",
        "UPDATE worker_processes SET parked_by = 4, parked_for = 'a person''s answer', parked_at = 50 WHERE id = 4",
        "INSERT INTO messages (id, number, thread_id, sender_kind, sender_worker_id, body, created_at, asks_human) VALUES
             (1, 1, 1, 'worker', 1, 'ask', 100, 1),
             (2, 2, 2, 'worker', 1, 'ask', 500, 1),
             (3, 3, 3, 'worker', 2, 'ask', 100, 1),
             (4, 4, 4, 'worker', 3, 'ask', 100, 1),
             (5, 5, 5, 'worker', 4, 'ask', 100, 1),
             (6, 6, 6, 'worker', 1, 'ask', 100, 0),
             (7, 7, 7, 'worker', 1, 'ask', 100, 1)",
        "INSERT INTO messages (id, number, thread_id, reply_to, sender_kind, sender_human, body, created_at)
             VALUES (8, 8, 7, 7, 'human', 'ana', 'yes', 120)",
        "INSERT INTO message_recipients (message_id, human, addressed_as) VALUES
             (1, 'ana', 'humans'), (2, 'ana', 'humans'), (3, 'ana', 'humans'), (4, 'ana', 'humans'),
             (5, 'ana', 'humans'), (6, 'ana', 'human'), (7, 'ana', 'humans')",
        "INSERT INTO worker_permission_questions (id, kind, worker_process_id, session_id, request_id, tool, input, created_at)
             VALUES (1, 'ask', 1, 's-1', 'r-1', 'AskUserQuestion', '{}', 100)",
        "INSERT INTO worker_question_messages (question_id, position, message_id) VALUES (1, 1, 6)",
    ] {
        exec(&store, sql).await.unwrap();
    }
    (dir, store)
}

/// fold's notice `number` to the worker `worker`, sent at 200.
#[cfg(test)]
async fn notice(store: &Store, number: i64, worker: i64) {
    exec(
        store,
        &format!(
            "INSERT INTO messages (id, number, thread_id, sender_kind, body, created_at) VALUES ({number}, {number}, {number}, 'fold', 'notice', 200)"
        ),
    )
    .await
    .unwrap();
    exec(
        store,
        &format!(
            "INSERT INTO message_recipients (message_id, worker_id, addressed_as) VALUES ({number}, {worker}, 'agent')"
        ),
    )
    .await
    .unwrap();
}

#[cfg(test)]
async fn record(store: &Store, ask: u32, notice: u32) -> bool {
    store
        .write(async |tx| record_ask_notice(tx, id(ask), id(notice), ms(200)).await)
        .await
        .unwrap()
}

#[cfg(test)]
fn id(number: u32) -> MessageId {
    MessageId::from_number(number).unwrap()
}

#[cfg(test)]
async fn due(store: &Store, before: i64) -> Vec<String> {
    let mut conn = store.read().acquire().await.unwrap();
    unanswered_reviewer_asks(&mut conn, ms(before))
        .await
        .unwrap()
        .into_iter()
        .map(|ask| ask.id.to_string())
        .collect()
}

#[tokio::test]
async fn only_open_asks_of_a_running_or_parked_reviewer_sent_by_the_time_are_due() {
    let (_dir, store) = seeded().await;
    assert_eq!(due(&store, 100).await, Vec::<String>::new());
    assert_eq!(
        due(&store, 101).await,
        ["m-1", "m-5"],
        "not the task worker's m-3, the stopped reviewer's m-4, the AskUserQuestion m-6 or the answered m-7"
    );
    assert_eq!(due(&store, 501).await, ["m-1", "m-2", "m-5"]);
    let mut conn = store.read().acquire().await.unwrap();
    let asks = unanswered_reviewer_asks(&mut conn, ms(101)).await.unwrap();
    assert_eq!(asks[0].sender.as_str(), "reviewer-1");
    assert_eq!(asks[0].thread, id(1));
    assert_eq!((asks[0].task, asks[0].proposal), (None, None));
}

#[tokio::test]
async fn an_ask_takes_one_notice_ever_and_its_rows_never_change() {
    let (_dir, store) = seeded().await;
    notice(&store, 9, 1).await;
    notice(&store, 10, 1).await;
    assert!(record(&store, 1, 9).await);
    assert!(!record(&store, 1, 10).await, "m-1 has its notice m-9");
    assert_eq!(due(&store, 501).await, ["m-2", "m-5"]);
    let mut conn = store.read().acquire().await.unwrap();
    let reviewer = AgentName::parse("reviewer-1").unwrap();
    assert_eq!(
        noticed_open_asks(&mut conn, &reviewer).await.unwrap(),
        [id(1)]
    );
    drop(conn);
    exec(
        &store,
        "INSERT INTO messages (id, number, thread_id, reply_to, sender_kind, sender_human, body, created_at)
         VALUES (11, 11, 1, 1, 'human', 'ana', 'answer', 300)",
    )
    .await
    .unwrap();
    let mut conn = store.read().acquire().await.unwrap();
    assert!(
        noticed_open_asks(&mut conn, &reviewer)
            .await
            .unwrap()
            .is_empty(),
        "a human answered m-1"
    );
    drop(conn);
    assert_append_only(&store, "message_ask_notices").await;
}

#[tokio::test]
async fn a_notice_is_owed_to_a_self_parked_reviewer_until_it_has_a_delivery_mark() {
    let (_dir, store) = seeded().await;
    notice(&store, 9, 1).await;
    notice(&store, 10, 4).await;
    assert!(record(&store, 1, 9).await);
    assert!(record(&store, 5, 10).await);
    let owed = |store: &Store| {
        let store = store.clone();
        async move {
            ask_notices_owed_to_parked(store.read())
                .await
                .unwrap()
                .into_iter()
                .map(|owed| (owed.agent.to_string(), owed.notice, owed.ask))
                .collect::<Vec<_>>()
        }
    };
    assert_eq!(
        owed(&store).await,
        [("reviewer-3".to_owned(), id(10), id(5))],
        "the running reviewer-1 gets m-9 in its inbox"
    );
    exec(
        &store,
        "UPDATE message_recipients SET delivered_at = 300 WHERE message_id = 10",
    )
    .await
    .unwrap();
    assert!(owed(&store).await.is_empty(), "delivered");
    exec(
        &store,
        "UPDATE message_recipients SET delivered_at = NULL, forwarded_at = 300 WHERE message_id = 10",
    )
    .await
    .unwrap();
    assert!(owed(&store).await.is_empty(), "forwarded");
    for sql in [
        "UPDATE message_recipients SET forwarded_at = NULL WHERE message_id = 10",
        "UPDATE worker_processes SET parked_by = 5 WHERE id = 4",
    ] {
        exec(&store, sql).await.unwrap();
    }
    assert!(
        owed(&store).await.is_empty(),
        "a park of the review lead waits for its go"
    );
}

#[cfg(test)]
fn ms(millis: i64) -> Timestamp {
    Timestamp::from_millis(millis).unwrap()
}
