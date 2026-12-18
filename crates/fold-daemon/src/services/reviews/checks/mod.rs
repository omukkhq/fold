use std::time::Duration;

use fold_core::events::types;
use fold_core::object::ObjectHash;
use fold_core::reviews::ProposalIntent;
use fold_core::reviews::checks::{
    ChecksFile, FolderKind, Outcome, Purpose, RunReason, RunState, Stage, checks_file_changed,
    runs_any,
};
use fold_core::{
    Actor, AddressedAs, CheckRunId, Clock, EventActor, FoldError, IdKind, MessageBody, NewEvent,
    ProposalId, Recipient, Target, TaskId, Timestamp, WorkerName, WorkspaceId, codes, policy,
};
use fold_store::reviews::checks::{
    self, CheckResultRow, CheckRunRow, FlakyCheck, NewCheckResult, NewCheckRun, NewlyFlaky,
};
use fold_store::tasks::claims;
use fold_store::workspaces::{self, WorkspaceRow, WorkspaceState};
use fold_store::{SqliteConnection, Store, StoreError, WriteTx, counters, tasks};
use serde_json::json;
use tracing::Instrument as _;

use super::human_edits::current_version;
use super::proposals::{
    Proposed, VersionInput, add_version_in_tx, no_task_workspace, open_in_tx, same_workspace,
    usable_workspace,
};
use super::{ReviewError, ReviewService};
use crate::services::events::{EventBuffer, EventBus};
use crate::services::messages::send_from_fold_in_tx;
use crate::services::tasks::{TaskError, closed_refusal, proposal_kind_refusal, task_not_found};
use crate::services::workspaces::{ChecksInput, ProposalSnapshot};

mod cancel;
mod clean;
mod folder;
mod integration;
mod list;
mod logs;
pub mod memory;
mod repeats;
mod runner;
mod setup;

pub use cancel::CancelTarget;
pub use clean::{CLEANED_LIST_LIMIT, CleanedCheckDir, MAX_CLEAN_PATHS, UnreadablePath};
pub use fold_core::reviews::checks::CancelCause;
pub use fold_store::reviews::checks::{ListedRun, QueuedWait, RunFilter};
pub use folder::{CHECKS_FOLDER, CleanupResult, CleanupRun, FolderEnv, SetupOutcome};
pub(crate) use integration::{
    Checked, DirectIntegrating, Integrating, IntegrationChecks, PassedRun,
    direct_fold_failed_refusal, fold_failed_refusal, setup_failed_refusal,
};
pub use list::{CheckRunList, QueueKind, QueuedRun, QueuedRunSubject};
pub use logs::{
    LINES_CHARS, LOG_FILE_LIMIT, LogLines, LogQuery, MATCH_LINES, RANGE_LINES, RunningOutput,
    Selected, log_file, logs_dir, select_lines, sweep_logs,
};
pub(crate) use runner::HeldRequest;
pub(super) use runner::{CancelRequest, CancelWatch};
pub use runner::{
    CheckPermits, CheckRunner, CheckSettings, CommandResult, CommandSpec, DEFAULT_NICE, FOLDER_ENV,
    LOG_LIMIT, MEMORY_TICK, RunGate, RunLimits, SlotTicket, commands, run_commands,
    run_commands_for, run_gated_commands, run_gated_commands_for,
};
pub use setup::SETUP_PREFLIGHT_NEXT;
pub(crate) use setup::{setup_preflight_pending, setup_preflight_refusal};

/// The most lines of a failed command's log a result message carries.
const TAIL_LINES: usize = 30;

/// The window of `list_flaky_checks` when the caller gives none.
pub const FLAKY_DAYS_DEFAULT: u32 = 14;

/// The longest window of `list_flaky_checks`.
pub const FLAKY_DAYS_MAX: u32 = 365;

/// The most characters of a failed command's log a result message carries.
const TAIL_CHARS: usize = 3000;

/// One stored run with its results.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CheckRunView {
    pub run: CheckRunRow,
    /// In run order; each log is empty unless the read asked for logs.
    pub results: Vec<CheckResultRow>,
    /// The positions of the failed results that a later pass of the same check on the same tree made flaky.
    pub flaky: Vec<u32>,
    /// Since when the running run holds its permit and waits for free memory before its commands start.
    pub waiting_for_memory: Option<Timestamp>,
    /// The check whose `max_parallel` the running run waits for before that check's command starts, and since when.
    pub waiting_for_check: Option<(String, Timestamp)>,
    /// The run's place in the queue for a run place under `[runs] max_parallel_runs`, from 1 at the front; `None` when it does not wait for one.
    pub waiting_for_run_slot: Option<usize>,
    /// Since when a command of the running run waits for a slot of the machine's build gate.
    pub waiting_for_build_slot: Option<Timestamp>,
    /// The command that runs now and the end of its output so far; `None` unless the run is running and one of its commands runs.
    pub running: Option<RunningOutput>,
}

/// What a request for checks started.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Started {
    /// fold runs the checks in the background and sends the result as a message.
    Running {
        run: CheckRunId,
        task: TaskId,
        workspace: WorkspaceId,
    },
    /// The tree has no `fold-checks.toml`, or no check of the stage runs for its change.
    NoChecks,
}

/// How a run ended, before its row says so.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) struct Verdict {
    pub state: RunState,
    pub reason: Option<RunReason>,
}

impl Verdict {
    pub(super) fn passed() -> Self {
        Self {
            state: RunState::Passed,
            reason: None,
        }
    }

    pub(super) fn failed(reason: RunReason) -> Self {
        Self {
            state: RunState::Failed,
            reason: Some(reason),
        }
    }

    /// From the commands' results alone: a command that a signal fold did not send ended, then a command that found no build gate slot in time, then a blocking setup failure, then a blocking check failure, else a pass. A killed command or one without a slot fails the run even when it is not required, because no later command of the run started.
    pub(super) fn of(results: &[CommandResult]) -> Self {
        if results.iter().any(|result| result.killed.is_some()) {
            return Self::failed(RunReason::Killed);
        }
        if results.iter().any(|result| result.no_build_slot) {
            return Self::failed(RunReason::NoBuildSlot);
        }
        if results
            .iter()
            .any(|result| result.check.is_none() && result.blocks())
        {
            return Self::failed(RunReason::SetupFailed);
        }
        if results.iter().any(CommandResult::blocks) {
            return Self::failed(RunReason::CheckFailed);
        }
        Self::passed()
    }
}

/// Whether `verdict` failed a run only because its setup command ran and exited with an error: not a time-out, a kill, a wait for a build slot or a command fold could not start, which have reasons or a fault of their own. Such a failure can come from fold's check directory, such as a folder the daemon's user cannot write, as much as from the change.
pub(super) fn setup_failed_alone(results: &[CommandResult], verdict: Verdict) -> bool {
    verdict == Verdict::failed(RunReason::SetupFailed)
        && results.iter().any(|result| {
            result.check.is_none()
                && result.outcome == Outcome::Failed
                && !result.fault
                && result.killed.is_none()
                && !result.no_build_slot
        })
}

/// What a run carries to its end: the commands, whether the checked tree changes the checks file, and the actor whose command waits.
#[derive(Debug, Clone)]
pub(super) struct GateJob {
    pub specs: Vec<CommandSpec>,
    pub checks_changed: bool,
    /// The reviewer's fix a `review_fix` run waits to make.
    pub fix: Option<FixJob>,
    /// The `[runs] max_parallel_runs` of the checked tree's file.
    pub max_parallel_runs: Option<std::num::NonZeroUsize>,
}

/// What a reviewer's fix needs at the end of its run, beyond the stored run.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) struct FixJob {
    /// The version the reviewer fixed, which its checkout holds.
    pub version: u32,
    pub checkout: WorkspaceId,
    /// How many files the fix names.
    pub files: usize,
}

/// What the proposal checks decide for a version about to be made.
#[derive(Debug, Clone)]
pub(super) enum GateDecision {
    /// Make the version now: the tree has no proposal check to run, or a passed run of the same files on the same base stands.
    Ready { checks_changed: bool },
    /// Run the checks first.
    Run(GateJob),
}

