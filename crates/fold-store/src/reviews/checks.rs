use std::collections::HashMap;

use fold_core::AgentName;
use fold_core::claims::HolderRuns;
use fold_core::object::ObjectHash;
use fold_core::reviews::ProposalIntent;
use fold_core::reviews::checks::{
    CancelCause, Outcome, Purpose, RunReason, RunState, RunTitleParts, Stage, run_title,
};
use fold_core::{
    ChangesetId, CheckRunId, ProposalId, ReviewBatchId, RevisionId, TaskId, Timestamp, WorkerName,
    WorkspaceId,
};
use sqlx::{Row, SqliteExecutor, SqlitePool};

use crate::columns::{count, optional_time, time};
use crate::error::StoreError;
use crate::store::WriteTx;

/// A run to insert as `running`. The ids are public ones; the rows they name must exist.
#[derive(Debug, Clone)]
pub struct NewCheckRun<'a> {
    pub id: CheckRunId,
    pub stage: Stage,
    pub purpose: Purpose,
    /// `None` only for a direct change.
    pub task: Option<TaskId>,
    pub workspace: Option<WorkspaceId>,
    /// The row id of the requesting worker.
    pub worker_id: Option<i64>,
    pub proposal: Option<ProposalId>,
    /// The version number of `proposal` the run checks, for an integration run.
    pub version: Option<u32>,
    pub base: RevisionId,
    pub tree: ObjectHash,
    pub actor: &'a str,
    pub title: Option<&'a str>,
    pub evidence: Option<&'a str>,
    /// The checked intent of the version the run waits to make.
    pub intent: Option<&'a ProposalIntent>,
    /// The submitted review batch whose ready members an integration run checks together.
    pub batch: Option<ReviewBatchId>,
    /// The changeset of the main workspace that a direct change's run checks.
    pub changeset: Option<ChangesetId>,
}

/// One stored run with public ids only.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CheckRunRow {
    pub id: CheckRunId,
    pub stage: Stage,
    pub purpose: Purpose,
    /// `None` only for a direct change.
    pub task: Option<TaskId>,
    pub workspace: Option<WorkspaceId>,
    pub worker: Option<WorkerName>,
    pub proposal: Option<ProposalId>,
    pub version: Option<u32>,
    pub base: RevisionId,
    pub tree: ObjectHash,
    pub actor: String,
    pub title: Option<String>,
    pub evidence: Option<String>,
    pub intent: Option<ProposalIntent>,
    pub state: RunState,
    pub reason: Option<RunReason>,
    pub created_at: Timestamp,
    pub finished_at: Option<Timestamp>,
    /// The review batch whose members the integration run checked together.
    pub batch: Option<ReviewBatchId>,
    /// The changeset of the main workspace that a direct change's run checked.
    pub changeset: Option<ChangesetId>,
    /// The public name of the actor that cancelled the run; `None` unless the run ended as `cancelled`.
    pub cancelled_by: Option<String>,
    /// Why fold cancelled the run when `cancelled_by` did not cancel the run itself; `None` for a plain cancel.
    pub cancel_cause: Option<CancelCause>,
}

impl CheckRunRow {
    /// The task of the run, for a caller that handles only the runs of a task: a direct change's run is `Invalid`.
    pub fn task_run(&self) -> Result<TaskId, StoreError> {
        self.task.ok_or(StoreError::Invalid(
            "the run of a direct change has no task",
        ))
    }

    /// The public id of what the run checks: its task, or the changeset of a direct change.
    pub fn subject(&self) -> String {
        match (self.task, self.changeset) {
            (Some(task), _) => task.to_string(),
            (None, Some(changeset)) => changeset.to_string(),
            (None, None) => String::new(),
        }
    }
}

/// One command of a run as the runner reports it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct NewCheckResult<'a> {
    pub position: u32,
    /// `None` for the setup command.
    pub check: Option<&'a str>,
    pub required: bool,
    pub outcome: Outcome,
    pub exit_code: Option<i32>,
    pub duration_ms: u64,
    pub log: &'a [u8],
    pub log_bytes: u64,
}

/// One stored command result. `log` is empty when the read left the logs out.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CheckResultRow {
    pub position: u32,
    /// `None` for the setup command.
    pub check: Option<String>,
    pub required: bool,
    pub outcome: Outcome,
    pub exit_code: Option<i32>,
    pub duration_ms: u64,
    pub log: Vec<u8>,
    pub log_bytes: u64,
    pub truncated: bool,
}

/// The name a setup result is stored under.
const SETUP: &str = "setup";

/// Inserts a running run in the caller's write. A second running run of the same workspace, or a second running integration run, fails on its unique index, so the database decides a race. A named task, changeset or base revision that does not exist is refused, never stored as null.
pub async fn insert_run(
    tx: &mut WriteTx,
    new: &NewCheckRun<'_>,
    now: Timestamp,
) -> Result<(), StoreError> {
    let number = new.id.to_db();
    let task = new.task.map(TaskId::to_db);
    let changeset = new.changeset.map(ChangesetId::to_db);
    let workspace = new.workspace.map(WorkspaceId::to_db);
    let proposal = new.proposal.map(ProposalId::to_db);
    let version = new.version.map(i64::from);
    let (stage, purpose) = (new.stage.as_str(), new.purpose.as_str());
    let (base, tree, now) = (new.base.to_db(), new.tree.to_string(), now.as_millis());
    let batch = new.batch.map(ReviewBatchId::to_db);
    let intent = new.intent.map(super::intents::encode).transpose()?;
    let inserted = sqlx::query!(
        "INSERT INTO check_runs (number, stage, purpose, task_id, workspace_id, worker_id, proposal_id,
                                 version_id, base_revision_id, tree_hash, actor, title, evidence, created_at,
                                 review_batch_id, intent, changeset_id)
         SELECT ?1, ?2, ?3, (SELECT t.id FROM tasks t WHERE t.number = ?14),
                (SELECT w.id FROM workspaces w WHERE w.number = ?4),
                ?5,
                (SELECT p.id FROM proposals p WHERE p.number = ?6),
                (SELECT v.id FROM proposal_versions v JOIN proposals p ON p.id = v.proposal_id
                 WHERE p.number = ?6 AND v.version = ?7),
                r.id, ?9, ?10, ?11, ?12, ?13,
                (SELECT b.id FROM review_batches b WHERE b.number = ?15), ?16,
                (SELECT s.id FROM changesets s WHERE s.number = ?17)
         FROM revisions r WHERE r.number = ?8
           AND (?14 IS NULL OR EXISTS (SELECT 1 FROM tasks t WHERE t.number = ?14))
           AND (?17 IS NULL OR EXISTS (SELECT 1 FROM changesets s WHERE s.number = ?17))",
        number,
        stage,
        purpose,
        workspace,
        new.worker_id,
        proposal,
        version,
        base,
        tree,
        new.actor,
        new.title,
        new.evidence,
        now,
        task,
        batch,
        intent,
        changeset
    )
    .execute(tx.conn())
    .await?
    .rows_affected();
    if inserted == 1 {
        Ok(())
    } else {
        Err(StoreError::Invalid(
            "the task, changeset or base revision does not exist",
        ))
    }
}

/// Names, in the caller's write, the version of each member that a batch's integration run checks together; `versions` are proposal version row ids.
pub async fn insert_run_members(
    tx: &mut WriteTx,
    run: CheckRunId,
    versions: &[i64],
) -> Result<(), StoreError> {
    let number = run.to_db();
    for version in versions {
        sqlx::query!(
            "INSERT INTO check_run_members (run_id, version_id)
             SELECT r.id, ?2 FROM check_runs r WHERE r.number = ?1",
            number,
            version
        )
        .execute(tx.conn())
        .await?;
    }
    Ok(())
}

