pub mod notify;

use fold_core::{HumanName, Timestamp, WebTokenId};
use sqlx::{SqliteExecutor, SqlitePool};

use crate::columns::{optional_time, time};
use crate::error::StoreError;
use crate::store::WriteTx;

/// One row of the host registry. `root` is the project directory that holds `.fold/`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ProjectRow {
    pub slug: String,
    pub name: String,
    pub root: String,
}

/// A registry row with when a person last used the project and whether a person removed it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Registration {
    pub row: ProjectRow,
    /// When a person last opened the project, or when it was registered.
    pub last_used_at: Timestamp,
    /// When a person removed the project from fold; `None` while it is in fold.
    pub removed_at: Option<Timestamp>,
}

struct RegistrationRecord {
    slug: String,
    name: String,
    root: String,
    last_used_at: i64,
    removed_at: Option<i64>,
}

impl TryFrom<RegistrationRecord> for Registration {
    type Error = StoreError;

    fn try_from(record: RegistrationRecord) -> Result<Self, StoreError> {
        Ok(Self {
            row: ProjectRow {
                slug: record.slug,
                name: record.name,
                root: record.root,
            },
            last_used_at: time(record.last_used_at, "projects.last_used_at")?,
            removed_at: optional_time(record.removed_at, "projects.removed_at")?,
        })
    }
}

/// Every row of the registry, removed projects too, ordered by slug.
pub async fn list_registrations(pool: &SqlitePool) -> Result<Vec<Registration>, StoreError> {
    sqlx::query_as!(
        RegistrationRecord,
        r#"SELECT slug, name, root, COALESCE(last_used_at, created_at) AS "last_used_at!: i64", removed_at
           FROM projects ORDER BY slug"#
    )
    .fetch_all(pool)
    .await?
    .into_iter()
    .map(Registration::try_from)
    .collect()
}

/// The row of `slug`, also when the project was removed.
pub async fn find_registration(
    pool: &SqlitePool,
    slug: &str,
) -> Result<Option<Registration>, StoreError> {
    sqlx::query_as!(
        RegistrationRecord,
        r#"SELECT slug, name, root, COALESCE(last_used_at, created_at) AS "last_used_at!: i64", removed_at
           FROM projects WHERE slug = ?"#,
        slug
    )
    .fetch_optional(pool)
    .await?
    .map(Registration::try_from)
    .transpose()
}

/// The row registered at `root`, also when the project was removed. `root` must be the canonical path `insert_project` stored.
pub async fn find_registration_by_root(
    pool: &SqlitePool,
    root: &str,
) -> Result<Option<Registration>, StoreError> {
    sqlx::query_as!(
        RegistrationRecord,
        r#"SELECT slug, name, root, COALESCE(last_used_at, created_at) AS "last_used_at!: i64", removed_at
           FROM projects WHERE root = ?"#,
        root
    )
    .fetch_optional(pool)
    .await?
    .map(Registration::try_from)
    .transpose()
}

/// Marks `slug` removed at `now`. False when the registry does not hold it or it is removed already.
pub async fn set_removed(tx: &mut WriteTx, slug: &str, now: Timestamp) -> Result<bool, StoreError> {
    let now = now.as_millis();
    let result = sqlx::query!(
        "UPDATE projects SET removed_at = ? WHERE slug = ? AND removed_at IS NULL",
        now,
        slug
    )
    .execute(tx.conn())
    .await?;
    Ok(result.rows_affected() == 1)
}

/// Clears the removed mark of `slug`, so the project is in fold again under its slug. False when the registry does not hold it or it is not removed.
pub async fn clear_removed(tx: &mut WriteTx, slug: &str) -> Result<bool, StoreError> {
    let result = sqlx::query!(
        "UPDATE projects SET removed_at = NULL WHERE slug = ? AND removed_at IS NOT NULL",
        slug
    )
    .execute(tx.conn())
    .await?;
    Ok(result.rows_affected() == 1)
}

