use std::path::Path;

use fold_core::{CheckRunId, ProjectPaths};
use fold_store::Store;
use fold_store::reviews::checks;
use sqlx::Connection;
use sqlx::sqlite::{SqliteConnectOptions, SqliteConnection};

use crate::common::{exec, open};

/// A task `T-1` with its task workspace and changeset `C-1`, a proposal `P-1` with v1, the main workspace with its changeset `C-2`, and a submitted review batch of v1.
const SEED: &[&str] = &[
    "INSERT INTO agents (id, name, created_at) VALUES (1, 'backend', 0)",
    "INSERT INTO workers (id, agent_id, name, created_at) VALUES (1, 1, 'backend', 0)",
    "INSERT INTO tasks (id, number, title, created_by, created_at, updated_at) VALUES (1, 1, 'one', 'backend', 0, 0)",
    "INSERT INTO revisions (id, number, hash, tree_hash, created_at) VALUES (1, 1, 'h1', 't1', 0)",
    "INSERT INTO workspaces (id, number, task_id, worker_id, kind, path, base_revision_id, state, created_at) VALUES (1, 1, 1, 1, 'task', 'ws/t-1', 1, 'active', 0), (2, 2, NULL, 1, 'main', 'ws/main', 1, 'active', 0)",
    "INSERT INTO changesets (id, number, workspace_id, task_id, base_revision_id, tree_hash, message, stats, created_by, created_at) VALUES (1, 1, 1, 1, 1, 't2', 'm', '{\"files_added\":1,\"files_modified\":0,\"files_deleted\":0}', 'backend', 0), (2, 2, 2, NULL, 1, 't3', 'm', '{\"files_added\":1,\"files_modified\":0,\"files_deleted\":0}', 'backend', 0)",
    "INSERT INTO proposals (id, number, task_id, author_worker_id, title, created_at, updated_at) VALUES (1, 1, 1, 1, 'p', 0, 0)",
    "INSERT INTO proposal_versions (id, proposal_id, version, base_revision_id, tree_hash, head_changeset_id, created_by, created_at) VALUES (1, 1, 1, 1, 't2', 1, 'backend', 0)",
    "INSERT INTO review_batches (id, number, holder_worker_id, created_at) VALUES (1, 1, 1, 0)",
    "INSERT INTO review_batch_members (id, batch_id, proposal_id, version_id, position) VALUES (1, 1, 1, 1, 1)",
    "UPDATE review_batches SET state = 'submitted', submitted_at = 5 WHERE id = 1",
];

const VALID: &str = r#"{"summary":"s","parts":[{"name":"n","does":"d","files":["a"]}]}"#;
const WITHOUT_SUMMARY: &str = r#"{"parts":[{"name":"n","does":"d","files":["a"]}]}"#;
const WITHOUT_PARTS: &str = r#"{"summary":"s"}"#;

/// A finished proposal-stage run of the task workspace with this intent, as SQL text or NULL.
#[cfg(test)]
fn finished_run(number: u32, intent: Option<&str>) -> String {
    let intent = intent.map_or_else(|| "NULL".to_owned(), |text| format!("'{text}'"));
    format!(
        "INSERT INTO check_runs (number, stage, purpose, task_id, workspace_id, worker_id, base_revision_id, tree_hash, actor, title, state, reason, created_at, finished_at, intent) VALUES ({number}, 'proposal', 'create_proposal', 1, 1, 1, 1, '0000000000000000000000000000000000000000000000000000000000000000', 'backend', 'Title', 'failed', 'check_failed', 1, 2, {intent})"
    )
}

#[tokio::test]
async fn an_intent_without_its_summary_or_its_parts_is_refused() {
    let (_dir, _paths, store) = open().await;
    for sql in SEED {
        exec(&store, sql).await.unwrap();
    }
    let refused = [
        r#"{"parts": []}"#,
        WITHOUT_PARTS,
        WITHOUT_SUMMARY,
        r#"{"summary":"","parts":[{"name":"n","does":"d","files":["a"]}]}"#,
        r#"{"summary":"s","parts":{"name":"n"}}"#,
        r#"[1]"#,
    ];
    for (number, intent) in (1..).zip(refused) {
        let error = exec(&store, &finished_run(number, Some(intent)))
            .await
            .unwrap_err();
        assert!(
            error.to_string().contains("check_runs_intent_shape"),
            "{intent}: {error}"
        );
    }
    exec(&store, &finished_run(10, Some(VALID))).await.unwrap();
    exec(&store, &finished_run(11, None)).await.unwrap();
}

