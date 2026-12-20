use std::ffi::OsString;
use std::io::{self, Read, Write};
use std::path::{Component, Path, PathBuf};
use std::time::Duration;

use clap::{Args, Subcommand};
use fold_cli::claude_files;
use fold_cli::daemon_client::{self, ClientConfig, ClientError, DaemonClient};
use fold_cli::main_reload::{self, Current, Loaded, Turn, prompt_turn};
use fold_core::layout::{SHELL_TOOLS, START_DIR_ENV};
use fold_core::policy::{self, Starter};
use fold_core::roles::{HandoffAt, MAIN_HANDOFF_NOTE, Role, handoff_due};
use fold_core::{AgentName, ProjectConfig, ProjectPaths, Timestamp, codes};
use fold_vcs::paths::RepoPath;
use hyper::Method;
use serde_json::{Value, json};

use fold_daemon::services::agents::MAIN_NOTE_FILE;
use fold_daemon::services::agents::accounts::NATIVE_ACCOUNT_ENV;
use fold_daemon::services::agents::claude::transcript_path;

use crate::context_window::{WindowSources, session_window};
use crate::init::project_root_at_or_above;
use crate::mcp::{MESSAGING_SOCKET_ENV, MESSAGING_TOKEN_ENV};
use crate::serve::{self, Dirs};
use crate::shared_project::{self, SharedError, SharedProject};
use crate::{claude, output, since_note};

/// How long `fld hook session-start` waits for a daemon it starts.
const START_TIMEOUT: Duration = Duration::from_secs(5);
/// How long a hook waits for the daemon's answer, and every hook but `session-start` for the socket.
const ANSWER_TIMEOUT: Duration = Duration::from_secs(2);
/// Claude Code's hook input is a small JSON object; anything longer is refused unread.
const MAX_INPUT: u64 = 1 << 20;
/// The edit guard reads a `Write` of any size, because the content is part of the input; past this many bytes it denies.
const MAX_EDIT_INPUT: u64 = 256 << 20;

#[derive(Args, Debug)]
pub struct HookArgs {
    #[command(subcommand)]
    command: HookCommand,
}

#[derive(Subcommand, Debug)]
enum HookCommand {
    /// Claude Code SessionStart hook: give the session its fold context, starting the daemon when needed; the main agent's session that fld claude starts gets the stored hand-off note from .fold/main-handoff.md when the daemon is not reachable
    SessionStart(HookOptions),
    /// Claude Code Stop hook: keep the turn going once while the agent has unread fold messages from others, where a message it sent to itself does not count
    Stop(HookOptions),
    /// Claude Code PreToolUse hook for the file tools: refuse an edit of the project folder outside the workspaces in .fold/ws/, and an edit of a review checkout other than the session's own; for a worker in its start folder, also a shell command that would run in the project folder outside the workspaces
    PreToolUse(HookOptions),
    /// Claude Code UserPromptSubmit hook of the main agent's session that fld claude starts: refuse a prompt in a window that lost the main role to a newer main session, move the session record that fld claude continues to the session of the prompt, and repeat the reload note at each turn until the session loads its skill after an update
    UserPromptSubmit(HookOptions),
    /// Claude Code PreCompact hook of the main agent's session that fld claude starts: print the newest main hand-off note with the instruction to keep its decisions in the summary
    PreCompact(HookOptions),
    /// Claude Code PostToolUse hook of the main agent's session for the Skill tool: record that the session loaded its skill
    PostToolUse,
}

#[derive(Args, Debug)]
struct HookOptions {
    /// Unix socket of the daemon; overrides daemon.toml (default $XDG_RUNTIME_DIR/fold/fold.sock)
    #[arg(long, env = serve::SOCKET_ENV)]
    socket: Option<PathBuf>,
}

/// A hook never fails the session: every failure writes one line naming its code to stderr, and the exit code stays 0. A failed hook writes nothing to stdout, except that the session-start and prompt hooks still give their answer when only the question about the main role failed, and the session-start and pre-compact hooks of the main agent give the stored hand-off note when the daemon is not reachable.
pub fn run(args: &HookArgs, out: &mut impl Write) {
    let Some(agent) = std::env::var_os(claude_files::AGENT_ENV)
        .filter(|name| !name.is_empty())
        .map(|name| name.to_string_lossy().into_owned())
    else {
        return;
    };
    let mut carried = None;
    let json = |answer: Result<Option<Value>, String>| {
        answer.map(|value| value.map(|value| value.to_string()))
    };
    let (name, outcome) = match &args.command {
        HookCommand::SessionStart(options) => {
            (SESSION_START_HOOK, json(session_start(options, &agent)))
        }
        HookCommand::Stop(options) => (STOP_HOOK, json(stop(options, &agent, &mut carried))),
        HookCommand::PreToolUse(options) => ("pre-tool-use", json(pre_tool_use(options, &agent))),
        HookCommand::UserPromptSubmit(options) => {
            (PROMPT_HOOK, json(user_prompt_submit(options, &agent)))
        }
        HookCommand::PreCompact(options) => (PRE_COMPACT_HOOK, pre_compact(options, &agent)),
        HookCommand::PostToolUse => ("post-tool-use", json(post_tool_use(&agent))),
    };
    let written = match outcome {
        Ok(Some(answer)) => output::line(out, &answer).and_then(|()| out.flush()),
        Ok(None) => Ok(()),
        Err(code) => report_failure(name, &code),
    };
    // Claude Code may close the pipe first; the session goes on either way.
    if written.is_ok()
        && let Some(carried) = carried
        && let Err(code) = carried.delivered()
    {
        let _ = report_failure(name, &code);
    }
}

fn report_failure(hook: &str, code: &str) -> io::Result<()> {
    output::line(
        &mut io::stderr().lock(),
        &format!("fld hook {hook}: {code}"),
    )
}

/// The messages a Stop hook's reason carried, which become delivered only once the reason is written for the session: a hook that gave up on a slow answer leaves them for the next wake.
struct Carried {
    config: ClientConfig,
    body: Value,
}

impl Carried {
    fn delivered(self) -> Result<(), String> {
        exchange(
            self.config,
            ANSWER_TIMEOUT,
            "/api/v1/hooks/stop/delivered",
            &self.body,
        )
        .map(|_| ())
    }
}

/// Claude Code's JSON from stdin. The text is never echoed, because it can hold the session's paths and messages.
fn input() -> Result<Value, &'static str> {
    let mut bytes = Vec::new();
    io::stdin()
        .lock()
        .take(MAX_INPUT)
        .read_to_end(&mut bytes)
        .map_err(|_| codes::INVALID_REQUEST)?;
    match serde_json::from_slice(&bytes) {
        Ok(value @ Value::Object(_)) => Ok(value),
        _ => Err(codes::INVALID_REQUEST),
    }
}

/// The daemon resolves the project from the canonical path, as the adapter handshake does.
fn cwd(input: &Value) -> Result<String, &'static str> {
    let cwd = input["cwd"].as_str().ok_or(codes::INVALID_REQUEST)?;
    let cwd = std::fs::canonicalize(cwd).map_err(|_| codes::INVALID_REQUEST)?;
    cwd.into_os_string()
        .into_string()
        .map_err(|_| codes::INVALID_REQUEST)
}

/// The command name of the session-start hook in the lines it writes to stderr.
const SESSION_START_HOOK: &str = "session-start";

fn session_start(options: &HookOptions, agent: &str) -> Result<Option<Value>, String> {
    session_answer(
        &input()?,
        agent,
        shared_project::caller_uid(),
        messaging(MESSAGING_SOCKET_ENV).as_deref(),
        |name| std::env::var_os(name),
        |body| ask_main_role(options, body),
        |body| {
            let dirs = Dirs::from_env();
            let starting = ClientConfig {
                socket: socket(options, &dirs)?,
                runtime_dir: serve::runtime_dir(&dirs).ok(),
                fold_exe: std::env::current_exe().ok(),
            };
            exchange(starting, START_TIMEOUT, "/api/v1/hooks/session-start", body)
        },
    )
}

/// The SessionStart answer for the user `caller_uid` in the window whose Claude Code inbox socket is `inbox`. `ask` posts the question of [`main_role_lost_at`] to a running daemon, and `send` posts the session-start body to the caller's own daemon, which it may start. In a project that another user owns neither is called, and the session gets only the line of [`owner_line`]. When `send` cannot reach the daemon, an agent with a main session record gets the note of [`stored_note`] after [`UNREACHABLE_LINE`], and the failure still goes to stderr. When the daemon's answer has `since_note` and the session took the place of another main session, the hook writes the since-the-note file from that session's transcript, which it finds in Claude Code's folder by the environment `var`, and the file's line follows the context (see [`with_line`]); a failure of the file goes to stderr as a code, and the context stays.
fn session_answer(
    input: &Value,
    agent: &str,
    caller_uid: u32,
    inbox: Option<&str>,
    var: impl Fn(&str) -> Option<OsString>,
    ask: impl FnOnce(&Value) -> Result<Value, String>,
    send: impl FnOnce(&Value) -> Result<Value, String>,
) -> Result<Option<Value>, String> {
    let cwd = cwd(input)?;
    if let Some(owner) = other_owner(shared_project::locate_as(Path::new(&cwd), caller_uid)) {
        return Ok(Some(session_context(&owner_line(&owner))));
    }
    mark_continuation(input, agent, || {
        match main_role_lost_at(input, agent, caller_uid, inbox, ask) {
            Ok(lost_at) => lost_at.is_some(),
            Err(code) => {
                let _ = report_failure(SESSION_START_HOOK, &code);
                false
            }
        }
    });
    let mut body = json!({"cwd": cwd, "agent": agent});
    if let (Some(socket), Some(token)) = (
        messaging(MESSAGING_SOCKET_ENV),
        messaging(MESSAGING_TOKEN_ENV),
    ) {
        body["socket"] = json!(socket);
        body["token"] = json!(token);
    }
    let answer = match send(&body) {
        Ok(answer) => answer,
        Err(code) if code == codes::DAEMON_UNREACHABLE || code == codes::RUNTIME_DIR_MISSING => {
            let Some(note) = main_record(input, agent).and_then(|(paths, ..)| stored_note(&paths))
            else {
                return Err(code);
            };
            let _ = report_failure(SESSION_START_HOOK, &code);
            return Ok(Some(session_context(&unreachable_context(&note))));
        }
        Err(code) => return Err(code),
    };
    let context = answer["context"].as_str().ok_or(codes::INTERNAL_ERROR)?;
    let line = main_record(input, agent).and_then(|(paths, agent, id)| {
        let previous = since_note::previous_session(&paths, &agent, &id, input["source"].as_str())?;
        let read_messages = var(NATIVE_ACCOUNT_ENV).is_none()
            || native_transcript(paths.root(), &previous, &var).is_some();
        since_note::write_since_note(&paths, &previous, &answer, |name| {
            if read_messages { var(name) } else { None }
        })
        .unwrap_or_else(|code| {
            let _ = report_failure(SESSION_START_HOOK, code);
            None
        })
    });
    Ok(Some(session_context(&with_line(context, line.as_deref()))))
}

/// `main_record` checked the hook's directory against its original host registration. Do not follow a `transcript_path` supplied by another session.
fn native_transcript(
    root: &Path,
    id: &str,
    var: impl Fn(&str) -> Option<OsString>,
) -> Option<PathBuf> {
    let dir = PathBuf::from(var("CLAUDE_CONFIG_DIR")?);
    transcript_path(&dir, root, id).filter(|path| claude::private_transcript(path))
}

/// `context` with `line` after a blank line. The context is cut so the whole text stays within [`MAX_HOOK_TEXT`], and the line is never cut.
fn with_line(context: &str, line: Option<&str>) -> String {
    match line {
        None => context.to_owned(),
        Some(line) => {
            let room = MAX_HOOK_TEXT.saturating_sub(line.chars().count() + 2);
            format!("{}\n\n{line}", fold_core::text::shorten(context, room))
        }
    }
}

/// Claude Code keeps at most 10,000 characters of a hook's text; fold's hook texts stay below that with the line end and the JSON around them.
const MAX_HOOK_TEXT: usize = 9_900;

/// The line before the stored note in the context of a main session that started while the daemon was down.
const UNREACHABLE_LINE: &str = "fold: the fold daemon was not reachable, so this context holds only the newest main hand-off note from .fold/main-handoff.md.";

/// The SessionStart context without the daemon: [`UNREACHABLE_LINE`], a blank line and the note, cut to [`MAX_HOOK_TEXT`] characters.
fn unreachable_context(note: &str) -> String {
    fold_core::text::shorten(&format!("{UNREACHABLE_LINE}\n\n{note}"), MAX_HOOK_TEXT)
}

/// The most bytes of the stored note file that the hook reads: the note block is at most about 8,000 characters of up to four bytes each.
const MAX_NOTE_FILE: u64 = 64 << 10;

/// The text of the project's copy of the newest main hand-off note, which the daemon writes after each stored note. `None` when the file is absent, is not a regular file (a symlink is not followed), cannot be read, is not UTF-8 or holds only white space.
fn stored_note(paths: &ProjectPaths) -> Option<String> {
    let path = paths.fold_dir().join(MAIN_NOTE_FILE);
    if !std::fs::symlink_metadata(&path).ok()?.is_file() {
        return None;
    }
    let mut bytes = Vec::new();
    std::fs::File::open(&path)
        .ok()?
        .take(MAX_NOTE_FILE)
        .read_to_end(&mut bytes)
        .ok()?;
    let text = String::from_utf8(bytes).ok()?;
    let text = text.trim();
    (!text.is_empty()).then(|| text.to_owned())
}

/// The variable `name` of Claude Code's session inbox, when it is set and not empty.
fn messaging(name: &str) -> Option<String> {
    std::env::var(name).ok().filter(|value| !value.is_empty())
}

fn session_context(context: &str) -> Value {
    json!({
        "hookSpecificOutput": {
            "hookEventName": "SessionStart",
            "additionalContext": context,
        }
    })
}

