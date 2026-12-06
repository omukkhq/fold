use fold_core::{AgentName, MessageId, TaskId, Timestamp, WorkerState};
use fold_store::agents::{
    self, MetPark, clear_park_waits, end_park, met_park_waits, park_worker, restart_worker_process,
    set_worker_state,
};
use fold_store::{Store, StoreError};
use sqlx::Row;
use tempfile::TempDir;

use crate::common::{count, exec, open};

/// `web-lead` (agent 1) and `web-worker` (agent 2, row 2, stopped), tasks `T-1` to `T-3`, and the open ask `m-1` of web-lead to the humans.
#[cfg(test)]
async fn seeded() -> (TempDir, Store) {
    let (dir, _paths, store) = open().await;
    for sql in [
        "INSERT INTO agents (id, name, created_at) VALUES (1, 'web-lead', 0), (2, 'web-worker', 0)",
        "INSERT INTO workers (id, agent_id, name, created_at) VALUES (1, 1, 'web-lead', 0), (2, 2, 'web-worker', 0)",
        "INSERT INTO worker_processes (id, agent_id, role, session_id, state, started_by, started_at, stopped_at) VALUES
             (2, 2, 'reviewer', 's-2', 'stopped', 'web-lead', 0, 50)",
        "INSERT INTO tasks (id, number, title, created_by, created_at, updated_at) VALUES
             (1, 1, 'one', 'fold', 0, 0), (2, 2, 'two', 'fold', 0, 0), (3, 3, 'three', 'fold', 0, 0)",
        "INSERT INTO messages (id, number, thread_id, sender_kind, sender_worker_id, body, created_at, asks_human) VALUES
             (1, 1, 1, 'worker', 1, 'ask', 100, 1)",
        "INSERT INTO message_recipients (message_id, human, addressed_as) VALUES (1, 'ana', 'humans')",
    ] {
        exec(&store, sql).await.unwrap();
    }
    (dir, store)
}

#[cfg(test)]
fn task(number: u32) -> TaskId {
    TaskId::from_number(number).unwrap()
}

#[cfg(test)]
fn ask() -> MessageId {
    MessageId::from_number(1).unwrap()
}

#[cfg(test)]
fn at(millis: i64) -> Timestamp {
    Timestamp::from_millis(millis).unwrap()
}

/// web-lead parks row 2 on `tasks` and `ask`.
#[cfg(test)]
async fn park(store: &Store, tasks: &[u32], ask: Option<MessageId>) {
    let tasks: Vec<TaskId> = tasks.iter().map(|number| task(*number)).collect();
    store
        .write(async |tx| park_worker(tx, 2, 1, "my go", &tasks, ask, at(60)).await)
        .await
        .unwrap();
}

#[cfg(test)]
async fn met(store: &Store) -> Vec<MetPark> {
    let mut conn = store.read().acquire().await.unwrap();
    met_park_waits(&mut conn).await.unwrap()
}

#[cfg(test)]
fn met_park(done: &[u32], archived: &[u32], ask: Option<MessageId>) -> MetPark {
    MetPark {
        id: 2,
        agent: AgentName::parse("web-worker").unwrap(),
        by: AgentName::parse("web-lead").unwrap(),
        done: done.iter().map(|number| task(*number)).collect(),
        archived: archived.iter().map(|number| task(*number)).collect(),
        ask,
    }
}

#[cfg(test)]
async fn done(store: &Store, id: u32) {
    exec(
        store,
        &format!("UPDATE tasks SET status = 'done' WHERE id = {id}"),
    )
    .await
    .unwrap();
}

#[tokio::test]
async fn a_park_on_two_tasks_is_met_only_when_both_are_done() {
    let (_dir, store) = seeded().await;
    park(&store, &[2, 1], None).await;
    let row = agents::find_worker_process(
        &mut store.read().acquire().await.unwrap(),
        &AgentName::parse("web-worker").unwrap(),
    )
    .await
    .unwrap()
    .unwrap();
    let park_view = row.park.unwrap();
    assert_eq!(park_view.tasks, vec![task(1), task(2)]);
    assert_eq!(park_view.ask, None);
    assert!(met(&store).await.is_empty());

    done(&store, 1).await;
    assert!(met(&store).await.is_empty(), "T-2 is not Done");
    done(&store, 2).await;
    assert_eq!(met(&store).await, vec![met_park(&[1, 2], &[], None)]);
}

