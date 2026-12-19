use std::collections::{BTreeMap, HashSet};
use std::fs;
use std::io;
use std::path::{Path, PathBuf};

use fold_core::config::Runtime;
use fold_core::session_files::{SessionDecision, SessionKeep, SessionTies, decide_session};
use fold_core::transcript::is_session_id;
use fold_core::{AgentName, FoldError, ProjectPaths, Timestamp, codes};
use fold_store::agents::{self, SessionFilesRow};
use fold_store::{SqliteConnection, Store, StoreError, messages};
use fold_vcs::gc::{remove_tree, tree_bytes};

use super::AgentError;
use super::accounts;
use super::claude::transcript_path;
use crate::support::blocking;

/// The files of an agent's sessions that one run removed, or would remove in a dry run, or kept for one reason.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SessionFiles {
    pub agent: AgentName,
    /// How many sessions had files.
    pub sessions: u64,
    /// The bytes of those files.
    pub bytes: u64,
    pub decision: SessionDecision,
}

/// The files of one session in fold's accounts folder: plain files and folders, never a symlink.
#[derive(Debug, Default)]
struct Found {
    files: Vec<PathBuf>,
    folders: Vec<PathBuf>,
    bytes: u64,
}

impl Found {
    fn is_empty(&self) -> bool {
        self.files.is_empty() && self.folders.is_empty()
    }
}

/// What ties ended workers' sessions to a resume beyond their own rows, read once for a run, or again for one agent inside the write that records a removal.
struct Ties {
    resumes: HashSet<AgentName>,
    messages: HashSet<AgentName>,
    queued: HashSet<String>,
}

impl Ties {
    async fn read(conn: &mut SqliteConnection) -> Result<Self, AgentError> {
        let resumes = agents::owed_starts(&mut *conn)
            .await?
            .into_iter()
            .map(|owed| owed.resume.agent)
            .collect();
        let messages = messages::owed_to_stopped(&mut *conn, None)
            .await?
            .into_iter()
            .map(|owed| owed.agent)
            .collect();
        let queued = agents::waiting_starts(conn)
            .await?
            .into_iter()
            .filter_map(|start| start.name)
            .collect();
        Ok(Self {
            resumes,
            messages,
            queued,
        })
    }

    fn of(&self, row: &SessionFilesRow, main_sessions: &HashSet<String>) -> SessionTies {
        let main_session = main_sessions.contains(&row.session_id)
            || (row.current && row.role == fold_core::Role::Main);
        if !row.current {
            return SessionTies {
                main_session,
                ..SessionTies::default()
            };
        }
        SessionTies {
            waiting: row.waiting,
            parked: row.parked,
            owed_resume: self.resumes.contains(&row.agent),
            owed_message: self.messages.contains(&row.agent),
            queued: self.queued.contains(row.agent.as_str()),
            main_session,
        }
    }
}

/// Where the sessions of the project's workers keep their files: fold's accounts folder, for a named native login and an omp login, and Claude Code's own folder that the workers' environment names, for Claude Code's own login and an account token.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct SessionHomes {
    pub accounts: Option<PathBuf>,
    /// Claude Code's own folder; a relative one is relative to the folder Claude Code runs in.
    pub claude: Option<PathBuf>,
}

