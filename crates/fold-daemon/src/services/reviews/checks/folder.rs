use std::path::{Path, PathBuf};

use fold_core::events::types;
use fold_core::object::ObjectHash;
use fold_core::policy::AgentStanding;
use fold_core::reviews::checks::{ChecksFile, Cleanup, FolderKind, FolderPhase, Outcome};
use fold_core::{Actor, CheckpointId, RevisionId, TaskId, WorkerName, WorkspaceId, codes, policy};
use fold_store::workspaces::{
    self, DueRun, FailedCleanup, WorkspaceKind, WorkspaceRow, WorkspaceState,
};
use fold_store::{StoreError, agents};
use tokio::sync::broadcast::error::RecvError;
use tokio::sync::oneshot;

use super::super::{ReviewError, ReviewService};
use super::runner::{CommandResult, CommandSpec, FOLDER_ENV, run_commands_for};
use super::{TAIL_CHARS, TAIL_LINES, log_tail};
use crate::services::events::BusMessage;
use crate::services::workspaces::{
    MainCopy, MainCopyName, Restored, Synced, WorkspaceError, folder_kind,
};

/// `FOLD_WORKSPACE` in fold's check folder `.fold/checks/main`, and the `folder` of its due and failed records; a workspace's records name it by its id.
pub const CHECKS_FOLDER: &str = "checks";

/// What a failed setup asks of the agent of a task workspace when the setup's `for` holds `check`, so a check run runs it again: the first half of its hint.
const WORKSPACE_SETUP_STEP: &str = "read setup_failure.log, fix what the [setup] of fold-checks.toml needs, then call run_checks: it runs the setup again before the checks";

/// What a failed setup asks of the agent of a task workspace when the setup's `for` leaves out `check`, so no check run runs it: the first half of its hint.
const WORKSPACE_ONLY_SETUP_STEP: &str = "read setup_failure.log, fix what the [setup] of fold-checks.toml needs, then run its command in the workspace yourself before you build";

/// What a failed setup asks of the reviewer of a review checkout: the first half of its hint.
const REVIEW_SETUP_STEP: &str = "read setup_failure.log, fix what the [setup] of fold-checks.toml needs, then run its command in the checkout yourself before you build";

/// The log of a setup whose run fold could not see to its end, such as one a stopping daemon cut short.
const SETUP_CUT_SHORT: &str =
    "the setup did not end: the daemon stopped, and it runs the setup again when it starts";

/// The folder a setup or cleanup runs for, as its command sees it in the variables of [`FOLDER_ENV`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FolderEnv {
    folder: String,
    task: Option<TaskId>,
    purpose: FolderKind,
}

impl FolderEnv {
    /// fold's check folder, which belongs to no task.
    pub fn checks() -> Self {
        Self {
            folder: CHECKS_FOLDER.to_owned(),
            task: None,
            purpose: FolderKind::Check,
        }
    }

    /// The workspace `row` with the purpose its command runs for: its own kind, or `check` for the setup of a check run in it.
    pub(crate) fn of(row: &WorkspaceRow, purpose: FolderKind) -> Self {
        Self {
            folder: row.id.to_string(),
            task: row.task,
            purpose,
        }
    }

    /// The variables by name; `FOLD_TASK` only for a folder of a task.
    pub fn vars(&self) -> Vec<(&'static str, String)> {
        let [workspace, task, purpose] = FOLDER_ENV;
        let mut vars = vec![(workspace, self.folder.clone())];
        if let Some(id) = self.task {
            vars.push((task, id.to_string()));
        }
        vars.push((purpose, self.purpose.as_str().to_owned()));
        vars
    }
}

/// What the `[setup]` of a new, synced or restored folder did; the tool that waited for it gives it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum SetupOutcome {
    /// No setup ran: the tree has no valid checks file or no `[setup]`, its `for` leaves out the folder's kind, or the written paths match no `files`.
    None,
    Passed,
    /// The setup failed or ran out of time. It does not refuse the call that waited for it.
    Failed {
        /// `workspace_setup_failed` or `workspace_setup_timed_out`.
        code: &'static str,
        exit_code: Option<i32>,
        /// The end of the setup's log.
        log: String,
        /// The step the agent that waited takes.
        hint: String,
    },
}

impl SetupOutcome {
    pub fn as_str(&self) -> &'static str {
        match self {
            Self::None => "none",
            Self::Passed => "passed",
            Self::Failed { code, .. } if *code == codes::WORKSPACE_SETUP_TIMED_OUT => "timed_out",
            Self::Failed { .. } => "failed",
        }
    }
}