#[tokio::test]
async fn an_ask_wait_is_met_while_the_ask_is_closed_and_not_reopened() {
    let (_dir, store) = seeded().await;
    park(&store, &[], Some(ask())).await;
    assert!(met(&store).await.is_empty(), "the ask is open");

    exec(
        &store,
        "INSERT INTO message_ask_closures (message_id, round, reason, closed_by, created_at) VALUES (1, 0, 'dismissed', 'ana', 110)",
    )
    .await
    .unwrap();
    assert_eq!(met(&store).await, vec![met_park(&[], &[], Some(ask()))]);

    exec(
        &store,
        "INSERT INTO message_ask_reopens (message_id, reopened_by, after_number, created_at) VALUES (1, 'ana', 1, 120)",
    )
    .await
    .unwrap();
    assert!(
        met(&store).await.is_empty(),
        "the reopened ask is open again"
    );

    exec(
        &store,
        "INSERT INTO messages (id, number, thread_id, reply_to, sender_kind, sender_human, body, created_at) VALUES (2, 2, 1, 1, 'human', 'ana', 'yes', 130)",
    )
    .await
    .unwrap();
    assert_eq!(
        met(&store).await,
        vec![met_park(&[], &[], Some(ask()))],
        "a human's reply answers it"
    );
}

#[tokio::test]
async fn an_archived_task_meets_its_wait_and_is_named_as_archived() {
    let (_dir, store) = seeded().await;
    park(&store, &[1, 2], None).await;
    done(&store, 1).await;
    exec(&store, "UPDATE tasks SET archived_at = 70 WHERE id = 2")
        .await
        .unwrap();
    assert_eq!(met(&store).await, vec![met_park(&[1], &[2], None)]);
}

#[tokio::test]
async fn a_deleted_task_takes_its_wait_and_a_park_without_waits_left_is_met() {
    let (_dir, store) = seeded().await;
    park(&store, &[1, 3], None).await;
    exec(&store, "DELETE FROM tasks WHERE id = 3")
        .await
        .unwrap();
    assert_eq!(
        count(&store, "SELECT COUNT(*) FROM worker_park_waits").await,
        1
    );
    assert!(met(&store).await.is_empty(), "T-1 is not Done");

    exec(&store, "DELETE FROM tasks WHERE id = 1")
        .await
        .unwrap();
    assert_eq!(met(&store).await, vec![met_park(&[], &[], None)]);
}

#[tokio::test]
async fn a_park_again_replaces_the_waits_and_a_plain_park_is_never_met() {
    let (_dir, store) = seeded().await;
    park(&store, &[1], Some(ask())).await;
    done(&store, 1).await;
    park(&store, &[2], None).await;
    assert_eq!(
        count(&store, "SELECT COUNT(*) FROM worker_park_waits").await,
        1
    );
    assert!(met(&store).await.is_empty(), "only T-2 counts now");

    park(&store, &[], None).await;
    assert_eq!(
        count(&store, "SELECT COUNT(*) FROM worker_park_waits").await,
        0
    );
    assert_eq!(
        count(
            &store,
            "SELECT parked_on_waits FROM worker_processes WHERE id = 2"
        )
        .await,
        0
    );
    assert!(
        met(&store).await.is_empty(),
        "a plain park waits for the go only"
    );
}

#[tokio::test]
async fn a_told_park_and_a_park_that_a_start_ended_are_never_met() {
    let (_dir, store) = seeded().await;
    park(&store, &[1], None).await;
    done(&store, 1).await;
    assert_eq!(met(&store).await.len(), 1);
    store
        .write(async |tx| clear_park_waits(tx, 2).await)
        .await
        .unwrap();
    assert!(met(&store).await.is_empty(), "the parker was told once");

    park(&store, &[1], None).await;
    assert_eq!(met(&store).await.len(), 1);
    store
        .write(async |tx| restart_worker_process(tx, 2, at(80)).await)
        .await
        .unwrap();
    assert!(
        met(&store).await.is_empty(),
        "the go message started the worker"
    );
    assert_eq!(
        count(
            &store,
            "SELECT parked_on_waits FROM worker_processes WHERE id = 2"
        )
        .await,
        0
    );

    store
        .write(async |tx| set_worker_state(tx, 2, WorkerState::Stopped, at(90)).await)
        .await
        .unwrap();
    park(&store, &[1], None).await;
    store
        .write(async |tx| set_worker_state(tx, 2, WorkerState::Starting, at(95)).await)
        .await
        .unwrap();
    assert!(met(&store).await.is_empty(), "a start ends the park");
    assert_eq!(
        count(
            &store,
            "SELECT parked_on_waits FROM worker_processes WHERE id = 2"
        )
        .await,
        0
    );
}

