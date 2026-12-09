use std::path::Path;

use fold_core::events::types;
use fold_core::policy::{self, shared_file_path};
use fold_core::text::as_text;
use fold_core::{Actor, FoldError, NewEvent, codes};
use fold_vcs::diff::MAX_INLINE_BYTES;
use fold_vcs::nofollow::{NoFollowError, read_file, stat_file, write_file};
use fold_vcs::paths::RepoPath;
use fold_vcs::shared::{FileStamp, read_shared};
use serde_json::json;

use super::{WorkspaceError, WorkspaceService, blocking};
use crate::services::events::EventBuffer;

/// One exact replacement of a text in a shared file.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TextEdit {
    /// The text to replace; it occurs once in the file, as the earlier edits left it.
    pub old_text: String,
    pub new_text: String,
}

/// What a change of a shared file puts there: the whole new content, or replacements in the content the file has.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum SharedFileChange {
    Content(String),
    Edits(Vec<TextEdit>),
}

/// What [`WorkspaceService::change_shared_file`] did, never the content.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SharedFileChanged {
    /// The normalised path below the project folder.
    pub path: String,
    /// The size in bytes the file had; `None` for a new file.
    pub size_before: Option<u64>,
    pub size_after: u64,
    /// How many replacements were made; 0 for a whole new content.
    pub edits: usize,
}

impl WorkspaceService {
    /// Changes the shared file `path` of the project folder for the main agent or a human (`policy::can_change_shared_file`), which every workspace reads at once through its link. `path` must be a shared path or lie in a shared folder (`policy::shared_file_path`), and no component of it may be a symbolic link, which is never followed. It names an existing regular file, or a new file in a folder that exists inside a shared folder; no folder is made. The content is text of at most [`MAX_INLINE_BYTES`], so a change of either kind reads the same text a diff shows. Every file-system step goes through the no-follow handles of `fold_vcs::nofollow`, so a folder swapped for a link while the call runs is refused with `invalid_path` reason `link` and the write never leaves the project folder. The file is replaced atomically through a temporary file in its folder; a file that exists keeps its mode, and a new one gets the mode of any file fold makes (`0644` less the umask). `SharedFileChange::Edits` replace each `old_text` that occurs once, in order, in the file as the earlier edits left it, and refuse the change as a whole otherwise. `shared.file_changed` names the path and the actor after the write, and the file's size and time go into the project's tool windows, so the detection of a worker's changes never reports it. A failure of the event after the write leaves the new file and no event. Returns the sizes and the number of edits, never the content.
    pub async fn change_shared_file(
        &self,
        actor: &Actor,
        path: &str,
        change: SharedFileChange,
    ) -> Result<SharedFileChanged, WorkspaceError> {
        policy::can_change_shared_file(&self.starter(actor).await?).map_err(FoldError::from)?;
        check_shape(&change)?;
        let root = self.paths.root().to_path_buf();
        let fold_dir = self.paths.fold_dir();
        let requested = path.to_owned();
        let tool_windows = self.tool_windows.clone();
        let changed = blocking(move || {
            let shared =
                read_shared(&fold_dir).map_err(|error| io_error("read .fold/shared", &error))?;
            let names: Vec<String> = shared.iter().map(ToString::to_string).collect();
            let path = shared_file_path(&names, &requested).map_err(FoldError::from)?;
            let rel = RepoPath::parse(path.as_bytes()).map_err(FoldError::from)?;
            let before = locate(&root, &shared, &rel, &path)?;
            // Held until the file is noted, so no look at the shared files meets the temporary file or reads the new file unnoted.
            let mut writes = tool_windows.writes.exclusive();
            let (bytes, edits) = match change {
                SharedFileChange::Content(text) => (text.into_bytes(), 0),
                SharedFileChange::Edits(edits) => {
                    let Some(size) = before else {
                        return Err(missing_for_edit(&path));
                    };
                    let count = edits.len();
                    (apply_edits(&root, &rel, &path, size, &edits)?, count)
                }
            };
            ensure_fits(bytes.len() as u64)?;
            #[cfg(feature = "failpoints")]
            fail::fail_point!("shared_file_before_write");
            let stamp = write_file(&root, &rel, &bytes)
                .map_err(|error| walk_error(&path, "write", error))?;
            writes.wrote(
                &path,
                FileStamp {
                    size: stamp.size,
                    modified: stamp.modified,
                },
            );
            Ok(SharedFileChanged {
                path,
                size_before: before,
                size_after: bytes.len() as u64,
                edits,
            })
        })
        .await?;
        self.file_changed(actor, &changed.path).await?;
        tracing::info!(
            path = %changed.path,
            size_after = changed.size_after,
            edits = changed.edits,
            "a shared file was changed"
        );
        Ok(changed)
    }

