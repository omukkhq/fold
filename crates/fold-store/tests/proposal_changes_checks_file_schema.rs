#![cfg(test)]

use std::borrow::Cow;

use crate::common::{exec, open};
use fold_core::{ProposalId, TaskId};
use fold_store::reviews;
use fold_store::testing::assert_append_only;
use sqlx::Connection;
use sqlx::migrate::Migrator;
use sqlx::sqlite::{SqliteConnectOptions, SqliteConnection};

/// The proposal `P-1` of task `T-1` by the worker `backend`, with v1 only.
const SEED: &str = "
INSERT INTO agents (id, name, created_at) VALUES (1, 'backend', 0);
INSERT INTO workers (id, agent_id, name, created_at) VALUES (1, 1, 'backend', 0);
INSERT INTO tasks (id, number, title, created_by, created_at, updated_at) VALUES (1, 1, 'one', 'backend', 0, 0);
INSERT INTO revisions (id, number, hash, tree_hash, created_at) VALUES (1, 1, 'h1', 't1', 0);
INSERT INTO workspaces (id, number, task_id, worker_id, kind, path, base_revision_id, state, created_at) VALUES (1, 1, 1, 1, 'task', 'ws/t-1', 1, 'active', 0);
INSERT INTO changesets (id, number, workspace_id, task_id, base_revision_id, tree_hash, message, stats, created_by, created_at) VALUES (1, 1, 1, 1, 1, 't2', 'm', '{\"files_added\":1,\"files_modified\":0,\"files_deleted\":0}', 'backend', 0);
INSERT INTO proposals (id, number, task_id, author_worker_id, title, created_at, updated_at) VALUES (1, 1, 1, 1, 'p', 0, 0);
INSERT INTO proposal_versions (id, proposal_id, version, base_revision_id, tree_hash, head_changeset_id, created_by, created_at) VALUES (1, 1, 1, 1, 't2', 1, 'backend', 0);
";

#[tokio::test]
async fn a_version_written_before_the_column_does_not_change_the_checks_file() {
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
        .position(|migration| migration.description == "proposal version changes checks file")
        .unwrap();
    before.migrations = Cow::Owned(before.migrations[..added].to_vec());
    before.run(&mut conn).await.unwrap();
    sqlx::raw_sql(SEED).execute(&mut conn).await.unwrap();

    let after: Migrator = sqlx::migrate!("./migrations/project");
    after.run(&mut conn).await.unwrap();

    let flag: bool =
        sqlx::query_scalar("SELECT changes_checks_file FROM proposal_versions WHERE id = 1")
            .fetch_one(&mut conn)
            .await
            .unwrap();
    assert!(!flag);
}

#[tokio::test]
async fn a_version_that_predates_the_flag_reads_false_through_every_read() {
    let (_dir, _paths, store) = open().await;
    exec(&store, SEED).await.unwrap();
    let proposal = ProposalId::from_number(1).unwrap();
    let task = TaskId::from_number(1).unwrap();
    let row = reviews::get_proposal(store.read(), proposal)
        .await
        .unwrap()
        .unwrap();
    assert!(!row.changes_checks_file);
    let mut conn = store.read().acquire().await.unwrap();
    let summaries = reviews::proposal_summaries(&mut conn, Some(task))
        .await
        .unwrap();
    assert!(!summaries[0].changes_checks_file);
}

#[tokio::test]
async fn the_flag_never_changes_and_holds_only_zero_or_one() {
    let (_dir, _paths, store) = open().await;
    exec(&store, SEED).await.unwrap();
    let error = exec(
        &store,
        "UPDATE proposal_versions SET changes_checks_file = 1 WHERE id = 1",
    )
    .await
    .unwrap_err();
    assert!(error.to_string().contains("append-only"), "{error}");
    assert_append_only(&store, "proposal_versions").await;
    let error = exec(
        &store,
        "INSERT INTO proposal_versions (id, proposal_id, version, base_revision_id, tree_hash, head_changeset_id, created_by, created_at, changes_checks_file) VALUES (2, 1, 2, 1, 't2', 1, 'backend', 2, 2)",
    )
    .await
    .unwrap_err();
    assert_eq!(
        error.constraint().as_deref(),
        Some("proposal_versions_changes_checks_file_flag")
    );
}
