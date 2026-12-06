use fold_core::events::types;
use fold_core::object::ObjectHash;
use fold_core::reviews::checks::{CHECKS_FILE, ChecksFile};
use fold_core::{
    Actor, AddressedAs, EventActor, FoldError, MessageBody, NewEvent, ProposalId, Recipient,
    Target, TaskId, WorkerName, WorkspaceId, codes, policy,
};
use fold_store::StoreError;
use fold_store::reviews::preflight::{
    self, NewPreflight, PreflightResult, PreflightRow, insert_preflight,
};
use fold_store::workspaces::{self, WorkspaceRow};
use serde_json::json;
use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};

use super::super::{ReviewError, ReviewService};
use super::runner::{CommandSpec, run_commands_for};
use super::{TAIL_CHARS, TAIL_LINES, log_tail};
use crate::services::events::EventBuffer;
use crate::services::messages::send_from_fold_in_tx;
use crate::services::workspaces::{CreatedWorkspace, WorkspaceError};

/// Whether fold runs the `[setup]` of the checks file in a folder it just made.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SetupState {
    /// The setup runs in the background; a message from fold reports its end.
    Running,
    /// The folder's checks file has no `[setup]`, or no valid checks file, so nothing runs.
    None,
}

impl SetupState {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Running => "running",
            Self::None => "none",
        }
    }
}

impl ReviewService {
    /// [`crate::services::workspaces::WorkspaceService::create_workspace`], then the `[setup]` of the base tree's checks file in the new workspace, in the background.
    pub async fn create_workspace(
        &self,
        actor: &Actor,
        task: TaskId,
    ) -> Result<(CreatedWorkspace, SetupState), WorkspaceError> {
        let created = self.workspaces.create_workspace(actor, task).await?;
        let setup = self.start_setup(created.workspace.id, None).await;
        Ok((created, setup))
    }

    /// Starts the `[setup]` command of the checks file of `tree`, or of the workspace's base tree when `tree` is `None`, in `workspace`'s folder, so its dependencies are there before the worker builds. It runs under a machine-wide permit; a check run of the folder waits for it. At its end fold sends the folder's worker a message with the outcome and, after a failure, the end of the log. A folder whose tree has no checks file, an invalid one or one without `[setup]` starts nothing, and so does a read that fails: the first check run runs the setup anyway.
    pub(crate) async fn start_setup(
        &self,
        workspace: WorkspaceId,
        tree: Option<ObjectHash>,
    ) -> SetupState {
        match self.setup_of(workspace, tree).await {
            Ok(Some((row, run))) => {
                self.spawn_setup(row, run);
                SetupState::Running
            }
            Ok(None) => SetupState::None,
            Err(error) => {
                tracing::warn!(workspace = %workspace, code = error.log_code(), "the setup of a new folder was not started");
                SetupState::None
            }
        }
    }

    /// The folder's row and its setup command, if it has one.
    async fn setup_of(
        &self,
        workspace: WorkspaceId,
        tree: Option<ObjectHash>,
    ) -> Result<Option<(WorkspaceRow, String)>, ReviewError> {
        let Some(row) = workspaces::get_workspace(self.store.read(), workspace).await? else {
            return Ok(None);
        };
        let tree = match tree {
            Some(tree) => tree,
            None => {
                workspaces::get_by_number(self.store.read(), row.base)
                    .await?
                    .tree_hash
            }
        };
        let input = self.workspaces.checks_input(tree, tree).await?;
        let setup = input
            .file
            .and_then(|text| ChecksFile::parse(&text).ok())
            .and_then(|file| file.setup);
        Ok(setup.map(|run| (row, run)))
    }

