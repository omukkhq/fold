use std::os::unix::ffi::OsStrExt;
use std::path::{Path, PathBuf};
use std::sync::{Arc, OnceLock};

use fold_core::object::{ObjectHash, ObjectKind};
use fold_core::reviews::checks::{CHECKS_FILE, ChecksFile, Cleanup, FolderKind};
use fold_core::tree::{FlatEntry, FlatTree};
use fold_core::{FoldError, ProjectPaths, codes};
use fold_store::workspaces::WorkspaceRow;
use fold_vcs::compare::{Comparison, FileChange, load_differing, load_flat, load_root_entry};
use fold_vcs::ignore::{Cover, IgnoreRules};
use fold_vcs::index::StatIndex;
use fold_vcs::materialise::MaterialiseOptions;
use fold_vcs::paths::RepoPath;
use fold_vcs::platform::Capabilities;
use fold_vcs::restore::{RestoreOptions, reset_tree};
use fold_vcs::scan::{ScanOptions, changes, scan};
use fold_vcs::shared::read_shared;
use serde_json::json;

use super::compare::MergeCache;
use super::{WorkspaceError, WorkspaceService, blocking, capabilities, open_objects};
use crate::services::projects::load_config;

/// What a clean of fold's check directory did.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct CleanedFiles {
    /// The removed paths in path order; a folder ends with `/`.
    pub removed: Vec<String>,
    /// After a clean of every ignored path, the venvs and symbolic links left in the directory that the daemon's user cannot read through, in path order; empty after a clean of named paths.
    pub unreadable: Vec<UnreadablePath>,
}

/// A path of fold's check directory that the daemon's user cannot read through.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct UnreadablePath {
    /// The path relative to the check directory; a folder ends with `/`.
    pub path: String,
    /// The target the symbolic link names, as the link holds it; `None` for a venv folder or file that cannot be read itself.
    pub target: Option<String>,
}

/// What a check run needs from two stored trees: the checks file of the changed tree and the paths the change touches.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ChecksInput {
    /// The text of the changed tree's `fold-checks.toml`; `None` without one. A file that is not UTF-8 text is given lossily, so the parser refuses it.
    pub file: Option<String>,
    /// The checks file entry of the base tree and of the changed tree, which tell whether the change touches the checks.
    pub base_entry: Option<FlatEntry>,
    pub tree_entry: Option<FlatEntry>,
    /// Every path added, modified or deleted, in path order.
    pub changed: Vec<String>,
}

/// The `fold-checks.toml` of one stored tree.
#[derive(Debug)]
pub(crate) struct StoredChecks {
    entry: Option<FlatEntry>,
    /// The text; `None` without a file. A file that is not UTF-8 text is given lossily, so the parser refuses it.
    text: Option<String>,
    /// The parsed text; `None` without a file and for an invalid one, which [`StoredChecks::is_invalid`] tells apart.
    pub(crate) file: Option<ChecksFile>,
}

impl StoredChecks {
    pub(crate) fn is_invalid(&self) -> bool {
        self.text.is_some() && self.file.is_none()
    }
}

/// How many pairs of trees [`TreeReads`] keeps the changed paths of. One read of the lanes asks for the pair of each open proposal, so a bound below the open proposals of a busy project would evict every pair before the next read.
const CHANGED_PATHS_ENTRIES: usize = 1024;

/// The most memory the changed paths of one project take, since one change can touch every file of the project.
const CHANGED_PATHS_BYTES: usize = 16 * 1024 * 1024;

/// How many trees [`TreeReads`] keeps the checks file of. Most reads ask for main's; the rest are proposal versions.
const CHECKS_FILES_ENTRIES: usize = 16;

/// The most text the checks files of one project take, since a file in that place can be as large as any other.
const CHECKS_FILES_BYTES: usize = 4 * 1024 * 1024;

/// How many pairs of trees [`TreeReads`] keeps the comparison of: the versions that people and reviewers read at the same time.
const COMPARISONS_ENTRIES: usize = 256;

/// The most memory the comparisons of one project take.
const COMPARISONS_BYTES: usize = 16 * 1024 * 1024;

/// What the project's reads keep of its stored trees, so a read of the lanes loads no tree that an earlier one loaded. A moved main or a new proposal version is another tree and so another key.
#[derive(Debug)]
pub struct TreeReads {
    /// The paths that differ between two trees, in path order.
    changed: MergeCache<(ObjectHash, ObjectHash), Vec<String>>,
    checks: MergeCache<ObjectHash, StoredChecks>,
    /// The changed files with their line counts, which a comparison reads from both sides of every changed file.
    pub(super) compared: MergeCache<(ObjectHash, ObjectHash), Comparison>,
}