/// Writes one result of a running run in the caller's write; the run's end follows in the same write.
pub async fn insert_result(
    tx: &mut WriteTx,
    run: CheckRunId,
    result: &NewCheckResult<'_>,
) -> Result<(), StoreError> {
    let number = run.to_db();
    let position = i64::from(result.position);
    let kind = if result.check.is_some() {
        "check"
    } else {
        SETUP
    };
    let name = result.check.unwrap_or(SETUP);
    let outcome = result.outcome.as_str();
    let duration = i64::try_from(result.duration_ms).unwrap_or(i64::MAX);
    let log_bytes = i64::try_from(result.log_bytes).unwrap_or(i64::MAX);
    let truncated = result.log_bytes > result.log.len() as u64;
    let inserted = sqlx::query!(
        "INSERT INTO check_results (run_id, position, kind, name, required, outcome, exit_code,
                                    duration_ms, log, log_bytes, truncated)
         SELECT r.id, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11 FROM check_runs r WHERE r.number = ?1",
        number,
        position,
        kind,
        name,
        result.required,
        outcome,
        result.exit_code,
        duration,
        result.log,
        log_bytes,
        truncated
    )
    .execute(tx.conn())
    .await?
    .rows_affected();
    if inserted == 1 {
        Ok(())
    } else {
        Err(StoreError::Invalid("the check run does not exist"))
    }
}

/// Ends a running run with `state` and `reason`. False, with nothing changed, when the run is not running.
pub async fn finish_run(
    tx: &mut WriteTx,
    run: CheckRunId,
    state: RunState,
    reason: Option<RunReason>,
    now: Timestamp,
) -> Result<bool, StoreError> {
    finish(tx, run, state, reason, None, now).await
}

/// Ends a running run as failed with reason `cancelled` and stores in the same update who cancelled it: `by`, and `cause` when fold cancelled the run for the stop of a worker or the pause of the project, `None` for a plain cancel. False, with nothing changed, when the run is not running.
pub async fn finish_cancelled_run(
    tx: &mut WriteTx,
    run: CheckRunId,
    by: &str,
    cause: Option<&CancelCause>,
    now: Timestamp,
) -> Result<bool, StoreError> {
    finish(
        tx,
        run,
        RunState::Failed,
        Some(RunReason::Cancelled),
        Some((by, cause)),
        now,
    )
    .await
}

/// The update behind [`finish_run`] and [`finish_cancelled_run`]: a run can change only while it runs, so the cancel columns are written with its end.
async fn finish(
    tx: &mut WriteTx,
    run: CheckRunId,
    state: RunState,
    reason: Option<RunReason>,
    cancel: Option<(&str, Option<&CancelCause>)>,
    now: Timestamp,
) -> Result<bool, StoreError> {
    if state == RunState::Running {
        return Err(StoreError::Invalid(
            "a run ends in passed, failed or stopped",
        ));
    }
    let (number, state, now) = (run.to_db(), state.as_str(), now.as_millis());
    let reason = reason.map(RunReason::as_str);
    let by = cancel.map(|(by, _)| by);
    let cause = cancel.and_then(|(_, cause)| cause);
    let cause_text = cause.map(CancelCause::as_str);
    let worker = cause
        .and_then(CancelCause::stopped_worker)
        .map(AgentName::as_str);
    let updated = sqlx::query!(
        "UPDATE check_runs SET state = ?2, reason = ?3, finished_at = ?4,
                cancelled_by = ?5, cancel_cause = ?6, cancel_stopped_worker = ?7
         WHERE number = ?1 AND state = 'running'",
        number,
        state,
        reason,
        now,
        by,
        cause_text,
        worker
    )
    .execute(tx.conn())
    .await?
    .rows_affected();
    Ok(updated == 1)
}

/// One run row as the reads select it, before its columns are checked.
struct RawRun {
    number: i64,
    stage: String,
    purpose: String,
    task: Option<i64>,
    workspace: Option<i64>,
    worker: Option<String>,
    proposal: Option<i64>,
    version: Option<i64>,
    base: i64,
    tree_hash: String,
    actor: String,
    title: Option<String>,
    evidence: Option<String>,
    intent: Option<String>,
    state: String,
    reason: Option<String>,
    created_at: i64,
    finished_at: Option<i64>,
    batch: Option<i64>,
    changeset: Option<i64>,
    cancelled_by: Option<String>,
    cancel_cause: Option<String>,
    cancel_stopped_worker: Option<String>,
}

impl RawRun {
    fn into_row(self) -> Result<CheckRunRow, StoreError> {
        let row = self;
        Ok(CheckRunRow {
            id: CheckRunId::try_from_db(row.number)
                .ok_or(StoreError::Corrupt("check_runs.number"))?,
            stage: Stage::parse(&row.stage).ok_or(StoreError::Corrupt("check_runs.stage"))?,
            purpose: Purpose::parse(&row.purpose)
                .ok_or(StoreError::Corrupt("check_runs.purpose"))?,
            task: row
                .task
                .map(|number| {
                    TaskId::try_from_db(number).ok_or(StoreError::Corrupt("tasks.number"))
                })
                .transpose()?,
            workspace: row
                .workspace
                .map(|number| {
                    WorkspaceId::try_from_db(number).ok_or(StoreError::Corrupt("workspaces.number"))
                })
                .transpose()?,
            worker: row
                .worker
                .map(|name| {
                    WorkerName::parse(&name).map_err(|_| StoreError::Corrupt("workers.name"))
                })
                .transpose()?,
            proposal: row
                .proposal
                .map(|number| {
                    ProposalId::try_from_db(number).ok_or(StoreError::Corrupt("proposals.number"))
                })
                .transpose()?,
            version: row
                .version
                .map(|version| count(version, "proposal_versions.version"))
                .transpose()?,
            base: RevisionId::try_from_db(row.base)
                .ok_or(StoreError::Corrupt("revisions.number"))?,
            tree: row
                .tree_hash
                .parse()
                .map_err(|_| StoreError::Corrupt("check_runs.tree_hash"))?,
            actor: row.actor,
            title: row.title,
            evidence: row.evidence,
            intent: super::intents::decode(row.intent.as_deref(), "check_runs.intent")?,
            state: RunState::parse(&row.state).ok_or(StoreError::Corrupt("check_runs.state"))?,
            reason: row
                .reason
                .map(|reason| {
                    RunReason::parse(&reason).ok_or(StoreError::Corrupt("check_runs.reason"))
                })
                .transpose()?,
            created_at: time(row.created_at, "check_runs.created_at")?,
            finished_at: optional_time(row.finished_at, "check_runs.finished_at")?,
            batch: row
                .batch
                .map(|number| {
                    ReviewBatchId::try_from_db(number)
                        .ok_or(StoreError::Corrupt("review_batches.number"))
                })
                .transpose()?,
            changeset: row
                .changeset
                .map(|number| {
                    ChangesetId::try_from_db(number).ok_or(StoreError::Corrupt("changesets.number"))
                })
                .transpose()?,
            cancelled_by: row.cancelled_by,
            cancel_cause: row
                .cancel_cause
                .map(|cause| {
                    CancelCause::parse(&cause, row.cancel_stopped_worker.as_deref())
                        .ok_or(StoreError::Corrupt("check_runs.cancel_cause"))
                })
                .transpose()?,
        })
    }
}