impl ReviewService {
    /// Starts a run of the proposal checks in the actor's own task workspace of `task`, by the worker that owns it: the workspace's recorded files are snapshotted, and that tree on the workspace's base is what is checked. The call returns at once; fold runs the setup and the checks in the workspace and sends the result to the worker as a message from fold. A tree without `fold-checks.toml`, or whose change no proposal check runs for, starts nothing. An invalid file is refused with `checks_file_invalid`, a second run while one goes in the workspace with `checks_running`, and a run of files whose last runs on the same base failed the same way twice with `checks_repeated_failure`.
    pub async fn run_checks(&self, actor: &Actor, task: TaskId) -> Result<Started, ReviewError> {
        let workspace = self.checks_workspace(actor, task).await?;
        let snapshot = self.workspaces.snapshot_for_proposal(&workspace).await?;
        let tree = snapshot.tree;
        drop(snapshot);
        let folder = FolderEnv::of(&workspace, FolderKind::Check);
        let (job, _) = self.proposal_checks(workspace.base, tree, &folder).await?;
        let Some(job) = job else {
            return Ok(Started::NoChecks);
        };
        let ticket = self.checks.slot_ticket(job.max_parallel_runs);
        let run = self
            .start_proposal_run(
                actor,
                &workspace,
                tree,
                Purpose::Check,
                (Waiting::default(), &ticket),
            )
            .await?;
        let started = Started::Running {
            run: run.id,
            task,
            workspace: workspace.id,
        };
        self.spawn_proposal_run(run, job, actor.clone(), ticket);
        Ok(started)
    }

    /// One stored run with its results, and their logs when `logs` is true.
    pub async fn get_check_run(
        &self,
        actor: &Actor,
        run: CheckRunId,
        logs: bool,
    ) -> Result<CheckRunView, ReviewError> {
        let mut read = self.store.read().begin().await.map_err(StoreError::from)?;
        let row = checks::get_run(&mut *read, run)
            .await?
            .ok_or_else(|| run_not_found(actor, run))?;
        let view = view_of(&mut read, &self.checks, row, logs).await?;
        read.commit().await.map_err(StoreError::from)?;
        Ok(view)
    }

    /// The lines of the log of the command `check` (a check's name, or `setup`) of the run `view` shows that `query` selects. The log is the output so far of a running command, the command's log file, or the stored end of its log when it has no file, such as after gc removed it. A name that is no command of the run is `invalid_request` with `details.reason` `unknown_check`.
    pub async fn check_log(
        &self,
        view: &CheckRunView,
        check: &str,
        query: &LogQuery,
    ) -> Result<LogLines, ReviewError> {
        query.check()?;
        let named = |name: &Option<String>| match name {
            None => check == "setup",
            Some(name) => name == check,
        };
        let live = self.checks.run_output(view.run.id);
        let stored = view.results.iter().find(|result| named(&result.check));
        let (position, name) = match (stored, &live) {
            (Some(result), _) => (result.position, result.check.clone()),
            (None, Some(live)) => {
                let found = (0_u32..)
                    .zip(&live.commands)
                    .find(|(_, name)| named(name))
                    .map(|(position, name)| (position, name.clone()));
                found.ok_or_else(|| unknown_check(view.run.id))?
            }
            (None, None) => return Err(unknown_check(view.run.id)),
        };
        let running = live
            .as_ref()
            .and_then(|live| live.running.as_ref())
            .filter(|(at, _)| *at == position)
            .map(|(_, output)| crate::support::lock(output).file());
        let file = match (running, self.checks.logs()) {
            (Some(bytes), _) => Some(bytes),
            (None, Some(logs)) => logs::read_log(logs, view.run.id, position).await?,
            (None, None) => None,
        };
        let whole = file.is_some();
        let bytes = file
            .or_else(|| stored.map(|result| result.log.clone()))
            .unwrap_or_default();
        Ok(LogLines {
            check: name,
            position,
            whole,
            selected: select_lines(&bytes, query),
        })
    }

    /// The checks with flaky failures in the runs of the last `days` days, the most flaky first, then by name. `days` is 1 to [`FLAKY_DAYS_MAX`]; a window that reaches before the clock's start counts every run.
    pub async fn flaky_checks(&self, days: u32) -> Result<Vec<FlakyCheck>, ReviewError> {
        if !(1..=FLAKY_DAYS_MAX).contains(&days) {
            return Err(FoldError::new(
                codes::INVALID_REQUEST,
                format!("days is 1 to {FLAKY_DAYS_MAX}"),
            )
            .with_details([("field", json!("days"))])
            .with_hint(
                "call list_flaky_checks again with days from 1 to 365, or leave it out for 14",
            )
            .into());
        }
        let window = Duration::from_secs(u64::from(days) * 86_400);
        let since = self
            .clock
            .now()
            .checked_sub(window)
            .unwrap_or(Timestamp::EPOCH);
        Ok(checks::flaky_checks(self.store.read(), since).await?)
    }

    /// The task workspace a worker runs checks in: the task is open and of a kind with a proposal, and the actor's worker owns its active workspace.
    async fn checks_workspace(
        &self,
        actor: &Actor,
        task: TaskId,
    ) -> Result<WorkspaceRow, ReviewError> {
        let read = self.store.read();
        let row = tasks::get_by_number(read, task)
            .await?
            .ok_or_else(|| task_not_found(task))?;
        if let Some(refusal) = closed_refusal(&row).or_else(|| proposal_kind_refusal(&row)) {
            return Err(refusal.into());
        }
        let live = workspaces::live_task_workspace(read, task).await?;
        let Some(found) = &live else {
            return Err(no_task_workspace(task));
        };
        let owner = found.worker.clone();
        policy::can_run_checks(actor, owner.as_ref()).map_err(|denied| {
            FoldError::from(denied).with_details([
                ("task", json!(task.to_string())),
                ("owner", json!(owner.as_ref().map(WorkerName::as_str))),
            ])
        })?;
        let owner = owner.ok_or(StoreError::Corrupt("workspaces.worker_id"))?;
        usable_workspace(live, task, &owner)
    }

    /// The commands of a proposal-stage run of `tree` on `base` in the folder `folder`, or `None` when the tree has no checks file or no proposal check runs for the change, and whether the change adds, changes or removes the checks file.
    async fn proposal_checks(
        &self,
        base: fold_core::RevisionId,
        tree: ObjectHash,
        folder: &FolderEnv,
    ) -> Result<(Option<GateJob>, bool), ReviewError> {
        let input = self.checks_input_of(base, tree).await?;
        let checks_changed =
            checks_file_changed(input.base_entry.as_ref(), input.tree_entry.as_ref());
        let Some(text) = input.file else {
            return Ok((None, checks_changed));
        };
        let file = ChecksFile::parse(&text)?;
        let plan = file.plan(Stage::Proposal, &input.changed);
        if !runs_any(&plan) {
            return Ok((None, checks_changed));
        }
        let job = GateJob {
            specs: runner::commands(&file, &plan, folder),
            checks_changed,
            fix: None,
            max_parallel_runs: file.max_parallel_runs,
        };
        Ok((Some(job), checks_changed))
    }

    /// The checks file and the changed paths between the tree of revision `base` and `tree`.
    async fn checks_input_of(
        &self,
        base: fold_core::RevisionId,
        tree: ObjectHash,
    ) -> Result<ChecksInput, ReviewError> {
        let base_tree = workspaces::get_by_number(self.store.read(), base)
            .await?
            .tree_hash;
        Ok(self.workspaces.checks_input(base_tree, tree).await?)
    }

    /// Whether `tree` adds, changes or removes the checks file against the tree of revision `base`.
    pub(super) async fn changes_checks_file(
        &self,
        base: fold_core::RevisionId,
        tree: ObjectHash,
    ) -> Result<bool, ReviewError> {
        let input = self.checks_input_of(base, tree).await?;
        Ok(checks_file_changed(
            input.base_entry.as_ref(),
            input.tree_entry.as_ref(),
        ))
    }

    /// The proposal checks of a version about to be made from `snapped` with `tree`. The tracker is the workspace's newest ended run: when its checks passed on the workspace's base and this tree, the same files were checked already and nothing runs again. That holds also for a run that passed but whose command was refused by then, such as one whose claim was lost meanwhile.
    pub(super) async fn proposal_gate(
        &self,
        snapped: &WorkspaceRow,
        tree: ObjectHash,
    ) -> Result<GateDecision, ReviewError> {
        self.gate_in(snapped.id, snapped.base, tree).await
    }