/// The hint of a failed setup in a folder of `kind` for `actor`: the fix of the folder's kind, with `run_checks` only when `in_checks` (the setup's `for` holds `check`, so a check run runs it again), then whom the actor tells when the cause lies outside its work, as [`policy::tells_instead_of_claims`] chooses it.
fn setup_hint(kind: FolderKind, in_checks: bool, actor: &Actor, standing: AgentStanding) -> String {
    let (fix, lead) = match (kind, in_checks) {
        (FolderKind::Review, _) => (REVIEW_SETUP_STEP, "tell the review lead with send_message"),
        (FolderKind::Workspace | FolderKind::Check, true) => {
            (WORKSPACE_SETUP_STEP, "tell your lead with send_message")
        }
        (FolderKind::Workspace | FolderKind::Check, false) => (
            WORKSPACE_ONLY_SETUP_STEP,
            "tell your lead with send_message",
        ),
    };
    let tell = if policy::tells_instead_of_claims(actor, standing) {
        lead
    } else {
        "ask the user"
    };
    format!("{fix}; when the cause lies outside your work, {tell}")
}

/// How one cleanup that a gc run ran again ended, or `WouldRun` for one a dry run lists and does not run.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CleanupResult {
    Passed,
    Failed,
    TimedOut,
    WouldRun,
}

/// One cleanup that a gc run ran, or in a dry run would run.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CleanupRun {
    /// A workspace id such as `ws-12`, or [`CHECKS_FOLDER`].
    pub folder: String,
    pub result: CleanupResult,
    /// The stable code of the failure; `None` for a pass and for a cleanup that did not run.
    pub code: Option<&'static str>,
    pub exit_code: Option<i32>,
}

impl CleanupRun {
    fn ran(folder: &str, result: &CommandResult) -> Self {
        let (result_kind, code) = match result.outcome {
            Outcome::TimedOut => (
                CleanupResult::TimedOut,
                Some(failure_code(result, FolderPhase::Cleanup)),
            ),
            Outcome::Failed => (
                CleanupResult::Failed,
                Some(failure_code(result, FolderPhase::Cleanup)),
            ),
            _ => (CleanupResult::Passed, None),
        };
        Self {
            folder: folder.to_owned(),
            result: result_kind,
            code,
            exit_code: result.exit_code,
        }
    }

    fn would_run(folder: &str) -> Self {
        Self {
            folder: folder.to_owned(),
            result: CleanupResult::WouldRun,
            code: None,
            exit_code: None,
        }
    }
}

/// Whether `run` is a due cleanup of a workspace, the kind `fld gc` runs. The check folder's due cleanup belongs to the run that holds the check folder, so only the open of a project runs it.
fn is_workspace_cleanup(run: &DueRun) -> bool {
    run.phase == FolderPhase::Cleanup && run.folder != CHECKS_FOLDER
}

/// The stable code of a failed setup or cleanup result: its timeout or its failure.
fn failure_code(result: &CommandResult, phase: FolderPhase) -> &'static str {
    let timed_out = result.outcome == Outcome::TimedOut;
    match (phase, timed_out) {
        (FolderPhase::Setup, true) => codes::WORKSPACE_SETUP_TIMED_OUT,
        (FolderPhase::Setup, false) => codes::WORKSPACE_SETUP_FAILED,
        (FolderPhase::Cleanup, true) => codes::WORKSPACE_CLEANUP_TIMED_OUT,
        (FolderPhase::Cleanup, false) => codes::WORKSPACE_CLEANUP_FAILED,
    }
}

/// The `[setup]` or `[cleanup]` command as the one required command of a run.
fn folder_spec(run: String, timeout: Option<std::time::Duration>, env: &FolderEnv) -> CommandSpec {
    CommandSpec {
        check: None,
        run,
        required: true,
        runs: true,
        timeout,
        max_parallel: None,
        build_slot_wait: None,
        env: env.vars(),
    }
}

/// The parsed checks file of `text`; `None` for none or one that is not valid, which runs no setup and no cleanup.
fn parsed(text: Option<String>) -> Option<ChecksFile> {
    text.and_then(|text| ChecksFile::parse(&text).ok())
}

impl ReviewService {
    /// Runs the `[setup]` of the checks file of `tree` in `row`'s folder for `actor` and waits for its end: when the file's `for` holds the folder's kind and, for a sync or a restore that gives the paths it `written`, when the setup's `files` matches one of them. A sync or restore without `files` runs nothing. The setup is marked due before it starts, so a daemon that stops meanwhile runs it again when it starts; it runs as one of the project's check runs, so a caller that goes away does not stop it, and its worker then gets fold's message at its end. A failure gives the end of the log and a hint for `actor`. A read of the tree that fails starts nothing: when the setup's `for` holds `check`, the first check run of the folder runs it anyway.
    pub(crate) async fn run_setup(
        &self,
        actor: &Actor,
        row: &WorkspaceRow,
        tree: ObjectHash,
        written: Option<&[String]>,
    ) -> SetupOutcome {
        let started = match self.start_folder_setup(row, tree, written).await {
            Ok(started) => started,
            Err(error) => {
                tracing::warn!(workspace = %row.id, code = error.log_code(), "the setup of a folder was not started");
                return SetupOutcome::None;
            }
        };
        let Some((kind, in_checks, waiting)) = started else {
            return SetupOutcome::None;
        };
        let result = waiting.await.ok();
        if result
            .as_ref()
            .is_some_and(|result| !result.outcome.is_failure())
        {
            return SetupOutcome::Passed;
        }
        let standing = match agents::standing_of(self.store.read(), actor).await {
            Ok(standing) => standing,
            Err(error) => {
                tracing::warn!(workspace = %row.id, code = ReviewError::from(error).log_code(), "the standing of the caller of a setup was not read");
                AgentStanding::NO_RIGHTS
            }
        };
        let hint = setup_hint(kind, in_checks, actor, standing);
        match result {
            Some(result) => SetupOutcome::Failed {
                code: failure_code(&result, FolderPhase::Setup),
                exit_code: result.exit_code,
                log: log_tail(&result.log, TAIL_LINES, TAIL_CHARS),
                hint,
            },
            None => SetupOutcome::Failed {
                code: codes::WORKSPACE_SETUP_FAILED,
                exit_code: None,
                log: SETUP_CUT_SHORT.to_owned(),
                hint,
            },
        }
    }

