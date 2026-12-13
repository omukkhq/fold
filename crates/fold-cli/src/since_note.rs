use std::ffi::OsString;
use std::io::{self, Read, Seek, SeekFrom, Write};
use std::os::unix::fs::OpenOptionsExt;
use std::path::Path;
use std::sync::atomic::{AtomicU64, Ordering};

use fold_core::layout::MAIN_SINCE_NOTE_FILE;
use fold_core::roles::{SinceNote, SinceNoteChange, since_note_text};
use fold_core::transcript::{claude_config_dir, user_messages};
use fold_core::{AgentName, EventActor, EventType, ProjectPaths, Timestamp, codes};
use fold_daemon::services::agents::claude::transcript_path;
use serde::Deserialize;
use serde_json::Value;

use crate::claude;

/// The most bytes of the previous main session's transcript that a session start reads, from its end: the user's messages after the note lie near the end, and a long transcript is never read whole.
pub(crate) const PREVIOUS_TRANSCRIPT_TAIL: u64 = 32 << 20;

/// The `since_note` of the daemon's session-start answer.
#[derive(Deserialize)]
struct Answer {
    note_at: Option<Timestamp>,
    changes: Vec<Change>,
    more: u64,
}

#[derive(Deserialize)]
struct Change {
    at: Timestamp,
    actor: EventActor,
    #[serde(rename = "type")]
    event_type: EventType,
    item: Option<String>,
    title: Option<String>,
}

/// The main session that the new session `id` of `agent` took the place of, by the hook input's `source`. After a `/clear`, or a compaction that goes on under a new id, the record still names the session before it, because the record moves only at the first prompt. A start of `fld claude` or `fld new` writes the new id into the record before `claude` runs, so it keeps the id it replaced in [`claude::take_replaced`]. A resume, a compaction under the same id and any other start have none.
pub(crate) fn previous_session(
    paths: &ProjectPaths,
    agent: &AgentName,
    id: &str,
    source: Option<&str>,
) -> Option<String> {
    let recorded = claude::recorded(paths, agent);
    match source {
        Some("clear" | "compact") => recorded.filter(|old| old != id),
        Some("startup") if recorded.as_deref() == Some(id) => {
            claude::take_replaced(paths, agent, id)
        }
        _ => None,
    }
}

/// Writes [`MAIN_SINCE_NOTE_FILE`] for the new main session of the project at `paths` from the daemon's session-start `answer` and the user's messages in the transcript of the session `previous`, and gives the line that points the session to it. Claude Code's folder comes from the environment `var`; a missing or unreadable transcript gives the changes alone. Without `since_note` in the answer nothing changes. With nothing after the note an old file is removed and there is no line. The error is a code alone, never the file's text: a write that fails removes the old file, so the session never reads an earlier session's text as its own.
pub(crate) fn write_since_note(
    paths: &ProjectPaths,
    previous: &str,
    answer: &Value,
    var: impl Fn(&str) -> Option<OsString>,
) -> Result<Option<String>, &'static str> {
    let Some(since) = answer.get("since_note") else {
        return Ok(None);
    };
    let since = Answer::deserialize(since).map_err(|_| codes::INTERNAL_ERROR)?;
    let messages = claude_config_dir(var)
        .map(|dir| paths.root().join(dir))
        .and_then(|dir| transcript_path(&dir, paths.root(), previous))
        .and_then(|path| transcript_tail(&path, PREVIOUS_TRANSCRIPT_TAIL))
        .map(|text| user_messages(&text, since.note_at))
        .unwrap_or_default();
    let changes: Vec<SinceNoteChange<'_>> = since
        .changes
        .iter()
        .map(|change| SinceNoteChange {
            at: change.at,
            actor: &change.actor,
            event_type: change.event_type,
            item: change.item.as_deref(),
            title: change.title.as_deref(),
        })
        .collect();
    let path = paths.root().join(MAIN_SINCE_NOTE_FILE);
    let Some(text) = since_note_text(&SinceNote {
        session: previous,
        note_at: since.note_at,
        changes: &changes,
        messages: &messages,
    }) else {
        return remove(&path).map(|()| None);
    };
    let file = match since.more {
        0 => text.file,
        1 => format!(
            "1 more fold change after the listed ones is not shown here.\n\n{}",
            text.file
        ),
        more => format!(
            "{more} more fold changes after the listed ones are not shown here.\n\n{}",
            text.file
        ),
    };
    if write_private(&path, file.as_bytes()).is_err() {
        let _ = remove(&path);
        return Err(codes::INTERNAL_ERROR);
    }
    Ok(Some(text.context_line))
}

