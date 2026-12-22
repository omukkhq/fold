use std::path::{Path, PathBuf};

use crate::services::agents::accounts::Binding;
use fold_core::accounts::{ACCOUNT_ENV, AccountStamp};
use fold_core::config::RoleSettings;
use fold_core::effort::Effort;
use fold_core::layout::{
    AGENT_ENV, AGENT_TAGS_ENV, DAEMON_CHILD_ENV, LOCAL_SETTINGS_FILE, MAINTAIN_DIR_ENV,
    MCP_COMMAND, MCP_SERVER_NAME, MCP_SERVERS_KEY, SKILLS_DIR, START_DIR_ENV, WS_DIR, fold_skills,
    session_settings, worker_settings,
};
use fold_core::{AgentName, AreaName, ProjectPaths, Role};
use serde_json::{Map, Value, json};
use tokio::process::Command;

use super::launch::starts_apart;
use super::{Control, Launcher, own_binary, project_claude};
use crate::services::agents::claude::{
    ADVISOR_OFF_ENV, ClaudeInput, ControlResponseBody, OutgoingRequest, PERMISSION_MODE,
};
use crate::support::{confine_git, remove_daemon_context};

/// The session and resolved choices for one Claude Code process. Only the supervisor owns the worker row and its generation.
pub(super) struct Launch<'a> {
    pub agent: &'a AgentName,
    pub role: Role,
    pub session_id: &'a str,
    pub resume: bool,
    pub model: Option<&'a str>,
    /// Passed as `--effort`; the caller already left out an effort the installed Claude Code does not take.
    pub effort: Option<Effort>,
    pub account: Option<&'a (AccountStamp, Binding)>,
}

impl Launch<'_> {
    pub(super) async fn command(
        &self,
        paths: &ProjectPaths,
        launcher: &Launcher,
        settings: RoleSettings,
        area_instructions: Option<(AreaName, String)>,
    ) -> Result<(Command, String), FilesError> {
        let native = self
            .account
            .is_some_and(|(_, source)| source.native_dir().is_some());
        let strict_mcp = native || settings.mcp.is_some();
        let ttl = settings.cache_ttl.as_str();
        let WorkerFiles {
            mcp,
            settings: own_settings,
            prompt,
            program,
            program_args,
            start,
            prompt_fingerprint,
        } = write_files(paths, launcher, self, settings, area_instructions).await?;
        if self.model == Some("fold-dev-stub") && program_args.is_empty() {
            // A missing development fixture must never fall through to a real provider.
            return Err(FilesError::Io);
        }
        let mut command = Command::new(&program);
        command.args(program_args).args([
            "-p",
            "--input-format",
            "stream-json",
            "--output-format",
            "stream-json",
            "--verbose",
        ]);
        if self.resume {
            command.arg("--resume").arg(self.session_id);
        } else {
            command.arg("--session-id").arg(self.session_id);
        }
        if let Some(model) = self.model {
            command.arg("--model").arg(model);
        }
        // The flag wins over every settings source's `effortLevel`, so a user's own setting cannot change the effort the route records.
        if let Some(effort) = self.effort {
            command.arg("--effort").arg(effort.as_str());
        }
        command
            .args([
                "--permission-mode",
                PERMISSION_MODE,
                "--permission-prompt-tool",
                "stdio",
            ])
            .arg("--mcp-config")
            .arg(&mcp)
            .arg("--settings")
            .arg(&own_settings);
        if strict_mcp {
            command.arg("--strict-mcp-config");
        }
        if native {
            // The explicit settings file carries fold's hooks. Neither project nor user settings may replace the native identity.
            command.args(["--setting-sources", ""]);
        }
        command.arg("--append-system-prompt-file").arg(&prompt);
        if start.is_some() {
            command.arg("--add-dir").arg(paths.root().join(WS_DIR));
        }
        remove_daemon_context(&mut command);
        command
            .env(AGENT_ENV, self.agent.as_str())
            .env("CLAUDE_CODE_PROMPT_CACHE_TTL", ttl)
            .env("CLAUDE_CODE_SUBAGENT_PROMPT_CACHE_TTL", ttl)
            .envs(launcher.env.iter().map(|(key, value)| (key, value)))
            .env(DAEMON_CHILD_ENV, "1")
            // A daemon that `fld claude`'s session started inherits its `main` tag request, which a worker never makes.
            .env_remove(AGENT_TAGS_ENV);
        if let Some((stamp, binding)) = self.account {
            binding.apply(command.as_std_mut(), &stamp.name);
        } else {
            command.env_remove(ACCOUNT_ENV);
        }
        // The supervised main works in the project folder, the human's own repository, so only a worker apart from it is kept out of that repository.
        if start.is_some() {
            confine_git(&mut command, &paths.fold_dir());
        }
        match &start {
            Some(start) => command
                .env(START_DIR_ENV, start)
                .env(MAINTAIN_DIR_ENV, "1")
                .current_dir(start),
            None => command.env_remove(START_DIR_ENV).current_dir(paths.root()),
        };
        // A worker's own settings name no advisor, but the user's Claude Code settings could, so the tool is turned off after the launcher environment. The supervised main keeps the user's own choice.
        if self.role != Role::Main {
            command.env(ADVISOR_OFF_ENV, "1");
        }
        Ok((command, prompt_fingerprint))
    }
}

