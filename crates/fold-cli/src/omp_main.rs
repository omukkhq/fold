use std::ffi::OsString;
use std::io::{self, Read as _};
use std::os::unix::ffi::OsStringExt as _;
use std::os::unix::process::CommandExt as _;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::time::Duration;

use clap::Args;
use fold_cli::claude_files;
use fold_cli::daemon_client::{self, DaemonClient};
use fold_core::config::{Runtime, omp_provider};
use fold_core::effort::Effort;
use fold_core::layout::START_DIR_ENV;
use fold_core::roles::Role;
use fold_core::transcript::is_session_id;
use fold_core::{AgentName, FoldError, MAIN_TAG, ProjectConfig, ProjectPaths, codes};
use fold_daemon::services::agents::accounts::{self, omp::MainWindowIsolation};
use fold_daemon::services::agents::new_session_id;
use fold_daemon::services::projects::{load_config, registration_for_dir_on_host};
use hyper::Method;
use serde_json::{Value, json};

use crate::claude::{self, ClaudeError, INTERACTIVE_ROOT_ENV, Session};
use crate::init::host_paths;
use crate::mcp::{OMP_INBOX_ENV, OMP_INBOX_KEY_ENV};
use crate::serve::{self, Dirs};

#[derive(Args, Debug)]
pub struct OmpArgs {
    /// The agent name of the window
    #[arg(long, default_value = MAIN_TAG)]
    name: String,
    /// Unix socket of the daemon; overrides daemon.toml (default $XDG_RUNTIME_DIR/fold/fold.sock)
    #[arg(long, env = serve::SOCKET_ENV)]
    socket: Option<PathBuf>,
    /// Keep the agent's live main sessions connected next to the new window; without it, the new window takes them over
    #[arg(long)]
    keep_others: bool,
    /// Arguments for omp itself, after `--`: a prompt, --model and --thinking
    #[arg(last = true)]
    omp_args: Vec<OsString>,
}

impl From<&claude::ClaudeArgs> for OmpArgs {
    fn from(args: &claude::ClaudeArgs) -> Self {
        Self {
            name: args.name.clone(),
            socket: args.socket.clone(),
            keep_others: args.keep_others,
            omp_args: args.claude_args.clone(),
        }
    }
}

/// The oldest omp whose extension events, MCP settings, session flags and `PI_SHELL_PREFIX`, through which the agent's shell gets the person's environment, the main window was checked against. A later release is accepted.
const MIN_OMP: (u32, u32, u32) = (19, 8, 9);

/// fold's extension of the main window, which `fld omp` writes into the project's fold folder at each start and omp loads with `--trusted-extension`.
const EXTENSION: &str = include_str!("../assets/omp_main_extension.js");

/// The version of [`EXTENSION`] that this fld writes, which the extension compares with [`EXTENSION_VERSION_ENV`] when omp loads it. A file of another fld throws there, and omp then stops before the window opens, as it does for every trusted extension that fails to load.
const EXTENSION_VERSION: &str = "3";

/// The variables of the window that fold's extension reads. None of their names holds a word that omp counts in an MCP server's identity, so a window's own values never make omp probe `fld mcp` again at its start.
pub(crate) const EXTENSION_VERSION_ENV: &str = "FOLD_OMP_EXTENSION";
const FLD_ENV: &str = "FOLD_OMP_FLD";
/// The person's own HOME and XDG folders as JSON, which every `fld` inside the window puts back before it reads anything, since the window's omp runs with fold's HOME (see [`restore_host_dirs`]).
pub(crate) const HOST_DIRS_ENV: &str = "FOLD_OMP_HOST_DIRS";

/// omp's variable for the shell text that the bash tool of the window's omp puts in front of each command's text: [`shell_prefix`].
pub(crate) const SHELL_PREFIX_ENV: &str = "PI_SHELL_PREFIX";
/// The window's [`shell_file`], which fold's extension removes when the window ends.
pub(crate) const SHELL_ENV: &str = "FOLD_OMP_SHELL";

/// The file of the window of process `pid` that holds the person's environment as shell text for the agent's shell (see [`shell_env`]), in the person's private runtime folder `runtime` next to the window's inbox. omp itself runs with fold's HOME and without the person's other variables, so neither a key of the person's environment nor a dotenv file of their HOME replaces the window's login. The text is in no variable of the window, so no process of the window inherits it, and it never goes into the project's fold folder, which backups copy.
fn shell_file(runtime: &Path, pid: u32) -> PathBuf {
    runtime.join(format!("{SHELL_FILE_PREFIX}{pid}{SHELL_FILE_SUFFIX}"))
}

const SHELL_FILE_PREFIX: &str = "omp-shell-";
const SHELL_FILE_SUFFIX: &str = ".sh";

/// The shell text that the agent's shell runs before each command: it reads `file`. omp shows it in its plain view of a command no more than the command's own text, and its execution view, which would list each line of the file with its value, is off in the window's [`overlay`].
fn shell_prefix(file: &Path) -> OsString {
    let mut text = b". ".to_vec();
    push_quoted(&mut text, file.as_os_str().as_encoded_bytes());
    text.push(b';');
    OsString::from_vec(text)
}

/// Appends `value` to `text` as one single-quoted shell word.
fn push_quoted(text: &mut Vec<u8>, value: &[u8]) {
    text.push(b'\'');
    for &byte in value {
        if byte == b'\'' {
            text.extend_from_slice(b"'\\''");
        } else {
            text.push(byte);
        }
    }
    text.push(b'\'');
}

/// Writes the window's [`shell_file`] with `text`, readable by the person alone, and removes the shell files in `runtime` that windows whose process no longer runs left behind. Blocking.
fn write_shell_file(runtime: &Path, pid: u32, text: &OsString) -> io::Result<PathBuf> {
    if let Ok(entries) = std::fs::read_dir(runtime) {
        for entry in entries.flatten() {
            let name = entry.file_name();
            let left = name
                .to_str()
                .and_then(|name| name.strip_prefix(SHELL_FILE_PREFIX))
                .and_then(|rest| rest.strip_suffix(SHELL_FILE_SUFFIX))
                .and_then(|number| number.parse::<i32>().ok())
                .and_then(rustix::process::Pid::from_raw)
                .is_some_and(|other| {
                    other.as_raw_pid().cast_unsigned() != pid
                        && rustix::process::test_kill_process(other) == Err(rustix::io::Errno::SRCH)
                });
            if left {
                let _ = std::fs::remove_file(entry.path());
            }
        }
    }
    let file = shell_file(runtime, pid);
    fold_vcs::atomic::write_atomic_private(&file, text.as_encoded_bytes())?;
    Ok(file)
}

/// The variables of the person's terminal that the agent's shell never takes from it: the working folder's, which belong to the shell itself.
const SHELL_OWN_VARS: [&str; 4] = ["PWD", "OLDPWD", "SHLVL", "_"];

