use std::collections::BTreeSet;
use std::ffi::OsString;
use std::fs::File;
use std::future::Future;
use std::io::{self, Read, Seek, SeekFrom};
use std::os::unix::fs::OpenOptionsExt;
use std::os::unix::process::{CommandExt, ExitStatusExt};
use std::path::{Path, PathBuf};
use std::process::{Command, ExitStatus, Stdio};
use std::sync::Mutex;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::Duration;

use rustix::process::{Pid, Signal, kill_process_group};
use thiserror::Error;

#[cfg(target_os = "linux")]
mod landlock;
mod sweep;

/// How long a shell command may run when its caller sets no other time.
pub const DEFAULT_TIMEOUT: Duration = Duration::from_secs(10 * 60);
/// The most output bytes a run returns when its caller sets no other limit, the limit of Claude Code's own shell tool.
pub const DEFAULT_OUTPUT_LIMIT: usize = 30_000;
/// The variable that names the worker run of every process a shell command starts, so the daemon can stop the processes of a run whose adapter was killed.
pub const RUN_TAG_ENV: &str = "FOLD_WORKER_RUN";
/// The variable that names one shell command, so its end stops what that command left running and nothing of another command of the same run.
pub const CALL_ENV: &str = "FOLD_SHELL_CALL";

static CALLS: AtomicU64 = AtomicU64::new(0);
/// The `sh` of each run that tokio owns: a sweep kills one but never waits for it, so tokio's own wait still finds it.
static OWNED: Mutex<BTreeSet<i32>> = Mutex::new(BTreeSet::new());

fn owned() -> BTreeSet<i32> {
    OWNED
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
        .clone()
}

fn own(pid: Option<i32>, add: bool) {
    let Some(pid) = pid else { return };
    let mut owned = OWNED
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    if add {
        owned.insert(pid);
    } else {
        owned.remove(&pid);
    }
}

/// How far this host confines a shell command.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Confinement {
    /// Landlock refuses every file change outside the writable paths, to the rights of this ABI version.
    Landlock { abi: u32 },
    /// The command can change any file its user can; the caller warns that the run is unconfined.
    Unconfined(Unconfined),
}

/// Why a host has no Landlock.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Unconfined {
    NotLinux,
    /// The kernel is built without Landlock (`ENOSYS`).
    NotInKernel,
    /// The kernel has Landlock, but it is not in the boot list of security modules or a filter blocks it.
    Disabled,
}

/// Asks the kernel for its Landlock ABI. It changes nothing in the calling process.
pub fn confinement() -> Confinement {
    #[cfg(target_os = "linux")]
    {
        landlock::probe()
    }
    #[cfg(not(target_os = "linux"))]
    {
        Confinement::Unconfined(Unconfined::NotLinux)
    }
}

/// One shell command and the bounds it runs in.
#[derive(Debug, Clone)]
pub struct ShellRun {
    pub command: String,
    pub cwd: PathBuf,
    /// The whole environment of the command; the runner's own does not reach it.
    pub env: Vec<(OsString, OsString)>,
    /// The paths besides `tmp` that the command and every process it starts may change; everything else is read-only. A path that does not exist is left out.
    pub writable: Vec<PathBuf>,
    /// The worker's private temporary folder, made when missing: writable, the command's `TMPDIR`, and the place of the whole output of each command.
    pub tmp: PathBuf,
    pub timeout: Duration,
    /// The value of [`RUN_TAG_ENV`].
    pub run_tag: String,
    /// The most output bytes the outcome holds; a longer output keeps its head and tail.
    pub output_limit: usize,
}

impl ShellRun {
    /// A run with an empty environment, no writable path but `tmp`, [`DEFAULT_TIMEOUT`] and [`DEFAULT_OUTPUT_LIMIT`].
    pub fn new(
        command: impl Into<String>,
        cwd: impl Into<PathBuf>,
        tmp: impl Into<PathBuf>,
        run_tag: impl Into<String>,
    ) -> Self {
        Self {
            command: command.into(),
            cwd: cwd.into(),
            env: Vec::new(),
            writable: Vec::new(),
            tmp: tmp.into(),
            timeout: DEFAULT_TIMEOUT,
            run_tag: run_tag.into(),
            output_limit: DEFAULT_OUTPUT_LIMIT,
        }
    }
}

