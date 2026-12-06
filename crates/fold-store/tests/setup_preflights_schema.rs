use fold_core::object::ObjectHash;
use fold_core::{RevisionId, Timestamp};
use fold_store::Store;
use fold_store::reviews::preflight::{
    NewPreflight, PreflightResult, insert_preflight, latest_preflight, override_latest_failure,
};

use crate::common::{exec, open};

#[cfg(test)]
async fn seeded() -> (tempfile::TempDir, Store) {
    let (dir, _paths, store) = open().await;
    exec(
        &store,
        "INSERT INTO revisions (id, number, hash, tree_hash, parent_id, created_at) VALUES (1, 1, 'h1', 't1', NULL, 0), (2, 2, 'h2', 't2', 1, 0)",
    )
    .await
    .unwrap();
    (dir, store)
}

#[cfg(test)]
fn at(millis: i64) -> Timestamp {
    Timestamp::from_millis(millis).unwrap()
}

#[cfg(test)]
fn result(revision: u32, result: PreflightResult, log: &'static str) -> NewPreflight<'static> {
    NewPreflight {
        revision: RevisionId::from_number(revision).unwrap(),
        checks_file: Some(ObjectHash::from_bytes([7; 32])),
        result,
        exit_code: (result == PreflightResult::Failed).then_some(4),
        log,
        started_at: at(10),
        finished_at: at(20),
    }
}

#[tokio::test]
async fn the_newest_result_decides_and_only_an_open_failure_takes_an_override() {
    let (_dir, store) = seeded().await;
    assert_eq!(latest_preflight(store.read()).await.unwrap(), None);
    let overridden = store
        .write(async |tx| override_latest_failure(tx, "human:ana", at(30)).await)
        .await
        .unwrap();
    assert!(!overridden, "no result has nothing to override");

    store
        .write(async |tx| {
            insert_preflight(tx, &result(1, PreflightResult::Failed, "no .env\n")).await
        })
        .await
        .unwrap();
    let failed = latest_preflight(store.read()).await.unwrap().unwrap();
    assert_eq!(failed.revision, RevisionId::from_number(1).unwrap());
    assert_eq!(failed.exit_code, Some(4));
    assert_eq!(failed.log, "no .env\n");
    assert!(failed.refuses_starts());

    let first = store
        .write(async |tx| override_latest_failure(tx, "human:ana", at(30)).await)
        .await
        .unwrap();
    let second = store
        .write(async |tx| override_latest_failure(tx, "human:bob", at(40)).await)
        .await
        .unwrap();
    assert!(first && !second, "a failure takes one override");
    let overridden = latest_preflight(store.read()).await.unwrap().unwrap();
    assert_eq!(overridden.overridden_by.as_deref(), Some("human:ana"));
    assert_eq!(overridden.overridden_at, Some(at(30)));
    assert!(!overridden.refuses_starts());

    store
        .write(async |tx| insert_preflight(tx, &result(2, PreflightResult::NoSetup, "")).await)
        .await
        .unwrap();
    let newest = latest_preflight(store.read()).await.unwrap().unwrap();
    assert_eq!(newest.result, PreflightResult::NoSetup);
    assert!(!newest.refuses_starts());
    let overridden = store
        .write(async |tx| override_latest_failure(tx, "human:ana", at(50)).await)
        .await
        .unwrap();
    assert!(!overridden, "only a failure takes an override");
}

#[tokio::test]
async fn a_result_needs_its_revision_and_rows_are_never_deleted() {
    let (_dir, store) = seeded().await;
    let missing = store
        .write(async |tx| insert_preflight(tx, &result(9, PreflightResult::Passed, "")).await)
        .await;
    assert!(missing.is_err(), "r9 does not exist");
    store
        .write(async |tx| insert_preflight(tx, &result(1, PreflightResult::Passed, "")).await)
        .await
        .unwrap();
    assert!(exec(&store, "DELETE FROM setup_preflights").await.is_err());
    assert!(
        exec(
            &store,
            "UPDATE setup_preflights SET overridden_by = 'human:ana', overridden_at = 1"
        )
        .await
        .is_err(),
        "only a failure takes an override"
    );
}