impl Default for TreeReads {
    fn default() -> Self {
        Self {
            changed: MergeCache::weighted(CHANGED_PATHS_ENTRIES, CHANGED_PATHS_BYTES, |paths| {
                paths
                    .iter()
                    .map(|path| size_of::<String>() + path.capacity())
                    .sum()
            }),
            checks: MergeCache::weighted(CHECKS_FILES_ENTRIES, CHECKS_FILES_BYTES, |checks| {
                checks.text.as_ref().map_or(0, String::capacity)
            }),
            compared: MergeCache::weighted(COMPARISONS_ENTRIES, COMPARISONS_BYTES, |comparison| {
                comparison.files.iter().map(file_change_bytes).sum()
            }),
        }
    }
}

fn file_change_bytes(file: &FileChange) -> usize {
    let old_path = file
        .old_path
        .as_ref()
        .map_or(0, |path| path.as_bytes().len());
    size_of::<FileChange>() + file.path.as_bytes().len() + old_path
}

impl WorkspaceService {
    /// The checks file of `tree` and the paths that differ between `base` and `tree`. A symlink or directory in the file's place counts as a file of its target text or as no file, as Git would show it.
    pub(crate) async fn checks_input(
        &self,
        base: ObjectHash,
        tree: ObjectHash,
    ) -> Result<ChecksInput, WorkspaceError> {
        let checks = self.stored_checks(tree).await?;
        let (base_entry, changed) = if base == tree {
            (checks.entry, Vec::new())
        } else {
            (
                self.stored_checks(base).await?.entry,
                self.tree_changes(base, tree).await?.to_vec(),
            )
        };
        Ok(ChecksInput {
            file: checks.text.clone(),
            base_entry,
            tree_entry: checks.entry,
            changed,
        })
    }

    /// Every path added, modified or deleted from `base` to `tree`, in path order, from the project's [`TreeReads`].
    pub(crate) async fn tree_changes(
        &self,
        base: ObjectHash,
        tree: ObjectHash,
    ) -> Result<Arc<Vec<String>>, WorkspaceError> {
        let key = (base, tree);
        if let Some(changed) = self.tree_reads.changed.get(&key) {
            return Ok(changed);
        }
        let paths = self.paths.clone();
        let reads = Arc::clone(&self.tree_reads);
        blocking(move || {
            reads.changed.get_or_build(key, || {
                let differing = load_differing(&open_objects(&paths)?, &base, &tree)?;
                Ok(changes(&differing.old, &differing.new)
                    .into_iter()
                    .map(|change| String::from_utf8_lossy(&change.path).into_owned())
                    .collect())
            })
        })
        .await
    }

    /// The checks file of `tree`, from the project's [`TreeReads`]. It loads the root folder of the tree and the file, and no other part of the tree.
    pub(crate) async fn stored_checks(
        &self,
        tree: ObjectHash,
    ) -> Result<Arc<StoredChecks>, WorkspaceError> {
        if let Some(checks) = self.tree_reads.checks.get(&tree) {
            return Ok(checks);
        }
        let paths = self.paths.clone();
        let reads = Arc::clone(&self.tree_reads);
        blocking(move || {
            reads.checks.get_or_build(tree, || {
                let objects = open_objects(&paths)?;
                let entry = load_root_entry(&objects, &tree, CHECKS_FILE.as_bytes())?;
                let text = match entry {
                    Some(entry) => {
                        let blob = objects
                            .read_expecting(&entry.hash, ObjectKind::Blob)
                            .map_err(FoldError::from)?;
                        Some(String::from_utf8_lossy(&blob.payload).into_owned())
                    }
                    None => None,
                };
                let file = text
                    .as_deref()
                    .and_then(|text| ChecksFile::parse(text).ok());
                Ok(StoredChecks { entry, text, file })
            })
        })
        .await
    }

    /// Brings fold's check directory to the tree `tree`: its tracked files become the tree's, and ignored files such as the dependencies a setup installed stay, and the project's shared paths get their links, so a check reads them as in a workspace. The directory is created on first use. It is fold's own directory, never a workspace, so whatever an earlier run left in it is overwritten.
    ///
    /// `work` is held until the blocking write ends, not only until the caller's future is dropped, so a stop that aborts the run can wait for the write before the next run writes the directory.
    pub(crate) async fn check_dir_to(
        &self,
        tree: ObjectHash,
        work: impl Send + 'static,
    ) -> Result<PathBuf, WorkspaceError> {
        let config = load_config(&self.paths).await?;
        let paths = self.paths.clone();
        let probed = Arc::clone(&self.caps);
        blocking(move || {
            let _work = work;
            reset_check_dir(&paths, &probed, config.max_file_bytes, &tree)
        })
        .await
    }

