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

/// One shell command and the bounds it runs in.
#[derive(Debug, Clone)]
pub struct ShellRun {
    pub command: String,
    pub cwd: PathBuf,
    /// The whole environment of the command; the runner's own does not reach it.
    pub env: Vec<(OsString, OsString)>,
    /// The worker's private temporary folder, made when missing: the command's `TMPDIR`, and the place of the whole output of each command.
    pub tmp: PathBuf,
    pub timeout: Duration,
    /// The value of [`RUN_TAG_ENV`].
    pub run_tag: String,
    /// The most output bytes the outcome holds; a longer output keeps its head and tail.
    pub output_limit: usize,
}

impl ShellRun {
    /// A run with an empty environment, [`DEFAULT_TIMEOUT`] and [`DEFAULT_OUTPUT_LIMIT`].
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
            tmp: tmp.into(),
            timeout: DEFAULT_TIMEOUT,
            run_tag: run_tag.into(),
            output_limit: DEFAULT_OUTPUT_LIMIT,
        }
    }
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
pub enum RunError {
    #[error("cannot prepare the shell command: {0}")]
    Prepare(io::Error),
    #[error("cannot start sh: {0}")]
    Spawn(io::Error),
    #[error("cannot wait for sh: {0}")]
    Wait(io::Error),
    #[error("cannot read the output: {0}")]
    Output(io::Error),
    #[error("a blocking step of the shell command stopped: {0}")]
    Blocking(#[from] tokio::task::JoinError),
}

/// Runs `sh -c <command>` in its own process group and waits until it ends, its time runs out or `abort` completes. Then it kills the processes of the command that still run: those in its process group, those whose environment still holds the command's [`CALL_ENV`] entry, also after `setsid` or a double fork, every child of the runner that came during the command, and every process below one of them. The runner process is made a child subreaper, so a process whose parent died comes back to it, to be killed and reaped: one started with `setsid env -i` too, once the shell that started it ends. Commands of one runner run one at a time, since a command takes in every process that comes back to the runner while it runs.
pub async fn run(
    spec: ShellRun,
    abort: impl Future<Output = ()>,
) -> Result<ShellOutcome, RunError> {
    let call = format!(
        "{}-{}",
        std::process::id(),
        CALLS.fetch_add(1, Ordering::Relaxed)
    );
    let marker = call_marker(&call);
    let timeout = spec.timeout;
    let limit = spec.output_limit;
    let (command, path, file, before) = tokio::task::spawn_blocking(move || {
        prepare(&spec, &call).map(|(command, path, file)| (command, path, file, sweep::children()))
    })
    .await??;
    sweep::become_subreaper().map_err(RunError::Prepare)?;
    let mut child = tokio::process::Command::from(command)
        .kill_on_drop(true)
        .spawn()
        .map_err(RunError::Spawn)?;
    let sh = child.id().and_then(|id| i32::try_from(id).ok());
    own(sh, true);
    let group = sh.and_then(Pid::from_raw);
    let mut guard = Leftovers {
        group,
        marker: Some(marker),
        before: before.clone(),
    };
    let ended = tokio::select! {
        status = child.wait() => ended(status.map_err(RunError::Wait)?),
        () = tokio::time::sleep(timeout) => Ended::TimedOut,
        () = abort => Ended::Aborted,
    };
    if let Some(group) = group {
        let _ = kill_process_group(group, Signal::KILL);
    }
    if matches!(ended, Ended::TimedOut | Ended::Aborted) {
        child.wait().await.map_err(RunError::Wait)?;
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
        .map_err(RunError::Output)?;
    Ok(ShellOutcome { ended, output })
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

/// Marks every descriptor from 3 up that this process inherited close-on-exec, so no shell command gets a descriptor that the runner inherited from the process that started it. Call it at the start of a runner, before any command runs. Errors are left out: a descriptor that closed meanwhile has nothing to mark.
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

/// The command, ready to spawn, and the file of its output with the path of that file. The command writes its output through the descriptor it inherits. Every command can write in the private temporary folder, so a command can leave a link under the name of a later command's output: the runner removes what is there and makes the file new, never through a link, and reads the output back through the same handle.
fn prepare(spec: &ShellRun, call: &str) -> Result<(Command, PathBuf, File), RunError> {
    std::fs::create_dir_all(&spec.tmp).map_err(RunError::Prepare)?;
    let path = spec.tmp.join(format!("shell-{call}.out"));
    match std::fs::remove_file(&path) {
        Ok(()) => {}
        Err(error) if error.kind() == io::ErrorKind::NotFound => {}
        Err(error) => return Err(RunError::Prepare(error)),
    }
    let file = std::fs::OpenOptions::new()
        .read(true)
        .write(true)
        .create_new(true)
        .mode(0o600)
        .open(&path)
        .map_err(RunError::Prepare)?;
    let output = file.try_clone().map_err(RunError::Prepare)?;
    let stdout = file.try_clone().map_err(RunError::Prepare)?;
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
    Ok((command, path, output))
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
