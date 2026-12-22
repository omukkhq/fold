use std::path::{Path, PathBuf};

use crate::agents::AgentName;
use crate::agents::roles::Role;
use crate::error::{FoldError, codes};
use crate::ids::{ProposalId, ReviewBatchId, TaskId, WorkspaceId};

/// Where the host-wide files live: `<data home>/fold/`. The data home is `XDG_DATA_HOME`, else `<home>/.local/share`. An empty or relative value counts as unset, as the XDG base directory rules require.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct HostPaths {
    fold_dir: PathBuf,
}

impl HostPaths {
    pub fn new(xdg_data_home: Option<&str>, home: Option<&str>) -> Result<Self, FoldError> {
        let data_home = match (absolute(xdg_data_home), absolute(home)) {
            (Some(data), _) => PathBuf::from(data),
            (None, Some(home)) => Path::new(home).join(".local").join("share"),
            (None, None) => {
                return Err(FoldError::new(
                    codes::INVALID_HOST_PATHS,
                    "neither XDG_DATA_HOME nor HOME is set to an absolute path",
                ));
            }
        };
        Ok(Self {
            fold_dir: data_home.join("fold"),
        })
    }

    pub fn registry_db(&self) -> PathBuf {
        self.fold_dir.join("registry.db")
    }

    /// The daemon's notice settings, which a project's removal from the registry deletes its part of.
    pub fn notify_dir(&self) -> PathBuf {
        self.fold_dir.join("notices")
    }

    /// The host's Claude accounts: their index and one token file each, mode 0600 in a folder of mode 0700, outside every project folder.
    pub fn accounts_dir(&self) -> PathBuf {
        self.fold_dir.join(ACCOUNTS_DIR)
    }
}

/// The folder of the host's accounts below fold's data folder.
pub const ACCOUNTS_DIR: &str = "accounts";

fn absolute(value: Option<&str>) -> Option<&str> {
    value.filter(|text| Path::new(text).is_absolute())
}

/// Where the files of one project live. Every method only joins names onto the root; nothing here touches the disk.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ProjectPaths {
    root: PathBuf,
}

impl ProjectPaths {
    pub fn new(root: impl Into<PathBuf>) -> Self {
        Self { root: root.into() }
    }

    pub fn root(&self) -> &Path {
        &self.root
    }

    pub fn fold_dir(&self) -> PathBuf {
        self.root.join(".fold")
    }

    pub fn db(&self) -> PathBuf {
        self.fold_dir().join("fold.db")
    }

    pub fn objects(&self) -> PathBuf {
        self.fold_dir().join("objects")
    }

    pub fn index(&self) -> PathBuf {
        self.fold_dir().join("index")
    }

    pub fn config(&self) -> PathBuf {
        self.fold_dir().join("config.toml")
    }

    /// The project's own Git repository: one commit per integration on the `[git]` branch, which the project folder has checked out, so the folder's files are main. Every reader and writer of the repository takes its place from here.
    pub fn git_dir(&self) -> PathBuf {
        self.root.join(".git")
    }

    /// The parent of every workspace and review checkout directory: [`WS_DIR`] below the root, inside fold's data folder, so the project's Git repository never sees a workspace.
    pub fn ws_dir(&self) -> PathBuf {
        self.root.join(WS_DIR)
    }

    /// A project's own prompt for a worker role, which replaces the one that ships with fold.
    pub fn role_prompt(&self, role: Role) -> PathBuf {
        self.fold_dir()
            .join("roles")
            .join(format!("{}.md", role.as_str()))
    }

    /// A project's own prompt for the main agent, which replaces the one that ships with fold.
    pub fn main_role_prompt(&self) -> PathBuf {
        self.fold_dir().join("roles").join("main.md")
    }

    /// Where `fld claude` writes the shipped main agent prompt that it passes to `claude`. It sits beside the session records, and its `.` keeps it apart from them, as no agent name holds one.
    pub fn main_prompt_file(&self) -> PathBuf {
        self.fold_dir().join("sessions").join("prompt.md")
    }

