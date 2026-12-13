use fold_core::Timestamp;
use fold_core::object::ObjectHash;
use fold_core::reviews::checks::{FolderKind, FolderPhase, Outcome};
use fold_store::Store;
use fold_store::workspaces::{
    DueRun, FailedCleanup, end_failed_cleanup, finish_due, list_due, mark_due,
    open_failed_cleanups, record_failed_cleanup,
};

use crate::common::{count, exec, open};

#[cfg(test)]
fn at(millis: i64) -> Timestamp {
    Timestamp::from_millis(millis).unwrap()
}

#[cfg(test)]
fn due(folder: &str, kind: FolderKind, phase: FolderPhase, millis: i64) -> DueRun {
    DueRun {
        folder: folder.to_owned(),
        kind,
        phase,
        tree: ObjectHash::from_bytes([3; 32]),
        due_at: at(millis),
    }
}

#[cfg(test)]
fn failed(folder: &str, outcome: Outcome, millis: i64) -> FailedCleanup {
    FailedCleanup {
        folder: folder.to_owned(),
        kind: FolderKind::Workspace,
        tree: ObjectHash::from_bytes([4; 32]),
        outcome,
        exit_code: (outcome == Outcome::Failed).then_some(2),
        log: "no such container\n".to_owned(),
        failed_at: at(millis),
        ended_at: None,
    }
}

#[cfg(test)]
async fn mark(store: &Store, run: DueRun) -> bool {
    store
        .write(async |tx| mark_due(tx, &run).await)
        .await
        .unwrap()
}

#[tokio::test]
async fn a_due_run_survives_a_restart_and_leaves_when_it_finishes() {
    let (_dir, paths, store) = open().await;
    assert!(list_due(store.read()).await.unwrap().is_empty());
    let setup = due("ws/t-1", FolderKind::Workspace, FolderPhase::Setup, 10);
    let cleanup = due("ws/t-1", FolderKind::Workspace, FolderPhase::Cleanup, 20);
    let other = due("checks/main", FolderKind::Check, FolderPhase::Cleanup, 30);
    assert!(mark(&store, setup.clone()).await);
    assert!(mark(&store, cleanup.clone()).await);
    assert!(mark(&store, other.clone()).await);
    assert!(
        !mark(
            &store,
            due("ws/t-1", FolderKind::Workspace, FolderPhase::Setup, 99)
        )
        .await,
        "a phase is due once for a folder, and the first record stays"
    );
    store.close().await.unwrap();

    let reopened = Store::open_project(&paths).await.unwrap();
    assert_eq!(
        list_due(reopened.read()).await.unwrap(),
        [setup.clone(), cleanup.clone(), other.clone()]
    );
    let finished = reopened
        .write(async |tx| finish_due(tx, "ws/t-1", FolderPhase::Setup).await)
        .await
        .unwrap();
    let again = reopened
        .write(async |tx| finish_due(tx, "ws/t-1", FolderPhase::Setup).await)
        .await
        .unwrap();
    assert!(finished && !again);
    assert_eq!(list_due(reopened.read()).await.unwrap(), [cleanup, other]);
    assert!(
        mark(&reopened, setup).await,
        "a finished phase can be due again"
    );
}

#[tokio::test]
async fn a_due_run_needs_a_folder_a_kind_and_a_phase_that_the_table_knows() {
    let (_dir, _paths, store) = open().await;
    for values in [
        "'', 'check', 'setup'",
        "'f', 'other', 'setup'",
        "'f', 'check', 'later'",
    ] {
        let sql = format!(
            "INSERT INTO folder_runs_due (folder, kind, phase, tree_hash, due_at) VALUES ({values}, 't', 1)"
        );
        assert!(exec(&store, &sql).await.is_err(), "{values}");
    }
}

