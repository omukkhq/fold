use std::borrow::Cow;

use fold_core::ProjectPaths;
use fold_store::testing::image::{Allowed, Image, image};
use fold_store::testing::upgrade::{self, Migrations};
use fold_store::{Store, StoreError};
use sqlx::migrate::Migrator;
use sqlx::sqlite::{SqliteConnectOptions, SqliteConnection};
use sqlx::{Connection, Row};
use tempfile::TempDir;

pub async fn open() -> (TempDir, ProjectPaths, Store) {
    let dir = TempDir::new().unwrap();
    let paths = ProjectPaths::new(dir.path().join("project"));
    let store = Store::open_project(&paths).await.unwrap();
    (dir, paths, store)
}

pub async fn before_migration(paths: &ProjectPaths, description: &str) -> SqliteConnection {
    std::fs::create_dir_all(paths.db().parent().unwrap()).unwrap();
    let options = SqliteConnectOptions::new()
        .filename(paths.db())
        .create_if_missing(true)
        .foreign_keys(true);
    let mut conn = SqliteConnection::connect_with(&options).await.unwrap();
    let mut before: Migrator = sqlx::migrate!("./migrations/project");
    let added = before
        .migrations
        .iter()
        .position(|migration| migration.description == description)
        .unwrap();
    before.migrations = Cow::Owned(before.migrations[..added].to_vec());
    before.run(&mut conn).await.unwrap();
    conn
}

pub async fn exec(store: &Store, sql: &str) -> Result<(), StoreError> {
    store
        .write(async |tx| {
            sqlx::query(sqlx::AssertSqlSafe(sql))
                .execute(tx.conn())
                .await?;
            Ok::<_, StoreError>(())
        })
        .await
}

pub async fn count(store: &Store, sql: &str) -> i64 {
    sqlx::query(sqlx::AssertSqlSafe(sql))
        .fetch_one(store.read())
        .await
        .unwrap()
        .get::<i64, _>(0)
}

/// What the migrations after fold v0.12.0 change on purpose in rows an older database holds. A migration that rewrites, drops or renames something an older database holds adds it here with its reason, and every upgrade test allows it.
pub const PROJECT_CHANGES: &[Allowed] = &[];

/// A project database that this build opened after the migrations before `version` wrote `rows`. The open kept everything the older database held, and the file is sound.
pub struct Upgraded {
    pub _dir: TempDir,
    pub paths: ProjectPaths,
    pub before: Image,
    pub after: Image,
    pub store: Store,
}

pub async fn upgraded(version: i64, rows: &str) -> Upgraded {
    let dir = TempDir::new().unwrap();
    let paths = ProjectPaths::new(dir.path().join("project"));
    let mut conn = upgrade::seeded_before(&paths.db(), Migrations::Project, version, rows).await;
    let before = image(&mut conn).await;
    conn.close().await.unwrap();
    let store = Store::open_project(&paths).await.unwrap();
    let mut conn = store.read().acquire().await.unwrap();
    let after = image(&mut conn).await;
    let (broken, integrity) = upgrade::soundness(&mut conn).await;
    drop(conn);
    before.assert_kept_in(&after, PROJECT_CHANGES);
    assert!(broken.is_empty(), "foreign keys: {broken:?}");
    assert_eq!(integrity, "ok");
    Upgraded {
        _dir: dir,
        paths,
        before,
        after,
        store,
    }
}