/// The shell text of [`shell_file`] for the person's environment `vars`, as `fld omp` found it. It puts the person's HOME and XDG folders back, and unsets one the person did not set, so the agent's shell, and the git, ssh, cargo, rustup and other tools it runs, read the person's own files, as the shell of `fld claude` does. It then sets each other variable of the person that the shell does not have. A variable the shell has keeps its value: omp sets those that keep a command from waiting for a person, such as `EDITOR`, `PAGER` and `TERM`, and fold those of the window. fold's own variables and Claude Code's are left out, and so is a name that is no shell variable name.
fn shell_env(vars: impl IntoIterator<Item = (OsString, OsString)>) -> OsString {
    let vars: std::collections::BTreeMap<OsString, OsString> = vars.into_iter().collect();
    let mut text = Vec::new();
    let quoted = |text: &mut Vec<u8>, value: &OsString| push_quoted(text, value.as_encoded_bytes());
    for name in HOST_DIRS {
        match vars.get(std::ffi::OsStr::new(name)) {
            Some(value) => {
                text.extend_from_slice(format!("export {name}=").as_bytes());
                quoted(&mut text, value);
                text.extend_from_slice(b";\n");
            }
            None => text.extend_from_slice(format!("unset -v {name};\n").as_bytes()),
        }
    }
    for (name, value) in &vars {
        let Some(name) = name.to_str() else {
            continue;
        };
        let shell_name = name
            .bytes()
            .next()
            .is_some_and(|byte| byte.is_ascii_alphabetic() || byte == b'_')
            && name
                .bytes()
                .all(|byte| byte.is_ascii_alphanumeric() || byte == b'_');
        if !shell_name
            || HOST_DIRS.contains(&name)
            || SHELL_OWN_VARS.contains(&name)
            || name.starts_with("FOLD_")
            || name == "CLAUDECODE"
            || name.starts_with("CLAUDE_CODE_")
        {
            continue;
        }
        text.extend_from_slice(format!("[ -n \"${{{name}+x}}\" ] || export {name}=").as_bytes());
        quoted(&mut text, value);
        text.extend_from_slice(b";\n");
    }
    OsString::from_vec(text)
}

/// The value that makes fold's MCP server another server for omp whenever this fld offers other tools: omp keeps a server's tool list for a month and starts a known server only at the first tool call, so without it a window would offer an older fld's tools after an upgrade. It goes into the server's declared environment, which omp counts in the server's identity.
fn tools_identity() -> String {
    let parts: Vec<String> = std::iter::once(env!("CARGO_PKG_VERSION").to_owned())
        .chain(
            fold_daemon::mcp::tool_schema_hashes()
                .into_iter()
                .map(|(name, hash)| format!("{name}={hash}")),
        )
        .collect();
    let texts: Vec<&str> = parts.iter().map(String::as_str).collect();
    fold_core::roles::session_fingerprint(&texts)
}

/// The variable of fold's MCP server's declared environment that holds [`tools_identity`].
const TOOLS_IDENTITY_ENV: &str = "FOLD_MCP_TOOLS";

/// The folders whose values [`HOST_DIRS_ENV`] carries.
const HOST_DIRS: [&str; 5] = [
    "HOME",
    "XDG_CONFIG_HOME",
    "XDG_DATA_HOME",
    "XDG_STATE_HOME",
    "XDG_CACHE_HOME",
];

/// The variables of the person's terminal that the window keeps besides fold's own, so the TUI draws, takes keys and opens the person's editor as in their own omp.
const TERMINAL_VARS: [&str; 15] = [
    "TERM",
    "COLORTERM",
    "TERM_PROGRAM",
    "TERM_PROGRAM_VERSION",
    "LANG",
    "LANGUAGE",
    "TZ",
    "USER",
    "LOGNAME",
    "SHELL",
    "EDITOR",
    "VISUAL",
    "DISPLAY",
    "WAYLAND_DISPLAY",
    "NO_COLOR",
];

/// The overlay that every main window runs with. fold's server alone runs inside the window's own process, with each fold tool as its own tool; no project MCP file, other omp process, relay or continue shortcut reaches the window; and nothing updates or asks at its start. Named bash services are off: omp runs them under its own daemon, outside the window's process tree, where fold could not tell their commands from the person's own.
fn overlay(theme: &serde_json::Map<String, Value>) -> Value {
    let mut overlay = json!({
        "mcp": {"shared": false, "namespaceThreshold": 0, "enableProjectConfig": false},
        // Without cross-instance messages omp starts no daemon of its own for the window, which would outlive the window with the window's environment.
        "task": {"crossInstance": false, "peerMessaging": false},
        "collab": {"autoStart": "off"},
        "input": {"continueShortcuts": []},
        "autoResume": false,
        "startup": {"checkUpdate": false, "setupWizard": false},
        "lsp": {"shared": false},
        "launch": {"enabled": false},
        "advisor": {"enabled": false},
        // omp's execution view of a command lists each line that its shell prefix runs with the value it sets, which would show the person's environment from the shell file.
        "display": {"shellVisualization": false},
        // Each predicted next message and each idle recap is one more billed request over the whole conversation.
        "composer": {"predictions": false},
        "recap": {"enabled": false},
    });
    if let Some(object) = overlay.as_object_mut() {
        for (key, value) in theme {
            match key.split_once('.') {
                Some((group, name)) => {
                    if let Some(group) = object
                        .entry(group)
                        .or_insert_with(|| json!({}))
                        .as_object_mut()
                    {
                        group.insert(name.to_owned(), value.clone());
                    }
                }
                None => {
                    object.insert(key.clone(), value.clone());
                }
            }
        }
    }
    overlay
}

/// The settings of the person's own omp that the window takes: its theme and its glyph set.
const THEME_KEYS: [&str; 3] = ["theme.dark", "theme.light", "symbolPreset"];

/// The text after the main agent's prompt and skill in the window's system prompt.
const WINDOW_NOTE: &str = "# fold in this omp window\n\nfold's tools come from the MCP server `fold`, and omp names each one `mcp__fold_<tool>`: the tool `get_inbox` of fold's texts is `mcp__fold_get_inbox` here. The skill above is the `fold-main` skill; the files it names, such as `MAIN_SESSION.md`, are in `.claude/skills/fold-main/` of the project folder, and the shared `fold` skill with its reference and error list is in `.claude/skills/fold/`. Edit files only in your main workspace below `.fold/ws/`: fold refuses an edit of the project folder.\n";

/// The session record of `agent`'s omp main window, next to the record of `fld claude`: the omp session id that `fld omp` continues.
fn record_path(paths: &ProjectPaths, agent: &AgentName) -> PathBuf {
    paths.main_session(agent).with_extension("omp")
}

/// The marker of the omp session that the record named before `fld new omp` replaced it: `<new id> <old id>`.
fn replaced_path(paths: &ProjectPaths, agent: &AgentName) -> PathBuf {
    paths.main_session(agent).with_extension("omp-replaces")
}

/// The marker of the omp session that got the hand-off note because its context passed `handoff_at`: its session id. omp's `/clear` keeps the session id, so the window's session start after a `/clear` removes the marker.
pub(crate) fn handoff_marker(paths: &ProjectPaths, agent: &AgentName) -> PathBuf {
    paths.main_session(agent).with_extension("omp-handoff")
}

/// The omp session that `fld omp` continues as `agent`.
pub(crate) fn recorded(paths: &ProjectPaths, agent: &AgentName) -> Option<String> {
    let text = std::fs::read_to_string(record_path(paths, agent)).ok()?;
    let id = text.trim();
    is_session_id(id).then(|| id.to_owned())
}

/// Moves the record to `id`, the session of the window's newest prompt, when the record names another one. A failure leaves the old record.
pub(crate) fn follow(paths: &ProjectPaths, agent: &AgentName, id: &str) {
    if is_session_id(id) && recorded(paths, agent).is_some_and(|old| old != id) {
        let _ = fold_vcs::atomic::write_atomic(
            &record_path(paths, agent),
            format!("{id}\n").as_bytes(),
        );
    }
}

