use std::fs::{File, TryLockError};
use std::io;
use std::net::SocketAddr;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Duration;

use axum::Router;
use fold_core::{Clock, FoldError, Timestamp, codes};
use fold_store::{Store, StoreError};
use rustix::process::{Resource, Rlimit, getrlimit, setrlimit};
use thiserror::Error;
use tokio::net::TcpListener;
use tokio::sync::watch;
use tokio::task::JoinHandle;

use crate::config::{DaemonConfig, LockOwner};
use crate::http::{self, assets::AssetSource};
use crate::jobs::{self, Job};
use crate::mcp;
use crate::projects::{FolderFiles, Projects, queue_workers};
use crate::services::agents::environment::WorkerEnvironment;
use crate::services::agents::{Launcher, accounts};
use crate::services::projects::sharing::Sharing;
use crate::services::reviews::checks::{CheckPermits, CheckSettings};
use crate::shutdown;
use crate::socket::SocketServer;

/// How long the open connections of the HTTP listener and of the socket get to finish after shutdown starts, and the jobs to stop.
pub const DRAIN_TIMEOUT: Duration = Duration::from_secs(5);

/// What every request handler can reach.
pub struct DaemonState {
    pub registry: Store,
    pub projects: Projects,
    pub clock: Arc<dyn Clock>,
    pub assets: AssetSource,
    /// The address the HTTP listener is bound to, with the port it got. Its IP address names the hosts the `/api` routes answer and the address of a sign-in link.
    pub listen: SocketAddr,
    /// How long a session that `POST /api/v1/session` opens lasts.
    pub session_lifetime: Duration,
}

impl std::fmt::Debug for DaemonState {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("DaemonState").finish_non_exhaustive()
    }
}

pub type AppState = Arc<DaemonState>;

/// What started the daemon process: the service that `fld setup` installed, under its manager, or a person or command by hand.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub enum StartedBy {
    #[default]
    Hand,
    Systemd,
    Launchd,
}

/// The daemon process as it reports itself, so a command can tell an old process from the one it expects.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct DaemonStart {
    pub started_at: Timestamp,
    pub pid: u32,
    pub started_by: StartedBy,
}

/// The facts of a state that no [`Daemon::start_on_host`] made, such as a test's.
impl Default for DaemonStart {
    fn default() -> Self {
        Self {
            started_at: Timestamp::EPOCH,
            pid: 0,
            started_by: StartedBy::Hand,
        }
    }
}

#[derive(Debug, Error)]
pub enum DaemonError {
    #[error("the XDG runtime directory is not set")]
    RuntimeDirMissing,
    #[error("another daemon holds {path}")]
    AlreadyRunning { path: PathBuf },
    #[error(transparent)]
    Store(#[from] StoreError),
    #[error("{context}: {source}")]
    Io {
        context: &'static str,
        source: io::Error,
    },
}

impl DaemonError {
    fn io(context: &'static str) -> impl FnOnce(io::Error) -> Self {
        move |source| Self::Io { context, source }
    }

    /// The stable code of the errors that have one.
    pub fn code(&self) -> Option<&'static str> {
        match self {
            Self::RuntimeDirMissing => Some(codes::RUNTIME_DIR_MISSING),
            Self::AlreadyRunning { .. } => Some(codes::DAEMON_ALREADY_RUNNING),
            Self::Store(error) => error.code(),
            Self::Io { .. } => None,
        }
    }
}

impl From<DaemonError> for FoldError {
    fn from(error: DaemonError) -> Self {
        FoldError::new(
            error.code().unwrap_or(codes::INTERNAL_ERROR),
            error.to_string(),
        )
    }
}

pub struct Daemon;

impl Daemon {
    /// [`Daemon::start_with`] with the default programs for the worker processes.
    pub async fn start(
        config: DaemonConfig,
        clock: Arc<dyn Clock>,
    ) -> Result<RunningDaemon, DaemonError> {
        Self::start_with(config, clock, Launcher::default()).await
    }

