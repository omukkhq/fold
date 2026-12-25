use std::ffi::OsStr;
use std::future::Future;
use std::io;
use std::os::unix::ffi::OsStrExt;
use std::path::{Path, PathBuf};
use std::pin::Pin;
use std::sync::Arc;
use std::time::Duration;

use fold_cli::daemon_client::{ClientConfig, ClientError, DaemonClient};
use fold_core::layout::{SKILLS_DIR, WS_DIR};
use fold_core::{FoldError, ProjectPaths, codes};
use fold_daemon::mcp::error::tool_error;
use fold_vcs::nofollow::{self, NoFollowError};
use fold_vcs::paths::RepoPath;
use hyper::Method;
use rmcp::model::{CallToolResult, ContentBlock};
use serde::Deserialize;
use serde::de::DeserializeOwned;
use serde_json::{Value, json};

use super::fold_tools::{DELIVERABLE, reply};
use crate::guard::{self, Operation, Request};

pub(super) const READ_FILE: &str = "read_file";
pub(super) const GLOB: &str = "glob";
pub(super) const GREP: &str = "grep";
pub(super) const WRITE_FILE: &str = "write_file";
pub(super) const EDIT_FILE: &str = "edit_file";

/// The most text one result holds. A character can take six bytes once the result is escaped into omp's input frame, so this keeps every result under [`DELIVERABLE`].
const TEXT: usize = DELIVERABLE / 8;
/// The largest file the tools read, edit or search.
const FILE_LIMIT: u64 = 8 << 20;
/// The lines `read_file` gives when the call names no limit.
const LINES: usize = 2000;
/// The characters of one line that `read_file` shows.
const LINE_CHARS: usize = 2000;
/// The characters of one matching line that `grep` shows.
const MATCH_CHARS: usize = 300;
/// The most paths `glob` lists.
const PATHS: usize = 1000;
/// The most lines `grep` gives.
const MATCHES: usize = 500;
/// The most entries one `glob` or `grep` walks, so a call on a large folder ends.
const VISITS: usize = 100_000;
/// The largest compiled regular expression `grep` accepts.
const REGEX_SIZE: usize = 1 << 20;
const ANSWER: Duration = Duration::from_secs(2);

const READ_HINT: &str = "read files in your own workspaces or in the project folder, or in the skill copies under .claude/skills of your start folder when you have one";
const WRITE_HINT: &str = "write only inside your own workspace under .fold/ws/";
const MAIN_WRITE_HINT: &str = "write only inside your main workspace under .fold/ws/; call open_main_workspace to open it or to find its path";

/// Posts the body of [`guard::checkout_answer`] to the daemon's edit route and gives its answer, or the error code when it has none.
pub(super) type Daemon =
    Arc<dyn Fn(Value) -> Pin<Box<dyn Future<Output = Result<Value, String>> + Send>> + Send + Sync>;

/// The daemon at `socket` as the review checkout check of the write tools sees it. It never starts a daemon: only the daemon that supervises the worker knows whose checkout it is.
pub(super) fn daemon(socket: PathBuf) -> Daemon {
    Arc::new(move |body| Box::pin(post(socket.clone(), guard::EDIT_ROUTE, body)))
}

/// The socket of the daemon that supervises the worker, as the daemon gave it in the adapter's environment.
pub(super) fn socket() -> Option<PathBuf> {
    let flag = std::env::var_os(crate::serve::SOCKET_ENV)
        .filter(|socket| !socket.is_empty())
        .map(PathBuf::from);
    crate::serve::socket_path(flag.as_deref(), &crate::serve::Dirs::from_env())
        .ok()
        .flatten()
}

/// Posts `body` to `route` of the running daemon at `socket` and gives its answer, or the error code when it has none.
pub(super) async fn post(socket: PathBuf, route: &str, body: Value) -> Result<Value, String> {
    let human = crate::fold_name::known(&crate::serve::Dirs::from_env())
        .ok()
        .map(|found| found.name);
    let client = DaemonClient::new(ClientConfig::running(socket), human);
    let response = tokio::time::timeout(ANSWER, client.request(Method::POST, route, Some(&body)))
        .await
        .map_err(|_| codes::DAEMON_UNREACHABLE.to_owned())?
        .map_err(|error| {
            match error {
                ClientError::HumanUnknown => codes::HUMAN_NAME_REQUIRED,
                ClientError::HumanInvalid => codes::INVALID_NAME,
                _ => codes::DAEMON_UNREACHABLE,
            }
            .to_owned()
        })?;
    if response.is_success() {
        return Ok(response.body);
    }
    Err(response
        .refusal()
        .code
        .unwrap_or_else(|| codes::INTERNAL_ERROR.to_owned()))
}

/// Whether `name` is one of the file tools.
pub(super) fn offers(name: &str) -> bool {
    [READ_FILE, GLOB, GREP, WRITE_FILE, EDIT_FILE].contains(&name)
}

/// The host tool definitions omp registers for the file tools.
pub(super) fn definitions() -> Vec<Value> {
    let path = |description: &str| json!({"type":"string", "description":description});
    [
        (
            READ_FILE,
            "Read a text file with line numbers. You can read your own workspaces, the project folder (fold main, read only) and the skill copies under .claude/skills in your start folder, never the rest of .fold/. A shared file that your workspace links to is read from the project folder.",
            json!({"type":"object", "properties":{
                "path":path("Absolute path of the file."),
                "offset":{"type":"integer", "minimum":1, "description":"First line to read, counted from 1."},
                "limit":{"type":"integer", "minimum":1, "description":"Most lines to read; 2000 when omitted."},
            }, "required":["path"], "additionalProperties":false}),
        ),
        (
            GLOB,
            "List the files whose absolute path matches a glob pattern, such as /path/of/workspace/src/**/*.rs. `*` stays inside one folder and `**` crosses folders. Files that .gitignore leaves out, symbolic links and .fold/ are not listed.",
            json!({"type":"object", "properties":{
                "pattern":path("Absolute glob pattern in a folder you can read."),
            }, "required":["pattern"], "additionalProperties":false}),
        ),
        (
            GREP,
            "Search file contents for a regular expression and give each matching line as path:line:text. Files that .gitignore leaves out, binary files, symbolic links and .fold/ are skipped.",
            json!({"type":"object", "properties":{
                "pattern":{"type":"string", "description":"Regular expression (Rust regex syntax)."},
                "path":path("Absolute path of a file or folder to search; your own workspaces when omitted, or the project folder when you have none."),
            }, "required":["pattern"], "additionalProperties":false}),
        ),
        (
            WRITE_FILE,
            "Write a whole text file, made or replaced, in one of your own workspaces. Missing folders above it are made.",
            json!({"type":"object", "properties":{
                "path":path("Absolute path of the file in your workspace."),
                "content":{"type":"string", "description":"The complete new content of the file."},
            }, "required":["path", "content"], "additionalProperties":false}),
        ),
        (
            EDIT_FILE,
            "Replace exact text in a text file of one of your own workspaces. `old` must occur exactly once unless replace_all is true.",
            json!({"type":"object", "properties":{
                "path":path("Absolute path of the file in your workspace."),
                "old":{"type":"string", "description":"The exact text to replace, with its whitespace."},
                "new":{"type":"string", "description":"The text to put in its place."},
                "replace_all":{"type":"boolean", "description":"Replace every occurrence of old; false when omitted."},
            }, "required":["path", "old", "new"], "additionalProperties":false}),
        ),
    ]
    .into_iter()
    .map(|(name, description, parameters)| {
        json!({"name":name, "label":name, "loadMode":"essential", "description":description, "parameters":parameters})
    })
    .collect()
}

