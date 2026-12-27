use std::collections::{BTreeMap, BTreeSet};
use std::fs::{self, DirBuilder};
use std::io::{self, Write};
use std::os::unix::ffi::OsStrExt;
use std::os::unix::fs::{DirBuilderExt, PermissionsExt};
use std::path::{Path, PathBuf};
use std::str::FromStr;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, OnceLock};

use fold_core::object::ObjectHash;
use fold_core::{Actor, FoldError, ProjectPaths, RevisionId, Timestamp, codes, policy};
use fold_store::tasks::flow_tests;
use fold_store::{Store, StoreError, agents};
use fold_vcs::materialise::{MaterialiseOptions, materialise};
use fold_vcs::paths::RepoPath;
use fold_vcs::platform::{Capabilities, sync_dir};
use fold_vcs::shared::read_shared;
use serde_json::json;

use super::{WorkspaceError, WorkspaceService, blocking, open_objects};
use crate::services::agents::{starter_in, starter_of};
use crate::services::random_secret;

/// The folder below the daemon's data folder that holds each project's copies of main, one subfolder per project slug, outside every project folder, so tools that search parent folders, such as Node's module lookup or Git, never find the project's own files.
pub const MAIN_COPIES_DIR: &str = "main-copies";

/// How long a copy of main lives: a create, a project open and the daily collection remove the copies made longer ago than this, each after the copy's `[preview]` `down` ran.
pub const MAIN_COPY_LIFETIME_MS: i64 = 24 * 60 * 60 * 1000;

/// The ending of the file beside a copy that holds its creation time in UTC milliseconds.
const CREATED_SUFFIX: &str = ".created";

/// The ending of the file beside a copy that says its `[preview]` `down` was tried, so an expired copy may go: a preview stack that still runs in a removed folder can never be stopped by its own command again.
const STOPPED_SUFFIX: &str = ".stopped";

/// The beginnings of the names of the folders that a make uses before the copy has its name: the staging folder and the capabilities probe.
const STAGING_PREFIX: &str = ".new-";
const PROBE_PREFIX: &str = "probe-";

static STAGING_COUNTER: AtomicU64 = AtomicU64::new(0);

/// The folder of one project's copies of main and the lock under which every make, removal and cleanup of them runs. The folder is set when the daemon opens the project; a project opened without the daemon's data folder has none.
#[derive(Debug, Default)]
pub struct MainCopies {
    dir: OnceLock<PathBuf>,
    lock: Arc<tokio::sync::Mutex<()>>,
    /// Held while the `[preview]` `down` of the expired copies runs, apart from `lock`, so a create or a removal never waits for a stack to stop.
    stops: tokio::sync::Mutex<()>,
}

impl MainCopies {
    /// Keeps the copies in `dir`. The first folder set stays.
    pub fn keep_in(&self, dir: PathBuf) {
        let _ = self.dir.set(dir);
    }

    fn dir(&self) -> Result<PathBuf, FoldError> {
        self.dir.get().cloned().ok_or_else(|| {
            FoldError::new(
                codes::INTERNAL_ERROR,
                "the daemon keeps no copies of main for this project",
            )
            .with_hint("restart the daemon with `fld serve`, then call create_main_copy again")
        })
    }

    /// Removes the copies made longer ago than [`MAIN_COPY_LIFETIME_MS`] before `now` whose `[preview]` `down` was tried, and what a make that stopped part way left. The open starts it in its own task, because the removal of a copy that holds a stack's installed dependencies can take long and the open holds the lock of every project's open. A failure is logged by copy name.
    pub async fn sweep(self: Arc<Self>, store: Store, now: Timestamp) {
        let Ok(dir) = self.dir() else {
            return;
        };
        let held = Arc::clone(&self.lock).lock_owned().await;
        let swept = async {
            let files = CopyFiles::read(dir).await?;
            // A pre-upgrade folder or marker might be the only trace of an issued name.
            if !files.observed.is_empty() {
                store
                    .write(async |tx| flow_tests::remember_copies(tx, &files.observed).await)
                    .await?;
            }
            blocking(move || {
                let _held = held;
                files.sweep(now);
                Ok(())
            })
            .await
        }
        .await;
        if let Err(error) = swept {
            tracing::warn!(code = ?error.code(), "the cleanup of the copies of main stopped");
        }
    }
}

