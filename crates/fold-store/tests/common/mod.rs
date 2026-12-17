use std::borrow::Cow;

use fold_core::ProjectPaths;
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
