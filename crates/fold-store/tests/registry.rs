use std::os::unix::fs::PermissionsExt;
use std::path::Path;

use fold_core::{HumanName, Timestamp};
use fold_store::Store;
use fold_store::projects::{self, MainSessionProcess, ProjectRow};
use tempfile::TempDir;

#[cfg(test)]
fn row(slug: &str, root: &str) -> ProjectRow {
    ProjectRow {
        slug: slug.to_owned(),
        name: slug.to_uppercase(),
        root: root.to_owned(),
    }
}

#[cfg(test)]
async fn registry_store() -> (TempDir, Store) {
    let dir = TempDir::new().unwrap();
    let store = Store::open_registry(&dir.path().join("registry.db"))
        .await
        .unwrap();
    (dir, store)
}

#[tokio::test]
async fn projects_are_registered_listed_by_slug_and_found() {
    let (_dir, store) = registry_store().await;
    let now = Timestamp::from_millis(5).unwrap();
    for project in [row("beta", "/b"), row("alpha", "/a")] {
        store
            .write(async |tx| projects::insert_project(tx, &project, now).await)
            .await
            .unwrap();
    }
    let listed = projects::list_projects(store.read()).await.unwrap();
    assert_eq!(listed, [row("alpha", "/a"), row("beta", "/b")]);
    assert_eq!(
        projects::find_project(store.read(), "beta").await.unwrap(),
        Some(row("beta", "/b"))
    );
    assert_eq!(
        projects::find_project(store.read(), "none").await.unwrap(),
        None
    );
    assert_eq!(
        projects::find_by_root(store.read(), "/a").await.unwrap(),
        Some(row("alpha", "/a"))
    );
    assert_eq!(
        projects::find_by_root(store.read(), "/none").await.unwrap(),
        None
    );
}

#[tokio::test]
async fn a_repeated_slug_or_root_is_a_unique_violation() {
    let (_dir, store) = registry_store().await;
    let now = Timestamp::from_millis(5).unwrap();
    store
        .write(async |tx| projects::insert_project(tx, &row("a", "/a"), now).await)
        .await
        .unwrap();
    for duplicate in [row("a", "/other"), row("other", "/a")] {
        let error = store
            .write(async |tx| projects::insert_project(tx, &duplicate, now).await)
            .await
            .unwrap_err();
        assert!(error.unique_violation());
    }
}

#[tokio::test]
async fn a_project_is_used_when_registered_and_each_touch_after_the_period_moves_it() {
    let (_dir, store) = registry_store().await;
    let at = |millis| Timestamp::from_millis(millis).unwrap();
    for (project, now) in [(row("alpha", "/a"), at(5)), (row("beta", "/b"), at(7))] {
        store
            .write(async |tx| projects::insert_project(tx, &project, now).await)
            .await
            .unwrap();
    }
    let uses = async || -> Vec<(String, i64)> {
        projects::list_registrations(store.read())
            .await
            .unwrap()
            .into_iter()
            .map(|entry| (entry.row.slug, entry.last_used_at.as_millis()))
            .collect()
    };
    assert_eq!(
        uses().await,
        [("alpha".to_owned(), 5), ("beta".to_owned(), 7)]
    );
    let touch = async |slug: &'static str, now, stale_before| {
        store
            .write(async |tx| projects::touch_project(tx, slug, at(now), at(stale_before)).await)
            .await
            .unwrap()
    };
    assert!(touch("alpha", 20, 10).await);
    assert!(
        !touch("alpha", 25, 15).await,
        "a use inside the period is kept"
    );
    assert!(!touch("none", 25, 15).await);
    assert_eq!(
        uses().await,
        [("alpha".to_owned(), 20), ("beta".to_owned(), 7)]
    );
    let found = projects::find_registration(store.read(), "alpha")
        .await
        .unwrap();
    assert_eq!(found.map(|entry| entry.last_used_at), Some(at(20)));
    assert_eq!(
        projects::find_registration(store.read(), "none")
            .await
            .unwrap(),
        None
    );
}