/// Rows as a project holds them before the migration: a run with a valid intent and its results, two runs whose intent lacks a key (one still running), a run without an intent, a direct change's run, and a batch's integration run with its members and the batch integration that names it.
#[cfg(test)]
fn old_rows() -> Vec<String> {
    let mut rows: Vec<String> = SEED.iter().map(|sql| (*sql).to_owned()).collect();
    rows.extend([
        format!(
            "INSERT INTO check_runs (id, number, stage, purpose, task_id, workspace_id, worker_id, base_revision_id, tree_hash, actor, title, evidence, intent, created_at) VALUES (3, 1, 'proposal', 'create_proposal', 1, 1, 1, 1, 'aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa', 'backend', 'Title', 'ran it', '{VALID}', 10)"
        ),
        "INSERT INTO check_results (run_id, position, kind, name, required, outcome, exit_code, duration_ms, log, log_bytes, truncated) VALUES (3, 0, 'setup', 'setup', 1, 'passed', 0, 4, X'6F6B', 2, 0)".to_owned(),
        "UPDATE check_runs SET state = 'failed', reason = 'check_failed', finished_at = 12 WHERE id = 3".to_owned(),
        format!(
            "INSERT INTO check_runs (id, number, stage, purpose, task_id, workspace_id, worker_id, base_revision_id, tree_hash, actor, title, intent, state, reason, created_at, finished_at) VALUES (4, 2, 'proposal', 'create_proposal', 1, 1, 1, 1, 'bbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbb', 'backend', 'Title', '{WITHOUT_PARTS}', 'failed', 'check_failed', 13, 14)"
        ),
        format!(
            "INSERT INTO check_runs (id, number, stage, purpose, task_id, workspace_id, worker_id, proposal_id, base_revision_id, tree_hash, actor, intent, created_at) VALUES (5, 3, 'proposal', 'update_proposal', 1, 1, 1, 1, 1, 'cccccccccccccccccccccccccccccccccccccccccccccccccccccccccccccccc', 'backend', '{WITHOUT_SUMMARY}', 15)"
        ),
        "INSERT INTO check_runs (id, number, stage, purpose, task_id, workspace_id, worker_id, base_revision_id, tree_hash, actor, state, reason, created_at, finished_at) VALUES (6, 4, 'proposal', 'check', 1, 1, 1, 1, 'dddddddddddddddddddddddddddddddddddddddddddddddddddddddddddddddd', 'backend', 'passed', NULL, 16, 17)".to_owned(),
        "INSERT INTO check_runs (id, number, stage, purpose, base_revision_id, tree_hash, actor, changeset_id, created_at) VALUES (7, 5, 'integration', 'integrate_direct', 1, 'eeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeee', 'main', 2, 18)".to_owned(),
        "INSERT INTO check_results (run_id, position, kind, name, required, outcome, exit_code, duration_ms, log, log_bytes, truncated) VALUES (7, 0, 'check', 'test', 1, 'failed', 1, 9, X'6E6F', 20, 1)".to_owned(),
        "UPDATE check_runs SET state = 'failed', reason = 'check_failed', finished_at = 19 WHERE id = 7".to_owned(),
        "INSERT INTO check_runs (id, number, stage, purpose, task_id, proposal_id, version_id, base_revision_id, tree_hash, actor, review_batch_id, created_at) VALUES (8, 6, 'integration', 'integrate', 1, 1, 1, 1, 'ffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffff', 'fold', 1, 20)".to_owned(),
        "INSERT INTO check_run_members (run_id, version_id) VALUES (8, 1)".to_owned(),
        "UPDATE check_runs SET state = 'failed', reason = 'check_failed', finished_at = 25 WHERE id = 8".to_owned(),
        "INSERT INTO review_batch_integrations (batch_id, outcome, check_run_id, created_at) VALUES (1, 'one_at_a_time', 8, 30)".to_owned(),
    ]);
    rows
}