    /// Marks the setup of `row` due and starts it, as [`ReviewService::run_setup`] says; gives the folder's kind, whether a check run runs the setup too, and the receiver of its result, or `None` when no setup runs.
    async fn start_folder_setup(
        &self,
        row: &WorkspaceRow,
        tree: ObjectHash,
        written: Option<&[String]>,
    ) -> Result<Option<(FolderKind, bool, oneshot::Receiver<CommandResult>)>, ReviewError> {
        let Some((kind, in_checks, spec)) = self.setup_spec_of(row, tree, written).await? else {
            return Ok(None);
        };
        let due = DueRun {
            folder: row.id.to_string(),
            kind,
            phase: FolderPhase::Setup,
            tree,
            due_at: self.clock.now(),
        };
        self.store
            .write(async |tx| workspaces::mark_due(tx, &due).await)
            .await?;
        let (sender, receiver) = oneshot::channel();
        self.spawn_folder_setup(row.clone(), spec, Some(sender));
        Ok(Some((kind, in_checks, receiver)))
    }

    /// The folder kind of `row`, whether the setup's `for` holds `check` too, and the setup command of `tree` for the folder, as [`ReviewService::run_setup`] chooses it.
    async fn setup_spec_of(
        &self,
        row: &WorkspaceRow,
        tree: ObjectHash,
        written: Option<&[String]>,
    ) -> Result<Option<(FolderKind, bool, CommandSpec)>, ReviewError> {
        let Some(kind) = folder_kind(row.kind) else {
            return Ok(None);
        };
        let input = self.workspaces.checks_input(tree, tree).await?;
        let Some(file) = parsed(input.file) else {
            return Ok(None);
        };
        let Some(run) = file.setup.clone() else {
            return Ok(None);
        };
        if !file.setup_scope.folders.contains(&kind) {
            return Ok(None);
        }
        if let Some(written) = written {
            let Some(files) = &file.setup_scope.files else {
                return Ok(None);
            };
            if !written.iter().any(|path| files.is_match(path)) {
                return Ok(None);
            }
        }
        let in_checks = file.setup_scope.folders.contains(&FolderKind::Check);
        let env = FolderEnv::of(row, kind);
        let spec = folder_spec(run, file.setup_scope.timeout, &env);
        Ok(Some((kind, in_checks, spec)))
    }

    /// Runs the due setup `spec` in `row`'s folder as one of the project's check runs, under a machine-wide permit; a check run of the folder waits for it. Its end removes the due record, then goes to `waiter`, or, when nobody waits any more, to the folder's worker as fold's message.
    fn spawn_folder_setup(
        &self,
        row: WorkspaceRow,
        spec: CommandSpec,
        waiter: Option<oneshot::Sender<CommandResult>>,
    ) {
        let service = self.clone();
        let done = self.checks.setup_started(row.id);
        self.checks.spawn(async move {
            let workspace = row.id;
            let permit = service.checks.permits().acquire().await;
            #[cfg(feature = "failpoints")]
            fail::fail_point!("folder_setup_before_run", |_| {});
            let owner = service
                .checks
                .owner(row.worker.as_ref().map(WorkerName::agent));
            let dir = service.workspaces.workspace_dir(&row);
            let results =
                run_commands_for(&owner, &dir, vec![spec], service.checks.limits(), &*service.clock)
                    .await;
            drop(permit);
            let folder = workspace.to_string();
            if let Err(error) = service
                .store
                .write(async |tx| workspaces::finish_due(tx, &folder, FolderPhase::Setup).await)
                .await
            {
                tracing::warn!(workspace = %workspace, code = error.log_code(), "the end of a setup was not stored; the next start runs it again");
            }
            drop(done);
            tracing::info!(workspace = %workspace, "the setup of a folder ended");
            let Some(result) = results.into_iter().next() else {
                return;
            };
            let unheard = match waiter {
                Some(waiter) => waiter.send(result).err(),
                None => Some(result),
            };
            if let Some(result) = unheard {
                service.tell_setup_end(&row, &result).await;
            }
        });
    }