/// Sets `last_used_at` of `slug` to `now` unless it is already later than `stale_before`, so a screen that reads the project again and again writes the registry at most once per period. True when the row changed.
pub async fn touch_project(
    tx: &mut WriteTx,
    slug: &str,
    now: Timestamp,
    stale_before: Timestamp,
) -> Result<bool, StoreError> {
    let now = now.as_millis();
    let stale_before = stale_before.as_millis();
    let result = sqlx::query!(
        "UPDATE projects SET last_used_at = ? WHERE slug = ? AND (last_used_at IS NULL OR last_used_at <= ?)",
        now,
        slug,
        stale_before
    )
    .execute(tx.conn())
    .await?;
    Ok(result.rows_affected() == 1)
}

/// Every project in fold, ordered by slug; a project a person removed is left out.
pub async fn list_projects(pool: &SqlitePool) -> Result<Vec<ProjectRow>, StoreError> {
    Ok(sqlx::query_as!(
        ProjectRow,
        "SELECT slug, name, root FROM projects WHERE removed_at IS NULL ORDER BY slug"
    )
    .fetch_all(pool)
    .await?)
}

/// The project `slug` while it is in fold; `None` also when a person removed it.
pub async fn find_project(
    executor: impl SqliteExecutor<'_>,
    slug: &str,
) -> Result<Option<ProjectRow>, StoreError> {
    Ok(sqlx::query_as!(
        ProjectRow,
        "SELECT slug, name, root FROM projects WHERE slug = ? AND removed_at IS NULL",
        slug
    )
    .fetch_optional(executor)
    .await?)
}

/// The project in fold registered at `root`, which must be the canonical path `insert_project` stored; `None` also when a person removed it.
pub async fn find_by_root(pool: &SqlitePool, root: &str) -> Result<Option<ProjectRow>, StoreError> {
    Ok(sqlx::query_as!(
        ProjectRow,
        "SELECT slug, name, root FROM projects WHERE root = ? AND removed_at IS NULL",
        root
    )
    .fetch_optional(pool)
    .await?)
}

/// Every registered slug, read inside the write that is about to choose a new one.
pub async fn slugs(tx: &mut WriteTx) -> Result<Vec<String>, StoreError> {
    Ok(sqlx::query_scalar!("SELECT slug FROM projects")
        .fetch_all(tx.conn())
        .await?)
}

/// Registers a project. A repeated slug or root fails with a unique violation.
pub async fn insert_project(
    tx: &mut WriteTx,
    project: &ProjectRow,
    now: Timestamp,
) -> Result<(), StoreError> {
    let created_at = now.as_millis();
    sqlx::query!(
        "INSERT INTO projects (slug, name, root, created_at, last_used_at) VALUES (?, ?, ?, ?, ?)",
        project.slug,
        project.name,
        project.root,
        created_at,
        created_at
    )
    .execute(tx.conn())
    .await?;
    Ok(())
}

/// Deletes the registration of `slug` at `root`, inside the write that registers the project that replaces it. True when the row went.
pub async fn delete_project(tx: &mut WriteTx, slug: &str, root: &str) -> Result<bool, StoreError> {
    let result = sqlx::query!(
        "DELETE FROM projects WHERE slug = ? AND root = ?",
        slug,
        root
    )
    .execute(tx.conn())
    .await?;
    Ok(result.rows_affected() == 1)
}

/// A named human of the host registry. Humans belong to the host, not to one project.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct HumanRow {
    pub id: i64,
    pub name: HumanName,
    pub created_at: Timestamp,
    /// The unix uid of the peer that made the human on a shared project socket, or that a shared-socket link recorded on it; `None` for a human made another way that no peer has linked.
    pub uid: Option<u32>,
}

pub async fn find_human(
    executor: impl SqliteExecutor<'_>,
    name: &HumanName,
) -> Result<Option<HumanRow>, StoreError> {
    let name = name.as_str();
    let row = sqlx::query!(
        r#"SELECT id AS "id!: i64", name, created_at, uid FROM humans WHERE name = ?"#,
        name
    )
    .fetch_optional(executor)
    .await?;
    row.map(|row| {
        Ok(HumanRow {
            id: row.id,
            name: HumanName::parse(&row.name).map_err(|_| StoreError::Corrupt("humans.name"))?,
            created_at: Timestamp::from_millis(row.created_at)
                .map_err(|_| StoreError::Corrupt("humans.created_at"))?,
            uid: row
                .uid
                .map(u32::try_from)
                .transpose()
                .map_err(|_| StoreError::Corrupt("humans.uid"))?,
        })
    })
    .transpose()
}

