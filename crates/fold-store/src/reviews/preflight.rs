use fold_core::object::ObjectHash;
use fold_core::{RevisionId, Timestamp};
use sqlx::SqliteExecutor;

use crate::columns::{optional_time, time};
use crate::error::StoreError;
use crate::store::WriteTx;

/// The result of one setup preflight.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PreflightResult {
    Passed,
    Failed,
    /// Main's checks file has no `[setup]` after a stored failure, so that failure refuses no more starts.
    NoSetup,
}

impl PreflightResult {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Passed => "passed",
            Self::Failed => "failed",
            Self::NoSetup => "no_setup",
        }
    }

    fn parse(text: &str) -> Option<Self> {
        match text {
            "passed" => Some(Self::Passed),
            "failed" => Some(Self::Failed),
            "no_setup" => Some(Self::NoSetup),
            _ => None,
        }
    }
}

/// A preflight result to store.
#[derive(Debug, Clone)]
pub struct NewPreflight<'a> {
    /// Main's revision whose checks file the preflight read.
    pub revision: RevisionId,
    /// The blob hash of that checks file; `None` when main has none.
    pub checks_file: Option<ObjectHash>,
    pub result: PreflightResult,
    pub exit_code: Option<i32>,
    /// The end of the setup's log after a failure; empty otherwise.
    pub log: &'a str,
    pub started_at: Timestamp,
    pub finished_at: Timestamp,
}

/// One stored preflight result.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PreflightRow {
    pub revision: RevisionId,
    pub checks_file: Option<ObjectHash>,
    pub result: PreflightResult,
    pub exit_code: Option<i32>,
    pub log: String,
    pub started_at: Timestamp,
    pub finished_at: Timestamp,
    /// The actor label of the human who let task worker starts continue despite the failure.
    pub overridden_by: Option<String>,
    pub overridden_at: Option<Timestamp>,
}

impl PreflightRow {
    /// Whether this result, as the newest one, refuses task worker starts: a failure that no human let pass.
    pub fn refuses_starts(&self) -> bool {
        self.result == PreflightResult::Failed && self.overridden_at.is_none()
    }
}

/// Stores `new` in the caller's write.
pub async fn insert_preflight(tx: &mut WriteTx, new: &NewPreflight<'_>) -> Result<(), StoreError> {
    let revision = new.revision.to_db();
    let checks_file = new.checks_file.map(|hash| hash.to_string());
    let result = new.result.as_str();
    let (started, finished) = (new.started_at.as_millis(), new.finished_at.as_millis());
    let inserted = sqlx::query!(
        "INSERT INTO setup_preflights (revision_id, checks_file, result, exit_code, log, started_at, finished_at)
         SELECT r.id, ?2, ?3, ?4, ?5, ?6, ?7 FROM revisions r WHERE r.number = ?1",
        revision,
        checks_file,
        result,
        new.exit_code,
        new.log,
        started,
        finished
    )
    .execute(tx.conn())
    .await?
    .rows_affected();
    if inserted == 1 {
        Ok(())
    } else {
        Err(StoreError::Invalid("the revision does not exist"))
    }
}

/// The newest stored preflight result.
pub async fn latest_preflight(
    executor: impl SqliteExecutor<'_>,
) -> Result<Option<PreflightRow>, StoreError> {
    let row = sqlx::query!(
        r#"SELECT r.number AS "revision!: i64", s.checks_file, s.result,
                  s.exit_code AS "exit_code?: i32", s.log, s.started_at, s.finished_at,
                  s.overridden_by, s.overridden_at
           FROM setup_preflights s JOIN revisions r ON r.id = s.revision_id
           ORDER BY s.id DESC
           LIMIT 1"#
    )
    .fetch_optional(executor)
    .await?;
    let Some(row) = row else {
        return Ok(None);
    };
    Ok(Some(PreflightRow {
        revision: RevisionId::try_from_db(row.revision)
            .ok_or(StoreError::Corrupt("revisions.number"))?,
        checks_file: row
            .checks_file
            .map(|hash| hash.parse())
            .transpose()
            .map_err(|_| StoreError::Corrupt("setup_preflights.checks_file"))?,
        result: PreflightResult::parse(&row.result)
            .ok_or(StoreError::Corrupt("setup_preflights.result"))?,
        exit_code: row.exit_code,
        log: row.log,
        started_at: time(row.started_at, "setup_preflights.started_at")?,
        finished_at: time(row.finished_at, "setup_preflights.finished_at")?,
        overridden_by: row.overridden_by,
        overridden_at: optional_time(row.overridden_at, "setup_preflights.overridden_at")?,
    }))
}

/// Marks the newest result overridden by `by` at `now` in the caller's write, when it is a failure that no human let pass yet; `false` when it is not.
pub async fn override_latest_failure(
    tx: &mut WriteTx,
    by: &str,
    now: Timestamp,
) -> Result<bool, StoreError> {
    let now = now.as_millis();
    let changed = sqlx::query!(
        "UPDATE setup_preflights SET overridden_by = ?1, overridden_at = ?2
         WHERE id = (SELECT MAX(id) FROM setup_preflights)
           AND result = 'failed' AND overridden_at IS NULL",
        by,
        now
    )
    .execute(tx.conn())
    .await?
    .rows_affected();
    Ok(changed == 1)
}