/// Whether a failed spawn of `command` means that Claude Code is not installed where the daemon looks: the program is the launcher's `claude`, the system found no such file, and no file is at that path either, which tells it apart from a script whose interpreter is missing. Blocking, for one `stat`.
pub(super) fn missing(error: &std::io::Error, command: &Command, launcher: &Launcher) -> bool {
    let program = Path::new(command.as_std().get_program());
    error.kind() == std::io::ErrorKind::NotFound
        && program == launcher.claude
        && !(program.is_absolute() && program.is_file())
}

pub(super) fn turn(text: String) -> Result<String, serde_json::Error> {
    ClaudeInput::user(text).to_line()
}

pub(super) fn control(control: Control) -> Result<String, serde_json::Error> {
    match control {
        Control::Initialize(request_id) => ClaudeInput::ControlRequest {
            request_id,
            request: OutgoingRequest::Initialize { hooks: None },
        },
        Control::Interrupt(request_id) => ClaudeInput::ControlRequest {
            request_id,
            request: OutgoingRequest::Interrupt,
        },
        Control::Unsupported(request_id) => ClaudeInput::ControlResponse {
            response: ControlResponseBody::Error {
                request_id,
                error: "fold does not handle this request".to_owned(),
            },
        },
        Control::Permission {
            request_id,
            decision,
        } => ClaudeInput::permission(request_id, decision),
    }
    .to_line()
}

/// Why a worker's files were not written.
#[derive(Debug)]
pub(super) enum FilesError {
    /// The fld binary that the MCP configuration would start is not a file, so the worker would run without the fold tools.
    FldMissing,
    /// A file could not be written; its error never reaches a log, because it can name a path of the user's.
    Io,
    /// A file could not be written because the disk or the user's quota is full, which a person fixes on the host.
    DiskFull,
}

impl From<std::io::Error> for FilesError {
    fn from(error: std::io::Error) -> Self {
        match error.kind() {
            std::io::ErrorKind::StorageFull | std::io::ErrorKind::QuotaExceeded => Self::DiskFull,
            _ => Self::Io,
        }
    }
}

/// The files a worker process reads and the program that reads them.
struct WorkerFiles {
    mcp: PathBuf,
    settings: PathBuf,
    prompt: PathBuf,
    program: PathBuf,
    /// The arguments before Claude Code's own: the subcommand of fld's stand-in, else none.
    program_args: &'static [&'static str],
    /// The worker's start folder, which is its working directory; `None` for the supervised main, which works in the project folder.
    start: Option<PathBuf>,
    /// The blake3 of the prompt file's text, as 64 hex digits.
    prompt_fingerprint: String,
}

/// Writes the merged denied commands as the settings' `permissions.deny`, after any rule the settings deny already. No list leaves the settings as they are.
fn with_deny_rules(mut settings: Value, rules: &[String]) -> Value {
    if rules.is_empty() {
        return settings;
    }
    let present: Vec<String> = settings["permissions"]["deny"]
        .as_array()
        .map(|items| {
            items
                .iter()
                .filter_map(|item| item.as_str().map(str::to_owned))
                .collect()
        })
        .unwrap_or_default();
    let merged = fold_core::roles::merged_deny_rules(&present, [rules]);
    settings["permissions"]["deny"] = json!(merged);
    settings
}

/// The project's Claude Code settings that a session reads from its working directory, which a worker's start folder holds copies of. The project's `.mcp.json` is never copied: Claude Code connects every server of the folder's `.mcp.json` in a `-p` session, approved or not, so a worker gets the servers the user approved through its MCP configuration instead.
const START_COPIES: [&str; 2] = [".claude/settings.json", LOCAL_SETTINGS_FILE];

/// Makes the start folder `start` again, a new empty folder, and fills it with copies of the project's Claude Code settings of [`START_COPIES`] and of fold's skills, so a worker there reads the same settings and skills as in the project folder. The hook commands of the settings name the project folder where they name `$CLAUDE_PROJECT_DIR`. Copies, never links, because a shell command's write to a link would change the project folder. The worker's shell can change its start folder, so fold removes whatever it left there, links included, without following any, and writes each copy as a new file: a link the worker planted never takes a write of fold's. The parents of `start` must be real folders (see [`fold_vcs::platform::real_dir_below`]). Blocking.
fn fill_start_dir(root: &Path, start: &Path) -> std::io::Result<()> {
    use fold_vcs::platform::{real_dir_below, remake_dir, write_new_file};
    remake_dir(start)?;
    let copy = |bytes: &[u8], to: &Path| -> std::io::Result<()> {
        if let Some(parent) = to.parent() {
            real_dir_below(start, parent)?;
        }
        write_new_file(to, bytes, PRIVATE_FILE_MODE)
    };
    for name in START_COPIES {
        let from = root.join(name);
        if !from.is_file() {
            continue;
        }
        let bytes = std::fs::read(&from)?;
        let bytes = match String::from_utf8(bytes) {
            Ok(text) => project_claude::with_project_dir(&text, root).into_bytes(),
            Err(error) => error.into_bytes(),
        };
        copy(&bytes, &start.join(name))?;
    }
    for skill in fold_skills() {
        let Ok(entries) = std::fs::read_dir(root.join(SKILLS_DIR).join(skill)) else {
            continue;
        };
        let to = start.join(SKILLS_DIR).join(skill);
        real_dir_below(start, &to)?;
        for entry in entries {
            let entry = entry?;
            if entry.file_type()?.is_file() {
                copy(&std::fs::read(entry.path())?, &to.join(entry.file_name()))?;
            }
        }
    }
    Ok(())
}