    /// Removes the ignored files and folders of fold's check directory: every one, or with `only` just the paths it names. Without `only`, it then lists the venvs and symbolic links that stay and that the daemon's user cannot read through. The directory is brought to the tree `tree` first, as [`WorkspaceService::check_dir_to`] does, so its tracked files are the tree's and stay, and so do fold's own `.fold` folder and the links of the shared paths. A named path that the tree tracks, that no ignore rule covers, that holds a tracked or a shared path, or that lies at or below a shared path or below a symbolic link or a file is refused with `invalid_request` and reason `not_ignored` before anything is removed; a named path that is not there is left out. A missing directory stays missing. A removal that fails stops the clean with `workspace_io`, whose details name the `path` and the number of paths `removed` before it. Gives the removed paths in path order, a folder with a `/` at its end and not read further.
    ///
    /// `work` is held until the blocking work ends, as for [`WorkspaceService::check_dir_to`].
    pub(crate) async fn clean_check_dir(
        &self,
        tree: ObjectHash,
        only: Option<Vec<RepoPath>>,
        work: impl Send + 'static,
    ) -> Result<CleanedFiles, WorkspaceError> {
        let config = load_config(&self.paths).await?;
        let paths = self.paths.clone();
        let probed = Arc::clone(&self.caps);
        blocking(move || {
            let _work = work;
            if std::fs::symlink_metadata(paths.checks_dir()).is_err() {
                return Ok(CleanedFiles {
                    removed: Vec::new(),
                    unreadable: Vec::new(),
                });
            }
            let root = reset_check_dir(&paths, &probed, config.max_file_bytes, &tree)?;
            let tracked = load_flat(&open_objects(&paths)?, &tree)?;
            let kept = read_shared(&paths.fold_dir()).map_err(io_error)?;
            let rules = IgnoreRules::new(&root);
            rules.reload();
            let every = only.is_none();
            let found = match only {
                Some(only) => named_ignored(&root, &rules, &tracked, &kept, &only)?,
                None => every_ignored(&root, &rules, &tracked, &kept),
            };
            let mut removed = Vec::with_capacity(found.len());
            for (path, is_dir) in found {
                let at = root.join(os_path(&path));
                if is_dir {
                    std::fs::remove_dir_all(&at)
                } else {
                    std::fs::remove_file(&at)
                }
                .map_err(|error| not_removed(&path, removed.len(), &error))?;
                removed.push(if is_dir {
                    format!("{path}/")
                } else {
                    path.to_string()
                });
            }
            removed.sort();
            let unreadable = if every {
                unreadable_paths(&root)
            } else {
                Vec::new()
            };
            Ok(CleanedFiles {
                removed,
                unreadable,
            })
        })
        .await
    }

    /// Whether the tracked files of fold's check directory equal the tree `tree`, so a check run left them as it found them.
    ///
    /// `work` is held until the blocking scan ends, as for [`WorkspaceService::check_dir_to`].
    pub(crate) async fn check_dir_holds(
        &self,
        tree: ObjectHash,
        work: impl Send + 'static,
    ) -> Result<bool, WorkspaceError> {
        let config = load_config(&self.paths).await?;
        let paths = self.paths.clone();
        let probed = Arc::clone(&self.caps);
        blocking(move || {
            let _work = work;
            let caps = capabilities(&probed, &paths)?;
            let objects = open_objects(&paths)?;
            let root = paths.checks_dir();
            let index_path = paths.checks_index();
            let mut index = StatIndex::load(&index_path, caps);
            let rules = IgnoreRules::new(&root);
            let expected = load_flat(&objects, &tree)?;
            let opts = ScanOptions {
                rules: &rules,
                max_file_bytes: config.max_file_bytes,
                caps,
                recorded: Some(&expected),
            };
            let scanned = scan(&root, &mut index, &opts).map_err(FoldError::from)?;
            let _ = index.save(&index_path);
            Ok(scanned.unstable.is_empty() && scanned.entries == expected)
        })
        .await
    }

    /// The `[cleanup]` of the checks file of `tree` when its `for` holds `kind`; `None` without one, and for a checks file that is not valid, which runs no command.
    pub(crate) async fn cleanup_of(
        &self,
        tree: ObjectHash,
        kind: FolderKind,
    ) -> Result<Option<Cleanup>, WorkspaceError> {
        let checks = self.stored_checks(tree).await?;
        Ok(checks
            .file
            .as_ref()
            .and_then(|file| file.cleanup.as_ref())
            .filter(|cleanup| cleanup.folders.contains(&kind))
            .cloned())
    }