    /// The folder that holds one folder per worker agent.
    pub fn workers_dir(&self) -> PathBuf {
        self.fold_dir().join("workers")
    }

    /// The files fold writes for one worker agent's Claude Code process: its MCP configuration and its role prompt.
    pub fn worker_dir(&self, agent: &AgentName) -> PathBuf {
        self.workers_dir().join(agent.as_str())
    }

    /// The folder a supervised worker other than the main agent starts in and its shell returns to after each command, so a relative path of its commands without `..` never lands in the project folder; it lies inside the project folder, so a path with `..` can. It holds copies of the project's Claude Code files that a session reads from its folder; Claude Code names the worker's transcripts after it.
    pub fn worker_start_dir(&self, agent: &AgentName) -> PathBuf {
        self.worker_dir(agent).join(WORKER_START_DIR)
    }

    /// The last interactive Claude Code session of `agent`. A named native login records its account and registration key beside the id, so a resume cannot cross login folders.
    pub fn main_session(&self, agent: &AgentName) -> PathBuf {
        self.fold_dir().join("sessions").join(agent.as_str())
    }

    /// The session that `fld claude` last started or resumed as `agent`, with the fingerprint of the skill texts that session read (see [`crate::roles::session_fingerprint`]), so a resume by an fld with other skill text tells the session to load its skill again. Its `.` keeps it apart from the session records, as no agent name holds one.
    pub fn main_session_fingerprint(&self, agent: &AgentName) -> PathBuf {
        self.fold_dir()
            .join("sessions")
            .join(format!("{}.fingerprint", agent.as_str()))
    }

    /// The MCP servers of the project that Claude Code reads.
    pub fn mcp_json(&self) -> PathBuf {
        self.root.join(".mcp.json")
    }

    /// The stat index of one workspace. It is named by the public id, which never repeats, rather than by the directory.
    pub fn workspace_index(&self, workspace: WorkspaceId) -> PathBuf {
        self.index().join(format!("{workspace}.idx"))
    }

    /// fold's own directory where the integration checks of a project run: a copy of main, or of the merge an integration is about to publish, which keeps the files the checks' setup installs between runs. It is no workspace: no agent works in it.
    pub fn checks_dir(&self) -> PathBuf {
        self.root.join(CHECKS_DIR).join("main")
    }

    /// The stat index of [`ProjectPaths::checks_dir`].
    pub fn checks_index(&self) -> PathBuf {
        self.index().join("checks.idx")
    }

    /// The stat index of the project folder, which tells the folder's unchanged files from those a human changed without reading them all.
    pub fn folder_index(&self) -> PathBuf {
        self.index().join("folder.idx")
    }
}

/// The environment variable that names the agent of a fold Claude Code session: `fld claude` sets it for the main agent, the worker supervisor for each worker, and `fld mcp` and `fld hook` read it.
pub const AGENT_ENV: &str = "FOLD_AGENT";

/// The environment variable that names the daemon's socket for `fld mcp`, `fld hook` and an omp worker's adapter: `fld claude --socket` sets it for its session, and the daemon sets it for every worker to the socket it serves, so a worker reaches the daemon that started it and never one on the default path.
pub const SOCKET_ENV: &str = "FOLD_SOCKET";

/// The environment variable that the daemon sets to `1` for every process it starts: each worker, the supervised main and each check command, and so every command they run. An `fld` that finds it never starts a daemon: the daemon that started it has ended, and a daemon started from there would outlive the worker or the check that started it, with that process's identity. Only a person's own `fld` starts one.
pub const DAEMON_CHILD_ENV: &str = "FOLD_DAEMON_CHILD";

/// The environment variable that names the start folder of a supervised worker whose shell fold confines (see [`ProjectPaths::worker_start_dir`]); `fld hook` refuses that worker's shell commands that would run in the project folder outside a workspace.
pub const START_DIR_ENV: &str = "FOLD_START_DIR";

