use std::ffi::OsString;
use std::io;
use std::os::unix::process::CommandExt;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::time::Duration;

use clap::{Args, ValueEnum};
use fold_cli::claude_files;
use fold_cli::claude_user::{self, UserFiles};
use fold_cli::daemon_client::{self, ClientError, DaemonClient, Response};
use fold_cli::main_reload::{Current, Loaded, main_hooks, reload_due};
use fold_core::accounts::{ACCOUNT_ENV, AccountName, OAUTH_TOKEN_ENV};
use fold_core::config::Runtime;
use fold_core::effort::Effort;
use fold_core::layout::{MAIN_SINCE_NOTE_FILE, MCP_COMMAND, START_DIR_ENV, session_settings};
use fold_core::roles::Role;
use fold_core::transcript::{claude_config_dir, is_session_id};
use fold_core::{AgentName, FoldError, MAIN_TAG, ProjectConfig, ProjectPaths, codes};
use fold_daemon::mcp::tool_schema_hashes;
use fold_daemon::services::agents::accounts::{self, Binding, NATIVE_ACCOUNT_ENV};
use fold_daemon::services::agents::claude::{ClaudeVersion, effort_supported, transcript_path};
use fold_daemon::services::agents::{MAIN_HANDOFF_WAIT, new_session_id};
use fold_daemon::services::projects::{ProjectError, load_config, registration_for_dir_on_host};
use hyper::Method;
use thiserror::Error;

use crate::claude_setup::Offer;
use crate::init::host_paths;
use crate::platform::Probe;
use crate::serve::{self, Dirs};

/// Hooks can run after a shell has changed projects, or in a worker with the same agent name.
pub(crate) const INTERACTIVE_ROOT_ENV: &str = "FOLD_INTERACTIVE_ROOT";
pub(crate) const PENDING_RESUME_ENV: &str = "FOLD_PENDING_RESUME";

#[derive(Args, Debug)]
pub struct ClaudeArgs {
    /// The agent name of the session, which is also its Claude Code name
    #[arg(long, default_value = MAIN_TAG)]
    pub(crate) name: String,
    /// Unix socket of the daemon; overrides daemon.toml (default $XDG_RUNTIME_DIR/fold/fold.sock)
    #[arg(long, env = serve::SOCKET_ENV)]
    pub(crate) socket: Option<PathBuf>,
    /// Keep the agent's live main sessions connected next to the new one; without it, the new session takes them over
    #[arg(long)]
    pub(crate) keep_others: bool,
    /// Arguments for claude itself, after `--`, or for omp with `fld new omp`. A named native login accepts a prompt, --model, --effort, --permission-mode and --verbose; omp accepts a prompt, --model and --thinking
    #[arg(last = true)]
    pub(crate) claude_args: Vec<OsString>,
}

#[derive(Args, Debug)]
pub struct NewArgs {
    /// What to start: `claude`, the default, or `omp` for a project whose main role runs on omp
    #[arg(value_enum)]
    target: Option<NewTarget>,
    #[command(flatten)]
    claude: ClaudeArgs,
}

#[derive(ValueEnum, Clone, Copy, Debug, PartialEq, Eq)]
pub enum NewTarget {
    /// A new Claude Code session as the main agent
    Claude,
    /// A new omp session as the main agent, in the person's own omp window
    Omp,
}

/// Which Claude Code session the main agent gets.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Session {
    /// The recorded main session: the one in which the user sent the last prompt, else the one that `fld` started last; a new one when Claude Code no longer has it.
    Continue,
    New,
}

/// The session arguments of one `claude` run.
#[derive(Debug, Clone, PartialEq, Eq)]
enum Start {
    New(String),
    Resume(String),
}