    /// Runs again, in the background, every setup and cleanup that a stopped daemon left due: a setup whose workspace is still active, with fold's message to its worker at the end, and each cleanup, after which the folder's removal goes on. A setup of a folder that closed meanwhile ends without a run. Called once when the project opens.
    async fn resume_folder_runs(&self) -> Result<(), ReviewError> {
        let due = workspaces::list_due(self.store.read()).await?;
        for run in due {
            match run.phase {
                FolderPhase::Setup => self.resume_setup(&run).await?,
                FolderPhase::Cleanup => {
                    self.run_due_cleanup(&run, true).await;
                }
            }
        }
        Ok(())
    }

    async fn resume_setup(&self, due: &DueRun) -> Result<(), ReviewError> {
        let row = match due.folder.parse::<WorkspaceId>() {
            Ok(workspace) => workspaces::get_workspace(self.store.read(), workspace).await?,
            Err(_) => None,
        };
        let spec = match &row {
            Some(row) if row.state == WorkspaceState::Active => {
                self.setup_spec_of(row, due.tree, None).await?
            }
            _ => None,
        };
        match (row, spec) {
            (Some(row), Some((_, _, spec))) => {
                tracing::info!(workspace = %row.id, "a setup that a stop cut short runs again");
                self.spawn_folder_setup(row, spec, None);
            }
            _ => {
                let folder = due.folder.clone();
                self.store
                    .write(async |tx| workspaces::finish_due(tx, &folder, FolderPhase::Setup).await)
                    .await?;
            }
        }
        Ok(())
    }

    /// Runs the due cleanups when the project opens, together with the setups a stop left due, and then after each committed event that closes a workspace, after a missed event, until the bus closes. One cleanup runs at a time.
    pub(crate) fn follow_folder_runs(&self) {
        let service = self.clone();
        let mut events = self.bus.subscribe();
        let mut closing = self.bus.closing();
        tokio::spawn(async move {
            if let Err(error) = service.resume_folder_runs().await {
                tracing::warn!(
                    code = error.log_code(),
                    "the setups and cleanups a stop left due were not read"
                );
            }
            loop {
                let due = tokio::select! {
                    biased;
                    _ = closing.wait_for(|closed| *closed) => return,
                    received = events.recv() => match received {
                        Ok(BusMessage::Durable(event)) => [
                            types::WORKSPACE_ARCHIVED,
                            types::WORKSPACE_ABANDONED,
                        ]
                        .contains(&event.event_type),
                        Ok(BusMessage::Live(_)) => false,
                        Err(RecvError::Lagged(_)) => true,
                        Err(RecvError::Closed) => return,
                    },
                };
                if due {
                    service.run_due_cleanups(true).await;
                }
            }
        });
    }

    /// Every due cleanup of a workspace, oldest first, each followed by the removal of the workspace's directory when it is due and `remove` holds; gives the cleanups that ran. The check folder's due cleanup belongs to the run that holds the check folder, so only the open of a project runs it.
    pub(crate) async fn run_due_cleanups(&self, remove: bool) -> Vec<CleanupRun> {
        let due = match workspaces::list_due(self.store.read()).await {
            Ok(due) => due,
            Err(error) => {
                tracing::warn!(
                    code = ReviewError::from(error).log_code(),
                    "the due cleanups were not read"
                );
                return Vec::new();
            }
        };
        let mut ran = Vec::new();
        for run in due {
            if is_workspace_cleanup(&run) {
                ran.extend(self.run_due_cleanup(&run, remove).await);
            }
        }
        ran
    }

    /// Runs the due cleanup `due`, ends its record with the outcome, and then, with `remove`, removes a closed workspace's directory when it is due. Gives the cleanup that ran. A failure of fold itself leaves the record due for the next open of the project.
    async fn run_due_cleanup(&self, due: &DueRun, remove: bool) -> Option<CleanupRun> {
        match self.try_due_cleanup(due).await {
            Ok((workspace, ran)) => {
                if let Some(workspace) = workspace.filter(|_| remove)
                    && let Err(error) = self.workspaces.remove_closed_directory(workspace).await
                {
                    tracing::warn!(workspace = %workspace, code = error.log_code(), "closed workspace directory was not removed after its cleanup; the next gc tries again");
                }
                ran
            }
            Err(error) => {
                tracing::warn!(folder = %due.folder, code = error.log_code(), "a due cleanup did not run; the next start runs it");
                None
            }
        }
    }

    /// The cleanup of `due` and the end of its record; gives the workspace whose removal may go on and the cleanup that ran.
    async fn try_due_cleanup(
        &self,
        due: &DueRun,
    ) -> Result<(Option<WorkspaceId>, Option<CleanupRun>), ReviewError> {
        let workspace = due.folder.parse::<WorkspaceId>().ok();
        let cleanup = self.workspaces.cleanup_of(due.tree, due.kind).await?;
        #[cfg(feature = "failpoints")]
        fail::fail_point!("folder_cleanup_before_run", |_| {
            Err(
                fold_core::FoldError::new(codes::FAILPOINT, "folder_cleanup_before_run fired")
                    .into(),
            )
        });
        let result = match &cleanup {
            Some(cleanup) => {
                self.run_recorded_cleanup(&due.folder, due.kind, due.tree, cleanup, true)
                    .await?
            }
            None => None,
        };
        let ran = match result {
            Some(result) => {
                self.end_cleanup(&due.folder, due.kind, due.tree, &result, true)
                    .await?;
                Some(CleanupRun::ran(&due.folder, &result))
            }
            None => {
                let folder = due.folder.clone();
                self.store
                    .write(async |tx| {
                        workspaces::finish_due(tx, &folder, FolderPhase::Cleanup).await
                    })
                    .await?;
                None
            }
        };
        Ok((workspace, ran))
    }