/// The columns of [`RawRun`] and the joins that give them, followed by the tail of each read.
macro_rules! select_runs {
    ($tail:literal $(, $arg:expr)* $(,)?) => {
        sqlx::query_as!(
            RawRun,
            r#"SELECT c.number AS "number!: i64", c.stage, c.purpose,
                      t.number AS "task?: i64",
                      w.number AS "workspace?: i64",
                      k.name AS "worker?: String",
                      p.number AS "proposal?: i64",
                      v.version AS "version?: i64",
                      r.number AS "base!: i64",
                      c.tree_hash, c.actor, c.title, c.evidence, c.intent, c.state, c.reason,
                      c.created_at, c.finished_at, b.number AS "batch?: i64",
                      s.number AS "changeset?: i64",
                      c.cancelled_by, c.cancel_cause, c.cancel_stopped_worker
               FROM check_runs c
               LEFT JOIN tasks t ON t.id = c.task_id
               JOIN revisions r ON r.id = c.base_revision_id
               LEFT JOIN workspaces w ON w.id = c.workspace_id
               LEFT JOIN workers k ON k.id = c.worker_id
               LEFT JOIN proposals p ON p.id = c.proposal_id
               LEFT JOIN proposal_versions v ON v.id = c.version_id
               LEFT JOIN review_batches b ON b.id = c.review_batch_id
               LEFT JOIN changesets s ON s.id = c.changeset_id
               "# + $tail
            $(, $arg)*
        )
    };
}

fn rows(raw: Vec<RawRun>) -> Result<Vec<CheckRunRow>, StoreError> {
    raw.into_iter().map(RawRun::into_row).collect()
}

/// The run with this id.
pub async fn get_run(
    executor: impl SqliteExecutor<'_>,
    run: CheckRunId,
) -> Result<Option<CheckRunRow>, StoreError> {
    let number = run.to_db();
    let raw = select_runs!("WHERE c.number = ?1", number)
        .fetch_all(executor)
        .await?;
    Ok(rows(raw)?.pop())
}

/// The newest proposal-stage run of the workspace that has ended: what the tracker knows of the workspace's last run, its base and its tree.
pub async fn last_finished_proposal_run(
    executor: impl SqliteExecutor<'_>,
    workspace: WorkspaceId,
) -> Result<Option<CheckRunRow>, StoreError> {
    let number = workspace.to_db();
    let raw = select_runs!(
        "WHERE w.number = ?1 AND c.stage = 'proposal' AND c.state <> 'running'
         ORDER BY c.id DESC LIMIT 1",
        number
    )
    .fetch_all(executor)
    .await?;
    Ok(rows(raw)?.pop())
}

/// The running run of the workspace, if one is going.
pub async fn running_in_workspace(
    executor: impl SqliteExecutor<'_>,
    workspace: WorkspaceId,
) -> Result<Option<CheckRunRow>, StoreError> {
    let number = workspace.to_db();
    let raw = select_runs!("WHERE w.number = ?1 AND c.state = 'running'", number)
        .fetch_all(executor)
        .await?;
    Ok(rows(raw)?.pop())
}

/// The running proposal-stage run of `proposal` that makes its next version when its checks pass: the author's update in the task workspace or a reviewer's fix in a review checkout. The newest one when both go.
pub async fn running_version_run(
    executor: impl SqliteExecutor<'_>,
    task: TaskId,
    proposal: ProposalId,
) -> Result<Option<CheckRunRow>, StoreError> {
    let (task, proposal) = (task.to_db(), proposal.to_db());
    let raw = select_runs!(
        "WHERE t.number = ?1 AND p.number = ?2 AND c.state = 'running'
           AND c.purpose IN ('update_proposal', 'review_fix')
         ORDER BY c.id DESC LIMIT 1",
        task,
        proposal
    )
    .fetch_all(executor)
    .await?;
    Ok(rows(raw)?.pop())
}

/// The runs of one proposal version, newest first: the ended proposal-stage runs of its task on its base and tree, which checked exactly its files, the integration runs of the version, and the integration runs of a review batch that checked the version together with other members.
pub async fn runs_of_version(
    executor: impl SqliteExecutor<'_>,
    task: TaskId,
    proposal: ProposalId,
    version: u32,
) -> Result<Vec<CheckRunRow>, StoreError> {
    let (task, proposal, version) = (task.to_db(), proposal.to_db(), i64::from(version));
    // Both sides of the top-level OR name a column of check_runs, so SQLite reads them through the task index and the members list; a term on the joined t.number makes it scan every run.
    let raw = select_runs!(
        "WHERE (c.task_id = (SELECT id FROM tasks WHERE number = ?1) AND (
               (c.stage = 'proposal' AND c.state <> 'running' AND EXISTS (
                   SELECT 1 FROM proposal_versions x JOIN proposals y ON y.id = x.proposal_id
                   WHERE y.number = ?2 AND x.version = ?3
                     AND x.base_revision_id = c.base_revision_id AND x.tree_hash = c.tree_hash
               ))
               OR (p.number = ?2 AND v.version = ?3)
           ))
           OR c.id IN (
               SELECT m.run_id FROM check_run_members m
               JOIN proposal_versions x ON x.id = m.version_id
               JOIN proposals y ON y.id = x.proposal_id
               WHERE y.number = ?2 AND x.version = ?3
           )
         ORDER BY c.id DESC",
        task,
        proposal,
        version
    )
    .fetch_all(executor)
    .await?;
    rows(raw)
}

/// The runs of a direct change's changeset, newest first.
pub async fn runs_of_changeset(
    executor: impl SqliteExecutor<'_>,
    changeset: ChangesetId,
) -> Result<Vec<CheckRunRow>, StoreError> {
    let number = changeset.to_db();
    let raw = select_runs!("WHERE s.number = ?1 ORDER BY c.id DESC", number)
        .fetch_all(executor)
        .await?;
    rows(raw)
}

/// The newest integration run of the review batch's members together, if one started.
pub async fn newest_batch_run(
    executor: impl SqliteExecutor<'_>,
    batch: ReviewBatchId,
) -> Result<Option<CheckRunRow>, StoreError> {
    let number = batch.to_db();
    let raw = select_runs!("WHERE b.number = ?1 ORDER BY c.id DESC LIMIT 1", number)
        .fetch_all(executor)
        .await?;
    Ok(rows(raw)?.pop())
}

/// The filters of [`list_runs`]; each present one narrows the page and they combine with AND.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct RunFilter<'a> {
    pub state: Option<RunState>,
    pub stage: Option<Stage>,
    pub purpose: Option<Purpose>,
    pub task: Option<TaskId>,
    pub proposal: Option<ProposalId>,
    pub changeset: Option<ChangesetId>,
    pub batch: Option<ReviewBatchId>,
    /// The run's actor, as stored in `check_runs.actor`: the public name of an agent or `human:<name>`.
    pub actor: Option<&'a str>,
    /// The revision the run checked against; a waiting integration has none yet.
    pub base: Option<RevisionId>,
}

/// The page size of [`list_runs`] when the caller names none.
pub const RUN_PAGE_DEFAULT: u32 = 50;
/// The most runs one page of [`list_runs`] holds.
pub const RUN_PAGE_MAX: u32 = 200;

/// The page size for a requested `limit`: the default when absent, otherwise between 1 and [`RUN_PAGE_MAX`].
pub fn run_page_limit(limit: Option<u32>) -> u32 {
    limit.unwrap_or(RUN_PAGE_DEFAULT).clamp(1, RUN_PAGE_MAX)
}

/// One run of a [`RunPage`] with what a list shows besides the run itself.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ListedRun {
    pub run: CheckRunRow,
    /// The title of the run's task; `None` for a direct change.
    pub task_title: Option<String>,
    /// What the run is called in a list, from [`run_title`]: the member titles of a review batch, the first line of a direct change's message, the proposal title, or the task title; `None` when none exists.
    pub title: Option<String>,
    /// The names of the results that failed or timed out, in run order; the setup command is named `setup`.
    pub failed_checks: Vec<String>,
}