/// Inserts the human that a peer of a shared project socket makes, with the peer's uid. A repeated name fails with a unique violation.
pub async fn insert_shared_human(
    tx: &mut WriteTx,
    name: &HumanName,
    uid: u32,
    now: Timestamp,
) -> Result<HumanRow, StoreError> {
    let text = name.as_str();
    let created_at = now.as_millis();
    let stored = i64::from(uid);
    let id = sqlx::query_scalar!(
        r#"INSERT INTO humans (name, created_at, uid) VALUES (?, ?, ?) RETURNING id AS "id!: i64""#,
        text,
        created_at,
        stored
    )
    .fetch_one(tx.conn())
    .await?;
    Ok(HumanRow {
        id,
        name: name.clone(),
        created_at: now,
        uid: Some(uid),
    })
}

/// Records `uid` on the human `name` only while it has no uid, so of two links of one name only the first holds. True when the row changed; false when no human has the name or it already has a uid.
pub async fn link_human_uid(
    tx: &mut WriteTx,
    name: &HumanName,
    uid: u32,
) -> Result<bool, StoreError> {
    let text = name.as_str();
    let stored = i64::from(uid);
    let result = sqlx::query!(
        "UPDATE humans SET uid = ? WHERE name = ? AND uid IS NULL",
        stored,
        text
    )
    .execute(tx.conn())
    .await?;
    Ok(result.rows_affected() == 1)
}

/// Inserts a human. A repeated name fails with a unique violation.
pub async fn insert_human(
    tx: &mut WriteTx,
    name: &HumanName,
    now: Timestamp,
) -> Result<i64, StoreError> {
    let name = name.as_str();
    let created_at = now.as_millis();
    Ok(sqlx::query_scalar!(
        r#"INSERT INTO humans (name, created_at) VALUES (?, ?) RETURNING id AS "id!: i64""#,
        name,
        created_at
    )
    .fetch_one(tx.conn())
    .await?)
}

/// The human named `name`, inserted with `created_at = now` when it is new. An existing row keeps its first `created_at`.
pub async fn ensure_human(
    tx: &mut WriteTx,
    name: &HumanName,
    now: Timestamp,
) -> Result<HumanRow, StoreError> {
    let text = name.as_str();
    let created_at = now.as_millis();
    sqlx::query!(
        "INSERT INTO humans (name, created_at) VALUES (?, ?) ON CONFLICT (name) DO NOTHING",
        text,
        created_at
    )
    .execute(tx.conn())
    .await?;
    find_human(tx.conn(), name)
        .await?
        .ok_or(StoreError::Corrupt("humans.name"))
}

/// Every human of the host registry, ordered by name.
pub async fn list_humans(executor: impl SqliteExecutor<'_>) -> Result<Vec<HumanName>, StoreError> {
    let names = sqlx::query_scalar!("SELECT name FROM humans ORDER BY name")
        .fetch_all(executor)
        .await?;
    names
        .iter()
        .map(|name| HumanName::parse(name).map_err(|_| StoreError::Corrupt("humans.name")))
        .collect()
}

/// A web sign-in token of the host registry. The registry holds only the token's BLAKE3 hash, never the token.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct WebTokenRow {
    pub id: i64,
    pub token_hash: Vec<u8>,
    pub human_id: i64,
    pub human: HumanName,
    pub last_used_at: Option<Timestamp>,
}

pub async fn insert_web_token(
    tx: &mut WriteTx,
    token_hash: &[u8],
    human_id: i64,
    label: Option<&str>,
    now: Timestamp,
) -> Result<WebTokenId, StoreError> {
    let created_at = now.as_millis();
    // The registry has no counters table; every registry write goes through its one writer, so `MAX + 1` inside this transaction is the next free number. A revoked token keeps its row and so its number.
    let number = sqlx::query_scalar!(
        r#"INSERT INTO web_tokens (number, token_hash, human_id, label, created_at)
           VALUES ((SELECT COALESCE(MAX(number), 0) + 1 FROM web_tokens), ?, ?, ?, ?)
           RETURNING number AS "number!: i64""#,
        token_hash,
        human_id,
        label,
        created_at
    )
    .fetch_one(tx.conn())
    .await?;
    WebTokenId::try_from_db(number).ok_or(StoreError::Corrupt("web_tokens.number"))
}

