use std::ffi::OsStr;
use std::fmt;
use std::fs::File;
use std::io::{self, Read};
use std::os::unix::fs::FileExt;
use std::os::unix::process::CommandExt;
use std::path::{Path, PathBuf};
use std::process::{Child, Command, ExitStatus, Stdio};
use std::str::FromStr;
use std::sync::mpsc;
use std::time::{Duration, Instant};

use fold_core::git_failure;
use fold_core::{FoldError, codes};
use serde_json::json;

use crate::git_discovery::{self, ACROSS_FILESYSTEM, CEILING_DIRECTORIES, Discovery, Enclosing};

/// Variables through which a parent Git process, such as a hook that runs fold, would point every command at its own repository instead of the one `-C` names.
const REPOSITORY_VARIABLES: &[&str] = &[
    "GIT_ALTERNATE_OBJECT_DIRECTORIES",
    "GIT_COMMON_DIR",
    "GIT_DIR",
    "GIT_INDEX_FILE",
    "GIT_NAMESPACE",
    "GIT_OBJECT_DIRECTORY",
    "GIT_PREFIX",
    "GIT_WORK_TREE",
];

/// The `git` program, found on `PATH` unless a path is given. fold needs it for the project's own Git history, a Git import, `fld remote` and push and pull. Arguments go to the process directly, never through a shell.
#[derive(Debug, Clone)]
pub struct Git {
    program: PathBuf,
    network_timeout: Duration,
    discovery: Discovery,
}

/// How long a Git command that talks to a remote may run before fold kills it.
pub const NETWORK_TIMEOUT: Duration = Duration::from_secs(120);

impl Default for Git {
    fn default() -> Self {
        Self::new("git")
    }
}

impl Git {
    pub fn new(program: impl Into<PathBuf>) -> Self {
        Self {
            program: program.into(),
            network_timeout: NETWORK_TIMEOUT,
            discovery: Discovery::default(),
        }
    }

    /// The same program with the limits that `discovery` sets on how far up a folder [`Self::working_tree_top`] and [`Self::enclosing_repository`] look for a repository.
    pub fn with_discovery(mut self, discovery: Discovery) -> Self {
        self.discovery = discovery;
        self
    }

    /// The same program with another deadline for the commands that talk to a remote.
    pub fn with_network_timeout(mut self, timeout: Duration) -> Self {
        self.network_timeout = timeout;
        self
    }

    /// Runs a command that talks to a remote and kills it, with every process it started, when it outlives the network deadline, so a remote that never answers cannot hold the caller's locks. The standard output is returned when `command` pipes it. The group is only ever signalled while the child is not yet reaped, so its id cannot have passed to another process.
    pub(crate) fn network_run(
        &self,
        mut command: Command,
        what: &'static str,
    ) -> Result<(ExitStatus, Vec<u8>, Stderr), FoldError> {
        command.process_group(0);
        let (mut child, stderr) = Self::spawn(&mut command, what)?;
        let deadline = Instant::now() + self.network_timeout;
        let stdout = match child.stdout.take() {
            None => Vec::new(),
            Some(mut stdout) => {
                let (sender, receiver) = mpsc::channel();
                std::thread::spawn(move || {
                    let mut bytes = Vec::new();
                    let read = stdout.read_to_end(&mut bytes).map(|_| bytes);
                    let _ = sender.send(read);
                });
                // A helper that outlives Git can keep the pipe open, so the output too must arrive before the deadline.
                match receiver.recv_timeout(deadline.saturating_duration_since(Instant::now())) {
                    Ok(Ok(bytes)) => bytes,
                    Ok(Err(error)) => {
                        kill_group(&mut child);
                        return Err(wait_error(&error, what));
                    }
                    Err(_) => {
                        kill_group(&mut child);
                        return Err(timed_out(what, self.network_timeout, &stderr));
                    }
                }
            }
        };
        let status = loop {
            match child.try_wait() {
                Ok(Some(status)) => break status,
                Ok(None) if Instant::now() >= deadline => {
                    kill_group(&mut child);
                    return Err(timed_out(what, self.network_timeout, &stderr));
                }
                Ok(None) => std::thread::sleep(Duration::from_millis(10)),
                Err(error) => {
                    kill_group(&mut child);
                    return Err(wait_error(&error, what));
                }
            }
        };
        Ok((status, stdout, stderr))
    }

