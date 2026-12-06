#![cfg(test)]

use std::borrow::Cow;

use crate::common::{count, exec, open};
use fold_core::policy::UserWords;
use fold_core::{EventActor, HumanName, MessageId, Timestamp, WorkerName};
use fold_store::messages::{self, AskClosure, AskState};
use fold_store::testing::assert_append_only;
use fold_store::{Store, StoreError};
use sqlx::Connection;
use sqlx::migrate::Migrator;
use sqlx::sqlite::{SqliteConnectOptions, SqliteConnection};

/// Some columns of a `message_answers` row: reply_id, round, answer, relayed_by, user_words.
type RelayedAnswerRow = (i64, i64, String, Option<String>, Option<String>);
/// A row of `message_ask_closures`: id, message_id, reason, closed_by, relayed_by, user_words, created_at.
type ClosureRow = (
    i64,
    i64,
    String,
    String,
    Option<String>,
    Option<String>,
    i64,
);
/// A row of `message_answers`: id, reply_id, ask_id, round, question, answer, relayed_by, user_words.
type AnswerRow = (
    i64,
    i64,
    i64,
    i64,
    i64,
    String,
    Option<String>,
    Option<String>,
);

const OPEN: &str = "SELECT COUNT(*) FROM open_human_questions";

/// Agent `frontend` (worker 1) with two asks to the humans, m-1 and m-2.
const SEED: [&str; 6] = [
    "INSERT INTO agents (id, name, created_at) VALUES (1, 'frontend', 0)",
    "INSERT INTO workers (id, agent_id, name, created_at) VALUES (1, 1, 'frontend', 0)",
    "INSERT INTO messages (id, number, thread_id, sender_kind, sender_worker_id, body, created_at, asks_human)
     VALUES (1, 1, 1, 'worker', 1, 'Postgres or SQLite?', 0, 1)",
    "INSERT INTO message_recipients (message_id, human, addressed_as) VALUES (1, 'ana', 'humans')",
    "INSERT INTO messages (id, number, thread_id, sender_kind, sender_worker_id, body, created_at, asks_human)
     VALUES (2, 2, 2, 'worker', 1, 'Ship on Friday?', 0, 1)",
    "INSERT INTO message_recipients (message_id, human, addressed_as) VALUES (2, 'ana', 'human')",
];

#[cfg(test)]
async fn seeded() -> (tempfile::TempDir, Store) {
    let (dir, _paths, store) = open().await;
    for sql in SEED {
        exec(&store, sql).await.unwrap();
    }
    (dir, store)
}

#[cfg(test)]
fn ask(number: u32) -> MessageId {
    MessageId::from_number(number).unwrap()
}

#[cfg(test)]
async fn close(store: &Store, number: u32, by: &str) -> Result<(), StoreError> {
    let by = by.to_owned();
    store
        .write(async |tx| {
            messages::close_ask(
                tx,
                ask(number),
                AskClosure::Dismissed,
                &by,
                Timestamp::from_millis(10).unwrap(),
            )
            .await
        })
        .await
}

#[cfg(test)]
async fn close_relayed(store: &Store, number: u32, words: &str) -> Result<(), StoreError> {
    let words = UserWords::parse(words).unwrap();
    store
        .write(async |tx| {
            messages::close_relayed_ask(
                tx,
                ask(number),
                AskClosure::AnsweredElsewhere,
                "main",
                &words,
                Timestamp::from_millis(20).unwrap(),
            )
            .await
        })
        .await
}

/// Each closure row of `number` as (reason, closed_by, relayed_by, user_words), oldest first.
#[cfg(test)]
async fn closures(
    store: &Store,
    number: i64,
) -> Vec<(String, String, Option<String>, Option<String>)> {
    sqlx::query_as(
        "SELECT x.reason, x.closed_by, x.relayed_by, x.user_words
         FROM message_ask_closures x JOIN messages m ON m.id = x.message_id
         WHERE m.number = ? ORDER BY x.id",
    )
    .bind(number)
    .fetch_all(store.read())
    .await
    .unwrap()
}