/// The unrevoked token whose hash is `token_hash`, with the human it signs in.
pub async fn find_web_token(
    executor: impl SqliteExecutor<'_>,
    token_hash: &[u8],
) -> Result<Option<WebTokenRow>, StoreError> {
    let row = sqlx::query!(
        r#"SELECT t.id AS "id!: i64", t.token_hash, t.human_id, h.name, t.last_used_at
           FROM web_tokens t JOIN humans h ON h.id = t.human_id
           WHERE t.token_hash = ? AND t.revoked_at IS NULL"#,
        token_hash
    )
    .fetch_optional(executor)
    .await?;
    row.map(|row| {
        Ok(WebTokenRow {
            id: row.id,
            token_hash: row.token_hash,
            human_id: row.human_id,
            human: HumanName::parse(&row.name).map_err(|_| StoreError::Corrupt("humans.name"))?,
            last_used_at: optional_time(row.last_used_at, "web_tokens.last_used_at")?,
        })
    })
    .transpose()
}

/// What `fld token list` shows of a token: never its hash.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct WebTokenEntry {
    pub id: WebTokenId,
    pub human: HumanName,
    pub label: Option<String>,
    pub created_at: Timestamp,
    pub last_used_at: Option<Timestamp>,
}

/// Every unrevoked token, oldest first.
pub async fn list_web_tokens(
    executor: impl SqliteExecutor<'_>,
) -> Result<Vec<WebTokenEntry>, StoreError> {
    let rows = sqlx::query!(
        r#"SELECT t.number, h.name, t.label, t.created_at, t.last_used_at
           FROM web_tokens t JOIN humans h ON h.id = t.human_id
           WHERE t.revoked_at IS NULL
           ORDER BY t.number"#
    )
    .fetch_all(executor)
    .await?;
    rows.into_iter()
        .map(|row| {
            Ok(WebTokenEntry {
                id: WebTokenId::try_from_db(row.number)
                    .ok_or(StoreError::Corrupt("web_tokens.number"))?,
                human: HumanName::parse(&row.name)
                    .map_err(|_| StoreError::Corrupt("humans.name"))?,
                label: row.label,
                created_at: time(row.created_at, "web_tokens.created_at")?,
                last_used_at: optional_time(row.last_used_at, "web_tokens.last_used_at")?,
            })
        })
        .collect()
}

/// Marks the token revoked and deletes every session made from it. False when no unrevoked token has this id. The row stays, so its number is never reused.
pub async fn revoke_web_token(
    tx: &mut WriteTx,
    id: WebTokenId,
    now: Timestamp,
) -> Result<bool, StoreError> {
    let number = id.to_db();
    let now = now.as_millis();
    let Some(row_id) = sqlx::query_scalar!(
        r#"UPDATE web_tokens SET revoked_at = ? WHERE number = ? AND revoked_at IS NULL
           RETURNING id AS "id!: i64""#,
        now,
        number
    )
    .fetch_optional(tx.conn())
    .await?
    else {
        return Ok(false);
    };
    sqlx::query!("DELETE FROM web_sessions WHERE token_id = ?", row_id)
        .execute(tx.conn())
        .await?;
    Ok(true)
}

/// Sets `last_used_at` to `now` unless it is already later than `stale_before`. True when the row changed.
pub async fn touch_web_token(
    tx: &mut WriteTx,
    id: i64,
    now: Timestamp,
    stale_before: Timestamp,
) -> Result<bool, StoreError> {
    let now = now.as_millis();
    let stale_before = stale_before.as_millis();
    let result = sqlx::query!(
        "UPDATE web_tokens SET last_used_at = ? WHERE id = ? AND (last_used_at IS NULL OR last_used_at <= ?)",
        now,
        id,
        stale_before
    )
    .execute(tx.conn())
    .await?;
    Ok(result.rows_affected() == 1)
}

/// A web sign-in session. The registry holds only the session id's BLAKE3 hash, never the id the cookie carries.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct WebSessionRow {
    pub id: i64,
    pub session_hash: Vec<u8>,
    /// `None` for a session that a sign-in link opened.
    pub token_id: Option<i64>,
    pub human: HumanName,
    pub last_used_at: Timestamp,
    pub expires_at: Timestamp,
}

