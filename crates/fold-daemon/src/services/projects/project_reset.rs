use std::fs;
use std::io;
use std::path::{Path, PathBuf};

use fold_core::{Actor, FoldError, ProjectPaths, RevisionId, Timestamp, codes, policy};
use fold_vcs::atomic::write_atomic;
use fold_vcs::git::Git;
use fold_vcs::shared::SHARED;
use serde_json::json;

use super::folder_status::folder_status_locked;
use super::{
    Created, Founder, ProjectError, Start, git_start, load_config, open, try_lock_fold_dir,
};
use crate::daemon::{AppState, DaemonState};
#[cfg(feature = "failpoints")]
use crate::services::fired;

/// The file in `.fold/` that marks a reset in progress: the name of its backup folder on the first line and its phase on the second. A reset writes it before it moves anything and deletes it as its last step, so a daemon that finds it at an open knows the reset stopped part-way and undoes it.
const JOURNAL: &str = "reset-journal";

/// The start of every backup folder's name.
const BACKUP_PREFIX: &str = "backup-";

/// The folder inside a backup that takes what a stopped reset had made of the new project when the reset is undone, so nothing is deleted.
const UNFINISHED: &str = "unfinished-reset";

/// The phase in which the reset moves the old project's entries into the backup: undoing it moves them back.
const MOVING: &str = "moving";

/// The phase in which every old entry is in the backup and the new project is being made: undoing it moves the new entries aside first.
const MAKING: &str = "making";

/// The entries of `.fold/` that hold the project's setup and stay where they are: the config with its remotes and account, the exclude patterns, the shared paths with the exclude lines fold added for them, and the project's own role prompts. Every other entry is the old project's data and moves into the backup.
const KEPT: [&str; 5] = ["config.toml", "exclude", SHARED, "shared-excludes", "roles"];

/// True for an entry of `.fold/` that a reset leaves in place: the setup in [`KEPT`], the lock files that other processes may hold, the backups of earlier resets and the journal.
fn kept(name: &str) -> bool {
    KEPT.contains(&name)
        || name.ends_with(".lock")
        || name.starts_with(BACKUP_PREFIX)
        || name == JOURNAL
}

/// What a project reset did.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ProjectReset {
    /// The backup folder relative to the project folder, such as `.fold/backup-2026-12-03T09-30-00Z`.
    pub backup: String,
    /// The entries of `.fold/` that moved into the backup, in name order.
    pub moved: Vec<String>,
    /// The entries of `.fold/` that stayed, in name order.
    pub kept: Vec<String>,
    /// The newest revision of the new project, which the folder holds.
    pub revision: RevisionId,
    /// Whether Git sync is on in the new project, as it was in the old one.
    pub git_sync: bool,
}

/// The refusal of a request for a project whose reset runs.
pub fn resetting(slug: &str) -> FoldError {
    FoldError::new(
        codes::PROJECT_UNAVAILABLE,
        format!("project {slug} is unavailable while its reset runs"),
    )
    .with_hint("wait until the reset ends, then try again")
    .with_details([("reason", json!("resetting"))])
}

fn integration_running() -> FoldError {
    FoldError::new(
        codes::INTEGRATION_RUNNING,
        "an integration or a direct change of the project runs or waits for its turn",
    )
    .with_hint("wait until the integration ends, then reset the project again")
}

fn not_at_main(reason: &str, hint: &str) -> FoldError {
    FoldError::new(
        codes::UNRECORDED_CHANGES,
        "the project folder holds something that main does not record",
    )
    .with_hint(hint.to_owned())
    .with_details([("reason", json!(reason))])
}