/// Why a queued integration has no run yet.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum QueuedWait {
    /// The integration checks of main's `fold-checks.toml` are invalid, so no integration starts.
    MainChecksInvalid,
    /// The integration run shown waits to end before this request takes its turn.
    BehindRun(CheckRunId),
    /// Earlier requests take their turns first.
    BehindQueue,
    /// First in line: fold takes it on its next pass.
    Next,
}

/// What a queued integration will integrate.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum QueuedSubject {
    /// The version of a proposal, with its task.
    Proposal {
        proposal: ProposalId,
        version: u32,
        task: TaskId,
        task_title: String,
    },
    /// The members of a submitted review batch together.
    Batch(ReviewBatchId),
}

/// An integration that waits in the queue and has no run yet: a stored request for a proposal version or for a review batch.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct QueuedIntegration {
    pub subject: QueuedSubject,
    /// The event actor label of the caller that asked for the integration.
    pub actor: String,
    /// When the request was stored.
    pub requested_at: Timestamp,
    /// What the integration will integrate, from [`run_title`]: the title of the proposal, or the titles of the batch's members; `None` for a batch whose members have no title.
    pub title: Option<String>,
    /// The place among the waiting requests of both kinds, from 1: they are ordered by `requested_at`, and a tie puts a proposal request before a batch request, then the older row first, which is the order a daemon start queues them again. The daemon keeps its turn order in memory, so after a restart or two requests in the same millisecond this is the order fold would give them, not a stored fact.
    pub position: u32,
    pub wait: QueuedWait,
}

/// One page of [`list_runs`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RunPage {
    /// Newest first by run number.
    pub runs: Vec<ListedRun>,
    /// Whether runs older than the last one of `runs` match the filter.
    pub has_more: bool,
    /// The waiting integrations that match the filter, in queue order; empty on every page but the first.
    pub queued: Vec<QueuedIntegration>,
}