    /// The row of `workspace` when a cleanup can run for it: the main workspace has no cleanup, and a workspace without a row has no folder to run it in.
    async fn cleanup_workspace(
        &self,
        workspace: WorkspaceId,
    ) -> Result<Option<WorkspaceRow>, ReviewError> {
        Ok(workspaces::get_workspace(self.store.read(), workspace)
            .await?
            .filter(|row| row.kind != WorkspaceKind::Main))
    }

    /// Runs `cleanup` from `tree` for the folder `folder` of `kind`, outside a check run: in the workspace's directory while it is there, else, and for the check folder, in fold's check folder written with `tree` under its lock, with the folder's own variables. With `due`, a cleanup of the check folder runs only while its record is still due, since the run that marked it may have run it meanwhile; `None` then.
    async fn run_recorded_cleanup(
        &self,
        folder: &str,
        kind: FolderKind,
        tree: ObjectHash,
        cleanup: &Cleanup,
        due: bool,
    ) -> Result<Option<CommandResult>, ReviewError> {
        let (env, dir) = match folder.parse::<WorkspaceId>() {
            Ok(workspace) => {
                let Some(row) = self.cleanup_workspace(workspace).await? else {
                    return Ok(None);
                };
                let dir = self.workspaces.workspace_dir(&row);
                let present = crate::support::blocking(move || {
                    Ok(std::fs::symlink_metadata(&dir)
                        .is_ok_and(|meta| meta.is_dir())
                        .then_some(dir))
                })
                .await?;
                (FolderEnv::of(&row, kind), present)
            }
            Err(_) => (FolderEnv::checks(), None),
        };
        let spec = folder_spec(cleanup.run.clone(), cleanup.timeout, &env);
        if let Some(dir) = dir {
            return Ok(Some(self.run_cleanup_in(&dir, spec).await));
        }
        let lock = self.checks.check_dir();
        let _held = lock.lock().await;
        if due && folder == CHECKS_FOLDER {
            let still = workspaces::list_due(self.store.read())
                .await?
                .into_iter()
                .any(|run| run.folder == folder && run.phase == FolderPhase::Cleanup);
            if !still {
                return Ok(None);
            }
        }
        let dir = self
            .workspaces
            .check_dir_to(tree, self.checks.dir_work().await)
            .await?;
        Ok(Some(self.run_cleanup_in(&dir, spec).await))
    }

    /// [`crate::services::workspaces::WorkspaceService::create_main_copy`] after the stop of the expired copies (see [`ReviewService::stop_expired_previews`]), so the sweep that the create runs removes them.
    pub async fn create_main_copy(&self, actor: &Actor) -> Result<MainCopy, WorkspaceError> {
        self.stop_expired_previews().await;
        self.workspaces.create_main_copy(actor).await
    }

    /// Runs the `[preview]` `down` in each expired copy of main whose stop was not tried yet, as no agent, with the copy's name as `FOLD_WORKSPACE`, then records the try whatever its outcome, so the copy can go. The command comes from the checks file of the copy's revision as main recorded it, never from the copy's files, which the main agent's shell can change. One stop runs at a time for the project; a failure is logged by copy name and never stops the next copy.
    pub(crate) async fn stop_expired_previews(&self) {
        let _one = self.workspaces.main_copy_stops().lock().await;
        let copies = match self.workspaces.copies_awaiting_stop().await {
            Ok(copies) => copies,
            Err(error) => {
                tracing::warn!(
                    code = error.log_code(),
                    "the expired copies of main were not read"
                );
                return;
            }
        };
        for (copy, dir) in copies {
            match self.preview_down_of(copy).await {
                Ok(Some(down)) => {
                    let env = FolderEnv {
                        folder: copy.to_string(),
                        task: None,
                        purpose: FolderKind::Check,
                    };
                    let result = self
                        .run_cleanup_in(&dir, folder_spec(down, None, &env))
                        .await;
                    if result.outcome.is_failure() {
                        tracing::warn!(copy = %copy, outcome = ?result.outcome, exit = ?result.exit_code, "the [preview] down of an expired copy of main failed");
                    } else {
                        tracing::info!(copy = %copy, "the [preview] down of an expired copy of main ran");
                    }
                }
                Ok(None) => {}
                Err(error) => {
                    tracing::warn!(copy = %copy, code = error.log_code(), "the [preview] down of an expired copy of main was not read");
                }
            }
            if let Err(error) = self.workspaces.mark_copy_stopped(copy).await {
                tracing::warn!(copy = %copy, code = error.log_code(), "the stop of an expired copy of main was not recorded; the next sweep tries again");
            }
        }
    }