/// Removes, or with `dry_run` only lists, the files of the sessions whose agent last used them before `cutoff`: in fold's accounts folder, the transcripts Claude Code keeps for a named native login and the session folder and files of an omp login; in Claude Code's own folder, only the transcripts in the project folder Claude Code names after a worker's start folder `.fold/workers/<agent>/start` of this project, never another project's, the person's own sessions or any other file there. A session goes only when nothing can resume it (see [`decide_session`]): a session the worker row left for another one never resumes, and the current session of an ended row goes only when it waits for nothing, no resume, message or queued start is owed to it and it is not the main agent's newest session. The current session's removal is recorded on its row inside a write that reads the row and what is owed to it again, before any file goes, so a start that comes first keeps the files and one that comes after begins a new session (see `Supervisor::account_rollover`); files that a failed removal left after that record go on the next run. Only the exact session ids this project's rows name are touched, since both folders are shared by every project on the host, and no symlink is followed. Returns one entry for each agent and decision that had files, sorted by agent.
pub async fn collect_session_files(
    store: &Store,
    paths: &ProjectPaths,
    homes: SessionHomes,
    cutoff: Option<Timestamp>,
    dry_run: bool,
) -> Result<Vec<SessionFiles>, AgentError> {
    let Some(cutoff) = cutoff.filter(|_| homes != SessionHomes::default()) else {
        return Ok(Vec::new());
    };
    let rows: Vec<SessionFilesRow> = agents::session_files(store.read())
        .await?
        .into_iter()
        .filter(|row| row.last_used().is_some_and(|used| used < cutoff))
        .collect();
    if rows.is_empty() {
        return Ok(Vec::new());
    }
    let ties = {
        let mut conn = store.read().acquire().await.map_err(StoreError::from)?;
        Ties::read(&mut conn).await?
    };
    let main_sessions = {
        let dir = paths.fold_dir().join("sessions");
        blocking(move || Ok(recorded_sessions(&dir))).await?
    };
    let root = {
        let root = paths.root().to_owned();
        blocking(move || Ok(root.canonicalize().unwrap_or(root))).await?
    };
    let mut groups: BTreeMap<(AgentName, DecisionKey), (u64, u64, SessionDecision)> =
        BTreeMap::new();
    for row in rows {
        let found = {
            let (homes, root, row) = (homes.clone(), root.clone(), row.clone());
            blocking(move || Ok(session_files_of(&homes, &root, &row))).await?
        };
        // A session recorded as removed is never resumed, so files that a failed removal left go on the next run.
        let mut decision = if row.current && row.removed {
            SessionDecision::Remove
        } else {
            decide_session(ties.of(&row, &main_sessions))
        };
        let found = match found {
            Ok(found) if found.is_empty() => continue,
            Ok(found) => found,
            Err(error) => {
                tracing::warn!(agent = %row.agent, kind = %error.kind(), "the files of a session were not read");
                let keep = if error.kind() == io::ErrorKind::InvalidInput {
                    SessionKeep::InvalidPath
                } else {
                    SessionKeep::Failed
                };
                add(&mut groups, &row.agent, SessionDecision::Keep(keep), 0);
                continue;
            }
        };
        if decision == SessionDecision::Remove && !dry_run {
            decision = match remove_session(store, &row, found.files, found.folders, &main_sessions)
                .await
            {
                Ok(Some(decision)) => decision,
                Ok(None) => continue,
                Err(error) => {
                    tracing::warn!(agent = %row.agent, code = error.log_code(), "the files of a session were not removed; the next run tries again");
                    SessionDecision::Keep(SessionKeep::Failed)
                }
            };
        }
        add(&mut groups, &row.agent, decision, found.bytes);
    }
    Ok(groups
        .into_iter()
        .map(|((agent, _), (sessions, bytes, decision))| SessionFiles {
            agent,
            sessions,
            bytes,
            decision,
        })
        .collect())
}

/// Orders the entries of one agent: what goes first, then each reason to keep.
type DecisionKey = (bool, u8);

fn decision_key(decision: SessionDecision) -> DecisionKey {
    match decision {
        SessionDecision::Remove => (false, 0),
        SessionDecision::Keep(keep) => (
            true,
            match keep {
                SessionKeep::MainSession => 0,
                SessionKeep::Waiting => 1,
                SessionKeep::Parked => 2,
                SessionKeep::OwedResume => 3,
                SessionKeep::OwedMessage => 4,
                SessionKeep::Queued => 5,
                SessionKeep::InvalidPath => 6,
                SessionKeep::Failed => 7,
            },
        ),
    }
}

fn add(
    groups: &mut BTreeMap<(AgentName, DecisionKey), (u64, u64, SessionDecision)>,
    agent: &AgentName,
    decision: SessionDecision,
    bytes: u64,
) {
    let entry = groups
        .entry((agent.clone(), decision_key(decision)))
        .or_insert((0, 0, decision));
    entry.0 += 1;
    entry.1 = entry.1.saturating_add(bytes);
}