    /// [`ReviewService::proposal_gate`] of `tree` on `base`, with the tracker of the directory `workspace` the checks run in.
    pub(super) async fn gate_in(
        &self,
        workspace: WorkspaceId,
        base: fold_core::RevisionId,
        tree: ObjectHash,
    ) -> Result<GateDecision, ReviewError> {
        let row = workspaces::get_workspace(self.store.read(), workspace)
            .await?
            .ok_or(StoreError::Corrupt("workspaces.number"))?;
        let folder = FolderEnv::of(&row, FolderKind::Check);
        let (job, checks_changed) = self.proposal_checks(base, tree, &folder).await?;
        let Some(job) = job else {
            return Ok(GateDecision::Ready { checks_changed });
        };
        let last = checks::last_finished_proposal_run(self.store.read(), workspace).await?;
        let reused = last.is_some_and(|last| {
            let green = last.state == RunState::Passed
                || (last.state == RunState::Stopped && last.reason == Some(RunReason::Refused));
            green && last.base == base && last.tree == tree
        });
        if reused {
            return Ok(GateDecision::Ready { checks_changed });
        }
        Ok(GateDecision::Run(job))
    }

    /// Starts the run a proposal command waits on and answers at once.
    pub(super) async fn start_gate(
        &self,
        actor: &Actor,
        snapped: &WorkspaceRow,
        tree: ObjectHash,
        purpose: Purpose,
        waiting: Waiting<'_>,
        job: GateJob,
    ) -> Result<Proposed, ReviewError> {
        let ticket = self.checks.slot_ticket(job.max_parallel_runs);
        let run = self
            .start_proposal_run(actor, snapped, tree, purpose, (waiting, &ticket))
            .await?;
        let checking = Proposed::Checking {
            run: run.id,
            task: run.task_run()?,
            workspace: snapped.id,
        };
        self.spawn_proposal_run(run, job, actor.clone(), ticket);
        Ok(checking)
    }