/// Starts the project `slug` again for the named human, keeping its setup, as `fld init --reset` asks. The project must be open; the reset is refused with `integration_running` while an integration or a direct change runs or waits, and with `unrecorded_changes` while the folder holds a change main does not record, is on another revision than main's head, or the stash holds entries, and, without Git sync, while main tracks a file that an ignore rule matches or the read skips, because the new project starts from the folder's files and would lose them. Under the project's remote lock, folder lock, integration turn and `.fold/` lock, the project is taken out of the daemon, which stops its workers and closes its store, then every entry of `.fold/` but the kept setup moves into a new backup folder `.fold/backup-<UTC time>`, and a new project is made from the folder as init makes one, from `HEAD` when Git sync was on. The registry row stays, so the slug, the name and the project's humans stay. Nothing is deleted: the backup holds the old database, objects, workspaces and checks as they were. The work runs as its own task, so a caller that stops waiting never leaves the reset half done. A stop part-way leaves the journal, and the next open of the project moves the old entries back ([`recover_reset`]).
pub async fn reset_project(
    state: &AppState,
    actor: &Actor,
    slug: &str,
    git: &Git,
) -> Result<ProjectReset, ProjectError> {
    policy::can_reset_project(actor).map_err(FoldError::from)?;
    let Actor::Human { name: human } = actor else {
        return Err(
            FoldError::new(codes::HUMAN_REQUIRED, "only a human resets the project").into(),
        );
    };
    let handle = super::handle(state, slug).await?;
    // Remote, then folder, as every folder command takes them; the turn comes last and never waits, because `fld record` and `fld pull` wait for the turn while they hold those locks.
    let remote = handle.remote_lock.clone().lock_owned().await;
    let folder = handle.folder_lock.clone().lock_owned().await;
    let turn = handle
        .integration
        .try_lock()
        .ok_or_else(integration_running)?;
    let git_sync = fold_store::workspaces::git_sync(handle.store.read())
        .await?
        .is_some();
    let status = folder_status_locked(&handle, git).await?;
    if !status.changes.is_empty() || status.folder != status.head {
        return Err(not_at_main(
            "folder_changes",
            "run `fld record` or `fld stash` first, so main holds the folder",
        )
        .into());
    }
    if !status.stash.is_empty() {
        return Err(not_at_main(
            "stash_entries",
            "run `fld unstash` or `fld stash drop` for each stash entry first",
        )
        .into());
    }
    let start = if git_sync {
        let (root, git) = (handle.paths.root().to_owned(), git.clone());
        match super::blocking(move || git_start(&git, &root)).await? {
            Some((head, branch, true)) => Start::FromGit {
                head,
                branch,
                clean: true,
                files: None,
            },
            Some(_) => {
                return Err(not_at_main(
                    "uncommitted_changes",
                    "commit or stash the changes of the Git repository first",
                )
                .into());
            }
            None => {
                return Err(FoldError::new(
                    codes::INVALID_REQUEST,
                    "Git sync is on but the project folder is not the top of a Git repository",
                )
                .with_hint("put the repository back, then reset the project again")
                .with_details([("reason", json!("no_repository"))])
                .into());
            }
        }
    } else {
        // Without Git the new main is a read of the folder, which leaves out what an ignore rule matches or the size limit skips; main's tracked files among them would go.
        if !status.ignored_tracked.is_empty() {
            return Err(not_at_main(
                "ignored_tracked",
                "run `fld untrack` for the tracked files an ignore rule matches, or take the rule out",
            )
            .into());
        }
        if status.skipped.iter().any(|skipped| skipped.tracked) {
            return Err(not_at_main(
                "skipped_tracked",
                "make the tracked files that the read skips readable and below the size limit, or untrack them",
            )
            .into());
        }
        Start::New {
            files: None,
            repository: None,
        }
    };
    let paths = handle.paths.clone();
    let fold_lock = try_lock_fold_dir(&paths).await?.ok_or_else(|| {
        FoldError::new(
            codes::PROJECT_UNAVAILABLE,
            "an init of the project folder runs",
        )
        .with_hint("wait until the init ends, then reset the project again")
    })?;
    drop(handle);
    let backup = free_backup_name(&paths, state.clock.now()).await?;
    let (state, slug, human, git) = (state.clone(), slug.to_owned(), human.clone(), git.clone());
    let run = tokio::spawn(async move {
        let held = (turn, folder, remote, fold_lock);
        state.projects.begin_reset(&slug).await;
        let outcome = run_reset(&state, &paths, &backup, start, &human, &git, git_sync).await;
        state.projects.end_reset(&slug);
        // The open takes the `.fold/` lock to look for a stopped reset, so the reset lets go of it first.
        drop(held);
        // A fired failpoint stands for a crash, after which nothing opens the project in this run.
        #[cfg(feature = "failpoints")]
        if let Err(error) = &outcome
            && error.code() == Some(codes::FAILPOINT)
        {
            return outcome;
        }
        // The new project, or the old one that a failed reset put back, opens now with its workers, so its board shows at once; a failed open leaves it to the next request.
        if let Err(error) = open(&state, &slug).await {
            tracing::warn!(project = %slug, code = error.code().unwrap_or(codes::INTERNAL_ERROR), "the project did not open after its reset");
        }
        outcome
    });
    run.await
        .map_err(|error| FoldError::new(codes::INTERNAL_ERROR, error.to_string()))?
}