/// One bound value of the page query.
enum Bind {
    Int(i64),
    Text(&'static str),
    Owned(String),
}

/// The SQL and binds that select one page of run numbers: only the present filters are written, so each of them can use its index. `limit` is the page size plus the one row that tells `has_more`.
fn page_query(
    filter: &RunFilter<'_>,
    before: Option<CheckRunId>,
    limit: u32,
) -> (String, Vec<Bind>) {
    let mut sql = String::from("SELECT c.number FROM check_runs c WHERE 1 = 1");
    let mut binds = Vec::new();
    if let Some(state) = filter.state {
        sql.push_str(" AND c.state = ?");
        binds.push(Bind::Text(state.as_str()));
    }
    if let Some(stage) = filter.stage {
        sql.push_str(" AND c.stage = ?");
        binds.push(Bind::Text(stage.as_str()));
    }
    if let Some(purpose) = filter.purpose {
        sql.push_str(" AND c.purpose = ?");
        binds.push(Bind::Text(purpose.as_str()));
    }
    if let Some(task) = filter.task {
        sql.push_str(" AND c.task_id = (SELECT x.id FROM tasks x WHERE x.number = ?)");
        binds.push(Bind::Int(task.to_db()));
    }
    if let Some(proposal) = filter.proposal {
        sql.push_str(" AND c.proposal_id = (SELECT x.id FROM proposals x WHERE x.number = ?)");
        binds.push(Bind::Int(proposal.to_db()));
    }
    if let Some(changeset) = filter.changeset {
        sql.push_str(" AND c.changeset_id = (SELECT x.id FROM changesets x WHERE x.number = ?)");
        binds.push(Bind::Int(changeset.to_db()));
    }
    if let Some(batch) = filter.batch {
        sql.push_str(
            " AND c.review_batch_id = (SELECT x.id FROM review_batches x WHERE x.number = ?)",
        );
        binds.push(Bind::Int(batch.to_db()));
    }
    if let Some(actor) = filter.actor {
        sql.push_str(" AND c.actor = ?");
        binds.push(Bind::Owned(actor.to_owned()));
    }
    if let Some(base) = filter.base {
        sql.push_str(" AND c.base_revision_id = (SELECT x.id FROM revisions x WHERE x.number = ?)");
        binds.push(Bind::Int(base.to_db()));
    }
    if let Some(before) = before {
        sql.push_str(" AND c.number < ?");
        binds.push(Bind::Int(before.to_db()));
    }
    sql.push_str(" ORDER BY c.number DESC LIMIT ?");
    binds.push(Bind::Int(i64::from(limit)));
    (sql, binds)
}

/// A page of the project's runs, newest first by number, narrowed by `filter`. `before` pages: it returns the runs numbered below it. `limit` is read with [`run_page_limit`]. The first page (`before` is `None`) also lists the waiting integrations that the filter admits: a request has no state and no changeset, so a state or changeset filter admits none, and neither does a stage other than `integration` or a purpose other than `integrate`; a task or proposal filter admits the proposal requests of that task or proposal; a batch filter admits the request of that batch; an actor filter admits the requests that the actor made, and a base filter admits none, as a request has no base revision yet. All reads see one snapshot.
pub async fn list_runs(
    pool: &SqlitePool,
    filter: &RunFilter<'_>,
    before: Option<CheckRunId>,
    limit: Option<u32>,
) -> Result<RunPage, StoreError> {
    let limit = run_page_limit(limit);
    let mut read = pool.begin().await?;
    let (sql, binds) = page_query(filter, before, limit + 1);
    let mut query = sqlx::query(sqlx::AssertSqlSafe(sql));
    for bind in binds {
        query = match bind {
            Bind::Int(value) => query.bind(value),
            Bind::Text(value) => query.bind(value),
            Bind::Owned(value) => query.bind(value),
        };
    }
    let mut numbers: Vec<i64> = query
        .fetch_all(&mut *read)
        .await?
        .iter()
        .map(|row| row.get::<i64, _>(0))
        .collect();
    let has_more = numbers.len() > limit as usize;
    numbers.truncate(limit as usize);
    let list = serde_json::Value::from(numbers).to_string();
    let raw = select_runs!(
        "WHERE c.number IN (SELECT value FROM json_each(?1)) ORDER BY c.number DESC",
        list
    )
    .fetch_all(&mut *read)
    .await?;
    let extras = sqlx::query!(
        r#"SELECT c.number AS "number!: i64", t.title AS "task_title?: String",
                  (SELECT json_group_array(s.name ORDER BY s.position) FROM check_results s
                   WHERE s.run_id = c.id AND s.outcome IN ('failed', 'timed_out')) AS "failed!: String",
                  COALESCE(c.title, p.title) AS "proposal_title?: String",
                  m.message AS "changeset_message?: String",
                  (SELECT json_group_array(pr.title ORDER BY bm.position)
                   FROM check_run_members rm
                   JOIN proposal_versions mv ON mv.id = rm.version_id
                   JOIN proposals pr ON pr.id = mv.proposal_id
                   JOIN review_batch_members bm
                     ON bm.batch_id = c.review_batch_id AND bm.proposal_id = pr.id
                   WHERE rm.run_id = c.id) AS "batch_titles!: String"
           FROM check_runs c
           LEFT JOIN tasks t ON t.id = c.task_id
           LEFT JOIN proposals p ON p.id = c.proposal_id
           LEFT JOIN changesets m ON m.id = c.changeset_id
           WHERE c.number IN (SELECT value FROM json_each(?1))"#,
        list
    )
    .fetch_all(&mut *read)
    .await?;
    let mut extras: HashMap<i64, _> = extras.into_iter().map(|row| (row.number, row)).collect();
    let runs = rows(raw)?
        .into_iter()
        .map(|run| {
            let extra = extras
                .remove(&run.id.to_db())
                .ok_or(StoreError::Corrupt("check_runs.number"))?;
            let failed_checks: Vec<String> = serde_json::from_str(&extra.failed)
                .map_err(|_| StoreError::Corrupt("check_results.name"))?;
            let batch_titles: Vec<String> = serde_json::from_str(&extra.batch_titles)
                .map_err(|_| StoreError::Corrupt("proposals.title"))?;
            let title = run_title(&RunTitleParts {
                batch_titles: &batch_titles,
                changeset_message: extra.changeset_message.as_deref(),
                proposal_title: extra.proposal_title.as_deref(),
                task_title: extra.task_title.as_deref(),
            });
            Ok(ListedRun {
                run,
                task_title: extra.task_title,
                title,
                failed_checks,
            })
        })
        .collect::<Result<Vec<_>, StoreError>>()?;
    let queued = if before.is_none() {
        queued_integrations(&mut read, filter).await?
    } else {
        Vec::new()
    };
    read.commit().await?;
    Ok(RunPage {
        runs,
        has_more,
        queued,
    })
}

/// The requests of [`waiting_integration_requests`] and `waiting_batch_requests` that have no running integration run, with their wait reason, that `filter` admits. A request has no state, no changeset and no run purpose other than `integrate`. A task or proposal filter admits only the proposal requests of that task or proposal, and a batch filter only the request of that batch.
async fn queued_integrations(
    read: &mut sqlx::SqliteConnection,
    filter: &RunFilter<'_>,
) -> Result<Vec<QueuedIntegration>, StoreError> {
    let admits = filter.state.is_none()
        && filter.changeset.is_none()
        && filter.base.is_none()
        && filter.stage.is_none_or(|stage| stage == Stage::Integration)
        && filter
            .purpose
            .is_none_or(|purpose| purpose == Purpose::Integrate);
    if !admits {
        return Ok(Vec::new());
    }
    let proposals = waiting_integration_requests(&mut *read).await?;
    let batches = super::batches::waiting_batch_requests(&mut *read).await?;
    if proposals.is_empty() && batches.is_empty() {
        return Ok(Vec::new());
    }
    let running = running_runs(&mut *read)
        .await?
        .into_iter()
        .find(|run| run.stage == Stage::Integration);
    let held = held_by_main(&mut *read).await?.is_some();
    let numbers: Vec<i64> = proposals
        .iter()
        .map(|request| request.proposal.to_db())
        .collect();
    let numbers = serde_json::Value::from(numbers).to_string();
    let tasks = sqlx::query!(
        r#"SELECT p.number AS "proposal!: i64", t.number AS "task!: i64", t.title AS "title!: String",
                  p.title AS "proposal_title!: String"
           FROM proposals p JOIN tasks t ON t.id = p.task_id
           WHERE p.number IN (SELECT value FROM json_each(?1))"#,
        numbers
    )
    .fetch_all(&mut *read)
    .await?;
    let tasks: HashMap<i64, _> = tasks.into_iter().map(|row| (row.proposal, row)).collect();
    let numbers: Vec<i64> = batches
        .iter()
        .map(|request| request.batch.to_db())
        .collect();
    let numbers = serde_json::Value::from(numbers).to_string();
    let members = sqlx::query!(
        r#"SELECT b.number AS "batch!: i64",
                  json_group_array(pr.title ORDER BY bm.position) AS "titles!: String"
           FROM review_batches b
           JOIN review_batch_members bm ON bm.batch_id = b.id AND bm.release_reason = 'submitted'
           JOIN proposals pr ON pr.id = bm.proposal_id
           WHERE b.number IN (SELECT value FROM json_each(?1))
           GROUP BY b.id"#,
        numbers
    )
    .fetch_all(&mut *read)
    .await?;
    let members: HashMap<i64, String> = members
        .into_iter()
        .map(|row| (row.batch, row.titles))
        .collect();
    struct Waiting {
        order: (Timestamp, u8, i64),
        subject: QueuedSubject,
        title: Option<String>,
        actor: String,
        admitted: bool,
    }
    let mut waiting: Vec<Waiting> = Vec::new();
    for request in proposals {
        let own_run = running.as_ref().is_some_and(|run| {
            run.proposal == Some(request.proposal) && run.version == Some(request.version)
        });
        if own_run {
            continue;
        }
        let row = tasks
            .get(&request.proposal.to_db())
            .ok_or(StoreError::Corrupt("proposals.task_id"))?;
        let task = TaskId::try_from_db(row.task).ok_or(StoreError::Corrupt("tasks.number"))?;
        let title = run_title(&RunTitleParts {
            proposal_title: Some(&row.proposal_title),
            task_title: Some(&row.title),
            ..RunTitleParts::default()
        });
        waiting.push(Waiting {
            order: (request.created_at, 0, request.id),
            admitted: filter.batch.is_none()
                && filter.task.is_none_or(|wanted| wanted == task)
                && filter
                    .proposal
                    .is_none_or(|wanted| wanted == request.proposal)
                && filter.actor.is_none_or(|wanted| wanted == request.actor),
            subject: QueuedSubject::Proposal {
                proposal: request.proposal,
                version: request.version,
                task,
                task_title: row.title.clone(),
            },
            title,
            actor: request.actor,
        });
    }
    for request in batches {
        if running
            .as_ref()
            .is_some_and(|run| run.batch == Some(request.batch))
        {
            continue;
        }
        let batch_titles: Vec<String> = members
            .get(&request.batch.to_db())
            .map(|titles| serde_json::from_str(titles))
            .transpose()
            .map_err(|_| StoreError::Corrupt("proposals.title"))?
            .unwrap_or_default();
        waiting.push(Waiting {
            order: (request.created_at, 1, request.id),
            admitted: filter.task.is_none()
                && filter.proposal.is_none()
                && filter.batch.is_none_or(|wanted| wanted == request.batch)
                && filter.actor.is_none_or(|wanted| wanted == request.actor),
            subject: QueuedSubject::Batch(request.batch),
            title: run_title(&RunTitleParts {
                batch_titles: &batch_titles,
                ..RunTitleParts::default()
            }),
            actor: request.actor,
        });
    }
    waiting.sort_by_key(|entry| entry.order);
    let mut queued = Vec::new();
    for (index, entry) in waiting.into_iter().enumerate() {
        if !entry.admitted {
            continue;
        }
        let position = u32::try_from(index).unwrap_or(u32::MAX).saturating_add(1);
        let wait = match (&running, held, position) {
            (_, true, _) => QueuedWait::MainChecksInvalid,
            (Some(run), false, _) => QueuedWait::BehindRun(run.id),
            (None, false, 1) => QueuedWait::Next,
            (None, false, _) => QueuedWait::BehindQueue,
        };
        queued.push(QueuedIntegration {
            subject: entry.subject,
            actor: entry.actor,
            requested_at: entry.order.0,
            title: entry.title,
            position,
            wait,
        });
    }
    Ok(queued)
}

/// How long each of the newest `limit` passed integration runs took, in milliseconds, newest first. A clock that went back gives 0.
pub async fn recent_integration_run_durations(
    executor: impl SqliteExecutor<'_>,
    limit: u32,
) -> Result<Vec<u64>, StoreError> {
    let limit = i64::from(limit);
    let rows = sqlx::query_scalar!(
        r#"SELECT MAX(finished_at - created_at, 0) AS "duration!: i64" FROM check_runs
           WHERE stage = 'integration' AND state = 'passed' AND finished_at IS NOT NULL
           ORDER BY finished_at DESC, id DESC
           LIMIT ?1"#,
        limit
    )
    .fetch_all(executor)
    .await?;
    Ok(rows
        .into_iter()
        .map(|duration| u64::try_from(duration).unwrap_or(0))
        .collect())
}

/// The version row ids of the members a batch's run checked together.
pub async fn run_member_versions(
    executor: impl SqliteExecutor<'_>,
    run: CheckRunId,
) -> Result<Vec<i64>, StoreError> {
    let number = run.to_db();
    Ok(sqlx::query_scalar!(
        r#"SELECT m.version_id AS "version!: i64" FROM check_run_members m
           JOIN check_runs r ON r.id = m.run_id
           WHERE r.number = ?
           ORDER BY m.version_id"#,
        number
    )
    .fetch_all(executor)
    .await?)
}

/// Every run that has not ended, oldest first: after a daemon start, the runs a stop cut short.
pub async fn running_runs(
    executor: impl SqliteExecutor<'_>,
) -> Result<Vec<CheckRunRow>, StoreError> {
    let raw = select_runs!("WHERE c.state = 'running' ORDER BY c.id")
        .fetch_all(executor)
        .await?;
    rows(raw)
}

/// The [`HolderRuns`] of each worker that holds an unreleased claim and started a proposal-stage run, by the worker's row id.
pub async fn holder_runs(
    executor: impl SqliteExecutor<'_>,
) -> Result<HashMap<i64, HolderRuns>, StoreError> {
    let rows = sqlx::query!(
        r#"SELECT c.worker_id AS "worker!: i64",
                  MAX(c.state = 'running') AS "running!: bool",
                  MAX(c.finished_at) AS "ended_at?: i64"
           FROM check_runs c
           WHERE c.stage = 'proposal' AND c.worker_id IS NOT NULL
             AND c.worker_id IN (SELECT k.worker_id FROM claims k WHERE k.released_at IS NULL)
           GROUP BY c.worker_id"#
    )
    .fetch_all(executor)
    .await?;
    rows.into_iter()
        .map(|row| Ok((row.worker, holder_runs_of(row.running, row.ended_at)?)))
        .collect()
}

/// The [`HolderRuns`] of the worker with row id `worker_id`.
pub async fn runs_of_holder(
    executor: impl SqliteExecutor<'_>,
    worker_id: i64,
) -> Result<HolderRuns, StoreError> {
    let row = sqlx::query!(
        r#"SELECT COALESCE(MAX(c.state = 'running'), 0) AS "running!: bool",
                  MAX(c.finished_at) AS "ended_at?: i64"
           FROM check_runs c
           WHERE c.stage = 'proposal' AND c.worker_id = ?"#,
        worker_id
    )
    .fetch_one(executor)
    .await?;
    holder_runs_of(row.running, row.ended_at)
}

fn holder_runs_of(running: bool, ended_at: Option<i64>) -> Result<HolderRuns, StoreError> {
    if running {
        return Ok(HolderRuns::Running);
    }
    Ok(match ended_at {
        Some(at) => HolderRuns::Ended {
            at: time(at, "check_runs.finished_at")?,
        },
        None => HolderRuns::None,
    })
}

/// The end time of the newest ended proposal-stage run of each active or missing workspace that has one, in workspace order: the start of the stall window after a worker's checks. A closed workspace never stalls, so its runs are left out.
pub async fn last_proposal_run_ends(
    executor: impl SqliteExecutor<'_>,
) -> Result<Vec<(WorkspaceId, Timestamp)>, StoreError> {
    let rows = sqlx::query!(
        r#"SELECT w.number AS "workspace!: i64", MAX(c.finished_at) AS "ended_at!: i64"
           FROM check_runs c
           JOIN workspaces w ON w.id = c.workspace_id
           WHERE c.stage = 'proposal' AND c.finished_at IS NOT NULL
             AND w.state IN ('active', 'missing')
           GROUP BY c.workspace_id
           ORDER BY w.number"#
    )
    .fetch_all(executor)
    .await?;
    rows.into_iter()
        .map(|row| {
            let workspace = WorkspaceId::try_from_db(row.workspace)
                .ok_or(StoreError::Corrupt("workspaces.number"))?;
            Ok((workspace, time(row.ended_at, "check_runs.finished_at")?))
        })
        .collect()
}

/// The results of a run in run order, with their logs when `logs` is true.
pub async fn list_results(
    executor: impl SqliteExecutor<'_>,
    run: CheckRunId,
    logs: bool,
) -> Result<Vec<CheckResultRow>, StoreError> {
    let number = run.to_db();
    let raw = sqlx::query!(
        r#"SELECT s.position, s.kind, s.name, s.required AS "required: bool", s.outcome, s.exit_code,
                  s.duration_ms, CASE WHEN ?2 THEN s.log ELSE x'' END AS "log!: Vec<u8>",
                  s.log_bytes, s.truncated AS "truncated: bool"
           FROM check_results s JOIN check_runs c ON c.id = s.run_id
           WHERE c.number = ?1
           ORDER BY s.position"#,
        number,
        logs
    )
    .fetch_all(executor)
    .await?;
    raw.into_iter()
        .map(|row| {
            Ok(CheckResultRow {
                position: count(row.position, "check_results.position")?,
                check: (row.kind != SETUP).then_some(row.name),
                required: row.required,
                outcome: Outcome::parse(&row.outcome)
                    .ok_or(StoreError::Corrupt("check_results.outcome"))?,
                exit_code: row
                    .exit_code
                    .map(|code| count(code, "check_results.exit_code"))
                    .transpose()?,
                duration_ms: count(row.duration_ms, "check_results.duration_ms")?,
                log: row.log,
                log_bytes: count(row.log_bytes, "check_results.log_bytes")?,
                truncated: row.truncated,
            })
        })
        .collect()
}

/// The failed results that the flaky rule matches, joined to each later pass that makes them flaky, followed by the tail of each read.
///
/// The flaky rule: a result of kind `check` with outcome `failed` or `timed_out` is flaky when a later run (a higher `check_runs.number`) of the same `tree_hash` has a `passed` result of the same check name. A setup result is never flaky. The aliases are `s` and `c` for the failed result and its run, `l` and `lr` for the later pass and its run; a failed result has one row for each later pass.
macro_rules! flaky_results {
    ($select:literal, $tail:literal $(, $arg:expr)* $(,)?) => {
        sqlx::query!(
            $select
                + " FROM check_results s
                    JOIN check_runs c ON c.id = s.run_id
                    JOIN check_runs lr ON lr.tree_hash = c.tree_hash AND lr.number > c.number
                    JOIN check_results l ON l.run_id = lr.id AND l.kind = 'check'
                         AND l.name = s.name AND l.outcome = 'passed'
                    WHERE s.kind = 'check' AND s.outcome IN ('failed', 'timed_out') "
                + $tail
            $(, $arg)*
        )
    };
}

/// One earlier run whose failed results a run's passes made flaky.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct NewlyFlaky {
    /// The earlier run that failed.
    pub run: CheckRunId,
    /// The checks of `run` that failed there and passed later, by name.
    pub checks: Vec<String>,
}