/// Removes the files of the session of `row`. The current session of a row, unless a run recorded it already, is first recorded as removed in a write that reads the row and what is owed to it again; `None` when the row changed meanwhile, so the files stay and nothing is reported, and a kept decision when something ties it again.
async fn remove_session(
    store: &Store,
    row: &SessionFilesRow,
    files: Vec<PathBuf>,
    folders: Vec<PathBuf>,
    main_sessions: &HashSet<String>,
) -> Result<Option<SessionDecision>, AgentError> {
    if row.current && !row.removed {
        let Some(stopped_at) = row.stopped_at else {
            return Ok(None);
        };
        let outcome = store
            .write(async |tx| -> Result<Option<SessionDecision>, AgentError> {
                let ties = Ties::read(tx.conn()).await?;
                let decision = decide_session(ties.of(row, main_sessions));
                if decision != SessionDecision::Remove {
                    return Ok(Some(decision));
                }
                if !agents::mark_session_removed(
                    tx,
                    row.worker_process_id,
                    &row.session_id,
                    stopped_at,
                )
                .await?
                {
                    return Ok(None);
                }
                Ok(Some(SessionDecision::Remove))
            })
            .await?;
        if outcome != Some(SessionDecision::Remove) {
            return Ok(outcome);
        }
    }
    blocking(move || remove_found(&files, &folders).map_err(|error| files_error(&error))).await?;
    tracing::debug!(agent = %row.agent, "the files of an unused session were removed");
    Ok(Some(SessionDecision::Remove))
}

/// Removes the files and folders that [`session_files_of`] found; one already gone counts as removed. A folder's removal never follows a symlink below it. Blocking.
fn remove_found(files: &[PathBuf], folders: &[PathBuf]) -> io::Result<()> {
    for file in files {
        match fs::remove_file(file) {
            Ok(()) => {}
            Err(error) if error.kind() == io::ErrorKind::NotFound => {}
            Err(error) => return Err(error),
        }
    }
    for folder in folders {
        remove_tree(folder)?;
    }
    Ok(())
}

/// The session ids that the main agent's session records in `dir` name: the session `fld claude` continues. A record that cannot be read names none. Blocking.
fn recorded_sessions(dir: &Path) -> HashSet<String> {
    let Ok(entries) = fs::read_dir(dir) else {
        return HashSet::new();
    };
    entries
        .flatten()
        .filter(|entry| entry.file_type().is_ok_and(|kind| kind.is_file()))
        .filter_map(|entry| fs::read_to_string(entry.path()).ok())
        .filter_map(|text| {
            text.split_whitespace()
                .next()
                .filter(|id| is_session_id(id))
                .map(str::to_owned)
        })
        .collect()
}

/// The files of the session of `row` in `homes`, for a project whose canonical folder is `root`. Blocking.
fn session_files_of(homes: &SessionHomes, root: &Path, row: &SessionFilesRow) -> io::Result<Found> {
    if !is_session_id(&row.session_id) || row.key.as_deref().is_some_and(|key| !plain_key(key)) {
        return Err(invalid());
    }
    match (row.runtime, row.key.as_deref(), homes) {
        (
            Runtime::Claude,
            Some(key),
            SessionHomes {
                accounts: Some(accounts),
                ..
            },
        ) => native_files(accounts, root, row, key),
        (
            Runtime::Omp,
            Some(key),
            SessionHomes {
                accounts: Some(accounts),
                ..
            },
        ) => omp_files(accounts, key, &row.session_id),
        (
            Runtime::Claude,
            None,
            SessionHomes {
                claude: Some(claude),
                ..
            },
        ) => own_login_files(claude, root, row),
        _ => Ok(Found::default()),
    }
}