/// The cache folders the build tools of a shell command write to: cargo's downloaded crates and git checkouts, `registry` and `git` of `$CARGO_HOME` (default `~/.cargo`), the sccache cache, `$SCCACHE_DIR` (default `sccache` of `${XDG_CACHE_HOME:-~/.cache}`), and bun's install cache, `$BUN_INSTALL_CACHE_DIR` (default `~/.bun/install/cache`). Never a whole folder that also holds programs or settings, such as `$CARGO_HOME` with its `bin`, `config.toml` and credentials, or `~/.cache`: a command could leave there what a person's own tools run later without confinement. `var` reads one variable; a relative value counts as unset.
pub fn tool_cache_dirs(
    home: Option<&Path>,
    var: impl Fn(&str) -> Option<OsString>,
) -> Vec<PathBuf> {
    let set = |name: &str| {
        var(name)
            .map(PathBuf::from)
            .filter(|path| path.is_absolute())
    };
    let below_home = |path: &str| home.map(|home| home.join(path));
    let cargo = set("CARGO_HOME").or_else(|| below_home(".cargo"));
    let sccache = set("SCCACHE_DIR").or_else(|| {
        set("XDG_CACHE_HOME")
            .or_else(|| below_home(".cache"))
            .map(|cache| cache.join("sccache"))
    });
    [
        cargo.as_ref().map(|cargo| cargo.join("registry")),
        cargo.as_ref().map(|cargo| cargo.join("git")),
        sccache,
        set("BUN_INSTALL_CACHE_DIR").or_else(|| below_home(".bun/install/cache")),
    ]
    .into_iter()
    .flatten()
    .collect()
}