/// One check that failed flakily in the window of [`flaky_checks`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FlakyCheck {
    pub check: String,
    /// The number of its flaky failures.
    pub count: u32,
    /// The runs of those failures, oldest first.
    pub runs: Vec<CheckRunId>,
}

/// The positions of the results of `run` that are flaky by the rule of [`flaky_results`], in run order.
pub async fn flaky_positions(
    executor: impl SqliteExecutor<'_>,
    run: CheckRunId,
) -> Result<Vec<u32>, StoreError> {
    let number = run.to_db();
    let raw = flaky_results!(
        r#"SELECT DISTINCT s.position AS "position!: i64""#,
        "AND c.number = ?1 ORDER BY s.position",
        number
    )
    .fetch_all(executor)
    .await?;
    raw.into_iter()
        .map(|row| count(row.position, "check_results.position"))
        .collect()
}

/// The earlier failed results that the passes of `run` make flaky by the rule of [`flaky_results`], and that no pass of another run made flaky already, grouped by their run, oldest first. Called in the write that stores the results of `run`, so each flaky failure is reported once, also when runs end out of order.
pub async fn newly_flaky(
    executor: impl SqliteExecutor<'_>,
    run: CheckRunId,
) -> Result<Vec<NewlyFlaky>, StoreError> {
    let number = run.to_db();
    let raw = flaky_results!(
        r#"SELECT c.number AS "run!: i64", s.name AS "name!: String""#,
        "AND c.tree_hash = (SELECT x.tree_hash FROM check_runs x WHERE x.number = ?1)
         GROUP BY s.id HAVING MIN(lr.number) = ?1 AND MAX(lr.number) = ?1
         ORDER BY c.number, s.position",
        number
    )
    .fetch_all(executor)
    .await?;
    let mut found: Vec<NewlyFlaky> = Vec::new();
    for row in raw {
        let run =
            CheckRunId::try_from_db(row.run).ok_or(StoreError::Corrupt("check_runs.number"))?;
        match found.last_mut() {
            Some(last) if last.run == run => last.checks.push(row.name),
            _ => found.push(NewlyFlaky {
                run,
                checks: vec![row.name],
            }),
        }
    }
    Ok(found)
}