/// Moves the old project into the backup, makes the new one and deletes the journal. A failure undoes the moves; a fired failpoint stands for a crash and undoes nothing, which the next open does.
async fn run_reset(
    state: &DaemonState,
    paths: &ProjectPaths,
    backup: &str,
    start: Start,
    human: &fold_core::HumanName,
    git: &Git,
    git_sync: bool,
) -> Result<ProjectReset, ProjectError> {
    let made: Result<ProjectReset, ProjectError> = async {
        let (moved, kept) = {
            let (paths, backup) = (paths.clone(), backup.to_owned());
            crate::support::blocking(move || move_out(&paths, &backup)).await?
        };
        let founder = Founder {
            human,
            git,
            clock: state.clock.as_ref(),
        };
        let store = fold_store::Store::open_project(paths).await?;
        let first = async {
            let config = load_config(paths).await?;
            founder
                .create_first_revisions(
                    &store,
                    paths,
                    start,
                    &config,
                    &mut Created::default(),
                    state.clock.now(),
                )
                .await
        }
        .await;
        let closed = store.close().await;
        let first = first?;
        closed?;
        #[cfg(feature = "failpoints")]
        // `return(error)` stands for a failure that the reset undoes at once; a bare `return` is a crash.
        fail::fail_point!("project_reset_before_commit", |arg: Option<String>| Err(
            match arg.as_deref() {
                Some("error") => FoldError::new(codes::INTERNAL_ERROR, "the reset failed"),
                _ => fired("project_reset_before_commit"),
            }
            .into()
        ));
        let journal = paths.fold_dir().join(JOURNAL);
        super::blocking(move || {
            fs::remove_file(&journal)
                .and_then(|()| sync_dir(journal.parent().unwrap_or(Path::new("."))))
                .map_err(|error| io_failure(&error).into())
        })
        .await?;
        founder.commit_registered(paths, first.newest()).await;
        Ok(ProjectReset {
            backup: format!(".fold/{backup}"),
            moved,
            kept,
            revision: first.newest(),
            git_sync,
        })
    }
    .await;
    match made {
        Ok(outcome) => {
            tracing::info!(moved = outcome.moved.len(), "the project was reset");
            Ok(outcome)
        }
        Err(error) => {
            #[cfg(feature = "failpoints")]
            if error.code() == Some(codes::FAILPOINT) {
                return Err(error);
            }
            let undoing = paths.clone();
            let undone = crate::support::blocking(move || {
                undo(&undoing).map_err(|error| io_failure(&error))
            })
            .await;
            if let Err(undo) = undone {
                tracing::error!(
                    code = undo.code(),
                    "the stopped reset could not be undone; the next open tries again"
                );
            }
            Err(error)
        }
    }
}

