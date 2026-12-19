use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet, VecDeque};
use std::ffi::OsString;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use fold_core::ProposalId;
use fold_core::accounts::{AccountName, AccountStamp};
use fold_core::config::Runtime;
use fold_core::roles::session_fingerprint;
use fold_core::transcript::claude_config_dir;
use fold_core::{AgentName, Clock, ProjectPaths, Role};
use fold_store::Store;
use fold_store::agents::WorkerProcessRow;
use fold_store::agents::routes::Route;
use tokio::sync::mpsc;
use tokio::task::JoinHandle;

use super::WorkerStreams;
use crate::push::{PushTargets, Receipt, StdinSink};
use crate::services::agents::accounts;
use crate::services::agents::claude::{
    ADVISOR_OFF_ENV, ClaudeVersion, LOCATION_ENV, PermissionDecision, env_value, transcript_path,
};
use crate::services::events::EventBus;
use crate::services::projects::ToolWindows;
use crate::support::lock;
use questions::Waiter;
use watch::watch_done;

mod account;
mod asking;
mod claude;
mod conflict;
mod dormant;
mod experiment;
mod fresh;
mod gate;
mod goal_pause;
mod groups;
mod launch;
mod lines;
mod logins;
pub use logins::LoginsApplied;
mod main;
mod message;
mod omp;
mod own_work;
mod permission_waits;
mod project_claude;
mod questions;
mod refresh;
mod restart;
mod resume;
mod send_back;
mod stderr;
mod stop;
mod stops;
mod waits;
mod watch;

pub use goal_pause::GOAL_PAUSE_TURN;
pub use groups::ResumeGroups;
pub use restart::{MCP_RETRY_TURN, OWN_WORK_AGAIN, PAUSE_TURN, RESTART_TURN, UNREAD_AFTER_RESTART};
pub(super) use resume::Asker;
pub use stop::Park;

/// The folder below a project's `.fold/` that, in a build for development, makes every worker of the project run fld's scripted stand-in for Claude Code instead of `claude`. It holds one script per agent, `<agent>.json`; the development seed writes it.
#[cfg(feature = "dev-launcher")]
pub const DEV_STUB_DIR: &str = "dev-stub";

/// The fld subcommand of the stand-in, put before Claude Code's own arguments.
#[cfg(feature = "dev-launcher")]
pub const DEV_STUB_COMMAND: [&str; 2] = ["dev", "stub"];
pub(super) use resume::StartWatch;

/// The programs a worker process runs. The daemon reads no environment variable, so a test points `claude` at a stand-in here.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Launcher {
    /// Claude Code: the absolute path that `fld serve` found on the `PATH` of the workers' environment, else `claude`, looked up on `PATH`.
    pub claude: PathBuf,
    /// The fld binary that the worker's MCP configuration starts with the argument `mcp`; `None` is the running daemon's own binary, which [`Launcher::with_own_binary`] reads once at the daemon's start.
    pub fold: Option<PathBuf>,
    /// Extra environment for every worker process.
    pub env: Vec<(String, String)>,
    /// The fingerprint of what a session of each role reads from the fld which runs the daemon (see [`fold_core::roles::session_fingerprint`]): the skill texts, given by the caller because the skills ship only in the binary that writes the skill files, and, after [`Launcher::with_tools`], the role's prompt and the tool schemas too. A worker records it with its session. A resume under another one tells a task worker or a reviewer to load its role skill again, and asks an area lead or the review lead to hand off into a fresh session. A role without one is never told.
    pub fingerprints: BTreeMap<Role, String>,
    /// A hash of each MCP tool's schemas by tool name, as the running binary serves them; see [`Launcher::with_tools`].
    pub tools: BTreeMap<String, String>,
    /// The host folder for named Claude logins and tokens. Without it a worker cannot start with a named account.
    pub accounts: Option<PathBuf>,
    /// The `nice` increment over the daemon's priority that every worker process starts with; the daemon's start sets it from the host's [`crate::services::reviews::checks::CheckSettings::nice`].
    pub nice: u8,
    /// The version of `claude`, read once by [`Launcher::with_claude_version`]; `None` when nobody read it or it could not be read, so the workers run without an advisor (see [`crate::services::agents::claude::advisor_supported`]).
    pub claude_version: Option<ClaudeVersion>,
}

impl Default for Launcher {
    fn default() -> Self {
        Self {
            claude: PathBuf::from("claude"),
            fold: None,
            env: Vec::new(),
            fingerprints: BTreeMap::new(),
            tools: BTreeMap::new(),
            accounts: None,
            nice: crate::services::reviews::checks::DEFAULT_NICE,
            claude_version: None,
        }
    }
}