    /// Appends `shared.file_changed` with the path and the actor, never the content, and publishes it once committed.
    async fn file_changed(&self, actor: &Actor, path: &str) -> Result<(), WorkspaceError> {
        let event = NewEvent::new(types::SHARED_FILE_CHANGED, actor.event_actor())
            .and_then(|event| {
                event.data(json!({"path": path, "actor": actor.event_actor().to_string()}))
            })
            .map_err(|error| FoldError::new(codes::INTERNAL_ERROR, error.to_string()))?;
        let now = self.clock.now();
        let mut buffer = EventBuffer::new();
        self.store
            .write(async |tx| -> Result<(), WorkspaceError> {
                buffer.append(tx, &event, now).await?;
                Ok(())
            })
            .await?;
        self.bus.publish(buffer);
        Ok(())
    }
}

/// The checks that need no file: a change is the whole content or at least one edit with a text to find, and the content is text within the inline limit.
fn check_shape(change: &SharedFileChange) -> Result<(), FoldError> {
    match change {
        SharedFileChange::Content(text) => {
            ensure_fits(text.len() as u64)?;
            if as_text(text.as_bytes()).is_none() {
                return Err(not_text("the content"));
            }
        }
        SharedFileChange::Edits(edits) => {
            if edits.is_empty() {
                return Err(refusal(
                    codes::INVALID_REQUEST,
                    "no_edits",
                    "edits is an empty list".to_owned(),
                    "give at least one edit, or give content instead",
                ));
            }
            if let Some(at) = edits.iter().position(|edit| edit.old_text.is_empty()) {
                return Err(refusal(
                    codes::INVALID_REQUEST,
                    "empty_old_text",
                    format!("edit {} has an empty old_text", at + 1),
                    "give the text to replace, which occurs once in the file, or give content instead",
                )
                .with_detail("index", json!(at)));
            }
        }
    }
    Ok(())
}

fn ensure_fits(size: u64) -> Result<(), FoldError> {
    if size > MAX_INLINE_BYTES as u64 {
        return Err(refusal(
            codes::INVALID_REQUEST,
            "too_large",
            format!(
                "the text is {size} bytes, and fold changes a shared file by at most {MAX_INLINE_BYTES} bytes"
            ),
            "change a smaller file; a person changes a larger one in the project folder, so the main agent asks the user",
        ));
    }
    Ok(())
}

fn not_text(what: &str) -> FoldError {
    refusal(
        codes::INVALID_REQUEST,
        "not_text",
        format!("{what} is not text: it holds a zero byte or is not UTF-8"),
        "change text files only; a person changes a binary file in the project folder, so the main agent asks the user",
    )
}

/// The size of the file at `path`, or `None` for a file that is not there yet and may be made. No component is a symbolic link, each folder above exists, and the target is a regular file; a new file lies strictly inside a shared folder.
fn locate(
    root: &Path,
    shared: &[RepoPath],
    rel: &RepoPath,
    path: &str,
) -> Result<Option<u64>, FoldError> {
    match stat_file(root, rel) {
        Ok(stamp) => Ok(Some(stamp.size)),
        Err(NoFollowError::MissingFile) => {
            let inside = shared
                .iter()
                .any(|name| path.starts_with(&format!("{name}/")));
            if inside {
                Ok(None)
            } else {
                Err(refusal(
                    codes::INVALID_PATH,
                    "missing",
                    format!(
                        "{path} does not exist and lies in no shared folder, so fold makes no file there"
                    ),
                    "name a file that exists, or a new file inside a shared folder",
                ))
            }
        }
        Err(error) => Err(walk_error(path, "read", error)),
    }
}