/// The folders of `dirs` that a command can be given as writable now: each one that is a folder, after the runner made a missing one whose parent folder exists, as the tool would on its first use, which the command itself may not do. Landlock refuses a rule for a path that is not there. Blocking.
pub fn ready_cache_dirs(dirs: &[PathBuf]) -> Vec<PathBuf> {
    dirs.iter()
        .filter(|dir| {
            if !dir.exists() && dir.parent().is_some_and(Path::is_dir) {
                let _ = std::fs::create_dir(dir);
            }
            dir.is_dir()
        })
        .cloned()
        .collect()
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Ended {
    Exited(i32),
    /// The signal that ended `sh` itself.
    Signaled(i32),
    TimedOut,
    Aborted,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ShellOutcome {
    pub ended: Ended,
    pub confinement: Confinement,
    pub output: Output,
}

/// The output of a command, standard output and standard error in the order written.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Output {
    /// The whole output when it fits the limit, else its first half.
    pub head: String,
    /// The last half when the output is longer than the limit.
    pub tail: Option<String>,
    /// The bytes between `head` and `tail`.
    pub omitted_bytes: u64,
    /// The file in the private temporary folder that keeps the whole output.
    pub file: PathBuf,
}

impl Output {
    /// The output as a tool returns it, with a line between head and tail that names the file of the whole output and how to read it: the file is in the worker's private temporary folder, which only its shell reads.
    pub fn text(&self) -> String {
        match &self.tail {
            None => self.head.clone(),
            Some(tail) => format!(
                "{}\n[{} bytes left out; read the whole output with the shell, such as sed -n '1,400p' {}]\n{tail}",
                self.head,
                self.omitted_bytes,
                self.file.display()
            ),
        }
    }
}

#[derive(Debug, Error)]
pub enum ConfineError {
    #[error("cannot prepare the shell command: {0}")]
    Prepare(io::Error),
    #[error("cannot build the Landlock rules: {0}")]
    Rules(String),
    #[error("cannot start sh: {0}")]
    Spawn(io::Error),
    #[error("cannot wait for sh: {0}")]
    Wait(io::Error),
    #[error("cannot read the output: {0}")]
    Output(io::Error),
    #[error("a blocking step of the shell command stopped: {0}")]
    Blocking(#[from] tokio::task::JoinError),
}

/// Runs `sh -c <command>` in its own process group, under Landlock where the host has it, and waits until it ends, its time runs out or `abort` completes. Then it kills the processes of the command that still run: those in its process group, those whose environment still holds the command's [`CALL_ENV`] entry, also after `setsid` or a double fork, every child of the runner that came during the command, and every process below one of them. The runner process is made a child subreaper, so a process whose parent died comes back to it, to be killed and reaped: one started with `setsid env -i` too, once the shell that started it ends. Commands of one runner run one at a time, since a command takes in every process that comes back to the runner while it runs. Without Landlock the command runs unconfined, and the outcome says so.
pub async fn run(
    spec: ShellRun,
    abort: impl Future<Output = ()>,
) -> Result<ShellOutcome, ConfineError> {
    let call = format!(
        "{}-{}",
        std::process::id(),
        CALLS.fetch_add(1, Ordering::Relaxed)
    );
    let marker = call_marker(&call);
    let timeout = spec.timeout;
    let limit = spec.output_limit;
    let (command, confinement, path, file, before) = tokio::task::spawn_blocking(move || {
        prepare(&spec, &call).map(|(command, confinement, path, file)| {
            (command, confinement, path, file, sweep::children())
        })
    })
    .await??;
    sweep::become_subreaper().map_err(ConfineError::Prepare)?;
    let mut child = tokio::process::Command::from(command)
        .kill_on_drop(true)
        .spawn()
        .map_err(ConfineError::Spawn)?;
    let sh = child.id().and_then(|id| i32::try_from(id).ok());
    own(sh, true);
    let group = sh.and_then(Pid::from_raw);
    let mut guard = Leftovers {
        group,
        marker: Some(marker),
        before: before.clone(),
    };
    let ended = tokio::select! {
        status = child.wait() => ended(status.map_err(ConfineError::Wait)?),
        () = tokio::time::sleep(timeout) => Ended::TimedOut,
        () = abort => Ended::Aborted,
    };
    if let Some(group) = group {
        let _ = kill_process_group(group, Signal::KILL);
    }
    if matches!(ended, Ended::TimedOut | Ended::Aborted) {
        child.wait().await.map_err(ConfineError::Wait)?;
    }
    own(sh, false);
    if let Some(marker) = guard.marker.take() {
        let group = group.map(Pid::as_raw_nonzero).map(i32::from);
        tokio::task::spawn_blocking(move || {
            sweep::sweep(&sweep::Targets {
                marker: Some(&marker),
                group,
                strays_except: Some(&before),
                strays_before: None,
                spare: &owned(),
            });
        })
        .await?;
    }
    let output = tokio::task::spawn_blocking(move || read_output(file, &path, limit))
        .await?
        .map_err(ConfineError::Output)?;
    Ok(ShellOutcome {
        ended,
        confinement,
        output,
    })
}

/// Kills every process whose environment holds `RUN_TAG_ENV=<run_tag>`, and every process below one of them, and reaps those that came back to this process; a process that cleared its environment and left that tree is not found. The `sh` of a run in progress is killed but left to that run, which waits for it. It blocks for up to two seconds, so an async caller runs it on a blocking thread. On a system without `/proc` it finds nothing.
pub fn kill_run(run_tag: &str) {
    sweep::sweep(&sweep::Targets {
        marker: Some(&format!("{RUN_TAG_ENV}={run_tag}")),
        group: None,
        strays_except: None,
        strays_before: None,
        spare: &owned(),
    });
}

/// [`kill_run`], and every other child of this process and every process below one: the end of a runner, which leaves nothing that its commands started, also what cleared its environment and came back to it. Blocking, as [`kill_run`].
pub fn end_run(run_tag: &str) {
    sweep::sweep(&sweep::Targets {
        marker: Some(&format!("{RUN_TAG_ENV}={run_tag}")),
        group: None,
        strays_except: Some(&BTreeSet::new()),
        strays_before: None,
        spare: &owned(),
    });
}

/// Marks every descriptor from 3 up that this process inherited close-on-exec. Landlock checks a file when it is opened, so a descriptor that a confined command inherits open for writing would pass it by. Call it at the start of a runner, before any command runs. Errors are left out: a descriptor that closed meanwhile has nothing to mark.
pub fn close_inherited_on_exec() {
    let dir = if cfg!(target_os = "linux") {
        "/proc/self/fd"
    } else {
        "/dev/fd"
    };
    let Ok(entries) = std::fs::read_dir(dir) else {
        return;
    };
    // The list is read whole first, so the descriptor of the listing is closed before any mark.
    let fds: Vec<i32> = entries
        .filter_map(Result::ok)
        .filter_map(|entry| entry.file_name().to_str()?.parse().ok())
        .filter(|fd| *fd >= 3)
        .collect();
    for fd in fds {
        // SAFETY: `fd` is only passed to `fcntl`, which reads and sets its flags and never closes it or reads its file; an fd that closed since the listing gives `EBADF`, which is ignored.
        let borrowed = unsafe { rustix::fd::BorrowedFd::borrow_raw(fd) };
        if let Ok(flags) = rustix::io::fcntl_getfd(borrowed) {
            let _ = rustix::io::fcntl_setfd(borrowed, flags | rustix::io::FdFlags::CLOEXEC);
        }
    }
}

/// Stops what a dropped run left: the group at once, the rest on a thread of its own, since a drop cannot wait.
struct Leftovers {
    group: Option<Pid>,
    marker: Option<String>,
    /// The runner's children before the command started.
    before: BTreeSet<i32>,
}

impl Drop for Leftovers {
    fn drop(&mut self) {
        let Some(marker) = self.marker.take() else {
            return;
        };
        let group = self.group;
        if let Some(group) = group {
            let _ = kill_process_group(group, Signal::KILL);
        }
        // `sh` itself is tokio's child, which tokio reaps.
        let sh = group.map(Pid::as_raw_nonzero).map(i32::from);
        let before = std::mem::take(&mut self.before);
        // The sweep runs beside the runner, which may start a child meanwhile, such as the next command's shell; without a clock it takes no stray.
        let until = sweep::now_ticks().unwrap_or(0);
        let _ = std::thread::Builder::new()
            .name("fold-shell-sweep".to_owned())
            .spawn(move || {
                let mut spare = owned();
                spare.extend(sh);
                sweep::sweep(&sweep::Targets {
                    marker: Some(&marker),
                    group: sh,
                    strays_except: Some(&before),
                    strays_before: Some(until),
                    spare: &spare,
                });
            });
    }
}

fn call_marker(call: &str) -> String {
    format!("{CALL_ENV}={call}")
}

fn ended(status: ExitStatus) -> Ended {
    match (status.code(), status.signal()) {
        (Some(code), _) => Ended::Exited(code),
        (None, Some(signal)) => Ended::Signaled(signal),
        (None, None) => Ended::Exited(-1),
    }
}

/// The command, ready to spawn, with its output file: the file is opened here, so the confined command writes to it through the descriptor it inherits.
/// The command, how far it is confined, and the file of its output with the path of that file. The private temporary folder is writable for every command, so a command can leave a link under the name of a later command's output: the runner, which is not confined, removes what is there and makes the file new, never through a link, and reads the output back through the same handle.
fn prepare(
    spec: &ShellRun,
    call: &str,
) -> Result<(Command, Confinement, PathBuf, File), ConfineError> {
    std::fs::create_dir_all(&spec.tmp).map_err(ConfineError::Prepare)?;
    let path = spec.tmp.join(format!("shell-{call}.out"));
    match std::fs::remove_file(&path) {
        Ok(()) => {}
        Err(error) if error.kind() == io::ErrorKind::NotFound => {}
        Err(error) => return Err(ConfineError::Prepare(error)),
    }
    let file = std::fs::OpenOptions::new()
        .read(true)
        .write(true)
        .create_new(true)
        .mode(0o600)
        .open(&path)
        .map_err(ConfineError::Prepare)?;
    let output = file.try_clone().map_err(ConfineError::Prepare)?;
    let stdout = file.try_clone().map_err(ConfineError::Prepare)?;
    let mut command = Command::new("sh");
    command
        .arg("-c")
        .arg(&spec.command)
        .current_dir(&spec.cwd)
        .env_clear()
        .envs(spec.env.iter().map(|(name, value)| (name, value)))
        .env("TMPDIR", &spec.tmp)
        .env(RUN_TAG_ENV, &spec.run_tag)
        .env(CALL_ENV, call)
        .stdin(Stdio::null())
        .stdout(stdout)
        .stderr(file)
        .process_group(0);
    let confinement = confinement();
    #[cfg(target_os = "linux")]
    if matches!(confinement, Confinement::Landlock { .. }) {
        let writable: Vec<&Path> = spec
            .writable
            .iter()
            .map(PathBuf::as_path)
            .chain([spec.tmp.as_path(), Path::new("/dev/null")])
            .collect();
        let restrict = landlock::restriction(&writable)?;
        // SAFETY: the closure runs in the forked child before exec. It only calls `prctl` and `landlock_restrict_self`, closes the ruleset descriptor and builds its error from an errno, so it neither allocates nor takes a lock; the ruleset and every path descriptor were opened before the fork.
        unsafe {
            command.pre_exec(restrict);
        }
    }
    Ok((command, confinement, path, output))
}

/// The output in `file`, whole when it fits `limit` bytes, else its first and last halves cut at character boundaries. `path` is where the file is.
fn read_output(mut file: File, path: &Path, limit: usize) -> io::Result<Output> {
    file.seek(SeekFrom::Start(0))?;
    let total = file.metadata()?.len();
    let limit = u64::try_from(limit).unwrap_or(u64::MAX);
    if total <= limit {
        let mut bytes = Vec::new();
        file.read_to_end(&mut bytes)?;
        return Ok(Output {
            head: String::from_utf8_lossy(&bytes).into_owned(),
            tail: None,
            omitted_bytes: 0,
            file: path.to_path_buf(),
        });
    }
    let half = limit / 2;
    let mut head = Vec::new();
    file.by_ref().take(half).read_to_end(&mut head)?;
    file.seek(SeekFrom::Start(total - half))?;
    let mut tail = Vec::new();
    file.read_to_end(&mut tail)?;
    let head = whole_chars_head(&head);
    let tail = whole_chars_tail(&tail);
    let kept = u64::try_from(head.len() + tail.len()).unwrap_or(total);
    Ok(Output {
        head: String::from_utf8_lossy(head).into_owned(),
        tail: Some(String::from_utf8_lossy(tail).into_owned()),
        omitted_bytes: total.saturating_sub(kept),
        file: path.to_path_buf(),
    })
}

/// `bytes` without a character cut at its end.
fn whole_chars_head(bytes: &[u8]) -> &[u8] {
    match std::str::from_utf8(bytes) {
        Err(error) if error.error_len().is_none() => {
            bytes.get(..error.valid_up_to()).unwrap_or(bytes)
        }
        _ => bytes,
    }
}

/// `bytes` without the continuation bytes of a character cut at its start.
fn whole_chars_tail(bytes: &[u8]) -> &[u8] {
    let cut = bytes
        .iter()
        .take(3)
        .take_while(|byte| (0x80..0xC0).contains(*byte))
        .count();
    bytes.get(cut..).unwrap_or(bytes)
}