/// A Claude Code transcript of a named native login: `<id>.jsonl` and the folder `<id>` beside it, in the login's folder for the project folder or the worker's start folder. A login whose folder now has another key is a new sign-in, whose folder never held the session.
fn native_files(
    accounts: &Path,
    root: &Path,
    row: &SessionFilesRow,
    key: &str,
) -> io::Result<Found> {
    let mut found = Found::default();
    let home = match accounts::native_dir(accounts, &row.account) {
        Ok(Some(home)) => home,
        Ok(None) => return Ok(found),
        Err(error) if error.code() == codes::ACCOUNT_NOT_FOUND => return Ok(found),
        Err(_) => return Err(io::Error::other("the native login folder was not read")),
    };
    if accounts::native_key(&home) != Some(key) {
        return Ok(found);
    }
    let start = ProjectPaths::new(root).worker_start_dir(&row.agent);
    for folder in [start.as_path(), root] {
        transcript_files(&mut found, &home, folder, &row.session_id)?;
    }
    Ok(found)
}

/// A Claude Code transcript of Claude Code's own login or an account token, in the person's own Claude Code folder `claude`: only in the project folder that Claude Code names after the worker's start folder, which no session but the worker's runs in. The main agent works in the project folder, the person's own, so its transcripts there are never touched.
fn own_login_files(claude: &Path, root: &Path, row: &SessionFilesRow) -> io::Result<Found> {
    let mut found = Found::default();
    if row.role == fold_core::Role::Main {
        return Ok(found);
    }
    let start = ProjectPaths::new(root).worker_start_dir(&row.agent);
    let home = start.join(claude);
    transcript_files(&mut found, &home, &start, &row.session_id)?;
    Ok(found)
}

/// Adds `<id>.jsonl` and the folder `<id>` beside it in the folder of `home` that Claude Code names after `folder`, refusing a symlink between `home` and them.
fn transcript_files(found: &mut Found, home: &Path, folder: &Path, id: &str) -> io::Result<()> {
    let Some(transcript) = transcript_path(home, folder, id) else {
        return Ok(());
    };
    if transcript
        .ancestors()
        .skip(1)
        .take_while(|part| *part != home)
        .any(Path::is_symlink)
    {
        return Err(invalid());
    }
    take(found, &transcript)?;
    take(found, &transcript.with_extension(""))
}

/// The session files of an omp login: below `omp-sessions-<key>`, the session's own folder and each entry whose name holds the session id.
fn omp_files(accounts: &Path, key: &str, session: &str) -> io::Result<Found> {
    let mut found = Found::default();
    let sessions = accounts.join(format!("omp-sessions-{key}"));
    match fs::symlink_metadata(&sessions) {
        Ok(meta) if meta.is_dir() => {}
        Ok(_) => return Err(invalid()),
        Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(found),
        Err(error) => return Err(error),
    }
    for entry in fs::read_dir(&sessions)? {
        let entry = entry?;
        if entry
            .file_name()
            .to_str()
            .is_some_and(|name| name.contains(session))
        {
            take(&mut found, &entry.path())?;
        }
    }
    Ok(found)
}

/// Adds the file or folder at `path`, when something is there, with its size. A symlink or any other kind of entry is `InvalidInput`.
fn take(found: &mut Found, path: &Path) -> io::Result<()> {
    if found
        .files
        .iter()
        .chain(&found.folders)
        .any(|seen| seen == path)
    {
        return Ok(());
    }
    match fs::symlink_metadata(path) {
        Ok(meta) if meta.is_file() => {
            found.bytes = found.bytes.saturating_add(meta.len());
            found.files.push(path.to_owned());
        }
        Ok(meta) if meta.is_dir() => {
            found.bytes = found.bytes.saturating_add(tree_bytes(path)?);
            found.folders.push(path.to_owned());
        }
        Ok(_) => return Err(invalid()),
        Err(error) if error.kind() == io::ErrorKind::NotFound => {}
        Err(error) => return Err(error),
    }
    Ok(())
}

/// A login key is a plain name, so the folder it names stays directly below the accounts folder.
fn plain_key(key: &str) -> bool {
    !key.is_empty()
        && key
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || byte == b'-' || byte == b'_')
}

fn invalid() -> io::Error {
    io::Error::new(io::ErrorKind::InvalidInput, "not a session file fold owns")
}