    /// Writes the running run of `tree` in `snapped`, with `checks.started`, after the same refusals again on the writer: the task's active workspace is still `snapped` on the same base and owned by the actor's worker. On the writer too, so that no run can end between the decision and the write, a run of files whose last runs on the same base failed the same way twice is refused with `checks_repeated_failure`, whichever of `run_checks`, `create_proposal` and `update_proposal` asks for it. `ticket` is the run's place under `[runs] max_parallel_runs`, which `checks.started` shows while the run waits for it and which is bound to the run once it is written.
    pub(super) async fn start_proposal_run(
        &self,
        actor: &Actor,
        snapped: &WorkspaceRow,
        tree: ObjectHash,
        purpose: Purpose,
        (waiting, ticket): (Waiting<'_>, &SlotTicket),
    ) -> Result<CheckRunRow, ReviewError> {
        let task = snapped
            .task
            .ok_or(StoreError::Corrupt("workspaces.task_id"))?;
        let now = self.clock.now();
        let label = actor.event_actor();
        let mut buffer = EventBuffer::new();
        #[cfg(feature = "failpoints")]
        fail::fail_point!("checks_run_before_write");
        let run = self
            .store
            .write(async |tx| {
                let live = workspaces::live_task_workspace(tx.conn(), task)
                    .await?
                    .ok_or_else(|| no_task_workspace(task))?;
                policy::can_run_checks(actor, live.worker.as_ref()).map_err(FoldError::from)?;
                same_workspace(snapped, &live)?;
                repeats::refuse_repeated_failure(tx.conn(), actor, (task, live.base, tree), now)
                    .await?;
                let new = NewProposalRun {
                    purpose,
                    task,
                    workspace: live.id,
                    worker_id: live.worker_id,
                    base: live.base,
                    tree,
                    actor: &label,
                    waiting,
                    slot: ticket.position(),
                };
                insert_proposal_run(tx, &mut buffer, &new, now).await
            })
            .await?;
        ticket.bind(run.id);
        self.bus.publish(buffer);
        self.workspaces.checks_changed().await;
        tracing::info!(run = %run.id, task = %task, workspace = %snapped.id, purpose = purpose.as_str(), "check run started");
        Ok(run)
    }

    /// Runs the commands of `run` in the background and ends it. A cancel reaches the run from here on, also while it waits for its place under `[runs] max_parallel_runs`, which it holds until it ends, or for the `[setup]` of its folder.
    pub(super) fn spawn_proposal_run(
        &self,
        run: CheckRunRow,
        job: GateJob,
        actor: Actor,
        ticket: SlotTicket,
    ) {
        let service = self.clone();
        let cancel = self.checks.watch_cancel(run.id);
        self.checks.spawn(async move {
            let id = run.id;
            if let Err(error) = service
                .complete_proposal_run(run, job, actor, cancel, ticket)
                .await
            {
                tracing::warn!(run = %id, code = error.log_code(), "a check run could not end; the next start of the daemon ends it as stopped");
            }
        });
    }

    /// Takes a machine-wide permit, runs the commands in the workspace and snapshots it again. The run fails when the snapshot differs from the checked tree, or when the workspace was replaced, synced or restored meanwhile. A scan of the live state that finds an edit of a tracked file meanwhile ends the run at once, without waiting for its commands, once a snapshot confirms it, and so does a cancel. A passed run of a proposal command then makes its version; a run whose command is refused by then, such as a claim that was taken over, ends as stopped with the refusal in its message.
    async fn complete_proposal_run(
        &self,
        run: CheckRunRow,
        job: GateJob,
        actor: Actor,
        mut cancel: CancelWatch,
        ticket: SlotTicket,
    ) -> Result<(), ReviewError> {
        let current = checks::get_run(self.store.read(), run.id).await?;
        if current.is_none_or(|row| row.state != RunState::Running) {
            return Ok(());
        }
        if run.purpose == Purpose::ReviewFix {
            return self.complete_fix_run(run, job, actor, cancel, ticket).await;
        }
        let workspace = run
            .workspace
            .ok_or(StoreError::Corrupt("check_runs.workspace_id"))?;
        let row = workspaces::get_workspace(self.store.read(), workspace)
            .await?
            .ok_or(StoreError::Corrupt("check_runs.workspace_id"))?;
        let edits = self.workspaces.watch_edits(workspace);
        let commands = async {
            ticket.ready().await;
            self.checks.setup_finished(workspace).await;
            let permit = self
                .checks
                .start_permit(run.id, run.stage, &*self.clock)
                .await;
            let dir = self.workspaces.workspace_dir(&row);
            let owner = self
                .checks
                .owner(run.worker.as_ref().map(WorkerName::agent));
            let results = run_gated_commands_for(
                Some(&self.checks.gate(run.id)),
                &owner,
                &dir,
                job.specs.clone(),
                self.checks.limits(),
                &*self.clock,
            )
            .instrument(tracing::info_span!("check_run", run = %run.id))
            .await;
            drop(permit);
            results
        };
        let results = match self
            .until_first_edit(&run, edits, &mut cancel, commands)
            .await?
        {
            Ran::Ended(results) => results,
            Ran::Edited(path) => return self.end_edited_run(&run, &path).await,
            Ran::Cancelled(request) => return self.end_on_cancel(&run, request).await,
        };
        let (mut verdict, checked) = self.recheck_workspace(&run, &results).await?;
        let mut refused = None;
        if verdict.state == RunState::Passed
            && matches!(
                run.purpose,
                Purpose::CreateProposal | Purpose::UpdateProposal
            )
            && let Some((live, snapshot)) = checked
        {
            let gated = Gated {
                run: &run,
                results: &results,
                job: &job,
                actor: &actor,
                snapped: &live,
            };
            match self.make_version(gated, snapshot).await {
                Ok(()) => return Ok(()),
                Err(error) if is_refusal(&error) => {
                    verdict = Verdict {
                        state: RunState::Stopped,
                        reason: Some(RunReason::Refused),
                    };
                    refused = Some(error);
                }
                Err(error) => return Err(error),
            }
        }
        self.end_proposal_run(&run, &results, verdict, refused.as_ref())
            .await
    }

    /// The results of `commands`, unless a cancel comes first, or a scan finds an edit first and a snapshot of the workspace then differs from the checked tree: the commands are dropped, which kills their process groups or ends their wait for a permit, and the cancel or the edited path is returned. An edit the snapshot does not confirm, such as a scan of a write made before the run's snapshot, and a workspace that could not be snapshotted or was synced or restored leave the commands running, so `recheck_workspace` at the end of the run decides them.
    pub(super) async fn until_first_edit(
        &self,
        run: &CheckRunRow,
        mut edits: Option<crate::live::EditWatch>,
        cancel: &mut CancelWatch,
        commands: impl Future<Output = Vec<CommandResult>>,
    ) -> Result<Ran, ReviewError> {
        let mut commands = std::pin::pin!(commands);
        loop {
            let path = tokio::select! {
                results = &mut commands => return Ok(Ran::Ended(results)),
                request = cancel.next() => return Ok(Ran::Cancelled(request)),
                path = next_edit(&mut edits) => path,
            };
            let Some(path) = path else {
                edits = None;
                continue;
            };
            let (verdict, checked) = self.recheck_workspace(run, &[]).await?;
            drop(checked);
            if verdict.reason == Some(RunReason::FilesChanged) {
                tracing::info!(run = %run.id, "an edit in the workspace stopped the check run");
                return Ok(Ran::Edited(path));
            }
        }
    }

    /// The end of a run that an edit stopped as `files_changed`, with the changed path in `checks.finished`.
    pub(super) async fn end_edited_run(
        &self,
        run: &CheckRunRow,
        path: &str,
    ) -> Result<(), ReviewError> {
        let extra = json!({ "path": path });
        self.end_cut_run(
            run,
            RunReason::FilesChanged,
            &extra,
            &edited_message(run, path),
            None,
        )
        .await
    }

    /// The end of a run that `by` cancelled, as `cancelled` with `by` in `checks.finished` and, with the cause, in the run's cancel columns; the commands were dropped before.
    pub(super) async fn end_cancelled_run(
        &self,
        run: &CheckRunRow,
        by: &EventActor,
        cause: Option<&CancelCause>,
    ) -> Result<(), ReviewError> {
        let mut extra = json!({ "by": by.as_str() });
        if let (Some(extra), Some(cause)) = (extra.as_object_mut(), cause)
            && let Some(keys) = cause.event_data().as_object()
        {
            extra.extend(keys.clone());
        }
        self.end_cut_run(
            run,
            RunReason::Cancelled,
            &extra,
            &cancelled_message(run, by, cause),
            Some((by, cause)),
        )
        .await
    }

    /// [`ReviewService::end_cancelled_run`] of `request`, which hears once the run has ended, whether this end wrote it or not.
    pub(super) async fn end_on_cancel(
        &self,
        run: &CheckRunRow,
        request: CancelRequest,
    ) -> Result<(), ReviewError> {
        let ended = self
            .end_cancelled_run(run, &request.by, request.cause.as_ref())
            .await;
        let _ = request.ended.send(());
        ended
    }

    /// One write transaction: the end of a run cut short before its commands ended, failed with `reason`, without results, with `extra` in `checks.finished`, the cancel actor and cause in the run when `cancel` names them, and `body` to the requesting worker.
    async fn end_cut_run(
        &self,
        run: &CheckRunRow,
        reason: RunReason,
        extra: &serde_json::Value,
        body: &str,
        cancel: Option<(&EventActor, Option<&CancelCause>)>,
    ) -> Result<(), ReviewError> {
        let verdict = Verdict::failed(reason);
        let clock = &*self.clock;
        let mut buffer = EventBuffer::new();
        let ended = self
            .store
            .write(async |tx| {
                let now = crate::services::start_ordered_now(tx, clock).await?;
                if !end_run_with_in_tx(
                    tx,
                    &mut buffer,
                    run,
                    &[],
                    verdict,
                    &EndNote { extra, cancel },
                    now,
                )
                .await?
                {
                    return Ok(false);
                }
                tell_requester(tx, &mut buffer, run, body, now).await?;
                Ok::<_, ReviewError>(true)
            })
            .await?;
        if ended {
            self.bus.publish(buffer);
            self.workspaces.checks_changed().await;
            tracing::info!(run = %run.id, state = verdict.state.as_str(), reason = verdict.reason.map(RunReason::as_str), "check run ended");
        }
        Ok(())
    }

    /// The verdict of a finished run once the workspace is snapshotted again, with that workspace and snapshot when the snapshot equals the checked tree.
    async fn recheck_workspace(
        &self,
        run: &CheckRunRow,
        results: &[CommandResult],
    ) -> Result<(Verdict, Option<(WorkspaceRow, ProposalSnapshot)>), ReviewError> {
        let Some(live) = self.run_workspace(run).await? else {
            return Ok((Verdict::failed(RunReason::WorkspaceChanged), None));
        };
        let snapshot = match self.workspaces.snapshot_for_proposal(&live).await {
            Ok(snapshot) => snapshot,
            Err(error) => {
                tracing::debug!(run = %run.id, code = error.log_code(), "the workspace could not be snapshotted after its checks");
                return Ok((Verdict::failed(RunReason::WorkspaceChanged), None));
            }
        };
        if snapshot.tree != run.tree {
            drop(snapshot);
            // The snapshot waits for the workspace lock, so a sync or restore that held it has committed its base by now; the files it wrote are no edit.
            let reason = if self.run_workspace(run).await?.is_some() {
                RunReason::FilesChanged
            } else {
                RunReason::WorkspaceChanged
            };
            return Ok((Verdict::failed(reason), None));
        }
        Ok((Verdict::of(results), Some((live, snapshot))))
    }

    /// The task's live workspace while it is still the run's: the same workspace, on the same base, active.
    async fn run_workspace(&self, run: &CheckRunRow) -> Result<Option<WorkspaceRow>, ReviewError> {
        let live = workspaces::live_task_workspace(self.store.read(), run.task_run()?).await?;
        Ok(live.filter(|live| {
            Some(live.id) == run.workspace
                && live.base == run.base
                && live.state == WorkspaceState::Active
        }))
    }

    /// One write transaction: the passed run's results and end, the proposal or version it waited for exactly as the command makes it at once, and a message to the author. The snapshot is held until the commit, as a proposal command holds it.
    async fn make_version(
        &self,
        gated: Gated<'_>,
        snapshot: ProposalSnapshot,
    ) -> Result<(), ReviewError> {
        let Gated {
            run,
            results,
            job,
            actor,
            snapped,
        } = gated;
        let conflict_only = match (run.purpose, run.proposal) {
            (Purpose::UpdateProposal, Some(proposal)) => {
                let mut conn = self
                    .store
                    .read()
                    .acquire()
                    .await
                    .map_err(StoreError::from)?;
                let current = current_version(&mut conn, proposal).await?;
                drop(conn);
                Some(
                    self.conflict_only_version(proposal, &current, snapped.base, snapshot.tree)
                        .await?,
                )
            }
            _ => None,
        };
        let input = VersionInput {
            actor,
            snapped,
            recorded: &snapshot,
            evidence: run.evidence.as_deref(),
            intent: run.intent.as_ref(),
            checks_changed: job.checks_changed,
            conflict_only,
            now: snapshot.taken_at,
        };
        let now = input.now;
        let clock = &*self.clock;
        let mut buffer = EventBuffer::new();
        let made = self
            .store
            .write(async |tx| {
                let version_at = crate::services::start_ordered_now(tx, clock).await?;
                if !end_run_in_tx(tx, &mut buffer, run, results, Verdict::passed(), now).await? {
                    return Ok(None);
                }
                #[cfg(feature = "failpoints")]
                fail::fail_point!("checks_before_version", |_| Err(ReviewError::from(
                    crate::services::fired("checks_before_version")
                )));
                let (proposal, version) = match (run.purpose, run.proposal) {
                    (Purpose::UpdateProposal, Some(proposal)) => (
                        proposal,
                        add_version_in_tx(tx, &mut buffer, proposal, &input, version_at).await?,
                    ),
                    _ => {
                        let title = run
                            .title
                            .as_deref()
                            .ok_or(StoreError::Corrupt("check_runs.title"))?;
                        (
                            open_in_tx(tx, &mut buffer, run.task_run()?, title, &input, version_at)
                                .await?,
                            1,
                        )
                    }
                };
                let body = format!(
                    "fold made {proposal} v{version} for {}: its checks passed ({}).",
                    run.subject(),
                    run.id
                );
                tell_requester(tx, &mut buffer, run, &body, now).await?;
                Ok::<_, ReviewError>(Some(proposal))
            })
            .await?;
        drop(snapshot);
        let Some(proposal) = made else {
            return Ok(());
        };
        self.bus.publish(buffer);
        self.workspaces
            .proposal_changed(snapped.id, Some(proposal))
            .await;
        self.workspaces.checks_changed().await;
        tracing::info!(run = %run.id, proposal = %proposal, "check run passed and made its version");
        Ok(())
    }

    /// One write transaction: the results, the run's end, `checks.finished` and the result message to the requesting worker. `refused` is the refusal of the command a passed run waited for.
    pub(super) async fn end_proposal_run(
        &self,
        run: &CheckRunRow,
        results: &[CommandResult],
        verdict: Verdict,
        refused: Option<&ReviewError>,
    ) -> Result<(), ReviewError> {
        let clock = &*self.clock;
        let mut buffer = EventBuffer::new();
        let ended = self
            .store
            .write(async |tx| {
                let now = crate::services::start_ordered_now(tx, clock).await?;
                if !end_run_in_tx(tx, &mut buffer, run, results, verdict, now).await? {
                    return Ok(false);
                }
                let body = match refused {
                    Some(error) => refused_message(run, error),
                    None => result_message(run, results, verdict),
                };
                tell_requester(tx, &mut buffer, run, &body, now).await?;
                Ok::<_, ReviewError>(true)
            })
            .await?;
        if ended {
            self.bus.publish(buffer);
            self.workspaces.checks_changed().await;
            tracing::info!(run = %run.id, state = verdict.state.as_str(), reason = verdict.reason.map(RunReason::as_str), "check run ended");
        }
        Ok(())
    }

    /// The runs of one version of a proposal, newest first, without logs, on `conn`.
    pub(super) async fn version_checks(
        conn: &mut SqliteConnection,
        runner: &CheckRunner,
        task: TaskId,
        proposal: ProposalId,
        version: u32,
    ) -> Result<Vec<CheckRunView>, ReviewError> {
        let runs = checks::runs_of_version(&mut *conn, task, proposal, version).await?;
        let mut views = Vec::with_capacity(runs.len());
        for run in runs {
            views.push(view_of(&mut *conn, runner, run, false).await?);
        }
        Ok(views)
    }
}

/// The view of the stored run `run` on `conn`, with the logs of its results when `logs` is true and what it waits for in `runner`.
async fn view_of(
    conn: &mut SqliteConnection,
    runner: &CheckRunner,
    run: CheckRunRow,
    logs: bool,
) -> Result<CheckRunView, ReviewError> {
    let results = checks::list_results(&mut *conn, run.id, logs).await?;
    let flaky = checks::flaky_positions(&mut *conn, run.id).await?;
    let running = (run.state == RunState::Running)
        .then(|| runner.running_output(run.id))
        .flatten();
    Ok(CheckRunView {
        running,
        waiting_for_memory: runner.waiting_for_memory(run.id),
        waiting_for_check: runner.waiting_for_check(run.id),
        waiting_for_run_slot: runner.waiting_for_run_slot(run.id),
        waiting_for_build_slot: runner.waiting_for_build_slot(run.id),
        run,
        results,
        flaky,
    })
}

/// How the commands of a proposal-stage run ended.
pub(super) enum Ran {
    Ended(Vec<CommandResult>),
    /// The edit of this path stopped the run before its commands ended.
    Edited(String),
    /// A cancel stopped the run before its commands ended.
    Cancelled(CancelRequest),
}

/// The next edit path of `edits`; it never resolves without a watch.
async fn next_edit(edits: &mut Option<crate::live::EditWatch>) -> Option<String> {
    match edits {
        Some(edits) => edits.next().await,
        None => std::future::pending().await,
    }
}

/// A running run that makes the next version of a proposal when its checks pass: the author's update (`update_proposal`) or a reviewer's fix (`review_fix`). It has no version until then.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct VersionRun {
    pub run: CheckRunId,
    pub purpose: Purpose,
}