    /// [`Daemon::start_on_host`] with nothing known about the workers' environment, started by hand.
    pub async fn start_with(
        config: DaemonConfig,
        clock: Arc<dyn Clock>,
        launcher: Launcher,
    ) -> Result<RunningDaemon, DaemonError> {
        Self::start_on_host(
            config,
            clock,
            launcher,
            WorkerEnvironment::default(),
            StartedBy::Hand,
            FolderFiles::default(),
        )
        .await
    }

    /// [`Daemon::start_with_checks`] with the default check settings.
    pub async fn start_on_host(
        config: DaemonConfig,
        clock: Arc<dyn Clock>,
        launcher: Launcher,
        environment: WorkerEnvironment,
        started_by: StartedBy,
        folder_files: FolderFiles,
    ) -> Result<RunningDaemon, DaemonError> {
        Self::start_with_checks(
            config,
            clock,
            launcher,
            environment,
            started_by,
            folder_files,
            CheckSettings::default(),
        )
        .await
    }

    /// [`Daemon::start_with_sharing`] with the default sharing settings: every group-writable project folder of the daemon's owner is shared with its group.
    pub async fn start_with_checks(
        config: DaemonConfig,
        clock: Arc<dyn Clock>,
        launcher: Launcher,
        environment: WorkerEnvironment,
        started_by: StartedBy,
        folder_files: FolderFiles,
        checks: CheckSettings,
    ) -> Result<RunningDaemon, DaemonError> {
        Self::start_with_sharing(
            config,
            clock,
            launcher,
            environment,
            started_by,
            folder_files,
            checks,
            Sharing::default(),
        )
        .await
    }