    /// The standard output of a network command that must succeed.
    pub(crate) fn network_output<S: AsRef<OsStr>>(
        &self,
        repo: &Path,
        args: &[S],
        what: &'static str,
    ) -> Result<Vec<u8>, FoldError> {
        let mut command = self.command(repo);
        command.args(args).stdout(Stdio::piped());
        let (status, stdout, stderr) = self.network_run(command, what)?;
        if status.success() {
            Ok(stdout)
        } else {
            Err(failed(what, status, &stderr))
        }
    }

    /// The exit status of a network command whose non-zero codes mean different answers.
    pub(crate) fn network_status<S: AsRef<OsStr>>(
        &self,
        repo: &Path,
        args: &[S],
        what: &'static str,
    ) -> Result<(ExitStatus, Stderr), FoldError> {
        let mut command = self.command(repo);
        command.args(args);
        let (status, _, stderr) = self.network_run(command, what)?;
        Ok((status, stderr))
    }

    /// A command that runs in `repo` with no input and its output discarded; a caller that reads the output pipes it. [`Git::spawn`] keeps the standard error.
    pub(crate) fn command(&self, repo: &Path) -> Command {
        let mut command = Command::new(&self.program);
        // `ext::` runs any command it names and `fd::` talks over inherited descriptors. Command-line config outranks every config file and an `insteadOf` rewrite, and `GIT_ALLOW_PROTOCOL` would outrank it, so the variable goes.
        command
            .args([
                "-c",
                "protocol.ext.allow=never",
                "-c",
                "protocol.fd.allow=never",
            ])
            .arg("-C")
            .arg(repo);
        for name in REPOSITORY_VARIABLES {
            command.env_remove(name);
        }
        command.env_remove("GIT_ALLOW_PROTOCOL");
        // A command the daemon runs has nobody to answer a credential prompt, so Git fails instead of waiting.
        command.env("GIT_TERMINAL_PROMPT", "0");
        command
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null());
        command
    }

    /// Starts `command` with its standard error going to an unnamed file, so Git never blocks on a full pipe and a failure can show the end of what Git said.
    pub(crate) fn spawn(
        command: &mut Command,
        what: &'static str,
    ) -> Result<(Child, Stderr), FoldError> {
        let stderr = Stderr::attach(command);
        let child = command.spawn().map_err(|error| spawn_error(&error, what))?;
        Ok((child, stderr))
    }

    /// The standard output of a command that must succeed.
    pub(crate) fn output<S: AsRef<OsStr>>(
        &self,
        repo: &Path,
        args: &[S],
        what: &'static str,
    ) -> Result<Vec<u8>, FoldError> {
        let mut command = self.command(repo);
        command.args(args).stdout(Stdio::piped());
        let (child, stderr) = Self::spawn(&mut command, what)?;
        let output = child
            .wait_with_output()
            .map_err(|error| wait_error(&error, what))?;
        if output.status.success() {
            Ok(output.stdout)
        } else {
            Err(failed(what, output.status, &stderr))
        }
    }

    /// The exit status of a command whose non-zero codes mean different answers.
    pub(crate) fn status<S: AsRef<OsStr>>(
        &self,
        repo: &Path,
        args: &[S],
        what: &'static str,
    ) -> Result<(ExitStatus, Stderr), FoldError> {
        let mut command = self.command(repo);
        command.args(args);
        let (mut child, stderr) = Self::spawn(&mut command, what)?;
        let status = child.wait().map_err(|error| wait_error(&error, what))?;
        Ok((status, stderr))
    }

    /// The standard output of a command that exits 0, or `None` when it exits 1, which the queries that use it give for an answer of "none"; any other exit is a failure.
    pub(crate) fn output_or_none<S: AsRef<OsStr>>(
        &self,
        repo: &Path,
        args: &[S],
        what: &'static str,
    ) -> Result<Option<Vec<u8>>, FoldError> {
        let mut command = self.command(repo);
        command.args(args).stdout(Stdio::piped());
        let (child, stderr) = Self::spawn(&mut command, what)?;
        let output = child
            .wait_with_output()
            .map_err(|error| wait_error(&error, what))?;
        match output.status.code() {
            Some(0) => Ok(Some(output.stdout)),
            Some(1) => Ok(None),
            _ => Err(failed(what, output.status, &stderr)),
        }
    }

    /// True when a check exits 0 and false when it exits 1; any other exit is a failure.
    pub(crate) fn check<S: AsRef<OsStr>>(
        &self,
        repo: &Path,
        args: &[S],
        what: &'static str,
    ) -> Result<bool, FoldError> {
        let (status, stderr) = self.status(repo, args, what)?;
        match status.code() {
            Some(0) => Ok(true),
            Some(1) => Ok(false),
            _ => Err(failed(what, status, &stderr)),
        }
    }

    /// Whether a command exits zero, for the queries whose failure is the answer.
    pub(crate) fn succeeds<S: AsRef<OsStr>>(
        &self,
        repo: &Path,
        args: &[S],
        what: &'static str,
    ) -> Result<bool, FoldError> {
        Ok(self.status(repo, args, what)?.0.success())
    }

    /// The commit `rev` names in `repo`.
    pub fn resolve_commit(&self, repo: &Path, rev: &str) -> Result<CommitId, FoldError> {
        check_rev(rev)?;
        let spec = format!("{rev}^{{commit}}");
        let out = self.output(
            repo,
            &[
                "rev-parse",
                "--verify",
                "--quiet",
                "--end-of-options",
                &spec,
            ],
            "rev-parse",
        )?;
        parse_commit_line(&out, "rev-parse")
    }

    /// The commit `refname` points to, or `None` when the ref does not exist.
    pub fn ref_commit(&self, repo: &Path, refname: &str) -> Result<Option<CommitId>, FoldError> {
        check_rev(refname)?;
        self.output_or_none(
            repo,
            &[
                "rev-parse",
                "--verify",
                "--quiet",
                "--end-of-options",
                refname,
            ],
            "rev-parse",
        )?
        .map(|out| parse_commit_line(&out, "rev-parse"))
        .transpose()
    }

    /// Whether a ref of `repo` names a commit.
    pub fn has_commits(&self, repo: &Path) -> Result<bool, FoldError> {
        let out = self.output(repo, &["rev-list", "-n", "1", "--all"], "rev-list")?;
        Ok(!out.is_empty())
    }

    /// Whether `repo` holds `commit` as a commit object.
    pub fn has_commit(&self, repo: &Path, commit: &CommitId) -> Result<bool, FoldError> {
        let spec = format!("{commit}^{{commit}}");
        self.succeeds(repo, &["cat-file", "-e", &spec], "cat-file")
    }

    /// The repository whose top `dir` is, the working tree of one or the directory of a bare one, or `None` when `dir` is not such a top. fold reads and writes SHA-1 repositories only, so any other object format is refused with `invalid_request`.
    pub fn repository(&self, dir: &Path) -> Result<Option<Repository>, FoldError> {
        let Ok(top) = std::fs::canonicalize(dir) else {
            return Ok(None);
        };
        let Some(out) = self.query(
            dir,
            &[
                "rev-parse",
                "--is-bare-repository",
                "--show-object-format",
                "--absolute-git-dir",
            ],
        )?
        else {
            return Ok(None);
        };
        let mut lines = out.splitn(3, '\n');
        let (Some(bare), Some(format), Some(git_dir)) = (lines.next(), lines.next(), lines.next())
        else {
            return Err(unexpected_output("rev-parse"));
        };
        let bare = bare == "true";
        let found = if bare {
            Some(git_dir.trim_end_matches('\n').to_owned())
        } else {
            self.query(dir, &["rev-parse", "--show-toplevel"])?
        };
        let is_top = found.is_some_and(|found| {
            std::fs::canonicalize(found.trim_end_matches('\n')).is_ok_and(|found| found == top)
        });
        if !is_top {
            return Ok(None);
        }
        if format != "sha1" {
            return Err(FoldError::new(
                codes::INVALID_REQUEST,
                format!(
                    "{} uses {format} object ids, and fold reads and writes SHA-1 Git repositories only",
                    dir.display()
                ),
            )
            .with_hint("use a repository created with --object-format=sha1")
            .with_details([("object_format", json!(format))]));
        }
        Ok(Some(Repository { bare }))
    }

    /// Whether a working tree of `repo`, the main one or a linked one, has `refname` checked out.
    pub fn checked_out(&self, repo: &Path, refname: &str) -> Result<bool, FoldError> {
        let out = self.output(repo, &["worktree", "list", "--porcelain", "-z"], "worktree")?;
        let wanted = format!("branch {refname}");
        Ok(out
            .split(|&byte| byte == 0)
            .any(|field| field == wanted.as_bytes()))
    }

    /// Creates a bare SHA-1 repository in `dir` whose unborn `HEAD` names `branch`, whatever the user's defaults are. Bare, because a branch that is checked out would keep its old files in the working tree when fold moves it.
    pub fn init_bare(&self, dir: &Path, branch: &str) -> Result<(), FoldError> {
        check_rev(branch)?;
        let initial = format!("--initial-branch={branch}");
        self.output(
            dir,
            &[
                "init",
                "--quiet",
                "--bare",
                "--object-format=sha1",
                &initial,
            ],
            "init",
        )?;
        Ok(())
    }

    /// Creates a SHA-1 repository whose working tree is `dir`, with an unborn `HEAD` on `branch`, whatever the user's defaults are.
    pub fn init_checkout(&self, dir: &Path, branch: &str) -> Result<(), FoldError> {
        check_rev(branch)?;
        let initial = format!("--initial-branch={branch}");
        self.output(
            dir,
            &["init", "--quiet", "--object-format=sha1", &initial],
            "init",
        )?;
        Ok(())
    }

    /// The value Git resolves for a config key in `repo`, from the repository, global and system files and their includes, or `None` when no value is set.
    pub fn config_get(&self, repo: &Path, key: &str) -> Result<Option<String>, FoldError> {
        let bytes = self.output_or_none(repo, &["config", "--get", "--", key], "config")?;
        Ok(bytes.map(|bytes| {
            String::from_utf8_lossy(&bytes)
                .trim_end_matches(['\n', '\r'])
                .to_owned()
        }))
    }

    /// Sets a config key in the repository's own `.git/config`, never in a global file.
    pub fn config_set_local(&self, repo: &Path, key: &str, value: &str) -> Result<(), FoldError> {
        self.output(repo, &["config", "--local", "--", key, value], "config")?;
        Ok(())
    }

    /// The top of the working tree that holds `dir`, `dir` itself or a folder above it, or `None` when no repository's working tree holds it, as `git` finds it within the limits of the program's [`Discovery`].
    pub fn working_tree_top(&self, dir: &Path) -> Result<Option<PathBuf>, FoldError> {
        Ok(Self::run_query(
            self.discovery_command(dir),
            &["rev-parse", "--show-toplevel"],
        )?
        .map(|top| PathBuf::from(top.trim_end_matches('\n')))
        .filter(|top| !top.as_os_str().is_empty()))
    }

    /// The repository that holds `dir`, as `git` finds it within the limits of the program's [`Discovery`], or, when `git` finds none or is not on `PATH`, as the folders' `.git` entries show it. `git` also exits non-zero inside a repository that it refuses to read, such as one that another user owns, and that repository still holds `dir`. A missing `git` is `git_not_found` when `needs_git`.
    pub fn enclosing_repository(
        &self,
        dir: &Path,
        needs_git: bool,
    ) -> Result<Option<Enclosing>, FoldError> {
        match self.git_enclosing(dir) {
            Ok(Some(found)) => Ok(Some(found)),
            Ok(None) => Ok(git_discovery::enclosing(dir, &self.discovery)),
            Err(error) if !needs_git && error.code() == codes::GIT_NOT_FOUND => {
                Ok(git_discovery::enclosing(dir, &self.discovery))
            }
            Err(error) => Err(error),
        }
    }

    /// The repository that holds `dir` as `git` alone finds it.
    pub(crate) fn git_enclosing(&self, dir: &Path) -> Result<Option<Enclosing>, FoldError> {
        let Some(out) = Self::run_query(
            self.discovery_command(dir),
            &["rev-parse", "--is-inside-git-dir", "--absolute-git-dir"],
        )?
        else {
            return Ok(None);
        };
        let Some(("true", git_dir)) = out.split_once('\n') else {
            return Ok(self.working_tree_top(dir)?.map(Enclosing::WorkingTree));
        };
        Ok(Some(Enclosing::GitDirectory(PathBuf::from(
            git_dir.trim_end_matches('\n'),
        ))))
    }

    /// A command that looks for the repository around `dir` within the limits of the program's [`Discovery`]; a limit the program has none of is removed from the environment.
    fn discovery_command(&self, dir: &Path) -> Command {
        let mut command = self.command(dir);
        for (name, value) in [
            (CEILING_DIRECTORIES, &self.discovery.ceiling_directories),
            (ACROSS_FILESYSTEM, &self.discovery.across_filesystem),
        ] {
            match value {
                Some(value) => command.env(name, value),
                None => command.env_remove(name),
            };
        }
        command
    }

    /// The UTF-8 standard output of a query, or `None` when it exits non-zero, for the questions a failure answers.
    fn query(&self, dir: &Path, args: &[&str]) -> Result<Option<String>, FoldError> {
        Self::run_query(self.command(dir), args)
    }

    fn run_query(mut command: Command, args: &[&str]) -> Result<Option<String>, FoldError> {
        command.args(args).stdout(Stdio::piped());
        let (child, _) = Self::spawn(&mut command, "rev-parse")?;
        let output = child
            .wait_with_output()
            .map_err(|error| wait_error(&error, "rev-parse"))?;
        // A non-zero exit is the answer "no repository" here, so its message is not kept.
        if !output.status.success() {
            return Ok(None);
        }
        String::from_utf8(output.stdout)
            .map(Some)
            .map_err(|_| unexpected_output("rev-parse"))
    }
}