/// The name of a copy of main: its revision and the number of the copy among those of that revision, such as `r812-1`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub struct MainCopyName {
    pub revision: RevisionId,
    pub number: u32,
}

impl std::fmt::Display for MainCopyName {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "{}-{}", self.revision, self.number)
    }
}

impl FromStr for MainCopyName {
    type Err = ();

    /// Only the exact form that [`Display`](std::fmt::Display) writes: a revision id, a `-` and a number from 1 without leading zeros, so no other text, such as a path, names a copy.
    fn from_str(text: &str) -> Result<Self, ()> {
        let (revision, number) = text.split_once('-').ok_or(())?;
        let revision: RevisionId = revision.parse().map_err(|_| ())?;
        if number.is_empty() || !number.bytes().all(|b| b.is_ascii_digit()) {
            return Err(());
        }
        let number: u32 = number.parse().map_err(|_| ())?;
        let name = MainCopyName { revision, number };
        if number == 0 || name.to_string() != text {
            return Err(());
        }
        Ok(name)
    }
}

/// A copy of main that `create_main_copy` made.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MainCopy {
    pub copy: MainCopyName,
    /// The public reference to this exact capture. A name or revision alone is not evidence.
    pub origin: String,
    /// The absolute path of the copy's folder.
    pub path: PathBuf,
    /// One line that says what the copy holds besides the tracked files: the shared paths it got, or that it got none.
    pub holds: String,
}

impl WorkspaceService {
    /// Reserve a name and snapshot main and the completion boundary together. Only the copy
    /// lock spans materialisation: integrations are free to continue. An interrupted create
    /// consumes the name but has no usable origin until the placed copy is registered.
    pub async fn create_main_copy(&self, actor: &Actor) -> Result<MainCopy, WorkspaceError> {
        self.check_main_copy_actor(actor).await?;
        let dir = self.main_copies.dir()?;
        let held = Arc::clone(&self.main_copies.lock).lock_owned().await;
        let files = CopyFiles::read(dir).await?;
        let origin = random_secret()?;
        let (capture, now) = self
            .store
            .write(async |tx| {
                let starter = starter_of(tx, actor).await?;
                policy::can_make_main_copy(&starter).map_err(FoldError::from)?;
                let Actor::Agent(agent) = actor else {
                    return Err(WorkspaceError::Store(StoreError::Invalid(
                        "a copy requires an agent",
                    )));
                };
                let agent = agents::find_agent(tx.conn(), &agent.agent)
                    .await?
                    .ok_or(StoreError::Corrupt("agents.name"))?;
                let now = self.clock.now();
                let capture = flow_tests::reserve_copy(tx, agent.id, &files.observed, now)
                    .await?
                    .ok_or_else(|| {
                        FoldError::new(codes::REVISION_NOT_FOUND, "main has no revision")
                            .with_hint("run `fld init` to create the first revision")
                    })?;
                Ok((capture, now))
            })
            .await?;
        let paths = self.paths.clone();
        let name = MainCopyName {
            revision: capture.revision,
            number: capture.number,
        };
        let tree = capture.tree;
        let (held, dir, copy) = blocking(move || {
            files.sweep(now);
            let copy = make(&paths, &files.dir, name, tree, now, origin)?;
            Ok((held, files.dir, copy))
        })
        .await?;
        if let Err(error) = self
            .store
            .write(async |tx| flow_tests::register_copy(tx, &capture, &copy.origin).await)
            .await
        {
            let removed = blocking(move || {
                let _held = held;
                remove(&dir, name)
            })
            .await;
            if let Err(cleanup) = removed {
                tracing::warn!(copy = %name, code = cleanup.log_code(), "an unregistered copy of main was not removed");
            }
            return Err(error.into());
        }
        tracing::info!(copy = %name, "a copy of main was made");
        Ok(copy)
    }

