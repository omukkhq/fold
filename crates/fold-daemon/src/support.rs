use std::sync::{LockResult, Mutex, MutexGuard, PoisonError};

use fold_core::{FoldError, codes};

/// Session-specific variables of a Claude Code session, or of the omp main window that `fld omp` starts, that started the daemon. A worker is a session of its own and a check command is no session, so neither gets them. A Claude Code worker that inherits the markers of a parent session runs in the `default` permission mode instead of the `auto` mode fold starts it with, so each of its edits waits for a person.
pub(crate) const SESSION_ENV: [&str; 23] = [
    "CLAUDECODE",
    "CLAUDE_CODE_ENTRYPOINT",
    "CLAUDE_CODE_MESSAGING_SOCKET",
    "CLAUDE_CODE_MESSAGING_TOKEN",
    "CLAUDE_CODE_SSE_PORT",
    "CLAUDE_CODE_SESSION_ID",
    "CLAUDE_CODE_SESSION_ATTENDED",
    "CLAUDE_CODE_CHILD_SESSION",
    "CLAUDE_CODE_CHILD_NOTES_DIR",
    "CLAUDE_CODE_STARTER_READS_FOLDER_SETTINGS",
    "CLAUDE_CODE_EXECPATH",
    "CLAUDE_CODE_HOST_SHORT_TEMP_DIRS",
    "CLAUDE_CODE_PERSONS_COREDUMP_FILTER",
    "CLAUDE_PID",
    "CLAUDE_EFFORT",
    "CLAUDE_JOB_DIR",
    "FOLD_OMP_INBOX",
    "FOLD_OMP_INBOX_KEY",
    "FOLD_OMP_HOST_DIRS",
    "FOLD_OMP_EXTENSION",
    "FOLD_OMP_FLD",
    "FOLD_OMP_SHELL",
    "PI_SHELL_PREFIX",
];

/// The variables a service manager (systemd or launchd) sets for the daemon's unit. A process the daemon starts is not part of the unit, and a `fld serve` it starts would record the service as its starter.
pub(crate) const SERVICE_ENV: [&str; 5] = [
    "FOLD_SERVICE",
    "INVOCATION_ID",
    "JOURNAL_STREAM",
    "MANAGERPID",
    "SYSTEMD_EXEC_PID",
];

/// The name prefixes of the per-session and per-child markers that Claude Code sets besides [`SESSION_ENV`]; a later Claude Code adds more of them.
const SESSION_PREFIXES: [&str; 2] = ["CLAUDE_CODE_SESSION_", "CLAUDE_CODE_CHILD_"];

/// Whether `name` is a variable of the Claude Code session or omp window that started the daemon: one of [`SESSION_ENV`], or a name with one of [`SESSION_PREFIXES`].
pub(crate) fn is_session_variable(name: &str) -> bool {
    SESSION_ENV.contains(&name)
        || SESSION_PREFIXES
            .iter()
            .any(|prefix| name.starts_with(prefix))
}

/// Takes the variables of the Claude Code session and of the service manager that started the daemon out of what `command` inherits.
pub(crate) fn remove_daemon_context(command: &mut tokio::process::Command) {
    for name in SESSION_ENV.iter().chain(&SERVICE_ENV) {
        command.env_remove(name);
    }
    for (name, _) in std::env::vars_os() {
        if name.to_str().is_some_and(is_session_variable) {
            command.env_remove(name);
        }
    }
}

/// The variables that point `git` at a repository whatever folder it runs in.
pub(crate) const GIT_REPO_ENV: [&str; 2] = ["GIT_DIR", "GIT_WORK_TREE"];

/// Stops `git` in `command` from finding a repository at `fold_dir` or above, so in a workspace or a review checkout, which has no `.git` of its own, it fails with "not a git repository" instead of acting on the project's own repository. A repository inside the folder, such as one a test makes, is still found.
pub(crate) fn confine_git(command: &mut tokio::process::Command, fold_dir: &std::path::Path) {
    for name in GIT_REPO_ENV {
        command.env_remove(name);
    }
    command.env("GIT_CEILING_DIRECTORIES", fold_dir);
}