    fn spawn_setup(&self, row: WorkspaceRow, run: String) {
        let service = self.clone();
        let done = self.checks.setup_started(row.id);
        self.checks.spawn(async move {
            let workspace = row.id;
            let permit = service.checks.permits().acquire().await;
            let owner = service
                .checks
                .owner(row.worker.as_ref().map(WorkerName::agent));
            let dir = service.workspaces.workspace_dir(&row);
            let results = run_commands_for(
                &owner,
                &dir,
                vec![setup_spec(run)],
                service.checks.limits(),
                &*service.clock,
            )
            .await;
            drop(permit);
            drop(done);
            let body = match results.first() {
                Some(result) if result.outcome.is_failure() => {
                    format!(
                        "The setup of fold-checks.toml failed in {workspace}{}. Fix it, or a check run of the folder fails the same way.\n\nThe end of its log:\n{}",
                        exit_text(result.exit_code),
                        log_tail(&result.log, TAIL_LINES, TAIL_CHARS)
                    )
                }
                _ => format!("The setup of fold-checks.toml passed in {workspace}."),
            };
            if let Err(error) = service.tell_setup(&row, &body).await {
                tracing::warn!(workspace = %workspace, code = error.log_code(), "the end of a setup was not told");
            }
            tracing::info!(workspace = %workspace, "the setup of a new folder ended");
        });
    }

    /// Sends `body` from fold to the folder's worker, linked to its task and its proposal.
    async fn tell_setup(&self, row: &WorkspaceRow, body: &str) -> Result<(), ReviewError> {
        let Some(worker) = row.worker.clone() else {
            return Ok(());
        };
        let task = row.task;
        let proposal: Option<ProposalId> = row.proposal;
        let body = MessageBody::parse(body)?;
        let now = self.clock.now();
        let mut buffer = EventBuffer::new();
        self.store
            .write(async |tx| {
                let to = Recipient {
                    target: Target::Worker(worker.clone()),
                    addressed_as: AddressedAs::Worker,
                };
                let task = match (task, proposal) {
                    (Some(task), _) => task,
                    (None, Some(proposal)) => {
                        match fold_store::reviews::get_proposal(tx.conn(), proposal).await? {
                            Some(row) => row.task,
                            None => return Ok::<_, ReviewError>(()),
                        }
                    }
                    (None, None) => return Ok(()),
                };
                send_from_fold_in_tx(tx, &mut buffer, vec![to], (task, proposal), &body, now)
                    .await?;
                Ok(())
            })
            .await?;
        self.bus.publish(buffer);
        Ok(())
    }
}

/// The `[setup]` command as the one required command of a run.
fn setup_spec(run: String) -> CommandSpec {
    CommandSpec {
        check: None,
        run,
        required: true,
        runs: true,
        timeout: None,
        max_parallel: None,
        build_slot_wait: None,
    }
}

/// ` (exit <code>)`, or nothing for a command that ended without a code.
fn exit_text(code: Option<i32>) -> String {
    code.map_or_else(String::new, |code| format!(" (exit {code})"))
}

/// What a human does about a failed setup preflight: the Needs you item's reason and the hint of the refused start.
pub const SETUP_PREFLIGHT_NEXT: &str = "fix what the [setup] of fold-checks.toml needs, such as a .env file or a running service, then run the setup again; or let task workers start anyway";

/// The refusal of a task worker start while the newest setup preflight of main failed and no human let starts continue.
pub(crate) fn setup_preflight_refusal(row: &PreflightRow) -> FoldError {
    FoldError::new(
        codes::SETUP_PREFLIGHT_FAILED,
        format!(
            "the [setup] of fold-checks.toml failed on main {}{}, so fold starts no task worker",
            row.revision,
            exit_text(row.exit_code)
        ),
    )
    .with_details([
        ("revision", json!(row.revision.to_string())),
        ("exit_code", json!(row.exit_code)),
    ])
    .with_hint(format!(
        "ask a human to act on the setup item of Needs you: {SETUP_PREFLIGHT_NEXT}; or call start_worker again with queue: true, and fold runs it once the setup passes or a human lets starts continue"
    ))
}

/// The refusal of a task worker start while the setup preflight of main runs or has no result for main's checks file yet.
pub(crate) fn setup_preflight_pending() -> FoldError {
    FoldError::new(
        codes::SETUP_PREFLIGHT_PENDING,
        "fold runs the [setup] of fold-checks.toml on main before task workers start, and its result is not there yet",
    )
    .with_hint("call start_worker again with queue: true, then end your turn: fold runs a queued start once the setup passes or a human lets starts continue")
}