    /// Removes the copy of main named `copy` and its creation time, for the main agent (`policy::can_make_main_copy`). `copy` must be a name in the exact form `<revision>-<n>` (`invalid_id` otherwise), and a copy that is not there is `workspace_not_found`. A removal that fails, such as of files that a container owns, is `workspace_io` with the path; the time stays, so the cleanup tries again.
    pub async fn remove_main_copy(&self, actor: &Actor, copy: &str) -> Result<(), WorkspaceError> {
        self.check_main_copy_actor(actor).await?;
        let name: MainCopyName = copy.parse().map_err(|()| {
            FoldError::new(
                codes::INVALID_ID,
                "copy is not the name of a copy of main, such as r812-1",
            )
            .with_details([("field", json!("copy"))])
            .with_hint("pass the copy name that create_main_copy gave")
        })?;
        let dir = self.main_copies.dir()?;
        let held = Arc::clone(&self.main_copies.lock).lock_owned().await;
        // A manual removal can win the race with the first sweep after an upgrade.
        let (dir, present) = blocking(move || {
            let present = entry_exists(&dir.join(name.to_string()))?
                || entry_exists(&created_path(&dir, name))?;
            Ok((dir, present))
        })
        .await?;
        if present {
            let observed = BTreeMap::from([(name.revision, name.number)]);
            self.store
                .write(async |tx| flow_tests::remember_copies(tx, &observed).await)
                .await?;
        }
        blocking(move || {
            let _held = held;
            remove(&dir, name)
        })
        .await?;
        tracing::info!(copy = %name, "a copy of main was removed");
        Ok(())
    }

    /// The expired copies of main whose `[preview]` `down` was not tried yet, each with its folder, for the stop that comes before their removal. Empty when the daemon keeps no copies for the project.
    pub(crate) async fn copies_awaiting_stop(
        &self,
    ) -> Result<Vec<(MainCopyName, PathBuf)>, WorkspaceError> {
        let Ok(dir) = self.main_copies.dir() else {
            return Ok(Vec::new());
        };
        let now = self.clock.now();
        let files = CopyFiles::read(dir).await?;
        Ok(files
            .awaiting_stop(now)
            .into_iter()
            .map(|copy| (copy, files.dir.join(copy.to_string())))
            .collect())
    }

    /// The lock that one stop of the expired copies holds at a time.
    pub(crate) fn main_copy_stops(&self) -> &tokio::sync::Mutex<()> {
        &self.main_copies.stops
    }

    /// Records that the `[preview]` `down` of `copy` was tried, whatever its outcome, so the next sweep removes the copy once it expired.
    pub(crate) async fn mark_copy_stopped(&self, copy: MainCopyName) -> Result<(), WorkspaceError> {
        let dir = self.main_copies.dir()?;
        blocking(move || {
            fs::write(stopped_path(&dir, copy), b"").map_err(io_error)?;
            sync_dir(&dir).map_err(io_error)
        })
        .await
    }

    /// Removes the expired copies of main whose stop was tried, and what a stopped make left; the daemon's open and the daily collection call it after the stop.
    pub(crate) async fn sweep_main_copies(&self) {
        Arc::clone(&self.main_copies)
            .sweep(self.store.clone(), self.clock.now())
            .await;
    }

    async fn check_main_copy_actor(&self, actor: &Actor) -> Result<(), WorkspaceError> {
        let mut conn = self
            .store
            .read()
            .acquire()
            .await
            .map_err(StoreError::from)?;
        let starter = starter_in(&mut conn, actor).await?;
        drop(conn);
        policy::can_make_main_copy(&starter).map_err(FoldError::from)?;
        Ok(())
    }
}

/// Removes the folder of a project's copies of main with every copy in it, when the project leaves fold. A failure is logged.
pub(crate) async fn remove_project_copies(slug: String, dir: PathBuf) {
    let removed = crate::support::blocking(move || match fs::remove_dir_all(&dir) {
        Ok(()) => Ok(()),
        Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(()),
        Err(error) => Err(io_error(error)),
    })
    .await;
    if let Err(error) = removed {
        tracing::warn!(project = %slug, code = error.code(), "the copies of main of a removed project were not removed");
    }
}