    /// The `[preview]` `down` command of the checks file of `tree`; `None` without one, and for a checks file that is not valid, which runs no command.
    pub(crate) async fn preview_down_of(
        &self,
        tree: ObjectHash,
    ) -> Result<Option<String>, WorkspaceError> {
        let checks = self.stored_checks(tree).await?;
        Ok(checks
            .file
            .as_ref()
            .and_then(|file| file.preview.as_ref())
            .and_then(|preview| preview.down.clone()))
    }

    /// The directory of a workspace's files.
    pub(crate) fn workspace_dir(&self, row: &WorkspaceRow) -> PathBuf {
        self.paths.root().join(&row.path)
    }
}

/// Brings fold's check directory to the tree `tree`, creating it on first use, and links the project's shared paths in it. Blocking.
fn reset_check_dir(
    paths: &ProjectPaths,
    probed: &OnceLock<Capabilities>,
    max_file_bytes: u64,
    tree: &ObjectHash,
) -> Result<PathBuf, FoldError> {
    let caps = capabilities(probed, paths)?;
    let objects = open_objects(paths)?;
    let root = paths.checks_dir();
    let index_path = paths.checks_index();
    let mut index = StatIndex::load(&index_path, caps);
    let rules = IgnoreRules::new(&root);
    let opts = RestoreOptions {
        scan: ScanOptions {
            rules: &rules,
            max_file_bytes,
            caps,
            recorded: None,
        },
        write: MaterialiseOptions {
            read_only: false,
            group_write: false,
            caps,
        },
    };
    reset_tree(&objects, &root, &mut index, &index_path, tree, &opts)?;
    super::shared::link_shared_in(paths.root(), &root);
    Ok(root)
}

/// The path below `root` of the tree path `path`.
fn os_path(path: &RepoPath) -> PathBuf {
    path.components().map(std::ffi::OsStr::from_bytes).collect()
}

fn io_error(error: std::io::Error) -> FoldError {
    FoldError::from(fold_vcs::paths::WorkspaceError::from(error))
}

/// Every ignored file and folder of `root` that `tracked` does not hold and that is not at or below a path of `kept`, a folder once and not read further. A symbolic link is an entry of its own and never followed. Blocking.
fn every_ignored(
    root: &Path,
    rules: &IgnoreRules,
    tracked: &FlatTree,
    kept: &[RepoPath],
) -> Vec<(RepoPath, bool)> {
    let mut found = Vec::new();
    let mut stack = vec![(root.to_path_buf(), None::<RepoPath>)];
    while let Some((dir, parent)) = stack.pop() {
        let Ok(entries) = std::fs::read_dir(&dir) else {
            continue;
        };
        for entry in entries.filter_map(Result::ok) {
            // A name that is no tree path, such as fold's own `.fold` folder, is never removed.
            let Ok(path) = RepoPath::child(parent.as_ref(), entry.file_name().as_bytes()) else {
                continue;
            };
            let Ok(kind) = entry.file_type() else {
                continue;
            };
            if kept.iter().any(|other| path.is_at_or_below(other)) {
                continue;
            }
            let is_dir = kind.is_dir();
            match rules.cover(Some(tracked), &path, is_dir) {
                Cover::Ignored if !holds_kept(&path, kept) => found.push((path, is_dir)),
                _ if is_dir => stack.push((entry.path(), Some(path))),
                _ => {}
            }
        }
    }
    found
}

/// The paths of `only` that are there, each checked as [`WorkspaceService::clean_check_dir`] says. Blocking.
fn named_ignored(
    root: &Path,
    rules: &IgnoreRules,
    tracked: &FlatTree,
    kept: &[RepoPath],
    only: &[RepoPath],
) -> Result<Vec<(RepoPath, bool)>, FoldError> {
    let mut found = Vec::new();
    for path in only {
        if kept.iter().any(|other| path.is_at_or_below(other)) || holds_kept(path, kept) {
            return Err(not_ignored(path));
        }
        let mut at = root.to_path_buf();
        let mut kind = None;
        let names: Vec<&[u8]> = path.components().collect();
        for (depth, name) in names.iter().enumerate() {
            at.push(std::ffi::OsStr::from_bytes(name));
            let Ok(meta) = std::fs::symlink_metadata(&at) else {
                break;
            };
            if depth + 1 == names.len() {
                kind = Some(meta.is_dir());
            } else if !meta.is_dir() {
                return Err(not_ignored(path));
            }
        }
        let Some(is_dir) = kind else {
            continue;
        };
        if rules.cover(Some(tracked), path, is_dir) != Cover::Ignored {
            return Err(not_ignored(path));
        }
        found.push((path.clone(), is_dir));
    }
    found.sort();
    found.dedup();
    let outer: Vec<RepoPath> = found.iter().map(|(path, _)| path.clone()).collect();
    found.retain(|(path, _)| {
        !outer
            .iter()
            .any(|other| other != path && path.is_at_or_below(other))
    });
    Ok(found)
}

