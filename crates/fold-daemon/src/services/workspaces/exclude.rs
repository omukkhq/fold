use fold_core::policy::{self, Starter};
use fold_core::{Actor, FoldError, codes};
use fold_store::{StoreError, agents};
use fold_vcs::git_remote::{
    add_exclude_patterns as append_patterns, exclude_fold_dir, read_exclude_patterns,
    remove_exclude_patterns as take_out_patterns,
};
use fold_vcs::ignore::{brings_back_fold_dir, is_ignore_pattern};
use fold_vcs::shared::added_excludes;
use serde_json::json;

use super::{WorkspaceError, WorkspaceService, blocking};

/// The most patterns one call adds.
const MAX_PATTERNS: usize = 50;

/// The longest pattern, in bytes.
const MAX_PATTERN_LEN: usize = 500;

impl WorkspaceService {
    /// Adds `patterns` to the project's `.fold/exclude`, the local rules of what is never recorded, imported or proposed, for the main agent or a named human (`policy::can_change_exclude_patterns`). Each pattern is one line of `.gitignore` syntax; one the file lists already is left out. The file keeps fold's own `/.fold/` line, and when the project has its Git repository, `.git/info/exclude` is made the link to it, so Git leaves the same paths out. Every scan reads the file again, so the next scan of a workspace and the next `fld record` follow it, and the live state of every workspace is scanned again at once. Returns the patterns added, in the order given.
    pub async fn add_exclude_patterns(
        &self,
        actor: &Actor,
        patterns: Vec<String>,
    ) -> Result<Vec<String>, WorkspaceError> {
        self.check_exclude_change(actor, &patterns).await?;
        let paths = self.paths.clone();
        let added = blocking(move || {
            let added = append_patterns(&paths.fold_dir(), &patterns)?;
            if paths.git_dir().is_dir() {
                exclude_fold_dir(&paths.git_dir())?;
            }
            Ok(added)
        })
        .await?;
        self.rescan_after_exclude_change(added.len()).await;
        tracing::info!(added = added.len(), "patterns added to .fold/exclude");
        Ok(added)
    }

    /// Removes `patterns` from the project's `.fold/exclude` with the gate and the checks of [`WorkspaceService::add_exclude_patterns`]. A line the file does not hold is left out of the answer, and fold's own `/.fold/` line always stays. A line that fold added for a shared folder is refused with `invalid_request` and the reason `shared_path`, since only the unshare of that path takes it out and keeps `.fold/shared-excludes` right. The live state of every workspace is scanned again at once. Returns the patterns removed, in file order.
    pub async fn remove_exclude_patterns(
        &self,
        actor: &Actor,
        patterns: Vec<String>,
    ) -> Result<Vec<String>, WorkspaceError> {
        self.check_exclude_change(actor, &patterns).await?;
        let paths = self.paths.clone();
        let removed = blocking(move || {
            let fold_dir = paths.fold_dir();
            let shared = added_excludes(&fold_dir).map_err(|error| {
                FoldError::new(
                    codes::WORKSPACE_IO,
                    format!(
                        "cannot read the shared paths' exclude lines: {}",
                        error.kind()
                    ),
                )
            })?;
            if let Some(at) = patterns.iter().position(|pattern| shared.contains(pattern)) {
                return Err(FoldError::new(
                    codes::INVALID_REQUEST,
                    format!(
                        "pattern {} keeps a shared folder out of the records",
                        at + 1
                    ),
                )
                .with_details([
                    ("field", json!("patterns")),
                    ("index", json!(at)),
                    ("reason", json!("shared_path")),
                ])
                .with_hint("unshare the folder to take its line out"));
            }
            let removed = take_out_patterns(&fold_dir, &patterns)?;
            if paths.git_dir().is_dir() {
                exclude_fold_dir(&paths.git_dir())?;
            }
            Ok(removed)
        })
        .await?;
        self.rescan_after_exclude_change(removed.len()).await;
        tracing::info!(
            removed = removed.len(),
            "patterns removed from .fold/exclude"
        );
        Ok(removed)
    }

    /// The patterns of the project's `.fold/exclude` in file order, without fold's own `/.fold/` line, blank lines and comments: each is a line that [`WorkspaceService::remove_exclude_patterns`] takes out.
    pub async fn exclude_patterns(&self) -> Result<Vec<String>, WorkspaceError> {
        let fold_dir = self.paths.fold_dir();
        blocking(move || read_exclude_patterns(&fold_dir)).await
    }

    /// The gate and the input checks that every change of `.fold/exclude` passes before the file is read.
    async fn check_exclude_change(
        &self,
        actor: &Actor,
        patterns: &[String],
    ) -> Result<(), WorkspaceError> {
        let supervised = match actor {
            Actor::Agent(agent) => {
                let mut conn = self
                    .store
                    .read()
                    .acquire()
                    .await
                    .map_err(StoreError::from)?;
                agents::find_worker_process(&mut conn, &agent.agent)
                    .await?
                    .map(|row| (row.role, row.area))
            }
            Actor::Human { .. } | Actor::System => None,
        };
        policy::can_change_exclude_patterns(&Starter::of(actor, supervised))
            .map_err(FoldError::from)?;
        if patterns.is_empty() || patterns.len() > MAX_PATTERNS {
            return Err(FoldError::new(
                codes::INVALID_REQUEST,
                format!("give 1 to {MAX_PATTERNS} patterns"),
            )
            .with_details([("field", json!("patterns"))])
            .into());
        }
        if let Some(at) = patterns
            .iter()
            .position(|pattern| pattern.len() > MAX_PATTERN_LEN || !is_ignore_pattern(pattern))
        {
            return Err(FoldError::new(
            codes::INVALID_REQUEST,
            format!("pattern {} is not one line of .gitignore syntax of at most {MAX_PATTERN_LEN} bytes", at + 1),
        )
        .with_details([("field", json!("patterns")), ("index", json!(at))])
        .with_hint("give each pattern as a .gitignore line, such as build/ or *.log")
        .into());
        }
        if let Some(at) = patterns
            .iter()
            .position(|pattern| brings_back_fold_dir(pattern))
        {
            return Err(FoldError::new(
                codes::INVALID_REQUEST,
                format!(
                    "pattern {} would bring fold's data folder .fold back into Git",
                    at + 1
                ),
            )
            .with_details([("field", json!("patterns")), ("index", json!(at))])
            .with_hint("leave out the ! line that matches .fold")
            .into());
        }
        Ok(())
    }

    /// Scans the live state of every workspace again under the changed rules when `changed` lines changed: no workspace watcher sees `.fold/exclude`, which lies outside every workspace.
    async fn rescan_after_exclude_change(&self, changed: usize) {
        if changed == 0 {
            return;
        }
        if let Some(live) = &self.live {
            for workspace in live.all() {
                self.live_rescan(workspace.view.workspace).await;
            }
        }
    }
}