#[derive(Debug, Error)]
pub enum ClaudeError {
    #[error(transparent)]
    Fold(#[from] FoldError),
    #[error(transparent)]
    Config(#[from] serve::ServeError),
    #[error(transparent)]
    Project(#[from] ProjectError),
    #[error("cannot read the working directory: {0}")]
    Cwd(io::Error),
    #[error("cannot start the async runtime: {0}")]
    Runtime(io::Error),
    #[error(transparent)]
    Client(#[from] ClientError),
    #[error("{message}")]
    Refused {
        code: String,
        message: String,
        hint: Option<String>,
    },
    #[error("cannot record the main session in .fold: {0}")]
    Record(io::Error),
    #[error("cannot write the main agent prompt in .fold: {0}")]
    Prompt(io::Error),
    #[error("cannot run claude: {0}")]
    Exec(io::Error),
    #[error("cannot run omp: {0}")]
    OmpExec(io::Error),
}

impl ClaudeError {
    /// The stable code of the errors that have one.
    pub fn code(&self) -> Option<&str> {
        match self {
            Self::Fold(error) => Some(error.code()),
            Self::Config(error) => error.code(),
            Self::Project(error) => error.code(),
            Self::Refused { code, .. } => Some(code),
            Self::Cwd(_)
            | Self::Runtime(_)
            | Self::Client(_)
            | Self::Record(_)
            | Self::Prompt(_)
            | Self::Exec(_)
            | Self::OmpExec(_) => None,
        }
    }

    /// The hint that names the next step.
    pub fn hint(&self) -> Option<&str> {
        match self {
            Self::Project(_) if self.code() == Some(codes::PROJECT_NOT_FOUND) => {
                Some("run `fld init` in the project folder first")
            }
            Self::Fold(error) | Self::Project(ProjectError::Fold(error)) => error.hint(),
            Self::Refused { hint, .. } => hint.as_deref(),
            Self::Exec(error) if error.kind() == io::ErrorKind::NotFound => {
                Some("install Claude Code, so that claude is on your PATH")
            }
            Self::OmpExec(error) if error.kind() == io::ErrorKind::NotFound => {
                Some("install omp, so that omp is on your PATH")
            }
            Self::Exec(_)
            | Self::OmpExec(_)
            | Self::Config(_)
            | Self::Project(_)
            | Self::Cwd(_)
            | Self::Runtime(_)
            | Self::Client(_)
            | Self::Record(_)
            | Self::Prompt(_) => None,
        }
    }
}

/// `fld new` and `fld new claude`: [`run`] with a new session; `fld new omp`: [`crate::omp_main::run`] with a new session.
pub fn run_new(args: &NewArgs, dirs: &Dirs) -> Result<(), ClaudeError> {
    match args.target {
        None | Some(NewTarget::Claude) => run_as(&args.claude, Session::New, dirs, "fld new omp"),
        Some(NewTarget::Omp) => crate::omp_main::run(&(&args.claude).into(), Session::New, dirs),
    }
}

/// Starts the daemon when it is not running, then replaces this process with the user's own `claude`, an interactive session in the project root that is the main agent. `FOLD_AGENT` and `--name` give the session its agent name and its messaging socket, and `FOLD_AGENT_TAGS` makes `fld mcp` register it with the `main` tag. The main agent prompt is appended to the session's system prompt on every start and resume, because a system prompt flag holds only for the `claude` run that gets it. fold chooses the id of every new session and records it, so that [`Session::Continue`] resumes the session `fld` started and never one the user started without it, which `claude --continue` could pick. It offers once to add fold to the user's Claude Code configuration, and a session of a user without that setup gets fold's server, permission and hooks as flags; every session gets the main agent's own hooks, which move the session record at each prompt, repeat the reload note until the session loads its skill and give a compaction the newest hand-off note, by `--settings` unless the user's own arguments pass one; it writes no project settings, and only the files of fold's skills that differ from this binary's. Before it takes over a live main session, it asks that session for its hand-off note and waits for the daemon's answer. Before it resumes a session, it warns for each live process that still has that session open. Its last request records its own process with the daemon as a personal main session; `claude` keeps that pid, so no command that the session runs decides as the person. It returns only when it could not start `claude`.
pub fn run(args: &ClaudeArgs, session: Session, dirs: &Dirs) -> Result<(), ClaudeError> {
    run_as(args, session, dirs, "fld omp")
}

/// [`run`], whose refusal of a main role on omp names `omp_command`, the command that starts the same session on omp.
fn run_as(
    args: &ClaudeArgs,
    session: Session,
    dirs: &Dirs,
    omp_command: &str,
) -> Result<(), ClaudeError> {
    let agent = AgentName::parse(&args.name).map_err(FoldError::from)?;
    let host = host_paths(dirs)?;
    let cwd = std::env::current_dir()
        .and_then(|dir| dir.canonicalize())
        .map_err(ClaudeError::Cwd)?;
    let config = serve::client_config(args.socket.as_deref(), dirs)?;
    let socket = args.socket.is_some().then(|| config.socket.clone());
    let human = crate::fold_name::current();
    let runtime = serve::current_thread_runtime().map_err(ClaudeError::Runtime)?;
    let found = runtime.block_on(registration_for_dir_on_host(&host, &cwd))?;
    let slug = found.row.slug;
    let root = PathBuf::from(found.row.root);
    let paths = ProjectPaths::new(&root);
    // Resolve the selection before starting a daemon or asking another window to hand off. An unreadable selection is not a request for the default login.
    let project = runtime.block_on(load_config(&paths))?;
    not_supervised(&project)?;
    not_on_omp(&project, omp_command)?;
    let account = project
        .account
        .as_ref()
        .map(|name| project_account(&host, name))
        .transpose()?;
    let native_dir = account
        .as_ref()
        .and_then(|(_, binding)| binding.native_dir());
    let native = match (&account, native_dir) {
        (Some((name, _)), Some(dir)) => {
            check_native_args(&args.claude_args)?;
            let key = accounts::native_key(dir).ok_or_else(|| accounts::not_found(name))?;
            Some((name.clone(), key.to_owned()))
        }
        _ => None,
    };
    runtime.block_on(async {
        daemon_client::connect(&config).await?;
        // The daemon's open route notes that a person uses the project, which orders the recent projects of the web interface, and brings a project a person removed back into fold.
        let client = DaemonClient::new(config.clone(), human.clone());
        let body = serde_json::json!({ "slug": slug });
        let opened = client
            .request(Method::POST, "/api/v1/projects", Some(&body))
            .await;
        if found.removed_at.is_some() {
            accepted(&opened?)?;
            // The note only tells; a terminal that cannot take it does not stop the session.
            let _ = crate::output::line(
                &mut io::stdout(),
                &format!("project {slug} is back in fold"),
            );
        }
        if let Some(human) = human.clone() {
            let client = DaemonClient::new(config.clone(), Some(human));
            let path = format!("/api/v1/projects/{slug}/agents");
            let agents = client.request(Method::GET, &path, None).await?;
            main_is_free(&agents, &agent)?;
            if !args.keep_others
                && let Some(line) = takeover_line(&agents, &agent, "fld claude")
            {
                let _ = crate::output::line(&mut io::stdout(), &line);
                ask_for_handoff(
                    &mut io::stdout(),
                    &root,
                    &agent,
                    async |method, path, body| client.request(method, path, Some(body)).await,
                )
                .await;
            }
        }
        Ok::<_, ClaudeError>(())
    })?;
    drop(runtime);
    // A daemon that already runs opened the project before this binary may have changed, so the main agent's session writes the skills its prompt names too. A refused write only warns: the session starts with the skills the folder holds.
    if let Err(error) = claude_files::write_skills(&root, dirs.home.as_deref()) {
        let _ = crate::output::line(
            &mut io::stdout(),
            &format!("warning: fold's skills were not updated: {error}"),
        );
    }
    if native.is_none() {
        crate::serve::warn_personal_skills(dirs, &mut io::stdout());
    }
    let prompt = if picks_system_prompt(&args.claude_args) {
        None
    } else {
        Some(prompt_file(&paths).map_err(ClaudeError::Prompt)?)
    };
    let local = if native.is_none() {
        local_config_dir(&root)
    } else {
        None
    };
    let config_dir = native_dir.or(local.as_deref());
    let mut pending = None;
    let start = if picks_session(&args.claude_args) {
        pending = explicit_resume(&paths, &agent, &args.claude_args)?;
        None
    } else {
        Some(start(
            &paths,
            &agent,
            session,
            config_dir,
            native.as_ref(),
            || Ok(new_session_id()?),
        )?)
    };
    if let (Some(Start::Resume(id)), Some(dir)) = (&start, config_dir) {
        for pid in open_session_pids(dir, &Probe::new("/"), id) {
            let _ = crate::output::line(&mut io::stdout(), &open_session_line(&agent, pid));
        }
    }
    let fingerprint_record = paths.main_session_fingerprint(&agent);
    let previous = std::fs::read_to_string(&fingerprint_record)
        .ok()
        .and_then(|text| Loaded::parse(&text));
    let fingerprint = claude_files::role_fingerprint(Role::Main);
    let tools = tool_schema_hashes();
    let current = Current {
        fingerprint: &fingerprint,
        tools: &tools,
    };
    let note = start
        .as_ref()
        .and_then(|start| start_note(previous.as_ref(), start, current));
    let told = note.is_some();
    let first_turn = note.filter(|_| takes_prompt(&args.claude_args));
    if told && first_turn.is_none() {
        let _ = crate::output::line(
            &mut io::stdout(),
            &format!(
                "fold was updated since this session last loaded its skill: ask the agent to load the `{}` skill again",
                Role::Main.skill()
            ),
        );
    }
    // A new session reads the installed texts and tools; a resumed one keeps its record until the session loads its skill, which the session's hooks see.
    if let Some(Start::New(id)) = &start {
        record_loaded(&fingerprint_record, &current.loaded_by(id));
    }
    let own = if native.is_some() {
        // Native sessions ignore user and project settings. Explicit flags supply the hooks without changing either login's files.
        OwnSetup::new(&agent, None, false)
    } else {
        let files = UserFiles::from_env();
        let set_up = crate::claude_setup::offer_on_terminal(
            dirs,
            files.as_ref(),
            Offer::Start,
            &mut io::stdout(),
        );
        let own_settings = picks_settings(&args.claude_args);
        if set_up {
            OwnSetup::for_binary(Path::new("fld"), &agent, true, true, own_settings)
        } else {
            OwnSetup::new(&agent, files.as_ref(), own_settings)
        }
    };
    crate::news::ask_once_on_terminal(dirs);
    let effort = session_effort(project.role(Role::Main).effort, &args.claude_args, || {
        crate::doctor::run_briefly(Path::new("claude"), &["--version"], VERSION_TIMEOUT)
            .as_deref()
            .and_then(ClaudeVersion::parse)
    });
    // Before the person's own arguments, as fold's other flags are.
    let extra: Vec<OsString> = effort
        .map(|effort| ["--effort".into(), effort.as_str().into()])
        .into_iter()
        .flatten()
        .chain(args.claude_args.iter().cloned())
        .collect();
    let mut claude = command(
        Path::new("claude"),
        &root,
        &agent,
        start.as_ref(),
        prompt.as_deref(),
        &extra,
        first_turn.as_deref(),
        socket.as_deref(),
        Some(&own),
        account.as_ref(),
    );
    if let Some(key) = pending {
        claude.env(PENDING_RESUME_ENV, key);
    } else {
        claude.env_remove(PENDING_RESUME_ENV);
    }
    // The session's `fld mcp` reads this at every handshake. Without the flag, discard any value inherited from an earlier session's shell.
    if args.keep_others {
        claude.env(claude_files::KEEP_OTHERS_ENV, "1");
    } else {
        claude.env_remove(claude_files::KEEP_OTHERS_ENV);
    }
    // The last request of this process: from here on the daemon refuses its human decisions, as it refuses those of every process the session starts.
    let runtime = serve::current_thread_runtime().map_err(ClaudeError::Runtime)?;
    runtime.block_on(register_main_session(&DaemonClient::new(config, human)))?;
    drop(runtime);
    Err(ClaudeError::Exec(claude.exec()))
}

/// The daemon route that records this process as the Claude Code process of a personal main session.
const MAIN_SESSION_PATH: &str = "/api/v1/hooks/main-session";

/// Records this process, which `exec` turns into `claude` with the same pid and start time, as a personal main session, so that no command in the session's Bash decides as the person. A daemon that cannot record it stops the start, as every other refusal before `claude` starts does: a main session that the daemon does not know would let its Bash decide for the person.
pub(crate) async fn register_main_session(client: &DaemonClient) -> Result<(), ClaudeError> {
    let response = client
        .request(Method::POST, MAIN_SESSION_PATH, None)
        .await?;
    main_session_recorded(&response)
}

/// The daemon's answer to [`MAIN_SESSION_PATH`]. A daemon that started from an older `fld` does not have the route.
fn main_session_recorded(response: &Response) -> Result<(), ClaudeError> {
    if response.status == 404 {
        return Err(ClaudeError::Refused {
            code: codes::NOT_FOUND.to_owned(),
            message: "the running daemon is older than this fld and cannot record the main session"
                .to_owned(),
            hint: Some("run `fld restart`, then start the main session again".to_owned()),
        });
    }
    accepted(response)
}

/// A second settings source, plugin, MCP server or explicit resume can bypass the selected login or open a worker's session.
fn check_native_args(extra: &[OsString]) -> Result<(), FoldError> {
    let mut args = extra.iter();
    let mut prompt = false;
    while let Some(arg) = args.next() {
        let text = arg.to_string_lossy();
        let (flag, value) = text
            .split_once('=')
            .map_or((text.as_ref(), None), |(flag, value)| (flag, Some(value)));
        let allowed = match flag {
            "--model" | "--effort" | "--permission-mode" => match value {
                Some(value) => !value.is_empty(),
                None => args.next().is_some_and(|value| {
                    !value.is_empty() && !value.as_encoded_bytes().starts_with(b"-")
                }),
            },
            "--verbose" => value.is_none(),
            _ if !prompt && !text.starts_with('-') => {
                prompt = true;
                true
            }
            _ => false,
        };
        if !allowed {
            return Err(FoldError::new(
                codes::INVALID_REQUEST,
                "a named native login requires fold to choose the Claude Code settings, tools and session",
            )
            .with_hint("run `fld claude` with only a prompt, --model, --effort, --permission-mode or --verbose after `--`"));
        }
    }
    Ok(())
}

/// Whether the user's own arguments choose the session. Claude Code refuses a second session argument.
fn picks_session(extra: &[OsString]) -> bool {
    extra.iter().any(|arg| {
        let arg = arg.to_string_lossy();
        matches!(
            arg.as_ref(),
            "-c" | "--continue" | "-r" | "--resume" | "--session-id"
        ) || arg.starts_with("--resume=")
            || arg.starts_with("--session-id=")
    })
}

/// A named native login does not permit explicit session flags. When leaving one, detach its record before Claude Code starts in the local folder. A picker, `--continue` or a fork discloses its actual id only to the new terminal's hooks.
fn explicit_resume(
    paths: &ProjectPaths,
    agent: &AgentName,
    extra: &[OsString],
) -> Result<Option<String>, ClaudeError> {
    let path = paths.main_session(agent);
    let Ok(previous) = std::fs::read_to_string(&path) else {
        return Ok(None);
    };
    if !previous.starts_with("pending ")
        && !SessionRecord::parse(&previous).is_some_and(|old| old.native())
    {
        return Ok(None);
    }
    clear_private_note(paths)?;
    let id = extra.iter().enumerate().find_map(|(at, arg)| {
        let arg = arg.to_str()?;
        match arg {
            "-r" | "--resume" | "--session-id" => extra.get(at + 1)?.to_str(),
            _ => arg
                .strip_prefix("--resume=")
                .or_else(|| arg.strip_prefix("--session-id=")),
        }
    });
    let _ = std::fs::remove_file(replaced_marker(paths, agent));
    if let Some(id) = id.filter(|id| is_session_id(id))
        && !extra.iter().any(|arg| arg == "--fork-session")
    {
        write_record(&path, id, None).map_err(ClaudeError::Record)?;
        return Ok(None);
    }
    let key = new_session_id()?;
    fold_vcs::atomic::write_atomic(&path, format!("pending {key}\n").as_bytes())
        .map_err(ClaudeError::Record)?;
    Ok(Some(key))
}

/// Only the terminal that opened the picker can publish its choice. A retained window has no matching launch key.
pub(crate) fn claim_resume(paths: &ProjectPaths, agent: &AgentName, id: &str) {
    let Ok(key) = std::env::var(PENDING_RESUME_ENV) else {
        return;
    };
    if !is_session_id(id)
        || std::env::var_os(NATIVE_ACCOUNT_ENV).is_some()
        || std::env::var_os(INTERACTIVE_ROOT_ENV).as_deref() != Some(paths.root().as_os_str())
        || std::env::var_os(claude_files::AGENT_TAGS_ENV).as_deref() != Some(MAIN_TAG.as_ref())
    {
        return;
    }
    let path = paths.main_session(agent);
    if std::fs::read_to_string(&path)
        .is_ok_and(|text| text.trim().strip_prefix("pending ") == Some(key.as_str()))
    {
        let _ = write_record(&path, id, None);
    }
}

/// Whether the user's own arguments for `claude` set a system prompt. fold then appends none of its own, so the user's prompt is the one the session gets.
fn picks_system_prompt(extra: &[OsString]) -> bool {
    const FLAGS: [&str; 4] = [
        "--system-prompt",
        "--system-prompt-file",
        "--append-system-prompt",
        "--append-system-prompt-file",
    ];
    extra.iter().any(|arg| {
        let arg = arg.to_string_lossy();
        let flag = arg.split_once('=').map_or(arg.as_ref(), |(flag, _)| flag);
        FLAGS.contains(&flag)
    })
}

/// Whether the user's own arguments for `claude` pass a settings file or text.
fn picks_settings(extra: &[OsString]) -> bool {
    extra.iter().any(|arg| {
        let arg = arg.to_string_lossy();
        arg == "--settings" || arg.starts_with("--settings=")
    })
}

/// The main agent prompt for `claude`, written anew into fold's own file on each start so that it follows the installed `fld`: the project's `.fold/roles/main.md` followed by the shared rules and the practices when it has that file, else the shipped prompt. The project's file is never passed itself, because it lacks them.
fn prompt_file(paths: &ProjectPaths) -> io::Result<PathBuf> {
    let own = paths.main_role_prompt();
    let text = if own.is_file() {
        fold_core::with_shared_rules(&std::fs::read_to_string(&own)?)
    } else {
        fold_core::main_prompt().to_owned()
    };
    let file = paths.main_prompt_file();
    fold_vcs::atomic::write_atomic(&file, text.as_bytes())?;
    Ok(file)
}

/// Resumes the recorded session of `agent` when Claude Code still has it; otherwise records `new_id()` as that session and starts it.
fn start(
    paths: &ProjectPaths,
    agent: &AgentName,
    session: Session,
    config_dir: Option<&Path>,
    native: Option<&NativeProfile>,
    new_id: impl FnOnce() -> Result<String, ClaudeError>,
) -> Result<Start, ClaudeError> {
    let previous = match SessionRecord::read(paths, agent) {
        Some(old)
            if session == Session::Continue
                && old.native.as_ref() == native
                && config_dir.is_some_and(|dir| transcript_exists(dir, paths.root(), &old.id)) =>
        {
            return Ok(Start::Resume(old.id));
        }
        other => other,
    };
    let changed = previous
        .as_ref()
        .is_some_and(|old| old.native.as_ref() != native);
    let id = new_id()?;
    if changed {
        clear_private_note(paths)?;
    }
    let replaced = previous.filter(|old| !changed && old.id != id);
    write_record(&paths.main_session(agent), &id, native).map_err(ClaudeError::Record)?;
    note_replaced(
        paths,
        agent,
        &id,
        replaced.as_ref().map(|old| old.id.as_str()),
    );
    Ok(Start::New(id))
}

/// A project hand-off may cross login folders; private transcript excerpts may not.
fn clear_private_note(paths: &ProjectPaths) -> Result<(), ClaudeError> {
    match std::fs::remove_file(paths.root().join(MAIN_SINCE_NOTE_FILE)) {
        Ok(()) => Ok(()),
        Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(()),
        Err(error) => Err(ClaudeError::Record(error)),
    }
}

/// The marker of the session that the new session in the record replaced: `<new id> <old id>`, next to the record. Its `.` keeps it apart from the session records, as no agent name holds one.
fn replaced_marker(paths: &ProjectPaths, agent: &AgentName) -> PathBuf {
    paths.main_session(agent).with_extension("replaces")
}

/// Keeps `old`, the session that the record named before `id`, for the session start of `id`, which reads what happened in `old` after its note. A marker that cannot be written costs the new session only that file.
fn note_replaced(paths: &ProjectPaths, agent: &AgentName, id: &str, old: Option<&str>) {
    let marker = replaced_marker(paths, agent);
    match old {
        Some(old) => {
            let _ = fold_vcs::atomic::write_atomic(&marker, format!("{id} {old}\n").as_bytes());
        }
        None => {
            let _ = std::fs::remove_file(&marker);
        }
    }
}

/// The session that the start of `fld claude` or `fld new` replaced with `id`, taken once: the marker goes when it names `id`, so no later start of `id` reads it again.
pub(crate) fn take_replaced(paths: &ProjectPaths, agent: &AgentName, id: &str) -> Option<String> {
    let marker = replaced_marker(paths, agent);
    let text = std::fs::read_to_string(&marker).ok()?;
    let (new, old) = text.trim().split_once(' ')?;
    if new != id {
        return None;
    }
    let _ = std::fs::remove_file(&marker);
    is_session_id(old).then(|| old.to_owned())
}

/// The reload note for the session of `start`, by `previous`, what the fingerprint record says it last loaded; a new session gets none. A session the record does not name is one that a fold without the record started, or one the user changed to inside Claude Code with its own `/resume`; both load the skill again.
fn start_note(previous: Option<&Loaded>, start: &Start, current: Current<'_>) -> Option<String> {
    match start {
        Start::New(_) => None,
        Start::Resume(id) => reload_due(previous, id, current),
    }
}

/// Writes `loaded` as the fingerprint record at `path`. A record that cannot be written only means that the session is told again.
pub(crate) fn record_loaded(path: &Path, loaded: &Loaded) {
    let _ = fold_vcs::atomic::write_atomic(path, loaded.render().as_bytes());
}

/// Whether `claude` can take the update note as its prompt beside the user's own arguments: they hold no prompt of their own, no `--` and no `-p`. A word right after a flag without `=` counts as that flag's value and any other word as a prompt, so a flag of several values reads as a prompt too and the note waits for a later start.
fn takes_prompt(extra: &[OsString]) -> bool {
    let mut value = false;
    for arg in extra {
        let arg = arg.to_string_lossy();
        if matches!(arg.as_ref(), "--" | "-p" | "--print") || arg.starts_with("--print=") {
            return false;
        }
        if arg.len() > 1 && arg.starts_with('-') {
            value = !arg.contains('=');
        } else if value {
            value = false;
        } else {
            return false;
        }
    }
    true
}

/// A name can be removed and registered again. The key is compared with the host's registration, never interpreted as a path.
type NativeProfile = (AccountName, String);

pub(crate) struct SessionRecord {
    pub id: String,
    native: Option<NativeProfile>,
}

impl SessionRecord {
    pub(crate) fn read(paths: &ProjectPaths, agent: &AgentName) -> Option<Self> {
        let text = std::fs::read_to_string(paths.main_session(agent)).ok()?;
        Self::parse(&text)
    }

    fn parse(text: &str) -> Option<Self> {
        let mut fields = text.split_ascii_whitespace();
        let id = fields.next()?;
        if !is_session_id(id) {
            return None;
        }
        let native = match fields.next() {
            None => None,
            Some(name) => Some((
                AccountName::parse(name).ok()?.stored()?,
                fields.next()?.to_owned(),
            )),
        };
        fields.next().is_none().then(|| Self {
            id: id.to_owned(),
            native,
        })
    }

    pub(crate) fn native(&self) -> bool {
        self.native.is_some()
    }

    pub(crate) fn config_dir(&self, root: &Path) -> Result<Option<PathBuf>, FoldError> {
        let Some((name, key)) = &self.native else {
            return Ok(local_config_dir(root));
        };
        let host = host_paths(&Dirs::from_env())?;
        Ok(accounts::native_dir(&host.accounts_dir(), name)?
            .filter(|dir| accounts::native_key(dir) == Some(key.as_str())))
    }

    /// The selection may already have changed while an earlier terminal is still running. Its hooks follow only its own registration and project.
    fn for_hook(paths: &ProjectPaths, agent: &AgentName) -> Option<Self> {
        let record = Self::read(paths, agent)?;
        let native = std::env::var_os(NATIVE_ACCOUNT_ENV).is_some();
        if native != record.native() {
            return None;
        }
        if let Some((name, _)) = &record.native
            && (std::env::var_os(INTERACTIVE_ROOT_ENV)?.as_os_str() != paths.root().as_os_str()
                || std::env::var_os(claude_files::AGENT_TAGS_ENV)? != MAIN_TAG
                || std::env::var_os(ACCOUNT_ENV)? != name.as_str()
                || std::env::var_os("CLAUDE_CONFIG_DIR")?
                    != record.config_dir(paths.root()).ok()??)
        {
            return None;
        }
        Some(record)
    }
}

/// The id and its optional registration move together, including after a `/clear`.
fn write_record(path: &Path, id: &str, native: Option<&NativeProfile>) -> io::Result<()> {
    let text = match native {
        Some((name, key)) => format!("{id} {name} {key}\n"),
        None => format!("{id}\n"),
    };
    fold_vcs::atomic::write_atomic(path, text.as_bytes())
}

/// Replaces the recorded session of `agent` with `id` when `agent` has a record that names another session. Only `fld claude` and `fld new` create a record, so an agent they never started, such as a worker, keeps having none. With `continues`, `id` goes on in the `claude` process of the session it replaces, after a `/clear` or a compaction, under the same `fld claude` start and its skill files, so the fingerprint record of the old session moves to `id` too. A session the user opens with `/resume` gets no fingerprint, as fold cannot know which skill text it read.
pub(crate) fn follow_record(
    paths: &ProjectPaths,
    agent: &AgentName,
    id: &str,
    continues: bool,
) -> io::Result<()> {
    let Some(old) = SessionRecord::for_hook(paths, agent) else {
        return Ok(());
    };
    if !is_session_id(id) || old.id == id {
        return Ok(());
    }
    write_record(&paths.main_session(agent), id, old.native.as_ref())?;
    if continues {
        let record = paths.main_session_fingerprint(agent);
        let text = std::fs::read_to_string(&record).unwrap_or_default();
        if let Some(mut loaded) = Loaded::parse(&text)
            && loaded.session == old.id
        {
            loaded.session = id.to_owned();
            fold_vcs::atomic::write_atomic(&record, loaded.render().as_bytes())?;
        }
    }
    Ok(())
}

/// The recorded session visible to this terminal's hooks.
pub(crate) fn recorded(paths: &ProjectPaths, agent: &AgentName) -> Option<String> {
    SessionRecord::for_hook(paths, agent).map(|record| record.id)
}

/// An inherited named login is not the local default, even inside another terminal's shell.
fn local_var(name: &str) -> Option<OsString> {
    if name == "CLAUDE_CONFIG_DIR" && std::env::var_os(NATIVE_ACCOUNT_ENV).is_some() {
        return None;
    }
    std::env::var_os(name)
}

fn local_config_dir(root: &Path) -> Option<PathBuf> {
    claude_config_dir(local_var).map(|dir| root.join(dir))
}

/// Whether Claude Code still has the session `id` of the project at `root`. An interactive `claude --resume` of a session it does not have stops at "No conversation found", and an `exec` cannot recover from that, so fold checks first that the session's transcript file exists. It tests only that the file is there and never opens it, because the transcript holds the user's conversation. Where the file lives is Claude Code's own layout, not a documented interface (see [`transcript_path`]): when the layout changes, the file is not found and a new session starts, which loses the old conversation but never stops the user at an error. A transcript appears only after the first message, so a session the user left empty starts again as a new one.
fn transcript_exists(config_dir: &Path, root: &Path, id: &str) -> bool {
    transcript_path(config_dir, root, id).is_some_and(|path| {
        if accounts::native_key(config_dir).is_some() {
            private_transcript(&path)
        } else {
            path.is_file()
        }
    })
}

/// A transcript in a named login may not be a link into another login or to a credential file. Check both subfolders below the registered directory too.
pub(crate) fn private_transcript(path: &Path) -> bool {
    use std::os::unix::fs::MetadataExt as _;
    let Some(project) = path.parent() else {
        return false;
    };
    let Some(projects) = project.parent() else {
        return false;
    };
    std::fs::symlink_metadata(projects).is_ok_and(|meta| meta.is_dir())
        && std::fs::symlink_metadata(project).is_ok_and(|meta| meta.is_dir())
        && std::fs::symlink_metadata(path).is_ok_and(|meta| meta.is_file() && meta.nlink() == 1)
}

/// What fold reads of the record that Claude Code keeps in `sessions/<pid>.json` of its folder for each of its running processes. Claude Code rewrites `sessionId` when the process goes to another session, as on `/clear` or `/resume`, which the process's arguments do not show. Like the place of a transcript, this layout is not a documented interface: when it changes, fold finds no process and gives no warning.
#[derive(serde::Deserialize)]
#[serde(rename_all = "camelCase")]
struct SessionProcess {
    pid: u32,
    session_id: String,
    /// The start time of the process as `/proc/<pid>/stat` gives it, which tells it from a later process with the same pid.
    proc_start: String,
}

/// The pids of the live processes that have the session `id` open by Claude Code's records in `config_dir`, lowest first. Only Linux has the `/proc` that `probe` reads, so other systems give none.
fn open_session_pids(config_dir: &Path, probe: &Probe, id: &str) -> Vec<u32> {
    let Ok(entries) = std::fs::read_dir(config_dir.join("sessions")) else {
        return Vec::new();
    };
    let mut pids: Vec<u32> = entries
        .filter_map(Result::ok)
        .map(|entry| entry.path())
        // The folder also holds key files, which fold never opens.
        .filter(|path| {
            path.extension()
                .is_some_and(|extension| extension == "json")
        })
        .filter_map(|path| {
            serde_json::from_slice::<SessionProcess>(&std::fs::read(path).ok()?).ok()
        })
        .filter(|record| record.session_id == id && runs(probe, record.pid, &record.proc_start))
        .map(|record| record.pid)
        .collect();
    pids.sort_unstable();
    pids
}

/// Whether the process `pid` that started at `start` still runs, by `/proc/<pid>/stat`: its third field is the state, `Z` or `X` once the process has ended, and its 22nd the start time. The second field, the command name, may hold spaces and parentheses, so the fields are counted after its last `)`.
fn runs(probe: &Probe, pid: u32, start: &str) -> bool {
    let Some(stat) = probe.read(&format!("/proc/{pid}/stat")) else {
        return false;
    };
    let Some((_, rest)) = stat.rsplit_once(')') else {
        return false;
    };
    let mut fields = rest.split_whitespace();
    fields
        .next()
        .is_some_and(|state| state != "Z" && state != "X")
        && fields.nth(18) == Some(start)
}

fn open_session_line(agent: &AgentName, pid: u32) -> String {
    format!(
        "warning: the last session of {agent} is still open in process {pid}; close that window, because two windows on one session split its conversation"
    )
}

/// How long `fld claude` waits for `claude --version`, which decides whether it passes an effort.
const VERSION_TIMEOUT: Duration = Duration::from_secs(10);

/// The effort `fld claude` passes: the main role's effort, else fold's default, as the supervised main gets, unless the person's own arguments name `--effort`. Claude Code takes `--effort` from [`fold_daemon::services::agents::claude::MIN_EFFORT_VERSION`] only, as for workers, so a `claude` that is older or whose `version` cannot be read gets none and runs at its own default.
fn session_effort(
    role: Option<Effort>,
    extra: &[OsString],
    version: impl FnOnce() -> Option<ClaudeVersion>,
) -> Option<Effort> {
    let own = extra.iter().any(|arg| {
        let arg = arg.to_string_lossy();
        arg == "--effort" || arg.starts_with("--effort=")
    });
    if own {
        return None;
    }
    let effort = role.unwrap_or(Effort::DEFAULT);
    (effort.accepted(Runtime::Claude) && effort_supported(version())).then_some(effort)
}

/// The `claude` run of `fld claude`: `--name`, the session and the main agent prompt, each `None` when they choose it themselves, then `first_turn`, the prompt that the session takes as its first message, and the user's own arguments last. `first_turn` comes before them so that a flag of the user's that takes several values never takes it. `socket` is the socket the user chose with `--socket` or `FOLD_SOCKET`; the session's `fld mcp` and hooks read it from `FOLD_SOCKET`, as they have no flag of their own to carry it.
#[expect(
    clippy::too_many_arguments,
    reason = "each argument is one part of the claude command line"
)]
fn command(
    claude: &Path,
    root: &Path,
    agent: &AgentName,
    start: Option<&Start>,
    prompt: Option<&Path>,
    extra: &[OsString],
    first_turn: Option<&str>,
    socket: Option<&Path>,
    own: Option<&OwnSetup>,
    account: Option<&(AccountName, Binding)>,
) -> Command {
    let mut command = Command::new(claude);
    let inherited_native = std::env::var_os(NATIVE_ACCOUNT_ENV).is_some();
    if inherited_native {
        command
            .env_remove(NATIVE_ACCOUNT_ENV)
            .env_remove("CLAUDE_CONFIG_DIR");
    }
    if inherited_native || std::env::var_os(ACCOUNT_ENV).is_some() {
        command.env_remove(ACCOUNT_ENV).env_remove(OAUTH_TOKEN_ENV);
    }
    if let Some((name, binding)) = account {
        binding.apply(&mut command, name);
        if binding.native_dir().is_some() {
            command.args(["--setting-sources", "", "--strict-mcp-config"]);
        }
    }
    // Before `--name`, which ends the list of `--mcp-config`, so that it never takes a word of the user's own arguments.
    if let Some(own) = own {
        if let Some(mcp) = &own.mcp {
            command.arg("--mcp-config").arg(mcp);
        }
        if let Some(settings) = &own.settings {
            command.arg("--settings").arg(settings);
        }
    }
    command.arg("--name").arg(agent.as_str());
    match start {
        Some(Start::New(id)) => command.arg("--session-id").arg(id),
        Some(Start::Resume(id)) => command.arg("--resume").arg(id),
        None => &mut command,
    };
    if let Some(prompt) = prompt {
        command.arg("--append-system-prompt-file").arg(prompt);
    }
    command
        .args(first_turn)
        .args(extra)
        .current_dir(root)
        .env_remove(START_DIR_ENV)
        .env_remove(crate::mcp::OMP_INBOX_ENV)
        .env_remove(crate::mcp::OMP_INBOX_KEY_ENV)
        .env_remove(crate::omp_main::HOST_DIRS_ENV)
        .env_remove(crate::omp_main::EXTENSION_VERSION_ENV)
        .env(INTERACTIVE_ROOT_ENV, root)
        .env(claude_files::AGENT_ENV, agent.as_str())
        .env(claude_files::AGENT_TAGS_ENV, MAIN_TAG);
    if let Some(socket) = socket {
        command.env(serve::SOCKET_ENV, socket);
    }
    command
}

/// Resolve the project's account without falling back to another subscription. The account's omp login is never one Claude Code can use; the omp index is read only to name that refusal.
fn project_account(
    host: &fold_core::HostPaths,
    name: &AccountName,
) -> Result<(AccountName, Binding), ClaudeError> {
    let dir = host.accounts_dir();
    match accounts::binding(&dir, name)? {
        Some((_, binding)) => Ok((name.clone(), binding)),
        None if accounts::omp::holds_anthropic(&dir, name).unwrap_or(false) => {
            Err(accounts::runtime_mismatch(
                fold_core::config::Runtime::Claude,
                fold_core::config::ANTHROPIC,
                name,
            )
            .into())
        }
        None => Err(accounts::not_found(name).into()),
    }
}

/// The fold server, the fold tools' permission and fold's hooks as `claude` flags. The server, the permission and the hooks of every fold session go only to a session of a user whose own Claude Code configuration lacks a part of fold's setup, so that the main agent has its tools all the same. The values are JSON text, which Claude Code takes in place of a file. A part the user's configuration holds is not passed again: Claude Code defines no order between a `--mcp-config` server and a configured one of the same name, and settings add nothing to a user's settings that already allow the fold tools and run fold's hooks. The settings always hold [`main_hooks`], which only the main agent's session runs, and Claude Code merges hooks across its settings.
#[derive(Debug, Clone, PartialEq, Eq)]
struct OwnSetup {
    mcp: Option<String>,
    settings: Option<String>,
}

impl OwnSetup {
    fn new(agent: &AgentName, files: Option<&UserFiles>, own_settings: bool) -> Self {
        let fold = std::env::current_exe().unwrap_or_else(|_| PathBuf::from("fld"));
        Self::for_binary(
            &fold,
            agent,
            files.is_some_and(claude_user::holds_server),
            files.is_some_and(claude_user::holds_settings),
            own_settings,
        )
    }

    /// With `own_settings`, the user's own arguments set `--settings`: a user who holds fold's settings then gets none from fold, so the user's file is the one `claude` reads, and the main agent's own hooks wait for a start without it.
    fn for_binary(
        fold: &Path,
        agent: &AgentName,
        holds_server: bool,
        holds_settings: bool,
        own_settings: bool,
    ) -> Self {
        let mcp = (!holds_server).then(|| {
            let server = serde_json::json!({
                "command": fold,
                "args": [MCP_COMMAND],
                "env": {(claude_files::AGENT_ENV): agent.as_str()},
            });
            let mut servers = serde_json::Map::new();
            servers.insert(claude_files::MCP_SERVER_NAME.to_owned(), server);
            serde_json::json!({ claude_files::MCP_SERVERS_KEY: servers }).to_string()
        });
        let mut settings = match (holds_settings, own_settings) {
            (true, true) => None,
            (true, false) => Some(serde_json::json!({"hooks": {}})),
            (false, _) => Some(session_settings()),
        };
        if let Some(settings) = &mut settings
            && let (Some(hooks), serde_json::Value::Object(main)) =
                (settings["hooks"].as_object_mut(), main_hooks())
        {
            hooks.extend(main);
        }
        Self {
            mcp,
            settings: settings.map(|settings| settings.to_string()),
        }
    }
}

/// The daemon's refusal of `response` as the error `fld claude` stops with.
pub(crate) fn accepted(response: &Response) -> Result<(), ClaudeError> {
    if response.is_success() {
        return Ok(());
    }
    let refusal = response.refusal();
    Err(ClaudeError::Refused {
        code: refusal
            .code
            .unwrap_or_else(|| codes::INTERNAL_ERROR.to_owned()),
        message: refusal
            .message
            .unwrap_or_else(|| "the daemon refused the request".to_owned()),
        hint: refusal.hint,
    })
}

/// Refuses before `claude` starts when the project has fold run its main agent as a supervised worker, so no second main agent runs beside it.
pub(crate) fn not_supervised(config: &ProjectConfig) -> Result<(), ClaudeError> {
    if !config.main.supervised {
        return Ok(());
    }
    Err(ClaudeError::Refused {
        code: codes::MAIN_SUPERVISED.to_owned(),
        message: "fold runs the main agent of this project as a supervised worker, so `fld claude` starts no second one".to_owned(),
        hint: Some("talk to the main agent in the fold web app; to run it here instead, set supervised = false under [main] in .fold/config.toml and stop the supervised main on the Agents screen".to_owned()),
    })
}

/// Refuses before `claude` starts when the main role runs on omp: the person's own main window on omp is the one that `omp_command` starts. Reached only when [`not_supervised`] let the start through, so the project runs its main agent in a terminal.
fn not_on_omp(config: &ProjectConfig, omp_command: &str) -> Result<(), ClaudeError> {
    if config.role(Role::Main).runtime != Runtime::Omp {
        return Ok(());
    }
    Err(ClaudeError::Refused {
        code: codes::INVALID_CONFIG.to_owned(),
        message: "the main role runs on omp, so `fld claude` starts no Claude Code session as the main agent".to_owned(),
        hint: Some(format!("run `{omp_command}` to start the main agent in your own omp window, or set runtime = \"claude\" under [roles.main] in .fold/config.toml to run it in Claude Code")),
    })
}

/// Refuses before `claude` starts when another agent already has the `main` tag, which the session's adapter would get at its handshake.
pub(crate) fn main_is_free(response: &Response, agent: &AgentName) -> Result<(), ClaudeError> {
    accepted(response)?;
    let holder = response.body["agents"]
        .as_array()
        .into_iter()
        .flatten()
        .find(|row| {
            row["tags"]
                .as_array()
                .is_some_and(|tags| tags.iter().any(|tag| tag == MAIN_TAG))
        })
        .and_then(|row| row["name"].as_str());
    match holder {
        Some(holder) if holder != agent.as_str() => Err(ClaudeError::Refused {
            code: codes::MAIN_TAG_DENIED.to_owned(),
            message: format!("agent {holder} is the main agent of this project"),
            hint: Some(format!(
                "run `fld claude --name {holder}` to continue as it"
            )),
        }),
        _ => Ok(()),
    }
}

/// The daemon route that asks the live main session for its hand-off note before a takeover.
const HANDOFF_REQUEST_PATH: &str = "/api/v1/hooks/main-handoff-request";

/// How long `fld claude` waits for the answer of [`HANDOFF_REQUEST_PATH`]: longer than the daemon's own wait, so the daemon's answer ends the wait.
const HANDOFF_REQUEST_TIMEOUT: Duration = Duration::from_secs(MAIN_HANDOFF_WAIT.as_secs() + 15);

/// The line `fld claude` prints while the old main session writes its hand-off note.
fn handoff_wait_line() -> String {
    format!(
        "asking the live main session to write its hand-off note first; this waits up to {} s",
        MAIN_HANDOFF_WAIT.as_secs()
    )
}

/// Before a takeover of the live main session of `agent` in the project at `root`: prints [`handoff_wait_line`] to `out`, posts [`HANDOFF_REQUEST_PATH`] through `request` and waits for the daemon's answer at most [`HANDOFF_REQUEST_TIMEOUT`]. Every answer, a refusal, an error and the timeout end the wait the same way, and the takeover goes on, so it returns nothing.
pub(crate) async fn ask_for_handoff(
    out: &mut impl io::Write,
    root: &Path,
    agent: &AgentName,
    request: impl AsyncFnOnce(Method, &str, &serde_json::Value) -> Result<Response, ClientError>,
) {
    let _ = crate::output::line(out, &handoff_wait_line());
    let body = serde_json::json!({"cwd": root.to_string_lossy(), "agent": agent.as_str()});
    let _ = tokio::time::timeout(
        HANDOFF_REQUEST_TIMEOUT,
        request(Method::POST, HANDOFF_REQUEST_PATH, &body),
    )
    .await;
}

/// The line `fld claude` and `fld omp`, named `command`, print before they start a session that takes over the live sessions of `agent` in the daemon's agent list `response`; `None` when the agent has none. The daemon closes them when the new session's adapter connects, or when the new omp window starts.
pub(crate) fn takeover_line(
    response: &Response,
    agent: &AgentName,
    command: &str,
) -> Option<String> {
    let live = response.body["agents"]
        .as_array()
        .into_iter()
        .flatten()
        .find(|row| row["name"] == agent.as_str())
        .and_then(|row| row["sessions"].as_u64())
        .filter(|count| *count > 0)?;
    let (sessions, kept) = if live == 1 {
        ("the live main session".to_owned(), "both")
    } else {
        (format!("the {live} live main sessions"), "all of them")
    };
    Some(format!(
        "this session takes over {sessions} of {agent}, whose fold tools stop; to keep {kept} connected, run `{command} --keep-others`"
    ))
}

#[cfg(test)]
mod tests {
    use std::collections::BTreeMap;

    use clap::Parser;
    use fold_core::roles::update_note;
    use serde_json::json;

    use super::*;

    #[derive(Parser, Debug)]
    struct Wrapper {
        #[command(flatten)]
        args: ClaudeArgs,
    }

    fn parse(args: &[&str]) -> Result<Wrapper, clap::Error> {
        Wrapper::try_parse_from(std::iter::once("claude").chain(args.iter().copied()))
    }

    #[derive(Parser, Debug)]
    struct NewWrapper {
        #[command(flatten)]
        args: NewArgs,
    }

    fn parse_new(args: &[&str]) -> Result<NewArgs, clap::Error> {
        NewWrapper::try_parse_from(std::iter::once("new").chain(args.iter().copied()))
            .map(|wrapper| wrapper.args)
    }

    const ID: &str = "0f8e2c1a-5b7d-4c3e-9a1f-2d4b6c8e0a13";

    #[test]
    fn fld_new_takes_claude_as_an_optional_target() {
        let bare = parse_new(&[]).unwrap();
        assert_eq!(bare.target, None);
        assert_eq!(bare.claude.name, "main");
        let named = parse_new(&["claude", "--name", "lead", "--", "--model", "opus"]).unwrap();
        assert_eq!(named.target, Some(NewTarget::Claude));
        assert_eq!(named.claude.name, "lead");
        assert_eq!(named.claude.claude_args, ["--model", "opus"]);
        let rest = parse_new(&["--", "claude"]).unwrap();
        assert_eq!(rest.target, None);
        assert_eq!(rest.claude.claude_args, ["claude"]);
        let omp = parse_new(&["omp", "--keep-others", "--", "--model", "x/y"]).unwrap();
        assert_eq!(omp.target, Some(NewTarget::Omp));
        assert!(omp.claude.keep_others);
        assert_eq!(omp.claude.claude_args, ["--model", "x/y"]);
        assert!(parse_new(&["codex"]).is_err());
    }

    #[test]
    fn the_socket_comes_from_fold_socket_as_its_session_reads_it() {
        use clap::CommandFactory;
        let command = Wrapper::command();
        let socket = command
            .get_arguments()
            .find(|arg| arg.get_id() == "socket")
            .unwrap();
        assert_eq!(socket.get_env(), Some(std::ffi::OsStr::new("FOLD_SOCKET")));
    }

    #[test]
    fn only_a_live_process_of_the_session_counts_as_open() {
        let dir = tempfile::tempdir().unwrap();
        let (config, root) = (dir.path().join("claude"), dir.path().join("root"));
        let probe = Probe::new(&root);
        assert!(
            open_session_pids(&config, &probe, ID).is_empty(),
            "no folder"
        );
        let sessions = config.join("sessions");
        std::fs::create_dir_all(&sessions).unwrap();
        let record = |pid: u32, session: &str| {
            let record = json!({"pid": pid, "sessionId": session, "procStart": "900", "kind": "interactive"});
            std::fs::write(sessions.join(format!("{pid}.json")), record.to_string()).unwrap();
        };
        // The fields after the command name: the state, 18 others and the start time.
        let process = |pid: u32, state: &str, start: &str| {
            let folder = root.join(format!("proc/{pid}"));
            std::fs::create_dir_all(&folder).unwrap();
            let others = vec!["0"; 18].join(" ");
            let stat = format!("{pid} (claude ) x) {state} {others} {start} 0\n");
            std::fs::write(folder.join("stat"), stat).unwrap();
        };
        for (pid, session, state, start) in [
            (41, ID, "S", "900"),
            (7, ID, "R", "900"),
            (42, "another-session", "S", "900"),
            (43, ID, "S", "901"),
            (44, ID, "Z", "900"),
            (45, ID, "X", "900"),
        ] {
            record(pid, session);
            process(pid, state, start);
        }
        record(46, ID);
        std::fs::write(sessions.join("47.json"), "not json").unwrap();
        process(48, "S", "900");
        std::fs::write(
            sessions.join("48.abc.key"),
            json!({"pid": 48, "sessionId": ID, "procStart": "900"}).to_string(),
        )
        .unwrap();
        assert_eq!(open_session_pids(&config, &probe, ID), [7, 41]);
    }

    #[test]
    fn a_new_session_id_counts_as_one() {
        assert!(is_session_id(&new_session_id().unwrap()));
    }

    #[test]
    fn a_transcript_counts_only_in_the_folder_of_the_root() {
        let config = tempfile::tempdir().unwrap();
        let root = Path::new("/home/ana/my.app/web_2");
        assert!(!transcript_exists(config.path(), root, ID));
        let other = config.path().join("projects/-home-ana-other");
        std::fs::create_dir_all(&other).unwrap();
        std::fs::write(other.join(format!("{ID}.jsonl")), "").unwrap();
        assert!(!transcript_exists(config.path(), root, ID));
        let folder = config.path().join("projects/-home-ana-my-app-web-2");
        std::fs::create_dir_all(&folder).unwrap();
        assert!(!transcript_exists(config.path(), root, ID));
        std::fs::write(folder.join(format!("{ID}.jsonl")), "").unwrap();
        assert!(transcript_exists(config.path(), root, ID));
        assert!(!transcript_exists(
            config.path(),
            root,
            &ID.replace('0', "1")
        ));
    }

    #[test]
    fn a_long_root_matches_its_cut_folder_name() {
        let config = tempfile::tempdir().unwrap();
        let root = PathBuf::from(format!("/{}", "a".repeat(250)));
        assert!(!transcript_exists(config.path(), &root, ID));
        let cut = format!("-{}-1x2y3z", "a".repeat(199));
        let folder = config.path().join("projects").join(cut);
        std::fs::create_dir_all(&folder).unwrap();
        std::fs::write(folder.join(format!("{ID}.jsonl")), "").unwrap();
        assert!(transcript_exists(config.path(), &root, ID));
        assert!(!transcript_exists(
            config.path(),
            &root,
            &ID.replace('0', "1")
        ));
        let other = "11111111-2222-4333-8444-555555555555";
        let uncut = config
            .path()
            .join("projects")
            .join(format!("-{}", "a".repeat(250)));
        std::fs::create_dir_all(&uncut).unwrap();
        std::fs::write(uncut.join(format!("{other}.jsonl")), "").unwrap();
        assert!(
            !transcript_exists(config.path(), &root, other),
            "only the cut name, a dash and the hash"
        );
    }

    #[test]
    fn a_character_outside_utf16s_basic_plane_counts_as_two_dashes() {
        let config = tempfile::tempdir().unwrap();
        let root = Path::new("/home/ana/\u{1f642}app");
        let folder = config.path().join("projects/-home-ana---app");
        std::fs::create_dir_all(&folder).unwrap();
        std::fs::write(folder.join(format!("{ID}.jsonl")), "").unwrap();
        assert!(transcript_exists(config.path(), root, ID));
    }

    #[test]
    fn the_users_own_session_arguments_replace_folds() {
        let picks =
            |args: &[&str]| picks_session(&args.iter().map(OsString::from).collect::<Vec<_>>());
        for chosen in [
            &["-c"][..],
            &["--continue"],
            &["-r"],
            &["--resume", ID],
            &["--model", "opus", "--resume=x"],
            &["--session-id", ID],
            &["--session-id=x"],
        ] {
            assert!(picks(chosen), "{chosen:?}");
        }
        for other in [&[][..], &["--model", "opus"], &["--resumes"], &["-p", "hi"]] {
            assert!(!picks(other), "{other:?}");
        }
    }

    #[test]
    fn the_users_own_system_prompt_replaces_folds() {
        let picks = |args: &[&str]| {
            picks_system_prompt(&args.iter().map(OsString::from).collect::<Vec<_>>())
        };
        for chosen in [
            &["--system-prompt", "be brief"][..],
            &["--system-prompt=be brief"],
            &["--model", "opus", "--system-prompt-file", "p.md"],
            &["--system-prompt-file=p.md"],
            &["--append-system-prompt", "x"],
            &["--append-system-prompt=x"],
            &["--append-system-prompt-file", "p.md"],
            &["--append-system-prompt-file=p.md"],
        ] {
            assert!(picks(chosen), "{chosen:?}");
        }
        for other in [
            &[][..],
            &["--model", "opus"],
            &["--resume", ID],
            &["--system-prompts"],
            &["--append-system-prompt-files=p.md"],
        ] {
            assert!(!picks(other), "{other:?}");
        }
    }

    #[test]
    fn the_prompt_is_the_projects_own_or_the_shipped_one_written_into_fold() {
        let project = tempfile::tempdir().unwrap();
        let paths = ProjectPaths::new(project.path());
        let shipped = prompt_file(&paths).unwrap();
        assert_eq!(shipped, paths.main_prompt_file());
        assert_eq!(
            std::fs::read_to_string(&shipped).unwrap(),
            fold_core::main_prompt()
        );
        std::fs::write(&shipped, "stale").unwrap();
        prompt_file(&paths).unwrap();
        assert_eq!(
            std::fs::read_to_string(&shipped).unwrap(),
            fold_core::main_prompt(),
            "each start writes the prompt of the installed fld"
        );
        let own = paths.main_role_prompt();
        std::fs::create_dir_all(own.parent().unwrap()).unwrap();
        std::fs::write(&own, "# Our main agent\n").unwrap();
        assert_eq!(prompt_file(&paths).unwrap(), shipped);
        assert_eq!(
            std::fs::read_to_string(&shipped).unwrap(),
            fold_core::with_shared_rules("# Our main agent\n")
        );
        assert_eq!(std::fs::read_to_string(&own).unwrap(), "# Our main agent\n");

        std::fs::remove_dir_all(paths.fold_dir()).unwrap();
        std::fs::write(paths.fold_dir(), "").unwrap();
        assert!(prompt_file(&paths).is_err());
    }

    #[test]
    fn continue_resumes_the_recorded_session_while_claude_has_it() {
        let config = tempfile::tempdir().unwrap();
        let project = tempfile::tempdir().unwrap();
        let paths = ProjectPaths::new(project.path());
        std::fs::create_dir_all(paths.fold_dir()).unwrap();
        let main = AgentName::parse("main").unwrap();
        let lead = AgentName::parse("lead").unwrap();
        let fresh = |id: &'static str| move || Ok::<_, ClaudeError>(id.to_owned());
        let begin = |agent: &AgentName, session, config: Option<&Path>, new_id| {
            start(&paths, agent, session, config, None, new_id)
        };
        let continued = begin(&main, Session::Continue, Some(config.path()), fresh(ID));
        assert_eq!(continued.unwrap(), Start::New(ID.to_owned()));
        assert_eq!(
            std::fs::read_to_string(paths.main_session(&main)).unwrap(),
            format!("{ID}\n")
        );
        let other = "11111111-2222-4333-8444-555555555555";
        let empty = begin(&main, Session::Continue, Some(config.path()), fresh(other));
        assert_eq!(
            empty.unwrap(),
            Start::New(other.to_owned()),
            "no transcript yet"
        );

        let name: String = project
            .path()
            .to_string_lossy()
            .chars()
            .map(|c| if c.is_ascii_alphanumeric() { c } else { '-' })
            .collect();
        let folder = config.path().join("projects").join(name);
        std::fs::create_dir_all(&folder).unwrap();
        std::fs::write(folder.join(format!("{other}.jsonl")), "").unwrap();
        let resumed = begin(&main, Session::Continue, Some(config.path()), fresh(ID));
        assert_eq!(resumed.unwrap(), Start::Resume(other.to_owned()));
        let own = begin(&lead, Session::Continue, Some(config.path()), fresh(ID));
        assert_eq!(
            own.unwrap(),
            Start::New(ID.to_owned()),
            "another name never resumes the session of main"
        );
        assert_eq!(recorded(&paths, &main).as_deref(), Some(other));
        assert_eq!(recorded(&paths, &lead).as_deref(), Some(ID));
        let no_config = begin(&main, Session::Continue, None, fresh(ID));
        assert_eq!(no_config.unwrap(), Start::New(ID.to_owned()));
        let new = begin(&main, Session::New, Some(config.path()), fresh(other));
        assert_eq!(new.unwrap(), Start::New(other.to_owned()));
        std::fs::write(paths.main_session(&main), "not an id\n").unwrap();
        let bad = begin(&main, Session::Continue, Some(config.path()), fresh(ID));
        assert_eq!(bad.unwrap(), Start::New(ID.to_owned()));

        std::fs::remove_dir_all(paths.fold_dir()).unwrap();
        std::fs::write(paths.fold_dir(), "").unwrap();
        let unrecorded = begin(&main, Session::New, Some(config.path()), fresh(ID));
        assert!(matches!(unrecorded, Err(ClaudeError::Record(_))));
        let failed = start(
            &paths,
            &main,
            Session::New,
            Some(config.path()),
            None,
            || Err(ClaudeError::Runtime(io::Error::other("x"))),
        );
        assert!(matches!(failed, Err(ClaudeError::Runtime(_))));
    }

    #[test]
    fn a_new_session_keeps_the_session_that_the_record_named_before_it() {
        let project = tempfile::tempdir().unwrap();
        let paths = ProjectPaths::new(project.path());
        std::fs::create_dir_all(paths.fold_dir()).unwrap();
        let main = AgentName::parse("main").unwrap();
        let other = "11111111-2222-4333-8444-555555555555";
        let third = "33333333-2222-4333-8444-555555555555";
        let fresh = |id: &'static str| move || Ok::<_, ClaudeError>(id.to_owned());

        // The first session replaces none.
        start(&paths, &main, Session::New, None, None, fresh(ID)).unwrap();
        assert_eq!(take_replaced(&paths, &main, ID), None);
        // `fld new`, and `fld claude` without the old transcript, replace the recorded one.
        start(&paths, &main, Session::New, None, None, fresh(other)).unwrap();
        assert_eq!(take_replaced(&paths, &main, third), None, "another id");
        assert_eq!(take_replaced(&paths, &main, other).as_deref(), Some(ID));
        assert_eq!(take_replaced(&paths, &main, other), None, "taken once");
        start(&paths, &main, Session::Continue, None, None, fresh(third)).unwrap();
        // A start that records no other session clears an old marker.
        start(&paths, &main, Session::New, None, None, fresh(third)).unwrap();
        assert_eq!(take_replaced(&paths, &main, third), None);
        std::fs::write(paths.main_session(&main), "not an id\n").unwrap();
        start(&paths, &main, Session::New, None, None, fresh(other)).unwrap();
        assert_eq!(take_replaced(&paths, &main, other), None);
    }

    #[test]
    fn only_a_resumed_session_of_another_fingerprint_gets_the_note() {
        let other = "11111111-2222-4333-8444-555555555555";
        let tools = BTreeMap::from([("get_task".to_owned(), "11".to_owned())]);
        let current = |fingerprint| Current {
            fingerprint,
            tools: &tools,
        };
        let new = Start::New(ID.to_owned());
        let resume = Start::Resume(ID.to_owned());
        let recorded = current("aaaa").loaded_by(ID);
        assert_eq!(start_note(Some(&recorded), &new, current("bbbb")), None);
        assert_eq!(start_note(None, &new, current("bbbb")), None);
        assert_eq!(start_note(Some(&recorded), &resume, current("aaaa")), None);
        assert_eq!(
            start_note(Some(&recorded), &resume, current("bbbb")),
            Some(update_note(Role::Main)),
            "no tool changed, so the note names none"
        );
        assert!(
            start_note(
                Some(&recorded),
                &Start::Resume(other.to_owned()),
                current("aaaa")
            )
            .is_some(),
            "a record of another session says nothing of this one"
        );
        assert!(start_note(None, &resume, current("aaaa")).is_some());
    }

    #[test]
    fn a_new_start_records_its_session_with_what_it_loads() {
        let project = tempfile::tempdir().unwrap();
        let paths = ProjectPaths::new(project.path());
        std::fs::create_dir_all(paths.fold_dir().join("sessions")).unwrap();
        let record = paths.main_session_fingerprint(&AgentName::parse("main").unwrap());
        let tools = BTreeMap::from([("get_task".to_owned(), "11".to_owned())]);
        let loaded = Current {
            fingerprint: "aaaa",
            tools: &tools,
        }
        .loaded_by(ID);
        record_loaded(&record, &loaded);
        assert_eq!(
            std::fs::read_to_string(&record).unwrap(),
            format!("{ID} aaaa\nget_task 11\n")
        );
        std::fs::remove_dir_all(paths.fold_dir()).unwrap();
        std::fs::write(paths.fold_dir(), "a file where the folder goes").unwrap();
        record_loaded(&record, &loaded);
        assert!(
            !record.exists(),
            "a record that cannot be written stops nothing"
        );
    }

    #[test]
    fn the_note_goes_beside_flags_and_their_values_only() {
        let args = |args: &[&str]| args.iter().map(OsString::from).collect::<Vec<_>>();
        assert!(takes_prompt(&[]));
        assert!(takes_prompt(&args(&["--model", "opus"])));
        assert!(takes_prompt(&args(&["--model=opus", "--verbose"])));
        assert!(takes_prompt(&args(&["--verbose", "--model", "opus", "-d"])));
        for refused in [
            &["hello"][..],
            &["--model", "opus", "hello"],
            &["--model=opus", "hello"],
            &["-p"],
            &["--print"],
            &["--print=yes"],
            &["--", "--model"],
            &["--add-dir", "a", "b"],
        ] {
            assert!(!takes_prompt(&args(refused)), "{refused:?}");
        }
    }

    #[test]
    fn a_first_turn_comes_before_the_users_own_arguments() {
        let agent = AgentName::parse("main").unwrap();
        let extra = [OsString::from("--add-dir"), OsString::from("/srv/docs")];
        let args: Vec<_> = command(
            Path::new("claude"),
            Path::new("/src/app"),
            &agent,
            Some(&Start::Resume(ID.to_owned())),
            Some(Path::new("/src/app/.fold/main.md")),
            &extra,
            Some("Load the skill."),
            None,
            None,
            None,
        )
        .get_args()
        .map(ToOwned::to_owned)
        .collect();
        assert_eq!(
            args,
            [
                "--name",
                "main",
                "--resume",
                ID,
                "--append-system-prompt-file",
                "/src/app/.fold/main.md",
                "Load the skill.",
                "--add-dir",
                "/srv/docs"
            ]
        );
    }

    #[test]
    fn a_record_follows_the_session_only_for_an_agent_that_has_one() {
        let project = tempfile::tempdir().unwrap();
        let paths = ProjectPaths::new(project.path());
        let main = AgentName::parse("main").unwrap();
        let worker = AgentName::parse("web-worker").unwrap();
        let other = "11111111-2222-4333-8444-555555555555";
        follow_record(&paths, &worker, other, true).unwrap();
        assert!(
            !paths.main_session(&worker).exists(),
            "a worker gets no record"
        );
        write_record(&paths.main_session(&main), ID, None).unwrap();
        follow_record(&paths, &main, "not an id", true).unwrap();
        assert_eq!(recorded(&paths, &main).as_deref(), Some(ID));
        follow_record(&paths, &main, other, false).unwrap();
        assert_eq!(recorded(&paths, &main).as_deref(), Some(other));
        follow_record(&paths, &main, other, false).unwrap();
        assert_eq!(
            std::fs::read_to_string(paths.main_session(&main)).unwrap(),
            format!("{other}\n")
        );
    }

    #[test]
    fn a_cleared_session_takes_the_fingerprint_and_a_resumed_one_does_not() {
        let project = tempfile::tempdir().unwrap();
        let paths = ProjectPaths::new(project.path());
        let main = AgentName::parse("main").unwrap();
        let record = paths.main_session_fingerprint(&main);
        let cleared = "11111111-2222-4333-8444-555555555555";
        let resumed = "22222222-3333-4444-8555-666666666666";
        write_record(&paths.main_session(&main), ID, None).unwrap();
        std::fs::write(&record, format!("{ID} aaaa\n")).unwrap();
        follow_record(&paths, &main, cleared, true).unwrap();
        assert_eq!(recorded(&paths, &main).as_deref(), Some(cleared));
        assert_eq!(
            std::fs::read_to_string(&record).unwrap(),
            format!("{cleared} aaaa\n")
        );
        follow_record(&paths, &main, resumed, false).unwrap();
        assert_eq!(recorded(&paths, &main).as_deref(), Some(resumed));
        assert_eq!(
            std::fs::read_to_string(&record).unwrap(),
            format!("{cleared} aaaa\n"),
            "a session opened with /resume keeps no fingerprint"
        );
        follow_record(&paths, &main, ID, true).unwrap();
        assert_eq!(
            std::fs::read_to_string(&record).unwrap(),
            format!("{cleared} aaaa\n"),
            "a fingerprint of another session never moves"
        );
    }

    #[test]
    fn a_session_without_the_user_setup_gets_fold_by_flags_before_the_name() {
        let agent = AgentName::parse("main").unwrap();
        let own = OwnSetup::for_binary(Path::new("/bin/fld"), &agent, false, false, false);
        let own_settings = own.settings.clone().unwrap();
        let own_mcp = own.mcp.clone().unwrap();
        let mcp: serde_json::Value = serde_json::from_str(&own_mcp).unwrap();
        assert_eq!(
            mcp,
            serde_json::json!({"mcpServers": {"fold": {"command": "/bin/fld", "args": ["mcp"], "env": {"FOLD_AGENT": "main"}}}})
        );
        let settings: serde_json::Value = serde_json::from_str(&own_settings).unwrap();
        assert_eq!(
            settings["permissions"]["allow"],
            serde_json::json!(["mcp__fold"])
        );
        assert_eq!(
            settings["hooks"]["Stop"][0]["hooks"][0]["command"],
            "fld hook stop"
        );
        assert_eq!(
            settings["hooks"]["UserPromptSubmit"][0]["hooks"][0]["command"],
            "fld hook user-prompt-submit"
        );
        let command = command(
            Path::new("claude"),
            Path::new("/src/app"),
            &agent,
            None,
            None,
            &[OsString::from("hello")],
            None,
            None,
            Some(&own),
            None,
        );
        let args: Vec<_> = command.get_args().collect();
        assert_eq!(
            args,
            [
                "--mcp-config",
                own_mcp.as_str(),
                "--settings",
                own_settings.as_str(),
                "--name",
                "main",
                "hello"
            ]
        );
        let server_held = OwnSetup::for_binary(Path::new("/bin/fld"), &agent, true, false, false);
        assert_eq!(server_held.mcp, None);
        assert_eq!(server_held.settings.as_deref(), Some(own_settings.as_str()));
        let settings_held = OwnSetup::for_binary(Path::new("/bin/fld"), &agent, false, true, false);
        assert_eq!(settings_held.mcp.as_deref(), Some(own_mcp.as_str()));
        let only_main: serde_json::Value =
            serde_json::from_str(settings_held.settings.as_deref().unwrap()).unwrap();
        assert_eq!(
            only_main,
            serde_json::json!({"hooks": main_hooks()}),
            "a user who runs fold's hooks gets only the main agent's own"
        );
        let held = OwnSetup::for_binary(Path::new("/bin/fld"), &agent, true, true, false);
        let args: Vec<_> = super::command(
            Path::new("claude"),
            Path::new("/src/app"),
            &agent,
            None,
            None,
            &[],
            None,
            None,
            Some(&held),
            None,
        )
        .get_args()
        .map(ToOwned::to_owned)
        .collect();
        assert_eq!(
            args,
            [
                "--settings",
                settings_held.settings.as_deref().unwrap(),
                "--name",
                "main"
            ]
        );
        let users_own = OwnSetup::for_binary(Path::new("/bin/fld"), &agent, true, true, true);
        assert_eq!(
            users_own.settings, None,
            "the user's own --settings is the only one"
        );
        let lacking = OwnSetup::for_binary(Path::new("/bin/fld"), &agent, true, false, true);
        assert_eq!(lacking.settings.as_deref(), Some(own_settings.as_str()));
        assert!(picks_settings(&[
            OsString::from("--settings"),
            OsString::from("x.json")
        ]));
        assert!(picks_settings(&[OsString::from("--settings=x.json")]));
        assert!(!picks_settings(&[OsString::from("--model")]));
    }

    #[test]
    fn the_name_defaults_to_main_and_the_rest_goes_to_claude() {
        let parsed = parse(&[]).unwrap().args;
        assert_eq!(parsed.name, "main");
        assert!(parsed.claude_args.is_empty());
        let parsed = parse(&["--name", "lead", "--", "--model", "opus", "--name"])
            .unwrap()
            .args;
        assert_eq!(parsed.name, "lead");
        assert_eq!(parsed.claude_args, ["--model", "opus", "--name"]);
        assert!(parse(&["--model"]).is_err());
        assert!(!parse(&[]).unwrap().args.keep_others);
        let kept = parse(&["--keep-others", "--", "--keep-others"])
            .unwrap()
            .args;
        assert!(kept.keep_others);
        assert_eq!(kept.claude_args, ["--keep-others"]);
        assert!(
            parse_new(&["claude", "--keep-others"])
                .unwrap()
                .claude
                .keep_others
        );
    }

    #[test]
    fn the_projects_account_reaches_only_the_claude_command_and_never_its_arguments() {
        let agent = AgentName::parse("main").unwrap();
        let secret = "sk-ant-oat01-aaaaaaaaaaaaaaaaaaaaaaaa";
        let token = fold_core::accounts::check_token(secret).unwrap();
        let account = (AccountName::parse("work-a").unwrap(), Binding::Token(token));
        let with = command(
            Path::new("claude"),
            Path::new("/src/app"),
            &agent,
            None,
            None,
            &[],
            None,
            None,
            None,
            Some(&account),
        );
        let env: Vec<(String, Option<String>)> = with
            .get_envs()
            .map(|(key, value)| {
                (
                    key.to_string_lossy().into_owned(),
                    value.map(|value| value.to_string_lossy().into_owned()),
                )
            })
            .collect();
        let given = env
            .iter()
            .find(|(key, _)| key == OAUTH_TOKEN_ENV)
            .and_then(|(_, value)| value.as_deref());
        assert!(given == Some(secret), "the token is in the environment");
        assert!(env.contains(&(ACCOUNT_ENV.to_owned(), Some("work-a".to_owned()))));
        assert!(
            !with
                .get_args()
                .any(|arg| arg.to_string_lossy().contains(secret)),
            "no argument holds the token"
        );
        let without = command(
            Path::new("claude"),
            Path::new("/src/app"),
            &agent,
            None,
            None,
            &[],
            None,
            None,
            None,
            None,
        );
        assert!(
            !without
                .get_envs()
                .any(|(key, _)| key == OAUTH_TOKEN_ENV || key == ACCOUNT_ENV),
            "without an account fold leaves the login as it is"
        );
        let host = fold_core::HostPaths::new(Some("/nowhere-fold-test"), None).unwrap();
        let missing = project_account(&host, &account.0).unwrap_err();
        assert_eq!(missing.code(), Some(codes::ACCOUNT_NOT_FOUND));
        assert!(missing.hint().unwrap().contains("fld account add work-a"));
    }

    #[test]
    fn fld_claude_never_runs_on_the_omp_login_of_its_account() {
        use std::os::unix::fs::PermissionsExt as _;

        let data = tempfile::tempdir().unwrap();
        let host = fold_core::HostPaths::new(data.path().to_str(), None).unwrap();
        let dir = host.accounts_dir();
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::set_permissions(&dir, std::fs::Permissions::from_mode(0o700)).unwrap();
        let index = accounts::omp::index_path(&dir);
        std::fs::write(
            &index,
            serde_json::json!({"accounts": [{
                "name": "work-a", "provider": "anthropic", "profile": "fold-work-a", "added_at": 1,
                "identity": "b".repeat(64), "rpc_identity": "a".repeat(64), "key": "a".repeat(32)
            }]})
            .to_string(),
        )
        .unwrap();
        std::fs::set_permissions(&index, std::fs::Permissions::from_mode(0o600)).unwrap();
        let name = AccountName::parse("work-a").unwrap();
        let refused = project_account(&host, &name).unwrap_err();
        assert_eq!(refused.code(), Some(codes::ACCOUNT_RUNTIME_MISMATCH));
        assert!(
            refused
                .hint()
                .unwrap()
                .starts_with("add a Claude Code login to work-a"),
            "{:?}",
            refused.hint()
        );
    }

    #[test]
    fn claude_runs_in_the_root_with_the_name_and_the_main_tag() {
        let agent = AgentName::parse("main").unwrap();
        let extra = [OsString::from("--model"), OsString::from("opus")];
        let resumed = command(
            Path::new("claude"),
            Path::new("/src/app"),
            &agent,
            Some(&Start::Resume(ID.to_owned())),
            Some(Path::new("/src/app/.fold/sessions/prompt.md")),
            &extra,
            None,
            None,
            None,
            None,
        );
        let args: Vec<_> = resumed.get_args().collect();
        assert_eq!(
            args,
            [
                "--name",
                "main",
                "--resume",
                ID,
                "--append-system-prompt-file",
                "/src/app/.fold/sessions/prompt.md",
                "--model",
                "opus"
            ]
        );
        let own = command(
            Path::new("claude"),
            Path::new("/src/app"),
            &agent,
            None,
            None,
            &[OsString::from("-c")],
            None,
            None,
            None,
            None,
        );
        let args: Vec<_> = own.get_args().collect();
        assert_eq!(args, ["--name", "main", "-c"]);
        let command = command(
            Path::new("claude"),
            Path::new("/src/app"),
            &agent,
            Some(&Start::New(ID.to_owned())),
            Some(Path::new("/src/app/.fold/roles/main.md")),
            &extra,
            None,
            Some(Path::new("/run/by-hand.sock")),
            None,
            None,
        );
        assert_eq!(command.get_program(), "claude");
        let args: Vec<_> = command.get_args().collect();
        assert_eq!(
            args,
            [
                "--name",
                "main",
                "--session-id",
                ID,
                "--append-system-prompt-file",
                "/src/app/.fold/roles/main.md",
                "--model",
                "opus"
            ]
        );
        assert_eq!(command.get_current_dir(), Some(Path::new("/src/app")));
        let envs: Vec<_> = command.get_envs().collect();
        assert!(envs.contains(&("FOLD_AGENT".as_ref(), Some("main".as_ref()))));
        assert!(envs.contains(&("FOLD_AGENT_TAGS".as_ref(), Some("main".as_ref()))));
        assert!(envs.contains(&("FOLD_SOCKET".as_ref(), Some("/run/by-hand.sock".as_ref()))));
        assert!(!own.get_envs().any(|(name, _)| name == "FOLD_SOCKET"));
    }

    #[test]
    fn another_main_agent_refuses_the_start_and_the_same_one_continues() {
        let agent = AgentName::parse("main").unwrap();
        let agents = |name: &str| Response {
            status: 200,
            body: json!({"agents": [
                {"name": "backend", "tags": ["review"]},
                {"name": name, "tags": ["main"]},
            ]}),
        };
        assert!(main_is_free(&agents("main"), &agent).is_ok());
        let none = Response {
            status: 200,
            body: json!({"agents": []}),
        };
        assert!(main_is_free(&none, &agent).is_ok());
        let taken = main_is_free(&agents("lead"), &agent).unwrap_err();
        assert_eq!(taken.code(), Some(codes::MAIN_TAG_DENIED));
        assert_eq!(
            taken.to_string(),
            "agent lead is the main agent of this project"
        );
        assert_eq!(
            taken.hint(),
            Some("run `fld claude --name lead` to continue as it")
        );
        let refused = Response {
            status: 404,
            body: json!({"error": {"code": "project_not_found", "message": "gone", "details": {"hint": "fld init"}}}),
        };
        let error = main_is_free(&refused, &agent).unwrap_err();
        assert_eq!(error.code(), Some("project_not_found"));
        assert_eq!(error.hint(), Some("fld init"));
        let bare = Response {
            status: 500,
            body: serde_json::Value::Null,
        };
        let error = main_is_free(&bare, &agent).unwrap_err();
        assert_eq!(error.code(), Some(codes::INTERNAL_ERROR));
        assert_eq!(error.hint(), None);
    }

    #[test]
    fn a_daemon_without_the_main_session_route_asks_for_a_restart() {
        let recorded = Response {
            status: 200,
            body: json!({"pid": 4242}),
        };
        assert!(main_session_recorded(&recorded).is_ok());
        let older = Response {
            status: 404,
            body: json!({"error": {"code": "not_found", "message": "not found"}}),
        };
        let error = main_session_recorded(&older).unwrap_err();
        assert_eq!(error.code(), Some(codes::NOT_FOUND));
        assert_eq!(
            error.hint(),
            Some("run `fld restart`, then start the main session again")
        );
        let refused = Response {
            status: 403,
            body: json!({"error": {"code": "main_session_peer_refused", "message": "no", "details": {"hint": "run it in your own terminal"}}}),
        };
        let error = main_session_recorded(&refused).unwrap_err();
        assert_eq!(error.code(), Some("main_session_peer_refused"));
        assert_eq!(error.hint(), Some("run it in your own terminal"));
    }

    #[test]
    fn a_live_session_of_the_agent_gets_the_takeover_line() {
        let agent = AgentName::parse("main").unwrap();
        let agents = |sessions: u64| Response {
            status: 200,
            body: json!({"agents": [
                {"name": "backend", "tags": ["review"], "sessions": 3},
                {"name": "main", "tags": ["main"], "sessions": sessions},
            ]}),
        };
        assert_eq!(takeover_line(&agents(0), &agent, "fld claude"), None);
        assert_eq!(
            takeover_line(&agents(1), &agent, "fld claude").as_deref(),
            Some(
                "this session takes over the live main session of main, whose fold tools stop; to keep both connected, run `fld claude --keep-others`"
            )
        );
        assert_eq!(
            takeover_line(&agents(2), &agent, "fld omp").as_deref(),
            Some(
                "this session takes over the 2 live main sessions of main, whose fold tools stop; to keep all of them connected, run `fld omp --keep-others`"
            )
        );
        let none = Response {
            status: 200,
            body: json!({"agents": []}),
        };
        assert_eq!(takeover_line(&none, &agent, "fld claude"), None);
    }

    #[test]
    fn a_takeover_asks_for_the_hand_off_and_goes_on_after_every_answer() {
        assert!(HANDOFF_REQUEST_TIMEOUT > MAIN_HANDOFF_WAIT);
        let runtime = serve::current_thread_runtime().unwrap();
        let answers = [
            "written",
            "session_ended",
            "timed_out",
            "no_live_session",
            "unreachable",
        ]
        .map(|outcome| {
            Ok(Response {
                status: 200,
                body: json!({"outcome": outcome, "waited_ms": 1200}),
            })
        })
        .into_iter()
        .chain([
            Ok(Response {
                status: 403,
                body: json!({"error": {"code": "worker_peer_refused", "message": "refused"}}),
            }),
            Err(ClientError::StartFailed),
        ]);
        let agent = AgentName::parse("main").unwrap();
        for answer in answers {
            let mut out = Vec::new();
            let mut asked = Vec::new();
            runtime.block_on(ask_for_handoff(
                &mut out,
                Path::new("/srv/app"),
                &agent,
                async |method, path, body| {
                    asked.push((method, path.to_owned(), body.clone()));
                    answer
                },
            ));
            assert_eq!(
                asked,
                [(
                    Method::POST,
                    "/api/v1/hooks/main-handoff-request".to_owned(),
                    json!({"cwd": "/srv/app", "agent": "main"})
                )]
            );
            assert_eq!(
                String::from_utf8(out).unwrap(),
                "asking the live main session to write its hand-off note first; this waits up to 60 s\n"
            );
        }
    }

    #[test]
    fn a_supervised_main_refuses_the_interactive_one() {
        assert!(not_supervised(&ProjectConfig::default()).is_ok());
        let on = ProjectConfig::from_toml("[main]\nsupervised = true\n").unwrap();
        let refused = not_supervised(&on).unwrap_err();
        assert_eq!(refused.code(), Some(codes::MAIN_SUPERVISED));
        assert!(
            refused.to_string().contains("supervised worker"),
            "{refused}"
        );
        assert!(
            refused
                .hint()
                .is_some_and(|hint| hint.contains("supervised = false under [main]")),
            "{refused:?}"
        );
    }

    #[test]
    fn a_main_on_omp_points_the_person_at_fld_omp() {
        assert!(not_on_omp(&ProjectConfig::default(), "fld omp").is_ok());
        let claude =
            ProjectConfig::from_toml("[roles.main]\nruntime = \"claude\"\nmodel = \"opus\"\n")
                .unwrap();
        assert!(not_on_omp(&claude, "fld omp").is_ok());
        let omp = ProjectConfig::from_toml(
            "[roles.main]\nruntime = \"omp\"\nmodel = \"openai-codex/gpt-6.3-astra\"\n",
        )
        .unwrap();
        let refused = not_on_omp(&omp, "fld omp").unwrap_err();
        assert_eq!(refused.code(), Some(codes::INVALID_CONFIG));
        assert!(refused.to_string().contains("runs on omp"), "{refused}");
        let hint = refused.hint().unwrap_or_default();
        assert!(hint.starts_with("run `fld omp` to start"), "{hint}");
        assert!(
            hint.contains("runtime = \"claude\" under [roles.main]"),
            "{hint}"
        );
        let new = not_on_omp(&omp, "fld new omp").unwrap_err();
        assert!(
            new.hint()
                .unwrap_or_default()
                .starts_with("run `fld new omp` to start")
        );
    }

    #[test]
    fn errors_name_their_code_and_hint() {
        let outside = ClaudeError::Project(ProjectError::Fold(FoldError::new(
            codes::PROJECT_NOT_FOUND,
            "no registered project holds this directory",
        )));
        assert_eq!(outside.code(), Some("project_not_found"));
        assert!(outside.hint().unwrap().contains("fld init"));
        let exec = ClaudeError::Exec(io::Error::from(io::ErrorKind::NotFound));
        assert_eq!(exec.code(), None);
        assert!(exec.hint().unwrap().contains("Claude Code"));
        let denied = ClaudeError::Exec(io::Error::from(io::ErrorKind::PermissionDenied));
        assert_eq!(denied.hint(), None);
        assert_eq!(ClaudeError::Runtime(io::Error::other("x")).hint(), None);
        let record = ClaudeError::Record(io::Error::other("x"));
        assert_eq!((record.code(), record.hint()), (None, None));
        let prompt = ClaudeError::Prompt(io::Error::other("x"));
        assert_eq!((prompt.code(), prompt.hint()), (None, None));
        assert!(prompt.to_string().contains("main agent prompt"));
        let bad = ClaudeError::Fold(FoldError::new(codes::INVALID_NAME, "bad").with_hint("pick"));
        assert_eq!(bad.code(), Some("invalid_name"));
        assert_eq!(bad.hint(), Some("pick"));
    }
}