/// The refusal for a failure of a no-follow step on `path`; `action` names the step in an I/O error.
fn walk_error(path: &str, action: &str, error: NoFollowError) -> FoldError {
    match error {
        NoFollowError::Link => refusal(
            codes::INVALID_PATH,
            "link",
            format!("{path} or a folder above it is a symbolic link, which fold never follows"),
            "name the file the link leads to if it lies in a shared path; a person replaces a link in the project folder, so the main agent asks the user",
        ),
        NoFollowError::NotADirectory => refusal(
            codes::INVALID_PATH,
            "not_a_folder",
            format!("a part of {path} above the file is no folder"),
            "name a file in a folder that exists",
        ),
        NoFollowError::NotRegular => refusal(
            codes::INVALID_PATH,
            "not_a_file",
            format!("{path} is no regular file"),
            "name a regular file in the shared path",
        ),
        NoFollowError::MissingParent => missing_folder(path),
        NoFollowError::MissingFile => missing_for_edit(path),
        NoFollowError::TooLarge => refusal(
            codes::INVALID_REQUEST,
            "too_large",
            format!(
                "{path} is larger than {MAX_INLINE_BYTES} bytes, and fold changes a shared file by at most that"
            ),
            "change a smaller file; a person changes a larger one in the project folder, so the main agent asks the user",
        ),
        NoFollowError::Io(error) => io_error(&format!("{action} {path}"), &error),
    }
}

fn missing_for_edit(path: &str) -> FoldError {
    refusal(
        codes::INVALID_PATH,
        "missing",
        format!("{path} does not exist, so no edit can change it"),
        "give the whole content to make a new file in a shared folder, or edit a file that exists",
    )
}

fn missing_folder(path: &str) -> FoldError {
    refusal(
        codes::INVALID_PATH,
        "missing_folder",
        format!("a folder above {path} does not exist, and fold makes none"),
        "name a file in a folder that exists; a person makes a new folder in the project folder, so the main agent asks the user",
    )
}

/// The content of the text file `path` of `size` bytes with `edits` made in order, each once.
fn apply_edits(
    root: &Path,
    rel: &RepoPath,
    path: &str,
    size: u64,
    edits: &[TextEdit],
) -> Result<Vec<u8>, FoldError> {
    ensure_fits(size)?;
    let (bytes, _) = read_file(root, rel, MAX_INLINE_BYTES as u64)
        .map_err(|error| walk_error(path, "read", error))?;
    let mut text = as_text(&bytes).ok_or_else(|| not_text(path))?.to_owned();
    for (at, edit) in edits.iter().enumerate() {
        let Some(first) = text.find(&edit.old_text) else {
            return Err(refusal(
                codes::INVALID_REQUEST,
                "edit_not_found",
                format!("the old_text of edit {} does not occur in {path}", at + 1),
                "read the file in the project folder and give an old_text that occurs once",
            )
            .with_detail("index", json!(at)));
        };
        // The next start is one character on, so two matches that overlap count as two.
        let next = first + text[first..].chars().next().map_or(1, char::len_utf8);
        if text[next..].contains(&edit.old_text) {
            return Err(refusal(
                codes::INVALID_REQUEST,
                "edit_ambiguous",
                format!(
                    "the old_text of edit {} occurs more than once in {path}",
                    at + 1
                ),
                "give more text around old_text so it occurs once",
            )
            .with_detail("index", json!(at)));
        }
        text.replace_range(first..first + edit.old_text.len(), &edit.new_text);
        ensure_fits(text.len() as u64)?;
    }
    Ok(text.into_bytes())
}

fn refusal(
    code: &'static str,
    reason: &'static str,
    message: String,
    hint: &'static str,
) -> FoldError {
    FoldError::new(code, message)
        .with_details([("reason", json!(reason))])
        .with_hint(hint)
}

fn io_error(action: &str, error: &std::io::Error) -> FoldError {
    FoldError::new(
        codes::WORKSPACE_IO,
        format!("cannot {action}: {}", error.kind()),
    )
    .with_hint("check that the project folder is writable, then call change_shared_file again")
}