/// A repository whose top a path is.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Repository {
    pub bare: bool,
}

/// A Git commit id as 40 lowercase hex digits.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct CommitId(String);

impl CommitId {
    pub fn as_str(&self) -> &str {
        &self.0
    }
}

impl FromStr for CommitId {
    type Err = FoldError;

    fn from_str(text: &str) -> Result<Self, Self::Err> {
        if text.len() == 40
            && text
                .bytes()
                .all(|byte| matches!(byte, b'0'..=b'9' | b'a'..=b'f'))
        {
            Ok(Self(text.to_owned()))
        } else {
            Err(FoldError::new(
                codes::INVALID_REQUEST,
                "a Git commit id is 40 lowercase hex digits",
            ))
        }
    }
}

impl fmt::Display for CommitId {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.0)
    }
}

/// A revision or ref name that Git could read as an option is refused before any command runs.
pub(crate) fn check_rev(rev: &str) -> Result<(), FoldError> {
    if rev.is_empty() || rev.starts_with('-') || rev.contains(['\0', '\n']) {
        return Err(FoldError::new(
            codes::INVALID_REQUEST,
            "a Git revision must not be empty, start with `-` or hold a line break",
        )
        .with_details([("rev", json!(rev))]));
    }
    Ok(())
}

fn parse_commit_line(out: &[u8], what: &'static str) -> Result<CommitId, FoldError> {
    std::str::from_utf8(out)
        .ok()
        .and_then(|text| text.strip_suffix('\n'))
        .and_then(|text| text.parse().ok())
        .ok_or_else(|| unexpected_output(what))
}