impl Launcher {
    /// The launcher with the version of its `claude`, read once at the daemon's start, so no worker start runs `claude --version`. A `claude` that is missing, does not start or prints no version fold can read leaves no version and logs a warning; the daemon starts all the same and its workers run without an advisor.
    #[must_use]
    pub async fn with_claude_version(mut self) -> Self {
        self.claude_version = crate::services::agents::claude::installed_version(&self).await;
        if self.claude_version.is_none() {
            tracing::warn!(
                "could not read the version of claude, so workers run without an advisor"
            );
        }
        self
    }

    /// The launcher with `fold` set to the daemon's own binary when it names none. The path is read once, at the daemon's start: an installer that replaces fld while the daemon runs leaves the running binary's link as `<path> (deleted)`, and the path without that suffix names the newly installed fld.
    #[must_use]
    pub fn with_own_binary(mut self) -> Self {
        if self.fold.is_none() {
            self.fold = own_binary();
        }
        self
    }

    /// The launcher with the tool schema hashes `tools` of the running binary, and each role's fingerprint widened from the skill texts to the skill texts, the role's prompt that ships with fold and the tool schemas. Computed once, at the daemon's start, so an upgrade that changes any of them changes the fingerprint.
    #[must_use]
    pub fn with_tools(mut self, tools: BTreeMap<String, String>) -> Self {
        let schemas: String = tools
            .iter()
            .map(|(name, hash)| format!("{name} {hash}\n"))
            .collect();
        for (role, fingerprint) in &mut self.fingerprints {
            *fingerprint = session_fingerprint(&[fingerprint, role.prompt(), &schemas]);
        }
        self.tools = tools;
        self
    }

    /// The launcher with the variables of [`LOCATION_ENV`] that `var` sets and its own environment leaves out. A worker inherits them from the daemon anyway, with the same values; the launcher holds them so that the daemon, which reads no environment variable, knows where its workers' Claude Code keeps their transcripts. A value that is not UTF-8 is left out.
    #[must_use]
    pub fn with_claude_location(self, var: impl Fn(&str) -> Option<OsString>) -> Self {
        self.inherit(&LOCATION_ENV, var)
    }

    /// The launcher with [`ADVISOR_OFF_ENV`] when `var` sets it and its own environment leaves it out, so that a launch knows that the daemon's own environment turns its workers' advisor off and records no advisor for them. A value that is not UTF-8 is left out.
    #[must_use]
    pub fn with_advisor_switch(self, var: impl Fn(&str) -> Option<OsString>) -> Self {
        self.inherit(&[ADVISOR_OFF_ENV], var)
    }

    fn inherit(mut self, names: &[&str], var: impl Fn(&str) -> Option<OsString>) -> Self {
        for name in names {
            if self.env.iter().any(|(key, _)| key == name) {
                continue;
            }
            if let Some(value) = var(name).and_then(|value| value.into_string().ok()) {
                self.env.push(((*name).to_owned(), value));
            }
        }
        self
    }
}

/// The path of the running binary, without the suffix Linux gives the link of a binary whose file was replaced. Blocking.
pub(super) fn own_binary() -> Option<PathBuf> {
    std::env::current_exe().ok().map(installed_path)
}

/// `path` without a trailing ` (deleted)`, the suffix of the link to a running binary whose file was removed or replaced. A file whose name really ends that way keeps it. Blocking.
fn installed_path(path: PathBuf) -> PathBuf {
    use std::os::unix::ffi::OsStrExt;
    const DELETED: &[u8] = b" (deleted)";
    if path.is_file() {
        return path;
    }
    match path.as_os_str().as_bytes().strip_suffix(DELETED) {
        Some(kept) => PathBuf::from(std::ffi::OsStr::from_bytes(kept)),
        None => path,
    }
}

/// How long each step of a stop waits for the process to exit: after the interrupt and the closed stdin, after SIGINT, and after SIGTERM, before SIGKILL. The deadlines are read from the project's clock.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct StopTimeouts {
    pub interrupt: Duration,
    pub sigint: Duration,
    pub sigterm: Duration,
}

impl Default for StopTimeouts {
    fn default() -> Self {
        Self {
            interrupt: Duration::from_secs(10),
            sigint: Duration::from_secs(5),
            sigterm: Duration::from_secs(5),
        }
    }
}

/// A control never opens a turn, consumes an update note or waits for an account switch.
enum Control {
    Initialize(String),
    Interrupt(String),
    Unsupported(String),
    Permission {
        request_id: String,
        decision: PermissionDecision,
    },
}

enum Input {
    Control(Control),
    Turn(String),
    /// A push notice as a user turn, with the receipt of the messages it gives in full that the end of its turn reports. Unlike a turn fold owes, it waits while the worker's newest turn stopped (see [`Supervisor::holds_for_stop`]).
    Notice(String, Option<Receipt>),
    Close,
}

/// A turn held for an account switch or a stopped turn, with the receipt of its notice.
type HeldTurn = (String, Option<Receipt>);

