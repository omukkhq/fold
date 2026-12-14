use fold_core::Timestamp;
use fold_core::object::ObjectHash;
use fold_core::reviews::checks::{FolderKind, FolderPhase, Outcome};
use sqlx::SqliteExecutor;

use super::columns::{timestamp, tree_hash};
use crate::columns::optional_time;
use crate::error::StoreError;
use crate::store::WriteTx;

/// A setup or cleanup that fold must run for a folder.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DueRun {
    pub folder: String,
    pub kind: FolderKind,
    pub phase: FolderPhase,
    /// The content tree whose fold-checks.toml gives the command.
    pub tree: ObjectHash,
    pub due_at: Timestamp,
}

/// A cleanup that failed or timed out.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FailedCleanup {
    pub folder: String,
    pub kind: FolderKind,
    /// The content tree whose fold-checks.toml gave the command, so the same command runs again.
    pub tree: ObjectHash,
    /// `Failed` or `TimedOut`.
    pub outcome: Outcome,
    pub exit_code: Option<i32>,
    /// The end of the command's log.
    pub log: String,
    pub failed_at: Timestamp,
    /// When a later cleanup of the folder passed; `None` while the failure is open.
    pub ended_at: Option<Timestamp>,
}

/// Writes that `phase` is due for `folder` in the caller's write, before the run starts; `false` when it is due already.
pub async fn mark_due(tx: &mut WriteTx, run: &DueRun) -> Result<bool, StoreError> {
    let (kind, phase, tree) = (run.kind.as_str(), run.phase.as_str(), run.tree.to_string());
    let due_at = run.due_at.as_millis();
    let inserted = sqlx::query!(
        "INSERT INTO folder_runs_due (folder, kind, phase, tree_hash, due_at) VALUES (?1, ?2, ?3, ?4, ?5)
         ON CONFLICT (folder, phase) DO NOTHING",
        run.folder,
        kind,
        phase,
        tree,
        due_at
    )
    .execute(tx.conn())
    .await?
    .rows_affected();
    Ok(inserted == 1)
}

/// Removes the due record of `phase` for `folder` in the caller's write, when its run has ended; `false` when there was none.
pub async fn finish_due(
    tx: &mut WriteTx,
    folder: &str,
    phase: FolderPhase,
) -> Result<bool, StoreError> {
    let phase = phase.as_str();
    let removed = sqlx::query!(
        "DELETE FROM folder_runs_due WHERE folder = ?1 AND phase = ?2",
        folder,
        phase
    )
    .execute(tx.conn())
    .await?
    .rows_affected();
    Ok(removed == 1)
}

/// Every due run, the oldest first.
pub async fn list_due(executor: impl SqliteExecutor<'_>) -> Result<Vec<DueRun>, StoreError> {
    let rows = sqlx::query!(
        "SELECT folder, kind, phase, tree_hash, due_at FROM folder_runs_due ORDER BY id"
    )
    .fetch_all(executor)
    .await?;
    rows.into_iter()
        .map(|row| {
            Ok(DueRun {
                folder: row.folder,
                kind: FolderKind::parse(&row.kind)
                    .ok_or(StoreError::Corrupt("folder_runs_due.kind"))?,
                phase: FolderPhase::parse(&row.phase)
                    .ok_or(StoreError::Corrupt("folder_runs_due.phase"))?,
                tree: tree_hash(&row.tree_hash, "folder_runs_due.tree_hash")?,
                due_at: timestamp(row.due_at, "folder_runs_due.due_at")?,
            })
        })
        .collect()
}

/// Stores a failed cleanup in the caller's write. A folder keeps its first open failure: `false` when one is open already. `outcome` must be a failure.
pub async fn record_failed_cleanup(
    tx: &mut WriteTx,
    failed: &FailedCleanup,
) -> Result<bool, StoreError> {
    if !failed.outcome.is_failure() || failed.ended_at.is_some() {
        return Err(StoreError::Invalid(
            "a new failed cleanup is a failure that is not ended",
        ));
    }
    let (kind, outcome, tree) = (
        failed.kind.as_str(),
        failed.outcome.as_str(),
        failed.tree.to_string(),
    );
    let failed_at = failed.failed_at.as_millis();
    let inserted = sqlx::query!(
        "INSERT INTO failed_cleanups (folder, kind, tree_hash, outcome, exit_code, log, failed_at)
         VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7)
         ON CONFLICT (folder) WHERE ended_at IS NULL DO NOTHING",
        failed.folder,
        kind,
        tree,
        outcome,
        failed.exit_code,
        failed.log,
        failed_at
    )
    .execute(tx.conn())
    .await?
    .rows_affected();
    Ok(inserted == 1)
}

/// Ends the open failed cleanup of `folder` at `now` in the caller's write, because its cleanup passed; `false` when none is open.
pub async fn end_failed_cleanup(
    tx: &mut WriteTx,
    folder: &str,
    now: Timestamp,
) -> Result<bool, StoreError> {
    let now = now.as_millis();
    let ended = sqlx::query!(
        "UPDATE failed_cleanups SET ended_at = ?2 WHERE folder = ?1 AND ended_at IS NULL",
        folder,
        now
    )
    .execute(tx.conn())
    .await?
    .rows_affected();
    Ok(ended == 1)
}

/// The failed cleanups that no passing cleanup has ended, the oldest first.
pub async fn open_failed_cleanups(
    executor: impl SqliteExecutor<'_>,
) -> Result<Vec<FailedCleanup>, StoreError> {
    let rows = sqlx::query!(
        r#"SELECT folder, kind, tree_hash, outcome, exit_code AS "exit_code?: i32", log, failed_at, ended_at
           FROM failed_cleanups WHERE ended_at IS NULL ORDER BY id"#
    )
    .fetch_all(executor)
    .await?;
    rows.into_iter()
        .map(|row| {
            Ok(FailedCleanup {
                folder: row.folder,
                kind: FolderKind::parse(&row.kind)
                    .ok_or(StoreError::Corrupt("failed_cleanups.kind"))?,
                tree: tree_hash(&row.tree_hash, "failed_cleanups.tree_hash")?,
                outcome: Outcome::parse(&row.outcome)
                    .filter(|outcome| outcome.is_failure())
                    .ok_or(StoreError::Corrupt("failed_cleanups.outcome"))?,
                exit_code: row.exit_code,
                log: row.log,
                failed_at: timestamp(row.failed_at, "failed_cleanups.failed_at")?,
                ended_at: optional_time(row.ended_at, "failed_cleanups.ended_at")?,
            })
        })
        .collect()
}