pub(crate) fn unexpected_output(what: &'static str) -> FoldError {
    FoldError::new(
        codes::GIT_FAILED,
        format!("git {what} gave output fold cannot read"),
    )
    .with_details([("command", json!(what))])
}

fn kill_group(child: &mut Child) {
    if let Ok(pid) = i32::try_from(child.id())
        && pid > 1
    {
        // SAFETY: `kill` takes plain integers and touches no memory. The child leads its own process group (`process_group(0)`), and every caller signals before it reaps the child, so the group id is still the child's own and `-pid` reaches it and the helpers it started and nothing else. `pid > 1`, so `-pid` never means every process.
        unsafe {
            libc::kill(-pid, libc::SIGKILL);
        }
    }
    let _ = child.kill();
    let _ = child.wait();
}

fn timed_out(what: &'static str, limit: Duration, stderr: &Stderr) -> FoldError {
    let kept = git_failure::tail(&stderr.read());
    let mut message = format!(
        "git {what} did not finish within {} seconds",
        limit.as_secs()
    );
    if !kept.is_empty() {
        message.push_str(":\n");
        message.push_str(&kept);
    }
    FoldError::new(codes::GIT_FAILED, message)
        .with_hint("check that the remote is reachable, then try again")
        .with_details([("command", json!(what)), ("timed_out", json!(true))])
}