/// The stdin target of a running process: each notice goes into its input as a user turn, with its receipt.
fn stdin_sink(input: mpsc::UnboundedSender<Input>) -> StdinSink {
    Arc::new(move |text: &str, receipt: Option<Receipt>| {
        input.send(Input::Notice(text.to_owned(), receipt)).is_ok()
    })
}

#[derive(Clone)]
struct Running {
    generation: u64,
    runtime: Runtime,
    review: Option<Arc<Mutex<omp::ReviewPin>>>,
    input: mpsc::UnboundedSender<Input>,
    exited: tokio::sync::watch::Receiver<bool>,
    pid: Option<u32>,
    /// Set when the daemon stops or a lead is refreshed: the process ends but the row keeps its state, so a restarted daemon resumes the worker and a refresh starts it in a new session. Also set when a worker's fold MCP server did not connect, just before its row ends `failed`, so the rest of its process changes no row and a resume waits for its exit.
    detached: Arc<AtomicBool>,
    /// Set once the process is reaped, after which its pid may belong to another process and is never signalled.
    reaped: Arc<AtomicBool>,
    /// The user turns written to the process's stdin that no result has ended yet. Claude Code queues a turn written during another one, and a worker whose next turn waits in that queue has not answered it.
    open_turns: Arc<AtomicU64>,
    /// The account the process started with, `None` for Claude Code's own login. A process that needs another account switches when it is idle.
    account: Option<AccountStamp>,
    /// The launch's resolved model, whose provider the account belongs to.
    model: Option<String>,
    /// Set by a plain stop that ended the park of the stopping row, so the `worker.stopped` of the exit says so.
    park_ended: Arc<AtomicBool>,
}

enum TranscriptHome {
    /// Without a launch record only an existing transcript establishes a location.
    Legacy,
    Shared,
    Native {
        name: AccountName,
        key: String,
    },
}

/// The worker processes of one project, in memory, with the task that stops a short-lived worker once its work is done. Every process is spawned with `kill_on_drop`, so none outlives the handle.
#[derive(Clone)]
pub struct Supervisor {
    inner: Arc<Inner>,
}

impl std::fmt::Debug for Supervisor {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Supervisor").finish_non_exhaustive()
    }
}