#[tokio::test]
async fn a_human_closure_has_no_relay_and_a_relayed_closure_keeps_the_users_words() {
    let (_dir, store) = seeded().await;
    assert_eq!(count(&store, OPEN).await, 2);

    close(&store, 1, "human:ana").await.unwrap();
    assert_eq!(
        closures(&store, 1).await,
        [("dismissed".into(), "human:ana".into(), None, None)]
    );
    assert_eq!(count(&store, OPEN).await, 1, "only m-2 waits");

    close_relayed(&store, 2, "  ja, Freitag ist gut \n")
        .await
        .unwrap();
    assert_eq!(
        closures(&store, 2).await,
        [(
            "answered_elsewhere".into(),
            "main".into(),
            Some("main".into()),
            Some("ja, Freitag ist gut".into()),
        )]
    );
    assert_eq!(count(&store, OPEN).await, 0);

    let again = close_relayed(&store, 2, "again").await.unwrap_err();
    assert!(
        again.to_string().contains("message_ask_closures_open_only"),
        "{again}"
    );
    let again = close(&store, 1, "human:ana").await.unwrap_err();
    assert!(
        again.to_string().contains("message_ask_closures_open_only"),
        "{again}"
    );
    assert_eq!(closures(&store, 1).await.len(), 1);
    assert_eq!(closures(&store, 2).await.len(), 1);
    assert_append_only(&store, "message_ask_closures").await;
}

#[tokio::test]
async fn a_relay_needs_both_the_relayer_and_the_users_words() {
    let (_dir, store) = seeded().await;
    for (columns, constraint) in [
        ("'main', NULL", "message_ask_closures_relay_has_words"),
        ("NULL, 'yes'", "message_ask_closures_relay_has_words"),
        ("'main', '  '", "message_ask_closures_user_words_present"),
        ("'', 'yes'", "message_ask_closures_relayed_by_present"),
    ] {
        let error = exec(
            &store,
            &format!(
                "INSERT INTO message_ask_closures (message_id, reason, closed_by, relayed_by, user_words, created_at)
                 VALUES (1, 'answered_elsewhere', 'main', {columns}, 0)"
            ),
        )
        .await
        .unwrap_err();
        assert!(error.to_string().contains(constraint), "{columns}: {error}");
    }
    assert_eq!(count(&store, OPEN).await, 2, "no refused row closed an ask");
}