/// The error of a Git command that exited with `status`. The end of Git's standard error, with credentials removed, goes into the message; a cause that fold names gets its own code and hint, any other failure keeps `git_failed`.
pub(crate) fn failed(what: &'static str, status: ExitStatus, stderr: &Stderr) -> FoldError {
    failure(what, status, &stderr.read(), daemon_user().as_deref())
}

fn failure(what: &'static str, status: ExitStatus, raw: &str, user: Option<&str>) -> FoldError {
    let kept = git_failure::tail(raw);
    let details = [("command", json!(what)), ("status", json!(status.code()))];
    let error = match git_failure::classify(raw) {
        Some(cause) => FoldError::new(
            cause.code(),
            with_tail(format!("git {what} failed: {}", cause.summary()), &kept),
        )
        .with_hint(cause.hint(user)),
        None => FoldError::new(
            codes::GIT_FAILED,
            with_tail(format!("git {what} failed ({status})"), &kept),
        )
        .with_hint("run the same git command in the repository to see why"),
    };
    error.with_details(details)
}

fn with_tail(mut message: String, kept: &str) -> String {
    if !kept.is_empty() {
        message.push_str(":\n");
        message.push_str(kept);
    }
    message
}

/// The user the daemon runs as, whose SSH key and `known_hosts` file Git uses: `USER`, else `LOGNAME`, of the daemon process, or `None` when both are absent or empty.
pub fn daemon_user() -> Option<String> {
    ["USER", "LOGNAME"]
        .iter()
        .find_map(|name| std::env::var(name).ok().filter(|value| !value.is_empty()))
}