    /// Takes the host lock, opens the registry, binds the HTTP listener, opens every registered project through its start-up sequence, binds the socket, queues the workers of every project in the shared resume groups, starts the jobs and the HTTP server, and only then runs the first group, so a resumed worker's adapter finds the socket; the live job runs each later group once its gap has passed. A failed bind leaves no socket file, no worker and no open project database behind. `clock` goes to every project handle; `launcher` names the programs every worker process runs, and `environment` what the caller found about the environment they run in, and `started_by` what started this process; `folder_files` writes the program's own files into each project folder as the project opens; `checks` limits the check runs of every project and sets how much lower than the daemon's priority every check and worker process starts; `sharing` decides which projects get a shared socket in their `.fold/` and who may use it.
    #[expect(
        clippy::too_many_arguments,
        reason = "the caller fills each from its own source: flags, daemon.toml and what it found on the host"
    )]
    pub async fn start_with_sharing(
        config: DaemonConfig,
        clock: Arc<dyn Clock>,
        launcher: Launcher,
        environment: WorkerEnvironment,
        started_by: StartedBy,
        folder_files: FolderFiles,
        checks: CheckSettings,
        sharing: Sharing,
    ) -> Result<RunningDaemon, DaemonError> {
        let start = DaemonStart {
            started_at: clock.now(),
            pid: std::process::id(),
            started_by,
        };
        raise_open_file_limit();
        let launcher = Launcher {
            nice: checks.nice,
            ..launcher
                .with_own_binary()
                .with_socket(&config.socket)
                .with_tools(crate::mcp::tool_schema_hashes())
        };
        if let Some(dir) = launcher.accounts.clone() {
            let removed =
                tokio::task::spawn_blocking(move || accounts::remove_leftovers(&dir)).await;
            if !matches!(removed, Ok(Ok(()))) {
                tracing::warn!(
                    "the accounts folder kept a file that a stopped change left, which could not be removed"
                );
            }
        }
        let lock = {
            let config = config.clone();
            tokio::task::spawn_blocking(move || prepare_runtime_dir(&config))
                .await
                .map_err(|error| DaemonError::Io {
                    context: "prepare the runtime directory",
                    source: io::Error::other(error),
                })??
        };

        let registry = Store::open_registry(&config.registry_path()).await?;
        let bound = async {
            let listener = TcpListener::bind(config.listen)
                .await
                .map_err(DaemonError::io("bind the HTTP listener"))?;
            let http_addr = listener
                .local_addr()
                .map_err(DaemonError::io("read the HTTP address"))?;
            Ok::<_, DaemonError>((listener, http_addr))
        };
        let (listener, http_addr) = match bound.await {
            Ok(bound) => bound,
            Err(error) => {
                let _ = registry.close().await;
                return Err(error);
            }
        };
        let state: AppState = Arc::new(DaemonState {
            projects: Projects::default()
                .with_launcher(launcher)
                .with_environment(environment)
                .with_start(start)
                .with_registry(registry.clone())
                .with_push_files(config.push_dir())
                .with_main_copies(config.main_copies_dir())
                .with_notify_dir(config.notify_dir())
                .with_closing_dir(config.closing_dir())
                .with_folder_files(folder_files)
                .with_check_permits(CheckPermits::from_settings(checks))
                .with_sharing(sharing),
            registry,
            clock: clock.clone(),
            assets: config
                .web_dir
                .clone()
                .map_or(AssetSource::Embedded, AssetSource::Dir),
            listen: http_addr,
            session_lifetime: config.session_lifetime,
        });
        state.projects.serve_shared_sockets(&state);
        let rows = match fold_store::projects::list_projects(state.registry.read()).await {
            Ok(rows) => rows,
            Err(error) => {
                let _ = state.registry.close().await;
                return Err(error.into());
            }
        };
        let mut opened = Vec::new();
        for row in rows {
            // A project that fails to open is logged and marked unavailable; the others start.
            if let Ok(handle) = state.projects.open_at_start(&row, clock.clone()).await {
                opened.push(handle);
            }
        }

        let (stop, stopped) = watch::channel(false);
        let socket = match bind_socket(&config, &state, stopped.clone()).await {
            Ok(socket) => socket,
            Err(error) => {
                for handle in state.projects.handles() {
                    handle.bus.close();
                    handle.stop().await;
                }
                let _ = state.registry.close().await;
                return Err(error);
            }
        };
        // Every project queues its workers before the jobs start, so no tick of the live job runs a group before the last project queued and the first group takes the owed work and the leads of all projects.
        for handle in &opened {
            queue_workers(handle).await;
        }
        let gc_daily = jobs::spawn_gc_daily(state.clone(), jobs::JOB_TICK, stopped.clone());
        let presence = jobs::spawn_presence(state.clone(), jobs::PRESENCE_TICK, stopped.clone());
        let live = jobs::spawn_live(state.clone(), jobs::LIVE_TICK, stopped.clone());
        let auto_checkpoints = jobs::spawn_auto_checkpoints(
            state.clone(),
            jobs::AUTO_CHECKPOINT_TICK,
            stopped.clone(),
        );
        let leases = jobs::spawn_lease_sweeper(state.clone(), jobs::LEASE_TICK, stopped.clone());
        let stalls = jobs::spawn_stalls(state.clone(), jobs::STALL_TICK, stopped.clone());
        let auto_integrate =
            jobs::spawn_auto_integrate(state.clone(), jobs::AUTO_INTEGRATE_TICK, stopped.clone());
        let worker_idle =
            jobs::spawn_worker_idle(state.clone(), jobs::WORKER_IDLE_TICK, stopped.clone());
        let notify = jobs::spawn_notify(state.clone(), jobs::NOTIFY_TICK, stopped.clone());
        let plan_deadlines =
            jobs::spawn_plan_deadlines(state.clone(), jobs::PLAN_DEADLINE_TICK, stopped.clone());
        let request_escalations = jobs::spawn_request_escalations(
            state.clone(),
            jobs::REQUEST_ESCALATION_TICK,
            stopped.clone(),
        );
        let ask_notices =
            jobs::spawn_ask_notices(state.clone(), jobs::ASK_NOTICE_TICK, stopped.clone());
        let permission_waits = jobs::spawn_permission_waits(
            state.clone(),
            jobs::PERMISSION_WAIT_TICK,
            stopped.clone(),
        );
        let needs_you_clock =
            jobs::spawn_needs_you_clock(state.clone(), jobs::NEEDS_YOU_TICK, stopped.clone());
        let http = tokio::spawn(serve_http(listener, http::router(state.clone()), stopped));
        state
            .projects
            .resume_groups()
            .run_due(state.clock.now())
            .await;
        tracing::info!(%http_addr, "daemon started");
        Ok(RunningDaemon {
            config,
            state,
            http_addr,
            socket,
            http,
            gc_daily,
            presence,
            live,
            auto_checkpoints,
            leases,
            stalls,
            auto_integrate,
            worker_idle,
            notify,
            plan_deadlines,
            request_escalations,
            ask_notices,
            permission_waits,
            needs_you_clock,
            stop,
            _lock: lock,
        })
    }
}