/// The permission bits of the files fold writes for a worker: its MCP configuration can hold the credentials of the user's own servers, and the copies of the settings hold the user's local settings.
const PRIVATE_FILE_MODE: u32 = 0o600;

/// The permission rule that lets a worker in its start folder read the project folder without a question, as it could when it ran there: the shared paths it reads through the links in its workspace lead there. `None` for a folder whose path holds a character of Claude Code's path patterns.
fn read_rule(root: &Path) -> Option<String> {
    let root = root.canonicalize().ok()?;
    let text = root.to_str()?;
    if text.contains(['*', '?', '[', ']', '{', '}', '\\', '(', ')']) {
        return None;
    }
    Some(format!("Read(/{text}/**)"))
}

/// Writes the worker's MCP configuration, its settings and its prompt under the worker's folder, and fills its start folder when its role starts apart from the project folder. The settings allow the fold tools and run fold's hooks, with the hook of the shell tools for a worker in its start folder, so a worker never depends on the user's own Claude Code settings. The prompt is the role's text, shipped or the project's override, then the shared rules and the practices, then the area's instructions when there are any; the override file itself is never passed, because it lacks them. Returns the three paths Claude Code reads, with the program to run. An fld path that names no file writes nothing.
async fn write_files(
    paths: &ProjectPaths,
    launcher: &Launcher,
    launch: &Launch<'_>,
    settings: RoleSettings,
    area_instructions: Option<(AreaName, String)>,
) -> Result<WorkerFiles, FilesError> {
    let dir = paths.worker_dir(launch.agent);
    let fold_dir = paths.fold_dir();
    let override_prompt = paths.role_prompt(launch.role);
    let role = launch.role;
    let project_mcp = paths.mcp_json();
    let fold = launcher.fold.clone();
    let agent = launch.agent.clone();
    let native = launch
        .account
        .is_some_and(|(_, source)| source.native_dir().is_some());
    let limit = if native {
        Some(Vec::new())
    } else {
        settings.mcp
    };
    let deny_rules = settings.deny_commands;
    let claude = launcher.claude.clone();
    let stub = launch.model == Some("fold-dev-stub");
    let root = paths.root().to_owned();
    let start = starts_apart(role).then(|| paths.worker_start_dir(launch.agent));
    let workspaces = paths.root().join(WS_DIR);
    let user = if native {
        None
    } else {
        project_claude::UserClaude::of(&launcher.env)
    };
    tokio::task::spawn_blocking(move || {
        use fold_vcs::platform::write_new_file;
        #[cfg(feature = "failpoints")]
        fail::fail_point!("worker_files_write", |_| Err(FilesError::DiskFull));
        let Some(fold) = fold.or_else(own_binary).filter(|fold| fold.is_file()) else {
            return Err(FilesError::FldMissing);
        };
        let (program, program_args) = if stub {
            worker_program(&fold_dir, claude, &fold)
        } else {
            (claude, &[][..])
        };
        // The worker's shell reaches its own folder, so a link it planted there is replaced, never followed.
        fold_vcs::platform::real_dir_below(&fold_dir, &dir)?;
        // A worker in its start folder reads neither the project's `.mcp.json` nor the servers the user added for the project folder, so it gets the servers the user approved or added there; the supervised main reads them in the project folder.
        let user_project = start
            .as_ref()
            .and_then(|_| user.as_ref().map(|user| user.project(&root)));
        let approval = start.as_ref().map(|_| {
            user_project
                .as_ref()
                .map(project_claude::UserProject::approval)
                .unwrap_or_default()
        });
        let local = user_project
            .as_ref()
            .map(project_claude::UserProject::local_servers);
        let config = mcp_config(
            &fold,
            &agent,
            limit.as_deref(),
            &project_mcp,
            approval.as_ref(),
            local.as_ref(),
        );
        let mcp = dir.join("mcp.json");
        write_new_file(&mcp, config.to_string().as_bytes(), PRIVATE_FILE_MODE)?;
        let own_settings = dir.join("settings.json");
        let worker_settings = match &start {
            Some(start) => {
                fold_vcs::platform::create_dir_below(&fold_dir, &workspaces)?;
                fill_start_dir(&root, start)?;
                let mut settings = worker_settings();
                if let Some(allow) = settings["permissions"]["allow"].as_array_mut() {
                    allow.extend(read_rule(&root).map(Value::String));
                    if user_project
                        .as_ref()
                        .is_some_and(project_claude::UserProject::trusts)
                    {
                        allow.extend(project_claude::trusted_allow_rules(&root));
                    }
                }
                settings
            }
            None => session_settings(),
        };
        let worker_settings = with_deny_rules(worker_settings, &deny_rules);
        write_new_file(
            &own_settings,
            worker_settings.to_string().as_bytes(),
            PRIVATE_FILE_MODE,
        )?;
        let own_text = if override_prompt.is_file() {
            Some(std::fs::read_to_string(&override_prompt)?)
        } else {
            None
        };
        let text = fold_core::roles::launch_prompt(
            role,
            own_text.as_deref(),
            area_instructions
                .as_ref()
                .map(|(area, instructions)| (area, instructions.as_str())),
        );
        let prompt = dir.join("prompt.md");
        write_new_file(&prompt, text.as_bytes(), PRIVATE_FILE_MODE)?;
        Ok(WorkerFiles {
            mcp,
            settings: own_settings,
            prompt,
            program,
            program_args,
            start,
            prompt_fingerprint: blake3::hash(text.as_bytes()).to_hex().to_string(),
        })
    })
    .await
    .map_err(|_| FilesError::Io)?
}