/// How much of the end of Git's standard error is read back from the file.
const STDERR_READ_BYTES: u64 = 64 * 1024;

/// The standard error of one Git command, in an unnamed file that the command writes to. When no file can be made, Git's message is lost and a failure shows its status only.
pub(crate) struct Stderr(Option<File>);

impl Stderr {
    fn attach(command: &mut Command) -> Self {
        let made = tempfile::tempfile().and_then(|file| Ok((file.try_clone()?, file)));
        match made {
            Ok((kept, given)) => {
                command.stderr(Stdio::from(given));
                Self(Some(kept))
            }
            Err(_) => Self(None),
        }
    }

    /// The whole lines in the last [`STDERR_READ_BYTES`] bytes as text. A line the read starts inside is left out, because redaction cannot recognise a credential whose start is cut off. The command and the reader share one offset, so the read is positional.
    fn read(&self) -> String {
        let Some(file) = &self.0 else {
            return String::new();
        };
        let Ok(length) = file.metadata().map(|meta| meta.len()) else {
            return String::new();
        };
        let start = length.saturating_sub(STDERR_READ_BYTES);
        let mut bytes = vec![0; usize::try_from(length - start).unwrap_or(0)];
        if file.read_exact_at(&mut bytes, start).is_err() {
            return String::new();
        }
        let whole = if start == 0 {
            &bytes[..]
        } else {
            match bytes.iter().position(|&byte| byte == b'\n') {
                Some(end) => &bytes[end + 1..],
                None => &[],
            }
        };
        String::from_utf8_lossy(whole).into_owned()
    }
}

fn spawn_error(error: &io::Error, what: &'static str) -> FoldError {
    if error.kind() == io::ErrorKind::NotFound {
        FoldError::new(codes::GIT_NOT_FOUND, "the git program is not on PATH")
            .with_hint("install Git or add it to PATH")
    } else {
        FoldError::new(
            codes::GIT_FAILED,
            format!("cannot start git {what}: {}", error.kind()),
        )
        .with_details([("command", json!(what))])
    }
}