    /// The `[preview]` `down` of the checks file of the revision that `copy` holds.
    async fn preview_down_of(&self, copy: MainCopyName) -> Result<Option<String>, ReviewError> {
        let tree = workspaces::get_by_number(self.store.read(), copy.revision)
            .await?
            .tree_hash;
        Ok(self.workspaces.preview_down_of(tree).await?)
    }

    /// Runs one cleanup command in `dir` under a machine-wide permit, as no agent.
    async fn run_cleanup_in(&self, dir: &Path, spec: CommandSpec) -> CommandResult {
        let permit = self.checks.permits().acquire().await;
        let results = run_commands_for(
            &self.checks.owner(None),
            dir,
            vec![spec],
            self.checks.limits(),
            &*self.clock,
        )
        .await;
        drop(permit);
        results.into_iter().next().unwrap_or_else(|| CommandResult {
            check: None,
            required: true,
            outcome: Outcome::Failed,
            exit_code: None,
            duration_ms: 0,
            log: Vec::new(),
            log_bytes: 0,
            fault: true,
            killed: None,
            no_build_slot: false,
        })
    }

    /// Writes the end of a cleanup of `folder` in one transaction: its due record ends with `due`, and a failure opens the folder's failed cleanup with the command's tree, unless one is open already, while a pass ends the open one. Needs you then reads the change.
    async fn end_cleanup(
        &self,
        folder: &str,
        kind: FolderKind,
        tree: ObjectHash,
        result: &CommandResult,
        due: bool,
    ) -> Result<(), ReviewError> {
        let now = self.clock.now();
        let failed = result.outcome.is_failure().then(|| FailedCleanup {
            folder: folder.to_owned(),
            kind,
            tree,
            outcome: if result.outcome == Outcome::TimedOut {
                Outcome::TimedOut
            } else {
                Outcome::Failed
            },
            exit_code: result.exit_code,
            log: log_tail(&result.log, TAIL_LINES, TAIL_CHARS),
            failed_at: now,
            ended_at: None,
        });
        let changed = self
            .store
            .write(async |tx| {
                if due {
                    workspaces::finish_due(tx, folder, FolderPhase::Cleanup).await?;
                }
                match &failed {
                    Some(failed) => workspaces::record_failed_cleanup(tx, failed).await,
                    None => workspaces::end_failed_cleanup(tx, folder, now).await,
                }
            })
            .await?;
        match &failed {
            Some(_) => {
                let code = failure_code(result, FolderPhase::Cleanup);
                tracing::warn!(folder = %folder, code, "a cleanup failed; fld gc runs it again");
            }
            None => tracing::info!(folder = %folder, "a cleanup passed"),
        }
        if changed {
            self.needs_you_changed();
        }
        Ok(())
    }

    /// Tells the screens that read Needs you to read it again.
    fn needs_you_changed(&self) {
        let project = self.checks.owner(None).project;
        self.bus.publish_needs_you_changed(&project);
    }

    /// The check folder's cleanup of the checks file `file` when its `for` holds `check`, marked due for `tree` before the run's commands, so a daemon that stops during them runs it when it starts; a mark that cannot be written is logged, and the cleanup still runs after the commands. The caller holds the check folder's lock and ends it with [`ReviewService::end_check_folder_cleanup`].
    pub(super) async fn begin_check_folder_cleanup(
        &self,
        file: &ChecksFile,
        tree: ObjectHash,
    ) -> Option<Cleanup> {
        let cleanup = file
            .cleanup
            .clone()
            .filter(|cleanup| cleanup.folders.contains(&FolderKind::Check))?;
        let due = DueRun {
            folder: CHECKS_FOLDER.to_owned(),
            kind: FolderKind::Check,
            phase: FolderPhase::Cleanup,
            tree,
            due_at: self.clock.now(),
        };
        let marked = self
            .store
            .write(async |tx| {
                workspaces::finish_due(tx, CHECKS_FOLDER, FolderPhase::Cleanup).await?;
                workspaces::mark_due(tx, &due).await
            })
            .await;
        if let Err(error) = marked {
            tracing::warn!(
                code = ReviewError::from(error).log_code(),
                "the check folder's cleanup was not marked due; it runs after the commands all the same"
            );
        }
        Some(cleanup)
    }

    /// Runs `cleanup` in the check folder `dir` after a preflight's or an integration run's commands, still under the caller's lock, and ends its record. Without `dir`, because the folder could not take the tree and so no command ran, the record ends without a run. A failure to store the end is logged: the next open of the project runs the cleanup again.
    pub(super) async fn end_check_folder_cleanup(
        &self,
        cleanup: Option<Cleanup>,
        dir: Option<&PathBuf>,
        tree: ObjectHash,
    ) {
        let Some(cleanup) = cleanup else {
            return;
        };
        let ended = match dir {
            Some(dir) => {
                let spec = folder_spec(cleanup.run, cleanup.timeout, &FolderEnv::checks());
                let result = self.run_cleanup_in(dir, spec).await;
                self.end_cleanup(CHECKS_FOLDER, FolderKind::Check, tree, &result, true)
                    .await
            }
            None => self
                .store
                .write(async |tx| {
                    workspaces::finish_due(tx, CHECKS_FOLDER, FolderPhase::Cleanup).await
                })
                .await
                .map(|_| ())
                .map_err(ReviewError::from),
        };
        if let Err(error) = ended {
            tracing::warn!(
                code = error.log_code(),
                "the end of the check folder's cleanup was not stored; the next start runs it again"
            );
        }
    }