/// Places the reserved tree and a real copy of each shared path in a private folder.
fn make(
    paths: &ProjectPaths,
    dir: &Path,
    name: MainCopyName,
    tree: ObjectHash,
    now: Timestamp,
    origin: String,
) -> Result<MainCopy, FoldError> {
    private_dirs(dir).map_err(io_error)?;
    let caps = Capabilities::probe(dir).map_err(io_error)?;
    let objects = open_objects(paths)?;
    let staging = staging_dir(dir).map_err(io_error)?;
    let written = materialise(
        &objects,
        &tree,
        &staging,
        &MaterialiseOptions {
            read_only: false,
            group_write: false,
            caps,
        },
    )
    .map_err(FoldError::from)
    .and_then(|_| drop_staging_area(&staging).map_err(io_error))
    .and_then(|()| copy_shared(paths.root(), &paths.fold_dir(), &staging));
    let copied = match written {
        Ok(copied) => copied,
        Err(error) => {
            let _ = fs::remove_dir_all(&staging);
            return Err(error);
        }
    };
    let path = dir.join(name.to_string());
    let record = created_path(dir, name);
    let mut marker = fs::File::create_new(&record).map_err(|error| {
        let _ = fs::remove_dir_all(&staging);
        io_error(error)
    })?;
    let placed = write!(marker, "{}", now.as_millis()).and_then(|()| fs::rename(&staging, &path));
    if let Err(error) = placed {
        let _ = fs::remove_dir_all(&staging);
        let _ = fs::remove_file(&record);
        return Err(io_error(error));
    }
    if let Err(error) = sync_dir(dir) {
        let _ = remove_copy(dir, name);
        return Err(io_error(error));
    }
    Ok(MainCopy {
        copy: name,
        origin,
        path,
        holds: holds(&copied),
    })
}

/// The `holds` line of a copy that got the shared paths `copied`.
fn holds(copied: &[RepoPath]) -> String {
    const OTHERS: &str = "no other ignored file of the project, such as installed dependencies";
    if copied.is_empty() {
        return format!("no shared path of the project, and {OTHERS}");
    }
    let names: Vec<String> = copied.iter().map(RepoPath::to_string).collect();
    format!("a copy of the shared paths {}; {OTHERS}", names.join(", "))
}

/// Copies each shared path of the project folder `root` (the list in `fold_dir`) into the copy folder `copy`, at the same path, and gives the paths copied in list order. A shared path that is missing in the project folder, that is a symbolic link or lies below one there, or whose place in the copy lies below a link or a file or is taken by a tracked file, is left out. Inside a copied folder a symbolic link is copied as a link, never followed. An entry that cannot be read stops the copy with `workspace_io` and its path. Blocking.
fn copy_shared(root: &Path, fold_dir: &Path, copy: &Path) -> Result<Vec<RepoPath>, FoldError> {
    let mut copied = Vec::new();
    for path in read_shared(fold_dir).map_err(io_error)? {
        let relative: PathBuf = path.components().map(std::ffi::OsStr::from_bytes).collect();
        if !plain_in(root, &relative).map_err(|error| not_copied(&path, &error))? {
            continue;
        }
        let target = copy.join(&relative);
        if !place_free(copy, &relative).map_err(|error| not_copied(&path, &error))? {
            continue;
        }
        copy_entry(&root.join(&relative), &target).map_err(|(at, error)| {
            let at = at
                .strip_prefix(root)
                .unwrap_or(&at)
                .to_string_lossy()
                .into_owned();
            not_copied(&at, &error)
        })?;
        copied.push(path);
    }
    Ok(copied)
}

/// Whether `relative` is there below `root` with no symbolic link at it or above it.
fn plain_in(root: &Path, relative: &Path) -> io::Result<bool> {
    let mut at = root.to_owned();
    for part in relative.components() {
        at.push(part);
        match fs::symlink_metadata(&at) {
            Ok(meta) if meta.file_type().is_symlink() => return Ok(false),
            Ok(_) => {}
            Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(false),
            Err(error) => return Err(error),
        }
    }
    Ok(true)
}