#[tokio::test]
async fn ending_a_park_clears_it_with_its_waits_and_keeps_the_state() {
    let (_dir, store) = seeded().await;
    park(&store, &[1], Some(ask())).await;
    assert_eq!(
        count(&store, "SELECT COUNT(*) FROM worker_park_waits").await,
        2
    );
    let ended = store.write(async |tx| end_park(tx, 2).await).await.unwrap();
    assert!(ended);
    assert_eq!(
        count(
            &store,
            "SELECT COUNT(*) FROM worker_processes WHERE id = 2 AND state = 'stopped'
                 AND parked_by IS NULL AND parked_for IS NULL AND parked_at IS NULL AND parked_on_waits = 0"
        )
        .await,
        1
    );
    assert_eq!(
        count(&store, "SELECT COUNT(*) FROM worker_park_waits").await,
        0
    );
    done(&store, 1).await;
    exec(
        &store,
        "INSERT INTO message_ask_closures (message_id, round, reason, closed_by, created_at) VALUES (1, 0, 'dismissed', 'ana', 110)",
    )
    .await
    .unwrap();
    assert!(met(&store).await.is_empty(), "an ended park is never met");
    assert!(
        exec(
            &store,
            "UPDATE worker_processes SET parked_on_waits = 1 WHERE id = 2"
        )
        .await
        .is_err(),
        "the row is not parked, so it waits for nothing"
    );
    assert!(
        exec(
            &store,
            "UPDATE worker_processes SET parked_for = 'my go' WHERE id = 2"
        )
        .await
        .is_err(),
        "a park is whole or absent"
    );

    let again = store.write(async |tx| end_park(tx, 2).await).await.unwrap();
    assert!(!again, "a row that is not parked has no park to end");
    assert_eq!(
        count(
            &store,
            "SELECT COUNT(*) FROM worker_processes WHERE id = 2 AND state = 'stopped' AND stopped_at = 50"
        )
        .await,
        1
    );
}

#[tokio::test]
async fn a_wait_names_exactly_one_target_once_and_only_a_parked_row_waits() {
    let (_dir, store) = seeded().await;
    for values in ["2, 1, 1", "2, NULL, NULL"] {
        let refused = exec(
            &store,
            &format!(
                "INSERT INTO worker_park_waits (worker_process_id, task_id, message_id) VALUES ({values})"
            ),
        )
        .await;
        assert!(refused.is_err(), "{values}");
    }
    exec(
        &store,
        "INSERT INTO worker_park_waits (worker_process_id, task_id) VALUES (2, 1)",
    )
    .await
    .unwrap();
    assert!(
        exec(
            &store,
            "INSERT INTO worker_park_waits (worker_process_id, task_id) VALUES (2, 1)"
        )
        .await
        .is_err()
    );
    exec(
        &store,
        "INSERT INTO worker_park_waits (worker_process_id, message_id) VALUES (2, 1)",
    )
    .await
    .unwrap();
    assert!(
        exec(
            &store,
            "INSERT INTO worker_park_waits (worker_process_id, message_id) VALUES (2, 1)"
        )
        .await
        .is_err()
    );
    assert!(
        exec(
            &store,
            "UPDATE worker_processes SET parked_on_waits = 1 WHERE id = 2"
        )
        .await
        .is_err(),
        "a row that is not parked waits for nothing"
    );
}

#[tokio::test]
async fn a_park_on_an_unknown_task_or_message_is_refused() {
    let (_dir, store) = seeded().await;
    for (tasks, ask) in [
        (vec![task(9)], None),
        (Vec::new(), MessageId::from_number(9)),
    ] {
        let refused = store
            .write(async |tx| park_worker(tx, 2, 1, "my go", &tasks, ask, at(60)).await)
            .await;
        assert!(
            matches!(refused, Err(StoreError::Invalid(_))),
            "{refused:?}"
        );
    }
    assert_eq!(
        count(
            &store,
            "SELECT COUNT(*) FROM worker_processes WHERE parked_at IS NOT NULL"
        )
        .await,
        0,
        "a refused park leaves nothing"
    );
}