fn io_failure(error: &io::Error) -> FoldError {
    FoldError::new(
        codes::WORKSPACE_IO,
        format!("cannot move the project's data: {}", error.kind()),
    )
}

/// `backup-<UTC time to the second>Z`, with `-2`, `-3` and on after it when a backup of that name exists, so a reset never writes into an earlier backup.
async fn free_backup_name(paths: &ProjectPaths, now: Timestamp) -> Result<String, ProjectError> {
    let stamp: String = now.to_string().chars().take(19).collect();
    let base = format!("{BACKUP_PREFIX}{}Z", stamp.replace(':', "-"));
    let fold_dir = paths.fold_dir();
    super::blocking(move || {
        let mut name = base.clone();
        let mut number = 1;
        while fs::symlink_metadata(fold_dir.join(&name)).is_ok() {
            number += 1;
            name = format!("{base}-{number}");
        }
        Ok(name)
    })
    .await
}

/// The entries of `dir` by name, in name order; a name that is not UTF-8 is project data and comes back lossy only for the answer, never for a move.
fn entries(dir: &Path) -> io::Result<Vec<(String, PathBuf)>> {
    let mut found = Vec::new();
    for entry in fs::read_dir(dir)? {
        let entry = entry?;
        found.push((
            entry.file_name().to_string_lossy().into_owned(),
            entry.path(),
        ));
    }
    found.sort();
    Ok(found)
}

fn write_journal(fold_dir: &Path, backup: &str, phase: &str) -> io::Result<()> {
    write_atomic(
        &fold_dir.join(JOURNAL),
        format!("{backup}\n{phase}\n").as_bytes(),
    )
}

fn sync_dir(dir: &Path) -> io::Result<()> {
    fs::File::open(dir)?.sync_all()
}

/// Makes the backup folder, writes the journal and renames every entry of `.fold/` that is not [`kept`] into it, then marks the journal's phase as making the new project. Each rename stays inside `.fold/`, so it is one atomic step of the file system and nothing is copied or deleted. Returns the moved and the kept names. Blocking.
fn move_out(paths: &ProjectPaths, backup: &str) -> Result<(Vec<String>, Vec<String>), FoldError> {
    let io = |error: io::Error| io_failure(&error);
    let fold_dir = paths.fold_dir();
    let target = fold_dir.join(backup);
    // The backup folder comes before the journal, so a journal always names a folder this reset made and never an earlier backup.
    fs::create_dir(&target).map_err(io)?;
    write_journal(&fold_dir, backup, MOVING).map_err(io)?;
    let (mut moved, mut stayed) = (Vec::new(), Vec::new());
    for (name, path) in entries(&fold_dir).map_err(io)? {
        if kept(&name) {
            stayed.push(name);
            continue;
        }
        let file_name = path.file_name().unwrap_or_default().to_owned();
        fs::rename(&path, target.join(file_name)).map_err(io)?;
        moved.push(name);
        #[cfg(feature = "failpoints")]
        fail::fail_point!("project_reset_moving", |_| Err(fired(
            "project_reset_moving"
        )));
    }
    sync_dir(&target).map_err(io)?;
    sync_dir(&fold_dir).map_err(io)?;
    stayed.retain(|name| name != JOURNAL && name != backup);
    write_journal(&fold_dir, backup, MAKING).map_err(io)?;
    Ok((moved, stayed))
}