fn files_error(error: &io::Error) -> FoldError {
    FoldError::new(
        codes::INTERNAL_ERROR,
        format!(
            "the files of a session could not be removed: {}",
            error.kind()
        ),
    )
}

#[cfg(test)]
mod tests {
    use fold_core::accounts::AccountName;
    use fold_core::{Role, WorkerState};

    use super::*;

    const ID: &str = "0f8e2c1a-5b7d-4c3e-9a1f-2d4b6c8e0a13";

    fn row(runtime: Runtime, key: Option<&str>) -> SessionFilesRow {
        SessionFilesRow {
            worker_process_id: 1,
            agent: AgentName::parse("reviewer-2").unwrap(),
            role: Role::Reviewer,
            session_id: ID.to_owned(),
            runtime,
            account: AccountName::parse("review").unwrap(),
            key: key.map(str::to_owned),
            current: true,
            state: WorkerState::Stopped,
            stopped_at: None,
            parked: false,
            waiting: false,
            removed: false,
            left_at: None,
        }
    }

    #[test]
    fn an_omp_session_is_its_own_folder_and_the_files_that_name_it() {
        let accounts = tempfile::tempdir().unwrap();
        let sessions = accounts.path().join("omp-sessions-k1");
        std::fs::create_dir_all(sessions.join(ID)).unwrap();
        std::fs::write(sessions.join(ID).join("review.yml"), "a: 1\n").unwrap();
        std::fs::write(sessions.join(format!("2026-12-19_{ID}.jsonl")), "{}\n").unwrap();
        std::fs::write(sessions.join("2026-12-19_other.jsonl"), "{}\n").unwrap();
        let found = omp_files(accounts.path(), "k1", ID).unwrap();
        assert_eq!(found.folders, [sessions.join(ID)]);
        assert_eq!(
            found.files,
            [sessions.join(format!("2026-12-19_{ID}.jsonl"))]
        );
        assert_eq!(found.bytes, 8);
        let none = omp_files(accounts.path(), "k2", ID).unwrap();
        assert!(none.is_empty());

        std::os::unix::fs::symlink(accounts.path(), sessions.join(format!("{ID}.link"))).unwrap();
        let linked = omp_files(accounts.path(), "k1", ID).unwrap_err();
        assert_eq!(linked.kind(), io::ErrorKind::InvalidInput);
    }

    #[test]
    fn a_session_folder_that_is_a_link_or_a_key_with_a_path_is_refused() {
        let accounts = tempfile::tempdir().unwrap();
        let elsewhere = tempfile::tempdir().unwrap();
        std::os::unix::fs::symlink(elsewhere.path(), accounts.path().join("omp-sessions-k1"))
            .unwrap();
        let linked = omp_files(accounts.path(), "k1", ID).unwrap_err();
        assert_eq!(linked.kind(), io::ErrorKind::InvalidInput);
        let root = accounts.path().join("project");
        let homes = SessionHomes {
            accounts: Some(accounts.path().to_owned()),
            claude: None,
        };
        for key in ["../k1", "k1/x", ""] {
            let refused =
                session_files_of(&homes, &root, &row(Runtime::Omp, Some(key))).unwrap_err();
            assert_eq!(refused.kind(), io::ErrorKind::InvalidInput, "{key}");
        }
    }

    /// A project folder, Claude Code's own folder and fold's accounts folder side by side, with a folder outside all of them that holds files of the same names.
    struct Host {
        _dir: tempfile::TempDir,
        root: PathBuf,
        claude: PathBuf,
        accounts: PathBuf,
        outside: PathBuf,
    }

    impl Host {
        fn new() -> Self {
            let dir = tempfile::tempdir().unwrap();
            let base = dir.path().canonicalize().unwrap();
            let host = Self {
                root: base.join("project"),
                claude: base.join("claude"),
                accounts: base.join("accounts"),
                outside: base.join("outside"),
                _dir: dir,
            };
            for folder in [&host.root, &host.claude, &host.accounts, &host.outside] {
                std::fs::create_dir_all(folder).unwrap();
            }
            for id in [ID, OTHER] {
                std::fs::write(host.outside.join(format!("{id}.jsonl")), "keep").unwrap();
                std::fs::create_dir_all(host.outside.join(id)).unwrap();
                std::fs::write(host.outside.join(id).join("keep"), "keep").unwrap();
            }
            host
        }