/// The run of [`VersionRun`] of `proposal` of the task `task`, if one goes. An approval or integration of the current version waits for it: the older version's integration would end it as `workspace_changed`.
pub(super) async fn next_version_run(
    conn: &mut SqliteConnection,
    task: TaskId,
    proposal: ProposalId,
) -> Result<Option<VersionRun>, StoreError> {
    Ok(checks::running_version_run(&mut *conn, task, proposal)
        .await?
        .map(|run| VersionRun {
            run: run.id,
            purpose: run.purpose,
        }))
}

/// A proposal-stage run to write as running.
pub(super) struct NewProposalRun<'a> {
    pub purpose: Purpose,
    pub task: TaskId,
    /// Where the commands run: the task workspace, or a reviewer's review checkout.
    pub workspace: WorkspaceId,
    pub worker_id: Option<i64>,
    pub base: fold_core::RevisionId,
    pub tree: ObjectHash,
    pub actor: &'a EventActor,
    pub waiting: Waiting<'a>,
    /// The place of the run in the queue for a run place when it is written, from 1 at the front; `None` when it holds one.
    pub slot: Option<usize>,
}

/// Writes a running proposal-stage run with `checks.started` in the caller's write, and refuses a second one of the same workspace with `checks_running`, which the run's unique index also decides.
pub(super) async fn insert_proposal_run(
    tx: &mut WriteTx,
    buffer: &mut EventBuffer,
    new: &NewProposalRun<'_>,
    now: Timestamp,
) -> Result<CheckRunRow, ReviewError> {
    let workspace = new.workspace;
    if let Some(going) = checks::running_in_workspace(tx.conn(), workspace).await? {
        return Err(checks_running(going.id, workspace));
    }
    let number = counters::allocate(tx, IdKind::CheckRun).await?;
    let id = CheckRunId::from_number(number).ok_or(StoreError::Corrupt("counters.next"))?;
    let row = NewCheckRun {
        id,
        stage: Stage::Proposal,
        purpose: new.purpose,
        task: Some(new.task),
        workspace: Some(workspace),
        worker_id: new.worker_id,
        proposal: new.waiting.proposal,
        version: None,
        base: new.base,
        tree: new.tree,
        actor: new.actor.as_str(),
        title: new.waiting.title,
        evidence: new.waiting.evidence,
        intent: new.waiting.intent,
        batch: None,
        changeset: None,
    };
    match checks::insert_run(tx, &row, now).await {
        Ok(()) => {}
        Err(error) if error.unique_violation() => {
            return match checks::running_in_workspace(tx.conn(), workspace).await? {
                Some(going) => Err(checks_running(going.id, workspace)),
                None => Err(error.into()),
            };
        }
        Err(error) => return Err(error.into()),
    }
    let mut event = NewEvent::new(types::CHECKS_STARTED, new.actor.clone())?
        .task(new.task)
        .workspace(workspace)
        .revision(new.base);
    if let Some(proposal) = new.waiting.proposal {
        event = event.proposal(proposal);
    }
    let mut data = json!({
        "run": id.to_string(),
        "stage": Stage::Proposal.as_str(),
        "purpose": new.purpose.as_str(),
    });
    if let Some(position) = new.slot {
        data["waiting_for"] = json!(RUN_SLOT);
        data["position"] = json!(position);
    }
    let event = event.data(data)?;
    buffer.append(tx, &event, now).await?;
    Ok(checks::get_run(tx.conn(), id)
        .await?
        .ok_or(StoreError::Corrupt("check_runs.number"))?)
}

/// What a run that waits for its place under `[runs] max_parallel_runs` shows as `waiting_for`.
pub const RUN_SLOT: &str = "run_slot";

/// What a run whose command waits for a slot of the machine's build gate shows as `waiting_for`.
pub const BUILD_SLOT: &str = "build_slot";