/// Undoes a project reset that stopped part-way in the project folder `root`, as its journal tells: what the stopped reset made of the new project moves into `unfinished-reset` inside the backup, every entry of the backup moves back into `.fold/`, and the journal goes, so the old project is whole again and nothing is deleted. The backup folder stays, empty or holding the unfinished entries. A folder without a journal is left as it is. The undo runs under the `.fold/` lock, which a running reset holds from before its journal is written until it is deleted, so a reset that runs in another process, such as the daemon of another user of a shared folder, is refused with `project_unavailable` and the reason `resetting` and never undone. Returns the backup's name when it undid a reset.
pub async fn recover_reset(root: &Path) -> Result<Option<String>, FoldError> {
    let paths = ProjectPaths::new(root);
    crate::support::blocking(move || {
        let fold_dir = paths.fold_dir();
        if fs::symlink_metadata(fold_dir.join(JOURNAL)).is_err() {
            return Ok(None);
        }
        let lock = fs::File::open(&fold_dir).map_err(|error| io_failure(&error))?;
        match lock.try_lock() {
            Ok(()) => {}
            Err(fs::TryLockError::WouldBlock) => {
                return Err(FoldError::new(
                    codes::PROJECT_UNAVAILABLE,
                    "a reset of the project folder runs in another process",
                )
                .with_hint("wait until the reset ends, then open the project again")
                .with_details([("reason", json!("resetting"))]));
            }
            Err(fs::TryLockError::Error(error)) => return Err(io_failure(&error)),
        }
        undo(&paths).map_err(|error| io_failure(&error))
    })
    .await
}

fn undo(paths: &ProjectPaths) -> io::Result<Option<String>> {
    let fold_dir = paths.fold_dir();
    let journal = fold_dir.join(JOURNAL);
    let text = match fs::read_to_string(&journal) {
        Ok(text) => text,
        Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(None),
        Err(error) => return Err(error),
    };
    let mut lines = text.lines();
    let (Some(backup), phase) = (lines.next(), lines.next()) else {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            "empty reset journal",
        ));
    };
    if !backup.starts_with(BACKUP_PREFIX) || backup.contains('/') {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            "bad reset journal",
        ));
    }
    let backup_dir = fold_dir.join(backup);
    if backup_dir.is_dir() {
        let aside = backup_dir.join(UNFINISHED);
        if phase == Some(MAKING) {
            for (name, path) in entries(&fold_dir)? {
                if !kept(&name) {
                    move_aside(&path, &aside)?;
                }
            }
            sync_dir(&fold_dir)?;
            // Once the new entries are aside, an undo that stops while it moves the old ones back must not take them for new entries when it runs again.
            write_journal(&fold_dir, backup, MOVING)?;
        }
        for (name, path) in entries(&backup_dir)? {
            if name == UNFINISHED {
                continue;
            }
            let back = fold_dir.join(path.file_name().unwrap_or_default());
            if fs::symlink_metadata(&back).is_ok() {
                move_aside(&back, &aside)?;
            }
            fs::rename(&path, back)?;
            #[cfg(feature = "failpoints")]
            fail::fail_point!("project_reset_undo_moving_back", |_| Err(io::Error::other(
                "project_reset_undo_moving_back"
            )));
        }
        sync_dir(&backup_dir)?;
    }
    fs::remove_file(&journal)?;
    sync_dir(&fold_dir)?;
    tracing::warn!("a project reset that stopped part-way was undone");
    Ok(Some(backup.to_owned()))
}