/// Makes the missing folders above `relative` in `copy` and tells whether `relative` can be written there: every folder above it is a real folder, never a link or a file, and nothing, such as a tracked file, is at it yet.
fn place_free(copy: &Path, relative: &Path) -> io::Result<bool> {
    let mut at = copy.to_owned();
    let parts: Vec<_> = relative.components().collect();
    let Some((last, above)) = parts.split_last() else {
        return Ok(false);
    };
    for part in above {
        at.push(part);
        match fs::symlink_metadata(&at) {
            Ok(meta) if meta.is_dir() => {}
            Ok(_) => return Ok(false),
            Err(error) if error.kind() == io::ErrorKind::NotFound => fs::create_dir(&at)?,
            Err(error) => return Err(error),
        }
    }
    at.push(last);
    match fs::symlink_metadata(&at) {
        Ok(_) => Ok(false),
        Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(true),
        Err(error) => Err(error),
    }
}

/// Copies the file, folder or symbolic link `from` to `to`, a folder with everything in it and with its mode plus every right of the owner; a link is copied as a link and never followed, and an entry of another kind, such as a socket, is left out. A failure gives the path that failed.
fn copy_entry(from: &Path, to: &Path) -> Result<(), (PathBuf, io::Error)> {
    let failed = |error| (from.to_owned(), error);
    let meta = fs::symlink_metadata(from).map_err(failed)?;
    let kind = meta.file_type();
    if kind.is_symlink() {
        let target = fs::read_link(from).map_err(failed)?;
        std::os::unix::fs::symlink(target, to).map_err(failed)?;
    } else if kind.is_dir() {
        fs::create_dir(to).map_err(failed)?;
        for entry in fs::read_dir(from).map_err(failed)? {
            let entry = entry.map_err(failed)?;
            copy_entry(&entry.path(), &to.join(entry.file_name()))?;
        }
        // The owner keeps every right, so a read-only folder never stops the copy's removal.
        let mode = meta.permissions().mode() | 0o700;
        fs::set_permissions(to, fs::Permissions::from_mode(mode)).map_err(failed)?;
    } else if kind.is_file() {
        fs::copy(from, to).map_err(failed)?;
    }
    Ok(())
}

fn not_copied(path: &(impl std::fmt::Display + ?Sized), error: &io::Error) -> FoldError {
    FoldError::new(
        codes::WORKSPACE_IO,
        format!("fold could not copy the shared path {path} into the copy of main: {}", error.kind()),
    )
    .with_details([("path", json!(path.to_string()))])
    .with_hint("make the path readable for the daemon's user, or ask the user to stop sharing it, then call create_main_copy again")
}

/// Creates the folder of the copies and its parent with mode `0700`, and sets that mode on them when they exist, so no other user of the host reads the project's files there.
fn private_dirs(dir: &Path) -> io::Result<()> {
    DirBuilder::new().recursive(true).mode(0o700).create(dir)?;
    for level in [Some(dir), dir.parent()].into_iter().flatten() {
        fs::set_permissions(level, fs::Permissions::from_mode(0o700))?;
    }
    Ok(())
}

/// A new empty folder `<dir>/.new-<pid>-<n>` with mode `0700`, which becomes the copy's own folder.
fn staging_dir(dir: &Path) -> io::Result<PathBuf> {
    loop {
        let number = STAGING_COUNTER.fetch_add(1, Ordering::Relaxed);
        let staging = dir.join(format!("{STAGING_PREFIX}{}-{number}", std::process::id()));
        match DirBuilder::new().mode(0o700).create(&staging) {
            Ok(()) => return Ok(staging),
            Err(error) if error.kind() == io::ErrorKind::AlreadyExists => {}
            Err(error) => return Err(error),
        }
    }
}

/// Removes the `.fold/tmp` staging area that writing a tree leaves in its folder, so the copy holds no `.fold` folder that a `fld` command would take for a project. A tree never tracks `.fold`, and a folder with entries stays.
fn drop_staging_area(root: &Path) -> io::Result<()> {
    let fold = root.join(".fold");
    for level in [fold.join("tmp"), fold] {
        match fs::remove_dir(&level) {
            Ok(()) => {}
            Err(error) if error.kind() == io::ErrorKind::NotFound => {}
            Err(error) => return Err(error),
        }
    }
    Ok(())
}