/// The owner's account name when another user owns the project of a hook, as [`shared_project::locate_as`] found it, whether the owner shares the project or fld refuses its socket. A hook there reaches no daemon, since the caller's own daemon refuses the project and the owner's runs no agent session for the caller.
fn other_owner(located: Result<Option<SharedProject>, SharedError>) -> Option<String> {
    match located {
        Ok(None) => None,
        Ok(Some(shared)) => Some(shared.owner),
        Err(error) => Some(error.owner().to_owned()),
    }
}

/// What a hook tells a session in a project that another user owns.
fn owner_line(owner: &str) -> String {
    format!("Only {owner}, who owns this fold project, runs agent sessions in it.")
}

/// The session record of the hook's session: the project's paths, the agent and the session id from the hook input, for an agent that has a record. Only `fld claude` and `fld new` make one, so a worker's hook finds none. In a project whose config runs the main agent as a supervised worker, `fld claude` starts no session, so a record there is left from an earlier interactive main and counts as none: the supervised main's own hooks never act for the interactive one.
fn main_record(input: &Value, agent: &str) -> Option<(ProjectPaths, AgentName, String)> {
    let id = input["session_id"].as_str()?;
    let cwd = std::fs::canonicalize(input["cwd"].as_str()?).ok()?;
    let agent = AgentName::parse(agent).ok()?;
    let paths = ProjectPaths::new(&project_root_at_or_above(&cwd)?);
    if std::env::var_os(START_DIR_ENV).is_some() || !interactive_main(&paths) {
        return None;
    }
    claude::claim_resume(&paths, &agent, id);
    claude::recorded(&paths, &agent)?;
    Some((paths, agent, id.to_owned()))
}

/// When the project runs a supervised main, a previous terminal's record does not describe that worker.
pub(crate) fn interactive_main(paths: &ProjectPaths) -> bool {
    match std::fs::read_to_string(paths.config()) {
        Ok(text) => ProjectConfig::from_toml(&text).is_ok_and(|config| !config.main.supervised),
        Err(error) => error.kind() == io::ErrorKind::NotFound,
    }
}

/// The marker of a session that goes on in the same `claude` process after a `/clear` or a compaction: its session id, in a file next to the fingerprint record. The first prompt of that session moves the fingerprint record with the session record.
fn continuation_marker(paths: &ProjectPaths, agent: &AgentName) -> PathBuf {
    paths
        .main_session_fingerprint(agent)
        .with_extension("continues")
}

/// Claude Code starts a new session in the same process on `/clear` and after a compaction, and each start runs this hook. The record moves only at the session's first prompt (see [`follow_prompt`]), so this hook marks only that the session continues the one before it, for an agent that has a record. `lost` says whether a newer main session took the main role from this window, and is asked only for such a start; a window that lost the role marks nothing, because it shares the marker with the new window. A failure leaves no mark, which costs the session only a reload note.
fn mark_continuation(input: &Value, agent: &str, lost: impl FnOnce() -> bool) {
    if !matches!(input["source"].as_str(), Some("clear" | "compact")) {
        return;
    }
    let Some((paths, agent, id)) = main_record(input, agent) else {
        return;
    };
    // A compaction can go on under the recorded id, which needs no move; a mark of it would outlive a later `fld new` and give that id the new session's fingerprint at a `/resume`.
    if claude::recorded(&paths, &agent).as_deref() == Some(id.as_str()) || lost() {
        return;
    }
    let _ = fold_vcs::atomic::write_atomic(&continuation_marker(&paths, &agent), id.as_bytes());
}

/// The record that `fld claude` resumes follows the session in which the user sent the last prompt, a session the user opened with `/resume` too; a session that only starts, or that the user only opened, moves nothing. It writes the id only, and only for an agent that already has a record. When [`mark_continuation`] marked the session, the fingerprint record follows too (see [`claude::follow_record`]), and any move ends the mark. A failure leaves the old record, which `fld claude` resumes or replaces, so it never holds the prompt back. The prompt hook calls it only in a window that kept the main role.
fn follow_prompt(input: &Value, agent: &str) {
    let Some((paths, agent, id)) = main_record(input, agent) else {
        return;
    };
    if claude::recorded(&paths, &agent).as_deref() == Some(id.as_str()) {
        return;
    }
    let marker = continuation_marker(&paths, &agent);
    let continues = std::fs::read_to_string(&marker).is_ok_and(|text| text.trim() == id);
    if claude::follow_record(&paths, &agent, &id, continues).is_ok()
        && claude::recorded(&paths, &agent).as_deref() == Some(id.as_str())
    {
        let _ = std::fs::remove_file(&marker);
    }
}

fn stop(
    options: &HookOptions,
    agent: &str,
    carried: &mut Option<Carried>,
) -> Result<Option<Value>, String> {
    let mut config = None;
    let (decision, delivered) =
        stop_answer(&input()?, agent, shared_project::caller_uid(), |body| {
            let running = ClientConfig::running(socket(options, &Dirs::from_env())?);
            let answer = exchange(running.clone(), ANSWER_TIMEOUT, "/api/v1/hooks/stop", body);
            config = Some(running);
            answer
        })?;
    if let (Some(body), Some(config)) = (delivered, config) {
        *carried = Some(Carried { config, body });
    }
    Ok(decision)
}

/// The command name of the Stop hook in the lines it writes to stderr.
const STOP_HOOK: &str = "stop";

/// The Stop hook's decision for the user `caller_uid`, with the body that marks the messages of its reason delivered once the decision is written. `send` asks the caller's own daemon for unread messages. In a project that another user owns it is not called and the turn ends.
fn stop_answer(
    input: &Value,
    agent: &str,
    caller_uid: u32,
    send: impl FnOnce(&Value) -> Result<Value, String>,
) -> Result<(Option<Value>, Option<Value>), String> {
    // A Stop hook keeps the turn going only through a block decision; Claude Code then sets `stop_hook_active` on the next stop, so each stop blocks at most once.
    if input["stop_hook_active"].as_bool() == Some(true) {
        return Ok((None, None));
    }
    let cwd = cwd(input)?;
    if other_owner(shared_project::locate_as(Path::new(&cwd), caller_uid)).is_some() {
        return Ok((None, None));
    }
    let body = json!({"cwd": cwd, "agent": agent});
    let Some((reason, delivered)) =
        send(&body).and_then(|answer| unread_reason(&answer, &cwd, agent))?
    else {
        return Ok((None, None));
    };
    Ok((
        Some(json!({"decision": "block", "reason": reason})),
        delivered,
    ))
}

/// The reason of the daemon's unread `answer` with the body that marks its messages delivered; `None` without unread messages.
fn unread_reason(
    answer: &Value,
    cwd: &str,
    agent: &str,
) -> Result<Option<(String, Option<Value>)>, String> {
    let unread = answer["unread"].as_u64().ok_or(codes::INTERNAL_ERROR)?;
    if unread == 0 {
        return Ok(None);
    }
    Ok(Some(match answer["reason"].as_str() {
        Some(reason) => (
            reason.to_owned(),
            Some(json!({"cwd": cwd, "agent": agent, "messages": answer["messages"]})),
        ),
        None => (
            format!("{unread} unread fold messages. Call get_inbox."),
            None,
        ),
    }))
}

/// The command name of the PreCompact hook in the lines it writes to stderr.
const PRE_COMPACT_HOOK: &str = "pre-compact";

/// The line before the note in the PreCompact hook's text, which Claude Code adds to the instructions of the summary.
const COMPACT_LINE: &str = "fold: keep the decisions, ids and next steps of the main hand-off note below in the summary, together with the decisions made after it.";

fn pre_compact(options: &HookOptions, agent: &str) -> Result<Option<String>, String> {
    compact_text(&input()?, agent, shared_project::caller_uid(), |body| {
        let running = ClientConfig::running(socket(options, &Dirs::from_env())?);
        exchange(
            running,
            ANSWER_TIMEOUT,
            "/api/v1/hooks/main-handoff-text",
            body,
        )
    })
}

/// The PreCompact hook's text for the user `caller_uid`: [`COMPACT_LINE`], a blank line and the newest main hand-off note, at most [`MAX_HOOK_TEXT`] characters. `send` asks the caller's own daemon for the note; when the daemon is not reachable the note comes from the project's file copy. Nothing for an agent without a main session record, without a note, and in a project that another user owns, where `send` is never called.
fn compact_text(
    input: &Value,
    agent: &str,
    caller_uid: u32,
    send: impl FnOnce(&Value) -> Result<Value, String>,
) -> Result<Option<String>, String> {
    let Some((paths, ..)) = main_record(input, agent) else {
        return Ok(None);
    };
    let cwd = cwd(input)?;
    if other_owner(shared_project::locate_as(Path::new(&cwd), caller_uid)).is_some() {
        return Ok(None);
    }
    let note = match send(&json!({"cwd": cwd, "agent": agent})) {
        Ok(answer) => answer["text"].as_str().map(str::to_owned),
        Err(code) if code == codes::DAEMON_UNREACHABLE || code == codes::RUNTIME_DIR_MISSING => {
            let _ = report_failure(PRE_COMPACT_HOOK, &code);
            stored_note(&paths)
        }
        Err(code) => return Err(code),
    };
    Ok(note
        .map(|note| fold_core::text::shorten(&format!("{COMPACT_LINE}\n\n{note}"), MAX_HOOK_TEXT)))
}

/// The main agent's session that a hook of [`main_reload::main_hooks`] runs in: the fingerprint record of `agent` and what it says the session last loaded. `None` for an agent that `fld claude` never started, which has no session record.
struct MainSession {
    root: PathBuf,
    record: PathBuf,
    session: String,
    loaded: Option<Loaded>,
}

impl MainSession {
    fn of(input: &Value, agent: &str) -> Option<Self> {
        let (paths, agent, session) = main_record(input, agent)?;
        let record = paths.main_session_fingerprint(&agent);
        let loaded = std::fs::read_to_string(&record)
            .ok()
            .and_then(|text| Loaded::parse(&text));
        Some(Self {
            root: paths.root().to_path_buf(),
            record,
            session,
            loaded,
        })
    }

    /// Records that the session loaded what this fld gives, so that later turns get no note.
    fn loads(&self, current: Current<'_>) {
        claude::record_loaded(&self.record, &current.loaded_by(&self.session));
    }

    /// The marker of the session that got the hand-off note: the session id in a file next to the fingerprint record. A new session after `/clear` has another id, so it gets the note again once its own context grows large.
    fn handoff_marker(&self) -> PathBuf {
        self.record.with_extension("handoff")
    }

    /// Whether this turn gets the hand-off note: the session's context in `transcript` has reached the main role's `handoff_at` in the session's window, which [`session_window`] finds with the environment `var`, and the session has not had the note. A due note is marked first, and a marker that cannot be written gives no note, so the note never comes on every turn. Any failure to read gives no note.
    fn handoff_due(
        &self,
        transcript: Option<&Path>,
        var: impl Fn(&str) -> Option<OsString>,
    ) -> bool {
        let marker = self.handoff_marker();
        if std::fs::read_to_string(&marker).is_ok_and(|text| text.trim() == self.session) {
            return false;
        }
        let native = var(NATIVE_ACCOUNT_ENV).is_some();
        let call = if native {
            native_transcript(&self.root, &self.session, &var)
                .as_deref()
                .and_then(transcript_context)
        } else {
            transcript.and_then(transcript_context)
        };
        let Some(call) = call else { return false };
        let Some(at) = main_handoff_at(&self.root) else {
            return false;
        };
        let sources = if native {
            WindowSources::default()
        } else {
            WindowSources::read(&self.root, var)
        };
        let window = session_window(&sources, call.model.as_deref(), call.context);
        handoff_due(call.context, window, at) && std::fs::write(&marker, &self.session).is_ok()
    }
}

/// The command name of the prompt hook in the lines it writes to stderr.
const PROMPT_HOOK: &str = "user-prompt-submit";

/// Blocks the prompt of a window that lost the main role, and records nothing for it, because after a resume that window and the new one share their session id and so their records. Every other turn moves the session record to its session (see [`follow_prompt`]) and gets its due notes. Only the question about the role needs the daemon, and a turn goes on when it gets no answer.
fn user_prompt_submit(options: &HookOptions, agent: &str) -> Result<Option<Value>, String> {
    let input = input()?;
    // An earlier terminal still needs the lost-role decision even when a new login owns the record.
    if std::env::var_os(claude::INTERACTIVE_ROOT_ENV).is_none()
        && main_record(&input, agent).is_none()
    {
        return Ok(None);
    }
    let inbox = messaging(MESSAGING_SOCKET_ENV);
    let uid = shared_project::caller_uid();
    match lost_role_block(&input, agent, uid, inbox.as_deref(), |body| {
        ask_main_role(options, body)
    }) {
        Ok(Some(block)) => return Ok(Some(block)),
        Ok(None) => {}
        Err(code) => {
            let _ = report_failure(PROMPT_HOOK, &code);
        }
    }
    // The record moves first, so the fingerprint record that a continued session takes over counts for this turn.
    follow_prompt(&input, agent);
    let Some(main) = MainSession::of(&input, agent) else {
        return Ok(None);
    };
    let fingerprint = claude_files::role_fingerprint(Role::Main);
    let tools = fold_daemon::mcp::tool_schema_hashes();
    let current = Current {
        fingerprint: &fingerprint,
        tools: &tools,
    };
    let prompt = input["prompt"].as_str().unwrap_or_default();
    let turn = prompt_turn(main.loaded.as_ref(), &main.session, prompt, current);
    // A newer fld may be installed while neither the daemon nor `fld claude` has run it, so the skill the session is told to load is written first, when it can be, by the fld whose fingerprint the load records.
    if turn != Turn::Quiet {
        let _ = claude_files::write_skills(&main.root, Dirs::from_env().home.as_deref());
    }
    let reload = match turn {
        Turn::Loads => {
            main.loads(current);
            None
        }
        Turn::Remind(note) => Some(note),
        Turn::Quiet => None,
    };
    let transcript = input["transcript_path"].as_str().map(Path::new);
    Ok(prompt_answer(
        reload.as_deref(),
        main.handoff_due(transcript, |name| std::env::var_os(name)),
    ))
}