struct Inner {
    store: Store,
    bus: EventBus,
    clock: Arc<dyn Clock>,
    paths: ProjectPaths,
    push: PushTargets,
    launcher: Mutex<Launcher>,
    timeouts: Mutex<StopTimeouts>,
    running: Mutex<HashMap<AgentName, Running>>,
    generation: AtomicU64,
    requests: AtomicU64,
    watch: Mutex<Option<JoinHandle<()>>>,
    /// The workers whose new session is under way, from a lead's hand-off refresh or a restart that a human or the main agent asked for, so two requests start one session.
    refreshing: Mutex<HashSet<AgentName>>,
    /// Held while a task worker is resumed, so two events that resume the same task worker start it once.
    resuming: tokio::sync::Mutex<()>,
    /// The live `can_use_tool` requests that wait for each open question, by the question's row id.
    pending: Mutex<HashMap<i64, Vec<Waiter>>>,
    /// The answered questions whose request ended with its process, by agent: each answers the resumed worker's first repeat of the same call once.
    replays: Mutex<HashMap<AgentName, Vec<i64>>>,
    /// The host registry, whose humans receive a worker's `AskUserQuestion` call as a question message.
    registry: Mutex<Option<Store>>,
    /// The workers whose session was gone and whose fresh start a pause refused, with the starter's instructions; the resume of the pause starts each fresh.
    held_lost: Mutex<HashMap<AgentName, Option<String>>>,
    /// The own work that the latest `--resume` start of each worker added to its turn and marked served. When that session turns out to be gone, the start of the new session tells it again, because the new session never read the turn; once the session runs its turn, the entry is dropped.
    resumed_own_work: Mutex<HashMap<AgentName, own_work::OwnWork>>,
    /// The session of each worker whose first turn carried its assignment summary, until the session-start hook of that session runs, which then leaves the summary out.
    summarized: Mutex<HashMap<AgentName, String>>,
    /// Set when the daemon started while the project was paused, so the resume of the pause resumes the workers that could not reach fold, as the daemon start would have.
    unreachable_owed: AtomicBool,
    /// The workers that fold started again to answer a message, which stop once they have answered.
    answering: Mutex<HashSet<AgentName>>,
    /// The workers whose work was done when fold looked, but that kept their place for a check run, an ask or a permission question of their own, or for a turn waiting in their stdin; a task worker among them stops once its turn ends or that wait ends with its work still done.
    kept_waiting: Mutex<HashSet<AgentName>>,
    /// The workers whose start for a message is under way, so two events start one.
    message_starts: Mutex<HashSet<AgentName>>,
    /// Who runs the main agent now: the interactive main sessions and a start of the supervised main.
    main_gate: Mutex<main::MainGate>,
    /// While a start of the supervised main is under way, the starts that came meanwhile.
    main_waking: Mutex<Option<main::MainWaking>>,
    /// Wakes the project's removal of closed workspace directories, which follows only stored events: the supervised main's turn ends with none, and its closed workspaces become due once it is idle.
    cleanup_due: Mutex<Option<Arc<tokio::sync::Notify>>>,
    /// Told the agent of each worker whose turn ended, so the review service applies the pending review fixes of that author.
    turn_ends: Mutex<Option<tokio::sync::mpsc::UnboundedSender<AgentName>>>,
    /// The workers' tool calls that can write files, which place a change of the project folder in a worker's call.
    tool_windows: Arc<ToolWindows>,
    /// What each running process wrote last and which of its calls are open, for the stall rule.
    streams: Arc<WorkerStreams>,
    /// The workers that continue in their own session with another account, whose notices wait for the new process meanwhile.
    switching: Mutex<HashSet<AgentName>>,
    /// The turns that came for idle processes that run with another account than the project's, by worker, each with the receipt of its notice, which the switch gives the new process, or the old one when no switch happens.
    switch_turns: Mutex<HashMap<AgentName, Vec<HeldTurn>>>,
    /// The notices that came for workers whose newest turn stopped at a spend limit or a full context, by worker, each with the receipt of its notice, which a person's continue or restart or the next turn that ends well gives the worker.
    stop_turns: Mutex<HashMap<AgentName, Vec<HeldTurn>>>,
    /// The turns that reached an omp reviewer's process while fold finished it (see [`Supervisor::spawn_stop`]).
    finishing_turns: Mutex<omp::FinishingTurns>,
    /// The turns fold owes workers whose last turn ended for a cause outside them.
    owed: Mutex<waits::OwedTurns>,
    /// The context window of each model, as the last result that named it reported it. A wait inside a turn has no result of its own to size the context by.
    windows: Mutex<HashMap<String, u64>>,
    /// The groups in which a daemon start runs the project's workers again, shared with every project of the daemon.
    groups: Mutex<ResumeGroups>,
    /// The finished workers whose stop waits for their turn to end; a `wait_for_events` of one of them returns at once.
    finishing: tokio::sync::watch::Sender<BTreeSet<AgentName>>,
    /// The conflicts, by proposal and version, that fold gives their reviewer now, so a second event that gives the same one while the first waits for the reviewer's stop leaves it to the first.
    /// A pass that finds a key taken leaves `Some(ended_only)` there, so the holder gives again before it frees the key.
    giving_conflicts: Mutex<HashMap<(fold_core::ProposalId, u32), Option<bool>>>,
    /// The leads that a daemon start left without a process because no work waited for them; their rows stay `idle`, and the first work that comes runs them.
    dormant: Mutex<HashSet<AgentName>>,
}

impl Drop for Inner {
    fn drop(&mut self) {
        if let Some(task) = lock(&self.watch).take() {
            task.abort();
        }
    }
}

/// What a row id and its agent are, for the tasks of one process.
#[derive(Clone)]
struct Process {
    id: i64,
    runtime: Runtime,
    /// The launch's resolved model. An omp process that reports another one never registers.
    model: Option<String>,
    review: Option<Arc<Mutex<omp::ReviewPin>>>,
    agent: AgentName,
    generation: u64,
    /// The process id that the row records while this process runs.
    pid: Option<u32>,
    /// The process runs with `--resume`.
    resumed: bool,
    /// Whether the process's session went on (`true`) or was not found (`false`); `None` until its first output tells.
    session: Arc<tokio::sync::watch::Sender<Option<bool>>>,
    /// The worker row's Claude Code session id.
    session_id: String,
    /// Native provider diagnostics can contain the private profile path or its registration key.
    native: bool,
    lost_after_ready: tokio::sync::watch::Sender<bool>,
    stderr: stderr::StderrTail,
    /// Shared with [`Running::open_turns`].
    open_turns: Arc<AtomicU64>,
    /// One entry for each user turn written to stdin that no result has ended yet, in the order of the writes: the receipt of a push notice's turn, `None` for any other turn. Claude Code ends its queued turns in that order.
    receipts: Arc<Mutex<VecDeque<Option<Receipt>>>>,
    /// Shared with [`Running::park_ended`].
    park_ended: Arc<AtomicBool>,
    /// The worker runs in its own start folder, apart from the project folder, so its tool calls place the project folder's changes (see [`ToolWindows`]); `false` for the supervised main, which works in the project folder.
    confined: bool,
}