/// The omp session that the start of `fld new omp` replaced with `id`, taken once.
pub(crate) fn take_replaced(paths: &ProjectPaths, agent: &AgentName, id: &str) -> Option<String> {
    let marker = replaced_path(paths, agent);
    let text = std::fs::read_to_string(&marker).ok()?;
    let (new, old) = text.trim().split_once(' ')?;
    if new != id {
        return None;
    }
    let _ = std::fs::remove_file(&marker);
    is_session_id(old).then(|| old.to_owned())
}

/// The session the window opens: the recorded one for [`Session::Continue`], which omp resumes or starts under that id, else `new_id()`, which then becomes the record.
fn session_id(
    paths: &ProjectPaths,
    agent: &AgentName,
    session: Session,
    new_id: impl FnOnce() -> Result<String, ClaudeError>,
) -> Result<String, ClaudeError> {
    let old = recorded(paths, agent);
    if session == Session::Continue
        && let Some(old) = old
    {
        return Ok(old);
    }
    let id = new_id()?;
    std::fs::create_dir_all(paths.fold_dir().join("sessions")).map_err(ClaudeError::Record)?;
    fold_vcs::atomic::write_atomic(&record_path(paths, agent), format!("{id}\n").as_bytes())
        .map_err(ClaudeError::Record)?;
    let marker = replaced_path(paths, agent);
    match old {
        Some(old) => {
            let _ = fold_vcs::atomic::write_atomic(&marker, format!("{id} {old}\n").as_bytes());
        }
        None => {
            let _ = std::fs::remove_file(&marker);
        }
    }
    Ok(id)
}

/// Puts back the person's HOME and XDG folders from [`HOST_DIRS_ENV`] when a `fld` runs inside an omp main window, whose omp runs with fold's own HOME: `fld mcp`, `fld hook` and every `fld` the agent runs in its shell then read the person's fold configuration, registry and name. A folder the JSON gives as `null` was not set. A value that is not JSON or not an absolute path changes nothing.
pub(crate) fn restore_host_dirs() {
    let Some(text) = std::env::var_os(HOST_DIRS_ENV) else {
        return;
    };
    let Ok(Value::Object(dirs)) = serde_json::from_slice::<Value>(text.as_encoded_bytes()) else {
        return;
    };
    for name in HOST_DIRS {
        match dirs.get(name) {
            Some(Value::String(dir)) if Path::new(dir).is_absolute() => {
                // SAFETY: `main` calls this before it starts any thread, so no other thread reads the environment while it changes.
                unsafe { std::env::set_var(name, dir) };
            }
            Some(Value::Null) => {
                // SAFETY: as above, no other thread runs yet.
                unsafe { std::env::remove_var(name) };
            }
            _ => {}
        }
    }
}

/// The JSON of [`HOST_DIRS_ENV`] for this process's folders.
fn host_dirs() -> String {
    let dirs: serde_json::Map<String, Value> = HOST_DIRS
        .iter()
        .map(|name| {
            let value = std::env::var_os(name)
                .map(PathBuf::from)
                .filter(|dir| dir.is_absolute())
                .map_or(Value::Null, |dir| json!(dir));
            ((*name).to_owned(), value)
        })
        .collect();
    Value::Object(dirs).to_string()
}

/// Refuses user arguments that would replace what fold chooses for the window: its settings, extension, MCP servers, folder or session. A prompt, `--model` and `--thinking` with a value pass.
fn check_args(extra: &[OsString]) -> Result<(), FoldError> {
    let mut args = extra.iter();
    let mut prompt = false;
    while let Some(arg) = args.next() {
        let text = arg.to_string_lossy();
        let (flag, value) = text
            .split_once('=')
            .map_or((text.as_ref(), None), |(flag, value)| (flag, Some(value)));
        let allowed = match flag {
            "--model" | "--thinking" => match value {
                Some(value) => !value.is_empty(),
                None => args.next().is_some_and(|value| {
                    !value.is_empty() && !value.as_encoded_bytes().starts_with(b"-")
                }),
            },
            _ if !prompt && !text.starts_with('-') => {
                prompt = true;
                true
            }
            _ => false,
        };
        if !allowed {
            return Err(FoldError::new(
                codes::INVALID_REQUEST,
                "fold chooses the omp settings, extension, tools, folder and session of the main window",
            )
            .with_hint("run `fld omp` with only a prompt, --model or --thinking after `--`"));
        }
    }
    Ok(())
}

/// The value the user's own arguments give `flag`, as `--flag value` or `--flag=value`.
fn user_value(extra: &[OsString], flag: &str) -> Option<String> {
    let mut args = extra.iter().map(|arg| arg.to_string_lossy());
    while let Some(arg) = args.next() {
        match arg.split_once('=') {
            Some((name, value)) if name == flag => return Some(value.to_owned()),
            _ if arg == flag => return args.next().map(std::borrow::Cow::into_owned),
            _ => {}
        }
    }
    None
}

/// The thinking level fold gives the window: the main role's effort, else fold's default when the window's model lists it (`levels`) and the user's own arguments name no `--thinking`. A model that lists no such level runs at omp's own default.
fn window_effort(
    role: Option<Effort>,
    extra: &[OsString],
    levels: Option<&[String]>,
) -> Option<Effort> {
    role.or_else(|| {
        (user_value(extra, "--thinking").is_none()
            && levels.is_some_and(|levels| Effort::DEFAULT.listed(levels)))
        .then_some(Effort::DEFAULT)
    })
}

/// Refuses a `--model` of the user's own arguments that names no provider or another one than `provider`, the main model's, whose login fold chose for the window.
fn same_provider(extra: &[OsString], provider: &str) -> Result<(), FoldError> {
    let mut args = extra.iter().map(|arg| arg.to_string_lossy());
    while let Some(arg) = args.next() {
        let model = match arg.split_once('=') {
            Some(("--model", value)) => value.to_owned(),
            _ if arg == "--model" => args
                .next()
                .map(|value| value.into_owned())
                .unwrap_or_default(),
            _ => continue,
        };
        if omp_provider(&model) != Some(provider) {
            return Err(FoldError::new(
                codes::INVALID_REQUEST,
                format!("the main window runs on the login of {provider}, so --model names a model of {provider}"),
            )
            .with_hint(format!("give --model as {provider}/<id>, or change the main role's model in Settings → Agents")));
        }
    }
    Ok(())
}

/// Refuses `fld omp` unless the project runs its main agent on omp in a terminal: a supervised main runs in fold, and a main on Claude Code starts with `fld claude`.
fn main_on_omp(config: &ProjectConfig) -> Result<String, ClaudeError> {
    claude::not_supervised(config)?;
    let settings = config.role(Role::Main);
    if settings.runtime != Runtime::Omp {
        return Err(ClaudeError::Refused {
            code: codes::INVALID_CONFIG.to_owned(),
            message: "the main role runs on Claude Code, so `fld omp` starts no omp window as the main agent".to_owned(),
            hint: Some("run `fld claude`, or set runtime = \"omp\" and an omp model under [roles.main] in .fold/config.toml".to_owned()),
        });
    }
    settings
        .model
        .filter(|model| omp_provider(model).is_some())
        .ok_or_else(|| ClaudeError::Refused {
            code: codes::INVALID_CONFIG.to_owned(),
            message: "the main role runs on omp but names no omp model".to_owned(),
            hint: Some("choose an omp model for the main role in Settings → Agents, or set model = \"provider/id\" under [roles.main]".to_owned()),
        })
}