/// The block decision for a prompt in a window that [`main_role_lost_at`] finds lost.
fn lost_role_block(
    input: &Value,
    agent: &str,
    caller_uid: u32,
    inbox: Option<&str>,
    send: impl FnOnce(&Value) -> Result<Value, String>,
) -> Result<Option<Value>, String> {
    let lost_at = main_role_lost_at(input, agent, caller_uid, inbox, send)?;
    Ok(lost_at.map(|at| {
        json!({
            "decision": "block",
            "reason": format!(
                "This window lost the main role at {}; close it and continue in the new session",
                output::utc_clock_time(at)
            ),
        })
    }))
}

/// Asks the running daemon the question of [`main_role_lost_at`]; it starts no daemon.
fn ask_main_role(options: &HookOptions, body: &Value) -> Result<Value, String> {
    let config = ClientConfig::running(socket(options, &Dirs::from_env())?);
    exchange(config, ANSWER_TIMEOUT, "/api/v1/hooks/main-role", body)
}

/// When a newer main session took the main role from the window whose Claude Code inbox socket is `inbox`, for a hook of the user `caller_uid`. `None` when none did, without an inbox, which alone tells the window from the new one, and in a project that another user owns; there and without an inbox `send` is never called. An error also means that fold does not know the window to be lost.
fn main_role_lost_at(
    input: &Value,
    agent: &str,
    caller_uid: u32,
    inbox: Option<&str>,
    send: impl FnOnce(&Value) -> Result<Value, String>,
) -> Result<Option<Timestamp>, String> {
    let Some(inbox) = inbox else {
        return Ok(None);
    };
    let cwd = cwd(input)?;
    if other_owner(shared_project::locate_as(Path::new(&cwd), caller_uid)).is_some() {
        return Ok(None);
    }
    let answer = send(&json!({
        "cwd": cwd,
        "agent": agent,
        "socket": inbox,
        "session_id": input["session_id"],
    }))?;
    match answer["lost"].as_bool() {
        Some(false) => Ok(None),
        Some(true) => answer["lost_at"]
            .as_i64()
            .and_then(|millis| Timestamp::from_millis(millis).ok())
            .map(Some)
            .ok_or_else(|| codes::INTERNAL_ERROR.to_owned()),
        None => Err(codes::INTERNAL_ERROR.to_owned()),
    }
}

/// The prompt hook's answer: the reload note and the hand-off note that are due, in one additional context, or nothing.
fn prompt_answer(reload: Option<&str>, handoff: bool) -> Option<Value> {
    let notes: Vec<&str> = reload
        .into_iter()
        .chain(handoff.then_some(MAIN_HANDOFF_NOTE))
        .collect();
    (!notes.is_empty()).then(|| {
        json!({
            "hookSpecificOutput": {
                "hookEventName": main_reload::PROMPT_HOOK_EVENT,
                "additionalContext": notes.join("\n\n"),
            }
        })
    })
}

/// The most bytes of the transcript's end that the hand-off check reads: the newest assistant entry lies near the end, and a long transcript is never read whole on each turn.
const TRANSCRIPT_TAIL: u64 = 1 << 20;

/// One transcript line, read only for its type, the model and the token counts of its model call; serde skips every other field, the content too.
#[derive(serde::Deserialize)]
struct TranscriptEntry {
    #[serde(rename = "type")]
    kind: String,
    #[serde(rename = "isSidechain", default)]
    sidechain: bool,
    message: Option<EntryMessage>,
}

#[derive(serde::Deserialize)]
struct EntryMessage {
    model: Option<String>,
    usage: Option<EntryUsage>,
}

/// The newest model call of the session's own thread.
#[derive(Debug, PartialEq, Eq)]
struct ModelCall {
    /// The context size, counted as the daemon counts a worker's: input, cache writes and cache reads.
    context: u64,
    /// The model id the call names, such as `claude-opus-5-5`.
    model: Option<String>,
}

#[derive(serde::Deserialize)]
struct EntryUsage {
    #[serde(default)]
    input_tokens: u64,
    #[serde(default)]
    cache_creation_input_tokens: u64,
    #[serde(default)]
    cache_read_input_tokens: u64,
}

/// The newest model call of the session's own thread in the transcript at `path` that used any context. `None` when the file cannot be read or holds no such entry.
fn transcript_context(path: &Path) -> Option<ModelCall> {
    let text = since_note::transcript_tail(path, TRANSCRIPT_TAIL)?;
    text.lines().rev().find_map(|line| {
        let entry: TranscriptEntry = serde_json::from_str(line).ok()?;
        if entry.kind != "assistant" || entry.sidechain {
            return None;
        }
        let message = entry.message?;
        let usage = message.usage?;
        let context = usage
            .input_tokens
            .saturating_add(usage.cache_creation_input_tokens)
            .saturating_add(usage.cache_read_input_tokens);
        (context > 0).then_some(ModelCall {
            context,
            model: message.model,
        })
    })
}

/// The main role's `handoff_at` from the project's config, the defaults when the project has no config file. `None` when the file cannot be read or parsed, or the role has no `handoff_at`.
fn main_handoff_at(root: &Path) -> Option<HandoffAt> {
    let text = match std::fs::read_to_string(ProjectPaths::new(root).config()) {
        Ok(text) => text,
        Err(error) if error.kind() == io::ErrorKind::NotFound => String::new(),
        Err(_) => return None,
    };
    ProjectConfig::from_toml(&text)
        .ok()?
        .role(Role::Main)
        .handoff_at
}

fn post_tool_use(agent: &str) -> Result<Option<Value>, String> {
    let input = input()?;
    let tool = input["tool_name"].as_str().unwrap_or_default();
    if !main_reload::loads_main_skill(tool, &input["tool_input"]) {
        return Ok(None);
    }
    if let Some(main) = MainSession::of(&input, agent) {
        let fingerprint = claude_files::role_fingerprint(Role::Main);
        let tools = fold_daemon::mcp::tool_schema_hashes();
        main.loads(Current {
            fingerprint: &fingerprint,
            tools: &tools,
        });
    }
    Ok(None)
}

/// Claude Code reads a deny decision from this hook even where no permission rule could express it: its path rules cannot deny a folder but one folder below it, and they would bind the human's own sessions too, while this hook runs for agents only.
fn pre_tool_use(options: &HookOptions, agent: &str) -> Result<Option<Value>, String> {
    let ask = |root: &Path, workspace: &str| {
        checkout_answer(
            root,
            workspace,
            agent,
            shared_project::caller_uid(),
            |body| {
                let config = ClientConfig::running(socket(options, &Dirs::from_env())?);
                exchange(config, ANSWER_TIMEOUT, "/api/v1/hooks/edit", body)
            },
        )
    };
    let start = std::env::var_os(START_DIR_ENV)
        .filter(|dir| !dir.is_empty())
        .map(PathBuf::from);
    edit_decision(io::stdin().lock(), MAX_EDIT_INPUT, start.as_deref(), ask)
}

/// Whether `agent` may edit the review checkout `workspace` of the project folder `root`, for the user `caller_uid`: `None` when it may, else the reason. `send` asks the caller's own daemon; in a project that another user owns it is never called and the reason is the line of [`owner_line`].
fn checkout_answer(
    root: &Path,
    workspace: &str,
    agent: &str,
    caller_uid: u32,
    send: impl FnOnce(&Value) -> Result<Value, String>,
) -> Result<Option<String>, String> {
    if let Some(owner) = other_owner(shared_project::locate_as(root, caller_uid)) {
        return Ok(Some(owner_line(&owner)));
    }
    let answer = send(&json!({
        "cwd": root.to_str().ok_or(codes::INVALID_REQUEST)?,
        "agent": agent,
        "workspace": workspace,
    }))?;
    match answer["allowed"].as_bool() {
        Some(true) => Ok(None),
        Some(false) => Ok(Some(
            answer["reason"]
                .as_str()
                .unwrap_or("fold refused the edit")
                .to_owned(),
        )),
        None => Err(codes::INTERNAL_ERROR.to_owned()),
    }
}

/// What the edit guard needs from the tool input. The content of a large `Write` is skipped while reading, so the input's size never hides the path from the guard.
#[derive(Default)]
struct EditTarget {
    cwd: Option<String>,
    tool: Option<String>,
    file: Option<String>,
    command: Option<String>,
}

impl<'de> serde::Deserialize<'de> for EditTarget {
    fn deserialize<D: serde::Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        struct Fields;
        impl<'de> serde::de::Visitor<'de> for Fields {
            type Value = EditTarget;
            fn expecting(&self, f: &mut std::fmt::Formatter) -> std::fmt::Result {
                f.write_str("a JSON object")
            }
            fn visit_map<A: serde::de::MapAccess<'de>>(
                self,
                mut map: A,
            ) -> Result<EditTarget, A::Error> {
                let mut target = EditTarget::default();
                while let Some(key) = map.next_key::<String>()? {
                    match key.as_str() {
                        "cwd" => target.cwd = map.next_value::<Option<String>>()?,
                        "tool_name" => target.tool = map.next_value::<Option<String>>()?,
                        "tool_input" => {
                            let input = map.next_value::<ToolInput>()?;
                            target.file = input.file;
                            target.command = input.command;
                        }
                        _ => {
                            map.next_value::<serde::de::IgnoredAny>()?;
                        }
                    }
                }
                Ok(target)
            }
        }
        deserializer.deserialize_map(Fields)
    }
}

#[derive(Default)]
struct ToolInput {
    file: Option<String>,
    command: Option<String>,
}

impl<'de> serde::Deserialize<'de> for ToolInput {
    fn deserialize<D: serde::Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        struct Fields;
        impl<'de> serde::de::Visitor<'de> for Fields {
            type Value = ToolInput;
            fn expecting(&self, f: &mut std::fmt::Formatter) -> std::fmt::Result {
                f.write_str("a JSON object")
            }
            fn visit_map<A: serde::de::MapAccess<'de>>(
                self,
                mut map: A,
            ) -> Result<ToolInput, A::Error> {
                let (mut file, mut notebook, mut command) = (None, None, None);
                while let Some(key) = map.next_key::<String>()? {
                    match key.as_str() {
                        "file_path" => file = map.next_value::<Option<String>>()?,
                        "notebook_path" => notebook = map.next_value::<Option<String>>()?,
                        "command" => command = map.next_value::<Option<String>>()?,
                        _ => {
                            map.next_value::<serde::de::IgnoredAny>()?;
                        }
                    }
                }
                Ok(ToolInput {
                    file: file.or(notebook),
                    command,
                })
            }
            fn visit_unit<E>(self) -> Result<ToolInput, E> {
                Ok(ToolInput::default())
            }
        }
        deserializer.deserialize_any(Fields)
    }
}

/// The guard's answer for one tool input. Input past `limit` bytes cannot be read to its end, so it is denied rather than left without a decision. `ask` gives the daemon's answer for a review checkout: `None` when the session may edit there, else the reason it may not. A daemon that cannot answer denies the edit too, since an error here would leave the decision to Claude Code's own rules. A shell tool's command is judged only for a worker with a start folder `start`.
fn edit_decision(
    input: impl Read,
    limit: u64,
    start: Option<&Path>,
    ask: impl FnOnce(&Path, &str) -> Result<Option<String>, String>,
) -> Result<Option<Value>, String> {
    let mut input = input.take(limit);
    let target = match serde_json::from_reader::<_, EditTarget>(&mut input) {
        Ok(target) => target,
        Err(_) if input.limit() == 0 => {
            return Ok(Some(deny(
                "the tool input is too large for fold to check; make the edit in smaller parts inside your workspace under .fold/ws/",
            )));
        }
        Err(_) => return Err(codes::INVALID_REQUEST.to_owned()),
    };
    let cwd = target.cwd.ok_or(codes::INVALID_REQUEST)?;
    if let (Some(start), Some(tool)) = (start, target.tool.as_deref())
        && SHELL_TOOLS.split('|').any(|shell| shell == tool)
    {
        let command = target.command.unwrap_or_default();
        return Ok(shell_guard(Path::new(&cwd), &command, start).map(|reason| deny(&reason)));
    }
    let Some(file) = target.file else {
        return Ok(None);
    };
    let reason = match edit_guard(Path::new(&cwd), Path::new(&file)) {
        EditGuard::Allow => return Ok(None),
        EditGuard::Deny(reason) => reason,
        EditGuard::Shared(path) => format!(
            "{path} is a shared file of the project folder, and no edit tool changes it: {}.",
            shared_step(&starter_of(start))
        ),
        EditGuard::AskDaemon { root, workspace } => match ask(&root, &workspace) {
            Ok(None) => return Ok(None),
            Ok(Some(reason)) => reason,
            Err(code) => format!(
                "fold could not check that this review checkout is yours ({code}); try the edit again once the fold daemon runs"
            ),
        },
    };
    Ok(Some(deny(&reason)))
}

fn deny(reason: &str) -> Value {
    json!({
        "hookSpecificOutput": {
            "hookEventName": "PreToolUse",
            "permissionDecision": "deny",
            "permissionDecisionReason": reason,
        }
    })
}

/// What the edit guard decides for one file before it asks the daemon anything.
#[derive(Debug, PartialEq, Eq)]
enum EditGuard {
    Allow,
    Deny(String),
    /// The file is the shared path `Shared.0` of the project or lies inside it, in the project folder or through a workspace's link.
    Shared(String),
    /// The file is in the review checkout `workspace`, a path relative to the project folder `root`; only the daemon knows whose it is.
    AskDaemon {
        root: PathBuf,
        workspace: String,
    },
}

/// The batch checkouts' directories start with this below `.fold/ws/`; every other `review-` directory is the checkout of one proposal.
const BATCH_CHECKOUT_PREFIX: &str = "review-rb-";