impl Supervisor {
    /// Starts the task that watches the bus for finished work. It must run inside a tokio runtime.
    pub fn new(
        store: Store,
        bus: EventBus,
        clock: Arc<dyn Clock>,
        paths: ProjectPaths,
        push: PushTargets,
        launcher: Launcher,
    ) -> Self {
        let supervisor = Self {
            inner: Arc::new(Inner {
                store,
                bus,
                clock,
                paths,
                push,
                launcher: Mutex::new(launcher),
                timeouts: Mutex::new(StopTimeouts::default()),
                running: Mutex::new(HashMap::new()),
                generation: AtomicU64::new(0),
                requests: AtomicU64::new(0),
                watch: Mutex::new(None),
                refreshing: Mutex::new(HashSet::new()),
                resuming: tokio::sync::Mutex::new(()),
                pending: Mutex::new(HashMap::new()),
                replays: Mutex::new(HashMap::new()),
                registry: Mutex::new(None),
                held_lost: Mutex::new(HashMap::new()),
                resumed_own_work: Mutex::new(HashMap::new()),
                summarized: Mutex::new(HashMap::new()),
                unreachable_owed: AtomicBool::new(false),
                answering: Mutex::new(HashSet::new()),
                kept_waiting: Mutex::new(HashSet::new()),
                message_starts: Mutex::new(HashSet::new()),
                main_gate: Mutex::new(main::MainGate::default()),
                main_waking: Mutex::new(None),
                cleanup_due: Mutex::new(None),
                turn_ends: Mutex::new(None),
                tool_windows: Arc::default(),
                streams: Arc::default(),
                switching: Mutex::new(HashSet::new()),
                switch_turns: Mutex::default(),
                stop_turns: Mutex::default(),
                finishing_turns: Mutex::default(),
                owed: Mutex::default(),
                windows: Mutex::default(),
                groups: Mutex::default(),
                finishing: tokio::sync::watch::Sender::new(BTreeSet::new()),
                giving_conflicts: Mutex::default(),
                dormant: Mutex::default(),
            }),
        };
        let receiver = supervisor.inner.bus.subscribe();
        let task = tokio::spawn(watch_done(Arc::downgrade(&supervisor.inner), receiver));
        *lock(&supervisor.inner.watch) = Some(task);
        supervisor
    }

    /// The fingerprint of the skill texts the installed fld writes for a session of `role`; see [`Launcher::fingerprints`].
    pub fn fingerprint(&self, role: Role) -> Option<String> {
        lock(&self.inner.launcher).fingerprints.get(&role).cloned()
    }

    /// Whether Claude Code has its own login on the host, as the workers' environment finds it (see [`crate::services::agents::accounts::claude_login`]); false for a launcher without an accounts folder, which knows no account.
    pub async fn claude_login(&self) -> bool {
        let (env, known) = {
            let launcher = lock(&self.inner.launcher);
            (launcher.env.clone(), launcher.accounts.is_some())
        };
        if !known {
            return false;
        }
        tokio::task::spawn_blocking(move || {
            crate::services::agents::accounts::claude_login(|name| {
                env_value(&env, name).or_else(|| std::env::var_os(name))
            })
        })
        .await
        .unwrap_or(false)
    }

    /// The mark of Claude Code's own login as the workers' environment finds it (see [`crate::services::agents::accounts::login_mark`]); `None` for a launcher without an accounts folder, which knows no account, as [`Supervisor::claude_login`] says no login for it.
    pub(super) async fn login_mark(&self) -> Option<crate::services::agents::accounts::LoginMark> {
        let (env, known) = {
            let launcher = lock(&self.inner.launcher);
            (launcher.env.clone(), launcher.accounts.is_some())
        };
        if !known {
            return None;
        }
        tokio::task::spawn_blocking(move || {
            crate::services::agents::accounts::login_mark(|name| {
                env_value(&env, name).or_else(|| std::env::var_os(name))
            })
        })
        .await
        .ok()
    }

    /// The mark of the own login of `runtime`'s harness: Claude Code's as [`Supervisor::login_mark`] gives it, omp's as [`crate::services::agents::accounts::omp::login_mark`] gives it.
    pub(super) async fn login_mark_of(
        &self,
        runtime: fold_core::config::Runtime,
    ) -> Option<crate::services::agents::accounts::LoginMark> {
        match runtime {
            fold_core::config::Runtime::Claude => self.login_mark().await,
            fold_core::config::Runtime::Omp => {
                tokio::task::spawn_blocking(crate::services::agents::accounts::omp::login_mark)
                    .await
                    .ok()
            }
        }
    }

    /// The folder of the host's accounts that the launcher names.
    pub fn accounts_dir(&self) -> Option<PathBuf> {
        lock(&self.inner.launcher).accounts.clone()
    }

    /// Claude Code's own folder that the workers' environment names, where a worker on Claude Code's own login or an account token keeps its transcripts; `None` when fold cannot be sure which folder it is.
    pub fn claude_home(&self) -> Option<PathBuf> {
        let launcher = lock(&self.inner.launcher);
        claude_config_dir(|name| env_value(&launcher.env, name))
    }

    pub fn set_launcher(&self, launcher: Launcher) {
        *lock(&self.inner.launcher) = launcher;
    }

