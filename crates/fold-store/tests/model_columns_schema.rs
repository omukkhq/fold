#![cfg(test)]

use std::borrow::Cow;

use crate::common::{exec, open};
use fold_core::roles::AreaProfile;
use fold_core::{AgentName, AreaName, Role, TaskId, Timestamp};
use fold_store::agents::{self, NewWorkerProcess};
use fold_store::tasks;
use sqlx::Connection;
use sqlx::migrate::Migrator;
use sqlx::sqlite::{SqliteConnectOptions, SqliteConnection};

const SEED: &str = "
INSERT INTO agents (id, name, created_at) VALUES (1, 'web-worker', 0);
INSERT INTO labels (id, name, color, created_at) VALUES (11, 'ui', 'sage', 0);
INSERT INTO areas (id, name, label_id, created_by, created_at) VALUES (21, 'web', 11, 'main', 0);
INSERT INTO tasks (id, number, title, created_by, created_at, updated_at) VALUES (1, 1, 'one', 'fold', 0, 0);
INSERT INTO worker_processes (id, agent_id, role, area_id, model, session_id, state, idle_since, started_by, started_at) VALUES (1, 1, 'task_worker', 21, 'opus', 's1', 'idle', 0, 'human:ana', 0);
";

fn at(millis: i64) -> Timestamp {
    Timestamp::from_millis(millis).unwrap()
}

fn t1() -> TaskId {
    TaskId::from_number(1).unwrap()
}

fn worker_name() -> AgentName {
    AgentName::parse("web-worker").unwrap()
}

fn web() -> AreaName {
    AreaName::parse("web").unwrap()
}

#[tokio::test]
async fn the_migration_applies_to_a_database_that_holds_workers_and_tasks() {
    let dir = tempfile::tempdir().unwrap();
    let options = SqliteConnectOptions::new()
        .filename(dir.path().join("fold.db"))
        .create_if_missing(true)
        .foreign_keys(true);
    let mut conn = SqliteConnection::connect_with(&options).await.unwrap();
    let mut before: Migrator = sqlx::migrate!("./migrations/project");
    let added = before
        .migrations
        .iter()
        .position(|migration| {
            migration.description == "worker requested model task model area advisor"
        })
        .unwrap();
    before.migrations = Cow::Owned(before.migrations[..added].to_vec());
    before.run(&mut conn).await.unwrap();
    sqlx::raw_sql(SEED).execute(&mut conn).await.unwrap();

    let after: Migrator = sqlx::migrate!("./migrations/project");
    after.run(&mut conn).await.unwrap();

    let row: (Option<String>, Option<String>) =
        sqlx::query_as("SELECT model, requested_model FROM worker_processes WHERE id = 1")
            .fetch_one(&mut conn)
            .await
            .unwrap();
    assert_eq!(
        row,
        (Some("opus".to_owned()), None),
        "no backfill: the observed model stays, no request exists"
    );
    let task_model: Option<String> = sqlx::query_scalar("SELECT model FROM tasks WHERE id = 1")
        .fetch_one(&mut conn)
        .await
        .unwrap();
    assert_eq!(task_model, None);
    let advisor: Option<String> = sqlx::query_scalar("SELECT advisor FROM areas WHERE id = 21")
        .fetch_one(&mut conn)
        .await
        .unwrap();
    assert_eq!(advisor, None);
}

#[tokio::test]
async fn a_turn_start_changes_the_model_and_keeps_the_request() {
    let (_dir, _paths, store) = open().await;
    exec(&store, SEED).await.unwrap();
    exec(
        &store,
        "INSERT INTO agents (id, name, created_at) VALUES (2, 'web-second', 0)",
    )
    .await
    .unwrap();
    let id = store
        .write(async |tx| {
            agents::insert_worker_process(
                tx,
                &NewWorkerProcess {
                    agent_id: 2,
                    role: Role::TaskWorker,
                    area_id: Some(21),
                    model: Some("sonnet"),
                    session_id: "s2",
                    started_by: "human:ana",
                    now: at(10),
                },
            )
            .await
        })
        .await
        .unwrap();
    let read = async || {
        let mut conn = store.read().acquire().await.unwrap();
        agents::find_worker_process(&mut conn, &AgentName::parse("web-second").unwrap())
            .await
            .unwrap()
            .unwrap()
    };
    let row = read().await;
    assert_eq!(row.model.as_deref(), Some("sonnet"));
    assert_eq!(
        row.requested_model, None,
        "the start's model is no request until the start sets one"
    );

    store
        .write(async |tx| agents::set_requested_model(tx, id, Some("opus")).await)
        .await
        .unwrap();
    store
        .write(async |tx| {
            agents::set_worker_context(tx, id, Some("claude-sonnet-5-5"), Some(10)).await
        })
        .await
        .unwrap();
    let row = read().await;
    assert_eq!(row.model.as_deref(), Some("claude-sonnet-5-5"));
    assert_eq!(row.requested_model.as_deref(), Some("opus"));

    store
        .write(async |tx| agents::set_worker_context(tx, id, Some("<synthetic>"), None).await)
        .await
        .unwrap();
    store
        .write(async |tx| agents::forget_made_up_model(tx, id).await)
        .await
        .unwrap();
    let row = read().await;
    assert_eq!(row.model, None);
    assert_eq!(row.requested_model.as_deref(), Some("opus"));
}