/// The name of [`ProjectPaths::worker_start_dir`] inside the worker's folder.
pub const WORKER_START_DIR: &str = "start";

/// The tools whose calls run a shell command in the session's working directory, which the `PreToolUse` hook of a confined worker sees.
pub const SHELL_TOOLS: &str = "Bash|Monitor";

/// The environment variable that makes Claude Code's shell go back to the session's folder after each command, so a `cd` never carries over to the next command.
pub const MAINTAIN_DIR_ENV: &str = "CLAUDE_BASH_MAINTAIN_PROJECT_WORKING_DIR";

/// The environment variable that lists the tags a session's agent registers with; `fld claude` sets `main` in it.
pub const AGENT_TAGS_ENV: &str = "FOLD_AGENT_TAGS";

/// The key of the servers object in an MCP configuration such as `.mcp.json`.
pub const MCP_SERVERS_KEY: &str = "mcpServers";

/// The key of fold's own server below `mcpServers`, in the user's Claude Code configuration, in a worker's MCP configuration and in a role's `mcp` list.
pub const MCP_SERVER_NAME: &str = "fold";

/// The `fld` subcommand that fold's MCP server entry runs: the stdio adapter to the daemon.
pub const MCP_COMMAND: &str = "mcp";

/// The `permissions.allow` entry that allows every fold MCP tool; `mcp__fold__*` does the same.
pub const ALLOW_FOLD_TOOLS: &str = "mcp__fold";

/// The Claude Code hook events and the fold command each one runs. A session that runs fold's commands from two settings sources, such as a worker's `--settings` file and the user's own settings, runs each once, because Claude Code runs identical hook commands once.
pub const HOOKS: [(&str, &str); 3] = [
    ("SessionStart", "fld hook session-start"),
    ("Stop", "fld hook stop"),
    ("PreToolUse", PRE_TOOL_USE_COMMAND),
];

/// The tools whose calls the `PreToolUse` hook sees: those that change a file named by its path.
pub const FILE_TOOLS: &str = "Edit|Write|MultiEdit|NotebookEdit";

/// The hook group of one event in [`HOOKS`] as Claude Code settings hold it.
pub fn hook_group(event: &str, command: &str) -> serde_json::Value {
    let hooks = serde_json::json!([{"type": "command", "command": command}]);
    match event {
        "PreToolUse" => serde_json::json!({"matcher": FILE_TOOLS, "hooks": hooks}),
        _ => serde_json::json!({"hooks": hooks}),
    }
}

/// The Claude Code settings a fold session needs: the fold tools allowed and fold's hooks. fold passes them with `--settings` to the sessions it starts, so they never depend on the user's own settings.
pub fn session_settings() -> serde_json::Value {
    let mut hooks = serde_json::Map::new();
    for (event, command) in HOOKS {
        hooks.insert(
            event.to_owned(),
            serde_json::json!([hook_group(event, command)]),
        );
    }
    serde_json::json!({
        "permissions": {"allow": [ALLOW_FOLD_TOOLS]},
        "hooks": hooks,
    })
}

/// [`session_settings`] with the hook of a confined worker's shell tools as well, which only the workers fold starts outside the project folder get: the user's own settings and `fld claude` run no hook on a shell command.
pub fn worker_settings() -> serde_json::Value {
    let mut settings = session_settings();
    if let Some(groups) = settings["hooks"]["PreToolUse"].as_array_mut() {
        groups.push(serde_json::json!({
            "matcher": SHELL_TOOLS,
            "hooks": [{"type": "command", "command": PRE_TOOL_USE_COMMAND}],
        }));
    }
    settings
}

/// The command of the `PreToolUse` entry of [`HOOKS`].
const PRE_TOOL_USE_COMMAND: &str = "fld hook pre-tool-use";

/// The folder of the project's Claude Code skills, relative to the project root.
pub const SKILLS_DIR: &str = ".claude/skills";