/// Binds the socket at the configured path, after removing a stale file there.
async fn bind_socket(
    config: &DaemonConfig,
    state: &AppState,
    stopped: watch::Receiver<bool>,
) -> Result<SocketServer, DaemonError> {
    remove_stale_socket(&config.socket).await?;
    SocketServer::bind(
        &config.socket,
        http::socket_router(state.clone()),
        mcp::handshake::handler(state.clone()),
        stopped,
    )
    .await
    .map_err(DaemonError::io("bind the socket"))
}

/// A started daemon. Dropping it without [`RunningDaemon::shutdown`] leaves the sockets to the runtime that is dropped with it.
#[derive(Debug)]
pub struct RunningDaemon {
    config: DaemonConfig,
    state: AppState,
    http_addr: SocketAddr,
    socket: SocketServer,
    http: JoinHandle<()>,
    gc_daily: Job,
    presence: Job,
    live: Job,
    auto_checkpoints: Job,
    leases: Job,
    stalls: Job,
    auto_integrate: Job,
    worker_idle: Job,
    notify: Job,
    plan_deadlines: Job,
    request_escalations: Job,
    ask_notices: Job,
    permission_waits: Job,
    needs_you_clock: Job,
    stop: watch::Sender<bool>,
    /// The advisory lock lives as long as this file is open.
    _lock: File,
}

impl RunningDaemon {
    pub fn http_addr(&self) -> SocketAddr {
        self.http_addr
    }

    pub fn socket_path(&self) -> &Path {
        &self.config.socket
    }

    pub fn state(&self) -> &AppState {
        &self.state
    }

    pub fn socket(&self) -> &SocketServer {
        &self.socket
    }