#[cfg(test)]
async fn plan(store: &Store, sql: &str) -> String {
    sqlx::query(sqlx::AssertSqlSafe(format!("EXPLAIN QUERY PLAN {sql}")))
        .fetch_all(store.read())
        .await
        .unwrap()
        .iter()
        .map(|row| row.get::<String, _>("detail"))
        .collect::<Vec<_>>()
        .join(" | ")
}

/// The check runs after every task change and every message, so it reads only the rows parked on waits and each ask by its id, never every worker row or every open ask.
#[tokio::test]
async fn the_met_check_reads_only_the_rows_parked_on_waits_through_indexes() {
    let (_dir, store) = seeded().await;
    park(&store, &[1], Some(ask())).await;
    let met = plan(
        &store,
        "SELECT p.id FROM worker_processes p
         WHERE p.parked_at IS NOT NULL AND p.parked_on_waits = 1
           AND NOT EXISTS (
               SELECT 1 FROM worker_park_waits x
               LEFT JOIN tasks t ON t.id = x.task_id
               WHERE x.worker_process_id = p.id
                 AND ((x.task_id IS NOT NULL AND t.status <> 'done' AND t.archived_at IS NULL)
                      OR EXISTS (SELECT 1 FROM open_human_questions q WHERE q.id = x.message_id)))
         ORDER BY p.id",
    )
    .await;
    assert!(
        met.contains("SCAN p USING INDEX worker_processes_parked_on_waits"),
        "{met}"
    );
    assert!(
        met.contains("SEARCH x USING INDEX worker_park_waits_"),
        "{met}"
    );
    assert!(!met.contains("LIST SUBQUERY"), "{met}");
    assert!(!met.contains("SCAN m"), "{met}");
    let waits = plan(
        &store,
        "SELECT x.id FROM worker_park_waits x WHERE x.worker_process_id = 2",
    )
    .await;
    assert!(
        waits.contains("USING COVERING INDEX worker_park_waits_"),
        "{waits}"
    );
}

/// A database from before the waits, with a running row and a parked one, takes the flag at 0 on both and keeps the park.
#[tokio::test]
async fn the_migration_keeps_the_rows_and_parks_of_an_older_database() {
    use sqlx::Connection;
    let dir = TempDir::new().unwrap();
    let paths = fold_core::ProjectPaths::new(dir.path().join("project"));
    std::fs::create_dir_all(paths.db().parent().unwrap()).unwrap();
    let options = sqlx::sqlite::SqliteConnectOptions::new()
        .filename(paths.db())
        .create_if_missing(true)
        .foreign_keys(true);
    let mut conn = sqlx::SqliteConnection::connect_with(&options)
        .await
        .unwrap();
    let mut before: sqlx::migrate::Migrator = sqlx::migrate!("./migrations/project");
    let waits = before
        .migrations
        .iter()
        .position(|migration| migration.description == "worker park waits")
        .unwrap();
    before.migrations = std::borrow::Cow::Owned(before.migrations[..waits].to_vec());
    before.run(&mut conn).await.unwrap();
    sqlx::raw_sql(
        "INSERT INTO agents (id, name, created_at) VALUES (1, 'web-lead', 0), (2, 'web-worker', 0), (3, 'api-worker', 0);
         INSERT INTO worker_processes (id, agent_id, role, session_id, state, started_by, started_at) VALUES
             (1, 3, 'reviewer', 's-1', 'working', 'web-lead', 0);
         INSERT INTO worker_processes (id, agent_id, role, session_id, state, started_by, started_at, stopped_at, parked_by, parked_for, parked_at) VALUES
             (2, 2, 'reviewer', 's-2', 'stopped', 'web-lead', 0, 50, 1, 'my go', 60);",
    )
    .execute(&mut conn)
    .await
    .unwrap();
    conn.close().await.unwrap();

    let store = Store::open_project(&paths).await.unwrap();
    assert_eq!(
        count(
            &store,
            "SELECT COUNT(*) FROM worker_processes WHERE parked_on_waits = 0"
        )
        .await,
        2
    );
    let row = agents::find_worker_process(
        &mut store.read().acquire().await.unwrap(),
        &AgentName::parse("web-worker").unwrap(),
    )
    .await
    .unwrap()
    .unwrap();
    let park = row.park.expect("the park stays");
    assert_eq!(
        (park.wait_for.as_str(), park.tasks.len(), park.ask),
        ("my go", 0, None)
    );
    assert!(
        met(&store).await.is_empty(),
        "a park from before waits for the go only"
    );
}