/// The migration rebuilds `message_ask_closures`, so a database from before it keeps each closure, which stays a closure by a human or the asker, and the ask it closed stays closed.
#[tokio::test]
async fn a_database_from_before_the_rebuild_keeps_its_closures() {
    let dir = tempfile::TempDir::new().unwrap();
    let options = SqliteConnectOptions::new()
        .filename(dir.path().join("fold.db"))
        .create_if_missing(true)
        .foreign_keys(true);
    let mut conn = SqliteConnection::connect_with(&options).await.unwrap();
    let mut before: Migrator = sqlx::migrate!("./migrations/project");
    let rebuilt = before
        .migrations
        .iter()
        .position(|migration| migration.description == "ask reopens")
        .unwrap();
    before.migrations = Cow::Owned(before.migrations[..rebuilt].to_vec());
    before.run(&mut conn).await.unwrap();
    for sql in SEED.into_iter().chain([
        "INSERT INTO messages (id, number, thread_id, sender_kind, sender_worker_id, body, created_at, asks_human)
         VALUES (3, 3, 3, 'worker', 1, 'Mock the API?', 0, 1)",
        "INSERT INTO message_recipients (message_id, human, addressed_as) VALUES (3, 'ana', 'humans')",
        "INSERT INTO messages (id, number, thread_id, reply_to, sender_kind, sender_human, body, created_at)
         VALUES (4, 4, 3, 3, 'human', 'ana', 'Yes', 5)",
        "INSERT INTO message_answers (reply_id, ask_id, question, answer) VALUES (4, 3, 1, 'Yes')",
        "INSERT INTO message_ask_closures (message_id, reason, closed_by, created_at) VALUES (2, 'answered_elsewhere', 'frontend', 7)",
        "INSERT INTO message_ask_closures (message_id, reason, closed_by, created_at) VALUES (1, 'dismissed', 'human:ana', 9)",
    ]) {
        sqlx::raw_sql(sqlx::AssertSqlSafe(sql))
            .execute(&mut conn)
            .await
            .unwrap();
    }

    let after: Migrator = sqlx::migrate!("./migrations/project");
    after.run(&mut conn).await.unwrap();
    let kept: Vec<ClosureRow> = sqlx::query_as(
        "SELECT id, message_id, reason, closed_by, relayed_by, user_words, created_at
             FROM message_ask_closures ORDER BY id",
    )
    .fetch_all(&mut conn)
    .await
    .unwrap();
    assert_eq!(
        kept,
        [
            (
                1,
                2,
                "answered_elsewhere".into(),
                "frontend".into(),
                None,
                None,
                7
            ),
            (2, 1, "dismissed".into(), "human:ana".into(), None, None, 9),
        ]
    );
    let answers: Vec<AnswerRow> = sqlx::query_as(
        "SELECT id, reply_id, ask_id, round, question, answer, relayed_by, user_words
             FROM message_answers ORDER BY id",
    )
    .fetch_all(&mut conn)
    .await
    .unwrap();
    assert_eq!(answers, [(1, 4, 3, 0, 1, "Yes".into(), None, None)]);
    let rounds: Vec<i64> = sqlx::query_scalar("SELECT round FROM message_ask_closures ORDER BY id")
        .fetch_all(&mut conn)
        .await
        .unwrap();
    assert_eq!(rounds, [0, 0]);
    let open: i64 = sqlx::query_scalar(OPEN).fetch_one(&mut conn).await.unwrap();
    assert_eq!(open, 0, "the closed asks and the answered ask stay done");
    for (sql, table) in [
        (
            "UPDATE message_ask_closures SET reason = 'dismissed'",
            "message_ask_closures",
        ),
        ("DELETE FROM message_ask_closures", "message_ask_closures"),
        (
            "UPDATE message_answers SET answer = 'No'",
            "message_answers",
        ),
        ("DELETE FROM message_answers", "message_answers"),
    ] {
        let error = sqlx::raw_sql(sqlx::AssertSqlSafe(sql))
            .execute(&mut conn)
            .await
            .unwrap_err();
        assert!(
            error
                .to_string()
                .contains(&format!("{table} is append-only")),
            "{error}"
        );
    }
    conn.close().await.unwrap();
}

/// The agent `lead`, tagged `main`, with its worker 2: the one that answers for the user.
const MAIN: [&str; 3] = [
    "INSERT INTO agents (id, name, created_at) VALUES (2, 'lead', 0)",
    "INSERT INTO agent_tags (agent_id, tag, created_at) VALUES (2, 'main', 0)",
    "INSERT INTO workers (id, agent_id, name, created_at) VALUES (2, 2, 'lead', 0)",
];

#[cfg(test)]
fn at(millis: i64) -> Timestamp {
    Timestamp::from_millis(millis).unwrap()
}

/// Adds message `number` in thread `thread`: from worker 2, `lead`, when `human` is `None`, else from that human.
#[cfg(test)]
async fn reply(store: &Store, number: i64, thread: i64, human: Option<&str>) {
    let sql = match human {
        None => format!(
            "INSERT INTO messages (id, number, thread_id, reply_to, sender_kind, sender_worker_id, body, created_at)
             VALUES ({number}, {number}, {thread}, {thread}, 'worker', 2, 'for the user', 0)"
        ),
        Some(human) => format!(
            "INSERT INTO messages (id, number, thread_id, reply_to, sender_kind, sender_human, body, created_at)
             VALUES ({number}, {number}, {thread}, {thread}, 'human', '{human}', 'my answer', 0)"
        ),
    };
    exec(store, &sql).await.unwrap();
}

#[cfg(test)]
async fn reopen(store: &Store, number: u32, by: &str) -> Result<(), StoreError> {
    let by = by.to_owned();
    store
        .write(async |tx| messages::reopen_ask(tx, ask(number), &by, at(30)).await)
        .await
}

#[cfg(test)]
async fn answer(store: &Store, reply: u32, number: u32, text: &str) -> Result<(), StoreError> {
    let answers = vec![text.to_owned()];
    store
        .write(async |tx| messages::insert_answers(tx, ask(reply), ask(number), &answers).await)
        .await
}

#[cfg(test)]
async fn answers_of(store: &Store, number: u32) -> Option<(Vec<String>, EventActor)> {
    messages::answers_of(store.read(), ask(number))
        .await
        .unwrap()
}