    /// Stops accepting and stops the jobs, ends the worker processes while their sessions are still served (their rows keep their state, so the next start resumes them), closes every project's bus, which ends the event streams, the waits and the commit writers, drains the socket and HTTP connections and closes every shared project socket, then ends open sessions, checkpoints every WAL and removes the socket file.
    pub async fn shutdown(self) {
        let _ = self.stop.send(true);
        tokio::join!(
            self.gc_daily.stopped(DRAIN_TIMEOUT),
            self.presence.stopped(DRAIN_TIMEOUT),
            self.live.stopped(DRAIN_TIMEOUT),
            self.auto_checkpoints.stopped(DRAIN_TIMEOUT),
            self.leases.stopped(DRAIN_TIMEOUT),
            self.stalls.stopped(DRAIN_TIMEOUT),
            self.auto_integrate.stopped(DRAIN_TIMEOUT),
            self.worker_idle.stopped(DRAIN_TIMEOUT),
            self.notify.stopped(DRAIN_TIMEOUT),
            self.plan_deadlines.stopped(DRAIN_TIMEOUT),
            self.request_escalations.stopped(DRAIN_TIMEOUT),
            self.ask_notices.stopped(DRAIN_TIMEOUT),
            self.permission_waits.stopped(DRAIN_TIMEOUT),
            self.needs_you_clock.stopped(DRAIN_TIMEOUT),
        );
        let handles = self.state.projects.handles();
        // The projects end their workers at the same time, so the stop that systemd and `fld restart` wait for does not grow with the number of projects.
        let mut stops = tokio::task::JoinSet::new();
        for handle in &handles {
            let handle = Arc::clone(handle);
            stops.spawn(async move { handle.workers.shutdown_within(&handle.slug).await });
        }
        while stops.join_next().await.is_some() {}
        for handle in &handles {
            handle.bus.close();
        }
        let socket_abort = self.socket.abort_handle();
        let http_abort = self.http.abort_handle();
        let shared_sockets = async {
            let mut closes = tokio::task::JoinSet::new();
            for handle in &handles {
                let handle = Arc::clone(handle);
                closes.spawn(async move { handle.shared_socket.close().await });
            }
            while closes.join_next().await.is_some() {}
        };
        let (socket, http, _) = tokio::join!(
            shutdown::within(
                "socket",
                None,
                shutdown::SOCKET_LIMIT,
                self.socket.stopped()
            ),
            shutdown::within("http", None, DRAIN_TIMEOUT, self.http),
            shutdown::within(
                "shared_sockets",
                None,
                shutdown::SOCKET_LIMIT,
                shared_sockets
            ),
        );
        if socket.is_none() {
            socket_abort.abort();
        }
        if http.is_none() {
            http_abort.abort();
        }
        let mut stops = tokio::task::JoinSet::new();
        for handle in &handles {
            let handle = Arc::clone(handle);
            stops.spawn(async move { handle.stop_within_limits().await });
        }
        while stops.join_next().await.is_some() {}
        if let Some(Err(error)) = shutdown::within(
            "registry_close",
            None,
            shutdown::REGISTRY_CLOSE_LIMIT,
            self.state.registry.close(),
        )
        .await
        {
            tracing::error!(%error, "could not close the registry database");
        }
        if let Err(error) = tokio::fs::remove_file(&self.config.socket).await {
            tracing::warn!(%error, "could not remove the socket file");
        }
        tracing::info!("daemon stopped");
    }
}

/// Listens for SIGINT and SIGTERM from the moment it returns, inside a tokio runtime, and the future resolves at the first one. Taken before the daemon starts, it turns a signal that arrives during the start into a clean shutdown right after it, where the default action would end the process at once.
pub fn shutdown_signal() -> io::Result<impl Future<Output = ()>> {
    use tokio::signal::unix::{SignalKind, signal};
    let mut interrupt = signal(SignalKind::interrupt())?;
    let mut terminate = signal(SignalKind::terminate())?;
    Ok(async move {
        tokio::select! {
            _ = interrupt.recv() => {}
            _ = terminate.recv() => {}
        }
    })
}

async fn serve_http(listener: TcpListener, router: Router, mut stopped: watch::Receiver<bool>) {
    let served = axum::serve(listener, router).with_graceful_shutdown(async move {
        let _ = stopped.changed().await;
    });
    if let Err(error) = served.await {
        tracing::error!(%error, "HTTP listener failed");
    }
}

/// Replaces what an earlier holder left in the lock file with this daemon's [`LockOwner`].
fn record_owner(mut lock: &File) -> io::Result<()> {
    use std::io::Write;
    lock.set_len(0)?;
    lock.write_all(LockOwner::current().render().as_bytes())?;
    lock.sync_data()
}

async fn remove_stale_socket(path: &Path) -> Result<(), DaemonError> {
    match tokio::fs::remove_file(path).await {
        Ok(()) => Ok(()),
        Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(()),
        Err(error) => Err(DaemonError::io("remove the stale socket")(error)),
    }
}