/// The fields of a new session row.
#[derive(Debug, Clone, Copy)]
pub struct NewWebSession<'a> {
    pub session_hash: &'a [u8],
    /// `None` for a session that a sign-in link opens.
    pub token_id: Option<i64>,
    pub human_id: i64,
    pub now: Timestamp,
    pub expires_at: Timestamp,
}

pub async fn insert_web_session(
    tx: &mut WriteTx,
    session: NewWebSession<'_>,
) -> Result<i64, StoreError> {
    let now = session.now.as_millis();
    let expires_at = session.expires_at.as_millis();
    Ok(sqlx::query_scalar!(
        r#"INSERT INTO web_sessions (session_hash, token_id, human_id, created_at, last_used_at, expires_at)
           VALUES (?, ?, ?, ?, ?, ?) RETURNING id AS "id!: i64""#,
        session.session_hash,
        session.token_id,
        session.human_id,
        now,
        now,
        expires_at
    )
    .fetch_one(tx.conn())
    .await?)
}

/// The session whose hash is `session_hash`, while the token it was made from, if any, is unrevoked. Expiry is the caller's decision, so the row comes back even when `expires_at` has passed.
pub async fn find_web_session(
    executor: impl SqliteExecutor<'_>,
    session_hash: &[u8],
) -> Result<Option<WebSessionRow>, StoreError> {
    let row = sqlx::query!(
        r#"SELECT s.id AS "id!: i64", s.session_hash, s.token_id, h.name, s.last_used_at, s.expires_at
           FROM web_sessions s
           LEFT JOIN web_tokens t ON t.id = s.token_id
           JOIN humans h ON h.id = s.human_id
           WHERE s.session_hash = ? AND (s.token_id IS NULL OR t.revoked_at IS NULL)"#,
        session_hash
    )
    .fetch_optional(executor)
    .await?;
    row.map(|row| {
        Ok(WebSessionRow {
            id: row.id,
            session_hash: row.session_hash,
            token_id: row.token_id,
            human: HumanName::parse(&row.name).map_err(|_| StoreError::Corrupt("humans.name"))?,
            last_used_at: time(row.last_used_at, "web_sessions.last_used_at")?,
            expires_at: time(row.expires_at, "web_sessions.expires_at")?,
        })
    })
    .transpose()
}

/// Sets `last_used_at` of the session and of its token, if it has one, to `now`, each unless it is already later than `stale_before`.
pub async fn touch_web_session(
    tx: &mut WriteTx,
    session: &WebSessionRow,
    now: Timestamp,
    stale_before: Timestamp,
) -> Result<(), StoreError> {
    let now = now.as_millis();
    let stale_before = stale_before.as_millis();
    sqlx::query!(
        "UPDATE web_sessions SET last_used_at = ? WHERE id = ? AND last_used_at <= ?",
        now,
        session.id,
        stale_before
    )
    .execute(tx.conn())
    .await?;
    if let Some(token_id) = session.token_id {
        sqlx::query!(
            "UPDATE web_tokens SET last_used_at = ? WHERE id = ? AND (last_used_at IS NULL OR last_used_at <= ?)",
            now,
            token_id,
            stale_before
        )
        .execute(tx.conn())
        .await?;
    }
    Ok(())
}

/// Deletes the session whose hash is `session_hash`. True when a row went.
pub async fn delete_web_session(tx: &mut WriteTx, session_hash: &[u8]) -> Result<bool, StoreError> {
    let result = sqlx::query!(
        "DELETE FROM web_sessions WHERE session_hash = ?",
        session_hash
    )
    .execute(tx.conn())
    .await?;
    Ok(result.rows_affected() == 1)
}

/// Deletes every session whose `expires_at` is not later than `now`, and returns how many went.
pub async fn delete_expired_web_sessions(
    tx: &mut WriteTx,
    now: Timestamp,
) -> Result<u64, StoreError> {
    let now = now.as_millis();
    let result = sqlx::query!("DELETE FROM web_sessions WHERE expires_at <= ?", now)
        .execute(tx.conn())
        .await?;
    Ok(result.rows_affected())
}

/// A one-time sign-in link. The registry holds only the BLAKE3 hash of the link's secret.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SignInLinkRow {
    pub id: i64,
    pub link_hash: Vec<u8>,
    pub human_id: i64,
    pub human: HumanName,
    pub expires_at: Timestamp,
}