    /// [`WorkspaceService::sync_workspace`](crate::services::workspaces::WorkspaceService::sync_workspace), then the `[setup]` of the workspace's newest recorded tree when main's changes it wrote touch a path its `files` matches, waited for (see [`ReviewService::run_setup`]). A sync that wrote nothing runs nothing.
    pub async fn sync_workspace(
        &self,
        actor: &Actor,
        workspace: WorkspaceId,
    ) -> Result<(Synced, SetupOutcome), WorkspaceError> {
        let before = workspaces::get_workspace(self.store.read(), workspace)
            .await?
            .map(|row| row.base);
        let synced = self.workspaces.sync_workspace(actor, workspace).await?;
        let written = match before {
            Some(before) if synced.checkpoint.is_some() && before != synced.base => {
                self.revision_changes(before, synced.base).await
            }
            _ => Ok(Vec::new()),
        };
        let setup = self.setup_after_write(actor, workspace, written).await;
        Ok((synced, setup))
    }

    /// [`WorkspaceService::restore_checkpoint`](crate::services::workspaces::WorkspaceService::restore_checkpoint), then the `[setup]` of the workspace's newest recorded tree when the paths the restore wrote, between its safety checkpoint and the restored one, touch a path its `files` matches, waited for (see [`ReviewService::run_setup`]).
    pub async fn restore_checkpoint(
        &self,
        actor: &Actor,
        checkpoint: CheckpointId,
    ) -> Result<(Restored, SetupOutcome), WorkspaceError> {
        let restored = self
            .workspaces
            .restore_checkpoint(actor, checkpoint)
            .await?;
        let written = self
            .checkpoint_changes(restored.safety, restored.restored)
            .await;
        let workspace = workspaces::get_checkpoint(self.store.read(), restored.restored)
            .await?
            .map(|found| found.workspace);
        let setup = match workspace {
            Some(workspace) => self.setup_after_write(actor, workspace, written).await,
            None => SetupOutcome::None,
        };
        Ok((restored, setup))
    }

    /// The setup after a sync or restore of `workspace` that wrote the paths `written`; a failure to read them is logged and runs nothing.
    async fn setup_after_write(
        &self,
        actor: &Actor,
        workspace: WorkspaceId,
        written: Result<Vec<String>, ReviewError>,
    ) -> SetupOutcome {
        let input = match written {
            Ok(written) if written.is_empty() => return SetupOutcome::None,
            Ok(written) => self
                .recorded_setup_input(workspace)
                .await
                .map(|found| found.map(|(row, tree)| (row, tree, written))),
            Err(error) => Err(error),
        };
        match input {
            Ok(Some((row, tree, written))) => {
                self.run_setup(actor, &row, tree, Some(&written)).await
            }
            Ok(None) => SetupOutcome::None,
            Err(error) => {
                tracing::warn!(workspace = %workspace, code = error.log_code(), "the paths a write changed were not read; no setup ran");
                SetupOutcome::None
            }
        }
    }

    /// The paths that differ between the trees of the revisions `from` and `to`.
    async fn revision_changes(
        &self,
        from: RevisionId,
        to: RevisionId,
    ) -> Result<Vec<String>, ReviewError> {
        let from = workspaces::get_by_number(self.store.read(), from)
            .await?
            .tree_hash;
        let to = workspaces::get_by_number(self.store.read(), to)
            .await?
            .tree_hash;
        Ok(self.workspaces.checks_input(from, to).await?.changed)
    }

    /// The paths that differ between the trees of the checkpoints `from` and `to`.
    async fn checkpoint_changes(
        &self,
        from: CheckpointId,
        to: CheckpointId,
    ) -> Result<Vec<String>, ReviewError> {
        let tree = async |id| {
            workspaces::get_checkpoint(self.store.read(), id)
                .await?
                .map(|found| found.tree)
                .ok_or(StoreError::Corrupt("checkpoints.number"))
        };
        let (from, to) = (tree(from).await?, tree(to).await?);
        Ok(self.workspaces.checks_input(from, to).await?.changed)
    }

    /// Runs each failed cleanup that no pass ended again, as `fld gc` asks, with the command of the tree it failed with, never the folder's files; gives each one that ran. A pass ends the failure; a failure keeps the first one open. A cleanup that fold could not run or record is logged and left for the next run.
    pub async fn retry_failed_cleanups(&self) -> Result<Vec<CleanupRun>, ReviewError> {
        let failed = workspaces::open_failed_cleanups(self.store.read()).await?;
        let mut ran = Vec::new();
        for failure in failed {
            match self.retry_failed_cleanup(&failure).await {
                Ok(run) => ran.extend(run),
                Err(error) => {
                    tracing::warn!(folder = %failure.folder, code = error.log_code(), "a failed cleanup did not run again; the next gc tries again");
                }
            }
        }
        Ok(ran)
    }