/// Renames `path` into the folder `aside` under its own name, or with `-2`, `-3` and on after it when `aside` holds that name, because a rename onto a file replaces it.
fn move_aside(path: &Path, aside: &Path) -> io::Result<()> {
    fs::create_dir_all(aside)?;
    let name = path.file_name().unwrap_or_default();
    let mut target = aside.join(name);
    let mut number = 1;
    while fs::symlink_metadata(&target).is_ok() {
        number += 1;
        let mut numbered = name.to_owned();
        numbered.push(format!("-{number}"));
        target = aside.join(numbered);
    }
    fs::rename(path, target)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn project() -> (tempfile::TempDir, ProjectPaths) {
        let dir = tempfile::TempDir::new().unwrap();
        let paths = ProjectPaths::new(dir.path());
        let fold = paths.fold_dir();
        fs::create_dir_all(fold.join("objects/ab")).unwrap();
        fs::create_dir_all(fold.join("ws/t-1")).unwrap();
        fs::create_dir_all(fold.join("roles")).unwrap();
        fs::create_dir_all(fold.join("backup-2026-01-01T00-00-00Z")).unwrap();
        for (name, text) in [
            ("fold.db", "old db"),
            ("config.toml", "[git]\n"),
            ("config.toml.lock", ""),
            ("exclude", "/.fold/\nbuild/\n"),
            ("shared", "design/\n"),
            ("shared-excludes", "design/\n"),
            ("git-sync.map", "r0 abc\n"),
            ("objects/ab/cd", "object"),
            ("ws/t-1/file.txt", "work"),
            ("roles/main.md", "prompt"),
        ] {
            fs::write(fold.join(name), text).unwrap();
        }
        (dir, paths)
    }

    #[test]
    fn the_move_keeps_the_setup_and_moves_the_rest_into_the_backup() {
        let (_dir, paths) = project();
        let (moved, kept) = move_out(&paths, "backup-x").unwrap();
        assert_eq!(moved, ["fold.db", "git-sync.map", "objects", "ws"]);
        assert_eq!(
            kept,
            [
                "backup-2026-01-01T00-00-00Z",
                "config.toml",
                "config.toml.lock",
                "exclude",
                "roles",
                "shared",
                "shared-excludes",
            ]
        );
        let backup = paths.fold_dir().join("backup-x");
        assert_eq!(
            fs::read_to_string(backup.join("fold.db")).unwrap(),
            "old db"
        );
        assert_eq!(
            fs::read_to_string(backup.join("ws/t-1/file.txt")).unwrap(),
            "work"
        );
        assert_eq!(
            fs::read_to_string(paths.fold_dir().join(JOURNAL)).unwrap(),
            "backup-x\nmaking\n"
        );
        // A second backup of the same name is never written into.
        assert!(move_out(&paths, "backup-x").is_err());
    }

    #[test]
    fn an_undo_while_making_moves_the_new_entries_aside_and_the_old_ones_back() {
        let (_dir, paths) = project();
        move_out(&paths, "backup-x").unwrap();
        fs::write(paths.fold_dir().join("fold.db"), "new db").unwrap();
        fs::create_dir(paths.fold_dir().join("objects")).unwrap();
        assert_eq!(undo(&paths).unwrap().as_deref(), Some("backup-x"));
        let fold = paths.fold_dir();
        assert_eq!(fs::read_to_string(fold.join("fold.db")).unwrap(), "old db");
        assert_eq!(
            fs::read_to_string(fold.join("objects/ab/cd")).unwrap(),
            "object"
        );
        assert_eq!(
            fs::read_to_string(fold.join("ws/t-1/file.txt")).unwrap(),
            "work"
        );
        let aside = fold.join("backup-x").join(UNFINISHED);
        assert_eq!(fs::read_to_string(aside.join("fold.db")).unwrap(), "new db");
        assert!(!fold.join(JOURNAL).exists());
        // Without a journal nothing changes.
        assert_eq!(undo(&paths).unwrap(), None);
    }

    #[test]
    fn an_undo_while_moving_moves_back_only_what_moved() {
        let (_dir, paths) = project();
        let fold = paths.fold_dir();
        write_journal(&fold, "backup-x", MOVING).unwrap();
        fs::create_dir(fold.join("backup-x")).unwrap();
        fs::rename(fold.join("fold.db"), fold.join("backup-x/fold.db")).unwrap();
        undo(&paths).unwrap();
        assert_eq!(fs::read_to_string(fold.join("fold.db")).unwrap(), "old db");
        assert_eq!(
            fs::read_to_string(fold.join("objects/ab/cd")).unwrap(),
            "object"
        );
        assert!(!fold.join("backup-x").join(UNFINISHED).exists());
        // A journal that names no backup folder yet only goes.
        write_journal(&fold, "backup-y", MOVING).unwrap();
        assert_eq!(undo(&paths).unwrap().as_deref(), Some("backup-y"));
        assert!(!fold.join(JOURNAL).exists());
    }

    /// An undo that stops while it moves the old entries back runs again to the same end: the old entries it had moved back stay, and the new entries it had put aside are not overwritten.
    #[cfg(feature = "failpoints")]
    #[test]
    fn an_undo_that_stops_while_moving_back_runs_again_to_the_old_project() {
        let (_dir, paths) = project();
        move_out(&paths, "backup-x").unwrap();
        let fold = paths.fold_dir();
        fs::write(fold.join("fold.db"), "new db").unwrap();
        fs::write(fold.join("git-sync.map"), "new map").unwrap();
        fail::cfg("project_reset_undo_moving_back", "1*off->return").unwrap();
        assert!(undo(&paths).is_err());
        fail::remove("project_reset_undo_moving_back");
        assert_eq!(fs::read_to_string(fold.join("fold.db")).unwrap(), "old db");
        assert_eq!(
            fs::read_to_string(fold.join(JOURNAL)).unwrap(),
            "backup-x\nmoving\n"
        );
        assert_eq!(undo(&paths).unwrap().as_deref(), Some("backup-x"));
        assert_eq!(fs::read_to_string(fold.join("fold.db")).unwrap(), "old db");
        assert_eq!(
            fs::read_to_string(fold.join("git-sync.map")).unwrap(),
            "r0 abc\n"
        );
        assert_eq!(
            fs::read_to_string(fold.join("objects/ab/cd")).unwrap(),
            "object"
        );
        assert_eq!(
            fs::read_to_string(fold.join("ws/t-1/file.txt")).unwrap(),
            "work"
        );
        let aside = fold.join("backup-x").join(UNFINISHED);
        assert_eq!(fs::read_to_string(aside.join("fold.db")).unwrap(), "new db");
        assert_eq!(
            fs::read_to_string(aside.join("git-sync.map")).unwrap(),
            "new map"
        );
        assert!(!fold.join(JOURNAL).exists());
    }

    #[test]
    fn a_name_taken_aside_gets_a_number() {
        let (_dir, paths) = project();
        let fold = paths.fold_dir();
        let aside = fold.join("aside");
        fs::create_dir(&aside).unwrap();
        fs::write(aside.join("fold.db"), "earlier").unwrap();
        move_aside(&fold.join("fold.db"), &aside).unwrap();
        assert_eq!(
            fs::read_to_string(aside.join("fold.db")).unwrap(),
            "earlier"
        );
        assert_eq!(
            fs::read_to_string(aside.join("fold.db-2")).unwrap(),
            "old db"
        );
    }

    /// A reset that runs in another process holds the `.fold/` lock, so an open's recovery leaves its moves alone.
    #[tokio::test]
    async fn the_recovery_leaves_a_reset_that_holds_the_fold_lock_alone() {
        let (_dir, paths) = project();
        move_out(&paths, "backup-x").unwrap();
        let held = fs::File::open(paths.fold_dir()).unwrap();
        held.try_lock().unwrap();
        let refused = recover_reset(paths.root()).await.unwrap_err();
        assert_eq!(refused.code(), codes::PROJECT_UNAVAILABLE);
        assert!(paths.fold_dir().join(JOURNAL).is_file());
        assert!(paths.fold_dir().join("backup-x/fold.db").is_file());
        drop(held);
        assert_eq!(
            recover_reset(paths.root()).await.unwrap().as_deref(),
            Some("backup-x")
        );
        assert_eq!(
            fs::read_to_string(paths.fold_dir().join("fold.db")).unwrap(),
            "old db"
        );
    }

    #[test]
    fn a_journal_that_names_a_path_outside_fold_is_refused() {
        let (_dir, paths) = project();
        fs::write(paths.fold_dir().join(JOURNAL), "../elsewhere\nmaking\n").unwrap();
        assert!(undo(&paths).is_err());
        fs::write(paths.fold_dir().join(JOURNAL), "").unwrap();
        assert!(undo(&paths).is_err());
        assert_eq!(
            fs::read_to_string(paths.fold_dir().join("fold.db")).unwrap(),
            "old db"
        );
    }
}