/// Claude Code's settings of one person on one machine, which no revision needs.
pub const LOCAL_SETTINGS_FILE: &str = ".claude/settings.local.json";

/// The name of the skill a session opened by hand loads, which indexes the skill of each role.
pub const INDEX_SKILL: &str = "fold";

/// The folders of [`SKILLS_DIR`] that fold writes whole and refreshes after each upgrade: the [`INDEX_SKILL`], then the skill of each role. Every session reads them in the project root, and a worker other than the main agent from the copy in its start folder, so main never needs them.
pub fn fold_skills() -> impl Iterator<Item = &'static str> {
    std::iter::once(INDEX_SKILL).chain(Role::ALL.iter().map(|role| role.skill()))
}

/// Whether `name` is one of [`fold_skills`].
pub fn is_fold_skill(name: &str) -> bool {
    fold_skills().any(|skill| skill == name)
}

/// Whether the tree path `path` lies below one of [`fold_skills`] in [`SKILLS_DIR`].
pub fn is_fold_skill_file(path: &[u8]) -> bool {
    let Some(rest) = path
        .strip_prefix(SKILLS_DIR.as_bytes())
        .and_then(|rest| rest.strip_prefix(b"/"))
    else {
        return false;
    };
    rest.iter()
        .position(|&byte| byte == b'/')
        .and_then(|slash| std::str::from_utf8(&rest[..slash]).ok())
        .is_some_and(is_fold_skill)
}

/// The parent of every workspace directory relative to the project root.
pub const WS_DIR: &str = ".fold/ws";

/// The file, relative to the project root, that tells a new main session what happened after the newest hand-off note of the main session before it.
pub const MAIN_SINCE_NOTE_FILE: &str = ".fold/main-since-note.md";

/// The parent of fold's own check directory relative to the project root.
pub const CHECKS_DIR: &str = ".fold/checks";

/// The directory of a task workspace relative to the project root, as `workspaces.path` stores it. `earlier` counts the task workspaces the task had before this one: none gives `.fold/ws/t-12`, one gives `.fold/ws/t-12-2`. The name carries no worker, so it never changes when the workspace changes hands.
pub fn task_workspace_path(task: TaskId, earlier: u32) -> String {
    let name = task.to_string().to_ascii_lowercase();
    match earlier {
        0 => format!("{WS_DIR}/{name}"),
        _ => format!("{WS_DIR}/{name}-{}", u64::from(earlier) + 1),
    }
}

/// The directory of the main workspace relative to the project root. `earlier` counts the main workspaces the project had before this one: none gives `.fold/ws/main`, one gives `.fold/ws/main-2`. A task id is `t-<n>` and a review checkout `review-…`, so the name never meets theirs.
pub fn main_workspace_path(earlier: u32) -> String {
    match earlier {
        0 => format!("{WS_DIR}/main"),
        _ => format!("{WS_DIR}/main-{}", u64::from(earlier) + 1),
    }
}

/// The directory of a review checkout relative to the project root. `earlier` counts the review checkouts the proposal had before this one: none gives `.fold/ws/review-p-4`, one gives `.fold/ws/review-p-4-2`. Like a task workspace's name it carries no worker and no version, so it never changes when the checkout changes hands.
pub fn review_checkout_path(proposal: ProposalId, earlier: u32) -> String {
    let name = proposal.to_string().to_ascii_lowercase();
    match earlier {
        0 => format!("{WS_DIR}/review-{name}"),
        _ => format!("{WS_DIR}/review-{name}-{}", u64::from(earlier) + 1),
    }
}