/// The answers each message of thread `thread` carries in its thread row, in number order.
#[cfg(test)]
async fn thread_answers(store: &Store, thread: u32) -> Vec<(u32, Vec<String>)> {
    let mut conn = store.read().acquire().await.unwrap();
    messages::thread(&mut conn, ask(thread))
        .await
        .unwrap()
        .into_iter()
        .map(|row| (row.id.number(), row.answers))
        .collect()
}

#[cfg(test)]
async fn open_numbers(store: &Store) -> Vec<i64> {
    sqlx::query_scalar("SELECT number FROM open_human_questions ORDER BY number")
        .fetch_all(store.read())
        .await
        .unwrap()
}

#[cfg(test)]
fn human(name: &str) -> EventActor {
    EventActor::human(&HumanName::parse(name).unwrap())
}

#[tokio::test]
async fn answers_relayed_by_main_keep_the_users_words_and_a_reopen_takes_a_new_round() {
    let (_dir, store) = seeded().await;
    for sql in MAIN {
        exec(&store, sql).await.unwrap();
    }
    reply(&store, 3, 1, None).await;
    let words = UserWords::parse(" SQLite, it is only a demo ").unwrap();
    store
        .write(async |tx| {
            messages::insert_relayed_answers(
                tx,
                ask(3),
                ask(1),
                &["SQLite".to_owned()],
                "main",
                &words,
            )
            .await
        })
        .await
        .unwrap();
    let rows: Vec<RelayedAnswerRow> = sqlx::query_as(
        "SELECT reply_id, round, answer, relayed_by, user_words FROM message_answers ORDER BY id",
    )
    .fetch_all(store.read())
    .await
    .unwrap();
    assert_eq!(
        rows,
        [(
            3,
            0,
            "SQLite".into(),
            Some("main".into()),
            Some("SQLite, it is only a demo".into())
        )]
    );
    assert_eq!(open_numbers(&store).await, [2]);
    let lead = EventActor::worker(&WorkerName::parse("lead").unwrap());
    assert_eq!(
        answers_of(&store, 1).await,
        Some((vec!["SQLite".into()], lead))
    );

    let waiting = reopen(&store, 2, "frontend").await.unwrap_err();
    assert!(
        waiting
            .to_string()
            .contains("message_ask_reopens_answered_only"),
        "{waiting}"
    );

    reopen(&store, 1, "frontend").await.unwrap();
    assert_eq!(open_numbers(&store).await, [1, 2]);
    assert_eq!(answers_of(&store, 1).await, None);
    assert_eq!(
        thread_answers(&store, 1).await,
        [(1, vec![]), (3, vec![])],
        "the set-aside answers leave the thread rows"
    );

    let old = answer(&store, 3, 1, "Postgres").await.unwrap_err();
    assert!(
        old.to_string().contains("message_answers_reply_in_thread"),
        "a reply from before the reopen answers no new round: {old}"
    );

    reply(&store, 4, 1, Some("ana")).await;
    answer(&store, 4, 1, "Postgres").await.unwrap();
    assert_eq!(open_numbers(&store).await, [2]);
    assert_eq!(
        answers_of(&store, 1).await,
        Some((vec!["Postgres".into()], human("ana")))
    );
    assert_eq!(
        thread_answers(&store, 1).await,
        [(1, vec![]), (3, vec![]), (4, vec!["Postgres".into()])]
    );
    let again = answer(&store, 4, 1, "SQLite").await.unwrap_err();
    assert!(again.to_string().contains("UNIQUE"), "{again}");

    let rounds: Vec<i64> = sqlx::query_scalar("SELECT round FROM message_answers ORDER BY id")
        .fetch_all(store.read())
        .await
        .unwrap();
    assert_eq!(rounds, [0, 1]);
    assert_append_only(&store, "message_answers").await;
}