/// The files of the launch of an omp worker: the role's launch prompt, which the adapter puts first in omp's prompt, and the start folder its shell commands run in. A reviewer's prompt is the adapter's own, so its launch has no launch prompt. The supervised main works in the project folder, so its launch has no start folder.
pub(super) struct OmpWorkerFiles {
    pub launch_prompt: Option<PathBuf>,
    pub start: Option<PathBuf>,
    /// The blake3 of the launch prompt's text, as 64 hex digits.
    pub fingerprint: Option<String>,
}

/// Fills the start folder of an omp worker that starts apart from the project folder as for a Claude Code worker, with the folder of the workspaces in place, and with `prompt` writes its launch prompt into its folder, composed as [`write_files`] composes a Claude Code worker's. Blocking work runs on a blocking thread.
pub(super) async fn omp_worker_files(
    paths: &ProjectPaths,
    agent: &AgentName,
    role: Role,
    prompt: bool,
    area_instructions: Option<(AreaName, String)>,
) -> Result<OmpWorkerFiles, FilesError> {
    let dir = paths.worker_dir(agent);
    let fold_dir = paths.fold_dir();
    let override_prompt = paths.role_prompt(role);
    let root = paths.root().to_owned();
    let start = starts_apart(role).then(|| paths.worker_start_dir(agent));
    let workspaces = paths.root().join(WS_DIR);
    tokio::task::spawn_blocking(move || {
        use fold_vcs::platform::write_new_file;
        fold_vcs::platform::real_dir_below(&fold_dir, &dir)?;
        fold_vcs::platform::create_dir_below(&fold_dir, &workspaces)?;
        if let Some(start) = &start {
            fill_start_dir(&root, start)?;
        }
        if !prompt {
            return Ok(OmpWorkerFiles {
                launch_prompt: None,
                start,
                fingerprint: None,
            });
        }
        let own_text = if override_prompt.is_file() {
            Some(std::fs::read_to_string(&override_prompt)?)
        } else {
            None
        };
        let text = fold_core::roles::launch_prompt(
            role,
            own_text.as_deref(),
            area_instructions
                .as_ref()
                .map(|(area, instructions)| (area, instructions.as_str())),
        );
        let launch_prompt = dir.join("omp-launch.md");
        write_new_file(&launch_prompt, text.as_bytes(), PRIVATE_FILE_MODE)?;
        Ok(OmpWorkerFiles {
            launch_prompt: Some(launch_prompt),
            start,
            fingerprint: Some(blake3::hash(text.as_bytes()).to_hex().to_string()),
        })
    })
    .await
    .map_err(|_| FilesError::Io)?
}

/// The program of a role whose model is `fold-dev-stub`: in a build for development whose project holds [`super::DEV_STUB_DIR`] as a real folder, never a symlink, the fld binary of the worker's MCP server as `fld dev stub`, which runs the agent's script from that folder through the same tools; else Claude Code, which the launch then refuses. A role with any other model always runs Claude Code. Blocking.
#[cfg(feature = "dev-launcher")]
fn worker_program(
    fold_dir: &Path,
    claude: PathBuf,
    fold: &Path,
) -> (PathBuf, &'static [&'static str]) {
    let stub_dir = std::fs::symlink_metadata(fold_dir.join(super::DEV_STUB_DIR));
    if stub_dir.is_ok_and(|meta| meta.is_dir()) {
        (fold.to_owned(), &super::DEV_STUB_COMMAND)
    } else {
        (claude, &[])
    }
}

#[cfg(not(feature = "dev-launcher"))]
fn worker_program(
    _fold_dir: &Path,
    claude: PathBuf,
    _fold: &Path,
) -> (PathBuf, &'static [&'static str]) {
    (claude, &[])
}