/// Starts the process of `command` `nice` steps below the daemon's own priority, at most at the lowest, 19, so the daemon keeps its own priority while its children run lower; 0 leaves the command as it is. The priority is set in the child before it runs the program, so every process it starts inherits it. A failed read of the daemon's priority or a failed change leaves the child at the daemon's priority and never stops the start.
pub(crate) fn lower_priority(command: &mut tokio::process::Command, nice: u8) {
    if nice == 0 {
        return;
    }
    let Ok(own) = rustix::process::getpriority_process(None) else {
        return;
    };
    let target = own.saturating_add(i32::from(nice)).min(19);
    // SAFETY: the closure runs in the forked child before `exec`. It only makes the `setpriority` system call, which is async-signal-safe, allocates nothing and takes no lock, and it ignores the result, so no state of the parent is touched.
    unsafe {
        command.pre_exec(move || {
            let _ = rustix::process::setpriority_process(None, target);
            Ok(())
        });
    }
}

/// The error for a failed read or write of `.fold/config.toml`.
pub(crate) fn config_io(error: &std::io::Error) -> fold_core::FoldError {
    fold_core::FoldError::new(
        fold_core::codes::WORKSPACE_IO,
        format!("cannot read or write .fold/config.toml: {}", error.kind()),
    )
}

/// What a lock call gives, also when an earlier holder panicked. The state behind every lock of the daemon stays valid after a panic, so the next holder continues instead of the daemon failing for good.
pub(crate) fn unpoisoned<T>(result: LockResult<T>) -> T {
    result.unwrap_or_else(PoisonError::into_inner)
}

/// The guard of `mutex`, as [`unpoisoned`] gives it.
pub(crate) fn lock<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    unpoisoned(mutex.lock())
}

/// Runs `work` on the blocking pool. A panic or a cancelled task is an `internal_error`, never a panic of the caller.
pub(crate) async fn blocking<T: Send + 'static>(
    work: impl FnOnce() -> Result<T, FoldError> + Send + 'static,
) -> Result<T, FoldError> {
    tokio::task::spawn_blocking(work)
        .await
        .unwrap_or_else(|error| {
            Err(FoldError::new(
                codes::INTERNAL_ERROR,
                format!("blocking work stopped: {error}"),
            ))
        })
}

#[cfg(test)]
mod tests {
    use std::sync::Arc;

    use super::*;

    #[test]
    fn a_poisoned_mutex_still_gives_its_value() {
        let mutex = Arc::new(Mutex::new(5));
        let poisoner = Arc::clone(&mutex);
        let _ = std::thread::spawn(move || {
            let _guard = poisoner.lock();
            panic!("the holder panics");
        })
        .join();
        assert!(mutex.is_poisoned());
        assert_eq!(*lock(&mutex), 5);
        let rw = Arc::new(std::sync::RwLock::new(6));
        let poisoner = Arc::clone(&rw);
        let _ = std::thread::spawn(move || {
            let _guard = poisoner.write();
            panic!("the holder panics");
        })
        .join();
        assert!(rw.is_poisoned());
        assert_eq!(*unpoisoned(rw.read()), 6);
    }

    #[tokio::test]
    async fn a_child_inherits_neither_session_nor_service_variables_but_keeps_the_rest() {
        let mut command = tokio::process::Command::new("/usr/bin/env");
        for name in SESSION_ENV.iter().chain(&SERVICE_ENV) {
            command.env(name, "set");
        }
        command.env("HOME", "/home/kept");
        command.env("CLAUDE_CODE_USE_BEDROCK", "1");
        remove_daemon_context(&mut command);
        let output = command.output().await.unwrap();
        let seen = String::from_utf8(output.stdout).unwrap();
        let names: Vec<&str> = seen
            .lines()
            .filter_map(|line| line.split_once('=').map(|(name, _)| name))
            .collect();
        for name in SESSION_ENV.iter().chain(&SERVICE_ENV) {
            assert!(!names.contains(name), "{name}");
        }
        assert!(names.contains(&"PATH"));
        assert!(seen.contains("HOME=/home/kept"));
        assert!(
            seen.contains("CLAUDE_CODE_USE_BEDROCK=1"),
            "a setting of the user's is no session marker"
        );
    }