/// The folder in the project's fold folder that holds the window's own files.
fn window_dir(paths: &ProjectPaths) -> PathBuf {
    paths.fold_dir().join("omp-main")
}

/// The files that one start of the window reads, written anew by each start.
struct WindowFiles {
    /// The empty folder omp starts in: omp reads the dotenv files of the folder it starts in, so it never starts in the project folder, whose `.env` could replace the login.
    launch: PathBuf,
    sessions: PathBuf,
    extension: PathBuf,
    overlay: PathBuf,
    prompt: PathBuf,
}

/// Writes [`WindowFiles`] for the project at `paths`, with the person's `theme` settings in the overlay. Blocking.
fn write_files(
    paths: &ProjectPaths,
    theme: &serde_json::Map<String, Value>,
) -> io::Result<WindowFiles> {
    let dir = window_dir(paths);
    let files = WindowFiles {
        launch: dir.join("launch"),
        sessions: dir.join("sessions"),
        extension: dir.join("fold-extension.js"),
        overlay: dir.join("overlay.yml"),
        prompt: dir.join("prompt.md"),
    };
    for folder in [&files.launch, &files.sessions] {
        std::fs::create_dir_all(folder)?;
    }
    if std::fs::read_dir(&files.launch)?.next().is_some() {
        return Err(io::Error::other(format!(
            "{} must be empty, because omp reads the dotenv files of the folder it starts in",
            files.launch.display()
        )));
    }
    fold_vcs::atomic::write_atomic(&files.extension, EXTENSION.as_bytes())?;
    fold_vcs::atomic::write_atomic(&files.overlay, overlay(theme).to_string().as_bytes())?;
    fold_vcs::atomic::write_atomic_private(&files.prompt, prompt(paths)?.as_bytes())?;
    Ok(files)
}

/// The window's system prompt: the main agent prompt that `fld claude` appends, then the `fold-main` skill, which the window has no Skill tool to load, then [`WINDOW_NOTE`]. Each start writes it from the installed fld, so a resumed session reads the current skill.
fn prompt(paths: &ProjectPaths) -> io::Result<String> {
    let own = paths.main_role_prompt();
    let mut text = if own.is_file() {
        fold_core::with_shared_rules(&std::fs::read_to_string(&own)?)
    } else {
        fold_core::main_prompt().to_owned()
    };
    for part in [
        crate::omp_agent::skill_body(claude_files::role_skill(Role::Main)),
        WINDOW_NOTE,
    ] {
        if !text.ends_with('\n') {
            text.push('\n');
        }
        text.push('\n');
        text.push_str(part);
    }
    Ok(text)
}

/// Makes the window's omp settings: fold's server in the agent folder, with `tools` from [`tools_identity`] in its declared environment, and the person's keybindings and the custom themes their theme settings name, copied from the person's own omp folder below `real_home`. A file the person does not have is removed from fold's copy. Blocking.
fn write_isolation(
    isolation: &MainWindowIsolation,
    fld: &Path,
    tools: &str,
    real_home: &Path,
    theme: &serde_json::Map<String, Value>,
) -> io::Result<()> {
    let server = json!({
        claude_files::MCP_SERVERS_KEY: {
            claude_files::MCP_SERVER_NAME: {
                "type": "stdio",
                "command": fld,
                "args": ["mcp"],
                "env": {TOOLS_IDENTITY_ENV: tools},
            },
        },
    });
    fold_vcs::atomic::write_atomic_private(
        &isolation.agent.join("mcp.json"),
        server.to_string().as_bytes(),
    )?;
    let own = real_home.join(".omp").join("agent");
    std::fs::create_dir_all(&isolation.default_agent)?;
    copy_or_remove(
        &own.join("keybindings.yml"),
        &isolation.default_agent.join("keybindings.yml"),
    )?;
    let themes = isolation.agent.join("themes");
    for name in theme.values().filter_map(Value::as_str) {
        let plain = !name.is_empty()
            && name
                .bytes()
                .all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'-' | b'_' | b'.'))
            && !name.starts_with('.');
        let file = format!("{name}.json");
        if plain
            && std::fs::symlink_metadata(own.join("themes").join(&file))
                .is_ok_and(|meta| meta.is_file())
        {
            std::fs::create_dir_all(&themes)?;
            copy_or_remove(&own.join("themes").join(&file), &themes.join(&file))?;
        }
    }
    Ok(())
}

/// Copies the regular file `from` to `to` atomically, or removes `to` when `from` is no regular file. A symlink is not followed.
fn copy_or_remove(from: &Path, to: &Path) -> io::Result<()> {
    if std::fs::symlink_metadata(from).is_ok_and(|meta| meta.is_file()) {
        let bytes = std::fs::read(from)?;
        return fold_vcs::atomic::write_atomic_private(to, &bytes);
    }
    match std::fs::remove_file(to) {
        Err(error) if error.kind() != io::ErrorKind::NotFound => Err(error),
        _ => Ok(()),
    }
}

/// The person's [`THEME_KEYS`] from their own omp's `config.yml` below `real_home`. omp itself reads them, in a scratch HOME that holds only a copy of that file, so no other setting or login of the person is read and nothing is written into their omp folder. A missing file, an omp that fails or answers otherwise gives none, and the window starts with omp's own theme. Blocking.
fn person_theme(
    omp: &Path,
    path: &std::ffi::OsStr,
    real_home: &Path,
) -> serde_json::Map<String, Value> {
    let config = real_home.join(".omp").join("agent").join("config.yml");
    if !std::fs::symlink_metadata(&config).is_ok_and(|meta| meta.is_file()) {
        return serde_json::Map::new();
    }
    let Ok(scratch) = tempfile::tempdir() else {
        return serde_json::Map::new();
    };
    let agent = scratch.path().join(".omp").join("agent");
    if std::fs::create_dir_all(&agent).is_err()
        || std::fs::copy(&config, agent.join("config.yml")).is_err()
    {
        return serde_json::Map::new();
    }
    let output = run_bounded(
        Command::new(omp)
            .env_clear()
            .env("PATH", path)
            .env("HOME", scratch.path())
            .current_dir(scratch.path())
            .args(["config", "list", "--scope", "global", "--json"]),
    );
    let Some(Value::Object(listed)) = output.and_then(|bytes| serde_json::from_slice(&bytes).ok())
    else {
        return serde_json::Map::new();
    };
    THEME_KEYS
        .iter()
        .filter_map(|key| {
            let value = listed.get(*key)?.get("value")?;
            value
                .is_string()
                .then(|| ((*key).to_owned(), value.clone()))
        })
        .collect()
}

/// The stdout of `command` when it ends with success within 10 seconds; it is killed after that. At most 1 MiB is read. Blocking.
fn run_bounded(command: &mut Command) -> Option<Vec<u8>> {
    let mut child = command
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .spawn()
        .ok()?;
    let mut stdout = child.stdout.take()?;
    let reader = std::thread::spawn(move || {
        let mut bytes = Vec::new();
        let _ = (&mut stdout).take(1 << 20).read_to_end(&mut bytes);
        bytes
    });
    let deadline = std::time::Instant::now() + Duration::from_secs(10);
    let status = loop {
        match child.try_wait() {
            Ok(Some(status)) => break Some(status),
            Ok(None) if std::time::Instant::now() < deadline => {
                std::thread::sleep(Duration::from_millis(20));
            }
            _ => {
                let _ = child.kill();
                let _ = child.wait();
                break None;
            }
        }
    };
    let bytes = reader.join().ok()?;
    status
        .filter(std::process::ExitStatus::success)
        .map(|_| bytes)
}