        fn homes(&self) -> SessionHomes {
            SessionHomes {
                accounts: Some(self.accounts.clone()),
                claude: Some(self.claude.clone()),
            }
        }

        fn start(&self) -> PathBuf {
            ProjectPaths::new(&self.root).worker_start_dir(&AgentName::parse("reviewer-2").unwrap())
        }

        /// The transcript of `id` in the own folder's project folder for the worker's start folder, with the folder beside it.
        fn own_transcript(&self, id: &str) -> PathBuf {
            let file = transcript_path(&self.claude, &self.start(), id).unwrap();
            std::fs::create_dir_all(file.with_extension("").join("subagents")).unwrap();
            std::fs::write(&file, "{}").unwrap();
            std::fs::write(file.with_extension("").join("subagents/a.jsonl"), "{}").unwrap();
            file
        }

        /// Every file below the outside folder is still there, with its content.
        fn outside_intact(&self) {
            for id in [ID, OTHER] {
                let file = self.outside.join(format!("{id}.jsonl"));
                assert_eq!(std::fs::read_to_string(&file).unwrap(), "keep", "{file:?}");
                let kept = self.outside.join(id).join("keep");
                assert_eq!(std::fs::read_to_string(&kept).unwrap(), "keep", "{kept:?}");
            }
        }
    }

    const OTHER: &str = "11111111-2222-4333-8444-555555555555";

    fn row_of(role: Role, runtime: Runtime, key: Option<&str>, session: &str) -> SessionFilesRow {
        SessionFilesRow {
            role,
            session_id: session.to_owned(),
            ..row(runtime, key)
        }
    }

    #[test]
    fn odd_ids_keys_and_names_reach_no_file_outside_the_session_folders() {
        let host = Host::new();
        let own = host.own_transcript(ID);
        let stranger = host.own_transcript(OTHER);
        let sessions = host.accounts.join("omp-sessions-k1");
        std::fs::create_dir_all(sessions.join(ID)).unwrap();
        std::fs::write(sessions.join(format!("x_{ID}.jsonl")), "{}").unwrap();
        let allowed = [own.parent().unwrap().to_owned(), sessions.clone()];
        let ids = [
            ID,
            "..",
            "/",
            ".",
            "",
            "../../etc/passwd",
            "*",
            "0f8e2c1a-5b7d-4c3e-9a1f-2d4b6c8e0a1/",
            "0f8e2c1a/5b7d-4c3e-9a1f-2d4b6c8e0a13",
            "0f8e2c1a-5b7d-4c3e-9a1f-2d4b6c8e0a13/..",
        ];
        let keys = [
            None,
            Some("k1"),
            Some(".."),
            Some("/"),
            Some("a/b"),
            Some("a\\b"),
            Some(""),
            Some("k1/../k1"),
        ];
        for id in ids {
            for key in keys {
                for runtime in [Runtime::Claude, Runtime::Omp] {
                    for role in [Role::Reviewer, Role::TaskWorker, Role::Main] {
                        let row = row_of(role, runtime, key, id);
                        let case = format!("{id:?} {key:?} {runtime:?} {role:?}");
                        let Ok(found) = session_files_of(&host.homes(), &host.root, &row) else {
                            continue;
                        };
                        if found.is_empty() {
                            continue;
                        }
                        assert_eq!(id, ID, "{case}");
                        for path in found.files.iter().chain(&found.folders) {
                            assert!(
                                allowed
                                    .iter()
                                    .any(|root| path.parent() == Some(root.as_path())),
                                "{case}: {path:?}"
                            );
                            let name = path.file_name().unwrap().to_str().unwrap();
                            assert!(name.contains(ID), "{case}: {path:?}");
                        }
                        if role == Role::Main {
                            assert_eq!(runtime, Runtime::Omp, "{case}: the main's own transcripts");
                        }
                    }
                }
            }
        }
        // A worker name holds no dot, slash, backslash, colon or capital, so no path part it makes climbs or turns absolute.
        for name in [
            "..", ".", "a/b", "a\\b", "C:", "C:\\x", "/abs", "", ".hidden", "Web", "a b",
        ] {
            assert!(AgentName::parse(name).is_err(), "{name:?}");
        }

        let found = session_files_of(
            &host.homes(),
            &host.root,
            &row_of(Role::Reviewer, Runtime::Claude, None, ID),
        )
        .unwrap();
        remove_found(&found.files, &found.folders).unwrap();
        assert!(!own.exists() && !own.with_extension("").exists());
        assert!(
            stranger.is_file()
                && stranger
                    .with_extension("")
                    .join("subagents/a.jsonl")
                    .is_file()
        );
        host.outside_intact();
    }