/// The refusal of a run again while a preflight runs its setup or waits to run it.
fn preflight_running() -> FoldError {
    FoldError::new(
        codes::SETUP_PREFLIGHT_RUNNING,
        "the setup preflight of main runs now",
    )
    .with_hint("wait for setup.preflight_finished, then read Needs you again")
}

/// The count of setup preflights of main that run their setup or wait for the preflight lock to run it. A task worker start and a run again read it instead of the lock, since a check of main that finds the result stored holds the lock and runs nothing.
#[derive(Debug, Clone, Default)]
pub(crate) struct SetupRuns(Arc<AtomicUsize>);

impl SetupRuns {
    fn runs(&self) -> bool {
        self.0.load(Ordering::SeqCst) > 0
    }

    /// Marks a setup that runs until the guard drops.
    fn mark(&self) -> SetupRunning {
        self.0.fetch_add(1, Ordering::SeqCst);
        SetupRunning(Arc::clone(&self.0))
    }

    /// Marks a setup that runs, unless another one runs or waits to run.
    fn mark_alone(&self) -> Option<SetupRunning> {
        self.0
            .compare_exchange(0, 1, Ordering::SeqCst, Ordering::SeqCst)
            .ok()
            .map(|_| SetupRunning(Arc::clone(&self.0)))
    }
}

/// One mark of [`SetupRuns`], taken back when it drops.
struct SetupRunning(Arc<AtomicUsize>);

impl Drop for SetupRunning {
    fn drop(&mut self) {
        self.0.fetch_sub(1, Ordering::SeqCst);
    }
}

/// What main's checks file asks of a preflight, read from its tree.
struct MainSetup {
    revision: fold_core::RevisionId,
    tree: ObjectHash,
    /// The blob hash of main's checks file; `None` without one.
    checks_file: Option<ObjectHash>,
    /// The `[setup]` command; `None` without one, or when the file is not valid.
    setup: Option<String>,
}

impl ReviewService {
    /// Runs the `[setup]` of main's checks file in fold's check directory when no result is stored for that file, so a failing setup shows before task workers start. One preflight runs at a time; a caller that comes while one runs waits for it and then finds its result. A file without `[setup]` runs nothing; after a stored failure it stores `no_setup`, so the failure refuses no more starts.
    async fn ensure_setup_preflight(&self) -> Result<(), ReviewError> {
        let lock = self.checks.preflight();
        let running = lock.lock().await;
        #[cfg(feature = "failpoints")]
        fail::fail_point!("setup_preflight_locked");
        let ended = self.preflight_main(None).await;
        #[cfg(feature = "failpoints")]
        fail::fail_point!("setup_preflight_before_unlock");
        // The queue service reads only the lock, so a queued start that the event wakes must find it free.
        drop(running);
        if let Some(buffer) = ended? {
            self.bus.publish(buffer);
        }
        Ok(())
    }

    /// Whether a task worker start waits for the setup preflight: a preflight runs its setup or waits to run it, or main's checks file has no stored result and either has a `[setup]` or follows a failure that still refuses starts. The stored result decides while a preflight holds its lock without running a setup, such as a check of main that finds the result stored. A due preflight that does not run yet starts in the background, so the caller answers at once.
    pub(crate) async fn setup_preflight_due(&self) -> Result<bool, ReviewError> {
        if self.checks.setup_runs().runs() {
            return Ok(true);
        }
        let main = self.main_setup().await?;
        let latest = preflight::latest_preflight(self.store.read()).await?;
        let stored = latest
            .as_ref()
            .is_some_and(|row| row.checks_file == main.checks_file);
        let due = !stored
            && (main.setup.is_some() || latest.as_ref().is_some_and(PreflightRow::refuses_starts));
        if due {
            self.spawn_ensure();
        }
        Ok(due)
    }