#[tokio::test]
async fn a_removed_project_keeps_its_row_and_slug_but_leaves_the_lists_of_projects_in_fold() {
    let (_dir, store) = registry_store().await;
    let at = |millis| Timestamp::from_millis(millis).unwrap();
    for project in [row("alpha", "/a"), row("beta", "/b")] {
        store
            .write(async |tx| projects::insert_project(tx, &project, at(5)).await)
            .await
            .unwrap();
    }
    let remove = async |slug: &'static str| {
        store
            .write(async |tx| projects::set_removed(tx, slug, at(9)).await)
            .await
            .unwrap()
    };
    let clear = async |slug: &'static str| {
        store
            .write(async |tx| projects::clear_removed(tx, slug).await)
            .await
            .unwrap()
    };
    assert!(remove("alpha").await);
    assert!(!remove("alpha").await, "a removed project stays as it is");
    assert!(!remove("none").await);

    assert_eq!(
        projects::list_projects(store.read()).await.unwrap(),
        [row("beta", "/b")]
    );
    assert_eq!(
        projects::find_project(store.read(), "alpha").await.unwrap(),
        None
    );
    assert_eq!(
        projects::find_by_root(store.read(), "/a").await.unwrap(),
        None
    );
    let all = projects::list_registrations(store.read()).await.unwrap();
    assert_eq!(
        all.iter()
            .map(|entry| (entry.row.slug.as_str(), entry.removed_at))
            .collect::<Vec<_>>(),
        [("alpha", Some(at(9))), ("beta", None)]
    );
    let found = projects::find_registration_by_root(store.read(), "/a")
        .await
        .unwrap()
        .unwrap();
    assert_eq!(
        (found.row, found.removed_at),
        (row("alpha", "/a"), Some(at(9)))
    );
    // The slug stays taken while the project is removed.
    assert!(
        store
            .write(async |tx| projects::insert_project(tx, &row("alpha", "/c"), at(10)).await)
            .await
            .unwrap_err()
            .unique_violation()
    );

    assert!(clear("alpha").await);
    assert!(!clear("alpha").await);
    assert!(
        !clear("beta").await,
        "a project in fold has no mark to clear"
    );
    assert_eq!(
        projects::find_project(store.read(), "alpha").await.unwrap(),
        Some(row("alpha", "/a"))
    );
}

#[cfg(test)]
fn mode(path: &Path) -> u32 {
    std::fs::metadata(path).unwrap().permissions().mode() & 0o777
}

#[tokio::test]
async fn the_registry_is_private_to_its_user_when_created_and_when_opened_again() {
    let dir = TempDir::new().unwrap();
    let folder = dir.path().join("data").join("fold");
    let path = folder.join("registry.db");
    let store = Store::open_registry(&path).await.unwrap();
    store
        .write(async |tx| {
            projects::ensure_human(tx, &HumanName::parse("ana").unwrap(), Timestamp::EPOCH).await
        })
        .await
        .unwrap();
    assert_eq!(mode(&folder), 0o700);
    for name in ["registry.db", "registry.db-wal", "registry.db-shm"] {
        assert_eq!(mode(&folder.join(name)), 0o600, "{name}");
    }
    store.close().await.unwrap();

    std::fs::set_permissions(&folder, std::fs::Permissions::from_mode(0o755)).unwrap();
    for name in ["registry.db", "registry.db-wal", "registry.db-shm"] {
        let file = folder.join(name);
        if file.exists() {
            std::fs::set_permissions(&file, std::fs::Permissions::from_mode(0o644)).unwrap();
        }
    }
    let store = Store::open_registry(&path).await.unwrap();
    assert_eq!(mode(&folder), 0o700);
    for name in ["registry.db", "registry.db-wal", "registry.db-shm"] {
        assert_eq!(mode(&folder.join(name)), 0o600, "{name}");
    }
    store.close().await.unwrap();
}

#[cfg(test)]
fn main_session(pid: u32, started: &str) -> MainSessionProcess {
    MainSessionProcess {
        pid,
        started: started.to_owned(),
    }
}