#[tokio::test]
async fn a_failed_cleanup_is_open_until_a_pass_ends_it() {
    let (_dir, paths, store) = open().await;
    assert!(open_failed_cleanups(store.read()).await.unwrap().is_empty());
    let first = failed("ws/t-1", Outcome::Failed, 100);
    let timed_out = failed("ws/t-2", Outcome::TimedOut, 200);
    for record in [&first, &timed_out] {
        assert!(
            store
                .write(async |tx| record_failed_cleanup(tx, record).await)
                .await
                .unwrap()
        );
    }
    let repeat = store
        .write(async |tx| {
            record_failed_cleanup(tx, &failed("ws/t-1", Outcome::TimedOut, 300)).await
        })
        .await
        .unwrap();
    assert!(!repeat, "a folder keeps its first open failure");
    store.close().await.unwrap();

    let store = Store::open_project(&paths).await.unwrap();
    assert_eq!(
        open_failed_cleanups(store.read()).await.unwrap(),
        [first.clone(), timed_out.clone()]
    );
    let ended = store
        .write(async |tx| end_failed_cleanup(tx, "ws/t-1", at(150)).await)
        .await
        .unwrap();
    let ended_again = store
        .write(async |tx| end_failed_cleanup(tx, "ws/t-1", at(160)).await)
        .await
        .unwrap();
    let unknown = store
        .write(async |tx| end_failed_cleanup(tx, "ws/none", at(160)).await)
        .await
        .unwrap();
    assert!(ended && !ended_again && !unknown);
    assert_eq!(
        open_failed_cleanups(store.read()).await.unwrap(),
        [timed_out]
    );
    assert_eq!(
        count(&store, "SELECT COUNT(*) FROM failed_cleanups").await,
        2
    );
    assert_eq!(
        count(
            &store,
            "SELECT ended_at FROM failed_cleanups WHERE folder = 'ws/t-1'"
        )
        .await,
        150
    );

    let again = store
        .write(async |tx| record_failed_cleanup(tx, &failed("ws/t-1", Outcome::Failed, 400)).await)
        .await
        .unwrap();
    assert!(again, "a folder whose failure ended can fail again");
    assert_eq!(open_failed_cleanups(store.read()).await.unwrap().len(), 2);
}

#[tokio::test]
async fn a_failed_cleanup_takes_only_a_failure_and_never_changes_but_its_end() {
    let (_dir, _paths, store) = open().await;
    for bad in [
        failed("ws/t-1", Outcome::Passed, 1),
        failed("ws/t-1", Outcome::Skipped, 1),
        FailedCleanup {
            ended_at: Some(at(2)),
            ..failed("ws/t-1", Outcome::Failed, 1)
        },
    ] {
        let refused = store
            .write(async |tx| record_failed_cleanup(tx, &bad).await)
            .await;
        assert!(refused.is_err(), "{bad:?}");
    }
    store
        .write(async |tx| record_failed_cleanup(tx, &failed("ws/t-1", Outcome::Failed, 100)).await)
        .await
        .unwrap();
    assert!(exec(&store, "DELETE FROM failed_cleanups").await.is_err());
    for change in [
        "folder = 'ws/t-9'",
        "tree_hash = 'x'",
        "log = 'other'",
        "failed_at = 5",
        "outcome = 'timed_out'",
        "ended_at = 50",
    ] {
        let sql = format!("UPDATE failed_cleanups SET {change}");
        assert!(exec(&store, &sql).await.is_err(), "{change}");
    }
    exec(&store, "UPDATE failed_cleanups SET ended_at = 100")
        .await
        .unwrap();
    assert!(
        exec(&store, "UPDATE failed_cleanups SET ended_at = 200")
            .await
            .is_err(),
        "an ended row never changes"
    );
    assert!(
        exec(
            &store,
            "INSERT INTO failed_cleanups (folder, kind, tree_hash, outcome, failed_at) VALUES ('f', 'check', 't', 'passed', 1)"
        )
        .await
        .is_err()
    );
}