pub(crate) fn wait_error(error: &io::Error, what: &'static str) -> FoldError {
    FoldError::new(
        codes::GIT_FAILED,
        format!("lost git {what}: {}", error.kind()),
    )
    .with_details([("command", json!(what))])
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_commit_id_is_forty_lowercase_hex_digits() {
        let id: CommitId = "0123456789abcdef0123456789abcdef01234567".parse().unwrap();
        assert_eq!(id.to_string(), "0123456789abcdef0123456789abcdef01234567");
        assert_eq!(id.as_str().len(), 40);
        for bad in [
            "",
            "0123",
            &"A".repeat(40),
            &"g".repeat(40),
            &"a".repeat(41),
        ] {
            assert_eq!(
                bad.parse::<CommitId>().unwrap_err().code(),
                codes::INVALID_REQUEST
            );
        }
    }

    #[test]
    fn revisions_that_read_as_options_are_refused() {
        for bad in ["", "-x", "--upload-pack=x", "a\nb", "a\0b"] {
            assert_eq!(check_rev(bad).unwrap_err().code(), codes::INVALID_REQUEST);
        }
        assert!(check_rev("HEAD~1").is_ok());
    }

    #[test]
    fn output_lines_must_hold_one_commit() {
        let line = b"0123456789abcdef0123456789abcdef01234567\n";
        assert!(parse_commit_line(line, "x").is_ok());
        for bad in [
            &b"0123456789abcdef0123456789abcdef01234567"[..],
            b"\xff\n",
            b"x\n",
        ] {
            assert_eq!(
                parse_commit_line(bad, "x").unwrap_err().code(),
                codes::GIT_FAILED
            );
        }
    }

    #[test]
    fn a_missing_program_is_git_not_found_and_other_spawn_errors_are_git_failed() {
        let dir = tempfile::tempdir().unwrap();
        let missing = Git::new(dir.path().join("no-git"));
        let error = missing.resolve_commit(dir.path(), "HEAD").unwrap_err();
        assert_eq!(error.code(), codes::GIT_NOT_FOUND);
        // A directory cannot be executed.
        let denied = Git::new(dir.path());
        let error = denied.resolve_commit(dir.path(), "HEAD").unwrap_err();
        assert_eq!(error.code(), codes::GIT_FAILED);
        let lost = wait_error(&io::Error::other("x"), "archive");
        assert_eq!(lost.code(), codes::GIT_FAILED);
    }

    fn exit(code: i32) -> ExitStatus {
        std::os::unix::process::ExitStatusExt::from_raw(code << 8)
    }

    #[test]
    fn a_named_cause_gets_its_code_hint_and_the_end_of_stderr() {
        let stderr = "git@host.example: Permission denied (publickey).\nfatal: Could not read from remote repository.\n";
        let error = failure("push", exit(128), stderr, Some("fold-daemon"));
        assert_eq!(error.code(), codes::GIT_KEY_REFUSED);
        assert!(error.message().contains("the remote refused the SSH key"));
        assert!(error.message().contains("Permission denied (publickey)"));
        assert!(error.hint().unwrap().contains("fold-daemon"));
        assert_eq!(error.details().unwrap()["command"], "push");
        assert_eq!(error.details().unwrap()["status"], 128);
        let error = failure(
            "ls-remote",
            exit(128),
            "Host key verification failed.\n",
            None,
        );
        assert_eq!(error.code(), codes::GIT_HOST_KEY_UNKNOWN);
        let error = failure("fetch", exit(128), "remote: Repository not found.\n", None);
        assert_eq!(error.code(), codes::GIT_REPOSITORY_NOT_FOUND);
        let error = failure(
            "fetch",
            exit(128),
            "ssh: Could not resolve hostname x: Name or service not known\n",
            None,
        );
        assert_eq!(error.code(), codes::GIT_NETWORK_UNREACHABLE);
    }

    #[test]
    fn an_unknown_stderr_keeps_git_failed_and_the_end_of_stderr() {
        let stderr: String = (1..=15).map(|n| format!("note {n}\n")).collect();
        let error = failure("push", exit(1), &stderr, None);
        assert_eq!(error.code(), codes::GIT_FAILED);
        assert!(
            error
                .message()
                .starts_with("git push failed (exit status: 1):\n")
        );
        assert!(error.message().ends_with("note 15"));
        assert!(!error.message().contains("note 5\n"));
        assert_eq!(
            error.hint(),
            Some("run the same git command in the repository to see why")
        );
        let quiet = failure("push", exit(1), "", None);
        assert_eq!(quiet.message(), "git push failed (exit status: 1)");
    }

    #[test]
    fn a_failure_never_shows_credentials() {
        let stderr = "fatal: unable to access 'https://alice:ghp_SECRET9@host.example/a.git/': The requested URL returned error: 403\nAuthorization: Bearer SECRET9\n";
        for status in [exit(128), exit(1)] {
            let error = failure("fetch", status, stderr, None);
            let all = format!("{error} {:?} {:?}", error.hint(), error.details());
            assert!(!all.contains("SECRET9") && !all.contains("alice"), "{all}");
        }
    }

    #[test]
    fn standard_error_is_read_from_the_end_of_the_file() {
        let mut command = Command::new("sh");
        command.args(["-c", "i=0; while [ $i -lt 20000 ]; do echo \"filler line $i\" >&2; i=$((i+1)); done; echo last words >&2; exit 3"]);
        let (mut child, stderr) = Git::spawn(&mut command, "sh").unwrap();
        assert_eq!(child.wait().unwrap().code(), Some(3));
        let text = stderr.read();
        assert!(text.len() <= 64 * 1024);
        assert!(text.ends_with("last words\n"));
        assert!(Stderr(None).read().is_empty());
    }

    #[test]
    fn a_line_the_read_starts_inside_is_left_out() {
        use std::io::Write as _;
        let secret_line = "fatal: https://alice:SECRET9@host.example/x and Bearer SECRET9\n";
        // The read starts in the middle of `secret_line`, after its scheme and its `Bearer`.
        let cut = secret_line.len() - 10;
        let padding = usize::try_from(STDERR_READ_BYTES).unwrap() - (secret_line.len() - cut);
        let mut file = tempfile::tempfile().unwrap();
        file.write_all(secret_line.as_bytes()).unwrap();
        file.write_all(&b"\n".repeat(padding - 11)).unwrap();
        file.write_all(b"last words\n").unwrap();
        let text = Stderr(Some(file)).read();
        assert!(!text.contains("SECRET9"), "{text:?}");
        assert!(text.ends_with("last words\n"));
        assert!(!git_failure::tail(&text).contains("SECRET9"));

        let mut file = tempfile::tempfile().unwrap();
        file.write_all(b"Bearer SECRET9").unwrap();
        // The read starts inside `SECRET9`, and no line ends after it.
        file.write_all(&b" ".repeat(usize::try_from(STDERR_READ_BYTES).unwrap() - 5))
            .unwrap();
        assert!(Stderr(Some(file)).read().is_empty());
    }

    #[test]
    fn commands_never_wait_for_a_credential_prompt() {
        let dir = tempfile::tempdir().unwrap();
        let command = Git::default().command(dir.path());
        let prompt = command
            .get_envs()
            .find(|(name, _)| *name == "GIT_TERMINAL_PROMPT");
        assert_eq!(
            prompt,
            Some((OsStr::new("GIT_TERMINAL_PROMPT"), Some(OsStr::new("0"))))
        );
    }

    #[test]
    fn commands_refuse_the_transports_that_run_commands() {
        let dir = tempfile::tempdir().unwrap();
        let command = Git::default().command(dir.path());
        let args: Vec<_> = command.get_args().collect();
        assert_eq!(
            args[..4],
            [
                "-c",
                "protocol.ext.allow=never",
                "-c",
                "protocol.fd.allow=never"
            ]
        );
        let allow = command
            .get_envs()
            .find(|(name, _)| *name == "GIT_ALLOW_PROTOCOL");
        assert_eq!(allow, Some((OsStr::new("GIT_ALLOW_PROTOCOL"), None)));
    }

    #[test]
    fn queries_outside_a_repository_answer_no() {
        let dir = tempfile::tempdir().unwrap();
        let git = Git::default();
        assert_eq!(git.repository(dir.path()).unwrap(), None);
        assert_eq!(git.repository(&dir.path().join("absent")).unwrap(), None);
        let error = git.resolve_commit(dir.path(), "HEAD").unwrap_err();
        assert_eq!(error.code(), codes::GIT_FAILED);
        assert_eq!(error.details().unwrap()["command"], "rev-parse");
        assert!(git.ref_commit(dir.path(), "refs/heads/main").is_err());
    }

    fn run(dir: &Path, args: &[&str]) {
        let status = Git::default()
            .command(dir)
            .args(args)
            .env("GIT_CONFIG_GLOBAL", "/dev/null")
            .status()
            .unwrap();
        assert!(status.success(), "git {args:?}");
    }

    #[test]
    fn only_the_top_of_a_sha1_repository_is_a_repository() {
        let dir = tempfile::tempdir().unwrap();
        let git = Git::default();
        let work = dir.path().join("work");
        std::fs::create_dir_all(work.join("sub")).unwrap();
        run(&work, &["init", "--quiet", "--initial-branch=main"]);
        assert_eq!(
            git.repository(&work).unwrap(),
            Some(Repository { bare: false })
        );
        assert_eq!(git.repository(&work.join("sub")).unwrap(), None);
        assert_eq!(git.repository(&work.join(".git")).unwrap(), None);
        let bare = dir.path().join("bare.git");
        std::fs::create_dir(&bare).unwrap();
        git.init_bare(&bare, "main").unwrap();
        assert_eq!(
            git.repository(&bare).unwrap(),
            Some(Repository { bare: true })
        );
        assert!(!git.checked_out(&bare, "refs/heads/main").unwrap());
        assert!(git.checked_out(&work, "refs/heads/main").unwrap());
        assert!(!git.checked_out(&work, "refs/heads/other").unwrap());
        let sha256 = dir.path().join("sha256");
        std::fs::create_dir(&sha256).unwrap();
        run(&sha256, &["init", "--quiet", "--object-format=sha256"]);
        let error = git.repository(&sha256).unwrap_err();
        assert_eq!(error.code(), codes::INVALID_REQUEST);
        assert_eq!(error.details().unwrap()["object_format"], "sha256");
    }
}