/// Every row of the tables that hold or refer to check runs, as JSON text, in id order.
const DUMPS: &[&str] = &[
    "SELECT json_array(id, number, stage, purpose, task_id, workspace_id, worker_id, proposal_id, version_id, base_revision_id, tree_hash, actor, title, evidence, state, reason, created_at, finished_at, review_batch_id, intent, changeset_id) FROM check_runs ORDER BY id",
    "SELECT json_array(id, run_id, position, kind, name, required, outcome, exit_code, duration_ms, hex(log), log_bytes, truncated) FROM check_results ORDER BY id",
    "SELECT json_array(run_id, version_id) FROM check_run_members ORDER BY run_id, version_id",
    "SELECT json_array(id, batch_id, outcome, check_run_id, created_at) FROM review_batch_integrations ORDER BY id",
];

#[cfg(test)]
async fn dump(conn: &mut SqliteConnection) -> Vec<String> {
    let mut out = Vec::new();
    for sql in DUMPS {
        let rows: Vec<String> = sqlx::query_scalar(sqlx::AssertSqlSafe(*sql))
            .fetch_all(&mut *conn)
            .await
            .unwrap();
        out.extend(rows);
    }
    out
}

#[tokio::test]
async fn the_migration_clears_an_intent_without_a_key_and_keeps_every_other_value() {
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
    let rebuild = names
        .iter()
        .find(|name| name.ends_with("_check_runs_intent_null_safe.sql"))
        .map(|name| version(name))
        .unwrap();
    for name in names.iter().filter(|name| version(name) < rebuild) {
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
    let old = dump(&mut conn).await;
    assert_eq!(old.len(), 6 + 2 + 1 + 1, "the seed wrote every row");
    conn.close().await.unwrap();

    let store = Store::open_project(&paths).await.unwrap();
    let mut conn = SqliteConnection::connect_with(&options).await.unwrap();
    let new = dump(&mut conn).await;
    let cleared: Vec<String> = old
        .iter()
        .map(|row| {
            row.replace(
                &format!(",\"{}\",", WITHOUT_PARTS.replace('"', "\\\"")),
                ",null,",
            )
            .replace(
                &format!(",\"{}\",", WITHOUT_SUMMARY.replace('"', "\\\"")),
                ",null,",
            )
        })
        .collect();
    assert_ne!(cleared, old, "the seed holds intents without a key");
    assert_eq!(new, cleared, "only the intents without a key change");
    let broken: Vec<(String, i64)> =
        sqlx::query_as("SELECT \"table\", rowid FROM pragma_foreign_key_check")
            .fetch_all(&mut conn)
            .await
            .unwrap();
    assert!(broken.is_empty(), "{broken:?}");
    conn.close().await.unwrap();

    let run = |number| CheckRunId::from_number(number).unwrap();
    let valid = checks::get_run(store.read(), run(1))
        .await
        .unwrap()
        .unwrap();
    assert_eq!(
        valid.intent.map(|intent| intent.summary),
        Some("s".to_owned())
    );
    for number in [2, 3] {
        let cleared = checks::get_run(store.read(), run(number))
            .await
            .unwrap()
            .unwrap();
        assert_eq!(cleared.intent, None, "run {number}");
    }
    let running = checks::running_runs(store.read()).await.unwrap();
    let ids: Vec<_> = running.iter().map(|found| found.id).collect();
    assert_eq!(ids, [run(3)], "the running run reads without its intent");

    let refused = exec(&store, &finished_run(9, Some(WITHOUT_PARTS)))
        .await
        .unwrap_err();
    assert!(
        refused.to_string().contains("check_runs_intent_shape"),
        "{refused}"
    );
    for sql in [
        "UPDATE check_runs SET tree_hash = 'x' WHERE id = 5",
        "UPDATE check_runs SET intent = NULL WHERE id = 3",
        "DELETE FROM check_runs WHERE id = 5",
    ] {
        assert!(exec(&store, sql).await.is_err(), "{sql}");
    }
}