/// The venvs and symbolic links below `root` that the daemon's user cannot read through, in path order: each link whose target it may not reach, list or open, each folder named `.venv` or `venv` it may not list, and each `pyvenv.cfg` of a venv it may not open. A link is never followed and a folder that cannot be listed is not read further. A dangling link or any other error is no finding: only a refused permission tells that a setup run as this user fails there. Blocking.
fn unreadable_paths(root: &Path) -> Vec<UnreadablePath> {
    let mut found = Vec::new();
    let mut stack = vec![(root.to_path_buf(), None::<RepoPath>)];
    while let Some((dir, at)) = stack.pop() {
        let entries = match std::fs::read_dir(&dir) {
            Ok(entries) => entries,
            Err(error) => {
                let venv = dir
                    .file_name()
                    .is_some_and(|name| matches!(name.as_bytes(), b".venv" | b"venv"));
                if let Some(path) = at.filter(|_| venv && denied(&error)) {
                    found.push(UnreadablePath {
                        path: format!("{path}/"),
                        target: None,
                    });
                }
                continue;
            }
        };
        let config = dir.join("pyvenv.cfg");
        if let Some(path) = &at
            && std::fs::symlink_metadata(&config).is_ok_and(|meta| meta.is_file())
            && std::fs::File::open(&config).is_err_and(|error| denied(&error))
        {
            found.push(UnreadablePath {
                path: format!("{path}/pyvenv.cfg"),
                target: None,
            });
        }
        for entry in entries.filter_map(Result::ok) {
            // A name that is no tree path, such as fold's own `.fold` folder, is not fold's to report.
            let Ok(path) = RepoPath::child(at.as_ref(), entry.file_name().as_bytes()) else {
                continue;
            };
            let Ok(kind) = entry.file_type() else {
                continue;
            };
            if kind.is_symlink() {
                if target_denied(&entry.path()) {
                    let target = std::fs::read_link(entry.path())
                        .ok()
                        .map(|target| target.to_string_lossy().into_owned());
                    found.push(UnreadablePath {
                        path: path.to_string(),
                        target,
                    });
                }
            } else if kind.is_dir() {
                stack.push((entry.path(), Some(path)));
            }
        }
    }
    found.sort_by(|left, right| left.path.cmp(&right.path));
    found
}

/// Whether the daemon's user may not reach the target of the symbolic link `link`, or may not list it when it is a folder or open it when it is a file. A target of another kind, such as a pipe, is never opened. Blocking.
fn target_denied(link: &Path) -> bool {
    match std::fs::metadata(link) {
        Err(error) => denied(&error),
        Ok(meta) if meta.is_dir() => std::fs::read_dir(link).is_err_and(|error| denied(&error)),
        Ok(meta) if meta.is_file() => std::fs::File::open(link).is_err_and(|error| denied(&error)),
        Ok(_) => false,
    }
}

fn denied(error: &std::io::Error) -> bool {
    error.kind() == std::io::ErrorKind::PermissionDenied
}

/// Whether a path of `kept` lies below `path`, so removing `path` whole would remove it.
fn holds_kept(path: &RepoPath, kept: &[RepoPath]) -> bool {
    kept.iter()
        .any(|other| other != path && other.is_at_or_below(path))
}

fn not_removed(path: &RepoPath, removed: usize, error: &std::io::Error) -> FoldError {
    FoldError::new(
        codes::WORKSPACE_IO,
        format!("fold removed {removed} ignored paths of its check directory, then could not remove {path}: {error}"),
    )
    .with_details([("path", json!(path.to_string())), ("removed", json!(removed))])
    .with_hint("make the path writable or remove it by hand, then clean again")
}

fn not_ignored(path: &RepoPath) -> FoldError {
    FoldError::new(
        codes::INVALID_REQUEST,
        format!("{path} is no ignored path of fold's check directory"),
    )
    .with_details([("reason", json!("not_ignored")), ("path", json!(path.to_string()))])
    .with_hint("name only ignored files or folders, such as node_modules; leave the paths out to remove every ignored file")
}