/// The checks with flaky failures, by the rule of [`flaky_results`], in runs created at or after `since`: the most flaky failures first, then by name.
pub async fn flaky_checks(
    executor: impl SqliteExecutor<'_>,
    since: Timestamp,
) -> Result<Vec<FlakyCheck>, StoreError> {
    let since = since.as_millis();
    let raw = flaky_results!(
        r#"SELECT DISTINCT s.id AS "id!: i64", s.name AS "name!: String", c.number AS "run!: i64""#,
        "AND c.created_at >= ?1 ORDER BY s.name, c.number, s.id",
        since
    )
    .fetch_all(executor)
    .await?;
    let mut found: Vec<FlakyCheck> = Vec::new();
    for row in raw {
        let run =
            CheckRunId::try_from_db(row.run).ok_or(StoreError::Corrupt("check_runs.number"))?;
        match found.last_mut() {
            Some(last) if last.check == row.name => {
                last.count = last.count.saturating_add(1);
                if last.runs.last() != Some(&run) {
                    last.runs.push(run);
                }
            }
            _ => found.push(FlakyCheck {
                check: row.name,
                count: 1,
                runs: vec![run],
            }),
        }
    }
    found.sort_by(|a, b| b.count.cmp(&a.count).then_with(|| a.check.cmp(&b.check)));
    Ok(found)
}

/// One ended run of a task's tree on one base, as the rule against repeated failures reads it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TreeRun {
    pub run: CheckRunId,
    pub state: RunState,
    pub reason: Option<RunReason>,
    /// The results of the run's checks, each with its check name, whether it is required and its outcome, in run order; the setup is left out.
    pub results: Vec<(String, bool, Outcome)>,
}

/// The ended runs of the task workspace of `task` on the base `base` with the tree `tree`, newest first: the runs of `run_checks` and of the proposal commands, never a reviewer's fix in its own checkout. The lookup goes through the tree's index.
pub async fn ended_tree_runs(
    executor: impl SqliteExecutor<'_>,
    task: TaskId,
    base: RevisionId,
    tree: ObjectHash,
) -> Result<Vec<TreeRun>, StoreError> {
    let (task, base, tree) = (task.to_db(), base.to_db(), tree.to_string());
    let raw = sqlx::query!(
        r#"SELECT c.number AS "run!: i64", c.state, c.reason,
                  s.name AS "name?: String", s.required AS "required?: bool",
                  s.outcome AS "outcome?: String"
           FROM check_runs c
           JOIN tasks t ON t.id = c.task_id
           JOIN revisions r ON r.id = c.base_revision_id
           LEFT JOIN check_results s ON s.run_id = c.id AND s.kind = 'check'
           WHERE c.tree_hash = ?3 AND t.number = ?1 AND r.number = ?2
             AND c.stage = 'proposal' AND c.purpose <> 'review_fix' AND c.state <> 'running'
           ORDER BY c.number DESC, s.position"#,
        task,
        base,
        tree
    )
    .fetch_all(executor)
    .await?;
    let mut found: Vec<TreeRun> = Vec::new();
    for row in raw {
        let run =
            CheckRunId::try_from_db(row.run).ok_or(StoreError::Corrupt("check_runs.number"))?;
        if found.last().is_none_or(|last| last.run != run) {
            found.push(TreeRun {
                run,
                state: RunState::parse(&row.state)
                    .ok_or(StoreError::Corrupt("check_runs.state"))?,
                reason: row
                    .reason
                    .as_deref()
                    .map(|reason| {
                        RunReason::parse(reason).ok_or(StoreError::Corrupt("check_runs.reason"))
                    })
                    .transpose()?,
                results: Vec::new(),
            });
        }
        if let (Some(name), Some(required), Some(outcome), Some(last)) =
            (row.name, row.required, row.outcome, found.last_mut())
        {
            let outcome =
                Outcome::parse(&outcome).ok_or(StoreError::Corrupt("check_results.outcome"))?;
            last.results.push((name, required, outcome));
        }
    }
    Ok(found)
}

/// One integration that waits in a project's queue.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct IntegrationRequestRow {
    /// The row id: the queue serves requests in this order.
    pub id: i64,
    pub proposal: ProposalId,
    /// The proposal's current version when the request was made.
    pub version: u32,
    pub expected_version: Option<u32>,
    /// The event actor label of the caller.
    pub actor: String,
    pub created_at: Timestamp,
}

/// Writes a queued integration of `version`, the proposal's current version, in the caller's write and returns its row id. The unique index refuses a second waiting request for the same version.
pub async fn insert_integration_request(
    tx: &mut WriteTx,
    proposal: ProposalId,
    version: u32,
    expected_version: Option<u32>,
    actor: &str,
    now: Timestamp,
) -> Result<i64, StoreError> {
    let (number, now) = (proposal.to_db(), now.as_millis());
    let (version, expected) = (i64::from(version), expected_version.map(i64::from));
    let id = sqlx::query_scalar!(
        r#"INSERT INTO integration_requests (proposal_id, version, expected_version, actor, created_at)
           SELECT p.id, ?2, ?3, ?4, ?5 FROM proposals p WHERE p.number = ?1
           RETURNING id AS "id!: i64""#,
        number,
        version,
        expected,
        actor,
        now
    )
    .fetch_optional(tx.conn())
    .await?;
    id.ok_or(StoreError::Invalid("the proposal does not exist"))
}

/// Whether a request to integrate `version` of `proposal` waits in the queue.
pub async fn integration_queued(
    executor: impl SqliteExecutor<'_>,
    proposal: ProposalId,
    version: u32,
) -> Result<bool, StoreError> {
    let (number, version) = (proposal.to_db(), i64::from(version));
    Ok(sqlx::query_scalar!(
        r#"SELECT EXISTS (
               SELECT 1 FROM integration_requests q JOIN proposals p ON p.id = q.proposal_id
               WHERE p.number = ?1 AND q.version = ?2 AND q.ended_at IS NULL
           ) AS "queued!: bool""#,
        number,
        version
    )
    .fetch_one(executor)
    .await?)
}

/// Ends a queued integration. False when it had ended already.
pub async fn end_integration_request(
    tx: &mut WriteTx,
    id: i64,
    now: Timestamp,
) -> Result<bool, StoreError> {
    let now = now.as_millis();
    let updated = sqlx::query!(
        "UPDATE integration_requests SET ended_at = ?2 WHERE id = ?1 AND ended_at IS NULL",
        id,
        now
    )
    .execute(tx.conn())
    .await?
    .rows_affected();
    Ok(updated == 1)
}