#[tokio::test]
async fn a_start_without_a_model_has_no_request_and_a_later_start_sets_or_clears_it() {
    let (_dir, _paths, store) = open().await;
    exec(&store, SEED).await.unwrap();
    let id = 1;
    let read = async || {
        let mut conn = store.read().acquire().await.unwrap();
        agents::find_worker_process(&mut conn, &worker_name())
            .await
            .unwrap()
            .unwrap()
    };
    let row = read().await;
    assert_eq!(row.requested_model, None);
    assert_eq!(row.model.as_deref(), Some("opus"));

    store
        .write(async |tx| agents::set_requested_model(tx, id, Some("haiku")).await)
        .await
        .unwrap();
    let row = read().await;
    assert_eq!(row.requested_model.as_deref(), Some("haiku"));
    assert_eq!(row.model.as_deref(), Some("opus"));
    let mut conn = store.read().acquire().await.unwrap();
    let listed = agents::list_worker_processes(&mut conn).await.unwrap();
    drop(conn);
    assert_eq!(listed[0].requested_model.as_deref(), Some("haiku"));

    store
        .write(async |tx| agents::set_requested_model(tx, id, None).await)
        .await
        .unwrap();
    assert_eq!(read().await.requested_model, None);
}

#[tokio::test]
async fn a_task_model_is_set_read_and_cleared() {
    let (_dir, _paths, store) = open().await;
    exec(&store, SEED).await.unwrap();
    let read = async || {
        tasks::get_by_number(store.read(), t1())
            .await
            .unwrap()
            .unwrap()
    };
    assert_eq!(read().await.model, None);

    store
        .write(async |tx| tasks::set_model(tx, t1(), Some("opus"), at(5)).await)
        .await
        .unwrap();
    let row = read().await;
    assert_eq!(row.model.as_deref(), Some("opus"));
    assert_eq!(row.updated_at, at(5));
    assert_eq!(
        tasks::list(store.read(), false).await.unwrap()[0]
            .model
            .as_deref(),
        Some("opus")
    );

    store
        .write(async |tx| tasks::set_model(tx, t1(), None, at(6)).await)
        .await
        .unwrap();
    assert_eq!(read().await.model, None);

    let missing = TaskId::from_number(99).unwrap();
    let error = store
        .write(async |tx| tasks::set_model(tx, missing, Some("opus"), at(7)).await)
        .await
        .unwrap_err();
    assert!(error.to_string().contains("task does not exist"), "{error}");
}

#[tokio::test]
async fn an_area_advisor_is_set_read_and_cleared() {
    let (_dir, _paths, store) = open().await;
    exec(&store, SEED).await.unwrap();
    let area_id = 21;
    let read = async || {
        agents::find_area(store.read(), &web())
            .await
            .unwrap()
            .unwrap()
            .profile
    };
    assert_eq!(read().await.advisor, None);

    let with_advisor = AreaProfile {
        model: Some("sonnet".to_owned()),
        advisor: Some("opus".to_owned()),
        ..AreaProfile::default()
    };
    store
        .write(async |tx| agents::set_area_profile(tx, area_id, &with_advisor).await)
        .await
        .unwrap();
    assert_eq!(read().await, with_advisor);
    let listed = agents::list_areas(store.read()).await.unwrap();
    let web_row = listed.iter().find(|area| area.name == web()).unwrap();
    assert_eq!(web_row.profile.advisor.as_deref(), Some("opus"));

    let cleared = AreaProfile {
        advisor: None,
        ..with_advisor
    };
    store
        .write(async |tx| agents::set_area_profile(tx, area_id, &cleared).await)
        .await
        .unwrap();
    assert_eq!(read().await.advisor, None);
}
