use std::collections::HashSet;

use fold_core::Timestamp;
use fold_core::accounts::AccountName;
use sqlx::SqliteExecutor;

use crate::columns::time;
use crate::error::StoreError;
use crate::store::WriteTx;

/// An account selection a person saved for one provider. A selection of the config file by hand has no row, so the latest row can name an older selection than the config's.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AccountSelectionRow {
    pub provider: String,
    /// `None` when the replaced selection was no account name.
    pub old_account: Option<AccountName>,
    pub new_account: AccountName,
    pub actor: String,
    pub selected_at: Timestamp,
}

/// Records a saved selection in the transaction of its event.
pub async fn record_selection(
    tx: &mut WriteTx,
    provider: &str,
    old_account: Option<&AccountName>,
    new_account: &AccountName,
    actor: &str,
    now: Timestamp,
) -> Result<(), StoreError> {
    let old = old_account.map(AccountName::as_str);
    let new = new_account.as_str();
    let at = now.as_millis();
    sqlx::query!(
        "INSERT INTO account_selections (provider, old_account, new_account, actor, selected_at)
         VALUES (?, ?, ?, ?, ?)",
        provider,
        old,
        new,
        actor,
        at
    )
    .execute(tx.conn())
    .await?;
    Ok(())
}

/// The latest saved selection of each provider, in provider order.
pub async fn latest_selections(
    executor: impl SqliteExecutor<'_>,
) -> Result<Vec<AccountSelectionRow>, StoreError> {
    let rows = sqlx::query!(
        r#"SELECT s.provider AS "provider!", s.old_account, s.new_account AS "new_account!",
                  s.actor AS "actor!", s.selected_at AS "selected_at!"
           FROM account_selections s
           WHERE s.id = (SELECT max(id) FROM account_selections WHERE provider = s.provider)
           ORDER BY s.provider"#
    )
    .fetch_all(executor)
    .await?;
    let name = |text: &str| {
        AccountName::parse(text).map_err(|_| StoreError::Corrupt("account_selections.account"))
    };
    rows.into_iter()
        .map(|row| {
            Ok(AccountSelectionRow {
                old_account: row.old_account.as_deref().map(name).transpose()?,
                new_account: name(&row.new_account)?,
                selected_at: time(row.selected_at, "account_selections.selected_at")?,
                provider: row.provider,
                actor: row.actor,
            })
        })
        .collect()
}

/// The workers whose latest launch in their current session ran a turn that succeeded, which proves that the provider took work on the login it bound.
pub async fn proven_launches(
    executor: impl SqliteExecutor<'_>,
) -> Result<HashSet<i64>, StoreError> {
    Ok(sqlx::query_scalar!(
        r#"SELECT w.id AS "id!" FROM worker_processes w
           WHERE EXISTS (
               SELECT 1 FROM worker_turns t
               WHERE t.worker_process_id = w.id AND t.failed = 0
                 AND t.launch_id = (
                     SELECT max(r.id) FROM worker_session_routes r
                     WHERE r.worker_process_id = w.id AND r.session_id = w.session_id
                 )
           )"#
    )
    .fetch_all(executor)
    .await?
    .into_iter()
    .collect())
}