    /// The tool calls of the project's workers that can write files, as their output tells them.
    pub fn tool_windows(&self) -> Arc<ToolWindows> {
        self.inner.tool_windows.clone()
    }

    /// Returns once fold waits to stop `agent` as a finished worker, until its turn ends; it never returns for a worker fold does not stop so.
    pub async fn until_finishing(&self, agent: &AgentName) {
        let mut finishing = self.inner.finishing.subscribe();
        if finishing.wait_for(|set| set.contains(agent)).await.is_err() {
            std::future::pending::<()>().await;
        }
    }

    /// The output of the project's running worker processes, as the stall rule reads it.
    pub fn worker_streams(&self) -> Arc<WorkerStreams> {
        self.inner.streams.clone()
    }

    /// The notifier of the project's removal of closed workspace directories, which the end of each turn of the supervised main wakes.
    pub fn set_cleanup_due(&self, due: Arc<tokio::sync::Notify>) {
        *lock(&self.inner.cleanup_due) = Some(due);
    }

    /// Where the end of each worker's turn is told, by the worker's agent: the review service applies the pending review fixes of that author.
    pub fn set_turn_ends(&self, ends: tokio::sync::mpsc::UnboundedSender<AgentName>) {
        *lock(&self.inner.turn_ends) = Some(ends);
    }

    /// Tells the receiver of [`Supervisor::set_turn_ends`] that `agent`'s turn ended.
    fn turn_ended(&self, agent: &AgentName) {
        if let Some(ends) = lock(&self.inner.turn_ends).as_ref() {
            let _ = ends.send(agent.clone());
        }
    }

    /// A session follows its launch folder, never the project's selection. A native registration can disappear or be replaced under the same name.
    pub(super) async fn transcripts(
        &self,
        rows: &[WorkerProcessRow],
        routes: &HashMap<String, Route>,
        native_paths: bool,
    ) -> Vec<Option<String>> {
        let (config, accounts_dir) = {
            let launcher = lock(&self.inner.launcher);
            (
                claude_config_dir(|name| env_value(&launcher.env, name)),
                launcher.accounts.clone(),
            )
        };
        let sessions: Vec<_> = rows
            .iter()
            .map(|row| {
                let home = match routes.get(&row.session_id) {
                    Some(route) if route.runtime != Runtime::Claude => return None,
                    Some(route) if route.native && native_paths => TranscriptHome::Native {
                        name: route.account.clone(),
                        key: route.native_key.clone()?,
                    },
                    Some(route) if route.native => return None,
                    _ if config.is_none() => return None,
                    Some(_) => TranscriptHome::Shared,
                    None => TranscriptHome::Legacy,
                };
                Some((row.session_id.clone(), row.agent.clone(), row.role, home))
            })
            .collect();
        if sessions.iter().all(Option::is_none) {
            return vec![None; rows.len()];
        }
        let paths = self.inner.paths.clone();
        tokio::task::spawn_blocking(move || {
            let root = paths
                .root()
                .canonicalize()
                .unwrap_or_else(|_| paths.root().to_owned());
            let paths = ProjectPaths::new(&root);
            let mut homes: HashMap<AccountName, Option<PathBuf>> = HashMap::new();
            sessions
                .into_iter()
                .map(|session| {
                    let (id, agent, role, home) = session?;
                    let start = launch::starts_apart(role).then(|| paths.worker_start_dir(&agent));
                    let folder = start.as_deref().unwrap_or(&root);
                    let path = match home {
                        TranscriptHome::Native { name, key } => {
                            let dir = homes
                                .entry(name)
                                .or_insert_with_key(|name| {
                                    accounts::native_dir(accounts_dir.as_deref()?, name)
                                        .ok()
                                        .flatten()
                                })
                                .as_deref()?;
                            if accounts::native_key(dir) != Some(key.as_str()) {
                                return None;
                            }
                            let path = transcript_path(dir, folder, &id)?;
                            if path
                                .ancestors()
                                .take_while(|part| *part != dir)
                                .any(Path::is_symlink)
                            {
                                return None;
                            }
                            path
                        }
                        TranscriptHome::Shared | TranscriptHome::Legacy => {
                            let dir = config.as_deref()?;
                            let at =
                                |folder: &Path| transcript_path(&folder.join(dir), folder, &id);
                            // A worker can keep a session it began in the project folder.
                            let own = at(folder);
                            match own {
                                Some(path) if path.is_file() => path,
                                other => start
                                    .as_ref()
                                    .and_then(|_| at(&root).filter(|path| path.is_file()))
                                    .or_else(|| {
                                        other.filter(|_| matches!(home, TranscriptHome::Shared))
                                    })?,
                            }
                        }
                    };
                    Some(path.to_string_lossy().into_owned())
                })
                .collect()
        })
        .await
        .unwrap_or_else(|_| vec![None; rows.len()])
    }