/// The fixed folders of one worker's file tools. Each is kept as given and in its canonical form, so a path in either form finds its folder.
#[derive(Clone)]
struct Scope {
    /// The project folder, fold main.
    main: Vec<PathBuf>,
    /// The worker's start folder, which holds the copies of the role skills. Empty for the supervised main, which has no start folder and reads the skills in the project folder, as a Claude Code supervised main does.
    start: Vec<PathBuf>,
}

impl Scope {
    /// Blocking.
    fn new(main: &Path, start: Option<&Path>) -> Self {
        Self {
            main: forms(main),
            start: start.map(forms).unwrap_or_default(),
        }
    }

    fn main(&self) -> &Path {
        &self.main[0]
    }

    /// The step a refused write names: the main agent writes only in its main workspace, which `open_main_workspace` gives.
    fn write_hint(&self) -> &'static str {
        if self.start.is_empty() {
            MAIN_WRITE_HINT
        } else {
            WRITE_HINT
        }
    }
}

/// `path` and, when it differs, its canonical form. Blocking.
fn forms(path: &Path) -> Vec<PathBuf> {
    let mut forms = vec![path.to_path_buf()];
    if let Ok(canonical) = std::fs::canonicalize(path)
        && canonical != path
    {
        forms.push(canonical);
    }
    forms
}

/// The file tools of one omp worker. The worker's own workspaces come with each call, from the daemon, so a workspace the worker closed or newly created counts at once.
#[derive(Clone)]
pub(super) struct Files {
    scope: Scope,
    agent: String,
    daemon: Daemon,
}

impl Files {
    /// The tools of `agent` in the project folder `main`, whose start folder is `start`, `None` for the supervised main. Blocking.
    pub(super) fn new(main: &Path, start: Option<&Path>, agent: &str, daemon: Daemon) -> Self {
        Self {
            scope: Scope::new(main, start),
            agent: agent.to_owned(),
            daemon,
        }
    }

    /// The result of the file tool `name` for `args`, as an omp host tool result. `own` holds the absolute paths of the worker's own workspaces.
    pub(super) async fn call(&self, name: &str, args: Value, own: Vec<PathBuf>) -> Value {
        let (files, name) = (self.clone(), name.to_owned());
        let runtime = tokio::runtime::Handle::current();
        tokio::task::spawn_blocking(move || {
            let ask = |root: &Path, workspace: &str| {
                guard::checkout_answer(
                    root,
                    workspace,
                    &files.agent,
                    crate::shared_project::caller_uid(),
                    |body| runtime.block_on((files.daemon)(body.clone())),
                )
            };
            handle(&files.scope, &name, args, &own, ask)
        })
        .await
        .unwrap_or_else(|_| {
            reply(tool_error(
                &FoldError::new(codes::INTERNAL_ERROR, "the file tool stopped")
                    .with_hint("call the tool again"),
            ))
        })
    }
}

/// The result of one file tool call. `ask` gives the daemon's answer for a review checkout as [`guard::decide`] takes it. Blocking.
fn handle(
    scope: &Scope,
    name: &str,
    args: Value,
    own: &[PathBuf],
    ask: impl FnOnce(&Path, &str) -> Result<Option<String>, String>,
) -> Value {
    let own: Vec<Vec<PathBuf>> = own.iter().map(|ws| forms(ws)).collect();
    let result = match name {
        READ_FILE => arguments(args).and_then(|args| read(scope, &own, &args)),
        GLOB => arguments(args).and_then(|args| glob(scope, &own, &args)),
        GREP => arguments(args).and_then(|args| search(scope, &own, &args)),
        WRITE_FILE => arguments(args).and_then(|args| write(scope, &own, ask, &args)),
        EDIT_FILE => arguments(args).and_then(|args| edit(scope, &own, ask, &args)),
        _ => Err(FoldError::new(codes::INVALID_REQUEST, "no such file tool")
            .with_hint("use read_file, glob, grep, write_file or edit_file")),
    };
    reply(match result {
        Ok(text) => CallToolResult::success(vec![ContentBlock::text(text)]),
        Err(error) => tool_error(&error),
    })
}

