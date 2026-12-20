use fold_core::Timestamp;
use fold_core::policy::TeamMode;
use sqlx::SqliteExecutor;

use crate::columns::time;
use crate::error::StoreError;
use crate::store::WriteTx;

/// The newest team mode a person chose: the mode now, by whom and when.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TeamModeRow {
    pub mode: TeamMode,
    pub set_by: String,
    pub set_at: Timestamp,
}

/// The newest choice of the team mode; `None` for a project that never chose, which uses [`TeamMode::Standard`].
pub async fn team_mode(
    executor: impl SqliteExecutor<'_>,
) -> Result<Option<TeamModeRow>, StoreError> {
    let row =
        sqlx::query!(r#"SELECT mode, set_by, created_at FROM team_modes ORDER BY id DESC LIMIT 1"#)
            .fetch_optional(executor)
            .await?;
    row.map(|row| {
        Ok(TeamModeRow {
            mode: TeamMode::parse(&row.mode).ok_or(StoreError::Corrupt("team_modes.mode"))?,
            set_by: row.set_by,
            set_at: time(row.created_at, "team_modes.created_at")?,
        })
    })
    .transpose()
}

/// Records a person's choice of the team mode in the transaction of its event.
pub async fn record_team_mode(
    tx: &mut WriteTx,
    mode: TeamMode,
    by: &str,
    now: Timestamp,
) -> Result<(), StoreError> {
    let mode = mode.as_str();
    let at = now.as_millis();
    sqlx::query!(
        "INSERT INTO team_modes (mode, set_by, created_at) VALUES (?, ?, ?)",
        mode,
        by,
        at
    )
    .execute(tx.conn())
    .await?;
    Ok(())
}
