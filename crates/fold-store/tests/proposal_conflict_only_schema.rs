#![cfg(test)]

use std::borrow::Cow;

use crate::common::{exec, open};
use fold_core::ProposalId;
use fold_core::events::EventActor;
use fold_core::reviews::{HumanReviewMark, VersionReviews, kept_human_approval};
use fold_store::reviews::{human_approval_kept, review_facts};
use fold_store::{Store, StoreError};
use sqlx::Connection;
use sqlx::migrate::Migrator;
use sqlx::sqlite::{SqliteConnectOptions, SqliteConnection};

/// The proposal `P-1` of task `T-1` by the worker `backend`, with v1 approved by the review lead `review` and the human `ana`.
const SEED: &str = "
INSERT INTO agents (id, name, created_at) VALUES (1, 'backend', 0), (2, 'review', 0);
INSERT INTO workers (id, agent_id, name, created_at) VALUES (1, 1, 'backend', 0), (2, 2, 'review', 0);
INSERT INTO tasks (id, number, title, created_by, created_at, updated_at) VALUES (1, 1, 'one', 'backend', 0, 0);
INSERT INTO revisions (id, number, hash, tree_hash, created_at) VALUES (1, 1, 'h1', 't1', 0);
INSERT INTO workspaces (id, number, task_id, worker_id, kind, path, base_revision_id, state, created_at) VALUES (1, 1, 1, 1, 'task', 'ws/t-1', 1, 'active', 0);
INSERT INTO changesets (id, number, workspace_id, task_id, base_revision_id, tree_hash, message, created_by, created_at) VALUES (1, 1, 1, 1, 1, 't2', 'm', 'backend', 0);
INSERT INTO proposals (id, number, task_id, author_worker_id, title, created_at, updated_at) VALUES (1, 1, 1, 1, 'p', 0, 0);
INSERT INTO proposal_versions (id, proposal_id, version, base_revision_id, tree_hash, head_changeset_id, created_by, created_at) VALUES (1, 1, 1, 1, 't2', 1, 'backend', 0);
INSERT INTO reviews (id, version_id, reviewer_worker_id, reviewer_human, verdict, body, created_at) VALUES (1, 1, 2, NULL, 'approve', 'ok', 1), (2, 1, NULL, 'ana', 'approve', 'ok', 2);
";

fn p1() -> ProposalId {
    ProposalId::from_number(1).unwrap()
}

fn mark() -> HumanReviewMark {
    HumanReviewMark {
        reviewer: None,
        reason: "touches auth".to_owned(),
        set_by: EventActor::parse("planner").unwrap(),
    }
}

async fn add_version(store: &Store, version: u32, conflict_only: bool) {
    exec(
        store,
        &format!(
            "INSERT INTO proposal_versions (id, proposal_id, version, base_revision_id, tree_hash, head_changeset_id, created_by, created_at, conflict_only) VALUES ({version}, 1, {version}, 1, 't2', 1, 'backend', {version}, {})",
            i32::from(conflict_only)
        ),
    )
    .await
    .unwrap();
}

/// `human_approval_kept` of P-1, and `kept_human_approval` over every version of P-1 with its stored flag and reviews.
async fn kept_both_ways(store: &Store, mark: Option<&HumanReviewMark>) -> (bool, bool) {
    let mut conn = store.read().acquire().await.unwrap();
    let kept = human_approval_kept(&mut conn, p1(), mark).await.unwrap();
    let flags: Vec<(u32, bool)> = sqlx::query_as(
        "SELECT version, conflict_only FROM proposal_versions WHERE proposal_id = 1 ORDER BY version",
    )
    .fetch_all(&mut *conn)
    .await
    .unwrap();
    let mut reviews = Vec::new();
    for (version, _) in &flags {
        reviews.push(review_facts(&mut *conn, p1(), *version).await.unwrap());
    }
    let versions: Vec<VersionReviews<'_>> = flags
        .iter()
        .zip(&reviews)
        .map(|((_, conflict_only), reviews)| VersionReviews {
            reviews,
            conflict_only: *conflict_only,
        })
        .collect();
    (kept, kept_human_approval(mark, &versions))
}

#[tokio::test]
async fn a_version_written_before_the_column_is_not_conflict_only() {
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
        .position(|migration| migration.description == "proposal version conflict only")
        .unwrap();
    before.migrations = Cow::Owned(before.migrations[..added].to_vec());
    before.run(&mut conn).await.unwrap();
    sqlx::raw_sql(SEED).execute(&mut conn).await.unwrap();

    let after: Migrator = sqlx::migrate!("./migrations/project");
    after.run(&mut conn).await.unwrap();

    let flag: bool = sqlx::query_scalar("SELECT conflict_only FROM proposal_versions WHERE id = 1")
        .fetch_one(&mut conn)
        .await
        .unwrap();
    assert!(!flag);
}

#[tokio::test]
async fn the_flag_never_changes_and_holds_only_zero_or_one() {
    let (_dir, _paths, store) = open().await;
    exec(&store, SEED).await.unwrap();
    let error = exec(
        &store,
        "UPDATE proposal_versions SET conflict_only = 1 WHERE id = 1",
    )
    .await
    .unwrap_err();
    assert!(error.to_string().contains("append-only"), "{error}");
    let error: StoreError = exec(
        &store,
        "INSERT INTO proposal_versions (id, proposal_id, version, base_revision_id, tree_hash, head_changeset_id, created_by, created_at, conflict_only) VALUES (2, 1, 2, 1, 't2', 1, 'backend', 2, 2)",
    )
    .await
    .unwrap_err();
    assert_eq!(
        error.constraint().as_deref(),
        Some("proposal_versions_conflict_only_flag")
    );
}

#[tokio::test]
async fn a_conflict_only_version_keeps_the_human_approval_until_a_version_that_is_not() {
    let (_dir, _paths, store) = open().await;
    exec(&store, SEED).await.unwrap();
    let mark = mark();

    // The current version is v1: nothing to keep, though a human approved it.
    assert_eq!(kept_both_ways(&store, Some(&mark)).await, (false, false));

    add_version(&store, 2, true).await;
    assert_eq!(kept_both_ways(&store, Some(&mark)).await, (true, true));
    assert_eq!(
        kept_both_ways(&store, None).await,
        (false, false),
        "without the mark no human approval is kept"
    );
    // No review row is copied onto the conflict-only version.
    let mut conn = store.read().acquire().await.unwrap();
    assert!(review_facts(&mut *conn, p1(), 2).await.unwrap().is_empty());
    drop(conn);

    add_version(&store, 3, false).await;
    assert_eq!(kept_both_ways(&store, Some(&mark)).await, (false, false));
}