    #[test]
    fn a_symlink_anywhere_between_the_claude_folder_and_a_session_file_is_refused() {
        let own_row = row_of(Role::Reviewer, Runtime::Claude, None, ID);
        type Plant = fn(&Host, &Path);
        let plants: [(&str, Plant); 4] = [
            ("the projects folder", |host, file| {
                let projects = host.claude.join("projects");
                let folder = file.parent().unwrap().file_name().unwrap().to_owned();
                std::fs::create_dir_all(host.outside.join(&folder)).unwrap();
                std::fs::write(
                    host.outside.join(&folder).join(format!("{ID}.jsonl")),
                    "keep",
                )
                .unwrap();
                std::fs::remove_dir_all(&projects).unwrap();
                std::os::unix::fs::symlink(&host.outside, &projects).unwrap();
            }),
            ("the project's folder", |host, file| {
                let folder = file.parent().unwrap();
                std::fs::remove_dir_all(folder).unwrap();
                std::os::unix::fs::symlink(&host.outside, folder).unwrap();
            }),
            ("the transcript", |host, file| {
                std::fs::remove_file(file).unwrap();
                std::os::unix::fs::symlink(host.outside.join(format!("{ID}.jsonl")), file).unwrap();
            }),
            ("the session's folder", |host, file| {
                let folder = file.with_extension("");
                std::fs::remove_dir_all(&folder).unwrap();
                std::os::unix::fs::symlink(host.outside.join(ID), &folder).unwrap();
            }),
        ];
        for (what, plant) in plants {
            let host = Host::new();
            let file = host.own_transcript(ID);
            plant(&host, &file);
            let refused = session_files_of(&host.homes(), &host.root, &own_row).unwrap_err();
            assert_eq!(refused.kind(), io::ErrorKind::InvalidInput, "{what}");
            // A native login's folder is checked the same way.
            let native = transcript_files(&mut Found::default(), &host.claude, &host.start(), ID)
                .unwrap_err();
            assert_eq!(native.kind(), io::ErrorKind::InvalidInput, "{what}");
            host.outside_intact();
        }

        // Without Claude Code's own folder, or for the main agent, nothing in it is listed.
        let host = Host::new();
        host.own_transcript(ID);
        let homes = SessionHomes {
            claude: None,
            ..host.homes()
        };
        assert!(
            session_files_of(&homes, &host.root, &own_row)
                .unwrap()
                .is_empty()
        );
        let main = row_of(Role::Main, Runtime::Claude, None, ID);
        assert!(
            session_files_of(&host.homes(), &host.root, &main)
                .unwrap()
                .is_empty()
        );
    }

    #[test]
    fn the_main_records_name_their_session_and_a_pending_start_names_none() {
        let dir = tempfile::tempdir().unwrap();
        std::fs::write(dir.path().join("main"), format!("{ID} studio abc\n")).unwrap();
        std::fs::write(dir.path().join("captain"), "pending 1234\n").unwrap();
        std::fs::write(dir.path().join("prompt.md"), "You are main.\n").unwrap();
        assert_eq!(
            recorded_sessions(dir.path()),
            HashSet::from([ID.to_owned()])
        );
        assert!(recorded_sessions(&dir.path().join("absent")).is_empty());
    }
}