#[tokio::test]
async fn a_reopen_sets_aside_the_closures_and_the_human_replies_before_it() {
    let (_dir, store) = seeded().await;
    for sql in MAIN {
        exec(&store, sql).await.unwrap();
    }
    close(&store, 2, "human:ana").await.unwrap();
    assert_eq!(open_numbers(&store).await, [1]);

    reopen(&store, 2, "human:ana").await.unwrap();
    assert_eq!(open_numbers(&store).await, [1, 2]);
    let stale = exec(
        &store,
        "INSERT INTO message_ask_closures (message_id, reason, closed_by, created_at) VALUES (2, 'dismissed', 'human:ana', 0)",
    )
    .await
    .unwrap_err();
    assert!(
        stale
            .to_string()
            .contains("message_ask_closures_current_round"),
        "{stale}"
    );

    close_relayed(&store, 2, "Friday is fine").await.unwrap();
    assert_eq!(open_numbers(&store).await, [1]);
    let rounds: Vec<(i64, Option<String>)> =
        sqlx::query_as("SELECT round, relayed_by FROM message_ask_closures ORDER BY id")
            .fetch_all(store.read())
            .await
            .unwrap();
    assert_eq!(rounds, [(0, None), (1, Some("main".into()))]);

    // A human's reply ends an ask that is no set; a reopen sets the reply aside and a new reply ends it again.
    reply(&store, 3, 1, Some("ana")).await;
    assert_eq!(open_numbers(&store).await, Vec::<i64>::new());
    reopen(&store, 1, "frontend").await.unwrap();
    assert_eq!(open_numbers(&store).await, [1]);
    reply(&store, 4, 1, Some("ana")).await;
    assert_eq!(open_numbers(&store).await, Vec::<i64>::new());

    reopen(&store, 2, "frontend").await.unwrap();
    assert_eq!(open_numbers(&store).await, [2]);
    close(&store, 2, "frontend").await.unwrap();
    assert_eq!(closures(&store, 2).await.len(), 3);

    exec(
        &store,
        "INSERT INTO messages (id, number, thread_id, sender_kind, sender_worker_id, body, created_at)
         VALUES (5, 5, 5, 'worker', 1, 'status', 0)",
    )
    .await
    .unwrap();
    let no_ask = reopen(&store, 5, "human:ana").await.unwrap_err();
    assert!(
        no_ask
            .to_string()
            .contains("message_ask_reopens_answered_only"),
        "{no_ask}"
    );
    let unknown = reopen(&store, 99, "human:ana").await.unwrap_err();
    assert!(
        unknown
            .to_string()
            .contains("message_ask_reopens_answered_only"),
        "{unknown}"
    );

    let reopens: Vec<(i64, String, i64)> = sqlx::query_as(
        "SELECT message_id, reopened_by, after_number FROM message_ask_reopens ORDER BY id",
    )
    .fetch_all(store.read())
    .await
    .unwrap();
    assert_eq!(
        reopens,
        [
            (2, "human:ana".into(), 2),
            (1, "frontend".into(), 3),
            (2, "frontend".into(), 2),
        ]
    );
    assert_append_only(&store, "message_ask_reopens").await;
}

