use fold_core::events::types;
use fold_core::{Actor, FoldError, NewEvent, codes, policy};
use fold_store::StoreError;
use fold_store::workspaces;
use fold_vcs::paths::RepoPath;
use serde_json::json;

use super::super::{ReviewError, ReviewService};
use crate::services::agents::starter_in;
use crate::services::events::EventBuffer;
pub use crate::services::workspaces::UnreadablePath;

/// The most paths one clean names.
pub const MAX_CLEAN_PATHS: usize = 100;

/// The most removed paths, and the most unreadable paths, a clean lists; `count` and `unreadable_count` give the number of all of them.
pub const CLEANED_LIST_LIMIT: usize = 200;

/// What a clean of fold's check directory removed.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CleanedCheckDir {
    /// The removed paths in path order, at most [`CLEANED_LIST_LIMIT`]; a folder ends with `/`.
    pub removed: Vec<String>,
    /// The number of all removed paths.
    pub count: usize,
    /// After a clean of every ignored path, the venvs and symbolic links left in the directory that the daemon's user cannot read through, in path order, at most [`CLEANED_LIST_LIMIT`]; a setup run as that user fails on them, and they stay because main tracks them or the daemon's user cannot read them to remove them. Empty after a clean of named paths.
    pub unreadable: Vec<UnreadablePath>,
    /// The number of all unreadable paths found.
    pub unreadable_count: usize,
}

impl ReviewService {
    /// Removes the ignored files of fold's check directory, where the integration checks run, such as a stale `node_modules`: every ignored file and folder, or with `paths` only those. Main's tracked files, fold's own `.fold` folder and the links of the shared paths stay, and the next integration's setup installs again what its checks need. For a named human or the main agent (`policy::can_clean_check_dir`). While a run uses the directory, an integration's checks, the setup preflight of main or its follow of main, the clean is refused with `checks_running` and removes nothing. A named path that is no ignored path of the directory is refused with `invalid_request` and reason `not_ignored` before anything is removed. A clean that ends without an error appends `checks.dir_cleaned` with the numbers of removed and unreadable paths, which lets the automatic integration try again a version whose integration setup failed once.
    pub async fn clean_check_dir(
        &self,
        actor: &Actor,
        paths: Option<Vec<String>>,
    ) -> Result<CleanedCheckDir, ReviewError> {
        let mut conn = self
            .store
            .read()
            .acquire()
            .await
            .map_err(StoreError::from)?;
        let starter = starter_in(&mut conn, actor).await?;
        drop(conn);
        policy::can_clean_check_dir(&starter).map_err(FoldError::from)?;
        let only = paths.map(|paths| parse_paths(&paths)).transpose()?;
        let lock = self.checks.check_dir();
        let held = lock.try_lock_owned().map_err(|_| check_dir_busy())?;
        let head = workspaces::head(self.store.read())
            .await?
            .ok_or(StoreError::Corrupt("refs.main"))?;
        // The lock goes with the blocking work, so a request dropped part way keeps an integration out until the removal ends.
        let work = (held, self.checks.dir_work().await);
        let named = only.is_some();
        let cleaned = self
            .workspaces
            .clean_check_dir(head.tree_hash, only, work)
            .await?;
        let (mut removed, mut unreadable) = (cleaned.removed, cleaned.unreadable);
        let count = removed.len();
        let unreadable_count = unreadable.len();
        let now = self.clock.now();
        let event = NewEvent::new(types::CHECKS_DIR_CLEANED, actor.event_actor())?
            .revision(head.number)
            .data(json!({
                "count": count,
                "unreadable": unreadable_count,
                "named": named,
            }))?;
        let mut buffer = EventBuffer::new();
        self.store
            .write(async |tx| buffer.append(tx, &event, now).await)
            .await?;
        self.bus.publish(buffer);
        tracing::info!(count, unreadable = unreadable_count, revision = %head.number, "ignored files of the check directory removed");
        removed.truncate(CLEANED_LIST_LIMIT);
        unreadable.truncate(CLEANED_LIST_LIMIT);
        Ok(CleanedCheckDir {
            removed,
            count,
            unreadable,
            unreadable_count,
        })
    }
}

fn parse_paths(paths: &[String]) -> Result<Vec<RepoPath>, FoldError> {
    if paths.is_empty() || paths.len() > MAX_CLEAN_PATHS {
        return Err(FoldError::new(
            codes::INVALID_REQUEST,
            format!(
                "give 1 to {MAX_CLEAN_PATHS} paths, or leave them out to remove every ignored file"
            ),
        )
        .with_details([("field", json!("paths"))]));
    }
    paths
        .iter()
        .enumerate()
        .map(|(at, path)| {
            RepoPath::parse(path.trim_end_matches('/').as_bytes()).map_err(|_| {
                FoldError::new(
                    codes::INVALID_REQUEST,
                    format!("path {} is no relative, normalised path of the project", at + 1),
                )
                .with_details([("field", json!("paths")), ("index", json!(at))])
                .with_hint("give each path relative to the project folder, such as node_modules or web/dist")
            })
        })
        .collect()
}

fn check_dir_busy() -> FoldError {
    FoldError::new(
        codes::CHECKS_RUNNING,
        "a check run uses fold's check directory now",
    )
    .with_details([("reason", json!("check_dir_busy"))])
    .with_hint("wait until the integration checks or the setup preflight end, then try again")
}