fn entry_exists(path: &Path) -> Result<bool, FoldError> {
    match fs::symlink_metadata(path) {
        Ok(_) => Ok(true),
        Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(false),
        Err(error) => Err(not_removed(path, &error)),
    }
}

fn created_path(dir: &Path, name: MainCopyName) -> PathBuf {
    dir.join(format!("{name}{CREATED_SUFFIX}"))
}

fn stopped_path(dir: &Path, name: MainCopyName) -> PathBuf {
    dir.join(format!("{name}{STOPPED_SUFFIX}"))
}

/// Removes the copy `name` and then its creation time. Blocking; the caller holds the project's lock of the copies.
fn remove(dir: &Path, name: MainCopyName) -> Result<(), FoldError> {
    let path = dir.join(name.to_string());
    if !entry_exists(&path)? {
        let _ = fs::remove_file(created_path(dir, name));
        return Err(FoldError::new(
            codes::WORKSPACE_NOT_FOUND,
            format!("there is no copy of main {name}"),
        )
        .with_details([("copy", json!(name.to_string()))])
        .with_hint("call create_main_copy for a new copy; copies older than 24 hours are removed by themselves"));
    }
    remove_copy(dir, name).map_err(|(path, error)| not_removed(&path, &error))?;
    sync_dir(dir).map_err(io_error)
}

/// Removes the folder of the copy `name`, then its creation time and its stop record; on a failure, the path that failed with its error.
fn remove_copy(dir: &Path, name: MainCopyName) -> Result<(), (PathBuf, io::Error)> {
    let path = dir.join(name.to_string());
    match fs::remove_dir_all(&path) {
        Ok(()) => {}
        Err(error) if error.kind() == io::ErrorKind::NotFound => {}
        Err(error) => return Err((path, error)),
    }
    for record in [created_path(dir, name), stopped_path(dir, name)] {
        match fs::remove_file(&record) {
            Ok(()) => {}
            Err(error) if error.kind() == io::ErrorKind::NotFound => {}
            Err(error) => return Err((record, error)),
        }
    }
    Ok(())
}

/// The same scan drives allocation and cleanup. Even a lone marker or a folder due for
/// immediate removal must raise the durable high-water mark before anything is removed.
#[derive(Default)]
struct CopyFiles {
    dir: PathBuf,
    observed: BTreeMap<RevisionId, u32>,
    copies: BTreeSet<MainCopyName>,
    partial: Vec<PathBuf>,
}

impl CopyFiles {
    async fn read(dir: PathBuf) -> Result<Self, WorkspaceError> {
        blocking(move || Self::scan(dir).map_err(io_error)).await
    }

    fn scan(dir: PathBuf) -> io::Result<Self> {
        let mut files = Self {
            dir,
            ..Self::default()
        };
        let entries = match fs::read_dir(&files.dir) {
            Ok(entries) => entries,
            Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(files),
            Err(error) => return Err(error),
        };
        for entry in entries {
            let entry = entry?;
            let file = entry.file_name();
            let Some(name) = file.to_str() else { continue };
            if name.starts_with(STAGING_PREFIX) || name.starts_with(PROBE_PREFIX) {
                files.partial.push(entry.path());
                continue;
            }
            if name.ends_with(STOPPED_SUFFIX) {
                continue;
            }
            let name = name.strip_suffix(CREATED_SUFFIX).unwrap_or(name);
            if let Ok(copy) = name.parse::<MainCopyName>() {
                let max = files.observed.entry(copy.revision).or_default();
                *max = (*max).max(copy.number);
                files.copies.insert(copy);
            }
        }
        Ok(files)
    }

    /// The expired copies whose folder is there and whose `[preview]` `down` was not tried yet.
    fn awaiting_stop(&self, now: Timestamp) -> Vec<MainCopyName> {
        self.copies
            .iter()
            .copied()
            .filter(|&copy| expired(&created_path(&self.dir, copy), now) && self.awaits_stop(copy))
            .collect()
    }

