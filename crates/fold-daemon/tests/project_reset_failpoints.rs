#![cfg(test)]

use std::sync::Arc;
use std::time::Duration;

use fold_core::{Actor, codes};
use fold_daemon::daemon::{AppState, DaemonState};
use fold_daemon::http::assets::AssetSource;
use fold_daemon::projects::Projects;
use fold_daemon::services::projects::closing::closing_dir;
use fold_daemon::services::projects::{
    self as project_service, DEFAULT_SESSION_LIFETIME, reset_project,
};
use fold_store::Store;
use fold_vcs::git::Git;

use crate::deleted_projects::Running;

/// A daemon started again on the same host, which has opened nothing yet.
async fn restarted(running: &Running) -> AppState {
    let registry = Store::open_registry(&running.host.registry_db())
        .await
        .unwrap();
    Arc::new(DaemonState {
        projects: Projects::default()
            .with_registry(registry.clone())
            .with_closing_dir(closing_dir(&running.host)),
        registry,
        clock: Arc::new(running.clock.clone()),
        assets: AssetSource::Embedded,
        listen: "127.0.0.1:0".parse().unwrap(),
        session_lifetime: DEFAULT_SESSION_LIFETIME,
    })
}

async fn count(store: &Store, query: &'static str) -> i64 {
    sqlx::query_scalar(query)
        .fetch_one(store.read())
        .await
        .unwrap()
}

/// A reset that stops at `failpoint`, as a crash there would stop it, leaves its journal; the next open undoes it, so the old project opens whole with its task, its workspace and its directory, and the backup keeps only what the stop had made of the new project.
async fn a_stop_leaves_the_old_project_whole(failpoint: &str) -> (Running, std::path::PathBuf) {
    let running = Running::start().await;
    let workspace = running.handle.paths.ws_dir();
    let directories: Vec<_> = std::fs::read_dir(&workspace)
        .unwrap()
        .map(|entry| entry.unwrap().file_name())
        .collect();
    assert_eq!(directories.len(), 1);
    fail::cfg(failpoint, "return").unwrap();
    let stopped = reset_project(
        &running.state,
        &Actor::human(crate::common::ana()),
        "app",
        &Git::default(),
    )
    .await
    .unwrap_err();
    fail::remove(failpoint);
    assert_eq!(stopped.code(), Some(codes::FAILPOINT), "{stopped:?}");
    assert!(running.fold_dir().join("reset-journal").is_file());

    let state = restarted(&running).await;
    let handle = project_service::open(&state, "app").await.unwrap();
    assert_eq!(count(&handle.store, "SELECT count(*) FROM tasks").await, 1);
    assert_eq!(
        count(&handle.store, "SELECT count(*) FROM workspaces").await,
        1
    );
    for name in &directories {
        assert!(workspace.join(name).is_dir(), "{name:?}");
    }
    assert!(!running.fold_dir().join("reset-journal").exists());
    let backups: Vec<_> = std::fs::read_dir(running.fold_dir())
        .unwrap()
        .map(|entry| entry.unwrap().path())
        .filter(|path| {
            path.file_name()
                .unwrap()
                .to_string_lossy()
                .starts_with("backup-")
        })
        .collect();
    assert_eq!(backups.len(), 1, "{backups:?}");
    let backup = backups[0].clone();
    (running, backup)
}

#[tokio::test]
async fn a_stop_while_the_old_data_moves_leaves_the_old_project_whole() {
    let (_running, backup) = a_stop_leaves_the_old_project_whole("project_reset_moving").await;
    assert_eq!(std::fs::read_dir(backup).unwrap().count(), 0);
}

#[tokio::test]
async fn a_stop_after_the_new_project_was_made_leaves_the_old_project_whole() {
    let (_running, backup) =
        a_stop_leaves_the_old_project_whole("project_reset_before_commit").await;
    let unfinished = backup.join("unfinished-reset");
    assert!(unfinished.join("fold.db").is_file());
    assert_eq!(std::fs::read_dir(backup).unwrap().count(), 1);
}

/// A reset that fails after it made the new project, as when its store cannot be closed, undoes the moves at once: the old project opens again in the same daemon with its board and workspace, the journal is gone, and the next reset goes through.
#[tokio::test]
async fn a_failed_reset_puts_the_old_project_back_open() {
    let running = Running::start().await;
    let human = Actor::human(crate::common::ana());
    fail::cfg("project_reset_before_commit", "return(error)").unwrap();
    let failed = reset_project(&running.state, &human, "app", &Git::default())
        .await
        .unwrap_err();
    fail::remove("project_reset_before_commit");
    assert_eq!(failed.code(), Some(codes::INTERNAL_ERROR), "{failed:?}");
    assert!(!running.fold_dir().join("reset-journal").exists());
    let handle = project_service::handle(&running.state, "app")
        .await
        .unwrap();
    assert_eq!(count(&handle.store, "SELECT count(*) FROM tasks").await, 1);
    assert_eq!(
        count(&handle.store, "SELECT count(*) FROM workspaces").await,
        1
    );
    drop(handle);
    let reset = reset_project(&running.state, &human, "app", &Git::default())
        .await
        .unwrap();
    assert!(reset.backup.ends_with("Z-2"), "{reset:?}");
    let handle = project_service::handle(&running.state, "app")
        .await
        .unwrap();
    assert_eq!(count(&handle.store, "SELECT count(*) FROM tasks").await, 0);
}

/// A reset takes the remote and folder locks before the integration turn, in the order of `fld pull` and `fld record`, which wait for the turn while they hold them: a pull that holds the remote lock gets the turn while a reset waits, and the reset is then refused instead of both waiting for ever.
#[tokio::test]
async fn a_reset_waits_for_the_remote_lock_before_it_takes_the_turn() {
    let running = Running::start().await;
    let remote = running.handle.remote_lock.clone().lock_owned().await;
    let state = running.state.clone();
    let mut reset = tokio::spawn(async move {
        reset_project(
            &state,
            &Actor::human(crate::common::ana()),
            "app",
            &Git::default(),
        )
        .await
    });
    assert!(
        tokio::time::timeout(Duration::from_millis(500), &mut reset)
            .await
            .is_err(),
        "the reset waits for the remote lock"
    );
    let turn = tokio::time::timeout(Duration::from_secs(10), running.handle.integration.lock())
        .await
        .expect("a waiting reset holds no integration turn");
    drop(remote);
    let refused = tokio::time::timeout(Duration::from_secs(10), reset)
        .await
        .expect("the reset ends once the remote lock is free")
        .unwrap()
        .unwrap_err();
    assert_eq!(
        refused.code(),
        Some(codes::INTEGRATION_RUNNING),
        "{refused:?}"
    );
    drop(turn);
    assert!(!running.fold_dir().join("reset-journal").exists());
}
