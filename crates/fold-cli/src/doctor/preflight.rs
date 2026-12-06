use fold_core::ProjectPaths;
use fold_core::object::ObjectHash;
use fold_core::reviews::checks::CHECKS_FILE;
use fold_store::reviews::preflight::{PreflightResult, PreflightRow, latest_preflight};
use fold_store::workspaces;
use fold_vcs::objects::ObjectStore;
use fold_vcs::snapshot::load_tree;
use sqlx::sqlite::{SqliteConnectOptions, SqlitePoolOptions};

use super::Check;
use crate::output;

const NAME: &str = "setup preflight";
/// The daemon stores at most the last 30 lines of a failed setup's log; doctor shows the end of that.
const LOG_LINES: usize = 15;
const SETUP_FIX: &str =
    "fix what the [setup] of fold-checks.toml needs, such as a .env file or a running service";

/// What the project database tells of the setup preflight.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct PreflightFacts {
    /// The newest stored result, the row the daemon decides task worker starts on.
    pub(crate) latest: Option<PreflightRow>,
    /// The tree of main's head; `None` before the genesis or when it cannot be read.
    pub(crate) main_tree: Option<ObjectHash>,
}

/// Reads the newest preflight through fold-store's own queries; `None` when the database cannot tell, such as one without the preflight table that no daemon of a newer fld opened yet.
pub(super) async fn read(options: SqliteConnectOptions) -> Option<PreflightFacts> {
    let pool = SqlitePoolOptions::new()
        .max_connections(1)
        .connect_with(options)
        .await
        .ok()?;
    let latest = latest_preflight(&pool).await.ok();
    let main_tree = workspaces::head(&pool).await.ok().flatten();
    pool.close().await;
    Some(PreflightFacts {
        latest: latest?,
        main_tree: main_tree.map(|row| row.tree_hash),
    })
}

/// The blob hash of main's checks file in `tree`, `Some(None)` when main has none; `None` when the objects cannot tell. The object store is opened only when its scratch folder exists, so doctor creates no folder.
pub(super) fn main_checks_file(
    paths: &ProjectPaths,
    tree: &ObjectHash,
) -> Option<Option<ObjectHash>> {
    if !paths.objects().join("tmp").is_dir() {
        return None;
    }
    let objects = ObjectStore::open_existing(&paths.fold_dir()).ok()?;
    let root = load_tree(&objects, tree).ok()?;
    Some(
        root.entries
            .iter()
            .find(|entry| entry.name == CHECKS_FILE.as_bytes())
            .map(|entry| entry.hash),
    )
}

/// A failure that no human let pass refuses task worker starts, as the daemon decides from the same newest row, so it fails; a failure a human let pass only warns. `main_file` is the blob hash of main's checks file, `Some(None)` without one and `None` when unknown; a row for another file says so.
pub(crate) fn preflight_verdict(
    latest: Option<&PreflightRow>,
    main_file: Option<Option<ObjectHash>>,
) -> Check {
    let Some(row) = latest else {
        return Check::ok(
            NAME,
            "no result yet; fold runs the [setup] of main's fold-checks.toml before task workers start",
        );
    };
    let older = if main_file.is_some_and(|file| file != row.checks_file) {
        " for an older fold-checks.toml than main's"
    } else {
        ""
    };
    let on = format!("on {}{older}", row.revision);
    match row.result {
        PreflightResult::Passed => Check::ok(NAME, format!("passed {on}")),
        PreflightResult::NoSetup => Check::ok(
            NAME,
            format!("not needed: main's fold-checks.toml had no [setup] {on}"),
        ),
        PreflightResult::Failed => {
            let exit = row.exit_code.map_or_else(
                || "without an exit code".to_owned(),
                |code| format!("with exit code {code}"),
            );
            let log = log_end(&row.log);
            let log_label = if log.is_empty() {
                ""
            } else {
                "; the end of its log:"
            };
            let check = match &row.overridden_by {
                None => Check::fail(
                    NAME,
                    format!("failed {on} {exit}, so fold starts no task worker{log_label}"),
                    format!(
                        "{SETUP_FIX}, then choose Run setup again on the setup item of Needs you in the web app; or choose Let starts continue there to start task workers anyway"
                    ),
                ),
                Some(by) => Check::warn(
                    NAME,
                    format!(
                        "failed {on} {exit}; {} let task workers start anyway{log_label}",
                        output::escape_control(&output::person(by))
                    ),
                    format!(
                        "{SETUP_FIX}; the next change of the file on main runs the preflight again"
                    ),
                ),
            };
            check.with_log(log)
        }
    }
}

/// The last lines of `log` with their control characters escaped, as the log is the output of the project's own commands.
fn log_end(log: &str) -> Vec<String> {
    let lines: Vec<&str> = log.trim_end().lines().collect();
    lines[lines.len().saturating_sub(LOG_LINES)..]
        .iter()
        .map(|line| output::escape_control(line))
        .collect()
}