/// The directory of a review batch's checkout, relative to the project root: `.fold/ws/review-rb-3`, then `.fold/ws/review-rb-3-2` when `earlier` checkouts of the batch exist, by the naming rule of a proposal's checkout.
pub fn review_batch_checkout_path(batch: ReviewBatchId, earlier: u32) -> String {
    let name = batch.to_string();
    match earlier {
        0 => format!("{WS_DIR}/review-{name}"),
        _ => format!("{WS_DIR}/review-{name}-{}", u64::from(earlier) + 1),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn fold_writes_the_index_skill_and_the_skill_of_each_role() {
        assert!(is_fold_skill("fold"));
        assert!(is_fold_skill("fold-main"));
        assert!(is_fold_skill("fold-task-worker"));
        for name in ["fold-custom", "fold-", "folder", "deploy", ""] {
            assert!(!is_fold_skill(name), "{name}");
        }
        assert_eq!(fold_skills().count(), Role::ALL.len() + 1);
    }

    #[test]
    fn a_fold_skill_file_lies_below_one_of_folds_skill_folders() {
        for path in [
            ".claude/skills/fold/SKILL.md",
            ".claude/skills/fold/deep/notes.md",
            ".claude/skills/fold-reviewer/SKILL.md",
        ] {
            assert!(is_fold_skill_file(path.as_bytes()), "{path}");
        }
        for path in [
            ".claude/skills/fold",
            ".claude/skills/fold-custom/SKILL.md",
            ".claude/skills/deploy/SKILL.md",
            ".claude/skillsfold/SKILL.md",
            "src/.claude/skills/fold/SKILL.md",
            ".claude/settings.local.json",
        ] {
            assert!(!is_fold_skill_file(path.as_bytes()), "{path}");
        }
    }

    #[test]
    fn the_session_settings_allow_the_fold_tools_and_run_each_hook_once() {
        let settings = session_settings();
        assert_eq!(
            settings["permissions"]["allow"],
            serde_json::json!(["mcp__fold"])
        );
        for (event, command) in HOOKS {
            let groups = settings["hooks"][event].as_array().unwrap();
            assert_eq!(groups.len(), 1);
            assert_eq!(groups[0]["hooks"][0]["command"], command);
        }
        assert_eq!(settings["hooks"]["PreToolUse"][0]["matcher"], FILE_TOOLS);
        assert!(settings["hooks"]["Stop"][0].get("matcher").is_none());
    }

    #[test]
    fn a_confined_worker_also_hooks_its_shell_tools() {
        let settings = worker_settings();
        let groups = settings["hooks"]["PreToolUse"].as_array().unwrap();
        assert_eq!(groups.len(), 2);
        assert_eq!(groups[0]["matcher"], FILE_TOOLS);
        assert_eq!(groups[1]["matcher"], SHELL_TOOLS);
        assert_eq!(groups[1]["hooks"][0]["command"], "fld hook pre-tool-use");
        assert_eq!(
            settings["hooks"]["Stop"],
            session_settings()["hooks"]["Stop"]
        );
        let paths = ProjectPaths::new("/app");
        let agent = AgentName::parse("web-worker").unwrap();
        assert_eq!(
            paths.worker_start_dir(&agent),
            Path::new("/app/.fold/workers/web-worker/start")
        );
    }

    #[test]
    fn host_paths_fall_back_to_home() {
        let xdg = HostPaths::new(Some("/data"), Some("/home/ana")).unwrap();
        assert_eq!(xdg.registry_db(), Path::new("/data/fold/registry.db"));
        let home = HostPaths::new(None, Some("/home/ana")).unwrap();
        assert_eq!(
            home.registry_db(),
            Path::new("/home/ana/.local/share/fold/registry.db")
        );
        let empty = HostPaths::new(Some(""), Some("/home/ana")).unwrap();
        assert_eq!(empty, home);
        let error = HostPaths::new(None, None).unwrap_err();
        assert_eq!(error.code(), "invalid_host_paths");
        assert!(HostPaths::new(Some(""), Some("")).is_err());
        let relative = HostPaths::new(Some("data"), Some("/home/ana")).unwrap();
        assert_eq!(relative, home);
        assert!(HostPaths::new(None, Some("home/ana")).is_err());
    }

    #[test]
    fn every_path_hangs_off_the_root() {
        let paths = ProjectPaths::new("/srv/demo");
        assert_eq!(paths.root(), Path::new("/srv/demo"));
        assert_eq!(paths.fold_dir(), Path::new("/srv/demo/.fold"));
        assert_eq!(paths.db(), Path::new("/srv/demo/.fold/fold.db"));
        assert_eq!(paths.objects(), Path::new("/srv/demo/.fold/objects"));
        assert_eq!(paths.index(), Path::new("/srv/demo/.fold/index"));
        assert_eq!(paths.config(), Path::new("/srv/demo/.fold/config.toml"));
        assert_eq!(paths.git_dir(), Path::new("/srv/demo/.git"));
        assert_eq!(paths.ws_dir(), Path::new("/srv/demo/.fold/ws"));
        assert_eq!(
            paths.role_prompt(Role::TaskWorker),
            Path::new("/srv/demo/.fold/roles/task_worker.md")
        );
        assert_eq!(
            paths.main_role_prompt(),
            Path::new("/srv/demo/.fold/roles/main.md")
        );
        assert_eq!(
            paths.main_prompt_file(),
            Path::new("/srv/demo/.fold/sessions/prompt.md")
        );
        assert_eq!(
            paths.worker_dir(&AgentName::parse("web-lead").unwrap()),
            Path::new("/srv/demo/.fold/workers/web-lead")
        );
        assert_eq!(paths.mcp_json(), Path::new("/srv/demo/.mcp.json"));
        assert_eq!(
            paths.main_session(&AgentName::parse("main").unwrap()),
            Path::new("/srv/demo/.fold/sessions/main")
        );
        assert_eq!(
            paths.main_session_fingerprint(&AgentName::parse("main").unwrap()),
            Path::new("/srv/demo/.fold/sessions/main.fingerprint")
        );
        let workspace = WorkspaceId::from_number(9).unwrap();
        assert_eq!(
            paths.workspace_index(workspace),
            Path::new("/srv/demo/.fold/index/ws-9.idx")
        );
    }

    #[test]
    fn task_workspace_paths_count_the_earlier_workspaces() {
        let task = TaskId::from_number(12).unwrap();
        assert_eq!(task_workspace_path(task, 0), ".fold/ws/t-12");
        assert_eq!(task_workspace_path(task, 1), ".fold/ws/t-12-2");
        assert_eq!(task_workspace_path(task, 2), ".fold/ws/t-12-3");
        assert_eq!(
            task_workspace_path(task, u32::MAX),
            format!(".fold/ws/t-12-{}", u64::from(u32::MAX) + 1)
        );
    }

    #[test]
    fn main_workspace_paths_count_the_earlier_workspaces() {
        assert_eq!(main_workspace_path(0), ".fold/ws/main");
        assert_eq!(main_workspace_path(1), ".fold/ws/main-2");
        assert_eq!(
            main_workspace_path(u32::MAX),
            format!(".fold/ws/main-{}", u64::from(u32::MAX) + 1)
        );
    }

    #[test]
    fn review_batch_checkout_paths_count_the_earlier_checkouts() {
        let batch = ReviewBatchId::from_number(3).unwrap();
        assert_eq!(review_batch_checkout_path(batch, 0), ".fold/ws/review-rb-3");
        assert_eq!(
            review_batch_checkout_path(batch, 1),
            ".fold/ws/review-rb-3-2"
        );
    }

    #[test]
    fn review_checkout_paths_count_the_earlier_checkouts() {
        let proposal = ProposalId::from_number(4).unwrap();
        assert_eq!(review_checkout_path(proposal, 0), ".fold/ws/review-p-4");
        assert_eq!(review_checkout_path(proposal, 1), ".fold/ws/review-p-4-2");
        assert_eq!(review_checkout_path(proposal, 2), ".fold/ws/review-p-4-3");
        assert_eq!(
            review_checkout_path(proposal, u32::MAX),
            format!(".fold/ws/review-p-4-{}", u64::from(u32::MAX) + 1)
        );
    }
}