/// The `fold` server with the worker's agent name, plus servers of the project's `.mcp.json` and the user's `local` servers of the project folder: when the role limits its servers, each one it names, which the user chose in fold's configuration; else, for a worker with the user's `approval`, each local server and each `.mcp.json` server the user approved for the project folder in Claude Code, so a worker never connects a server the user did not approve. A local server wins over a `.mcp.json` server of the same name, as in Claude Code. The user's servers of every folder are never copied, because their entries can hold credentials; without a limit Claude Code loads them itself. A local server's entry can hold credentials too, so fold writes the configuration readable by the user only.
fn mcp_config(
    fold: &Path,
    agent: &AgentName,
    limit: Option<&[String]>,
    project_mcp: &Path,
    approval: Option<&project_claude::Approval>,
    local: Option<&Map<String, Value>>,
) -> Value {
    let mut servers = Map::new();
    servers.insert(
        MCP_SERVER_NAME.to_owned(),
        json!({
            "command": fold,
            "args": [MCP_COMMAND],
            "env": {(AGENT_ENV): agent.as_str()},
        }),
    );
    if limit.is_none() && approval.is_none() {
        return json!({ MCP_SERVERS_KEY: servers });
    }
    let project: Value = std::fs::read_to_string(project_mcp)
        .ok()
        .and_then(|text| serde_json::from_str(&text).ok())
        .unwrap_or(Value::Null);
    let listed = project
        .get(MCP_SERVERS_KEY)
        .and_then(Value::as_object)
        .cloned()
        .unwrap_or_default();
    let local = local.cloned().unwrap_or_default();
    let names: Vec<String> = match (limit, approval) {
        (Some(names), _) => names.to_vec(),
        (None, Some(approval)) => local
            .keys()
            .chain(listed.keys().filter(|name| approval.allows(name)))
            .cloned()
            .collect(),
        (None, None) => Vec::new(),
    };
    for name in names {
        if servers.contains_key(&name) {
            continue;
        }
        if let Some(entry) = local.get(&name).or_else(|| listed.get(&name)) {
            servers.insert(name, entry.clone());
        }
    }
    // In name order whether or not serde_json keeps the order of insertion, so the file is the same at each start.
    let servers: std::collections::BTreeMap<String, Value> = servers.into_iter().collect();
    json!({ MCP_SERVERS_KEY: servers })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_full_disk_or_quota_is_told_apart_from_other_write_errors() {
        use std::io::{Error, ErrorKind};
        for kind in [ErrorKind::StorageFull, ErrorKind::QuotaExceeded] {
            assert!(matches!(
                FilesError::from(Error::from(kind)),
                FilesError::DiskFull
            ));
        }
        for kind in [ErrorKind::PermissionDenied, ErrorKind::NotFound] {
            assert!(matches!(
                FilesError::from(Error::from(kind)),
                FilesError::Io
            ));
        }
    }

    #[tokio::test]
    async fn a_resumed_worker_uses_its_session_and_does_not_inherit_the_main_session() {
        use std::ffi::OsStr;

        let (_temp, root, _) = project_with_worker();
        let paths = ProjectPaths::new(&root);
        let agent = AgentName::parse("web-worker").unwrap();
        let launcher = Launcher {
            env: vec![
                (AGENT_TAGS_ENV.to_owned(), "main".to_owned()),
                (ACCOUNT_ENV.to_owned(), "another".to_owned()),
                (
                    "CLAUDE_CODE_DISABLE_ADVISOR_TOOL".to_owned(),
                    "0".to_owned(),
                ),
            ],
            ..Launcher::default()
        };
        let role = Role::TaskWorker;
        let mut settings = fold_core::config::ProjectConfig::default().role(role);
        settings.mcp = Some(Vec::new());
        let launch = Launch {
            agent: &agent,
            role,
            session_id: "worker-session",
            resume: true,
            model: Some("worker-model"),
            effort: None,
            account: None,
        };
        let (command, fingerprint) = launch
            .command(&paths, &launcher, settings, None)
            .await
            .unwrap();
        let prompt = std::fs::read(paths.worker_dir(&agent).join("prompt.md")).unwrap();
        assert_eq!(fingerprint, blake3::hash(&prompt).to_hex().to_string());
        let command = command.as_std();
        let args: Vec<_> = command.get_args().collect();
        let option = |flag: &str| {
            args.windows(2)
                .find(|pair| pair[0] == flag)
                .map(|pair| pair[1])
        };
        assert_eq!(option("--resume"), Some(OsStr::new("worker-session")));
        assert!(!args.contains(&OsStr::new("--session-id")));
        assert_eq!(option("--model"), Some(OsStr::new("worker-model")));
        assert!(!args.contains(&OsStr::new("--effort")));
        assert!(args.contains(&OsStr::new("--strict-mcp-config")));
        assert_eq!(
            option("--permission-prompt-tool"),
            Some(OsStr::new("stdio"))
        );
        let start = paths.worker_start_dir(&agent);
        assert_eq!(command.get_current_dir(), Some(start.as_path()));
        let env = |name: &str| {
            command
                .get_envs()
                .find(|(key, _)| *key == name)
                .map(|(_, value)| value)
        };
        assert_eq!(env(START_DIR_ENV), Some(Some(start.as_os_str())));
        assert_eq!(env(AGENT_TAGS_ENV), Some(None));
        assert_eq!(env(ACCOUNT_ENV), Some(None));
        assert_eq!(
            env("CLAUDE_CODE_DISABLE_ADVISOR_TOOL"),
            Some(Some(OsStr::new("1")))
        );
        let written =
            std::fs::read_to_string(paths.worker_dir(&agent).join("settings.json")).unwrap();
        assert!(!written.contains("advisorModel"), "{written}");
    }

    #[tokio::test]
    async fn the_supervised_main_keeps_the_users_own_advisor_choice() {
        let (_temp, root, _) = project_with_worker();
        let paths = ProjectPaths::new(&root);
        let agent = AgentName::parse("main").unwrap();
        let launch = Launch {
            agent: &agent,
            role: Role::Main,
            session_id: "main-session",
            resume: false,
            model: None,
            effort: None,
            account: None,
        };
        let settings = fold_core::config::ProjectConfig::default().role(Role::Main);
        let (command, _) = launch
            .command(&paths, &Launcher::default(), settings, None)
            .await
            .unwrap();
        assert!(
            command
                .as_std()
                .get_envs()
                .all(|(key, _)| key != "CLAUDE_CODE_DISABLE_ADVISOR_TOOL")
        );
    }

    #[tokio::test]
    async fn a_worker_gets_the_effort_only_when_its_launch_sets_one_on_a_new_and_a_resumed_session()
    {
        use std::ffi::OsStr;

        let (_temp, root, _) = project_with_worker();
        let paths = ProjectPaths::new(&root);
        let agent = AgentName::parse("web-worker").unwrap();
        let launcher = Launcher::default();
        for resume in [false, true] {
            let settings = fold_core::config::ProjectConfig::default().role(Role::TaskWorker);
            let launch = Launch {
                agent: &agent,
                role: Role::TaskWorker,
                session_id: "worker-session",
                resume,
                model: Some("worker-model"),
                effort: Some(Effort::Medium),
                account: None,
            };
            let (command, _) = launch
                .command(&paths, &launcher, settings, None)
                .await
                .unwrap();
            let args: Vec<_> = command.as_std().get_args().collect();
            let at = args.iter().position(|arg| *arg == "--effort").unwrap();
            assert_eq!(args[at + 1], OsStr::new("medium"));
            assert_eq!(args.iter().filter(|arg| **arg == "--effort").count(), 1);
        }
    }

    /// The prompt file of a launch is the shipped role text or the project's own with the shared rules, then the area's instructions; its bytes are the session fingerprint, so any change to them would make every resumed session re-read its prompt.
    #[tokio::test]
    async fn the_prompt_file_is_the_role_text_then_the_areas_instructions() {
        use fold_core::roles::area_prompt;

        let (_temp, root, _) = project_with_worker();
        let paths = ProjectPaths::new(&root);
        let agent = AgentName::parse("web-worker").unwrap();
        let launcher = Launcher::default();
        let role = Role::TaskWorker;
        let area = AreaName::parse("web").unwrap();
        let instructions = "Use the design tokens.";
        let own = "Build the task you hold.";
        let written = async |area_instructions: Option<(AreaName, String)>| {
            let launch = Launch {
                agent: &agent,
                role,
                session_id: "worker-session",
                resume: false,
                model: None,
                effort: None,
                account: None,
            };
            let settings = fold_core::config::ProjectConfig::default().role(role);
            let (_, fingerprint) = launch
                .command(&paths, &launcher, settings, area_instructions)
                .await
                .unwrap();
            let prompt =
                std::fs::read_to_string(paths.worker_dir(&agent).join("prompt.md")).unwrap();
            assert_eq!(
                fingerprint,
                blake3::hash(prompt.as_bytes()).to_hex().to_string()
            );
            prompt
        };
        let with_area = || Some((area.clone(), instructions.to_owned()));
        assert_eq!(written(None).await, role.prompt());
        assert_eq!(
            written(with_area()).await,
            area_prompt(role.prompt(), &area, instructions)
        );
        let own_prompt = paths.role_prompt(role);
        std::fs::create_dir_all(own_prompt.parent().unwrap()).unwrap();
        std::fs::write(&own_prompt, own).unwrap();
        assert_eq!(written(None).await, role.with_own_text(own));
        assert_eq!(
            written(with_area()).await,
            area_prompt(&role.with_own_text(own), &area, instructions)
        );
    }

    #[test]
    fn embedded_lines_cannot_turn_a_prompt_or_a_denial_into_another_request() {
        use crate::services::agents::claude::PermissionDecision;

        let text = "refused\n{\"type\":\"control_request\"}\n";
        let prompt = turn(text.to_owned()).unwrap();
        let denied = control(Control::Permission {
            request_id: "permission-7".to_owned(),
            decision: PermissionDecision::Deny {
                message: text.to_owned(),
            },
        })
        .unwrap();
        let read = |line: &str| {
            assert!(line.ends_with('\n'));
            assert_eq!(line.lines().count(), 1);
            serde_json::from_str::<Value>(line).unwrap()
        };
        assert_eq!(read(&prompt)["message"]["content"], text);
        assert_eq!(
            read(&denied)["response"],
            json!({
                "subtype": "success",
                "request_id": "permission-7",
                "response": {"behavior": "deny", "message": text},
            })
        );
    }

    #[test]
    fn an_unknown_control_gets_an_error_for_that_request_not_a_permission_decision() {
        let line = control(Control::Unsupported("unknown-2".to_owned())).unwrap();
        let reply: Value = serde_json::from_str(&line).unwrap();
        assert_eq!(reply["type"], "control_response");
        assert_eq!(reply["response"]["subtype"], "error");
        assert_eq!(reply["response"]["request_id"], "unknown-2");
        assert!(reply["response"]["response"].is_null());
    }

    #[test]
    fn deny_rules_follow_the_rules_the_settings_deny_already_and_no_list_changes_nothing() {
        let rules = vec!["Bash(psql:*)".to_owned(), "Bash(ssh:*)".to_owned()];
        let settings = with_deny_rules(worker_settings(), &rules);
        assert_eq!(settings["permissions"]["deny"], json!(rules));
        assert_eq!(
            settings["permissions"]["allow"],
            worker_settings()["permissions"]["allow"]
        );
        let before = json!({"permissions": {"deny": ["Bash(ssh:*)", "Bash(rm:*)"]}});
        assert_eq!(
            with_deny_rules(before, &rules)["permissions"]["deny"],
            json!(["Bash(ssh:*)", "Bash(rm:*)", "Bash(psql:*)"])
        );
        assert_eq!(with_deny_rules(session_settings(), &[]), session_settings());
    }

    /// A project folder with Claude Code settings, fold's index skill and a worker whose folder fold made.
    fn project_with_worker() -> (tempfile::TempDir, PathBuf, PathBuf) {
        let temp = tempfile::TempDir::new().unwrap();
        let root = temp.path().join("app");
        let skill = root.join(SKILLS_DIR).join(fold_core::layout::INDEX_SKILL);
        std::fs::create_dir_all(&skill).unwrap();
        std::fs::write(skill.join("SKILL.md"), "skill").unwrap();
        std::fs::write(
            root.join(".claude/settings.json"),
            r#"{"hooks":{"Stop":[{"hooks":[{"type":"command","command":"$CLAUDE_PROJECT_DIR/x.sh"}]}]}}"#,
        )
        .unwrap();
        std::fs::write(root.join(".mcp.json"), "{}").unwrap();
        std::fs::create_dir_all(root.join("src")).unwrap();
        std::fs::write(root.join("src/settings.local.json"), "mine").unwrap();
        let start = root.join(".fold/workers/web-worker/start");
        std::fs::create_dir_all(&start).unwrap();
        (temp, root, start)
    }

    fn assert_project_untouched(root: &Path) {
        assert_eq!(
            std::fs::read_to_string(root.join("src/settings.local.json")).unwrap(),
            "mine"
        );
        assert_eq!(
            std::fs::read_to_string(root.join(".mcp.json")).unwrap(),
            "{}"
        );
        assert!(root.join(".claude/settings.json").metadata().unwrap().len() > 2);
        assert!(
            root.join(SKILLS_DIR)
                .join(fold_core::layout::INDEX_SKILL)
                .join("SKILL.md")
                .is_file()
        );
    }

    #[test]
    fn a_link_the_worker_planted_in_its_start_folder_never_takes_a_write() {
        let (_temp, root, start) = project_with_worker();
        // The worker made its `.claude` a link into the project folder.
        std::fs::create_dir_all(start.join("scratch")).unwrap();
        std::os::unix::fs::symlink(root.join("src"), start.join(".claude")).unwrap();
        fill_start_dir(&root, &start).unwrap();
        assert_project_untouched(&root);
        assert!(!root.join("src/settings.json").exists());
        assert!(!root.join("src/skills").exists());
        let copy = start.join(".claude");
        assert!(!std::fs::symlink_metadata(&copy).unwrap().is_symlink());
        let settings = std::fs::read_to_string(copy.join("settings.json")).unwrap();
        assert!(
            settings.contains(&format!("'{}'/x.sh", root.display())),
            "{settings}"
        );
        assert!(
            start
                .join(SKILLS_DIR)
                .join(fold_core::layout::INDEX_SKILL)
                .join("SKILL.md")
                .is_file()
        );
        assert!(!start.join("scratch").exists(), "the folder is made again");
        use std::os::unix::fs::PermissionsExt;
        let mode = copy
            .join("settings.json")
            .metadata()
            .unwrap()
            .permissions()
            .mode();
        assert_eq!(mode & 0o077, 0);
    }

    #[test]
    fn a_start_folder_the_worker_swapped_for_a_link_to_the_project_folder_is_made_again() {
        let (_temp, root, start) = project_with_worker();
        std::fs::remove_dir(&start).unwrap();
        std::os::unix::fs::symlink(&root, &start).unwrap();
        fill_start_dir(&root, &start).unwrap();
        assert_project_untouched(&root);
        assert!(!std::fs::symlink_metadata(&start).unwrap().is_symlink());
        assert!(start.join(".claude/settings.json").is_file());
        assert!(!start.join(".mcp.json").exists());
        assert!(!start.join("src").exists());
    }

    #[cfg(feature = "dev-launcher")]
    #[test]
    fn a_project_with_the_stub_folder_runs_the_stub_of_its_fld() {
        let temp = tempfile::TempDir::new().unwrap();
        let fold_dir = temp.path().join(".fold");
        std::fs::create_dir(&fold_dir).unwrap();
        let fold = Path::new("/bin/fld");
        let claude = PathBuf::from("claude");
        assert_eq!(
            worker_program(&fold_dir, claude.clone(), fold),
            (claude.clone(), &[][..])
        );
        let elsewhere = temp.path().join("elsewhere");
        std::fs::create_dir(&elsewhere).unwrap();
        let stub_dir = fold_dir.join(super::super::DEV_STUB_DIR);
        std::os::unix::fs::symlink(&elsewhere, &stub_dir).unwrap();
        assert_eq!(
            worker_program(&fold_dir, claude.clone(), fold),
            (claude.clone(), &[][..])
        );
        std::fs::remove_file(&stub_dir).unwrap();
        std::fs::create_dir(&stub_dir).unwrap();
        assert_eq!(
            worker_program(&fold_dir, claude, fold),
            (PathBuf::from("/bin/fld"), &["dev", "stub"][..])
        );
    }

    #[test]
    fn a_limited_config_copies_only_named_project_servers() {
        let temp = tempfile::TempDir::new().unwrap();
        let dir = temp.path();
        let project = dir.join(".mcp.json");
        std::fs::write(
            &project,
            r#"{"mcpServers":{"pencil":{"command":"pencil"},"other":{"command":"x"},"fold":{"command":"old"}}}"#,
        )
        .unwrap();
        let agent = AgentName::parse("web-lead").unwrap();
        let fold = Path::new("/bin/fld");
        let open = mcp_config(fold, &agent, None, &project, None, None);
        assert_eq!(
            open,
            json!({"mcpServers": {"fold": {"command": "/bin/fld", "args": ["mcp"], "env": {"FOLD_AGENT": "web-lead"}}}})
        );
        let names = ["fold".to_owned(), "pencil".to_owned(), "missing".to_owned()];
        let limited = mcp_config(fold, &agent, Some(&names), &project, None, None);
        let servers = limited["mcpServers"].as_object().unwrap();
        assert_eq!(servers.keys().collect::<Vec<_>>(), ["fold", "pencil"]);
        assert_eq!(servers["fold"]["command"], "/bin/fld");
        let none = mcp_config(
            fold,
            &agent,
            Some(&names),
            &dir.join("absent.json"),
            None,
            None,
        );
        assert_eq!(none["mcpServers"].as_object().unwrap().len(), 1);
    }

    #[test]
    fn a_worker_without_a_limit_gets_only_the_project_servers_the_user_approved_or_added() {
        let temp = tempfile::TempDir::new().unwrap();
        let project = temp.path().join(".mcp.json");
        std::fs::write(
            &project,
            r#"{"mcpServers":{"pencil":{"command":"pencil"},"db":{"command":"db"},"fold":{"command":"old"}}}"#,
        )
        .unwrap();
        let agent = AgentName::parse("web-worker").unwrap();
        let fold = Path::new("/bin/fld");
        let settings = temp.path().join("settings.json");
        std::fs::write(&settings, r#"{"enabledMcpjsonServers":["pencil","fold"]}"#).unwrap();
        let root = temp.path().join("app");
        let key = root.to_str().unwrap();
        std::fs::write(
            temp.path().join(".claude.json"),
            json!({"projects": {(key): {"mcpServers": {
                "docs": {"command": "docs", "env": {"TOKEN": "t"}},
                "pencil": {"command": "local-pencil"},
                "fold": {"command": "other"},
            }}}})
            .to_string(),
        )
        .unwrap();
        let env = vec![(
            "CLAUDE_CONFIG_DIR".to_owned(),
            temp.path().to_string_lossy().into_owned(),
        )];
        let user = project_claude::UserClaude::of(&env).unwrap().project(&root);
        let approval = user.approval();
        let local = user.local_servers();
        let config = mcp_config(fold, &agent, None, &project, Some(&approval), Some(&local));
        let servers = config["mcpServers"].as_object().unwrap();
        assert_eq!(
            servers.keys().collect::<Vec<_>>(),
            ["docs", "fold", "pencil"]
        );
        assert_eq!(servers["fold"]["command"], "/bin/fld");
        // The user's server of the project folder wins, as in Claude Code.
        assert_eq!(servers["pencil"]["command"], "local-pencil");
        assert_eq!(servers["docs"]["env"]["TOKEN"], "t");
        let without = mcp_config(fold, &agent, None, &project, Some(&approval), None);
        let names: Vec<_> = without["mcpServers"]
            .as_object()
            .unwrap()
            .keys()
            .cloned()
            .collect();
        assert_eq!(names, ["fold", "pencil"]);
        let nothing = mcp_config(
            fold,
            &agent,
            None,
            &project,
            Some(&Default::default()),
            None,
        );
        assert_eq!(nothing["mcpServers"].as_object().unwrap().len(), 1);
        let limited = mcp_config(
            fold,
            &agent,
            Some(&["docs".to_owned()]),
            &project,
            None,
            Some(&local),
        );
        let names: Vec<_> = limited["mcpServers"]
            .as_object()
            .unwrap()
            .keys()
            .cloned()
            .collect();
        assert_eq!(names, ["docs", "fold"]);
    }
}