/// A passed run of a proposal command with what its version needs.
struct Gated<'a> {
    run: &'a CheckRunRow,
    results: &'a [CommandResult],
    job: &'a GateJob,
    actor: &'a Actor,
    /// The workspace as the second snapshot found it: the checked one, on the checked base.
    snapped: &'a WorkspaceRow,
}

/// A refusal of the command a passed run waited for, which ends the run as stopped, as opposed to a failure that leaves it for the next daemon start.
pub(super) fn is_refusal(error: &ReviewError) -> bool {
    match error {
        ReviewError::Fold(error) | ReviewError::Task(TaskError::Fold(error)) => {
            error.code() != codes::FAILPOINT
        }
        _ => false,
    }
}

/// The message of a passed run whose command was refused when its version was to be made.
fn refused_message(run: &CheckRunRow, error: &ReviewError) -> String {
    let (message, hint) = match error {
        ReviewError::Fold(error) | ReviewError::Task(TaskError::Fold(error)) => (
            error.message().to_owned(),
            error.hint().unwrap_or_default().to_owned(),
        ),
        _ => (String::new(), String::new()),
    };
    let what = match run.proposal {
        Some(proposal) => format!("fold added no version to {proposal}"),
        None => "fold made no proposal".to_owned(),
    };
    let mut text = format!(
        "The checks of {} ({}) passed, but {what}: {message}.",
        run.subject(),
        run.id
    );
    if !hint.is_empty() {
        text.push_str(&format!(" Next: {hint}."));
    }
    text
}

/// What a proposal-stage run carries for the proposal or version it waits to make.
#[derive(Debug, Clone, Copy, Default)]
pub(super) struct Waiting<'a> {
    pub proposal: Option<ProposalId>,
    pub title: Option<&'a str>,
    pub evidence: Option<&'a str>,
    pub intent: Option<&'a ProposalIntent>,
}

/// Writes the results and the end of a running run with `checks.finished`, in the caller's write, and renews the claims of the worker that started a proposal-stage run, which waited for it without calls. False, with nothing written, when the run had already ended, as after a daemon start ended it as stopped.
pub(super) async fn end_run_in_tx(
    tx: &mut WriteTx,
    buffer: &mut EventBuffer,
    run: &CheckRunRow,
    results: &[CommandResult],
    verdict: Verdict,
    now: Timestamp,
) -> Result<bool, ReviewError> {
    let note = EndNote {
        extra: &json!({}),
        cancel: None,
    };
    end_run_with_in_tx(tx, buffer, run, results, verdict, &note, now).await
}

/// What [`end_run_with_in_tx`] adds to a run's end.
pub(super) struct EndNote<'a> {
    /// The keys of this object are added to the data of `checks.finished`.
    pub extra: &'a serde_json::Value,
    /// The actor and the cause of a cancelled run, stored on the run with its end.
    pub cancel: Option<(&'a EventActor, Option<&'a CancelCause>)>,
}

/// [`end_run_in_tx`] with the [`EndNote`] of the end.
pub(super) async fn end_run_with_in_tx(
    tx: &mut WriteTx,
    buffer: &mut EventBuffer,
    run: &CheckRunRow,
    results: &[CommandResult],
    verdict: Verdict,
    note: &EndNote<'_>,
    now: Timestamp,
) -> Result<bool, ReviewError> {
    let current = checks::get_run(tx.conn(), run.id).await?;
    if current.is_none_or(|row| row.state != RunState::Running) {
        return Ok(false);
    }
    for (position, result) in results.iter().enumerate() {
        let new = NewCheckResult {
            position: u32::try_from(position).unwrap_or(u32::MAX),
            check: result.check.as_deref(),
            required: result.required,
            outcome: result.outcome,
            exit_code: result.exit_code,
            duration_ms: result.duration_ms,
            log: &result.log,
            log_bytes: result.log_bytes,
        };
        checks::insert_result(tx, run.id, &new).await?;
    }
    let newly_flaky = checks::newly_flaky(tx.conn(), run.id).await?;
    let ended = match note.cancel {
        Some((by, cause)) => {
            checks::finish_cancelled_run(tx, run.id, by.as_str(), cause, now).await?
        }
        None => checks::finish_run(tx, run.id, verdict.state, verdict.reason, now).await?,
    };
    if !ended {
        return Ok(false);
    }
    for flaky in &newly_flaky {
        append_flaky(tx, buffer, run, flaky, now).await?;
    }
    let renewal = claims::renew_for_run(tx, run.id, now).await?;
    crate::services::tasks::append_renewed::<ReviewError>(tx, buffer, &renewal, now).await?;
    let mut event = NewEvent::new(types::CHECKS_FINISHED, EventActor::fold())?
        .task(run.task)
        .revision(run.base);
    if let Some(workspace) = run.workspace {
        event = event.workspace(workspace);
    }
    if let Some(proposal) = run.proposal {
        event = event.proposal(proposal);
    }
    let mut data = json!({
        "run": run.id.to_string(),
        "stage": run.stage.as_str(),
        "purpose": run.purpose.as_str(),
        "state": verdict.state.as_str(),
        "reason": verdict.reason.map(RunReason::as_str),
        "version": run.version,
    });
    if let Some(changeset) = run.changeset {
        data["changeset"] = json!(changeset.to_string());
    }
    if let (Some(data), Some(extra)) = (data.as_object_mut(), note.extra.as_object()) {
        data.extend(extra.clone());
    }
    let event = event.data(data)?;
    buffer.append(tx, &event, now).await?;
    repeats::tell_repeated_failure(tx, buffer, run, verdict, now).await?;
    Ok(true)
}

/// Appends `checks.flaky` for an earlier run whose failed checks the passes of `run` made flaky. The data holds run ids and check names only.
async fn append_flaky(
    tx: &mut WriteTx,
    buffer: &mut EventBuffer,
    run: &CheckRunRow,
    flaky: &NewlyFlaky,
    now: Timestamp,
) -> Result<(), ReviewError> {
    let mut event = NewEvent::new(types::CHECKS_FLAKY, EventActor::fold())?
        .task(run.task)
        .revision(run.base);
    if let Some(workspace) = run.workspace {
        event = event.workspace(workspace);
    }
    if let Some(proposal) = run.proposal {
        event = event.proposal(proposal);
    }
    let event = event.data(json!({
        "run": flaky.run.to_string(),
        "passed_run": run.id.to_string(),
        "checks": flaky.checks,
    }))?;
    buffer.append(tx, &event, now).await?;
    Ok(())
}

/// Sends `body` from fold to the worker that asked for the run, linked to its task and proposal.
pub(super) async fn tell_requester(
    tx: &mut WriteTx,
    buffer: &mut EventBuffer,
    run: &CheckRunRow,
    body: &str,
    now: Timestamp,
) -> Result<(), ReviewError> {
    let Some(worker) = &run.worker else {
        return Ok(());
    };
    let body = MessageBody::parse(body)?;
    let to = Recipient {
        target: Target::Worker(worker.clone()),
        addressed_as: AddressedAs::Worker,
    };
    send_from_fold_in_tx(
        tx,
        buffer,
        vec![to],
        (run.task_run()?, run.proposal),
        &body,
        now,
    )
    .await?;
    Ok(())
}