/// Every queued integration without an end, in queue order.
pub async fn waiting_integration_requests(
    executor: impl SqliteExecutor<'_>,
) -> Result<Vec<IntegrationRequestRow>, StoreError> {
    let rows = sqlx::query!(
        r#"SELECT q.id AS "id!: i64", p.number AS "proposal!: i64", q.version, q.expected_version, q.actor, q.created_at
           FROM integration_requests q JOIN proposals p ON p.id = q.proposal_id
           WHERE q.ended_at IS NULL
           ORDER BY q.id"#
    )
    .fetch_all(executor)
    .await?;
    rows.into_iter()
        .map(|row| {
            Ok(IntegrationRequestRow {
                id: row.id,
                proposal: ProposalId::try_from_db(row.proposal)
                    .ok_or(StoreError::Corrupt("proposals.number"))?,
                version: count(row.version, "integration_requests.version")?,
                expected_version: row
                    .expected_version
                    .map(|version| count(version, "integration_requests.expected_version"))
                    .transpose()?,
                actor: row.actor,
                created_at: time(row.created_at, "integration_requests.created_at")?,
            })
        })
        .collect()
}

/// A failed or stopped run of a proposal command that no start of its task worker has served yet.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct OwedGateRun {
    pub agent: fold_core::AgentName,
    pub run: CheckRunId,
}

/// The runs of `create_proposal` and `update_proposal` that did not pass and that no start of their task worker, in one of `states`, has served: each start moves the row's `started_at`, so a run that ended later is still owed. Only the newest ended run of a workspace counts, so a later run owes nothing for an earlier one.
pub async fn owed_gate_runs(
    executor: impl SqliteExecutor<'_>,
    states: &[fold_core::WorkerState],
) -> Result<Vec<OwedGateRun>, StoreError> {
    let states = serde_json::Value::from(
        states
            .iter()
            .map(|state| state.as_str())
            .collect::<Vec<_>>(),
    )
    .to_string();
    let rows = sqlx::query!(
        r#"SELECT g.name AS "agent!: String", c.number AS "run!: i64"
           FROM check_runs c
           JOIN workers k ON k.id = c.worker_id
           JOIN worker_processes w ON w.agent_id = k.agent_id
           JOIN agents g ON g.id = w.agent_id
           WHERE c.stage = 'proposal' AND c.purpose IN ('create_proposal', 'update_proposal')
             AND c.state IN ('failed', 'stopped') AND c.finished_at > w.started_at
             AND w.role = 'task_worker' AND w.state IN (SELECT value FROM json_each(?1))
             AND c.id = (
                 SELECT MAX(x.id) FROM check_runs x
                 WHERE x.workspace_id = c.workspace_id AND x.state <> 'running'
             )
           ORDER BY w.id, c.id"#,
        states
    )
    .fetch_all(executor)
    .await?;
    rows.into_iter()
        .map(|row| {
            Ok(OwedGateRun {
                agent: fold_core::AgentName::parse(&row.agent)
                    .map_err(|_| StoreError::Corrupt("agents.name"))?,
                run: CheckRunId::try_from_db(row.run)
                    .ok_or(StoreError::Corrupt("check_runs.number"))?,
            })
        })
        .collect()
}

/// The first `integration.held` event on main's current head, when there is one: since when integrations wait for main's checks file, and the problem the event stored. `None` once main moved past that head.
pub async fn held_by_main(
    executor: impl SqliteExecutor<'_>,
) -> Result<Option<(Timestamp, String)>, StoreError> {
    let row = sqlx::query!(
        r#"SELECT e.created_at AS "created_at!: i64",
                  json_extract(e.data, '$.problem') AS "problem?: String"
           FROM events e JOIN refs r ON r.name = 'main' AND r.revision_id = e.revision_id
           WHERE e.type = 'integration.held'
           ORDER BY e.seq
           LIMIT 1"#
    )
    .fetch_optional(executor)
    .await?;
    row.map(|row| {
        Ok((
            time(row.created_at, "events.created_at")?,
            row.problem.unwrap_or_default(),
        ))
    })
    .transpose()
}

#[cfg(test)]
mod tests {
    use fold_core::ProjectPaths;

    use super::*;
    use crate::Store;

    async fn plan(store: &Store, filter: &RunFilter<'_>, before: Option<CheckRunId>) -> String {
        let (sql, binds) = page_query(filter, before, 51);
        let mut query = sqlx::query(sqlx::AssertSqlSafe(format!("EXPLAIN QUERY PLAN {sql}")));
        for bind in binds {
            query = match bind {
                Bind::Int(value) => query.bind(value),
                Bind::Text(value) => query.bind(value),
                Bind::Owned(value) => query.bind(value),
            };
        }
        query
            .fetch_all(store.read())
            .await
            .unwrap()
            .iter()
            .map(|row| row.get::<String, _>("detail"))
            .collect::<Vec<_>>()
            .join(" | ")
    }

    #[tokio::test]
    async fn the_page_query_reads_an_index_for_every_filter() {
        let dir = tempfile::TempDir::new().unwrap();
        let store = Store::open_project(&ProjectPaths::new(dir.path().join("project")))
            .await
            .unwrap();
        let none = RunFilter::default();
        let cases = [
            (
                none,
                None,
                "SCAN c USING COVERING INDEX sqlite_autoindex_check_runs_1",
            ),
            (
                none,
                CheckRunId::from_number(40),
                "SEARCH c USING COVERING INDEX sqlite_autoindex_check_runs_1 (number<?)",
            ),
            (
                RunFilter {
                    state: Some(RunState::Failed),
                    ..none
                },
                None,
                "SEARCH c USING COVERING INDEX check_runs_state_number (state=?)",
            ),
            (
                RunFilter {
                    stage: Some(Stage::Integration),
                    ..none
                },
                None,
                "SEARCH c USING COVERING INDEX check_runs_stage_number (stage=?)",
            ),
            (
                RunFilter {
                    purpose: Some(Purpose::ReviewFix),
                    ..none
                },
                None,
                "SEARCH c USING COVERING INDEX check_runs_purpose_number (purpose=?)",
            ),
            (
                RunFilter {
                    task: TaskId::from_number(1),
                    ..none
                },
                None,
                "SEARCH c USING INDEX check_runs_task (task_id=?)",
            ),
            (
                RunFilter {
                    proposal: ProposalId::from_number(1),
                    ..none
                },
                None,
                "SEARCH c USING COVERING INDEX check_runs_proposal_number (proposal_id=?)",
            ),
            (
                RunFilter {
                    changeset: ChangesetId::from_number(1),
                    ..none
                },
                None,
                "SEARCH c USING INDEX check_runs_changeset (changeset_id=?)",
            ),
            (
                RunFilter {
                    batch: ReviewBatchId::from_number(1),
                    ..none
                },
                None,
                "SEARCH c USING COVERING INDEX check_runs_batch_number (review_batch_id=?)",
            ),
            (
                RunFilter {
                    actor: Some("backend"),
                    ..none
                },
                None,
                "SEARCH c USING COVERING INDEX check_runs_actor_number (actor=?)",
            ),
            (
                RunFilter {
                    base: RevisionId::from_number(1),
                    ..none
                },
                None,
                "SEARCH c USING COVERING INDEX check_runs_base_number (base_revision_id=?)",
            ),
        ];
        for (filter, before, expected) in cases {
            let plan = plan(&store, &filter, before).await;
            assert!(plan.starts_with(expected), "{filter:?}: {plan}");
        }
    }
}