    /// Calls [`ReviewService::ensure_setup_preflight`] in the background once now, at the open of a project after its init or a daemon start, and after each `main.advanced`, until the bus closes; so the preflight runs again only when main's checks file changed.
    pub(crate) fn follow_setup_preflight(&self) {
        let service = self.clone();
        let mut events = self.bus.subscribe();
        let mut closing = self.bus.closing();
        tokio::spawn(async move {
            let mut due = true;
            loop {
                if due {
                    service.spawn_ensure();
                }
                due = tokio::select! {
                    biased;
                    _ = closing.wait_for(|closed| *closed) => return,
                    received = events.recv() => match received {
                        Ok(crate::services::events::BusMessage::Durable(event)) => {
                            event.event_type == types::MAIN_ADVANCED
                        }
                        Ok(crate::services::events::BusMessage::Live(_)) => false,
                        Err(tokio::sync::broadcast::error::RecvError::Lagged(_)) => true,
                        Err(tokio::sync::broadcast::error::RecvError::Closed) => return,
                    },
                };
            }
        });
    }

    /// [`ReviewService::ensure_setup_preflight`] as one of the project's check runs, which a project's close aborts.
    fn spawn_ensure(&self) {
        let service = self.clone();
        self.checks.spawn(async move {
            if let Err(error) = service.ensure_setup_preflight().await {
                tracing::warn!(
                    code = error.log_code(),
                    "the setup preflight of main did not run"
                );
            }
        });
    }

    /// A human's run again of the preflight on main's current checks file, whatever result is stored, in the background; gives main's revision whose file runs, and a `setup.preflight_finished` reports its end. It waits in the background for a preflight that holds the lock without running a setup. Refused while a preflight runs its setup or waits to run it, and when main's file has no `[setup]`.
    pub async fn run_setup_preflight_again(
        &self,
        actor: &Actor,
    ) -> Result<fold_core::RevisionId, ReviewError> {
        policy::can_act_on_setup_preflight(actor).map_err(FoldError::from)?;
        let main = self.main_setup().await?;
        if main.setup.is_none() {
            return Err(FoldError::new(
                codes::INVALID_REQUEST,
                format!("{CHECKS_FILE} on main {} has no valid [setup]", main.revision),
            )
            .with_details([("reason", json!("no_setup"))])
            .with_hint("add a [setup] to fold-checks.toml on main, or leave it out: without one fold runs no preflight")
            .into());
        }
        let running = self
            .checks
            .setup_runs()
            .mark_alone()
            .ok_or_else(preflight_running)?;
        let lock = self.checks.preflight();
        let service = self.clone();
        self.checks.spawn(async move {
            let held = lock.lock().await;
            let ended = service.preflight_main(Some(running)).await;
            drop(held);
            match ended {
                Ok(Some(buffer)) => service.bus.publish(buffer),
                Ok(None) => {}
                Err(error) => tracing::warn!(
                    code = error.log_code(),
                    "the setup preflight of main did not run again"
                ),
            }
        });
        Ok(main.revision)
    }

    /// A human lets task workers start despite the newest preflight's failure, with `setup.preflight_overridden`; gives the revision of that preflight. Refused when the newest result is no failure that waits for a human.
    pub async fn override_setup_preflight(
        &self,
        actor: &Actor,
    ) -> Result<fold_core::RevisionId, ReviewError> {
        policy::can_act_on_setup_preflight(actor).map_err(FoldError::from)?;
        let by = actor.event_actor();
        let now = self.clock.now();
        let mut buffer = EventBuffer::new();
        let revision = self
            .store
            .write(async |tx| {
                let Some(row) = preflight::latest_preflight(tx.conn()).await? else {
                    return Err(no_failure());
                };
                if !preflight::override_latest_failure(tx, by.as_str(), now).await? {
                    return Err(no_failure());
                }
                let event = NewEvent::new(types::SETUP_PREFLIGHT_OVERRIDDEN, by.clone())?
                    .revision(row.revision)
                    .data(json!({"revision": row.revision.to_string()}))?;
                buffer.append(tx, &event, now).await?;
                Ok::<_, ReviewError>(row.revision)
            })
            .await?;
        self.bus.publish(buffer);
        tracing::info!(revision = %revision, "a human let task workers start despite the failed setup preflight");
        Ok(revision)
    }

    async fn main_setup(&self) -> Result<MainSetup, ReviewError> {
        let head = workspaces::head(self.store.read())
            .await?
            .ok_or(StoreError::Corrupt("refs.main"))?;
        let input = self
            .workspaces
            .checks_input(head.tree_hash, head.tree_hash)
            .await?;
        Ok(MainSetup {
            revision: head.number,
            tree: head.tree_hash,
            checks_file: input.tree_entry.map(|entry| entry.hash),
            setup: input
                .file
                .and_then(|text| ChecksFile::parse(&text).ok())
                .and_then(|file| file.setup),
        })
    }