/// The result message of a run: which commands failed, and the end of the first failed log, so the worker can fix it without another call.
pub(super) fn result_message(
    run: &CheckRunRow,
    results: &[CommandResult],
    verdict: Verdict,
) -> String {
    let subject = format!("The checks of {} ({})", run.subject(), run.id);
    let again = again_tool(run.purpose);
    match verdict.reason {
        None => {
            let names: Vec<&str> = results
                .iter()
                .filter(|result| result.outcome == Outcome::Passed)
                .filter_map(|result| result.check.as_deref())
                .collect();
            let optional = failed_names(results, false);
            let mut text = format!("{subject} passed: {}.", list_or_none(&names));
            if !optional.is_empty() {
                text.push_str(&format!(
                    " Failed but not required: {}.",
                    optional.join(", ")
                ));
            }
            text
        }
        Some(RunReason::FilesChanged) => format!(
            "{subject} failed: the recorded files of the workspace changed during the run. A check must leave tracked files as they are: put what it writes in .gitignore or .foldignore, and do not edit files until the run ends, then call {again} again."
        ),
        Some(RunReason::WorkspaceChanged) => format!(
            "{subject} failed: the workspace was synced, restored or replaced during the run, or it holds unresolved conflicts. Call {again} again."
        ),
        Some(reason) => {
            let failed = failed_names(results, true);
            let what = match reason {
                RunReason::SetupFailed => "the setup failed, so no check ran".to_owned(),
                RunReason::Killed => format!(
                    "{} killed: out of memory or by a signal, not a test failure, so no later check ran; run the checks again when the machine has free memory",
                    killed_names(results).join(", ")
                ),
                RunReason::NoBuildSlot => format!(
                    "{} found no free build slot: the machine has no free build slot, not a fault of the code, so no later check ran; run the checks again when the machine is less busy",
                    no_slot_names(results).join(", ")
                ),
                _ => failed.join(", "),
            };
            let mut text = format!("{subject} failed: {what}.");
            if let Some(gate) = gate_sentence(run) {
                text.push(' ');
                text.push_str(&gate);
            }
            if let Some(first) = results.iter().find(|result| result.blocks()) {
                let name = first.check.as_deref().unwrap_or("setup");
                text.push_str(&format!(
                    "\n\nThe end of the log of {name}:\n{}",
                    log_tail(&first.log, TAIL_LINES, TAIL_CHARS)
                ));
            }
            text.push_str(&format!(
                "\n\nCall get_check_run with {} for every result.",
                run.id
            ));
            text
        }
    }
}

/// The name of each command that a signal fold did not send ended, with the signal.
fn killed_names(results: &[CommandResult]) -> Vec<String> {
    results
        .iter()
        .filter_map(|result| {
            let signal = result.killed?;
            let name = result.check.as_deref().unwrap_or("setup");
            Some(format!("{name} (signal {signal})"))
        })
        .collect()
}

/// The commands that fold stopped because no build gate slot was free in time.
fn no_slot_names(results: &[CommandResult]) -> Vec<&str> {
    results
        .iter()
        .filter(|result| result.no_build_slot)
        .map(|result| result.check.as_deref().unwrap_or("setup"))
        .collect()
}

/// The result message of a run that `by` cancelled before its commands ended.
fn cancelled_message(run: &CheckRunRow, by: &EventActor, cause: Option<&CancelCause>) -> String {
    let who = cause.map_or_else(|| by.as_str().to_owned(), |cause| cause.describe(by));
    let mut text = format!(
        "The checks of {} ({}) were cancelled by {who}: fold stopped the running command and started no later check.",
        run.subject(),
        run.id,
    );
    if let Some(gate) = gate_sentence(run) {
        text.push(' ');
        text.push_str(&gate);
    } else {
        text.push_str(&format!(
            " Call {} again when you need a result.",
            again_tool(run.purpose)
        ));
    }
    text
}

/// The result message of a run that the edit of `path` stopped before its commands ended.
fn edited_message(run: &CheckRunRow, path: &str) -> String {
    let mut text = format!(
        "The checks of {} ({}) failed: {path} changed during the run, so fold stopped the run at once. Do not edit the files of the workspace until checks.finished; when a check wrote the file, put what it writes in .gitignore or .foldignore.",
        run.subject(),
        run.id
    );
    if let Some(gate) = gate_sentence(run) {
        text.push(' ');
        text.push_str(&gate);
    } else {
        text.push_str(&format!(" Call {} again.", again_tool(run.purpose)));
    }
    text
}

/// What a failed run of a proposal command did not make, and how to ask again.
fn gate_sentence(run: &CheckRunRow) -> Option<String> {
    match (run.purpose, run.proposal) {
        (Purpose::CreateProposal, _) => Some(
            "fold made no proposal; fix the work in the workspace and call create_proposal again."
                .to_owned(),
        ),
        (Purpose::UpdateProposal, Some(proposal)) => Some(format!(
            "fold added no version to {proposal}; fix the work in the workspace and call update_proposal again."
        )),
        (Purpose::ReviewFix, Some(proposal)) => Some(format!(
            "fold added no fix version to {proposal}; fix the files in your review checkout and call submit_review_fix again."
        )),
        _ => None,
    }
}

/// The tool that asks for the same run again.
fn again_tool(purpose: Purpose) -> &'static str {
    match purpose {
        Purpose::CreateProposal => "create_proposal",
        Purpose::UpdateProposal => "update_proposal",
        Purpose::ReviewFix => "submit_review_fix",
        Purpose::IntegrateDirect => "submit_main_change",
        Purpose::Check | Purpose::Integrate => "run_checks",
    }
}

fn failed_names(results: &[CommandResult], required: bool) -> Vec<String> {
    results
        .iter()
        .filter(|result| result.required == required && result.outcome.is_failure())
        .map(|result| {
            let name = result.check.as_deref().unwrap_or("setup");
            match (result.outcome, result.exit_code) {
                (Outcome::TimedOut, _) => format!("{name} timed out"),
                (_, Some(code)) => format!("{name} failed (exit {code})"),
                (_, None) => format!("{name} failed"),
            }
        })
        .collect()
}

fn list_or_none(names: &[&str]) -> String {
    if names.is_empty() {
        "no check ran".to_owned()
    } else {
        names.join(", ")
    }
}

/// The last `lines` lines of a log, at most `chars` characters, as text.
pub fn log_tail(log: &[u8], lines: usize, chars: usize) -> String {
    let text = String::from_utf8_lossy(log);
    let text = text.trim_end();
    let start = text
        .rmatch_indices('\n')
        .nth(lines.saturating_sub(1))
        .map_or(0, |(at, _)| at + 1);
    let tail = &text[start..];
    let count = tail.chars().count();
    if count <= chars {
        return tail.to_owned();
    }
    tail.chars().skip(count - chars).collect()
}

/// Ends every run a stopped daemon left running as `stopped` with `checks.finished`, and tells each requesting worker to ask again. Nothing waits on these runs any more, and no version or revision exists for them: a run's results and what they make are written in one transaction.
pub async fn recover_check_runs(
    store: &Store,
    bus: &EventBus,
    clock: &dyn Clock,
) -> Result<usize, ReviewError> {
    let running = checks::running_runs(store.read()).await?;
    let mut ended = 0;
    for run in running {
        let verdict = Verdict {
            state: RunState::Stopped,
            reason: Some(RunReason::DaemonStopped),
        };
        let mut buffer = EventBuffer::new();
        let done = store
            .write(async |tx| {
                let now = crate::services::start_ordered_now(tx, clock).await?;
                if !end_run_in_tx(tx, &mut buffer, &run, &[], verdict, now).await? {
                    return Ok(false);
                }
                let again = again_tool(run.purpose);
                let body = format!(
                    "fold stopped while the checks of {} ran ({}), so they have no result. Call {again} again.",
                    run.subject(), run.id
                );
                tell_requester(tx, &mut buffer, &run, &body, now).await?;
                Ok::<_, ReviewError>(true)
            })
            .await?;
        if done {
            bus.publish(buffer);
            ended += 1;
            tracing::info!(run = %run.id, "a check run that a daemon stop cut short ended as stopped");
        }
    }
    Ok(ended)
}

fn unknown_check(run: CheckRunId) -> ReviewError {
    FoldError::new(
        codes::INVALID_REQUEST,
        format!("no command of check run {run} has that name"),
    )
    .with_details([
        ("field", json!("check")),
        ("reason", json!("unknown_check")),
    ])
    .with_hint(
        "pass the name of a check of the run, or setup; get_check_run with detail full lists them",
    )
    .into()
}

pub(super) fn run_not_found(actor: &Actor, run: CheckRunId) -> ReviewError {
    FoldError::new(codes::CHECK_RUN_NOT_FOUND, format!("{run} does not exist"))
        .with_details([("run", json!(run.to_string()))])
        .with_hint(policy::check_run_id_source(actor))
        .into()
}