/// A closed ask takes answers again once it reopens, and only in its current round; an `AskUserQuestion` message never reopens, even once a human answered it.
#[tokio::test]
async fn a_reopened_ask_takes_answers_of_its_new_round_only() {
    let (_dir, store) = seeded().await;
    close(&store, 1, "human:ana").await.unwrap();
    reply(&store, 3, 1, Some("ana")).await;
    let closed = answer(&store, 3, 1, "SQLite").await.unwrap_err();
    assert!(
        closed.to_string().contains("message_answers_open_only"),
        "{closed}"
    );
    reopen(&store, 1, "frontend").await.unwrap();
    reply(&store, 4, 1, Some("ana")).await;
    answer(&store, 4, 1, "Postgres").await.unwrap();
    assert_eq!(open_numbers(&store).await, [2]);
    assert_eq!(
        answers_of(&store, 1).await,
        Some((vec!["Postgres".into()], human("ana")))
    );

    reply(&store, 5, 2, Some("ana")).await;
    assert_eq!(open_numbers(&store).await, Vec::<i64>::new());
    reopen(&store, 2, "frontend").await.unwrap();
    reply(&store, 6, 2, Some("ana")).await;
    let stale = exec(
        &store,
        "INSERT INTO message_answers (reply_id, ask_id, round, question, answer) VALUES (6, 2, 0, 1, 'Yes')",
    )
    .await
    .unwrap_err();
    assert!(
        stale.to_string().contains("message_answers_current_round"),
        "{stale}"
    );

    for sql in [
        "INSERT INTO worker_processes (id, agent_id, role, session_id, state, started_by, started_at)
         VALUES (1, 1, 'reviewer', 's-1', 'working', 'review-lead', 0)",
        "INSERT INTO worker_permission_questions (id, kind, worker_process_id, session_id, request_id, tool, input, created_at)
         VALUES (1, 'ask', 1, 's-1', 'r-1', 'AskUserQuestion', '{}', 0)",
        "INSERT INTO messages (id, number, thread_id, sender_kind, sender_worker_id, body, created_at)
         VALUES (7, 7, 7, 'worker', 1, 'Red or blue?', 0)",
        "INSERT INTO message_recipients (message_id, human, addressed_as) VALUES (7, 'ana', 'humans')",
        "INSERT INTO worker_question_messages (question_id, position, message_id) VALUES (1, 1, 7)",
    ] {
        exec(&store, sql).await.unwrap();
    }
    assert_eq!(open_numbers(&store).await, [7]);
    reply(&store, 8, 7, Some("ana")).await;
    assert_eq!(open_numbers(&store).await, Vec::<i64>::new());
    let tool = reopen(&store, 7, "human:ana").await.unwrap_err();
    assert!(
        tool.to_string()
            .contains("message_ask_reopens_not_worker_question"),
        "{tool}"
    );
    assert_eq!(
        count(
            &store,
            "SELECT COUNT(*) FROM message_ask_reopens WHERE message_id = 7"
        )
        .await,
        0
    );
}

/// Each ask of the threads `threads` as (number, state, relayed_by, user_words).
#[cfg(test)]
async fn statuses(
    store: &Store,
    threads: &[u32],
) -> Vec<(u32, AskState, Option<String>, Option<String>)> {
    let threads: Vec<MessageId> = threads.iter().map(|number| ask(*number)).collect();
    let mut conn = store.read().acquire().await.unwrap();
    messages::ask_statuses(&mut conn, &threads)
        .await
        .unwrap()
        .into_iter()
        .map(|row| (row.id.number(), row.state, row.relayed_by, row.user_words))
        .collect()
}

#[tokio::test]
async fn ask_statuses_read_the_state_and_the_relay_of_the_current_round() {
    let (_dir, store) = seeded().await;
    for sql in MAIN {
        exec(&store, sql).await.unwrap();
    }
    assert_eq!(statuses(&store, &[]).await, []);
    assert_eq!(
        statuses(&store, &[1, 2]).await,
        [
            (1, AskState::Open, None, None),
            (2, AskState::Open, None, None)
        ]
    );
    assert_eq!(
        statuses(&store, &[2]).await,
        [(2, AskState::Open, None, None)],
        "an ask of a thread outside the list is left out"
    );

    reply(&store, 3, 1, Some("ana")).await;
    close_relayed(&store, 2, "Not before Monday").await.unwrap();
    assert_eq!(
        statuses(&store, &[1, 2]).await,
        [
            (1, AskState::Answered, None, None),
            (
                2,
                AskState::Closed,
                Some("main".into()),
                Some("Not before Monday".into())
            )
        ]
    );

    reopen(&store, 2, "human:ana").await.unwrap();
    assert_eq!(
        statuses(&store, &[2]).await,
        [(2, AskState::Open, None, None)],
        "a reopened ask without a new answer waits and shows no relay"
    );

    reply(&store, 4, 2, None).await;
    let words = UserWords::parse("Ship on Monday").unwrap();
    store
        .write(async |tx| {
            messages::insert_relayed_answers(
                tx,
                ask(4),
                ask(2),
                &["Monday".to_owned()],
                "main",
                &words,
            )
            .await
        })
        .await
        .unwrap();
    assert_eq!(
        statuses(&store, &[2]).await,
        [(
            2,
            AskState::Answered,
            Some("main".into()),
            Some("Ship on Monday".into())
        )],
        "only the newest round's relay shows"
    );

    reopen(&store, 2, "frontend").await.unwrap();
    close(&store, 2, "human:ana").await.unwrap();
    assert_eq!(
        statuses(&store, &[2]).await,
        [(2, AskState::Closed, None, None)],
        "a human's closure of the new round shows no earlier relay"
    );
}