pub async fn insert_sign_in_link(
    tx: &mut WriteTx,
    link_hash: &[u8],
    human_id: i64,
    now: Timestamp,
    expires_at: Timestamp,
) -> Result<(), StoreError> {
    let now = now.as_millis();
    let expires_at = expires_at.as_millis();
    sqlx::query!(
        "INSERT INTO sign_in_links (link_hash, human_id, created_at, expires_at) VALUES (?, ?, ?, ?)",
        link_hash,
        human_id,
        now,
        expires_at
    )
    .execute(tx.conn())
    .await?;
    Ok(())
}

/// The link whose hash is `link_hash`, with the human it signs in. Expiry is the caller's decision, so the row comes back even when `expires_at` has passed.
pub async fn find_sign_in_link(
    executor: impl SqliteExecutor<'_>,
    link_hash: &[u8],
) -> Result<Option<SignInLinkRow>, StoreError> {
    let row = sqlx::query!(
        r#"SELECT l.id AS "id!: i64", l.link_hash, l.human_id, h.name, l.expires_at
           FROM sign_in_links l JOIN humans h ON h.id = l.human_id
           WHERE l.link_hash = ?"#,
        link_hash
    )
    .fetch_optional(executor)
    .await?;
    row.map(|row| {
        Ok(SignInLinkRow {
            id: row.id,
            link_hash: row.link_hash,
            human_id: row.human_id,
            human: HumanName::parse(&row.name).map_err(|_| StoreError::Corrupt("humans.name"))?,
            expires_at: time(row.expires_at, "sign_in_links.expires_at")?,
        })
    })
    .transpose()
}

/// Deletes the link with row id `id`. True when a row went.
pub async fn delete_sign_in_link(tx: &mut WriteTx, id: i64) -> Result<bool, StoreError> {
    let result = sqlx::query!("DELETE FROM sign_in_links WHERE id = ?", id)
        .execute(tx.conn())
        .await?;
    Ok(result.rows_affected() == 1)
}

/// Deletes every link whose `expires_at` is not later than `now`, and returns how many went.
pub async fn delete_expired_sign_in_links(
    tx: &mut WriteTx,
    now: Timestamp,
) -> Result<u64, StoreError> {
    let now = now.as_millis();
    let result = sqlx::query!("DELETE FROM sign_in_links WHERE expires_at <= ?", now)
        .execute(tx.conn())
        .await?;
    Ok(result.rows_affected())
}

/// The Claude Code process of a personal main session, by its pid and its start time as the process table gives it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MainSessionProcess {
    pub pid: u32,
    pub started: String,
}

/// Records `process`, replacing an older row of the same pid, and deletes the rows of `ended`. A row of `ended` goes only while it still holds the start time it was read with: another registration may have recorded a new process that took the pid since.
pub async fn record_main_session_process(
    tx: &mut WriteTx,
    process: &MainSessionProcess,
    ended: &[MainSessionProcess],
    now: Timestamp,
) -> Result<(), StoreError> {
    for row in ended {
        sqlx::query!(
            "DELETE FROM main_session_processes WHERE pid = ? AND started = ?",
            row.pid,
            row.started
        )
        .execute(tx.conn())
        .await?;
    }
    let now = now.as_millis();
    sqlx::query!(
        "INSERT INTO main_session_processes (pid, started, recorded_at) VALUES (?, ?, ?)
         ON CONFLICT (pid) DO UPDATE SET started = excluded.started, recorded_at = excluded.recorded_at",
        process.pid,
        process.started,
        now
    )
    .execute(tx.conn())
    .await?;
    Ok(())
}

pub async fn main_session_processes(
    executor: impl SqliteExecutor<'_>,
) -> Result<Vec<MainSessionProcess>, StoreError> {
    let rows = sqlx::query!(
        r#"SELECT pid AS "pid!: i64", started FROM main_session_processes ORDER BY pid"#
    )
    .fetch_all(executor)
    .await?;
    rows.into_iter()
        .map(|row| {
            Ok(MainSessionProcess {
                pid: u32::try_from(row.pid)
                    .map_err(|_| StoreError::Corrupt("main_session_processes.pid"))?,
                started: row.started,
            })
        })
        .collect()
}