pub(super) fn checks_running(run: CheckRunId, workspace: WorkspaceId) -> ReviewError {
    FoldError::new(
        codes::CHECKS_RUNNING,
        format!("{run} still runs the checks in {workspace}"),
    )
    .with_details([
        ("run", json!(run.to_string())),
        ("workspace", json!(workspace.to_string())),
    ])
    .with_hint("wait for fold's message with the result, then try again")
    .into()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn result(check: Option<&str>, outcome: Outcome, required: bool) -> CommandResult {
        CommandResult {
            check: check.map(str::to_owned),
            required,
            outcome,
            exit_code: match outcome {
                Outcome::Passed => Some(0),
                Outcome::Failed => Some(2),
                _ => None,
            },
            duration_ms: 5,
            log: b"line 1\nline 2\nboom\n".to_vec(),
            log_bytes: 19,
            fault: false,
            killed: None,
            no_build_slot: false,
        }
    }

    fn run() -> CheckRunRow {
        CheckRunRow {
            id: CheckRunId::from_number(4).unwrap(),
            stage: Stage::Proposal,
            purpose: Purpose::Check,
            task: TaskId::from_number(12),
            workspace: WorkspaceId::from_number(3),
            worker: None,
            proposal: None,
            version: None,
            base: fold_core::RevisionId::from_number(1).unwrap(),
            tree: ObjectHash::from_bytes([1; 32]),
            actor: "backend".to_owned(),
            title: None,
            evidence: None,
            intent: None,
            state: RunState::Running,
            reason: None,
            created_at: Timestamp::from_millis(0).unwrap(),
            finished_at: None,
            batch: None,
            changeset: None,
            cancelled_by: None,
            cancel_cause: None,
        }
    }

    #[test]
    fn only_a_setup_that_ran_and_exited_with_an_error_fails_alone() {
        let not_run = result(Some("test"), Outcome::NotRun, true);
        let failed = [result(None, Outcome::Failed, true), not_run.clone()];
        assert!(setup_failed_alone(&failed, Verdict::of(&failed)));
        let timed_out = [result(None, Outcome::TimedOut, true), not_run.clone()];
        assert!(!setup_failed_alone(&timed_out, Verdict::of(&timed_out)));
        let killed = [
            CommandResult {
                killed: Some(9),
                ..result(None, Outcome::Failed, true)
            },
            not_run.clone(),
        ];
        assert!(!setup_failed_alone(&killed, Verdict::of(&killed)));
        let no_slot = [CommandResult {
            no_build_slot: true,
            ..result(None, Outcome::TimedOut, true)
        }];
        assert!(!setup_failed_alone(&no_slot, Verdict::of(&no_slot)));
        let check = [
            result(None, Outcome::Passed, true),
            result(Some("test"), Outcome::Failed, true),
        ];
        assert!(!setup_failed_alone(&check, Verdict::of(&check)));
    }

    #[test]
    fn the_verdict_follows_the_blocking_results() {
        let ok = result(Some("test"), Outcome::Passed, true);
        let lint = result(Some("lint"), Outcome::Failed, false);
        assert_eq!(Verdict::of(&[ok.clone(), lint.clone()]), Verdict::passed());
        let bad = result(Some("test"), Outcome::TimedOut, true);
        assert_eq!(
            Verdict::of(&[bad, lint]),
            Verdict::failed(RunReason::CheckFailed)
        );
        let setup = result(None, Outcome::Failed, true);
        let not_run = result(Some("test"), Outcome::NotRun, true);
        assert_eq!(
            Verdict::of(&[setup, not_run]),
            Verdict::failed(RunReason::SetupFailed)
        );
        assert_eq!(Verdict::of(&[]), Verdict::passed());
        let killed = CommandResult {
            killed: Some(9),
            ..result(Some("test"), Outcome::Failed, true)
        };
        let red = result(Some("lint"), Outcome::Failed, true);
        assert_eq!(
            Verdict::of(&[red, killed.clone()]),
            Verdict::failed(RunReason::Killed)
        );
        let optional = CommandResult {
            required: false,
            ..killed
        };
        assert_eq!(
            Verdict::of(std::slice::from_ref(&optional)),
            Verdict::failed(RunReason::Killed),
            "no later command ran"
        );
        let text = result_message(&run(), &[optional], Verdict::failed(RunReason::Killed));
        assert!(text.contains("test (signal 9) killed"), "{text}");
    }

    #[test]
    fn a_command_without_a_build_slot_fails_the_run_with_no_build_slot() {
        let waited = CommandResult {
            required: false,
            no_build_slot: true,
            ..result(Some("test"), Outcome::TimedOut, true)
        };
        let red = result(Some("lint"), Outcome::Failed, true);
        let verdict = Verdict::of(&[red, waited.clone()]);
        assert_eq!(verdict, Verdict::failed(RunReason::NoBuildSlot));
        let killed = CommandResult {
            killed: Some(9),
            ..result(Some("lint"), Outcome::Failed, true)
        };
        assert_eq!(
            Verdict::of(&[killed, waited.clone()]),
            Verdict::failed(RunReason::Killed)
        );
        let text = result_message(&run(), &[waited], verdict);
        assert!(
            text.contains("test found no free build slot: the machine has no free build slot, not a fault of the code"),
            "{text}"
        );
    }

    #[test]
    fn a_cancel_message_names_who_cancelled_and_how_to_ask_again() {
        let by = EventActor::human(&fold_core::HumanName::parse("ana").unwrap());
        let text = cancelled_message(&run(), &by, None);
        assert!(
            text.starts_with("The checks of T-12 (cr-4) were cancelled by human:ana:"),
            "{text}"
        );
        assert!(
            text.ends_with("Call run_checks again when you need a result."),
            "{text}"
        );
        let gated = CheckRunRow {
            purpose: Purpose::CreateProposal,
            ..run()
        };
        assert!(cancelled_message(&gated, &by, None).contains("call create_proposal again"));
    }

    #[test]
    fn a_cancel_message_names_the_stop_or_the_pause_that_caused_it() {
        let lead = EventActor::parse("core-lead").unwrap();
        let stop = CancelCause::WorkerStop(fold_core::AgentName::parse("core-worker-42").unwrap());
        let text = cancelled_message(&run(), &lead, Some(&stop));
        assert!(
            text.starts_with(
                "The checks of T-12 (cr-4) were cancelled by the stop of core-worker-42 by core-lead:"
            ),
            "{text}"
        );
        let text = cancelled_message(&run(), &lead, Some(&CancelCause::ProjectPause));
        assert!(
            text.starts_with(
                "The checks of T-12 (cr-4) were cancelled by the pause of the project by core-lead:"
            ),
            "{text}"
        );
    }

    #[test]
    fn a_failure_message_names_the_check_and_ends_with_its_log() {
        let results = [
            result(Some("test"), Outcome::Failed, true),
            result(Some("lint"), Outcome::Passed, true),
        ];
        let text = result_message(&run(), &results, Verdict::failed(RunReason::CheckFailed));
        assert!(text.starts_with("The checks of T-12 (cr-4) failed: test failed (exit 2)."));
        assert!(text.contains("The end of the log of test:\nline 1\nline 2\nboom"));
        assert!(text.ends_with("Call get_check_run with cr-4 for every result."));

        let passed = result_message(
            &run(),
            &[
                results[1].clone(),
                result(Some("fmt"), Outcome::Failed, false),
            ],
            Verdict::passed(),
        );
        assert_eq!(
            passed,
            "The checks of T-12 (cr-4) passed: lint. Failed but not required: fmt failed (exit 2)."
        );
        let setup = result_message(
            &run(),
            &[result(None, Outcome::Failed, true)],
            Verdict::failed(RunReason::SetupFailed),
        );
        assert!(setup.contains("the setup failed, so no check ran"));
        assert!(setup.contains("The end of the log of setup:"));
        for reason in [RunReason::FilesChanged, RunReason::WorkspaceChanged] {
            let text = result_message(&run(), &[], Verdict::failed(reason));
            assert!(text.contains("run_checks again"), "{text}");
        }
        assert_eq!(
            result_message(&run(), &[], Verdict::passed()),
            "The checks of T-12 (cr-4) passed: no check ran."
        );
    }

    #[test]
    fn a_log_tail_keeps_the_last_lines_and_characters() {
        let log: String = (1..=50).map(|n| format!("line {n}\n")).collect();
        let tail = log_tail(log.as_bytes(), 3, 1000);
        assert_eq!(tail, "line 48\nline 49\nline 50");
        assert_eq!(log_tail(log.as_bytes(), 3, 4), "e 50");
        assert_eq!(log_tail(b"one", 30, 100), "one");
        assert_eq!(log_tail(b"", 30, 100), "");
    }
}