/// The standing of the session a guard judges. A hook judges only a session whose agent fold named (`FOLD_AGENT`), and fold gives every worker it supervises a start folder except the main agent, so a session without one is the main agent that `fld claude` starts or the supervised main. The shared-file policy refuses every worker with a start folder alike, so each counts as a short-lived worker.
fn starter_of(start: Option<&Path>) -> Starter {
    if start.is_some() {
        Starter::ShortLived
    } else {
        Starter::MainAgent
    }
}

/// The step that a refusal of a change to a shared path names for `starter`, chosen by the shared-file policy: the main agent, which it admits, calls `change_shared_file`; every other actor gets the policy's hint.
fn shared_step(starter: &Starter) -> String {
    match policy::can_change_shared_file(starter) {
        Ok(()) => "call change_shared_file to change it".to_owned(),
        Err(denied) => format!("{}, and name the path and the change", denied.hint()),
    }
}

/// What the guard decides for `file`. Inside the fold project that holds `cwd`, an agent changes files only inside one workspace below `.fold/ws/`: the project folder is main, which changes only through integration, and the rest of `.fold/` is fold's data. A shared path of the project, or a path inside a shared folder, is refused with its own step (see [`shared_step`]). A review checkout of one proposal is edited only by the reviewer it belongs to, which the daemon decides, and a batch checkout never, because its files mix every member's work and never become a version. A path outside the project is left to Claude Code's own rules. `..` and the symlinks of the folders that exist are resolved first, so neither leads into or out of a workspace unseen.
fn edit_guard(cwd: &Path, file: &Path) -> EditGuard {
    let Some((root, inside)) = std::fs::canonicalize(cwd).ok().and_then(|cwd| {
        let root = project_root_at_or_above(&cwd)?;
        let target = resolve(&cwd.join(file));
        let inside = target.strip_prefix(&root).ok()?.to_path_buf();
        Some((root, inside))
    }) else {
        return EditGuard::Allow;
    };
    let below = inside
        .strip_prefix(fold_core::layout::WS_DIR)
        .ok()
        .filter(|below| below.components().count() >= 2);
    let Some(dir) = below
        .and_then(|below| below.components().next())
        .and_then(|first| first.as_os_str().to_str())
    else {
        if let Some(path) = shared_path_of(&root, &root.join(&inside)) {
            return EditGuard::Shared(path);
        }
        return EditGuard::Deny(
            "the project folder is fold main and changes only through integration; edit the file in your own workspace under .fold/ws/".to_owned(),
        );
    };
    if dir.starts_with(BATCH_CHECKOUT_PREFIX) {
        return EditGuard::Deny(
            "a batch checkout mixes every member and never becomes a version; call create_review_checkout for the member you fix and edit there".to_owned(),
        );
    }
    if dir.starts_with("review-") {
        return EditGuard::AskDaemon {
            root,
            workspace: format!("{}/{dir}", fold_core::layout::WS_DIR),
        };
    }
    EditGuard::Allow
}

/// The reason to refuse a shell command that would run in `cwd`, for a worker whose start folder is `start`; `None` lets it run. In its own project a worker's shell runs only in its start folder or in a directory below `.fold/ws/<workspace>/`, so a relative path of the command without `..` never lands in the project folder or in fold's data; the start folder lies inside the project folder, so a path with `..`, or a command that changes into the project folder from the start folder, still reaches it. A command that starts with `cd` into such a directory followed by `&&` runs there, which lets a shell that ended up elsewhere move back. Both paths are followed to their real paths first, so a symbolic link into the project folder counts as the project folder. A `cwd` outside the project is left to Claude Code's own rules. Where a command may run, it is refused still when it names a shared path as a write target in a common form (see [`shared_write`]); every other path it names is left to the worker, so only Claude Code's sandbox can refuse every write.
fn shell_guard(cwd: &Path, command: &str, start: &Path) -> Option<String> {
    let start = std::fs::canonicalize(start).ok()?;
    let root = project_root_at_or_above(&start)?;
    let cwd = std::fs::canonicalize(cwd).ok()?;
    let allowed = |dir: &Path| {
        !dir.starts_with(&root)
            || dir.starts_with(&start)
            || dir
                .strip_prefix(&root)
                .ok()
                .and_then(|inside| inside.strip_prefix(fold_core::layout::WS_DIR).ok())
                .is_some_and(|below| below.components().next().is_some())
    };
    let moves_back = || {
        leading_cd(command)
            .and_then(|target| std::fs::canonicalize(cwd.join(target)).ok())
            .is_some_and(|target| target.starts_with(&root) && allowed(&target))
    };
    if allowed(&cwd) || moves_back() {
        return shared_write(&root, &cwd, command).map(|path| {
            format!(
                "this command writes to {path}, a shared file of the project folder that your workspace links to; workers only read shared files, and a change there cannot be undone: {}.",
                shared_step(&Starter::ShortLived)
            )
        });
    }
    Some(format!(
        "fold runs your shell commands only in your workspace under .fold/ws/ or in your start folder {}: the project folder is fold main and changes only through integration. Run the command again as cd '<absolute path of your workspace>' && <command>.",
        start.display()
    ))
}

/// The shared path of the project at `root` that `command`, run in `cwd`, names as a write target in one of the forms [`crate::shell_targets::write_targets`] reads, through a workspace's link or by its path in the project folder. A net for the common mistakes, not a boundary.
fn shared_write(root: &Path, cwd: &Path, command: &str) -> Option<String> {
    let shared = shared_paths(root);
    if shared.is_empty() {
        return None;
    }
    crate::shell_targets::write_targets(command)
        .into_iter()
        .find_map(|(dir, target)| {
            let base = dir.map_or_else(|| cwd.to_path_buf(), |dir| cwd.join(dir));
            shared_path_in(root, &shared, &resolve(&base.join(target)))
        })
}

/// The shared paths of the project at `root`; none when the list cannot be read.
fn shared_paths(root: &Path) -> Vec<RepoPath> {
    fold_vcs::shared::read_shared(&ProjectPaths::new(root).fold_dir()).unwrap_or_default()
}

/// The shared path of `shared` that the resolved path `real` is or lies inside.
fn shared_path_in(root: &Path, shared: &[RepoPath], real: &Path) -> Option<String> {
    shared
        .iter()
        .find(|path| real.starts_with(root.join(path.to_string())))
        .map(ToString::to_string)
}

/// The shared path of the project at `root` that the resolved path `real` is or lies inside.
fn shared_path_of(root: &Path, real: &Path) -> Option<String> {
    shared_path_in(root, &shared_paths(root), real)
}

/// The folder of a command that starts with `cd <folder>`, alone or followed by `&&`: one word, bare or in quotes, that holds no expansion, so the folder is the one the shell goes to. `None` for every other command.
fn leading_cd(command: &str) -> Option<&str> {
    let rest = command.trim_start().strip_prefix("cd")?;
    let rest = rest.strip_prefix([' ', '\t'])?.trim_start();
    let (folder, after) = match rest.chars().next()? {
        quote @ ('\'' | '"') => {
            let end = rest[1..].find(quote)? + 1;
            let folder = &rest[1..end];
            if quote == '"' && folder.contains(['$', '`', '\\']) {
                return None;
            }
            (folder, &rest[end + 1..])
        }
        _ => {
            let end = rest
                .find(|c: char| c.is_whitespace() || "&;|<>()".contains(c))
                .unwrap_or(rest.len());
            let folder = &rest[..end];
            if folder.contains(['$', '`', '\\', '\'', '"', '*', '?', '[', '{', '~']) {
                return None;
            }
            (folder, &rest[end..])
        }
    };
    let after = after.trim_start();
    (!folder.is_empty() && (after.is_empty() || after.starts_with("&&"))).then_some(folder)
}

/// `path` with `.` and `..` removed and its longest existing ancestor replaced by its canonical form. A `..` follows the symlinks before it, as the operating system does, so `link/..` is the parent of the link's target.
fn resolve(path: &Path) -> PathBuf {
    let mut lexical = PathBuf::new();
    for component in path.components() {
        match component {
            Component::ParentDir => {
                if let Ok(canonical) = std::fs::canonicalize(&lexical) {
                    lexical = canonical;
                }
                lexical.pop();
            }
            Component::CurDir => {}
            other => lexical.push(other),
        }
    }
    let mut rest = Vec::new();
    let mut existing = lexical.as_path();
    loop {
        if let Ok(canonical) = std::fs::canonicalize(existing) {
            return rest
                .iter()
                .rev()
                .fold(canonical, |path, name| path.join(name));
        }
        match (existing.parent(), existing.file_name()) {
            (Some(parent), Some(name)) => {
                rest.push(name.to_owned());
                existing = parent;
            }
            _ => return lexical,
        }
    }
}

fn socket(options: &HookOptions, dirs: &Dirs) -> Result<PathBuf, String> {
    let socket = serve::socket_path(options.socket.as_deref(), dirs)
        .map_err(|error| error.code().unwrap_or(codes::INVALID_CONFIG).to_owned())?
        .ok_or(codes::RUNTIME_DIR_MISSING)?;
    std::path::absolute(&socket).map_err(|_| codes::INVALID_REQUEST.to_owned())
}

/// Connects first within `connect_timeout`, starting the daemon when `config` allows it, then posts `body` over a connection of its own. The runtime is dropped without waiting, so a daemon start that outlives its timeout never holds the hook.
fn exchange(
    config: ClientConfig,
    connect_timeout: Duration,
    path: &str,
    body: &Value,
) -> Result<Value, String> {
    let runtime = serve::current_thread_runtime().map_err(|_| codes::INTERNAL_ERROR)?;
    let outcome = runtime.block_on(async {
        match tokio::time::timeout(connect_timeout, daemon_client::connect(&config)).await {
            Ok(Ok(_stream)) => {}
            Ok(Err(error)) => return Err(client_code(&error)),
            Err(_) => return Err(codes::DAEMON_UNREACHABLE),
        }
        let running = ClientConfig {
            fold_exe: None,
            ..config
        };
        // A hook has no person to answer, so it never asks.
        let human = crate::fold_name::known(&serve::Dirs::from_env())
            .ok()
            .map(|found| found.name);
        let client = DaemonClient::new(running, human);
        match tokio::time::timeout(
            ANSWER_TIMEOUT,
            client.request(Method::POST, path, Some(body)),
        )
        .await
        {
            Ok(Ok(response)) => Ok(response),
            Ok(Err(error)) => Err(client_code(&error)),
            Err(_) => Err(codes::DAEMON_UNREACHABLE),
        }
    });
    runtime.shutdown_background();
    let response = outcome?;
    if response.is_success() {
        return Ok(response.body);
    }
    Err(response
        .refusal()
        .code
        .unwrap_or_else(|| codes::INTERNAL_ERROR.to_owned()))
}

fn client_code(error: &ClientError) -> &'static str {
    match error {
        ClientError::HumanUnknown => codes::HUMAN_NAME_REQUIRED,
        ClientError::HumanInvalid => codes::INVALID_NAME,
        ClientError::RuntimeDirMissing => codes::RUNTIME_DIR_MISSING,
        ClientError::NoDaemon { .. }
        | ClientError::StartTimeout { .. }
        | ClientError::StartFailed
        | ClientError::Io { .. }
        | ClientError::Http(_)
        | ClientError::Body => codes::DAEMON_UNREACHABLE,
        ClientError::ForeignPeer { .. } => codes::PROJECT_NOT_SHARED,
    }
}

#[cfg(test)]
mod tests {
    use std::os::unix::fs::symlink;

    use super::*;

    /// The local refusal alone, a shared path by its name: a review checkout that the daemon would decide counts as not refused here.
    fn edit_refusal(cwd: &Path, file: &Path) -> Option<String> {
        match edit_guard(cwd, file) {
            EditGuard::Deny(reason) | EditGuard::Shared(reason) => Some(reason),
            EditGuard::Allow | EditGuard::AskDaemon { .. } => None,
        }
    }

    fn no_daemon(_: &Path, _: &str) -> Result<Option<String>, String> {
        Err(codes::DAEMON_UNREACHABLE.to_owned())
    }

    #[test]
    fn an_agent_edits_only_inside_a_workspace_of_the_project() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path().join("app");
        std::fs::create_dir_all(root.join(".fold/ws/t-1/src")).unwrap();
        std::fs::write(root.join(".fold/fold.db"), "").unwrap();
        std::fs::create_dir_all(root.join("src")).unwrap();
        symlink(root.join("src"), root.join(".fold/ws/t-1/escape")).unwrap();
        let refused = |cwd: &Path, file: &str| edit_refusal(cwd, Path::new(file)).is_some();