fn arguments<T: DeserializeOwned>(args: Value) -> Result<T, FoldError> {
    serde_json::from_value(args).map_err(|_| {
        FoldError::new(codes::INVALID_REQUEST, "the arguments do not fit the tool")
            .with_hint("pass only the arguments in the tool's schema, with their types")
    })
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct ReadArgs {
    path: String,
    offset: Option<usize>,
    limit: Option<usize>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct GlobArgs {
    pattern: String,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct SearchArgs {
    pattern: String,
    path: Option<String>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct WriteArgs {
    path: String,
    content: String,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct EditArgs {
    path: String,
    old: String,
    new: String,
    #[serde(default)]
    replace_all: bool,
}

fn absolute(text: &str) -> Result<&Path, FoldError> {
    let path = Path::new(text);
    if path.is_absolute() {
        Ok(path)
    } else {
        Err(
            FoldError::new(codes::INVALID_PATH, format!("{text} is not an absolute path"))
                .with_hint("give the absolute path, such as the path of your workspace followed by the file's path in it"),
        )
    }
}

/// Which readable folder a path lies in.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Place {
    Own,
    Skills,
    Main,
}

/// A path inside a readable folder: the folder fold walks from without following a link, and the path below it, `None` for the folder itself.
struct Located {
    place: Place,
    root: PathBuf,
    rel: Option<RepoPath>,
}

impl Located {
    fn dir(&self) -> PathBuf {
        self.rel
            .as_ref()
            .map_or_else(|| self.root.clone(), |rel| self.root.join(os(rel)))
    }
}

fn os(path: &RepoPath) -> &Path {
    Path::new(OsStr::from_bytes(path.as_bytes()))
}

/// The readable folder that holds `path`, matched by its words, never by following a link: an own workspace, the skill copies of the start folder, or the project folder outside `.fold/`.
fn locate(scope: &Scope, own: &[Vec<PathBuf>], path: &Path) -> Result<Located, FoldError> {
    for form in own.iter().flatten() {
        if let Ok(rest) = path.strip_prefix(form) {
            return Ok(Located {
                place: Place::Own,
                root: form.clone(),
                rel: repo_path(rest, path)?,
            });
        }
    }
    for form in &scope.start {
        if let Ok(rest) = path.strip_prefix(form.join(SKILLS_DIR)) {
            return Ok(Located {
                place: Place::Skills,
                root: form.clone(),
                rel: repo_path(&Path::new(SKILLS_DIR).join(rest), path)?,
            });
        }
    }
    for form in &scope.main {
        if let Ok(rest) = path.strip_prefix(form) {
            return Ok(Located {
                place: Place::Main,
                root: form.clone(),
                rel: repo_path(rest, path)?,
            });
        }
    }
    Err(FoldError::new(
        codes::INVALID_PATH,
        format!("{} is outside the folders you can read", path.display()),
    )
    .with_hint(READ_HINT))
}

/// `rest` as a path below its folder; `None` when it is the folder itself. `.`, `..`, `.fold` and `.git` are refused at any depth, `.fold` and `.git` in any case, because a file system that ignores case, as macOS's does by default, opens `.fold` for `.FOLD`.
fn repo_path(rest: &Path, path: &Path) -> Result<Option<RepoPath>, FoldError> {
    if rest.as_os_str().is_empty() {
        return Ok(None);
    }
    if rest
        .iter()
        .any(|name| fold_vcs::paths::is_reserved_name(&name.as_bytes().to_ascii_lowercase()))
    {
        return Err(FoldError::new(
            codes::INVALID_PATH,
            format!(
                "{} is in fold's data or Git's metadata, which the file tools never read",
                path.display()
            ),
        )
        .with_hint(READ_HINT));
    }
    RepoPath::parse(rest.as_os_str().as_bytes())
        .map(Some)
        .map_err(|_| {
            FoldError::new(
                codes::INVALID_PATH,
                format!("{} is not a normalised path", path.display()),
            )
            .with_hint("give the path without `.` or `..` parts")
        })
}

fn link_refusal(path: &Path) -> FoldError {
    FoldError::new(
        codes::INVALID_PATH,
        format!(
            "{} goes through a symbolic link, and the file tools never follow one",
            path.display()
        ),
    )
    .with_hint("name the file by its real path inside your workspace or the project folder")
}

fn file_error(error: NoFollowError, path: &Path) -> FoldError {
    let shown = path.display();
    match error {
        NoFollowError::Link => link_refusal(path),
        NoFollowError::MissingFile | NoFollowError::MissingParent => {
            FoldError::new(codes::NOT_FOUND, format!("no file is at {shown}"))
                .with_hint("call glob to find the file")
        }
        NoFollowError::NotADirectory => FoldError::new(
            codes::INVALID_PATH,
            format!("a part of {shown} above the file is not a folder"),
        )
        .with_hint("call glob to find the file"),
        NoFollowError::NotRegular => FoldError::new(
            codes::INVALID_PATH,
            format!("{shown} is not a regular file"),
        )
        .with_hint("call glob with a pattern to list a folder"),
        NoFollowError::TooLarge => FoldError::new(
            codes::INVALID_REQUEST,
            format!("{shown} is larger than {FILE_LIMIT} bytes"),
        )
        .with_hint("call grep to find the lines you need"),
        NoFollowError::Io(error) => FoldError::new(
            codes::WORKSPACE_IO,
            format!("{shown} could not be used: {}", error.kind()),
        )
        .with_hint("call the tool again"),
    }
}

fn binary(path: &Path) -> FoldError {
    FoldError::new(
        codes::INVALID_REQUEST,
        format!("{} is not a text file", path.display()),
    )
    .with_hint("the file tools read and edit UTF-8 text only")
}

fn read(scope: &Scope, own: &[Vec<PathBuf>], args: &ReadArgs) -> Result<String, FoldError> {
    let path = absolute(&args.path)?;
    let located = locate(scope, own, path)?;
    let Some(rel) = &located.rel else {
        return Err(file_error(NoFollowError::NotRegular, path));
    };
    let bytes = match nofollow::read_file(&located.root, rel, FILE_LIMIT) {
        Ok((bytes, _)) => bytes,
        Err(NoFollowError::Link) if located.place == Place::Own => {
            shared_read(scope, &located.root, rel)
                .ok_or_else(|| link_refusal(path))?
                .map_err(|error| file_error(error, path))?
        }
        Err(error) => return Err(file_error(error, path)),
    };
    numbered(path, &bytes, args.offset, args.limit)
}

/// The content of `rel` in the project folder when the workspace `ws` reaches it through the link fold made for a recorded shared path: a link at that shared path whose target is the same path in the project folder. `None` for every other link, which stays refused.
fn shared_read(scope: &Scope, ws: &Path, rel: &RepoPath) -> Option<Result<Vec<u8>, NoFollowError>> {
    let shared = fold_vcs::shared::read_shared(&ProjectPaths::new(scope.main()).fold_dir()).ok()?;
    let link = shared.iter().find(|shared| rel.is_at_or_below(shared))?;
    let target = std::fs::read_link(ws.join(os(link))).ok()?;
    scope
        .main
        .iter()
        .any(|main| target == main.join(os(link)))
        .then(|| nofollow::read_file(scope.main(), rel, FILE_LIMIT).map(|(bytes, _)| bytes))
}

/// The lines of the text file `path` from line `offset`, numbered from 1.
fn numbered(
    path: &Path,
    bytes: &[u8],
    offset: Option<usize>,
    limit: Option<usize>,
) -> Result<String, FoldError> {
    if bytes.contains(&0) {
        return Err(binary(path));
    }
    let text = std::str::from_utf8(bytes).map_err(|_| binary(path))?;
    if text.is_empty() {
        return Ok(format!("{} is empty", path.display()));
    }
    let lines: Vec<&str> = text.lines().collect();
    let total = lines.len();
    let first = offset.unwrap_or(1).max(1);
    if first > total {
        return Err(FoldError::new(
            codes::INVALID_REQUEST,
            format!("{} has {total} lines", path.display()),
        )
        .with_hint(format!("pass an offset of at most {total}")));
    }
    let mut out = String::new();
    let mut last = first - 1;
    for (index, line) in lines
        .iter()
        .enumerate()
        .skip(first - 1)
        .take(limit.unwrap_or(LINES).max(1))
    {
        let entry = format!("{:>6}\t{}\n", index + 1, clip(line, LINE_CHARS));
        if out.len() + entry.len() > TEXT {
            break;
        }
        out.push_str(&entry);
        last = index + 1;
    }
    if last < total {
        out.push_str(&format!(
            "[lines {first}-{last} of {total}; call read_file with offset {} for more]",
            last + 1
        ));
    }
    Ok(out)
}

/// `line` cut to its first `chars` characters.
fn clip(line: &str, chars: usize) -> String {
    match line.char_indices().nth(chars) {
        Some((at, _)) => format!("{} [line cut]", &line[..at]),
        None => line.to_owned(),
    }
}

/// Lines of a listing, up to a count and [`TEXT`].
struct Listing {
    text: String,
    count: usize,
    cap: usize,
    full: bool,
}

impl Listing {
    fn new(cap: usize) -> Self {
        Self {
            text: String::new(),
            count: 0,
            cap,
            full: false,
        }
    }

    /// Adds `line`; false once the listing is full, so the walk stops.
    fn push(&mut self, line: &str) -> bool {
        if self.count >= self.cap || self.text.len() + line.len() + 1 > TEXT {
            self.full = true;
            return false;
        }
        self.text.push_str(line);
        self.text.push('\n');
        self.count += 1;
        true
    }
}

/// Checks that each folder from the root of `located` down to its path is a real folder, never a link, and gives what is at the path: `true` for a folder, `false` for a regular file.
fn real_path(located: &Located, path: &Path) -> Result<bool, FoldError> {
    let mut at = located.root.clone();
    let names: Vec<&[u8]> = located
        .rel
        .as_ref()
        .map(|rel| rel.components().collect())
        .unwrap_or_default();
    let mut dir = true;
    for (index, name) in names.iter().enumerate() {
        at.push(OsStr::from_bytes(name));
        let meta = std::fs::symlink_metadata(&at).map_err(|error| {
            if error.kind() == io::ErrorKind::NotFound {
                file_error(NoFollowError::MissingFile, path)
            } else {
                file_error(NoFollowError::Io(error), path)
            }
        })?;
        if meta.file_type().is_symlink() {
            return Err(link_refusal(path));
        }
        dir = meta.is_dir();
        if !dir && (index + 1 < names.len() || !meta.is_file()) {
            return Err(file_error(NoFollowError::NotRegular, path));
        }
    }
    Ok(dir)
}

/// Walks the regular files below `dir` in name order, without following a link and without entering `.fold`, `.git` or a folder that .gitignore leaves out, and gives each file's path below `dir` to `visit` until it returns false. True when the walk stopped early.
fn walk(dir: &Path, mut visit: impl FnMut(&Path) -> bool) -> bool {
    let walker = ignore::WalkBuilder::new(dir)
        .hidden(false)
        .parents(false)
        .follow_links(false)
        .git_global(false)
        .git_exclude(false)
        .require_git(false)
        .sort_by_file_name(Ord::cmp)
        .filter_entry(|entry| {
            entry.depth() == 0 || RepoPath::parse(entry.file_name().as_bytes()).is_ok()
        })
        .build();
    for (visits, entry) in walker.enumerate() {
        if visits >= VISITS {
            return true;
        }
        let Ok(entry) = entry else { continue };
        if !entry.file_type().is_some_and(|kind| kind.is_file()) {
            continue;
        }
        let Ok(rel) = entry.path().strip_prefix(dir) else {
            continue;
        };
        if !visit(rel) {
            return true;
        }
    }
    false
}

fn glob(scope: &Scope, own: &[Vec<PathBuf>], args: &GlobArgs) -> Result<String, FoldError> {
    let pattern = absolute(&args.pattern)?;
    let names: Vec<&OsStr> = pattern.iter().collect();
    let literal = names
        .iter()
        .position(|name| name.as_bytes().iter().any(|byte| b"*?[{".contains(byte)))
        .unwrap_or(names.len() - 1);
    let base: PathBuf = names[..literal].iter().collect();
    let rest: PathBuf = names[literal..].iter().collect();
    let invalid = || {
        FoldError::new(
            codes::INVALID_REQUEST,
            format!("{} is not a valid glob pattern", args.pattern),
        )
        .with_hint("use * within a folder, ** across folders, ? and [...] in a name")
    };
    let matcher = globset::GlobBuilder::new(rest.to_str().ok_or_else(invalid)?)
        .literal_separator(true)
        .build()
        .map_err(|_| invalid())?
        .compile_matcher();
    let located = locate(scope, own, &base)?;
    if !real_path(&located, &base)? {
        return Err(FoldError::new(
            codes::INVALID_PATH,
            format!("{} is not a folder", base.display()),
        )
        .with_hint("start the pattern with a folder you can read"));
    }
    let mut listing = Listing::new(PATHS);
    let mut found = Vec::new();
    let stopped = walk(&located.dir(), |rel| {
        if matcher.is_match(rel) {
            found.push(base.join(rel));
        }
        found.len() <= PATHS
    });
    for path in &found {
        if !listing.push(&path.display().to_string()) {
            break;
        }
    }
    if listing.count == 0 {
        return Ok(format!("no file matches {}", args.pattern));
    }
    if stopped || listing.full {
        listing.text.push_str(&format!(
            "[the first {} paths; narrow the pattern for the rest]",
            listing.count
        ));
    }
    Ok(listing.text)
}

fn search(scope: &Scope, own: &[Vec<PathBuf>], args: &SearchArgs) -> Result<String, FoldError> {
    let regex = regex::RegexBuilder::new(&args.pattern)
        .size_limit(REGEX_SIZE)
        .build()
        .map_err(|_| {
            FoldError::new(
                codes::INVALID_REQUEST,
                "the pattern is not a valid regular expression",
            )
            .with_hint("use Rust regex syntax, and escape ( ) [ ] { } . * + ? | ^ $ \\ to match them as text")
        })?;
    let bases: Vec<PathBuf> = match &args.path {
        Some(path) => vec![absolute(path)?.to_path_buf()],
        None if own.is_empty() => vec![scope.main().to_path_buf()],
        None => own.iter().map(|forms| forms[0].clone()).collect(),
    };
    let mut listing = Listing::new(MATCHES);
    let mut stopped = false;
    for base in &bases {
        let located = locate(scope, own, base)?;
        let mut file = |rel: Option<&RepoPath>, shown: &Path| -> bool {
            let Some(rel) = rel else { return true };
            let Ok((bytes, _)) = nofollow::read_file(&located.root, rel, FILE_LIMIT) else {
                return true;
            };
            let Ok(text) = std::str::from_utf8(&bytes) else {
                return true;
            };
            if text.contains('\0') {
                return true;
            }
            text.lines().enumerate().all(|(index, line)| {
                !regex.is_match(line)
                    || listing.push(&format!(
                        "{}:{}:{}",
                        shown.display(),
                        index + 1,
                        clip(line, MATCH_CHARS)
                    ))
            })
        };
        if real_path(&located, base)? {
            stopped |= walk(&located.dir(), |below| {
                let rel = RepoPath::parse(
                    located
                        .rel
                        .as_ref()
                        .map_or_else(|| below.to_path_buf(), |rel| os(rel).join(below))
                        .as_os_str()
                        .as_bytes(),
                );
                rel.is_err() || file(rel.ok().as_ref(), &base.join(below))
            });
        } else {
            stopped |= !file(located.rel.as_ref(), base);
        }
        if stopped {
            break;
        }
    }
    if listing.count == 0 {
        return Ok(format!("no line matches {}", args.pattern));
    }
    if stopped || listing.full {
        listing.text.push_str(&format!(
            "[the first {} matches; narrow the pattern or the path for the rest]",
            listing.count
        ));
    }
    Ok(listing.text)
}

/// The folder and the path below it where the worker may write `text`. The guard that the Claude Code hook runs decides first, so a refused write gets the same reason in both runtimes; the supervised main has no start folder, so the guard judges it as the main agent, as the hook of a Claude Code supervised main does. The guard leaves the workspaces of other agents and every path outside the project to others, so a write it allows still has to land in one of the worker's own workspaces, or in the review checkout the daemon just confirmed is the worker's.
fn writable(
    scope: &Scope,
    own: &[Vec<PathBuf>],
    ask: impl FnOnce(&Path, &str) -> Result<Option<String>, String>,
    text: &str,
) -> Result<(PathBuf, RepoPath), FoldError> {
    let path = absolute(text)?;
    let mut checkout = None;
    let request = Request {
        cwd: scope.main(),
        start: scope.start.first().map(PathBuf::as_path),
        operation: Operation::Write(path),
    };
    let refusal = guard::decide(&request, |root, workspace| {
        let answer = ask(root, workspace);
        if matches!(answer, Ok(None)) {
            checkout = Some((root.join(workspace), workspace.to_owned()));
        }
        answer
    });
    if let Some(reason) = refusal {
        return Err(FoldError::new(codes::FILE_NOT_EDITABLE, reason).with_hint(scope.write_hint()));
    }
    // The guard names the checkout below the canonical project folder, and the path can name it below the project folder as given.
    let roots = own
        .iter()
        .flatten()
        .cloned()
        .chain(checkout.into_iter().flat_map(|(checkout, workspace)| {
            scope
                .main
                .iter()
                .map(move |main| main.join(&workspace))
                .chain(forms(&checkout))
                .collect::<Vec<_>>()
        }));
    for root in roots {
        if let Ok(rest) = path.strip_prefix(&root) {
            return match repo_path(rest, path)? {
                Some(rel) => Ok((root, rel)),
                None => Err(file_error(NoFollowError::NotRegular, path)),
            };
        }
    }
    let other = scope.main.iter().any(|main| {
        path.strip_prefix(main.join(WS_DIR))
            .is_ok_and(|rest| rest.components().count() >= 2)
    });
    Err(FoldError::new(
        codes::NOT_WORKSPACE_OWNER,
        if other {
            format!(
                "{} is in another task's workspace; only its own worker changes it",
                path.display()
            )
        } else {
            format!("{} is outside your workspaces", path.display())
        },
    )
    .with_hint(scope.write_hint()))
}

/// Makes the missing folders above `rel` below `root`, refusing a link or a file where a folder belongs.
fn make_parents(root: &Path, rel: &RepoPath, path: &Path) -> Result<(), FoldError> {
    let names: Vec<&[u8]> = rel.components().collect();
    let mut at = root.to_path_buf();
    for name in &names[..names.len() - 1] {
        at.push(OsStr::from_bytes(name));
        match std::fs::symlink_metadata(&at) {
            Ok(meta) if meta.is_dir() => {}
            Ok(meta) if meta.file_type().is_symlink() => return Err(link_refusal(path)),
            Ok(_) => return Err(file_error(NoFollowError::NotADirectory, path)),
            Err(error) if error.kind() == io::ErrorKind::NotFound => {
                std::fs::create_dir(&at)
                    .map_err(|error| file_error(NoFollowError::Io(error), path))?;
            }
            Err(error) => return Err(file_error(NoFollowError::Io(error), path)),
        }
    }
    Ok(())
}

fn write(
    scope: &Scope,
    own: &[Vec<PathBuf>],
    ask: impl FnOnce(&Path, &str) -> Result<Option<String>, String>,
    args: &WriteArgs,
) -> Result<String, FoldError> {
    let (root, rel) = writable(scope, own, ask, &args.path)?;
    let path = Path::new(&args.path);
    make_parents(&root, &rel, path)?;
    nofollow::write_file(&root, &rel, args.content.as_bytes())
        .map_err(|error| file_error(error, path))?;
    Ok(format!(
        "wrote {} bytes to {}",
        args.content.len(),
        path.display()
    ))
}

fn edit(
    scope: &Scope,
    own: &[Vec<PathBuf>],
    ask: impl FnOnce(&Path, &str) -> Result<Option<String>, String>,
    args: &EditArgs,
) -> Result<String, FoldError> {
    if args.old.is_empty() || args.old == args.new {
        return Err(FoldError::new(
            codes::INVALID_REQUEST,
            "old must be text of the file, and new must differ from it",
        )
        .with_hint("call write_file to make a new file"));
    }
    let (root, rel) = writable(scope, own, ask, &args.path)?;
    let path = Path::new(&args.path);
    let (bytes, _) =
        nofollow::read_file(&root, &rel, FILE_LIMIT).map_err(|error| file_error(error, path))?;
    let text = String::from_utf8(bytes).map_err(|_| binary(path))?;
    let count = text.matches(args.old.as_str()).count();
    if count == 0 {
        return Err(FoldError::new(
            codes::INVALID_REQUEST,
            format!("old does not occur in {}", path.display()),
        )
        .with_hint("call read_file and copy the exact text, with its whitespace"));
    }
    if count > 1 && !args.replace_all {
        return Err(FoldError::new(
            codes::INVALID_REQUEST,
            format!("old occurs {count} times in {}", path.display()),
        )
        .with_hint("add surrounding lines to old so it occurs once, or set replace_all"));
    }
    let edited = if args.replace_all {
        text.replace(&args.old, &args.new)
    } else {
        text.replacen(&args.old, &args.new, 1)
    };
    nofollow::write_file(&root, &rel, edited.as_bytes())
        .map_err(|error| file_error(error, path))?;
    Ok(format!(
        "replaced {count} occurrence{} in {}",
        if count == 1 { "" } else { "s" },
        path.display()
    ))
}

#[cfg(test)]
mod tests {
    use std::os::unix::fs::symlink;

    use super::*;

    /// A project with the own workspace `t-1`, another task's workspace `t-2`, a review and a batch checkout, a start folder with a skill copy, and fold data.
    struct Fixture {
        dir: tempfile::TempDir,
        main: PathBuf,
        start: PathBuf,
        ws: PathBuf,
    }

    impl Fixture {
        fn new() -> Self {
            let dir = tempfile::tempdir().unwrap();
            let main = dir.path().canonicalize().unwrap().join("app");
            let ws = main.join(".fold/ws/t-1");
            let start = main.join(".fold/workers/web/start");
            for folder in [
                ws.join("src"),
                main.join(".fold/ws/t-2"),
                main.join(".fold/ws/review-p-1"),
                main.join(".fold/ws/review-rb-2"),
                main.join("src"),
                main.join("design"),
                start.join(".claude/skills/fold-task-worker"),
            ] {
                std::fs::create_dir_all(folder).unwrap();
            }
            std::fs::write(main.join(".fold/fold.db"), "").unwrap();
            std::fs::write(main.join(".fold/config.toml"), "secret = 1\n").unwrap();
            std::fs::write(main.join("README.md"), "main readme\n").unwrap();
            std::fs::write(main.join("src/lib.rs"), "pub fn main_fn() {}\n").unwrap();
            std::fs::write(main.join("design/home.pen"), "pen\n").unwrap();
            std::fs::write(main.join(".fold/shared"), "design\n").unwrap();
            std::fs::write(ws.join("src/lib.rs"), "fn one() {}\nfn two() {}\n").unwrap();
            std::fs::write(main.join(".fold/ws/t-2/a.rs"), "other\n").unwrap();
            std::fs::write(
                start.join(".claude/skills/fold-task-worker/SKILL.md"),
                "skill body\n",
            )
            .unwrap();
            std::fs::write(start.join(".claude/settings.local.json"), "{}").unwrap();
            Self {
                dir,
                main,
                start,
                ws,
            }
        }

        fn scope(&self) -> Scope {
            Scope::new(&self.main, Some(&self.start))
        }

        fn call(&self, name: &str, args: Value) -> Value {
            handle(
                &self.scope(),
                name,
                args,
                std::slice::from_ref(&self.ws),
                no_daemon,
            )
        }

        fn path(&self, rel: &str) -> String {
            self.main.join(rel).display().to_string()
        }
    }

    fn no_daemon(_: &Path, _: &str) -> Result<Option<String>, String> {
        Err(codes::DAEMON_UNREACHABLE.to_owned())
    }

    fn text(result: &Value) -> String {
        assert_eq!(result["isError"], false, "{result}");
        result["content"][0]["text"].as_str().unwrap().to_owned()
    }

    fn error(result: &Value) -> Value {
        assert_eq!(result["isError"], true, "{result}");
        let body: Value =
            serde_json::from_str(result["content"][0]["text"].as_str().unwrap()).unwrap();
        body["error"].clone()
    }

    #[test]
    fn reads_a_workspace_main_a_skill_copy_and_a_shared_file() {
        let fixture = Fixture::new();
        let read = |rel: &str| fixture.call(READ_FILE, json!({"path": fixture.path(rel)}));
        assert_eq!(
            text(&read(".fold/ws/t-1/src/lib.rs")),
            "     1\tfn one() {}\n     2\tfn two() {}\n"
        );
        assert!(text(&read("src/lib.rs")).contains("main_fn"));
        assert!(
            text(&read(
                ".fold/workers/web/start/.claude/skills/fold-task-worker/SKILL.md"
            ))
            .contains("skill body")
        );
        // A shared folder's link, as fold makes it, reads the project folder's copy.
        symlink(fixture.main.join("design"), fixture.ws.join("design")).unwrap();
        assert!(text(&read(".fold/ws/t-1/design/home.pen")).contains("pen"));

        let paged = fixture.call(
            READ_FILE,
            json!({"path": fixture.path(".fold/ws/t-1/src/lib.rs"), "offset": 2, "limit": 1}),
        );
        assert_eq!(text(&paged), "     2\tfn two() {}\n");
        let paged = fixture.call(
            READ_FILE,
            json!({"path": fixture.path(".fold/ws/t-1/src/lib.rs"), "limit": 1}),
        );
        assert!(text(&paged).ends_with("call read_file with offset 2 for more]"));
    }

    #[test]
    fn fold_data_another_workspace_and_a_foreign_link_are_not_read() {
        let fixture = Fixture::new();
        let read = |path: String| fixture.call(READ_FILE, json!({"path": path}));
        for rel in [
            ".fold/config.toml",
            ".fold/ws/t-2/a.rs",
            ".fold/workers/web/start/.claude/settings.local.json",
            ".fold/ws/t-1/../../config.toml",
        ] {
            assert_eq!(
                error(&read(fixture.path(rel)))["code"],
                codes::INVALID_PATH,
                "{rel}"
            );
        }
        for rel in [
            ".fold/config.toml",
            ".FOLD/config.toml",
            ".fold/ws/t-1/.Git/config",
        ] {
            assert!(
                error(&read(fixture.path(rel)))["message"]
                    .as_str()
                    .unwrap()
                    .contains("fold's data"),
                "{rel}"
            );
        }
        assert_eq!(
            error(&read("relative/path".to_owned()))["code"],
            codes::INVALID_PATH
        );
        assert_eq!(
            error(&read("/etc/hostname".to_owned()))["code"],
            codes::INVALID_PATH
        );
        // A link that is no recorded shared path is refused, even into the readable project folder.
        symlink(fixture.main.join("src"), fixture.ws.join("escape")).unwrap();
        let refused = error(&read(fixture.path(".fold/ws/t-1/escape/lib.rs")));
        assert!(
            refused["message"]
                .as_str()
                .unwrap()
                .contains("symbolic link"),
            "{refused}"
        );
    }

    #[test]
    fn glob_and_search_list_a_workspace_and_main_without_fold_data() {
        let fixture = Fixture::new();
        let listed = text(&fixture.call(
            GLOB,
            json!({"pattern": fixture.path(".fold/ws/t-1/**/*.rs")}),
        ));
        assert_eq!(
            listed,
            format!("{}\n", fixture.path(".fold/ws/t-1/src/lib.rs"))
        );
        let listed = text(&fixture.call(GLOB, json!({"pattern": fixture.path("**/*")})));
        assert!(listed.contains(&fixture.path("src/lib.rs")), "{listed}");
        assert!(listed.contains(&fixture.path("README.md")), "{listed}");
        assert!(!listed.contains(".fold"), "{listed}");
        assert_eq!(
            error(&fixture.call(GLOB, json!({"pattern": fixture.path(".fold/*")})))["code"],
            codes::INVALID_PATH
        );

        let found = text(&fixture.call(GREP, json!({"pattern": "fn t\\w+"})));
        assert_eq!(
            found,
            format!(
                "{}:2:fn two() {{}}\n",
                fixture.path(".fold/ws/t-1/src/lib.rs")
            )
        );
        let found = text(&fixture.call(
            GREP,
            json!({"pattern": "secret|main_fn|other", "path": fixture.path("")}),
        ));
        assert_eq!(
            found,
            format!("{}:1:pub fn main_fn() {{}}\n", fixture.path("src/lib.rs"))
        );
        let file = text(&fixture.call(
            GREP,
            json!({"pattern": "one", "path": fixture.path(".fold/ws/t-1/src/lib.rs")}),
        ));
        assert!(file.ends_with(":1:fn one() {}\n"), "{file}");
        assert_eq!(
            error(&fixture.call(GREP, json!({"pattern": "("})))["code"],
            codes::INVALID_REQUEST
        );
    }

    #[test]
    fn writes_and_edits_in_the_own_workspace() {
        let fixture = Fixture::new();
        let file = fixture.path(".fold/ws/t-1/new/deep/file.rs");
        text(&fixture.call(WRITE_FILE, json!({"path": file, "content": "a b a\n"})));
        assert_eq!(std::fs::read_to_string(&file).unwrap(), "a b a\n");

        text(&fixture.call(EDIT_FILE, json!({"path": file, "old": "b", "new": "c"})));
        assert_eq!(std::fs::read_to_string(&file).unwrap(), "a c a\n");
        let many = error(&fixture.call(EDIT_FILE, json!({"path": file, "old": "a", "new": "x"})));
        assert_eq!(many["code"], codes::INVALID_REQUEST);
        assert!(
            many["message"].as_str().unwrap().contains("2 times"),
            "{many}"
        );
        let missing =
            error(&fixture.call(EDIT_FILE, json!({"path": file, "old": "zzz", "new": "x"})));
        assert!(
            missing["message"]
                .as_str()
                .unwrap()
                .contains("does not occur"),
            "{missing}"
        );
        text(&fixture.call(
            EDIT_FILE,
            json!({"path": file, "old": "a", "new": "x", "replace_all": true}),
        ));
        assert_eq!(std::fs::read_to_string(&file).unwrap(), "x c x\n");
    }

    #[test]
    fn a_write_outside_the_own_workspace_is_refused() {
        let fixture = Fixture::new();
        let write = |path: String| fixture.call(WRITE_FILE, json!({"path": path, "content": "x"}));
        // Main gets the reason the Claude Code hook gives.
        let into_main = fixture.path("src/lib.rs");
        let refused = error(&write(into_main.clone()));
        let request = Request {
            cwd: &fixture.main,
            start: Some(&fixture.start),
            operation: Operation::Write(Path::new(&into_main)),
        };
        assert_eq!(refused["code"], codes::FILE_NOT_EDITABLE);
        assert_eq!(
            refused["message"].as_str(),
            guard::decide(&request, no_daemon).as_deref()
        );
        let other = error(&write(fixture.path(".fold/ws/t-2/a.rs")));
        assert_eq!(other["code"], codes::NOT_WORKSPACE_OWNER);
        assert!(
            other["message"]
                .as_str()
                .unwrap()
                .contains("another task's workspace")
        );
        let batch = error(&write(fixture.path(".fold/ws/review-rb-2/a.rs")));
        assert!(
            batch["message"]
                .as_str()
                .unwrap()
                .contains("batch checkout"),
            "{batch}"
        );
        // The daemon cannot confirm the review checkout, so it is not written either.
        assert_eq!(
            error(&write(fixture.path(".fold/ws/review-p-1/a.rs")))["code"],
            codes::FILE_NOT_EDITABLE
        );
        assert_eq!(
            error(&write(fixture.path(".fold/ws/t-1/../../../src/lib.rs")))["code"],
            codes::FILE_NOT_EDITABLE
        );
        assert_eq!(
            error(&write(
                fixture.dir.path().join("elsewhere").display().to_string()
            ))["code"],
            codes::NOT_WORKSPACE_OWNER
        );
        // A link inside the own workspace: to a folder outside the project the guard allows, and fold never follows it.
        let away = fixture.dir.path().join("away");
        std::fs::create_dir_all(&away).unwrap();
        symlink(&away, fixture.ws.join("away")).unwrap();
        let link = error(&write(fixture.path(".fold/ws/t-1/away/x")));
        assert!(
            link["message"].as_str().unwrap().contains("symbolic link"),
            "{link}"
        );
        assert!(std::fs::read_dir(&away).unwrap().next().is_none());
        // A shared link gets the guard's shared-file step.
        symlink(fixture.main.join("design"), fixture.ws.join("design")).unwrap();
        let shared = error(&write(fixture.path(".fold/ws/t-1/design/home.pen")));
        assert!(
            shared["message"].as_str().unwrap().contains("shared file"),
            "{shared}"
        );
        assert_eq!(
            std::fs::read_to_string(fixture.main.join("src/lib.rs")).unwrap(),
            "pub fn main_fn() {}\n"
        );
    }

    #[test]
    fn the_supervised_main_writes_only_in_its_main_workspace_with_the_hooks_reasons() {
        let fixture = Fixture::new();
        let main_ws = fixture.main.join(".fold/ws/main");
        std::fs::create_dir_all(&main_ws).unwrap();
        std::fs::create_dir_all(fixture.main.join(".claude/skills/fold")).unwrap();
        std::fs::write(fixture.main.join(".claude/skills/fold/KINDS.md"), "kinds\n").unwrap();
        let scope = Scope::new(&fixture.main, None);
        let call = |name: &str, args: Value| {
            handle(
                &scope,
                name,
                args,
                std::slice::from_ref(&main_ws),
                no_daemon,
            )
        };
        let write = |path: String| call(WRITE_FILE, json!({"path": path, "content": "x\n"}));
        text(&write(fixture.path(".fold/ws/main/new.txt")));
        assert_eq!(
            std::fs::read_to_string(main_ws.join("new.txt")).unwrap(),
            "x\n"
        );
        // The skill files are read in the project folder, as the Claude Code supervised main reads them.
        assert!(
            text(&call(
                READ_FILE,
                json!({"path": fixture.path(".claude/skills/fold/KINDS.md")})
            ))
            .contains("kinds")
        );
        // The project folder and a shared path get the reasons the hook of a Claude Code main gives: a session without a start folder is the main agent.
        for rel in ["src/lib.rs", "design/home.pen"] {
            let path = fixture.path(rel);
            let refused = error(&write(path.clone()));
            let request = Request {
                cwd: &fixture.main,
                start: None,
                operation: Operation::Write(Path::new(&path)),
            };
            assert_eq!(refused["code"], codes::FILE_NOT_EDITABLE, "{rel}");
            assert_eq!(
                refused["message"].as_str(),
                guard::decide(&request, no_daemon).as_deref(),
                "{rel}"
            );
            assert_eq!(refused["hint"], MAIN_WRITE_HINT, "{rel}");
        }
        let shared = error(&write(fixture.path("design/home.pen")));
        assert!(
            shared["message"]
                .as_str()
                .unwrap()
                .contains("call change_shared_file to change it"),
            "{shared}"
        );
        // The hook leaves a task workspace to others; the main agent's file tools still write only in its main workspace.
        let task = error(&write(fixture.path(".fold/ws/t-1/src/lib.rs")));
        assert_eq!(task["code"], codes::NOT_WORKSPACE_OWNER);
        assert_eq!(task["hint"], MAIN_WRITE_HINT);
        let closed = handle(
            &scope,
            WRITE_FILE,
            json!({"path": fixture.path(".fold/ws/main/new.txt"), "content": "y"}),
            &[],
            no_daemon,
        );
        assert_eq!(error(&closed)["code"], codes::NOT_WORKSPACE_OWNER);
        assert_eq!(
            std::fs::read_to_string(main_ws.join("new.txt")).unwrap(),
            "x\n"
        );
    }

    #[test]
    fn a_review_checkout_is_written_only_once_the_daemon_confirms_it() {
        let fixture = Fixture::new();
        let file = fixture.path(".fold/ws/review-p-1/fix.rs");
        let mut asked = None;
        let result = handle(
            &fixture.scope(),
            WRITE_FILE,
            json!({"path": file, "content": "fixed"}),
            &[],
            |_: &Path, workspace: &str| {
                asked = Some(workspace.to_owned());
                Ok(None)
            },
        );
        text(&result);
        assert_eq!(asked.as_deref(), Some(".fold/ws/review-p-1"));
        assert_eq!(std::fs::read_to_string(&file).unwrap(), "fixed");
        let refused = handle(
            &fixture.scope(),
            WRITE_FILE,
            json!({"path": file, "content": "x"}),
            &[],
            |_: &Path, _: &str| Ok(Some("another reviewer holds it".to_owned())),
        );
        assert_eq!(error(&refused)["message"], "another reviewer holds it");

        // The guard names the checkout by the real project folder; a path through the folder's link is the same checkout.
        let alias = fixture.dir.path().join("alias");
        symlink(&fixture.main, &alias).unwrap();
        let through = alias.join(".fold/ws/review-p-1/fix.rs");
        let result = handle(
            &Scope::new(&alias, Some(&alias.join(".fold/workers/web/start"))),
            WRITE_FILE,
            json!({"path": through, "content": "again"}),
            &[],
            |_: &Path, _: &str| Ok(None),
        );
        text(&result);
        assert_eq!(std::fs::read_to_string(&file).unwrap(), "again");
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn the_async_tools_ask_the_daemon_for_a_review_checkout() {
        let fixture = Fixture::new();
        let files = Files::new(
            &fixture.main,
            Some(&fixture.start),
            "web",
            daemon(fixture.dir.path().join("none.sock")),
        );
        let refused = files
            .call(
                WRITE_FILE,
                json!({"path": fixture.path(".fold/ws/review-p-1/x"), "content": "x"}),
                Vec::new(),
            )
            .await;
        let message = error(&refused)["message"].as_str().unwrap().to_owned();
        assert!(message.contains(codes::DAEMON_UNREACHABLE), "{message}");
        let written = files
            .call(
                WRITE_FILE,
                json!({"path": fixture.path(".fold/ws/t-1/x"), "content": "x"}),
                vec![fixture.ws.clone()],
            )
            .await;
        text(&written);
        assert_eq!(std::fs::read_to_string(fixture.ws.join("x")).unwrap(), "x");
    }

    #[test]
    fn definitions_name_every_offered_tool() {
        let names: Vec<String> = definitions()
            .iter()
            .map(|tool| tool["name"].as_str().unwrap().to_owned())
            .collect();
        assert!(names.iter().all(|name| offers(name)));
        assert_eq!(names.len(), 5);
        assert!(!offers("bash"));
    }
}