    /// The preflight itself, under the preflight lock the caller holds; a run again passes its mark in `again` and runs whatever result is stored. A preflight that runs a setup or stores `no_setup` holds a mark until the result is stored or it fails; one that finds the result stored, or nothing to store, takes none. Gives the committed `setup.preflight_finished` for the caller to publish after it lets go of the lock, or `None` when nothing was stored. A fault of fold, such as a check directory that cannot take main's tree, stores no result, so the next call runs it again.
    async fn preflight_main(
        &self,
        again: Option<SetupRunning>,
    ) -> Result<Option<EventBuffer>, ReviewError> {
        let main = self.main_setup().await?;
        let latest = preflight::latest_preflight(self.store.read()).await?;
        if again.is_none()
            && latest
                .as_ref()
                .is_some_and(|row| row.checks_file == main.checks_file)
        {
            return Ok(None);
        }
        let started_at = self.clock.now();
        let Some(run) = main.setup.clone() else {
            if latest.as_ref().is_some_and(PreflightRow::refuses_starts) {
                let _running = again.unwrap_or_else(|| self.checks.setup_runs().mark());
                return self
                    .store_preflight(&main, PreflightResult::NoSetup, None, "", started_at)
                    .await
                    .map(Some);
            }
            return Ok(None);
        };
        let _running = again.unwrap_or_else(|| self.checks.setup_runs().mark());
        let lock = self.checks.check_dir();
        let held = lock.lock().await;
        let permit = self.checks.permits().acquire().await;
        let dir = self
            .workspaces
            .check_dir_to(main.tree, self.checks.dir_work().await)
            .await?;
        let results = run_commands_for(
            &self.checks.owner(None),
            &dir,
            vec![setup_spec(run)],
            self.checks.limits(),
            &*self.clock,
        )
        .await;
        drop(permit);
        drop(held);
        let Some(result) = results.first() else {
            return Ok(None);
        };
        if result.fault {
            tracing::warn!(revision = %main.revision, "the setup preflight of main could not start or be waited for");
            return Ok(None);
        }
        let stored = if result.outcome.is_failure() {
            let log = log_tail(&result.log, TAIL_LINES, TAIL_CHARS);
            self.store_preflight(
                &main,
                PreflightResult::Failed,
                result.exit_code,
                &log,
                started_at,
            )
            .await
        } else {
            self.store_preflight(&main, PreflightResult::Passed, None, "", started_at)
                .await
        };
        stored.map(Some)
    }

    async fn store_preflight(
        &self,
        main: &MainSetup,
        result: PreflightResult,
        exit_code: Option<i32>,
        log: &str,
        started_at: fold_core::Timestamp,
    ) -> Result<EventBuffer, ReviewError> {
        let now = self.clock.now();
        let new = NewPreflight {
            revision: main.revision,
            checks_file: main.checks_file,
            result,
            exit_code,
            log,
            started_at,
            finished_at: now,
        };
        let mut buffer = EventBuffer::new();
        self.store
            .write(async |tx| {
                insert_preflight(tx, &new).await?;
                let event = NewEvent::new(types::SETUP_PREFLIGHT_FINISHED, EventActor::fold())?
                    .revision(main.revision)
                    .data(json!({
                        "revision": main.revision.to_string(),
                        "result": result.as_str(),
                        "exit_code": exit_code,
                    }))?;
                buffer.append(tx, &event, now).await?;
                Ok::<_, ReviewError>(())
            })
            .await?;
        tracing::info!(revision = %main.revision, result = result.as_str(), "the setup preflight of main ended");
        Ok(buffer)
    }
}

fn no_failure() -> ReviewError {
    FoldError::new(
        codes::INVALID_REQUEST,
        "the newest setup preflight of main did not fail, or a human already let starts continue",
    )
    .with_details([("reason", json!("no_failed_preflight"))])
    .with_hint("read Needs you again: the item is gone")
    .into()
}