    #[test]
    fn the_markers_of_a_parent_claude_code_session_are_session_variables() {
        for name in [
            "CLAUDECODE",
            "CLAUDE_CODE_SESSION_ID",
            "CLAUDE_CODE_SESSION_ATTENDED",
            "CLAUDE_CODE_CHILD_SESSION",
            "CLAUDE_CODE_CHILD_NOTES_DIR",
            "CLAUDE_CODE_SESSION_SOMETHING_NEW",
            "CLAUDE_PID",
            "CLAUDE_EFFORT",
        ] {
            assert!(is_session_variable(name), "{name}");
        }
        for name in [
            "CLAUDE_CODE_USE_BEDROCK",
            "CLAUDE_CODE_OAUTH_TOKEN",
            "CLAUDE_CONFIG_DIR",
            "CLAUDE_CODE_DISABLE_ADVISOR_TOOL",
            "HOME",
        ] {
            assert!(!is_session_variable(name), "{name}");
        }
    }

    fn git(dir: &std::path::Path, args: &[&str]) -> std::process::Output {
        std::process::Command::new("git")
            .args(args)
            .current_dir(dir)
            .env_remove("GIT_CEILING_DIRECTORIES")
            .env_remove("GIT_DIR")
            .env_remove("GIT_WORK_TREE")
            .output()
            .unwrap()
    }

    #[tokio::test]
    async fn git_below_the_fold_folder_finds_no_repository_above_it() {
        let root = tempfile::tempdir().unwrap();
        assert!(git(root.path(), &["init", "-q"]).status.success());
        let fold_dir = root.path().join(".fold");
        let workspace = fold_dir.join("ws/t-1");
        std::fs::create_dir_all(workspace.join("sub")).unwrap();
        let open = git(&workspace, &["rev-parse", "--show-toplevel"]);
        assert!(open.status.success());

        let confined = |dir: &std::path::Path| {
            let mut command = tokio::process::Command::new("git");
            command
                .args(["rev-parse", "--show-toplevel"])
                .current_dir(dir)
                .env("GIT_DIR", root.path().join(".git"))
                .env("GIT_WORK_TREE", root.path());
            confine_git(&mut command, &fold_dir);
            command
        };
        for dir in [workspace.clone(), workspace.join("sub")] {
            let output = confined(&dir).output().await.unwrap();
            assert!(!output.status.success(), "{dir:?}");
            assert!(String::from_utf8_lossy(&output.stderr).contains("not a git repository"));
        }

        let inner = workspace.join("inner");
        std::fs::create_dir_all(&inner).unwrap();
        assert!(git(&inner, &["init", "-q"]).status.success());
        let output = confined(&inner).output().await.unwrap();
        assert!(output.status.success());
        assert_eq!(
            std::path::Path::new(String::from_utf8(output.stdout).unwrap().trim())
                .canonicalize()
                .unwrap(),
            inner.canonicalize().unwrap()
        );
    }

    #[tokio::test]
    async fn blocking_work_gives_its_result_or_an_internal_error() {
        assert_eq!(blocking(|| Ok(7)).await.unwrap(), 7);
        let refused = blocking(|| Err::<(), _>(FoldError::new(codes::INVALID_NAME, "bad"))).await;
        assert_eq!(refused.unwrap_err().code(), codes::INVALID_NAME);
        let stopped = blocking(|| -> Result<(), FoldError> { panic!("the work panics") }).await;
        assert_eq!(stopped.unwrap_err().code(), codes::INTERNAL_ERROR);
    }
}