    /// Whether the folder of `copy` is there without a stop record, so its preview may still run.
    fn awaits_stop(&self, copy: MainCopyName) -> bool {
        fs::symlink_metadata(self.dir.join(copy.to_string())).is_ok()
            && fs::symlink_metadata(stopped_path(&self.dir, copy)).is_err()
    }

    fn sweep(&self, now: Timestamp) {
        for path in &self.partial {
            if let Err(error) = fs::remove_dir_all(path) {
                tracing::warn!(folder = %path.display(), kind = %error.kind(), "a folder that a stopped copy of main left was not removed");
            }
        }
        for &copy in &self.copies {
            if !expired(&created_path(&self.dir, copy), now) || self.awaits_stop(copy) {
                continue;
            }
            match remove_copy(&self.dir, copy) {
                Ok(()) => tracing::info!(copy = %copy, "an old copy of main was removed"),
                Err((_, error)) => {
                    tracing::warn!(copy = %copy, kind = %error.kind(), "an old copy of main was not removed");
                }
            }
        }
        let _ = sync_dir(&self.dir);
    }
}

/// Whether the creation time in `record` is more than [`MAIN_COPY_LIFETIME_MS`] before `now`; a time that cannot be read counts as expired.
fn expired(record: &Path, now: Timestamp) -> bool {
    fs::read_to_string(record)
        .ok()
        .and_then(|text| text.trim().parse::<i64>().ok())
        .is_none_or(|created| now.as_millis().saturating_sub(created) > MAIN_COPY_LIFETIME_MS)
}

fn io_error(error: io::Error) -> FoldError {
    FoldError::from(fold_vcs::paths::WorkspaceError::from(error))
}

fn not_removed(path: &Path, error: &io::Error) -> FoldError {
    FoldError::new(
        codes::WORKSPACE_IO,
        format!("fold could not remove {}: {}", path.display(), error.kind()),
    )
    .with_details([("path", json!(path.to_string_lossy()))])
    .with_hint("run the [preview] down command of fold-checks.toml in the copy first, so no container holds its files, then call remove_main_copy again")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn legacy_names_count_before_cleanup_even_without_their_other_half() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path();
        fs::create_dir(path.join("r812-8")).unwrap();
        fs::write(path.join("r812-12.created"), "unreadable").unwrap();
        fs::create_dir(path.join("r813-6")).unwrap();
        fs::write(path.join("r812-40.created.created"), "1").unwrap();
        fs::write(path.join("r812-8.stopped"), "").unwrap();
        fs::write(path.join("r813-6.stopped"), "").unwrap();
        // An expired copy whose preview was not stopped yet waits for the stop.
        fs::create_dir(path.join("r814-1")).unwrap();
        let files = CopyFiles::scan(path.to_path_buf()).unwrap();
        files.sweep(Timestamp::from_millis(1).unwrap());
        assert_eq!(files.observed[&"r812".parse::<RevisionId>().unwrap()], 12);
        assert_eq!(files.observed[&"r813".parse::<RevisionId>().unwrap()], 6);
        assert!(!path.join("r812-8").exists());
        assert!(!path.join("r812-12.created").exists());
        assert!(!path.join("r813-6").exists());
        assert!(path.join("r812-40.created.created").exists());
        assert!(!path.join("r812-8.stopped").exists());
        assert!(path.join("r814-1").exists());
    }

    #[test]
    fn a_copy_name_is_only_the_exact_form() {
        let name: MainCopyName = "r812-1".parse().unwrap();
        assert_eq!(name.revision.to_string(), "r812");
        assert_eq!(name.number, 1);
        assert_eq!(name.to_string(), "r812-1");
        for text in [
            "",
            "r812",
            "r812-",
            "r812-0",
            "r812-01",
            "r812-+1",
            "r812-1-2",
            "r0812-1",
            "../r812-1",
            "r812-1/",
            "/tmp/r812-1",
            "x812-1",
            "r812-1.created",
            "r812-a",
            "r812-99999999999",
        ] {
            assert!(text.parse::<MainCopyName>().is_err(), "{text:?}");
        }
    }
}