        for allowed in [
            ".fold/ws/t-1/src/lib.rs",
            ".fold/ws/t-1/new/deep/file.rs",
            "./.fold/ws/t-1/x",
        ] {
            assert!(!refused(&root, allowed), "{allowed}");
        }
        for denied in [
            "src/lib.rs",
            "README.md",
            ".gitignore",
            ".git/config",
            ".claude/settings.json",
            ".fold/config.toml",
            ".fold/ws/loose.txt",
            ".fold/ws/t-1/../../config.toml",
            ".fold/ws/t-1/escape/lib.rs",
        ] {
            assert!(refused(&root, denied), "{denied}");
        }
        let absolute = root.join("src/lib.rs");
        assert!(refused(&root, absolute.to_str().unwrap()));
        // From inside a workspace the project is the same, and a path outside it is Claude Code's to decide.
        let workspace = root.join(".fold/ws/t-1");
        assert!(!refused(&workspace, "src/lib.rs"));
        assert!(refused(&workspace, "../../../src/lib.rs"));
        assert!(!refused(
            &root,
            dir.path().join("elsewhere.txt").to_str().unwrap()
        ));
        assert!(!refused(dir.path(), "app/src/lib.rs"));
        assert!(!refused(&dir.path().join("missing"), "x"));
    }

    #[test]
    fn dot_dot_follows_the_symlink_before_it() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path().join("app");
        std::fs::create_dir_all(root.join(".fold/ws/t-1")).unwrap();
        std::fs::write(root.join(".fold/fold.db"), "").unwrap();
        std::fs::write(root.join("README.md"), "").unwrap();
        // `link` leads to a folder below the project folder, so `link/..` is the project folder.
        let below = root.join("sub/deeper");
        std::fs::create_dir_all(&below).unwrap();
        symlink(&below, root.join(".fold/ws/t-1/link")).unwrap();
        let outside = dir.path().join("outside/deep");
        std::fs::create_dir_all(&outside).unwrap();
        symlink(&outside, root.join(".fold/ws/t-1/away")).unwrap();
        let workspace = root.join(".fold/ws/t-1");

        // Lexically `link/../README.md` is inside the workspace; the operating system writes to `sub/README.md` of main.
        assert!(edit_refusal(&workspace, Path::new("link/../README.md")).is_some());
        assert!(edit_refusal(&workspace, Path::new("link/../../README.md")).is_some());
        // Lexically `inner/../../x` leaves the workspace; really `inner` is two levels down and the file stays in it.
        std::fs::create_dir_all(workspace.join("a/b")).unwrap();
        symlink(workspace.join("a/b"), workspace.join("inner")).unwrap();
        assert!(edit_refusal(&workspace, Path::new("inner/../../x")).is_none());
        assert!(edit_refusal(&root, Path::new(".fold/ws/t-1/link/../../README.md")).is_some());
        // `away/..` leaves the project; Claude Code's own rules decide there.
        assert!(edit_refusal(&workspace, Path::new("away/../x")).is_none());
        // `sub/..` is a plain folder inside main.
        assert!(edit_refusal(&root, Path::new("sub/../README.md")).is_some());
    }

    fn project_with_input(content_len: usize, file: &str) -> (tempfile::TempDir, String) {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path().join("app");
        std::fs::create_dir_all(root.join(".fold/ws/t-1")).unwrap();
        std::fs::write(root.join(".fold/fold.db"), "").unwrap();
        let input = json!({
            "tool_input": {"content": "x".repeat(content_len), "file_path": file},
            "cwd": root.to_str().unwrap(),
        });
        (dir, input.to_string())
    }

    fn denied(answer: Result<Option<Value>, String>) -> bool {
        answer
            .unwrap()
            .is_some_and(|value| value["hookSpecificOutput"]["permissionDecision"] == "deny")
    }

    #[test]
    fn a_large_write_is_judged_by_its_path() {
        let (_dir, into_main) = project_with_input(2 << 20, "README.md");
        assert!(into_main.len() > MAX_INPUT as usize);
        assert!(denied(edit_decision(
            into_main.as_bytes(),
            MAX_EDIT_INPUT,
            None,
            no_daemon
        )));

        let (_dir, into_workspace) = project_with_input(2 << 20, ".fold/ws/t-1/big.txt");
        assert!(!denied(edit_decision(
            into_workspace.as_bytes(),
            MAX_EDIT_INPUT,
            None,
            no_daemon
        )));
    }

    #[test]
    fn input_past_the_limit_is_denied_and_bad_input_is_an_error() {
        let (_dir, input) = project_with_input(1000, ".fold/ws/t-1/a.txt");
        assert!(denied(edit_decision(
            input.as_bytes(),
            100,
            None,
            no_daemon
        )));
        assert!(edit_decision(&b"not json"[..], MAX_EDIT_INPUT, None, no_daemon).is_err());
        assert!(
            edit_decision(
                &br#"{"tool_input":{}}"#[..],
                MAX_EDIT_INPUT,
                None,
                no_daemon
            )
            .is_err()
        );
        assert!(
            edit_decision(
                &br#"{"cwd":"/","tool_input":{}}"#[..],
                MAX_EDIT_INPUT,
                None,
                no_daemon
            )
            .unwrap()
            .is_none()
        );
        assert!(
            edit_decision(
                &br#"{"cwd":"/","tool_input":null}"#[..],
                MAX_EDIT_INPUT,
                None,
                no_daemon
            )
            .unwrap()
            .is_none()
        );
    }

    fn me() -> u32 {
        shared_project::caller_uid()
    }

    /// A project whose database this process's uid owns, with a recorded main session and a review checkout, so a caller of another uid sees another user's project.
    fn owned_project(mode: u32) -> (tempfile::TempDir, PathBuf) {
        use std::os::unix::fs::PermissionsExt;
        let dir = tempfile::tempdir().unwrap();
        let root = std::fs::canonicalize(dir.path()).unwrap();
        std::fs::create_dir_all(root.join(".fold/ws/review-p-1/src")).unwrap();
        std::fs::write(root.join(".fold/fold.db"), "").unwrap();
        let paths = ProjectPaths::new(&root);
        let record = paths.main_session(&AgentName::parse("main").unwrap());
        std::fs::create_dir_all(record.parent().unwrap()).unwrap();
        std::fs::write(&record, OLD_SESSION).unwrap();
        std::fs::set_permissions(&root, std::fs::Permissions::from_mode(mode)).unwrap();
        (dir, root)
    }

    const OLD_SESSION: &str = "11111111-1111-4111-8111-111111111111";
    const NEW_SESSION: &str = "22222222-2222-4222-8222-222222222222";

    fn recorded_session(root: &Path) -> String {
        let paths = ProjectPaths::new(root);
        std::fs::read_to_string(paths.main_session(&AgentName::parse("main").unwrap()))
            .unwrap()
            .trim()
            .to_owned()
    }

    fn never_sent(_: &Value) -> Result<Value, String> {
        unreachable!("this hook has nothing to send")
    }

    #[test]
    fn every_daemon_path_of_a_hook_in_another_users_project_sends_nothing() {
        let (_closed, closed) = owned_project(0o755);
        let (_open, open) = owned_project(0o775);
        let listener =
            std::os::unix::net::UnixListener::bind(open.join(".fold/fold.sock")).unwrap();
        listener.set_nonblocking(true).unwrap();
        let line = owner_line(&shared_project::user_name(me()));
        let other = me() + 1;
        for root in [&closed, &open] {
            assert_eq!(
                other_owner(shared_project::locate_as(root, other)),
                Some(shared_project::user_name(me())),
                "{}",
                root.display()
            );
            let inside = root.join(".fold/ws/review-p-1/src");
            let input = json!({"cwd": inside.to_str().unwrap(), "session_id": NEW_SESSION, "source": "clear"});
            let started = session_answer(
                &input,
                "main",
                other,
                Some(INBOX),
                no_env,
                never_sent,
                never_sent,
            )
            .unwrap()
            .unwrap();
            assert_eq!(started, session_context(&line));
            // The owner's session record stays as the owner's session left it.
            assert_eq!(recorded_session(root), OLD_SESSION);

            assert_eq!(
                stop_answer(&input, "main", other, never_sent).unwrap(),
                (None, None)
            );
            assert_eq!(compact_text(&input, "main", other, never_sent), Ok(None));

            assert_eq!(
                lost_role_block(&input, "main", other, Some(INBOX), never_sent),
                Ok(None)
            );

            assert_eq!(
                checkout_answer(root, ".fold/ws/review-p-1", "main", other, never_sent).unwrap(),
                Some(line.clone())
            );
            let edit = json!({
                "tool_input": {"file_path": ".fold/ws/review-p-1/src/lib.rs"},
                "cwd": root.to_str().unwrap(),
            })
            .to_string();
            let denied = edit_decision(edit.as_bytes(), MAX_EDIT_INPUT, None, |root, workspace| {
                checkout_answer(root, workspace, "main", other, never_sent)
            })
            .unwrap()
            .unwrap();
            assert_eq!(
                denied["hookSpecificOutput"]["permissionDecisionReason"],
                line.as_str()
            );
        }
        // Not even the owner's shared socket got a connection.
        assert_eq!(
            listener.accept().unwrap_err().kind(),
            io::ErrorKind::WouldBlock
        );
    }

    #[test]
    fn a_hook_in_the_callers_own_project_asks_the_callers_daemon() {
        let (_dir, root) = owned_project(0o755);
        assert_eq!(other_owner(shared_project::locate_as(&root, me())), None);
        let cwd = root.to_str().unwrap();
        let input = json!({"cwd": cwd, "session_id": NEW_SESSION, "source": "clear"});

        let mut sent = Vec::new();
        let started = session_answer(&input, "main", me(), None, no_env, never_sent, |body| {
            sent.push(body.clone());
            Ok(json!({"context": "fold project app"}))
        })
        .unwrap()
        .unwrap();
        assert_eq!(started, session_context("fold project app"));
        assert_eq!(
            recorded_session(&root),
            OLD_SESSION,
            "a session start moves no record"
        );

        let (decision, delivered) = stop_answer(&input, "main", me(), |body| {
            sent.push(body.clone());
            Ok(json!({"unread": 2, "reason": "2 unread", "messages": ["m-1", "m-2"]}))
        })
        .unwrap();
        assert_eq!(
            decision,
            Some(json!({"decision": "block", "reason": "2 unread"}))
        );
        assert_eq!(
            delivered,
            Some(json!({"cwd": cwd, "agent": "main", "messages": ["m-1", "m-2"]}))
        );

        let allowed = checkout_answer(&root, ".fold/ws/review-p-1", "main", me(), |body| {
            sent.push(body.clone());
            Ok(json!({"allowed": true}))
        })
        .unwrap();
        assert_eq!(allowed, None);
        // The session-start body may also carry the messaging socket of the environment.
        assert_eq!(sent.len(), 3);
        assert_eq!(
            (&sent[0]["cwd"], &sent[0]["agent"]),
            (&json!(cwd), &json!("main"))
        );
        assert_eq!(sent[1], json!({"cwd": cwd, "agent": "main"}));
        assert_eq!(
            sent[2],
            json!({"cwd": cwd, "agent": "main", "workspace": ".fold/ws/review-p-1"})
        );
    }

    const INBOX: &str = "/run/claude/old-window.sock";

    #[test]
    fn a_prompt_is_blocked_only_when_the_daemon_says_its_window_lost_the_role() {
        let (_dir, root) = owned_project(0o755);
        let cwd = root.to_str().unwrap();
        let input = json!({"cwd": cwd, "session_id": OLD_SESSION, "prompt": "go on"});
        let lost_at = 1_792_775_503_162_i64;

        let mut sent = None;
        let block = lost_role_block(&input, "main", me(), Some(INBOX), |body| {
            sent = Some(body.clone());
            Ok(json!({"lost": true, "lost_at": lost_at}))
        })
        .unwrap();
        assert_eq!(
            block,
            Some(json!({
                "decision": "block",
                "reason": "This window lost the main role at 17:11 UTC; close it and continue in the new session",
            }))
        );
        assert_eq!(
            sent,
            Some(json!({"cwd": cwd, "agent": "main", "socket": INBOX, "session_id": OLD_SESSION}))
        );

        let kept = lost_role_block(&input, "main", me(), Some(INBOX), |_| {
            Ok(json!({"lost": false, "lost_at": null}))
        });
        assert_eq!(kept, Ok(None));
        assert_eq!(
            lost_role_block(&input, "main", me(), None, never_sent),
            Ok(None),
            "no inbox, no question"
        );
        let down = lost_role_block(&input, "main", me(), Some(INBOX), |_| {
            Err(codes::DAEMON_UNREACHABLE.to_owned())
        });
        assert_eq!(down, Err(codes::DAEMON_UNREACHABLE.to_owned()));
        for answer in [
            json!({}),
            json!({"lost": true}),
            json!({"lost": true, "lost_at": null}),
            json!({"lost": true, "lost_at": i64::MAX}),
        ] {
            assert_eq!(
                lost_role_block(&input, "main", me(), Some(INBOX), |_| Ok(answer.clone())),
                Err(codes::INTERNAL_ERROR.to_owned()),
                "{answer}"
            );
        }
    }

    #[test]
    fn a_session_start_moves_no_record_and_marks_a_continuation_only_in_a_window_that_kept_the_role()
     {
        let (_dir, root) = owned_project(0o755);
        let paths = ProjectPaths::new(&root);
        let main = AgentName::parse("main").unwrap();
        let fingerprint = paths.main_session_fingerprint(&main);
        let marker = continuation_marker(&paths, &main);
        let cwd = root.to_str().unwrap();
        // The record, the fingerprint and the marker after a start of `agent` from `source` whose question about the role gets `answer`, with the question, when one was asked.
        let start =
            |agent: &str, source: &str, inbox: Option<&str>, answer: Result<Value, String>| {
                std::fs::write(paths.main_session(&main), OLD_SESSION).unwrap();
                std::fs::write(&fingerprint, format!("{OLD_SESSION} aaaa\n")).unwrap();
                let _ = std::fs::remove_file(&marker);
                let input = json!({"cwd": cwd, "session_id": NEW_SESSION, "source": source});
                let mut asked = None;
                let started = session_answer(
                    &input,
                    agent,
                    me(),
                    inbox,
                    no_env,
                    |body| {
                        asked = Some(body.clone());
                        answer
                    },
                    |_| Ok(json!({"context": "fold project app"})),
                );
                assert_eq!(started, Ok(Some(session_context("fold project app"))));
                let loaded = std::fs::read_to_string(&fingerprint).unwrap();
                assert_eq!(loaded, format!("{OLD_SESSION} aaaa\n"), "{source}");
                assert_eq!(recorded_session(&root), OLD_SESSION, "{source}");
                (std::fs::read_to_string(&marker).ok(), asked)
            };
        let marked = || Some(NEW_SESSION.to_owned());
        let question =
            json!({"cwd": cwd, "agent": "main", "socket": INBOX, "session_id": NEW_SESSION});

        let lost = json!({"lost": true, "lost_at": 1_792_775_503_162_i64});
        let (mark, asked) = start("main", "clear", Some(INBOX), Ok(lost));
        assert_eq!(mark, None, "a lost window marks nothing");
        assert_eq!(asked, Some(question.clone()));

        for source in ["clear", "compact"] {
            for answer in [
                Ok(json!({"lost": false, "lost_at": null})),
                Ok(json!({})),
                Err(codes::DAEMON_UNREACHABLE.to_owned()),
            ] {
                let (mark, asked) = start("main", source, Some(INBOX), answer.clone());
                assert_eq!(mark, marked(), "{source} {answer:?}");
                assert_eq!(asked, Some(question.clone()), "{source} {answer:?}");
            }
        }

        let (mark, asked) = start("main", "clear", None, Ok(json!({})));
        assert_eq!(mark, marked());
        assert_eq!(asked, None, "no inbox, no question");

        for source in ["startup", "resume"] {
            let (mark, asked) = start("main", source, Some(INBOX), Ok(json!({})));
            assert_eq!(mark, None, "{source}");
            assert_eq!(asked, None, "{source} needs no question");
        }

        let (mark, asked) = start("frontend", "clear", Some(INBOX), Ok(json!({})));
        assert_eq!(mark, None);
        assert_eq!(asked, None, "an agent without a record asks nothing");
    }

    /// The record, the fingerprint record's session and the marker after a prompt in `session`.
    fn prompted(root: &Path, session: &str) -> (String, String, bool) {
        let paths = ProjectPaths::new(root);
        let main = AgentName::parse("main").unwrap();
        follow_prompt(
            &json!({"cwd": root.to_str().unwrap(), "session_id": session, "prompt": "go on"}),
            "main",
        );
        let loaded = std::fs::read_to_string(paths.main_session_fingerprint(&main)).unwrap();
        (
            recorded_session(root),
            loaded.split_whitespace().next().unwrap().to_owned(),
            continuation_marker(&paths, &main).exists(),
        )
    }

    #[test]
    fn the_first_prompt_moves_the_record_and_a_continued_session_takes_the_fingerprint() {
        const THIRD: &str = "33333333-3333-4333-8333-333333333333";
        let (_dir, root) = owned_project(0o755);
        let paths = ProjectPaths::new(&root);
        let main = AgentName::parse("main").unwrap();
        let fingerprint = paths.main_session_fingerprint(&main);
        std::fs::write(&fingerprint, format!("{OLD_SESSION} aaaa\n")).unwrap();
        let marker = continuation_marker(&paths, &main);
        let old = || OLD_SESSION.to_owned();
        let new = || NEW_SESSION.to_owned();

        // A prompt in the recorded session moves nothing.
        assert_eq!(prompted(&root, OLD_SESSION), (old(), old(), false));
        // A session the user opened with /resume takes the record at its prompt, not the fingerprint.
        assert_eq!(prompted(&root, NEW_SESSION), (new(), old(), false));
        // A session that continues after /clear takes both, and its mark ends.
        std::fs::write(&marker, THIRD).unwrap();
        assert_eq!(prompted(&root, THIRD), (THIRD.to_owned(), old(), false));
        std::fs::write(paths.main_session(&main), OLD_SESSION).unwrap();
        std::fs::write(&marker, THIRD).unwrap();
        assert_eq!(
            prompted(&root, THIRD),
            (THIRD.to_owned(), THIRD.to_owned(), false)
        );
        // A mark of another session moves no fingerprint, and the move ends it.
        std::fs::write(&marker, OLD_SESSION).unwrap();
        assert_eq!(
            prompted(&root, NEW_SESSION),
            (new(), THIRD.to_owned(), false)
        );
        // A prompt that is not a session id moves nothing.
        assert_eq!(
            prompted(&root, "not an id"),
            (new(), THIRD.to_owned(), false)
        );
    }

    #[test]
    fn a_compaction_under_the_recorded_id_leaves_no_mark_for_a_later_resume() {
        let (_dir, root) = owned_project(0o755);
        let paths = ProjectPaths::new(&root);
        let main = AgentName::parse("main").unwrap();
        let input =
            json!({"cwd": root.to_str().unwrap(), "session_id": OLD_SESSION, "source": "compact"});
        mark_continuation(&input, "main", || {
            unreachable!("the recorded session needs no question about the role")
        });
        assert!(!continuation_marker(&paths, &main).exists());
        // `fld new` then records a new session, and the user opens the compacted one with /resume: it takes the record, never the new session's fingerprint.
        std::fs::write(paths.main_session(&main), NEW_SESSION).unwrap();
        std::fs::write(
            paths.main_session_fingerprint(&main),
            format!("{NEW_SESSION} aaaa\n"),
        )
        .unwrap();
        assert_eq!(
            prompted(&root, OLD_SESSION),
            (OLD_SESSION.to_owned(), NEW_SESSION.to_owned(), false)
        );
    }

    #[test]
    fn a_record_left_in_a_project_with_a_supervised_main_counts_as_none() {
        let (_dir, root) = owned_project(0o755);
        let input = json!({"cwd": root.to_str().unwrap(), "session_id": OLD_SESSION});
        assert!(main_record(&input, "main").is_some());
        std::fs::write(
            ProjectPaths::new(&root).config(),
            "[main]\nsupervised = true\n",
        )
        .unwrap();
        assert!(main_record(&input, "main").is_none());
        assert_eq!(compact_text(&input, "main", me(), never_sent), Ok(None));
    }

    #[test]
    fn a_review_checkout_is_the_daemons_to_decide_and_a_batch_checkout_is_never_edited() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path().join("app");
        for ws in ["review-p-1", "review-p-1-2", "review-rb-2", "t-1"] {
            std::fs::create_dir_all(root.join(".fold/ws").join(ws)).unwrap();
        }
        std::fs::write(root.join(".fold/fold.db"), "").unwrap();
        let root = std::fs::canonicalize(&root).unwrap();
        let checkout = root.join(".fold/ws/review-p-1");

        for (cwd, file, workspace) in [
            (
                &root,
                ".fold/ws/review-p-1/src/lib.rs",
                ".fold/ws/review-p-1",
            ),
            (
                &root,
                ".fold/ws/review-p-1-2/new/file.rs",
                ".fold/ws/review-p-1-2",
            ),
            (&checkout, "src/lib.rs", ".fold/ws/review-p-1"),
        ] {
            assert_eq!(
                edit_guard(cwd, Path::new(file)),
                EditGuard::AskDaemon {
                    root: root.clone(),
                    workspace: workspace.to_owned()
                },
                "{file}"
            );
        }
        assert!(matches!(
            edit_guard(&root, Path::new(".fold/ws/review-rb-2/src/lib.rs")),
            EditGuard::Deny(reason) if reason.contains("create_review_checkout")
        ));
        assert_eq!(
            edit_guard(&root, Path::new(".fold/ws/t-1/src/lib.rs")),
            EditGuard::Allow
        );
        assert!(matches!(
            edit_guard(&checkout, Path::new("../../../src/lib.rs")),
            EditGuard::Deny(_)
        ));

        let input = json!({
            "tool_input": {"file_path": ".fold/ws/review-p-1/src/lib.rs"},
            "cwd": root.to_str().unwrap(),
        })
        .to_string();
        let mut asked = None;
        let answer = edit_decision(input.as_bytes(), MAX_EDIT_INPUT, None, |root, workspace| {
            asked = Some((root.to_path_buf(), workspace.to_owned()));
            Ok(None)
        });
        assert!(!denied(answer));
        assert_eq!(
            asked,
            Some((root.clone(), ".fold/ws/review-p-1".to_owned()))
        );
        let refused = edit_decision(input.as_bytes(), MAX_EDIT_INPUT, None, |_, _| {
            Ok(Some(
                "this review checkout belongs to another reviewer".to_owned(),
            ))
        })
        .unwrap()
        .unwrap();
        assert_eq!(
            refused["hookSpecificOutput"]["permissionDecisionReason"],
            "this review checkout belongs to another reviewer"
        );
        // A daemon that cannot answer denies the edit; an error would leave it to Claude Code.
        let unreachable = edit_decision(input.as_bytes(), MAX_EDIT_INPUT, None, no_daemon)
            .unwrap()
            .unwrap();
        assert_eq!(
            unreachable["hookSpecificOutput"]["permissionDecision"],
            "deny"
        );
        assert!(
            unreachable["hookSpecificOutput"]["permissionDecisionReason"]
                .as_str()
                .unwrap()
                .contains(codes::DAEMON_UNREACHABLE)
        );
    }

    fn shell_input(cwd: &Path, tool: &str, command: &str) -> String {
        json!({
            "tool_name": tool,
            "tool_input": {"command": command, "description": "x"},
            "cwd": cwd.to_str().unwrap(),
        })
        .to_string()
    }

    #[test]
    fn a_confined_worker_runs_shell_commands_only_in_a_workspace_or_its_start_folder() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path().join("app");
        let start = root.join(".fold/workers/web-worker/start");
        for folder in [".fold/ws/t-1/src", ".fold/ws/review-rb-2", "src", "design"] {
            std::fs::create_dir_all(root.join(folder)).unwrap();
        }
        std::fs::create_dir_all(&start).unwrap();
        std::fs::write(root.join(".fold/fold.db"), "").unwrap();
        // A link in a workspace that leads into the project folder, as a shared reference folder is.
        symlink(root.join("design"), root.join(".fold/ws/t-1/design")).unwrap();
        let workspace = root.join(".fold/ws/t-1");
        let refused = |cwd: &Path, command: &str| shell_guard(cwd, command, &start).is_some();

        for cwd in [
            start.clone(),
            workspace.clone(),
            workspace.join("src"),
            root.join(".fold/ws/review-rb-2"),
            dir.path().to_path_buf(),
        ] {
            assert!(!refused(&cwd, "touch x"), "{}", cwd.display());
        }
        for cwd in [
            root.clone(),
            root.join("src"),
            root.join(".fold"),
            root.join(".fold/ws"),
            root.join(".fold/workers/web-worker"),
            workspace.join("design"),
        ] {
            assert!(refused(&cwd, "touch x"), "{}", cwd.display());
        }
        let back = format!("cd '{}' && touch x", workspace.display());
        assert!(!refused(&root, &back));
        assert!(!refused(&root, &format!("cd {}", workspace.display())));
        assert!(!refused(&root, "cd .fold/ws/t-1 && cargo test"));
        assert!(!refused(&root, "cd \".fold/ws/t-1/src\" && ls"));
        for command in [
            format!("cd '{}'; touch x", workspace.display()),
            format!("cd '{}' || touch x", workspace.display()),
            "cd src && touch x".to_owned(),
            "cd $HOME && touch x".to_owned(),
            "cd \"$WS\" && touch x".to_owned(),
            "cd .fold/ws/t-1/design && touch x".to_owned(),
            "cdx .fold/ws/t-1".to_owned(),
            "cd".to_owned(),
            "touch x".to_owned(),
        ] {
            assert!(refused(&root, &command), "{command}");
        }
        let reason = shell_guard(&root, "touch x", &start).unwrap();
        assert!(reason.contains(".fold/workers/web-worker/start"));
    }

    #[test]
    fn only_a_worker_with_a_start_folder_has_its_shell_commands_judged() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path().join("app");
        let start = root.join(".fold/workers/web-worker/start");
        std::fs::create_dir_all(&start).unwrap();
        std::fs::create_dir_all(root.join(".fold/ws/t-1")).unwrap();
        std::fs::write(root.join(".fold/fold.db"), "").unwrap();
        let in_root = shell_input(&root, "Bash", "echo > plan.md");
        assert!(denied(edit_decision(
            in_root.as_bytes(),
            MAX_EDIT_INPUT,
            Some(&start),
            no_daemon
        )));
        let monitor = shell_input(&root, "Monitor", "tail -f log");
        assert!(denied(edit_decision(
            monitor.as_bytes(),
            MAX_EDIT_INPUT,
            Some(&start),
            no_daemon
        )));
        // The main agent and a session opened by hand work in the project folder.
        assert!(!denied(edit_decision(
            in_root.as_bytes(),
            MAX_EDIT_INPUT,
            None,
            no_daemon
        )));
        let in_workspace = shell_input(&root.join(".fold/ws/t-1"), "Bash", "echo > plan.md");
        assert!(!denied(edit_decision(
            in_workspace.as_bytes(),
            MAX_EDIT_INPUT,
            Some(&start),
            no_daemon
        )));
        // A file tool is still judged by its path.
        let write = json!({
            "tool_name": "Write",
            "tool_input": {"file_path": "plan.md", "content": ""},
            "cwd": start.to_str().unwrap(),
        })
        .to_string();
        assert!(denied(edit_decision(
            write.as_bytes(),
            MAX_EDIT_INPUT,
            Some(&start),
            no_daemon
        )));
    }

    #[test]
    fn an_edit_through_a_shared_link_is_refused() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path().join("app");
        std::fs::create_dir_all(root.join(".fold/ws/t-1")).unwrap();
        std::fs::create_dir_all(root.join("design")).unwrap();
        std::fs::write(root.join("design/home.pen"), "pen").unwrap();
        std::fs::write(root.join(".fold/fold.db"), "").unwrap();
        // The link fold makes for a shared folder: its absolute target in the project folder.
        symlink(root.join("design"), root.join(".fold/ws/t-1/design")).unwrap();
        let workspace = root.join(".fold/ws/t-1");
        for file in ["design/home.pen", "design/new.pen"] {
            assert!(
                edit_refusal(&workspace, Path::new(file)).is_some(),
                "{file}"
            );
        }
        // A shell command started inside the linked folder runs in the project folder.
        let start = root.join(".fold/workers/web-worker/start");
        std::fs::create_dir_all(&start).unwrap();
        assert!(shell_guard(&workspace.join("design"), "touch x", &start).is_some());
        assert!(shell_guard(&workspace, "cat design/home.pen", &start).is_none());
    }

    #[test]
    fn an_edit_of_a_shared_file_names_the_step_of_the_actor() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path().canonicalize().unwrap().join("app");
        let workspace = root.join(".fold/ws/t-1");
        let start = root.join(".fold/workers/web-worker/start");
        for folder in [&workspace, &start, &root.join("design"), &root.join("src")] {
            std::fs::create_dir_all(folder).unwrap();
        }
        std::fs::write(root.join(".fold/fold.db"), "").unwrap();
        std::fs::write(root.join(".fold/shared"), "design\nnotes.md\n").unwrap();
        std::fs::write(root.join("notes.md"), "n").unwrap();
        symlink(root.join("design"), workspace.join("design")).unwrap();
        symlink(root.join("notes.md"), workspace.join("notes.md")).unwrap();
        let reason = |tool: &str, cwd: &Path, file: &str, start: Option<&Path>| {
            let input = json!({
                "tool_name": tool,
                "tool_input": {"file_path": file, "content": ""},
                "cwd": cwd.to_str().unwrap(),
            })
            .to_string();
            let answer = edit_decision(input.as_bytes(), MAX_EDIT_INPUT, start, no_daemon)
                .unwrap()
                .unwrap();
            assert_eq!(answer["hookSpecificOutput"]["permissionDecision"], "deny");
            answer["hookSpecificOutput"]["permissionDecisionReason"]
                .as_str()
                .unwrap()
                .to_owned()
        };
        // Through the workspace's link, an existing file and a new file of a shared folder, and by the path in the project folder.
        let targets = [
            (&workspace, "design/home.pen"),
            (&workspace, "design/new.pen"),
            (&workspace, "notes.md"),
            (&root, "design/home.pen"),
            (&root, "notes.md"),
        ];
        for tool in ["Edit", "Write"] {
            for (cwd, file) in targets {
                // A task worker, a reviewer and a lead all have a start folder.
                let worker = reason(tool, cwd, file, Some(&start));
                assert!(worker.contains("send_message"), "{tool} {file}: {worker}");
                assert!(worker.contains("name the path and the change"), "{worker}");
                assert!(!worker.contains("change_shared_file"), "{worker}");
                let main = reason(tool, cwd, file, None);
                assert!(main.contains("change_shared_file"), "{tool} {file}: {main}");
                assert!(!main.contains("send_message"), "{main}");
            }
        }
        // The shell guard gives a worker the same step.
        let shell = shell_guard(&workspace, "echo x > design/a.md", &start).unwrap();
        assert!(shell.contains(&shared_step(&starter_of(Some(&start)))));
        // Every other refusal keeps its text.
        for start in [Some(start.as_path()), None] {
            let other = reason("Edit", &root, "src/lib.rs", start);
            assert_eq!(
                other,
                "the project folder is fold main and changes only through integration; edit the file in your own workspace under .fold/ws/"
            );
        }
    }

    #[test]
    fn the_shared_step_follows_the_shared_file_policy_for_each_actor() {
        let refused = shared_step(&Starter::ShortLived);
        assert!(refused.contains("send_message"), "{refused}");
        // Every actor that the policy refuses gets the same step; the hook can tell only a start folder from none.
        for starter in [
            Starter::AreaLead(fold_core::AreaName::parse("web").unwrap()),
            Starter::ReviewLead,
            Starter::Unsupervised,
        ] {
            assert_eq!(shared_step(&starter), refused);
        }
        assert_eq!(starter_of(Some(Path::new("/start"))), Starter::ShortLived);
        assert_eq!(starter_of(None), Starter::MainAgent);
        assert_eq!(
            shared_step(&Starter::MainAgent),
            "call change_shared_file to change it"
        );
        assert_eq!(
            shared_step(&Starter::Human),
            shared_step(&Starter::MainAgent)
        );
    }

    #[test]
    fn only_a_shared_path_or_a_path_inside_it_gets_the_shared_refusal() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path().canonicalize().unwrap().join("app");
        let workspace = root.join(".fold/ws/t-1");
        for folder in [&workspace, &root.join("data"), &root.join("database")] {
            std::fs::create_dir_all(folder).unwrap();
        }
        std::fs::write(root.join(".fold/fold.db"), "").unwrap();
        std::fs::write(root.join(".fold/shared"), "data\n").unwrap();
        symlink(root.join("data"), workspace.join("data")).unwrap();
        // A link of the workspace's own into a folder of main that is not shared.
        symlink(root.join("database"), workspace.join("escape")).unwrap();
        assert_eq!(
            edit_guard(&workspace, Path::new("data/rows.csv")),
            EditGuard::Shared("data".to_owned())
        );
        // Whole segments: `database` is not inside `data`.
        for (cwd, file) in [(&root, "database/x"), (&workspace, "escape/x")] {
            assert!(
                matches!(edit_guard(cwd, Path::new(file)), EditGuard::Deny(_)),
                "{file}"
            );
        }
    }

    #[test]
    fn a_shell_command_that_writes_to_a_shared_path_is_refused() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path().canonicalize().unwrap().join("app");
        let workspace = root.join(".fold/ws/t-1");
        let start = root.join(".fold/workers/web-worker/start");
        for folder in [&workspace, &start, &root.join("design")] {
            std::fs::create_dir_all(folder).unwrap();
        }
        std::fs::write(root.join(".fold/fold.db"), "").unwrap();
        std::fs::write(root.join(".fold/shared"), "design\n").unwrap();
        symlink(root.join("design"), workspace.join("design")).unwrap();
        let ws = workspace.display().to_string();
        for command in [
            "echo x > design/home.pen".to_owned(),
            "rm -rf design".to_owned(),
            "sed -i s/a/b/ design/notes.md".to_owned(),
            "mv design/home.pen src/home.pen".to_owned(),
            format!("echo x >> {}/design/a.md", root.display()),
            format!("cd '{ws}' && touch design/new.pen"),
        ] {
            let cwd = if command.starts_with("cd") {
                &start
            } else {
                &workspace
            };
            let reason = shell_guard(cwd, &command, &start);
            assert!(
                reason
                    .as_deref()
                    .is_some_and(|text| text.contains("design")),
                "{command}"
            );
        }
        for command in [
            "cat design/home.pen",
            "cp design/home.pen src/home.pen",
            "echo x > src/a.md",
        ] {
            assert_eq!(shell_guard(&workspace, command, &start), None, "{command}");
        }
    }

    const MAIN_SESSION: &str = "5d1c7e2a-0b3f-4a6d-9e8c-7f6a5b4c3d2e";

    /// A project folder with its sessions folder, and the main session of `session` in it.
    fn main_session(session: &str) -> (tempfile::TempDir, MainSession) {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path().to_owned();
        std::fs::create_dir_all(root.join(".fold/sessions")).unwrap();
        let main = MainSession {
            record: root.join(".fold/sessions/main.fingerprint"),
            root,
            session: session.to_owned(),
            loaded: None,
        };
        (dir, main)
    }

    fn assistant(context: u64) -> String {
        assistant_of(None, context)
    }

    fn assistant_of(model: Option<&str>, context: u64) -> String {
        json!({
            "type": "assistant",
            "message": {"role": "assistant", "model": model, "content": [{"type": "text", "text": "secret words"}], "usage": {
                "input_tokens": 10,
                "cache_creation_input_tokens": 990,
                "cache_read_input_tokens": context - 1000,
                "output_tokens": 500,
            }},
        })
        .to_string()
    }

    /// Writes `lines` as a transcript in `dir`, in a file of its own for each set of lines.
    fn write_transcript(dir: &Path, lines: &[String]) -> PathBuf {
        let name = transcript_name(lines);
        let path = dir.join(name);
        std::fs::write(&path, lines.join("\n") + "\n").unwrap();
        path
    }

    fn transcript_name(lines: &[String]) -> String {
        use std::hash::{DefaultHasher, Hash, Hasher};
        let mut hasher = DefaultHasher::new();
        lines.hash(&mut hasher);
        format!("{:x}.jsonl", hasher.finish())
    }

    #[test]
    fn the_context_is_the_newest_call_of_the_sessions_own_thread() {
        let dir = tempfile::tempdir().unwrap();
        let sidechain = json!({"type": "assistant", "isSidechain": true, "message": {"usage": {"input_tokens": 900_000}}}).to_string();
        let user =
            json!({"type": "user", "message": {"role": "user", "content": "hi"}}).to_string();
        let empty =
            json!({"type": "assistant", "message": {"usage": {"input_tokens": 0}}}).to_string();
        let path = write_transcript(
            dir.path(),
            &[
                assistant(50_000),
                assistant(120_000),
                sidechain,
                user,
                empty,
                "not json".to_owned(),
            ],
        );
        assert_eq!(
            transcript_context(&path),
            Some(ModelCall {
                context: 120_000,
                model: None
            })
        );
        let synthetic = json!({"type": "assistant", "message": {"model": "<synthetic>", "usage": {"input_tokens": 0}}}).to_string();
        let modelled = write_transcript(
            dir.path(),
            &[assistant_of(Some("claude-opus-5-5"), 90_000), synthetic],
        );
        assert_eq!(
            transcript_context(&modelled),
            Some(ModelCall {
                context: 90_000,
                model: Some("claude-opus-5-5".to_owned())
            })
        );
        assert_eq!(transcript_context(&dir.path().join("missing.jsonl")), None);
        let none = write_transcript(dir.path(), &[json!({"type": "user"}).to_string()]);
        assert_eq!(transcript_context(&none), None);
    }

    #[test]
    fn a_long_transcript_is_read_from_its_end() {
        let dir = tempfile::tempdir().unwrap();
        let filler = "x".repeat(usize::try_from(TRANSCRIPT_TAIL).unwrap());
        let path = write_transcript(dir.path(), &[assistant(30_000), filler, assistant(40_000)]);
        assert_eq!(
            transcript_context(&path).map(|call| call.context),
            Some(40_000)
        );
    }

    /// An environment without any variable, so no user settings file and no window variable reach the check.
    fn no_env(_: &str) -> Option<OsString> {
        None
    }

    impl MainSession {
        fn handoff_due_bare(&self, transcript: Option<&Path>) -> bool {
            self.handoff_due(transcript, no_env)
        }
    }

    #[test]
    fn a_session_without_window_information_gets_the_note_as_it_did() {
        let (dir, main) = main_session(MAIN_SESSION);
        let opus = Some("claude-opus-5-5");
        let below = write_transcript(dir.path(), &[assistant_of(opus, 169_999)]);
        assert!(!main.handoff_due_bare(Some(&below)));
        let at = write_transcript(dir.path(), &[assistant_of(opus, 170_000)]);
        assert!(
            main.handoff_due_bare(Some(&at)),
            "85% of an assumed 200k window"
        );
    }

    #[test]
    fn a_session_with_a_1m_window_gets_no_note_at_200k() {
        let (dir, main) = main_session(MAIN_SESSION);
        let opus = Some("claude-opus-5-5");
        std::fs::create_dir_all(main.root.join(".claude")).unwrap();
        std::fs::write(
            main.root.join(".claude/settings.local.json"),
            r#"{"modelSettings": {"claude-opus-5-5": {"autoCompactWindow": 1000000}}}"#,
        )
        .unwrap();
        let at_200k = write_transcript(dir.path(), &[assistant_of(opus, 200_000)]);
        assert!(!main.handoff_due_bare(Some(&at_200k)));
        let at_599k = write_transcript(dir.path(), &[assistant_of(opus, 599_999)]);
        assert!(!main.handoff_due_bare(Some(&at_599k)));
        let at_600k = write_transcript(dir.path(), &[assistant_of(opus, 600_000)]);
        assert!(main.handoff_due_bare(Some(&at_600k)), "60% of 1M");

        let (dir, main) = main_session(MAIN_SESSION);
        let marked = write_transcript(dir.path(), &[assistant_of(Some("opus[1m]"), 200_000)]);
        assert!(!main.handoff_due_bare(Some(&marked)), "a [1m] model name");
        let model = |name: &str| (name == "ANTHROPIC_MODEL").then(|| OsString::from("opus[1m]"));
        let started = write_transcript(dir.path(), &[assistant_of(opus, 200_000)]);
        assert!(!main.handoff_due(Some(&started), model), "ANTHROPIC_MODEL");
        let env = |name: &str| {
            (name == "CLAUDE_CODE_AUTO_COMPACT_WINDOW").then(|| OsString::from("1000000"))
        };
        let plain = write_transcript(dir.path(), &[assistant_of(opus, 200_000)]);
        assert!(!main.handoff_due(Some(&plain), env), "the window variable");
        assert!(
            main.handoff_due_bare(Some(&plain)),
            "the same call without it"
        );
    }

    #[test]
    fn a_1m_model_in_the_settings_holds_the_note_back_only_for_that_model() {
        let (dir, main) = main_session(MAIN_SESSION);
        std::fs::create_dir_all(main.root.join(".claude")).unwrap();
        std::fs::write(
            main.root.join(".claude/settings.json"),
            r#"{"model": "opus[1m]"}"#,
        )
        .unwrap();
        let opus = write_transcript(
            dir.path(),
            &[assistant_of(Some("claude-opus-5-5"), 200_000)],
        );
        assert!(!main.handoff_due_bare(Some(&opus)));
        let sonnet = write_transcript(
            dir.path(),
            &[assistant_of(Some("claude-sonnet-5-5"), 170_000)],
        );
        assert!(
            main.handoff_due_bare(Some(&sonnet)),
            "a --model flag chose another model: 85% of 200k"
        );
    }

    #[test]
    fn a_token_count_handoff_at_fires_at_that_count() {
        let (dir, main) = main_session(MAIN_SESSION);
        std::fs::write(
            main.root.join(".fold/config.toml"),
            "[roles.main]\nhandoff_at = \"300k\"\n",
        )
        .unwrap();
        let opus = Some("claude-opus-5-5");
        let below = write_transcript(dir.path(), &[assistant_of(opus, 299_999)]);
        assert!(!main.handoff_due_bare(Some(&below)));
        let at = write_transcript(dir.path(), &[assistant_of(opus, 300_000)]);
        assert!(main.handoff_due_bare(Some(&at)));
    }

    #[test]
    fn a_large_context_gets_the_note_once_per_session() {
        let (dir, main) = main_session(MAIN_SESSION);
        let small = write_transcript(dir.path(), &[assistant(169_999)]);
        assert!(!main.handoff_due_bare(Some(&small)), "below 85% of 200k");
        assert!(!main.handoff_marker().exists());
        let large = write_transcript(dir.path(), &[assistant(170_000)]);
        assert!(main.handoff_due_bare(Some(&large)));
        assert_eq!(
            std::fs::read_to_string(main.handoff_marker()).unwrap(),
            MAIN_SESSION
        );
        assert!(!main.handoff_due_bare(Some(&large)), "the note comes once");
        let larger = write_transcript(dir.path(), &[assistant(400_000)]);
        assert!(!main.handoff_due_bare(Some(&larger)));

        let cleared = MainSession {
            session: "a-new-session".to_owned(),
            ..main
        };
        assert!(!cleared.handoff_due_bare(Some(&small)));
        assert!(
            cleared.handoff_due_bare(Some(&large)),
            "a new session can get it again"
        );
    }

    #[test]
    fn the_main_roles_handoff_at_sets_the_share() {
        let (dir, main) = main_session(MAIN_SESSION);
        std::fs::write(
            main.root.join(".fold/config.toml"),
            "[roles.main]\nhandoff_at = 20\n",
        )
        .unwrap();
        let path = write_transcript(dir.path(), &[assistant(40_000)]);
        assert!(main.handoff_due_bare(Some(&path)));
    }

    #[test]
    fn a_missing_or_unreadable_input_gives_no_note() {
        let (dir, main) = main_session(MAIN_SESSION);
        let large = write_transcript(dir.path(), &[assistant(190_000)]);
        assert!(!main.handoff_due_bare(None));
        assert!(!main.handoff_due_bare(Some(&dir.path().join("missing.jsonl"))));
        let config = main.root.join(".fold/config.toml");
        std::fs::write(&config, "not = [valid").unwrap();
        assert!(
            !main.handoff_due_bare(Some(&large)),
            "a config that does not parse"
        );
        std::fs::remove_file(&config).unwrap();
        std::fs::create_dir(&config).unwrap();
        assert!(
            !main.handoff_due_bare(Some(&large)),
            "a config that cannot be read"
        );
        std::fs::remove_dir(&config).unwrap();
        std::fs::remove_dir_all(main.root.join(".fold/sessions")).unwrap();
        assert!(
            !main.handoff_due_bare(Some(&large)),
            "a marker that cannot be written"
        );
        assert!(!main.handoff_marker().exists());
    }

    #[test]
    fn the_answer_holds_each_due_note() {
        assert_eq!(prompt_answer(None, false), None);
        let context = |answer: Option<Value>| {
            answer.unwrap()["hookSpecificOutput"]["additionalContext"]
                .as_str()
                .unwrap()
                .to_owned()
        };
        assert_eq!(context(prompt_answer(Some("reload"), false)), "reload");
        assert_eq!(context(prompt_answer(None, true)), MAIN_HANDOFF_NOTE);
        assert_eq!(
            context(prompt_answer(Some("reload"), true)),
            format!("reload\n\n{MAIN_HANDOFF_NOTE}")
        );
    }

    fn unread(count: u64) -> Result<Value, String> {
        Ok(json!({"unread": count, "reason": format!("{count} unread"), "messages": ["m-1"]}))
    }

    #[test]
    fn the_stop_hook_blocks_once_for_unread_messages_and_asks_nothing_else() {
        let (_dir, root) = owned_project(0o755);
        let cwd = root.to_str().unwrap();
        let input = json!({"cwd": cwd, "session_id": OLD_SESSION});

        let mut asked = Vec::new();
        let blocked = stop_answer(&input, "main", me(), |body| {
            asked.push(body.clone());
            unread(1)
        })
        .unwrap();
        assert_eq!(
            blocked,
            (
                Some(json!({"decision": "block", "reason": "1 unread"})),
                Some(json!({"cwd": cwd, "agent": "main", "messages": ["m-1"]}))
            )
        );
        assert_eq!(
            asked,
            [json!({"cwd": cwd, "agent": "main"})],
            "one question"
        );
        assert_eq!(
            stop_answer(&input, "main", me(), |_| unread(0)),
            Ok((None, None))
        );
        assert_eq!(
            stop_answer(&input, "main", me(), |_| Err(
                codes::DAEMON_UNREACHABLE.to_owned()
            )),
            Err(codes::DAEMON_UNREACHABLE.to_owned())
        );
        // The stop that the block caused ends the turn.
        let again = json!({"cwd": cwd, "session_id": OLD_SESSION, "stop_hook_active": true});
        assert_eq!(
            stop_answer(&again, "main", me(), never_sent),
            Ok((None, None))
        );
    }

    fn write_note_file(root: &Path, text: &str) {
        std::fs::write(root.join(".fold").join(MAIN_NOTE_FILE), text).unwrap();
    }

    const NOTE_BLOCK: &str = "Main hand-off note, written 2026-12-11 09:30 UTC by session main-41-1797000000000:\nShip the login form; the user chose Radix.";

    #[test]
    fn the_pre_compact_hook_gives_the_note_with_the_instruction_to_keep_it() {
        let (_dir, root) = owned_project(0o755);
        let cwd = root.to_str().unwrap();
        let input = json!({"cwd": cwd, "session_id": OLD_SESSION, "trigger": "auto"});
        let mut sent = None;
        let text = compact_text(&input, "main", me(), |body| {
            sent = Some(body.clone());
            Ok(json!({"text": NOTE_BLOCK, "at": 1_797_000_000_000_i64, "session": "main-41-1797000000000"}))
        })
        .unwrap()
        .unwrap();
        assert_eq!(text, format!("{COMPACT_LINE}\n\n{NOTE_BLOCK}"));
        assert_eq!(sent, Some(json!({"cwd": cwd, "agent": "main"})));
        assert_eq!(
            compact_text(&input, "main", me(), |_| Ok(
                json!({"text": null, "at": null, "session": null})
            )),
            Ok(None)
        );
        assert_eq!(compact_text(&input, "frontend", me(), never_sent), Ok(None));
        // A long note is cut below Claude Code's limit, by characters.
        let long = "é".repeat(12_000);
        let cut = compact_text(&input, "main", me(), |_| Ok(json!({"text": long})))
            .unwrap()
            .unwrap();
        assert_eq!(cut.chars().count(), MAX_HOOK_TEXT);
        assert!(cut.ends_with('…'));
        // Without the daemon the file copy gives the note; without the file there is nothing.
        let down = |_: &Value| Err(codes::DAEMON_UNREACHABLE.to_owned());
        assert_eq!(compact_text(&input, "main", me(), down), Ok(None));
        write_note_file(&root, &format!("{NOTE_BLOCK}\n"));
        assert_eq!(
            compact_text(&input, "main", me(), down),
            Ok(Some(format!("{COMPACT_LINE}\n\n{NOTE_BLOCK}")))
        );
        assert_eq!(
            compact_text(&input, "main", me(), |_| Err(
                codes::INTERNAL_ERROR.to_owned()
            )),
            Err(codes::INTERNAL_ERROR.to_owned())
        );
    }

    #[test]
    fn a_main_session_start_without_the_daemon_shows_the_stored_note() {
        let (_dir, root) = owned_project(0o755);
        let cwd = root.to_str().unwrap();
        let input = json!({"cwd": cwd, "session_id": NEW_SESSION, "source": "startup"});
        let down = |_: &Value| Err(codes::DAEMON_UNREACHABLE.to_owned());
        let start = |agent: &str, send: &dyn Fn(&Value) -> Result<Value, String>| {
            session_answer(&input, agent, me(), None, no_env, never_sent, send)
        };

        assert_eq!(
            start("main", &down),
            Err(codes::DAEMON_UNREACHABLE.to_owned()),
            "no file, no note"
        );
        write_note_file(&root, &format!("{NOTE_BLOCK}\n"));
        assert_eq!(
            start("main", &down),
            Ok(Some(session_context(&format!(
                "{UNREACHABLE_LINE}\n\n{NOTE_BLOCK}"
            ))))
        );
        assert_eq!(
            start("main", &|_| Err(codes::RUNTIME_DIR_MISSING.to_owned())),
            Ok(Some(session_context(&format!(
                "{UNREACHABLE_LINE}\n\n{NOTE_BLOCK}"
            ))))
        );
        // Only the daemon's own context when it answers, only for main, and only when it is down.
        assert_eq!(
            start("main", &|_| Ok(json!({"context": "fold project app"}))),
            Ok(Some(session_context("fold project app")))
        );
        assert_eq!(
            start("frontend", &down),
            Err(codes::DAEMON_UNREACHABLE.to_owned()),
            "a worker never gets main's note"
        );
        assert_eq!(
            start("main", &|_| Err(codes::PROJECT_NOT_FOUND.to_owned())),
            Err(codes::PROJECT_NOT_FOUND.to_owned())
        );
        // A long file is cut below Claude Code's limit; an empty one or a link gives nothing.
        write_note_file(&root, &"x".repeat(20_000));
        let long = start("main", &down).unwrap().unwrap();
        let context = long["hookSpecificOutput"]["additionalContext"]
            .as_str()
            .unwrap();
        assert_eq!(context.chars().count(), MAX_HOOK_TEXT);
        write_note_file(&root, " \n");
        assert!(start("main", &down).is_err());
        let file = root.join(".fold").join(MAIN_NOTE_FILE);
        std::fs::remove_file(&file).unwrap();
        let elsewhere = root.join("note.md");
        std::fs::write(&elsewhere, NOTE_BLOCK).unwrap();
        symlink(&elsewhere, &file).unwrap();
        assert!(start("main", &down).is_err(), "a link is not followed");
    }

    /// A session start with a test Claude Code folder at `claude` and the daemon's answer `answer`.
    fn start_with(input: &Value, claude: &Path, answer: &Value) -> Result<Option<Value>, String> {
        let claude = claude.to_owned();
        session_answer(
            input,
            "main",
            me(),
            None,
            move |name| (name == "CLAUDE_CONFIG_DIR").then(|| claude.clone().into_os_string()),
            |_| Ok(json!({"lost": false})),
            |_| Ok(answer.clone()),
        )
    }

    fn context_of(started: &Option<Value>) -> &str {
        started.as_ref().unwrap()["hookSpecificOutput"]["additionalContext"]
            .as_str()
            .unwrap()
    }

    #[test]
    fn a_new_main_session_gets_the_since_the_note_file_of_the_session_before_it() {
        let (dir, root) = owned_project(0o755);
        let claude_dir = dir.path().join("claude-home");
        let transcript =
            fold_daemon::services::agents::claude::transcript_path(&claude_dir, &root, OLD_SESSION)
                .unwrap();
        std::fs::create_dir_all(transcript.parent().unwrap()).unwrap();
        std::fs::write(
            &transcript,
            [
                json!({"type": "user", "timestamp": "2026-12-12T09:00:00Z", "message": {"content": "Before the note."}}),
                json!({"type": "user", "timestamp": "2026-12-12T11:00:00Z", "message": {"content": "Ship the export."}}),
            ]
            .map(|line| line.to_string())
            .join("\n"),
        )
        .unwrap();
        let file = root.join(fold_core::layout::MAIN_SINCE_NOTE_FILE);
        let answer = json!({"context": "fold project app", "since_note": {
            "note_at": 1_797_069_600_000_i64,
            "changes": [{"at": 1_797_069_660_000_i64, "actor": "human:ana", "type": "task.hold_set", "item": "T-9", "title": "Pay"}],
            "more": 0,
        }});
        let line = format!(
            "fold: after this note, 1 fold change and 1 message of the user in session {OLD_SESSION}. Read .fold/main-since-note.md before you act."
        );

        // `/clear`: the record still names the session before.
        let cleared = json!({"cwd": root, "session_id": NEW_SESSION, "source": "clear"});
        let started = start_with(&cleared, &claude_dir, &answer).unwrap();
        assert_eq!(context_of(&started), format!("fold project app\n\n{line}"));
        let text = std::fs::read_to_string(&file).unwrap();
        assert!(text.contains("- 2026-12-12T10:01:00.000Z human:ana task.hold_set T-9 Pay\n"));
        assert!(text.contains("> Ship the export.\n"));
        assert!(!text.contains("Before the note."));
        std::fs::remove_file(&file).unwrap();

        // A resume or a compaction under the recorded id gets no file and no line.
        for source in ["resume", "compact"] {
            let same = json!({"cwd": root, "session_id": OLD_SESSION, "source": source});
            let started = start_with(&same, &claude_dir, &answer).unwrap();
            assert_eq!(context_of(&started), "fold project app", "{source}");
            assert!(!file.exists(), "{source}");
        }
        // An answer without `since_note`, as for the supervised main or a window that lost the role.
        let plain = json!({"context": "fold project app"});
        let started = start_with(&cleared, &claude_dir, &plain).unwrap();
        assert_eq!(context_of(&started), "fold project app");
        assert!(!file.exists());

        // `fld new`: the record names the new session already, and the marker the one before it.
        let paths = ProjectPaths::new(&root);
        let main = AgentName::parse("main").unwrap();
        std::fs::write(paths.main_session(&main), format!("{NEW_SESSION}\n")).unwrap();
        std::fs::write(
            paths.main_session(&main).with_extension("replaces"),
            format!("{NEW_SESSION} {OLD_SESSION}\n"),
        )
        .unwrap();
        let new = json!({"cwd": root, "session_id": NEW_SESSION, "source": "startup"});
        let started = start_with(&new, &claude_dir, &answer).unwrap();
        assert!(context_of(&started).ends_with(&line));
        assert!(
            std::fs::read_to_string(&file)
                .unwrap()
                .contains("> Ship the export.\n")
        );

        // A context at the limit is cut, never the line.
        std::fs::write(paths.main_session(&main), format!("{OLD_SESSION}\n")).unwrap();
        let mut long = answer.clone();
        long["context"] = json!("x".repeat(10_000));
        let started = start_with(&cleared, &claude_dir, &long).unwrap();
        let context = context_of(&started);
        assert_eq!(context.chars().count(), MAX_HOOK_TEXT);
        assert!(context.ends_with(&format!("…\n\n{line}")));

        // A file that cannot be written gives the context alone.
        std::fs::remove_file(&file).unwrap();
        std::fs::create_dir_all(file.join("inner")).unwrap();
        let started = start_with(&cleared, &claude_dir, &answer).unwrap();
        assert_eq!(context_of(&started), "fold project app");
    }
}
