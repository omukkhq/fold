use std::path::Path;

use fold_core::reviews::checks::CancelCause;
use fold_core::{AgentName, CheckRunId, ProjectPaths};
use fold_store::Store;
use fold_store::reviews::checks;
use sqlx::Connection;
use sqlx::sqlite::{SqliteConnectOptions, SqliteConnection};

const SEED: &[&str] = &[
    "INSERT INTO agents (id, name, created_at) VALUES (1, 'backend', 0)",
    "INSERT INTO workers (id, agent_id, name, created_at) VALUES (1, 1, 'backend', 0)",
    "INSERT INTO tasks (id, number, title, created_by, created_at, updated_at) VALUES (1, 1, 'one', 'backend', 0, 0), (2, 2, 'two', 'backend', 0, 0)",
    "INSERT INTO revisions (id, number, hash, tree_hash, created_at) VALUES (1, 1, 'h1', 't1', 0)",
    "INSERT INTO workspaces (id, number, task_id, worker_id, kind, path, base_revision_id, state, created_at) VALUES (1, 1, 1, 1, 'task', 'ws/t-1', 1, 'active', 0), (2, 2, 2, 1, 'task', 'ws/t-2', 1, 'active', 0)",
];

/// A finished run of `T-1` with this state and reason.
#[cfg(test)]
fn finished_run(number: u32, state: &str, reason: &str) -> String {
    format!(
        "INSERT INTO check_runs (number, stage, purpose, task_id, workspace_id, worker_id, base_revision_id, tree_hash, actor, state, reason, created_at, finished_at) VALUES ({number}, 'proposal', 'check', 1, 1, 1, 1, '0000000000000000000000000000000000000000000000000000000000000000', 'backend', '{state}', '{reason}', 1, 2)"
    )
}

#[cfg(test)]
fn finished_event(task: u32, data: &str) -> String {
    format!(
        "INSERT INTO events (type, actor, task_id, data, created_at) VALUES ('checks.finished', 'fold', {task}, '{data}', 0)"
    )
}

/// The runs as a project holds them before the migration: 1 cancelled by a worker stop, whose older event names another actor, 2 cancelled by a project pause, 3 a plain cancel, 4 cancelled whose event holds an unknown cause, 5 cancelled with no event, 6 failed on its checks with a stray `by` in its event.
#[cfg(test)]
fn old_rows() -> Vec<String> {
    let mut rows: Vec<String> = SEED.iter().map(|sql| (*sql).to_owned()).collect();
    for (number, state, reason) in [
        (1, "failed", "cancelled"),
        (2, "failed", "cancelled"),
        (3, "failed", "cancelled"),
        (4, "failed", "cancelled"),
        (5, "failed", "cancelled"),
        (6, "failed", "check_failed"),
    ] {
        rows.push(finished_run(number, state, reason));
    }
    for data in [
        r#"{"run":"cr-1","state":"failed","reason":"cancelled","by":"older"}"#,
        r#"{"run":"cr-1","state":"failed","reason":"cancelled","by":"core-lead","cause":"worker_stop","stopped_worker":"backend"}"#,
        r#"{"run":"cr-2","state":"failed","reason":"cancelled","by":"human:tanim","cause":"project_pause"}"#,
        r#"{"run":"cr-3","state":"failed","reason":"cancelled","by":"backend"}"#,
        r#"{"run":"cr-4","state":"failed","reason":"cancelled","by":"main","cause":"other","stopped_worker":"backend"}"#,
        r#"{"run":"cr-6","state":"failed","reason":"check_failed","by":"stray"}"#,
    ] {
        rows.push(finished_event(1, data));
    }
    rows
}

#[tokio::test]
async fn the_migration_fills_the_cancel_of_a_cancelled_run_from_its_newest_event() {
    let dir = tempfile::tempdir().unwrap();
    let before = dir.path().join("before");
    std::fs::create_dir(&before).unwrap();
    let source = Path::new(concat!(env!("CARGO_MANIFEST_DIR"), "/migrations/project"));
    let names: Vec<String> = std::fs::read_dir(source)
        .unwrap()
        .map(|entry| entry.unwrap().file_name().into_string().unwrap())
        .filter(|name| name.ends_with(".sql"))
        .collect();
    let version = |name: &str| -> u32 { name.split('_').next().unwrap().parse().unwrap() };
    let migration = names
        .iter()
        .find(|name| name.ends_with("_check_runs_cancel_columns.sql"))
        .map(|name| version(name))
        .unwrap();
    for name in names.iter().filter(|name| version(name) < migration) {
        std::fs::copy(source.join(name), before.join(name)).unwrap();
    }
    let paths = ProjectPaths::new(dir.path().join("project"));
    std::fs::create_dir_all(paths.db().parent().unwrap()).unwrap();
    let options = SqliteConnectOptions::new()
        .filename(paths.db())
        .create_if_missing(true)
        .foreign_keys(true);
    let mut conn = SqliteConnection::connect_with(&options).await.unwrap();
    sqlx::migrate::Migrator::new(before.as_path())
        .await
        .unwrap()
        .run(&mut conn)
        .await
        .unwrap();
    for sql in old_rows() {
        sqlx::query(sqlx::AssertSqlSafe(sql))
            .execute(&mut conn)
            .await
            .unwrap();
    }
    conn.close().await.unwrap();

    let store = Store::open_project(&paths).await.unwrap();
    let run = async |number: u32| {
        let row = checks::get_run(store.read(), CheckRunId::from_number(number).unwrap())
            .await
            .unwrap()
            .unwrap();
        (row.cancelled_by, row.cancel_cause)
    };
    assert_eq!(
        run(1).await,
        (
            Some("core-lead".to_owned()),
            Some(CancelCause::WorkerStop(
                AgentName::parse("backend").unwrap()
            ))
        ),
        "the newest event of the run"
    );
    assert_eq!(
        run(2).await,
        (
            Some("human:tanim".to_owned()),
            Some(CancelCause::ProjectPause)
        )
    );
    assert_eq!(run(3).await, (Some("backend".to_owned()), None), "plain");
    assert_eq!(
        run(4).await,
        (Some("main".to_owned()), None),
        "an unknown cause is not copied"
    );
    assert_eq!(run(5).await, (None, None), "no event to read");
    assert_eq!(run(6).await, (None, None), "a run that was not cancelled");
    let leftover: i64 = sqlx::query_scalar(
        "SELECT COUNT(*) FROM check_runs WHERE number = 4 AND cancel_stopped_worker IS NOT NULL",
    )
    .fetch_one(store.read())
    .await
    .unwrap();
    assert_eq!(leftover, 0, "no worker without its cause");
}