/// Creates the private directories and takes the exclusive lock that makes this the only daemon on the host. The lock, not the socket, decides.
/// Raises the soft open-file limit to the hard one, so parallel workspace creates, checkouts and check runs do not run out of file handles at the common soft default of 1024, and logs the limits. A failure only logs: the daemon runs with the limit it got.
pub(crate) fn raise_open_file_limit() {
    let before = getrlimit(Resource::Nofile);
    let Some(raised) = raised_open_file_limit(before) else {
        tracing::info!(
            soft = ?before.current,
            hard = ?before.maximum,
            "the open-file limit stays as it is"
        );
        return;
    };
    match setrlimit(Resource::Nofile, raised) {
        Ok(()) => tracing::info!(
            soft = ?raised.current,
            hard = ?raised.maximum,
            "raised the open-file limit"
        ),
        Err(error) => tracing::warn!(
            soft = ?before.current,
            hard = ?before.maximum,
            errno = error.raw_os_error(),
            "the open-file limit could not be raised"
        ),
    }
}

/// The limit with the soft value at the hard value, or `None` when it is there already or the hard limit is unlimited: Linux refuses an unlimited soft value for open files, which the kernel caps at `nr_open`.
fn raised_open_file_limit(limit: Rlimit) -> Option<Rlimit> {
    let hard = limit.maximum?;
    match limit.current {
        Some(soft) if soft >= hard => None,
        _ => Some(Rlimit {
            current: Some(hard),
            maximum: Some(hard),
        }),
    }
}

fn prepare_runtime_dir(config: &DaemonConfig) -> Result<File, DaemonError> {
    use std::os::unix::fs::{DirBuilderExt, OpenOptionsExt, PermissionsExt};
    let make = |path: &Path| {
        std::fs::DirBuilder::new()
            .recursive(true)
            .mode(0o700)
            .create(path)
    };
    make(&config.runtime_dir).map_err(DaemonError::io("create the runtime directory"))?;
    std::fs::set_permissions(&config.runtime_dir, std::fs::Permissions::from_mode(0o700))
        .map_err(DaemonError::io("restrict the runtime directory"))?;
    if let Some(dir) = config.socket_dir() {
        make(dir).map_err(DaemonError::io("create the socket directory"))?;
    }
    let lock = std::fs::OpenOptions::new()
        .create(true)
        .write(true)
        .truncate(false)
        .mode(0o600)
        .open(config.lock_path())
        .map_err(DaemonError::io("open the lock file"))?;
    match lock.try_lock() {
        Ok(()) => {
            record_owner(&lock).map_err(DaemonError::io("write the lock file"))?;
            Ok(lock)
        }
        Err(TryLockError::WouldBlock) => Err(DaemonError::AlreadyRunning {
            path: config.lock_path(),
        }),
        Err(TryLockError::Error(source)) => Err(DaemonError::Io {
            context: "lock the daemon lock file",
            source,
        }),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn limit(current: Option<u64>, maximum: Option<u64>) -> Rlimit {
        Rlimit { current, maximum }
    }

    #[test]
    fn the_soft_open_file_limit_goes_up_to_the_hard_one() {
        let raised = raised_open_file_limit(limit(Some(1024), Some(524_288)));
        assert_eq!(raised, Some(limit(Some(524_288), Some(524_288))));
    }

    #[test]
    fn a_limit_at_its_hard_value_or_unlimited_stays() {
        assert_eq!(raised_open_file_limit(limit(Some(4096), Some(4096))), None);
        assert_eq!(raised_open_file_limit(limit(Some(1024), None)), None);
        assert_eq!(raised_open_file_limit(limit(None, None)), None);
    }

    #[test]
    fn raising_leaves_the_soft_limit_at_the_hard_one() {
        raise_open_file_limit();
        let now = getrlimit(Resource::Nofile);
        if now.maximum.is_some() {
            assert_eq!(now.current, now.maximum);
        }
    }
}
