use std::borrow::Cow;
use std::path::Path;

use sqlx::Connection;
use sqlx::migrate::Migrator;
use sqlx::sqlite::{SqliteConnectOptions, SqliteConnection};

use super::image::Allowed;

/// The first project migration that fold v0.12.0 did not ship; its last one is 0110.
pub const V0_12_PROJECT_NEXT: i64 = 111;

/// The first registry migration that fold v0.12.0 did not ship; its last one is 0007.
pub const V0_12_REGISTRY_NEXT: i64 = 8;

/// The rows of a project that fold v0.12.0 worked on for a few days, for a database at [`V0_12_PROJECT_NEXT`].
pub const V0_12_PROJECT_ROWS: &str = include_str!("v0_12_0_project.sql");

/// The rows of a host registry that fold v0.12.0 used, for a database at [`V0_12_REGISTRY_NEXT`].
pub const V0_12_REGISTRY_ROWS: &str = include_str!("v0_12_0_registry.sql");

/// What the project migrations after fold v0.12.0 change on purpose in rows an older database holds. A migration that rewrites, drops or renames something an older database holds adds it here with its reason, and every upgrade test of the store and the daemon allows it.
pub const PROJECT_CHANGES: &[Allowed] = &[Allowed::Trigger {
    name: "plan_decisions_adoption_human",
    reason: "the main agent adopts tasks into a milestone itself, with the user's words or under the goal's granted delegation, so an adoption decision is not held to a human",
}];

/// What the registry migrations after fold v0.12.0 change on purpose in the rows that release wrote.
pub const REGISTRY_CHANGES: &[Allowed] = &[];

/// Which migrations a database takes.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Migrations {
    Project,
    Registry,
}

impl Migrations {
    fn migrator(self) -> Migrator {
        match self {
            Self::Project => sqlx::migrate!("./migrations/project"),
            Self::Registry => sqlx::migrate!("./migrations/registry"),
        }
    }

    /// The version of every migration this build has, in order.
    pub fn versions(self) -> Vec<i64> {
        self.migrator()
            .migrations
            .iter()
            .map(|migration| migration.version)
            .collect()
    }
}

/// Creates the database at `path` with every migration of `set` before `version` applied, as the release that ended there left it, and returns a connection to it with foreign keys on. `version` must be a migration of this build.
pub async fn database_before(path: &Path, set: Migrations, version: i64) -> SqliteConnection {
    if let Some(folder) = path.parent() {
        std::fs::create_dir_all(folder).expect("create the database folder");
    }
    let options = SqliteConnectOptions::new()
        .filename(path)
        .create_if_missing(true)
        .foreign_keys(true);
    let mut conn = SqliteConnection::connect_with(&options)
        .await
        .expect("create the database");
    let mut before = set.migrator();
    let at = before
        .migrations
        .iter()
        .position(|migration| migration.version == version)
        .unwrap_or_else(|| panic!("this build has no migration {version}"));
    before.migrations = Cow::Owned(before.migrations[..at].to_vec());
    before
        .run(&mut conn)
        .await
        .expect("apply the earlier migrations");
    conn
}

/// [`database_before`] at `version` with `rows` written in one transaction.
pub async fn seeded_before(
    path: &Path,
    set: Migrations,
    version: i64,
    rows: &str,
) -> SqliteConnection {
    let mut conn = database_before(path, set, version).await;
    let mut tx = conn.begin().await.expect("begin the seed");
    sqlx::raw_sql(sqlx::AssertSqlSafe(rows))
        .execute(&mut *tx)
        .await
        .expect("write the seed rows");
    tx.commit().await.expect("commit the seed");
    conn
}

/// The project database at `path` as fold v0.12.0 left it, with [`V0_12_PROJECT_ROWS`].
pub async fn v0_12_project(path: &Path) -> SqliteConnection {
    seeded_before(
        path,
        Migrations::Project,
        V0_12_PROJECT_NEXT,
        V0_12_PROJECT_ROWS,
    )
    .await
}

/// The registry database at `path` as fold v0.12.0 left it, with [`V0_12_REGISTRY_ROWS`].
pub async fn v0_12_registry(path: &Path) -> SqliteConnection {
    seeded_before(
        path,
        Migrations::Registry,
        V0_12_REGISTRY_NEXT,
        V0_12_REGISTRY_ROWS,
    )
    .await
}

/// The rows `PRAGMA foreign_key_check` reports and the text of `PRAGMA integrity_check`, which is `ok` for a sound file.
pub async fn soundness(conn: &mut SqliteConnection) -> (Vec<String>, String) {
    let broken =
        sqlx::query_as::<_, (String, Option<i64>, String, i64)>("PRAGMA foreign_key_check")
            .fetch_all(&mut *conn)
            .await
            .expect("check the foreign keys")
            .into_iter()
            .map(|(table, row, parent, key)| format!("{table} row {row:?} -> {parent} (key {key})"))
            .collect();
    let integrity: Vec<String> = sqlx::query_scalar("PRAGMA integrity_check")
        .fetch_all(&mut *conn)
        .await
        .expect("check the file");
    (broken, integrity.join("\n"))
}