    async fn retry_failed_cleanup(
        &self,
        failure: &FailedCleanup,
    ) -> Result<Option<CleanupRun>, ReviewError> {
        let Some(cleanup) = self
            .workspaces
            .cleanup_of(failure.tree, failure.kind)
            .await?
        else {
            return Ok(None);
        };
        let Some(result) = self
            .run_recorded_cleanup(&failure.folder, failure.kind, failure.tree, &cleanup, false)
            .await?
        else {
            return Ok(None);
        };
        self.end_cleanup(&failure.folder, failure.kind, failure.tree, &result, false)
            .await?;
        Ok(Some(CleanupRun::ran(&failure.folder, &result)))
    }

    /// The cleanups that a gc run would run now: the due cleanups of workspaces and the open failed ones that still have a command and a folder to run it in, each folder once, in the order a run takes them. It reads only; nothing runs and no record changes.
    pub async fn plan_cleanups(&self) -> Result<Vec<CleanupRun>, ReviewError> {
        let mut candidates: Vec<(String, FolderKind, ObjectHash)> =
            workspaces::list_due(self.store.read())
                .await?
                .into_iter()
                .filter(is_workspace_cleanup)
                .map(|due| (due.folder, due.kind, due.tree))
                .collect();
        candidates.extend(
            workspaces::open_failed_cleanups(self.store.read())
                .await?
                .into_iter()
                .map(|failure| (failure.folder, failure.kind, failure.tree)),
        );
        let mut planned: Vec<CleanupRun> = Vec::new();
        for (folder, kind, tree) in candidates {
            if planned.iter().any(|run| run.folder == folder)
                || self.workspaces.cleanup_of(tree, kind).await?.is_none()
            {
                continue;
            }
            if let Ok(workspace) = folder.parse::<WorkspaceId>()
                && self.cleanup_workspace(workspace).await?.is_none()
            {
                continue;
            }
            planned.push(CleanupRun::would_run(&folder));
        }
        Ok(planned)
    }
}

#[cfg(test)]
mod tests {
    use fold_core::roles::Role;
    use fold_core::{AgentActor, WorkerName};

    use super::*;

    fn worker(name: &str) -> Actor {
        let worker = WorkerName::parse(name).unwrap();
        Actor::Agent(AgentActor {
            agent: worker.agent(),
            worker,
            tags: Vec::new(),
        })
    }

    fn standing(role: Role) -> AgentStanding {
        AgentStanding {
            holds_main: false,
            role: Some(role),
        }
    }

    #[test]
    fn a_failed_setup_names_the_step_of_each_actor_that_waits_for_it() {
        let task_worker = setup_hint(
            FolderKind::Workspace,
            true,
            &worker("backend-worker-3"),
            standing(Role::TaskWorker),
        );
        assert!(
            task_worker.starts_with(WORKSPACE_SETUP_STEP),
            "{task_worker}"
        );
        assert!(task_worker.ends_with("tell your lead with send_message"));
        let reviewer = setup_hint(
            FolderKind::Review,
            true,
            &worker("reviewer-4"),
            standing(Role::Reviewer),
        );
        assert!(reviewer.starts_with(REVIEW_SETUP_STEP), "{reviewer}");
        assert!(reviewer.ends_with("tell the review lead with send_message"));
        let main = setup_hint(
            FolderKind::Workspace,
            true,
            &worker("main"),
            AgentStanding {
                holds_main: true,
                role: None,
            },
        );
        assert!(main.starts_with(WORKSPACE_SETUP_STEP), "{main}");
        assert!(main.ends_with("ask the user"), "{main}");
    }

    #[test]
    fn a_setup_that_no_check_run_runs_never_points_to_run_checks() {
        let task_worker = setup_hint(
            FolderKind::Workspace,
            false,
            &worker("backend-worker-3"),
            standing(Role::TaskWorker),
        );
        assert!(
            task_worker.starts_with(WORKSPACE_ONLY_SETUP_STEP),
            "{task_worker}"
        );
        assert!(!task_worker.contains("run_checks"), "{task_worker}");
        assert!(task_worker.ends_with("tell your lead with send_message"));
        let main = setup_hint(
            FolderKind::Workspace,
            false,
            &worker("main"),
            AgentStanding {
                holds_main: true,
                role: None,
            },
        );
        assert!(!main.contains("run_checks"), "{main}");
        assert!(main.ends_with("ask the user"), "{main}");
        let reviewer = setup_hint(
            FolderKind::Review,
            false,
            &worker("reviewer-4"),
            standing(Role::Reviewer),
        );
        assert!(reviewer.starts_with(REVIEW_SETUP_STEP), "{reviewer}");
    }

    #[test]
    fn the_folder_variables_name_the_task_only_when_there_is_one() {
        assert_eq!(
            FolderEnv::checks().vars(),
            [
                ("FOLD_WORKSPACE", "checks".to_owned()),
                ("FOLD_PURPOSE", "check".to_owned()),
            ]
        );
    }
}