/// The omp program on `path`, by its absolute path, which every command of the start runs.
fn find_omp(path: &std::ffi::OsStr) -> Option<PathBuf> {
    use std::os::unix::fs::PermissionsExt as _;
    std::env::split_paths(path)
        .filter(|dir| dir.is_absolute())
        .map(|dir| dir.join("omp"))
        .find(|program| {
            std::fs::metadata(program)
                .is_ok_and(|meta| meta.is_file() && meta.permissions().mode() & 0o111 != 0)
        })
}

/// The refusal of an omp that is missing or older than [`MIN_OMP`].
fn omp_refused(found: Option<(u32, u32, u32)>) -> ClaudeError {
    let (major, minor, patch) = MIN_OMP;
    ClaudeError::Refused {
        code: codes::INVALID_CONFIG.to_owned(),
        message: match found {
            Some((a, b, c)) => format!(
                "omp {a}.{b}.{c} is older than {major}.{minor}.{patch}, the oldest omp fold runs the main window on"
            ),
            None => "fold found no omp on PATH that prints its version".to_owned(),
        },
        hint: Some(format!(
            "install omp {major}.{minor}.{patch} or later, so that omp is on your PATH"
        )),
    }
}

/// `fld omp` and `fld new omp`: starts the daemon when it is not running, then replaces this process with the person's own omp TUI as the project's main agent, in the window's [`MainWindowIsolation`]: fold's HOME with only fold's MCP server, the person's theme and keybindings, and the login the project selects for the main model's provider. omp starts in an empty folder of fold with `--cwd` set to the project root, the session folder and id that fold records, fold's overlay, fold's extension and the main prompt. Like `fld claude`, it refuses a supervised main and another main agent, asks the live main session for its hand-off note before it takes over, and records its own process with the daemon as a personal main session as its last request. The extension takes over the live main sessions at the window's start (see [`crate::hook`]). It returns only when it could not start omp.
pub fn run(args: &OmpArgs, session: Session, dirs: &Dirs) -> Result<(), ClaudeError> {
    let agent = AgentName::parse(&args.name).map_err(FoldError::from)?;
    let host = host_paths(dirs)?;
    let cwd = std::env::current_dir()
        .and_then(|dir| dir.canonicalize())
        .map_err(ClaudeError::Cwd)?;
    let config = serve::client_config(args.socket.as_deref(), dirs)?;
    let human = crate::fold_name::current();
    let runtime = serve::current_thread_runtime().map_err(ClaudeError::Runtime)?;
    let found = runtime.block_on(registration_for_dir_on_host(&host, &cwd))?;
    let slug = found.row.slug;
    let root = PathBuf::from(found.row.root);
    let paths = ProjectPaths::new(&root);
    let project = runtime.block_on(load_config(&paths))?;
    let model = main_on_omp(&project)?;
    check_args(&args.omp_args)?;
    let provider = omp_provider(&model).unwrap_or_default().to_owned();
    same_provider(&args.omp_args, &provider)?;
    let profile = match project.account_for(&provider) {
        Some(name) => accounts::named_omp(&host.accounts_dir(), &provider, name)?.profile,
        None => None,
    };
    let path = std::env::var_os("PATH").unwrap_or_default();
    let person = shell_env(std::env::vars_os());
    let omp = find_omp(&path).ok_or_else(|| omp_refused(None))?;
    let real_home = dirs.home.clone().ok_or_else(|| ClaudeError::Refused {
        code: codes::INVALID_CONFIG.to_owned(),
        message: "fld omp needs HOME, where the person's own omp settings are".to_owned(),
        hint: Some("run `fld omp` from your own login shell".to_owned()),
    })?;
    let isolation = accounts::omp::main_window_isolation(profile.as_deref())?;
    let version = run_bounded(
        isolated(&omp, &path, &isolation, profile.as_deref())
            .current_dir(&isolation.home)
            .arg("--version"),
    )
    .and_then(|bytes| crate::omp_agent::parse_version(&bytes));
    if version.is_none_or(|found| found < MIN_OMP) {
        return Err(omp_refused(version));
    }
    let role_effort = project.role(Role::Main).effort;
    // Only fold's default depends on the model's levels, so omp lists its models only when fold may pass it.
    let levels = if role_effort.is_none() && user_value(&args.omp_args, "--thinking").is_none() {
        let window_model = user_value(&args.omp_args, "--model").unwrap_or_else(|| model.clone());
        runtime
            .block_on(accounts::omp::catalog(profile.as_deref()))
            .ok()
            .and_then(|models| {
                models
                    .into_iter()
                    .find(|found| found.selector == window_model)
                    .map(|found| found.thinking)
            })
    } else {
        None
    };
    let effort = window_effort(role_effort, &args.omp_args, levels.as_deref());
    runtime.block_on(async {
        daemon_client::connect(&config).await?;
        let client = DaemonClient::new(config.clone(), human.clone());
        let body = json!({ "slug": slug });
        let opened = client
            .request(Method::POST, "/api/v1/projects", Some(&body))
            .await;
        if found.removed_at.is_some() {
            claude::accepted(&opened?)?;
            let _ = crate::output::line(
                &mut io::stdout(),
                &format!("project {slug} is back in fold"),
            );
        }
        if let Some(human) = human.clone() {
            let client = DaemonClient::new(config.clone(), Some(human));
            let path = format!("/api/v1/projects/{slug}/agents");
            let agents = client.request(Method::GET, &path, None).await?;
            claude::main_is_free(&agents, &agent)?;
            if !args.keep_others
                && let Some(line) = claude::takeover_line(&agents, &agent, "fld omp")
            {
                let _ = crate::output::line(&mut io::stdout(), &line);
                claude::ask_for_handoff(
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
    if let Err(error) = claude_files::write_skills(&root, dirs.home.as_deref()) {
        let _ = crate::output::line(
            &mut io::stdout(),
            &format!("warning: fold's skills were not updated: {error}"),
        );
    }
    let theme = person_theme(&omp, &path, &real_home);
    let fld = std::env::current_exe().map_err(ClaudeError::Exec)?;
    write_isolation(&isolation, &fld, &tools_identity(), &real_home, &theme)
        .map_err(ClaudeError::Prompt)?;
    let files = write_files(&paths, &theme).map_err(ClaudeError::Prompt)?;
    let id = session_id(&paths, &agent, session, || Ok(new_session_id()?))?;
    let runtime_dir = serve::runtime_dir(dirs)?;
    let inbox = runtime_dir.join(format!("omp-inbox-{}.sock", std::process::id()));
    // The pid is this process's, which omp keeps, so a socket at the path is left from an ended process.
    let _ = std::fs::remove_file(&inbox);
    let key = new_session_id()?.replace('-', "");
    let shell = shell_file(&runtime_dir, std::process::id());
    let mut window = isolated(&omp, &path, &isolation, profile.as_deref());
    window
        .current_dir(&files.launch)
        .arg("--cwd")
        .arg(&root)
        .arg("--session-dir")
        .arg(&files.sessions)
        .arg("--session-id")
        .arg(&id)
        .arg("--model")
        .arg(&model);
    if let Some(effort) = effort {
        window.arg("--thinking").arg(effort.as_str());
    }
    window
        .arg("--trusted-extension")
        .arg(&files.extension)
        .args(["--only-mcp", claude_files::MCP_SERVER_NAME])
        .arg("--config")
        .arg(&files.overlay)
        .arg("--append-system-prompt")
        .arg(&files.prompt)
        .args(&args.omp_args);
    for name in TERMINAL_VARS {
        if let Some(value) = std::env::var_os(name) {
            window.env(name, value);
        }
    }
    for (name, value) in std::env::vars_os() {
        if name.as_encoded_bytes().starts_with(b"LC_") {
            window.env(name, value);
        }
    }
    if let Some(runtime_dir) = &dirs.runtime_dir {
        window.env("XDG_RUNTIME_DIR", runtime_dir);
    }
    if let Some(name) = std::env::var_os("FOLD_HUMAN") {
        window.env("FOLD_HUMAN", name);
    }
    window
        .env(SHELL_PREFIX_ENV, shell_prefix(&shell))
        .env(SHELL_ENV, &shell)
        .env(HOST_DIRS_ENV, host_dirs())
        .env(serve::SOCKET_ENV, &config.socket)
        .env(INTERACTIVE_ROOT_ENV, &root)
        .env(claude_files::AGENT_ENV, agent.as_str())
        .env(claude_files::AGENT_TAGS_ENV, MAIN_TAG)
        .env(OMP_INBOX_ENV, &inbox)
        .env(OMP_INBOX_KEY_ENV, &key)
        .env(EXTENSION_VERSION_ENV, EXTENSION_VERSION)
        .env(FLD_ENV, &fld)
        .env_remove(START_DIR_ENV);
    if args.keep_others {
        window.env(claude_files::KEEP_OTHERS_ENV, "1");
    }
    crate::news::ask_once_on_terminal(dirs);
    let runtime = serve::current_thread_runtime().map_err(ClaudeError::Runtime)?;
    runtime.block_on(claude::register_main_session(&DaemonClient::new(
        config, human,
    )))?;
    drop(runtime);
    // Written last, so a start that fails before omp runs leaves none of the person's environment behind.
    write_shell_file(&runtime_dir, std::process::id(), &person).map_err(ClaudeError::Prompt)?;
    let error = window.exec();
    let _ = std::fs::remove_file(&shell);
    Err(ClaudeError::OmpExec(error))
}

/// The omp `program` in the window's isolation: only PATH, fold's HOME and login folders and the login's profile, never a key, provider override or folder of the person's environment.
fn isolated(
    program: &Path,
    path: &std::ffi::OsStr,
    isolation: &MainWindowIsolation,
    profile: Option<&str>,
) -> Command {
    let mut command = Command::new(program);
    command
        .env_clear()
        .env("PATH", path)
        .env("HOME", &isolation.home)
        .env("XDG_DATA_HOME", &isolation.data)
        .env("PI_NATIVES_DIR", &isolation.natives);
    if let Some(profile) = profile {
        command.args(["--profile", profile]);
    }
    command
}

/// The number of [`EXTENSION_VERSION`] as the extension's own text states it.
#[cfg(test)]
fn stated_version(text: &str) -> Option<&str> {
    text.lines()
        .find_map(|line| line.strip_prefix("const VERSION = \""))
        .and_then(|rest| rest.strip_suffix("\";"))
}

#[cfg(test)]
mod tests {
    use super::*;

    const ID: &str = "0f8e2c1a-5b7d-4c3e-9a1f-2d4b6c8e0a13";
    const OTHER: &str = "11111111-2222-4333-8444-555555555555";

    #[test]
    fn the_extension_states_the_version_that_fld_passes_and_checks_it_at_load() {
        assert_eq!(stated_version(EXTENSION), Some(EXTENSION_VERSION));
        assert!(
            EXTENSION.contains("export default function"),
            "omp loads only an ESM factory"
        );
        assert!(EXTENSION.contains(&format!("env.{EXTENSION_VERSION_ENV} !== VERSION")));
        for name in [OMP_INBOX_ENV, OMP_INBOX_KEY_ENV, FLD_ENV, SHELL_ENV] {
            assert!(EXTENSION.contains(&format!("env.{name}")), "{name}");
        }
        assert!(
            !EXTENSION.contains("session_before_compact"),
            "a handler of it turns off omp's own compaction"
        );
        for event in [
            "session_start",
            "session_switch",
            "session_clear",
            "input",
            "tool_call",
            "session_stop",
            "session.compacting",
            "session_compact",
            "session_shutdown",
        ] {
            assert!(EXTENSION.contains(&format!("pi.on(\"{event}\"")), "{event}");
        }
    }

    #[test]
    fn no_variable_of_the_window_counts_in_omps_server_identity() {
        const WORDS: [&str; 14] = [
            "TOKEN",
            "SECRET",
            "PASSWORD",
            "PASSWD",
            "CREDENTIAL",
            "API_KEY",
            "ACCESS_KEY",
            "PRIVATE_KEY",
            "PROFILE",
            "ACCOUNT",
            "TENANT",
            "CONFIG",
            "CCNAME",
            "AUTH",
        ];
        for name in [
            OMP_INBOX_ENV,
            OMP_INBOX_KEY_ENV,
            EXTENSION_VERSION_ENV,
            FLD_ENV,
            HOST_DIRS_ENV,
            SHELL_ENV,
            SHELL_PREFIX_ENV,
            INTERACTIVE_ROOT_ENV,
            claude_files::AGENT_ENV,
            claude_files::AGENT_TAGS_ENV,
            claude_files::KEEP_OTHERS_ENV,
            serve::SOCKET_ENV,
        ]
        .into_iter()
        .chain(TERMINAL_VARS)
        {
            assert!(!WORDS.iter().any(|word| name.contains(word)), "{name}");
        }
    }

    #[test]
    fn each_start_writes_the_extension_overlay_and_prompt_into_the_fold_folder() {
        let project = tempfile::tempdir().unwrap();
        let paths = ProjectPaths::new(project.path());
        let theme = serde_json::Map::from_iter([
            ("theme.dark".to_owned(), json!("dracula")),
            ("symbolPreset".to_owned(), json!("ascii")),
        ]);
        let files = write_files(&paths, &theme).unwrap();
        assert_eq!(
            std::fs::read_to_string(&files.extension).unwrap(),
            EXTENSION
        );
        std::fs::write(&files.extension, "stale").unwrap();
        write_files(&paths, &theme).unwrap();
        assert_eq!(
            std::fs::read_to_string(&files.extension).unwrap(),
            EXTENSION,
            "each start writes the extension of the installed fld"
        );
        let overlay: Value =
            serde_json::from_str(&std::fs::read_to_string(&files.overlay).unwrap()).unwrap();
        assert_eq!(
            overlay["mcp"],
            json!({"shared": false, "namespaceThreshold": 0, "enableProjectConfig": false})
        );
        assert_eq!(overlay["input"]["continueShortcuts"], json!([]));
        assert_eq!(overlay["task"]["crossInstance"], false);
        assert_eq!(
            overlay["launch"]["enabled"], false,
            "no bash service runs outside the window's process tree"
        );
        assert_eq!(
            overlay["composer"]["predictions"], false,
            "no billed request predicts the person's next message"
        );
        assert_eq!(overlay["recap"]["enabled"], false);
        assert_eq!(
            overlay["display"]["shellVisualization"], false,
            "omp's execution view would list the person's environment from the shell file"
        );
        assert_eq!(overlay["theme"], json!({"dark": "dracula"}));
        assert_eq!(overlay["symbolPreset"], "ascii");
        let prompt = std::fs::read_to_string(&files.prompt).unwrap();
        assert!(prompt.starts_with(fold_core::main_prompt()), "{prompt}");
        assert!(prompt.contains("mcp__fold_get_inbox"));
        assert!(!prompt.contains("\n---\nname:"), "no skill frontmatter");
        assert!(files.launch.is_dir() && files.sessions.is_dir());
        std::fs::write(files.launch.join(".env"), "ANTHROPIC_API_KEY=x\n").unwrap();
        assert!(
            write_files(&paths, &theme).is_err(),
            "omp never starts in a folder with a dotenv file"
        );
    }

    #[test]
    fn continue_keeps_the_recorded_omp_session_and_new_replaces_it() {
        let project = tempfile::tempdir().unwrap();
        let paths = ProjectPaths::new(project.path());
        let main = AgentName::parse("main").unwrap();
        let fresh = |id: &'static str| move || Ok::<_, ClaudeError>(id.to_owned());
        assert_eq!(
            session_id(&paths, &main, Session::Continue, fresh(ID)).unwrap(),
            ID
        );
        assert_eq!(recorded(&paths, &main).as_deref(), Some(ID));
        assert_eq!(take_replaced(&paths, &main, ID), None);
        assert_eq!(
            session_id(&paths, &main, Session::Continue, fresh(OTHER)).unwrap(),
            ID
        );
        assert_eq!(
            session_id(&paths, &main, Session::New, fresh(OTHER)).unwrap(),
            OTHER
        );
        assert_eq!(take_replaced(&paths, &main, OTHER).as_deref(), Some(ID));
        assert_eq!(take_replaced(&paths, &main, OTHER), None, "taken once");
        assert_eq!(
            claude::recorded(&paths, &main),
            None,
            "fld claude never resumes an omp session"
        );
        follow(&paths, &main, ID);
        assert_eq!(recorded(&paths, &main).as_deref(), Some(ID));
        follow(&paths, &main, "not an id");
        assert_eq!(recorded(&paths, &main).as_deref(), Some(ID));
        let lead = AgentName::parse("lead").unwrap();
        follow(&paths, &lead, OTHER);
        assert_eq!(recorded(&paths, &lead), None, "a prompt makes no record");
    }

    #[test]
    fn the_window_runs_at_the_roles_effort_else_at_folds_default_when_its_model_lists_it() {
        let args = |args: &[&str]| args.iter().map(OsString::from).collect::<Vec<_>>();
        let listed = ["low".to_owned(), "medium".to_owned(), "high".to_owned()];
        let unlisted = ["low".to_owned(), "high".to_owned()];
        assert_eq!(
            window_effort(None, &args(&["go"]), Some(&listed)),
            Some(Effort::Medium)
        );
        assert_eq!(
            window_effort(Some(Effort::High), &args(&[]), Some(&unlisted)),
            Some(Effort::High)
        );
        assert_eq!(window_effort(None, &args(&[]), Some(&unlisted)), None);
        assert_eq!(window_effort(None, &args(&[]), None), None);
        for own in [&["--thinking", "low"][..], &["--thinking=low"]] {
            assert_eq!(
                window_effort(None, &args(own), Some(&listed)),
                None,
                "{own:?}"
            );
        }
        assert_eq!(
            user_value(&args(&["--model=openai-codex/x", "go"]), "--model").as_deref(),
            Some("openai-codex/x")
        );
        assert_eq!(
            user_value(&args(&["go", "--model", "openai-codex/y"]), "--model").as_deref(),
            Some("openai-codex/y")
        );
        assert_eq!(user_value(&args(&["go"]), "--thinking"), None);
    }

    #[test]
    fn only_a_prompt_model_and_thinking_go_to_omp() {
        let args = |args: &[&str]| args.iter().map(OsString::from).collect::<Vec<_>>();
        for allowed in [
            &[][..],
            &["hello"],
            &["--model", "anthropic/claude-opus-5-5"],
            &["--thinking=high", "go"],
        ] {
            assert!(check_args(&args(allowed)).is_ok(), "{allowed:?}");
        }
        for refused in [
            &["--config", "x.yml"][..],
            &["--extension", "x.js"],
            &["--session-id", ID],
            &["--cwd", "/"],
            &["--no-extensions"],
            &["a", "b"],
            &["--model"],
            &["--mode", "rpc"],
        ] {
            let error = check_args(&args(refused)).unwrap_err();
            assert_eq!(error.code(), codes::INVALID_REQUEST, "{refused:?}");
        }
    }

    #[test]
    fn a_model_of_the_users_arguments_keeps_the_provider_of_the_windows_login() {
        let args = |args: &[&str]| args.iter().map(OsString::from).collect::<Vec<_>>();
        for kept in [
            &[][..],
            &["--model", "anthropic/claude-sonnet-5"],
            &["--model=anthropic/claude-sonnet-5", "go"],
        ] {
            assert!(same_provider(&args(kept), "anthropic").is_ok(), "{kept:?}");
        }
        for other in [
            &["--model", "openai/gpt-6"][..],
            &["--model=opus"],
            &["--thinking", "high", "--model", "x/y"],
        ] {
            let error = same_provider(&args(other), "anthropic").unwrap_err();
            assert_eq!(error.code(), codes::INVALID_REQUEST, "{other:?}");
            assert!(error.hint().unwrap().contains("anthropic/<id>"));
        }
    }

    #[test]
    fn an_omp_older_than_the_checked_one_is_refused_with_both_versions() {
        let old = omp_refused(Some((19, 8, 6)));
        assert_eq!(old.code(), Some(codes::INVALID_CONFIG));
        assert!(
            old.to_string().contains("omp 19.8.6 is older than 19.8.9"),
            "{old}"
        );
        assert_eq!(
            old.hint(),
            Some("install omp 19.8.9 or later, so that omp is on your PATH")
        );
        assert!(omp_refused(None).hint().unwrap().contains("19.8.9"));
    }

    #[test]
    fn fld_omp_starts_only_where_the_main_role_runs_on_omp_in_a_terminal() {
        let claude = main_on_omp(&ProjectConfig::default()).unwrap_err();
        assert_eq!(claude.code(), Some(codes::INVALID_CONFIG));
        assert!(
            claude.hint().unwrap().contains("run `fld claude`"),
            "{claude:?}"
        );
        let omp = ProjectConfig::from_toml(
            "[roles.main]\nruntime = \"omp\"\nmodel = \"anthropic/claude-opus-5-5\"\n",
        )
        .unwrap();
        assert_eq!(main_on_omp(&omp).unwrap(), "anthropic/claude-opus-5-5");
        let supervised = ProjectConfig::from_toml(
            "[main]\nsupervised = true\n[roles.main]\nruntime = \"omp\"\nmodel = \"anthropic/claude-opus-5-5\"\n",
        )
        .unwrap();
        assert_eq!(
            main_on_omp(&supervised).unwrap_err().code(),
            Some(codes::MAIN_SUPERVISED)
        );
    }

    #[test]
    fn the_shell_gets_the_persons_folders_and_the_variables_it_lacks() {
        let vars = [
            ("HOME", "/home/ana"),
            ("XDG_CONFIG_HOME", "/home/ana/.config"),
            ("SSH_AUTH_SOCK", "/run/ana/agent.sock"),
            ("GIT_AUTHOR_NAME", "Ana O'Neil"),
            ("EDITOR", "vim"),
            ("PWD", "/somewhere"),
            ("FOLD_AGENT", "lead"),
            ("CLAUDE_CODE_MESSAGING_SOCKET", "/tmp/x.sock"),
            ("NOT-A-NAME", "x"),
        ]
        .map(|(name, value)| (OsString::from(name), OsString::from(value)));
        let text = shell_env(vars).into_string().unwrap();
        assert!(text.starts_with("export HOME='/home/ana';\n"), "{text}");
        assert!(text.contains("export XDG_CONFIG_HOME='/home/ana/.config';\n"));
        assert!(
            text.contains("unset -v XDG_DATA_HOME;\n"),
            "fold's data folder never reaches the shell"
        );
        assert!(text.contains(
            "[ -n \"${SSH_AUTH_SOCK+x}\" ] || export SSH_AUTH_SOCK='/run/ana/agent.sock';\n"
        ));
        assert!(text.contains("export GIT_AUTHOR_NAME='Ana O'\\''Neil';"));
        assert!(
            text.contains("[ -n \"${EDITOR+x}\" ] || export EDITOR='vim';"),
            "omp's own EDITOR wins in the shell"
        );
        for left in [
            "PWD",
            "FOLD_AGENT",
            "CLAUDE_CODE_MESSAGING_SOCKET",
            "NOT-A-NAME",
        ] {
            assert!(!text.contains(left), "{left}: {text}");
        }
        let runtime = tempfile::tempdir().unwrap();
        let folder = runtime.path().join("it's here");
        std::fs::create_dir(&folder).unwrap();
        let file = write_shell_file(&folder, 4242, &OsString::from(&text)).unwrap();
        let prefix = shell_prefix(&file).into_string().unwrap();
        assert!(
            !prefix.contains("/home/ana"),
            "the prefix names the file, never the person's values: {prefix}"
        );
        let run = std::process::Command::new("sh")
            .env_clear()
            .env("HOME", "/fold/home")
            .env("XDG_DATA_HOME", "/fold/data")
            .env("EDITOR", "true")
            .args([
                "-c",
                &format!("{prefix} printf '%s|%s|%s|%s|%s' \"$HOME\" \"${{XDG_DATA_HOME-unset}}\" \"$EDITOR\" \"$GIT_AUTHOR_NAME\" \"$SSH_AUTH_SOCK\""),
            ])
            .output()
            .unwrap();
        assert_eq!(
            String::from_utf8(run.stdout).unwrap(),
            "/home/ana|unset|true|Ana O'Neil|/run/ana/agent.sock"
        );
    }

    #[test]
    fn the_shell_file_is_the_persons_alone_and_a_dead_windows_file_goes() {
        use std::os::unix::fs::PermissionsExt as _;
        let runtime = tempfile::tempdir().unwrap();
        let dead = shell_file(runtime.path(), 2_147_483_646);
        let live = shell_file(runtime.path(), 1);
        let other = runtime.path().join("omp-inbox-7.sock");
        for path in [&dead, &live, &other] {
            std::fs::write(path, "x").unwrap();
        }
        let target = runtime.path().join("elsewhere");
        std::fs::write(&target, "kept").unwrap();
        let own = shell_file(runtime.path(), 4242);
        std::os::unix::fs::symlink(&target, &own).unwrap();
        let file =
            write_shell_file(runtime.path(), 4242, &OsString::from("export A='1';\n")).unwrap();
        assert_eq!(file, own);
        let meta = std::fs::symlink_metadata(&file).unwrap();
        assert!(
            meta.is_file(),
            "a link at the path is replaced, never written through"
        );
        assert_eq!(meta.permissions().mode() & 0o077, 0);
        assert_eq!(std::fs::read_to_string(&file).unwrap(), "export A='1';\n");
        assert_eq!(std::fs::read_to_string(&target).unwrap(), "kept");
        assert!(
            !dead.exists(),
            "the file of a process that no longer runs goes"
        );
        assert!(live.exists() && other.exists());
    }

    #[test]
    fn one_fld_always_gives_its_server_the_same_identity() {
        let identity = tools_identity();
        assert_eq!(identity, tools_identity());
        assert!(!identity.is_empty());
    }

    #[test]
    fn the_host_dirs_go_back_as_they_were() {
        let value: Value = serde_json::from_str(&host_dirs()).unwrap();
        for name in HOST_DIRS {
            let expected = std::env::var_os(name)
                .map(PathBuf::from)
                .filter(|dir| dir.is_absolute())
                .map_or(Value::Null, |dir| json!(dir));
            assert_eq!(value[name], expected, "{name}");
        }
    }

    #[test]
    fn keybindings_and_named_custom_themes_are_copied_and_nothing_else() {
        let dir = tempfile::tempdir().unwrap();
        let real = dir.path().join("real");
        let own = real.join(".omp/agent");
        std::fs::create_dir_all(own.join("themes")).unwrap();
        std::fs::write(own.join("keybindings.yml"), "app.history.search: []\n").unwrap();
        std::fs::write(own.join("themes/mine.json"), "{}").unwrap();
        std::fs::write(own.join("themes/other.json"), "{}").unwrap();
        std::fs::write(own.join("config.yml"), "secret: 1\n").unwrap();
        let home = dir.path().join("fold/home");
        let isolation = MainWindowIsolation {
            home: home.clone(),
            data: dir.path().join("fold/data"),
            natives: dir.path().join("natives"),
            agent: home.join(".omp/profiles/p/agent"),
            default_agent: home.join(".omp/agent"),
        };
        std::fs::create_dir_all(&isolation.agent).unwrap();
        let theme = serde_json::Map::from_iter([
            ("theme.dark".to_owned(), json!("mine")),
            ("theme.light".to_owned(), json!("../escape")),
        ]);
        write_isolation(&isolation, Path::new("/bin/fld"), "abc", &real, &theme).unwrap();
        let server: Value = serde_json::from_str(
            &std::fs::read_to_string(isolation.agent.join("mcp.json")).unwrap(),
        )
        .unwrap();
        assert_eq!(
            server,
            json!({"mcpServers": {"fold": {
                "type": "stdio",
                "command": "/bin/fld",
                "args": ["mcp"],
                "env": {"FOLD_MCP_TOOLS": "abc"},
            }}})
        );
        assert_eq!(
            std::fs::read_to_string(isolation.default_agent.join("keybindings.yml")).unwrap(),
            "app.history.search: []\n"
        );
        assert!(isolation.agent.join("themes/mine.json").is_file());
        assert!(!isolation.agent.join("themes/other.json").exists());
        assert!(!isolation.default_agent.join("config.yml").exists());
        std::fs::remove_file(own.join("keybindings.yml")).unwrap();
        write_isolation(&isolation, Path::new("/bin/fld"), "abc", &real, &theme).unwrap();
        assert!(
            !isolation.default_agent.join("keybindings.yml").exists(),
            "keybindings the person removed go from fold's copy too"
        );
    }
}