/// Removes the entry at `path` without following it; a missing one is no error.
fn remove(path: &Path) -> Result<(), &'static str> {
    match std::fs::remove_file(path) {
        Ok(()) => Ok(()),
        Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(()),
        Err(_) => Err(codes::INTERNAL_ERROR),
    }
}

/// Replaces `path` with `bytes` in a file of mode 0600 (less the umask), so a reader sees the old file or the new one. The bytes go to a new file beside `path` that `create_new` makes, which never opens a link, and the rename replaces whatever entry is at `path`, a symbolic link too, without writing through it.
fn write_private(path: &Path, bytes: &[u8]) -> io::Result<()> {
    static TEMP: AtomicU64 = AtomicU64::new(0);
    let dir = path.parent().unwrap_or_else(|| Path::new("."));
    let name = path
        .file_name()
        .map(|name| name.to_string_lossy().into_owned())
        .unwrap_or_default();
    let temp = dir.join(format!(
        ".{name}.{}.{}.tmp",
        std::process::id(),
        TEMP.fetch_add(1, Ordering::Relaxed)
    ));
    let written = std::fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .mode(0o600)
        .open(&temp)
        .and_then(|mut file| {
            file.write_all(bytes)?;
            file.sync_all()
        })
        .and_then(|()| std::fs::rename(&temp, path))
        .and_then(|()| fold_vcs::platform::sync_dir(dir));
    if written.is_err() {
        let _ = std::fs::remove_file(&temp);
    }
    written
}

/// The text of the last `limit` bytes of the file at `path`, without the line that the cut starts inside; a byte sequence that is not UTF-8 becomes U+FFFD. `None` when the file cannot be read.
pub(crate) fn transcript_tail(path: &Path, limit: u64) -> Option<String> {
    let mut file = std::fs::File::open(path).ok()?;
    let length = file.metadata().ok()?.len();
    let start = length.saturating_sub(limit);
    // One byte more before the cut tells whether the cut falls at the start of a line.
    let from = start.saturating_sub(1);
    file.seek(SeekFrom::Start(from)).ok()?;
    let mut tail = Vec::new();
    file.take(length - from).read_to_end(&mut tail).ok()?;
    if start > 0 {
        let cut = tail
            .iter()
            .position(|&byte| byte == b'\n')
            .map_or(tail.len(), |end| end + 1);
        tail.drain(..cut);
    }
    Some(String::from_utf8_lossy(&tail).into_owned())
}

#[cfg(test)]
mod tests {
    use std::os::unix::fs::{PermissionsExt, symlink};
    use std::path::PathBuf;

    use serde_json::json;

    use super::*;

    const OLD: &str = "11111111-1111-4111-8111-111111111111";
    const NEW: &str = "22222222-2222-4222-8222-222222222222";
    /// 2026-12-12T10:00:00Z, the time of the note.
    const NOTE_AT: i64 = 1_797_069_600_000;

    struct Project {
        _dir: tempfile::TempDir,
        paths: ProjectPaths,
        claude: PathBuf,
    }

    impl Project {
        fn new() -> Self {
            let dir = tempfile::tempdir().unwrap();
            let root = std::fs::canonicalize(dir.path()).unwrap().join("app");
            std::fs::create_dir_all(root.join(".fold")).unwrap();
            let claude = dir.path().join("claude-home");
            Self {
                paths: ProjectPaths::new(&root),
                claude,
                _dir: dir,
            }
        }

        fn var(&self) -> impl Fn(&str) -> Option<OsString> + '_ {
            |name| (name == "CLAUDE_CONFIG_DIR").then(|| self.claude.clone().into_os_string())
        }

        fn transcript(&self, id: &str, lines: &[Value]) {
            let path = transcript_path(&self.claude, self.paths.root(), id).unwrap();
            std::fs::create_dir_all(path.parent().unwrap()).unwrap();
            let text: Vec<String> = lines.iter().map(Value::to_string).collect();
            std::fs::write(path, text.join("\n")).unwrap();
        }