    pub fn set_registry(&self, registry: Store) {
        *lock(&self.inner.registry) = Some(registry);
    }

    pub fn set_stop_timeouts(&self, timeouts: StopTimeouts) {
        *lock(&self.inner.timeouts) = timeouts;
    }

    /// The process id of the agent's running process.
    pub fn pid(&self, agent: &AgentName) -> Option<u32> {
        lock(&self.inner.running).get(agent).and_then(|run| run.pid)
    }

    /// A detached process can remain in the supervisor during shutdown, and a reaped process's pid can already belong to another process.
    pub(crate) fn live_generation(&self, agent: &AgentName, pid: u32) -> Option<u64> {
        lock(&self.inner.running)
            .get(agent)
            .filter(|run| {
                run.pid == Some(pid)
                    && !run.detached.load(Ordering::SeqCst)
                    && !run.reaped.load(Ordering::SeqCst)
                    && !*run.exited.borrow()
            })
            .map(|run| run.generation)
    }

    pub(crate) fn omp_review(&self, agent: &AgentName, pid: u32) -> Option<(ProposalId, u32, i64)> {
        let running = lock(&self.inner.running);
        let run = running.get(agent)?;
        if run.pid != Some(pid)
            || run.detached.load(Ordering::SeqCst)
            || run.reaped.load(Ordering::SeqCst)
            || *run.exited.borrow()
        {
            return None;
        }
        let pin = *lock(run.review.as_ref()?);
        Some((pin.proposal, pin.version, pin.claim))
    }

    pub fn is_running(&self, agent: &AgentName) -> bool {
        lock(&self.inner.running).contains_key(agent)
    }

    /// Waits until the agent's process that has exited leaves `running`. Its exit publishes `worker.stopped` before the process is dropped from `running`, so a handler of that event would otherwise still find it running. A reaped entry is always such a process; a newer process is not reaped and is left alone.
    pub(super) async fn until_exit_done(&self, agent: &AgentName) {
        let exited = lock(&self.inner.running)
            .get(agent)
            .filter(|run| run.reaped.load(Ordering::SeqCst))
            .map(|run| run.exited.clone());
        if let Some(mut exited) = exited {
            let _ = exited.wait_for(|done| *done).await;
        }
    }

    /// The agents whose worker process runs now, ordered by name.
    pub fn running_agents(&self) -> Vec<AgentName> {
        let mut agents: Vec<AgentName> = lock(&self.inner.running).keys().cloned().collect();
        agents.sort();
        agents
    }

    pub(super) fn paths(&self) -> &ProjectPaths {
        &self.inner.paths
    }

    /// Drops the agent's entry in `running` when it is still the one of `process`.
    fn forget(&self, process: &Process) {
        let mut running = lock(&self.inner.running);
        if running
            .get(&process.agent)
            .is_some_and(|run| run.generation == process.generation)
        {
            running.remove(&process.agent);
            if !lock(&self.inner.switching).contains(&process.agent) {
                self.inner.push.clear_stdin(&process.agent);
            }
        }
    }

    fn request_id(&self) -> String {
        format!(
            "fold-{}",
            self.inner.requests.fetch_add(1, Ordering::SeqCst) + 1
        )
    }
}

/// The label of the area of `row`, and for a task worker of an area without a lead the agent that started it, which the worker reports to: the main agent in the compact team. A first turn built again names both, as the first turn of the start did.
pub(super) async fn turn_area(
    store: &Store,
    row: &fold_store::agents::WorkerProcessRow,
) -> Result<(Option<fold_core::LabelName>, Option<fold_core::AgentName>), fold_store::StoreError> {
    let Some(area) = &row.area else {
        return Ok((None, None));
    };
    let Some(area) = fold_store::agents::find_area(store.read(), area).await? else {
        return Ok((None, None));
    };
    let coordinator = if row.role == fold_core::Role::TaskWorker && area.lead.is_none() {
        crate::push::starter_agent(&row.started_by)
    } else {
        None
    };
    Ok((Some(area.label), coordinator))
}

/// Whether the project has knowledge on, which a first turn names.
pub(super) async fn knowledge_on(store: &Store) -> Result<bool, fold_store::StoreError> {
    let mut conn = store.read().acquire().await?;
    Ok(fold_store::tasks::knowledge::switch(&mut conn)
        .await?
        .is_some_and(|row| row.enabled))
}