#[tokio::test]
async fn a_main_session_process_replaces_its_pid_and_removes_only_the_ended_rows_it_read() {
    let (_dir, store) = registry_store().await;
    let now = Timestamp::from_millis(5).unwrap();
    let record = async |process: MainSessionProcess, ended: Vec<MainSessionProcess>| {
        store
            .write(async |tx| {
                projects::record_main_session_process(tx, &process, &ended, now).await
            })
            .await
    };
    record(main_session(40, "100"), vec![]).await.unwrap();
    record(main_session(50, "200"), vec![]).await.unwrap();
    record(main_session(40, "300"), vec![]).await.unwrap();
    assert_eq!(
        projects::main_session_processes(store.read())
            .await
            .unwrap(),
        [main_session(40, "300"), main_session(50, "200")],
        "a newer process with the same pid replaces the row"
    );

    record(
        main_session(60, "400"),
        vec![main_session(40, "100"), main_session(50, "200")],
    )
    .await
    .unwrap();
    assert_eq!(
        projects::main_session_processes(store.read())
            .await
            .unwrap(),
        [main_session(40, "300"), main_session(60, "400")],
        "a row that another handshake recorded after the read stays"
    );

    for process in [main_session(1, "500"), main_session(70, "")] {
        assert!(record(process, vec![]).await.is_err());
    }
}

/// Opens the registry that the migrations before `version` and `rows` made, and returns it with its image from before and after the open. The open keeps everything but what `allowed` names.
#[cfg(test)]
async fn registry_upgraded(
    version: i64,
    rows: &str,
    allowed: &[fold_store::testing::image::Allowed],
) -> (TempDir, Store, fold_store::testing::image::Image) {
    use fold_store::testing::image::image;
    use fold_store::testing::upgrade::{self, Migrations};
    use sqlx::Connection;

    let dir = TempDir::new().unwrap();
    let path = dir.path().join("registry.db");
    let mut conn = upgrade::seeded_before(&path, Migrations::Registry, version, rows).await;
    let before = image(&mut conn).await;
    conn.close().await.unwrap();
    let store = Store::open_registry(&path).await.unwrap();
    let mut conn = store.read().acquire().await.unwrap();
    let after = image(&mut conn).await;
    let (broken, integrity) = upgrade::soundness(&mut conn).await;
    drop(conn);
    before.assert_kept_in(&after, allowed);
    assert!(broken.is_empty(), "{broken:?}");
    assert_eq!(integrity, "ok");
    (dir, store, after)
}

#[tokio::test]
async fn a_registry_from_before_main_session_processes_knows_no_main_session_and_records_the_next()
{
    let rows = fold_store::testing::upgrade::V0_12_REGISTRY_ROWS;
    let (_dir, store, after) = registry_upgraded(8, rows, &[]).await;
    assert_eq!(after.rows("main_session_processes"), 0);
    assert_eq!(projects::list_humans(store.read()).await.unwrap().len(), 2);
    store
        .write(async |tx| {
            projects::record_main_session_process(
                tx,
                &main_session(40, "100"),
                &[],
                Timestamp::from_millis(5).unwrap(),
            )
            .await
        })
        .await
        .unwrap();
    assert_eq!(
        projects::main_session_processes(store.read())
            .await
            .unwrap(),
        [main_session(40, "100")]
    );
}

#[tokio::test]
async fn the_upgrade_forgets_the_main_sessions_a_handshake_guessed_and_keeps_every_other_row() {
    use fold_store::testing::image::Allowed;

    let rows = format!(
        "{}INSERT INTO main_session_processes (pid, started, recorded_at) VALUES (40, '100', 1), (50, '200', 2);",
        fold_store::testing::upgrade::V0_12_REGISTRY_ROWS
    );
    let forgotten = [Allowed::Table {
        table: "main_session_processes",
        reason: "only fld claude and fld new record a main session; a guessed row can name the person's own terminal",
    }];
    let (_dir, store, after) = registry_upgraded(9, &rows, &forgotten).await;
    assert_eq!(after.rows("main_session_processes"), 0);
    assert!(
        projects::main_session_processes(store.read())
            .await
            .unwrap()
            .is_empty()
    );
    let slugs: Vec<String> = projects::list_registrations(store.read())
        .await
        .unwrap()
        .into_iter()
        .map(|found| found.row.slug)
        .collect();
    assert_eq!(slugs, ["old-site", "shop"]);
}