        fn file(&self) -> PathBuf {
            self.paths.root().join(MAIN_SINCE_NOTE_FILE)
        }

        fn write(&self, answer: &Value) -> Result<Option<String>, &'static str> {
            write_since_note(&self.paths, OLD, answer, self.var())
        }
    }

    fn prompt(at: &str, text: &str) -> Value {
        json!({"type": "user", "timestamp": at, "message": {"content": text}})
    }

    fn answer(changes: Value, more: u64) -> Value {
        json!({"context": "fold project app", "since_note": {"note_at": NOTE_AT, "changes": changes, "more": more}})
    }

    fn one_change() -> Value {
        json!([{"at": NOTE_AT + 60_000, "actor": "main", "type": "task.created", "item": "T-12", "title": "Export the data"}])
    }

    #[test]
    fn the_file_holds_the_changes_and_the_users_messages_after_the_note() {
        let project = Project::new();
        project.transcript(
            OLD,
            &[
                prompt("2026-12-12T09:59:00Z", "Before the note."),
                prompt("2026-12-12T10:02:00Z", "Use CSV."),
                prompt(
                    "2026-12-12T10:03:00Z",
                    "<command-name>/clear</command-name>",
                ),
            ],
        );
        let line = project.write(&answer(one_change(), 0)).unwrap().unwrap();
        assert_eq!(
            line,
            format!(
                "fold: after this note, 1 fold change and 1 message of the user in session {OLD}. Read .fold/main-since-note.md before you act."
            )
        );
        let file = std::fs::read_to_string(project.file()).unwrap();
        assert!(file.starts_with("# After the hand-off note\n"), "{file}");
        assert!(
            file.contains("- 2026-12-12T10:01:00.000Z main task.created T-12 Export the data\n")
        );
        assert!(file.contains("> Use CSV.\n"));
        assert!(!file.contains("Before the note."));
        assert!(!file.contains("/clear"));
        assert!(!file.contains("not shown here"));
        let mode = std::fs::metadata(project.file())
            .unwrap()
            .permissions()
            .mode();
        assert_eq!(mode & 0o777, 0o600);
    }

    #[test]
    fn more_changes_than_the_answer_lists_show_as_a_count_at_the_start() {
        let project = Project::new();
        project.write(&answer(one_change(), 7)).unwrap().unwrap();
        let file = std::fs::read_to_string(project.file()).unwrap();
        assert!(file.starts_with(
            "7 more fold changes after the listed ones are not shown here.\n\n# After the hand-off note\n"
        ));
        project.write(&answer(one_change(), 1)).unwrap().unwrap();
        let file = std::fs::read_to_string(project.file()).unwrap();
        assert!(
            file.starts_with("1 more fold change after the listed ones is not shown here.\n\n")
        );
    }

    #[test]
    fn a_missing_transcript_gives_the_changes_only() {
        let project = Project::new();
        let line = project.write(&answer(one_change(), 0)).unwrap().unwrap();
        assert!(line.contains("1 fold change and 0 messages of the user"));
        let file = std::fs::read_to_string(project.file()).unwrap();
        assert!(file.ends_with("## Messages of the user (0)\n\nNone.\n"));
        // Without a Claude Code folder that fold can be sure of, the same.
        let unsure = write_since_note(&project.paths, OLD, &answer(one_change(), 0), |name| {
            (name == "CLAUDE_CONFIG_DIR").then(OsString::new)
        });
        assert!(unsure.unwrap().is_some());
    }

    #[test]
    fn nothing_after_the_note_removes_an_old_file_and_gives_no_line() {
        let project = Project::new();
        std::fs::write(project.file(), "an earlier session's text").unwrap();
        project.transcript(OLD, &[prompt("2026-12-12T09:59:00Z", "Before the note.")]);
        assert_eq!(project.write(&answer(json!([]), 0)), Ok(None));
        assert!(!project.file().exists());
        assert_eq!(
            project.write(&answer(json!([]), 0)),
            Ok(None),
            "no file to remove"
        );
    }

    #[test]
    fn an_answer_without_since_note_changes_nothing() {
        let project = Project::new();
        std::fs::write(project.file(), "kept").unwrap();
        assert_eq!(
            project.write(&json!({"context": "fold project app"})),
            Ok(None)
        );
        assert_eq!(std::fs::read_to_string(project.file()).unwrap(), "kept");
        assert_eq!(
            project.write(&json!({"context": "x", "since_note": {"note_at": "soon"}})),
            Err(codes::INTERNAL_ERROR)
        );
        assert_eq!(std::fs::read_to_string(project.file()).unwrap(), "kept");
    }

    #[test]
    fn a_link_at_the_files_path_is_replaced_and_its_target_never_changes() {
        let project = Project::new();
        let target = project.paths.root().join("target.md");
        std::fs::write(&target, "the target").unwrap();
        std::fs::set_permissions(&target, std::fs::Permissions::from_mode(0o644)).unwrap();
        symlink(&target, project.file()).unwrap();
        project.write(&answer(one_change(), 0)).unwrap().unwrap();
        assert_eq!(std::fs::read_to_string(&target).unwrap(), "the target");
        let meta = std::fs::symlink_metadata(project.file()).unwrap();
        assert!(meta.is_file());
        assert_eq!(meta.permissions().mode() & 0o777, 0o600);

        // Nothing after the note removes the link, never its target.
        std::fs::remove_file(project.file()).unwrap();
        symlink(&target, project.file()).unwrap();
        assert_eq!(project.write(&answer(json!([]), 0)), Ok(None));
        assert!(std::fs::symlink_metadata(project.file()).is_err());
        assert_eq!(std::fs::read_to_string(&target).unwrap(), "the target");
    }

    #[test]
    fn a_failed_write_removes_the_old_file_and_gives_a_code() {
        let project = Project::new();
        // A folder at the file's path cannot be replaced by a file.
        std::fs::create_dir_all(project.file().join("inner")).unwrap();
        assert_eq!(
            project.write(&answer(one_change(), 0)),
            Err(codes::INTERNAL_ERROR)
        );
        let left: Vec<_> = std::fs::read_dir(project.paths.fold_dir())
            .unwrap()
            .map(|entry| entry.unwrap().file_name())
            .collect();
        assert_eq!(
            left,
            [OsString::from("main-since-note.md")],
            "no temporary file"
        );
    }

    #[test]
    fn the_tail_starts_after_the_line_that_the_cut_falls_in() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("t.jsonl");
        std::fs::write(&path, "first line\nsecond é line\nthird").unwrap();
        assert_eq!(
            transcript_tail(&path, 1 << 20).as_deref(),
            Some("first line\nsecond é line\nthird")
        );
        // A cut inside the two bytes of `é` drops only that line.
        assert_eq!(transcript_tail(&path, 12).as_deref(), Some("third"));
        assert_eq!(
            transcript_tail(&path, 20).as_deref(),
            Some("second é line\nthird")
        );
        assert_eq!(transcript_tail(&path, 3).as_deref(), Some(""));
        assert_eq!(transcript_tail(&dir.path().join("missing"), 10), None);
    }

    #[test]
    fn the_previous_session_by_the_source_of_the_start() {
        let project = Project::new();
        let paths = &project.paths;
        let main = AgentName::parse("main").unwrap();
        let record = paths.main_session(&main);
        std::fs::create_dir_all(record.parent().unwrap()).unwrap();
        std::fs::write(&record, format!("{OLD}\n")).unwrap();
        let previous = |id: &str, source: &str| previous_session(paths, &main, id, Some(source));

        // `/clear`, or a compaction under a new id: the record still names the session before.
        assert_eq!(previous(NEW, "clear").as_deref(), Some(OLD));
        assert_eq!(previous(NEW, "compact").as_deref(), Some(OLD));
        // A compaction or a resume under the recorded id, and a resume of another session, have none.
        assert_eq!(previous(OLD, "compact"), None);
        assert_eq!(previous(OLD, "resume"), None);
        assert_eq!(previous(NEW, "resume"), None);
        // A start that `fld claude` or `fld new` did not record has none.
        assert_eq!(previous(NEW, "startup"), None);
        assert_eq!(previous_session(paths, &main, NEW, None), None);
    }
}