/// The open batch that the reviewer of `row` holds, which fold made of its two or more proposals at its start, for a first turn built again. It is found by its holder, not by a member, because the reviewer may have taken any member out of it.
pub(super) async fn reviewer_batch(
    store: &Store,
    row: &fold_store::agents::WorkerProcessRow,
) -> Result<Option<fold_core::ReviewBatchId>, fold_store::StoreError> {
    if row.role != fold_core::Role::Reviewer {
        return Ok(None);
    }
    Ok(
        fold_store::reviews::batches::list_batches(store.read(), true)
            .await?
            .into_iter()
            .rev()
            .find(|batch| batch.holder.belongs_to(&row.agent))
            .map(|batch| batch.id),
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_replaced_binary_names_the_file_installed_at_its_path() {
        assert_eq!(
            installed_path(PathBuf::from("/home/ana/.local/bin/fld (deleted)")),
            PathBuf::from("/home/ana/.local/bin/fld")
        );
        assert_eq!(
            installed_path(PathBuf::from("/usr/bin/fld")),
            PathBuf::from("/usr/bin/fld")
        );
        assert_eq!(
            installed_path(PathBuf::from("/opt/fld (deleted)/fld")),
            PathBuf::from("/opt/fld (deleted)/fld")
        );
        let dir = tempfile::TempDir::new().unwrap();
        let named = dir.path().join("fld (deleted)");
        std::fs::write(&named, "").unwrap();
        assert_eq!(installed_path(named.clone()), named);
    }

    #[test]
    fn a_launcher_keeps_the_fld_it_names_and_reads_its_own_otherwise() {
        let named = Launcher {
            fold: Some(PathBuf::from("/bin/fld")),
            ..Launcher::default()
        };
        assert_eq!(
            named.with_own_binary().fold,
            Some(PathBuf::from("/bin/fld"))
        );
        let own = Launcher::default().with_own_binary().fold.unwrap();
        assert!(own.is_file(), "{}", own.display());
    }

    #[test]
    fn the_tools_widen_each_fingerprint_by_the_role_prompt_and_every_tool_schema() {
        let skills = |text: &str| Launcher {
            fingerprints: [Role::AreaLead, Role::TaskWorker]
                .into_iter()
                .map(|role| (role, text.to_owned()))
                .collect(),
            ..Launcher::default()
        };
        let tools = |hash: &str| -> BTreeMap<String, String> {
            [("get_task", "1111"), ("send_message", hash)]
                .into_iter()
                .map(|(name, hash)| (name.to_owned(), hash.to_owned()))
                .collect()
        };
        let base = skills("aaaa").with_tools(tools("2222"));
        assert_eq!(base.tools, tools("2222"));
        assert_ne!(base.fingerprints[&Role::AreaLead], "aaaa");
        assert_ne!(
            base.fingerprints[&Role::AreaLead],
            base.fingerprints[&Role::TaskWorker],
            "each role's prompt counts"
        );
        assert_eq!(skills("aaaa").with_tools(tools("2222")), base);
        let schema = skills("aaaa").with_tools(tools("3333"));
        let skill = skills("bbbb").with_tools(tools("2222"));
        for role in [Role::AreaLead, Role::TaskWorker] {
            assert_ne!(schema.fingerprints[&role], base.fingerprints[&role]);
            assert_ne!(skill.fingerprints[&role], base.fingerprints[&role]);
        }
        assert!(
            Launcher::default()
                .with_tools(tools("2222"))
                .fingerprints
                .is_empty(),
            "a role without a skill fingerprint stays without one"
        );
    }

    #[test]
    fn a_launcher_takes_the_claude_location_it_does_not_set_itself() {
        use std::os::unix::ffi::OsStringExt;
        let set = Launcher {
            env: vec![("CLAUDE_CONFIG_DIR".to_owned(), "/etc/cc".to_owned())],
            ..Launcher::default()
        };
        let launcher = set.with_claude_location(|name| match name {
            "CLAUDE_CONFIG_DIR" => Some(OsString::from("/home/ana/cc")),
            "HOME" => Some(OsString::from("/home/ana")),
            "CLAUDE_CODE_PROJECT_DIR_NAME" => Some(OsString::from_vec(vec![0xff])),
            _ => None,
        });
        assert_eq!(
            launcher.env,
            [
                ("CLAUDE_CONFIG_DIR".to_owned(), "/etc/cc".to_owned()),
                ("HOME".to_owned(), "/home/ana".to_owned()),
            ]
        );
    }

    #[test]
    fn a_launcher_takes_the_daemons_advisor_switch_only_when_it_sets_none() {
        let daemon = |name: &str| (name == ADVISOR_OFF_ENV).then(|| OsString::from("1"));
        let inherited = Launcher::default().with_advisor_switch(daemon);
        assert_eq!(
            inherited.env,
            [(ADVISOR_OFF_ENV.to_owned(), "1".to_owned())]
        );
        let shell = Launcher {
            env: vec![(ADVISOR_OFF_ENV.to_owned(), "0".to_owned())],
            ..Launcher::default()
        };
        assert_eq!(
            shell.with_advisor_switch(daemon).env,
            [(ADVISOR_OFF_ENV.to_owned(), "0".to_owned())]
        );
        assert!(
            Launcher::default()
                .with_advisor_switch(|_| None)
                .env
                .is_empty()
        );
    }
}
