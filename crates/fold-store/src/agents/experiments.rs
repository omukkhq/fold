use fold_core::experiments::{Arm, ArmTask, Decision, ExperimentState, Variable, next_arm};
use fold_core::{AreaName, ExperimentId, IdKind, ProposalId, Role, TaskId, Timestamp};
use sqlx::SqliteExecutor;

use crate::columns::{optional_time, time};
use crate::counters;
use crate::error::StoreError;
use crate::store::WriteTx;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ExperimentRow {
    pub id: i64,
    pub number: ExperimentId,
    pub role: Role,
    pub variable: Variable,
    pub control: String,
    pub treatment: String,
    pub min_tasks: u32,
    pub state: ExperimentState,
    pub decision: Option<Decision>,
    pub decided_by: Option<String>,
    pub reason: Option<String>,
    pub started_by: String,
    pub started_at: Timestamp,
    pub ended_at: Option<Timestamp>,
}

pub struct NewExperiment<'a> {
    pub role: Role,
    pub variable: Variable,
    pub control: &'a str,
    pub treatment: &'a str,
    pub min_tasks: u32,
    pub started_by: &'a str,
}

struct RawExperiment {
    id: i64,
    number: i64,
    role: String,
    variable: String,
    control: String,
    treatment: String,
    min_tasks: i64,
    state: String,
    decision: Option<String>,
    decided_by: Option<String>,
    reason: Option<String>,
    started_by: String,
    started_at: i64,
    ended_at: Option<i64>,
}

impl RawExperiment {
    fn decode(self) -> Result<ExperimentRow, StoreError> {
        Ok(ExperimentRow {
            id: self.id,
            number: ExperimentId::try_from_db(self.number)
                .ok_or(StoreError::Corrupt("experiments.number"))?,
            role: Role::parse(&self.role).ok_or(StoreError::Corrupt("experiments.role"))?,
            variable: Variable::parse(&self.variable)
                .ok_or(StoreError::Corrupt("experiments.variable"))?,
            control: self.control,
            treatment: self.treatment,
            min_tasks: u32::try_from(self.min_tasks)
                .map_err(|_| StoreError::Corrupt("experiments.min_tasks"))?,
            state: ExperimentState::parse(&self.state)
                .ok_or(StoreError::Corrupt("experiments.state"))?,
            decision: self
                .decision
                .map(|text| {
                    Decision::parse(&text).ok_or(StoreError::Corrupt("experiments.decision"))
                })
                .transpose()?,
            decided_by: self.decided_by,
            reason: self.reason,
            started_by: self.started_by,
            started_at: time(self.started_at, "experiments.started_at")?,
            ended_at: optional_time(self.ended_at, "experiments.ended_at")?,
        })
    }
}

macro_rules! select_experiments {
    ($tail:literal $(, $arg:expr)* $(,)?) => {
        sqlx::query_as!(
            RawExperiment,
            "SELECT id, number, role, variable, control, treatment, min_tasks, state, decision, decided_by, reason,
                    started_by, started_at, ended_at
             FROM experiments " + $tail
            $(, $arg)*
        )
    };
}

/// Stores a running experiment under the next `X-` number. The database refuses a second running experiment of the role.
pub async fn insert(
    tx: &mut WriteTx,
    new: &NewExperiment<'_>,
    now: Timestamp,
) -> Result<ExperimentRow, StoreError> {
    let number = i64::from(counters::allocate(tx, IdKind::Experiment).await?);
    let role = new.role.as_str();
    let variable = new.variable.as_str();
    let min_tasks = i64::from(new.min_tasks);
    let at = now.as_millis();
    sqlx::query!(
        "INSERT INTO experiments (number, role, variable, control, treatment, min_tasks, state, started_by, started_at)
         VALUES (?, ?, ?, ?, ?, ?, 'running', ?, ?)",
        number,
        role,
        variable,
        new.control,
        new.treatment,
        min_tasks,
        new.started_by,
        at
    )
    .execute(tx.conn())
    .await?;
    select_experiments!("WHERE number = ?", number)
        .fetch_one(tx.conn())
        .await?
        .decode()
}

pub async fn find(
    executor: impl SqliteExecutor<'_>,
    number: ExperimentId,
) -> Result<Option<ExperimentRow>, StoreError> {
    let number = i64::from(number.number());
    select_experiments!("WHERE number = ?", number)
        .fetch_optional(executor)
        .await?
        .map(RawExperiment::decode)
        .transpose()
}

/// Every experiment, newest first, decided ones too: a negative result stays on record.
pub async fn list(executor: impl SqliteExecutor<'_>) -> Result<Vec<ExperimentRow>, StoreError> {
    select_experiments!("ORDER BY number DESC")
        .fetch_all(executor)
        .await?
        .into_iter()
        .map(RawExperiment::decode)
        .collect()
}

pub async fn running(
    executor: impl SqliteExecutor<'_>,
    role: Role,
) -> Result<Option<ExperimentRow>, StoreError> {
    let role = role.as_str();
    select_experiments!("WHERE role = ? AND state = 'running'", role)
        .fetch_optional(executor)
        .await?
        .map(RawExperiment::decode)
        .transpose()
}

/// Records the human's decision and ends the experiment if it still runs. `false` when it was decided already.
pub async fn decide(
    tx: &mut WriteTx,
    id: i64,
    decision: Decision,
    by: &str,
    reason: &str,
    now: Timestamp,
) -> Result<bool, StoreError> {
    let decision = decision.as_str();
    let at = now.as_millis();
    let result = sqlx::query!(
        "UPDATE experiments
         SET state = 'decided', decision = ?, decided_by = ?, reason = ?, ended_at = ?
         WHERE id = ? AND state = 'running'",
        decision,
        by,
        reason,
        at,
        id
    )
    .execute(tx.conn())
    .await?;
    Ok(result.rows_affected() == 1)
}

/// The arm a launch runs in, with the value it applies.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LaunchArm {
    pub id: i64,
    pub arm: Arm,
    pub experiment: ExperimentId,
    pub variable: Variable,
    /// The value of the arm: the experiment's control or treatment.
    pub value: String,
    /// The experiment is not decided yet, so its arms still apply.
    pub open: bool,
}

struct RawArm {
    id: i64,
    arm: String,
    number: i64,
    variable: String,
    control: String,
    treatment: String,
    state: String,
}

impl RawArm {
    fn decode(self) -> Result<LaunchArm, StoreError> {
        let arm = Arm::parse(&self.arm).ok_or(StoreError::Corrupt("experiment_arms.arm"))?;
        Ok(LaunchArm {
            id: self.id,
            arm,
            experiment: ExperimentId::try_from_db(self.number)
                .ok_or(StoreError::Corrupt("experiments.number"))?,
            variable: Variable::parse(&self.variable)
                .ok_or(StoreError::Corrupt("experiments.variable"))?,
            value: match arm {
                Arm::Control => self.control,
                Arm::Treatment => self.treatment,
            },
            open: self.state != ExperimentState::Decided.as_str(),
        })
    }
}

/// The arm the first recorded launch of the worker process ran in: `None` before its first launch, `Some(None)` when that launch ran in no arm. An assignment keeps what its first launch ran with, so a worker never moves into an experiment, or out of one, halfway through its work.
pub async fn first_launch_arm(
    executor: impl SqliteExecutor<'_>,
    worker: i64,
) -> Result<Option<Option<LaunchArm>>, StoreError> {
    let row = sqlx::query!(
        r#"SELECT r.experiment_arm_id, a.id AS "arm_id?", a.arm AS "arm?", e.number AS "number?",
                  e.variable AS "variable?", e.control AS "control?", e.treatment AS "treatment?",
                  e.state AS "state?"
           FROM worker_session_routes r
           LEFT JOIN experiment_arms a ON a.id = r.experiment_arm_id
           LEFT JOIN experiments e ON e.id = a.experiment_id
           WHERE r.worker_process_id = ?
           ORDER BY r.id LIMIT 1"#,
        worker
    )
    .fetch_optional(executor)
    .await?;
    let Some(row) = row else {
        return Ok(None);
    };
    if row.experiment_arm_id.is_none() {
        return Ok(Some(None));
    }
    let corrupt = || StoreError::Corrupt("worker_session_routes.experiment_arm_id");
    RawArm {
        id: row.arm_id.ok_or_else(corrupt)?,
        arm: row.arm.ok_or_else(corrupt)?,
        number: row.number.ok_or_else(corrupt)?,
        variable: row.variable.ok_or_else(corrupt)?,
        control: row.control.ok_or_else(corrupt)?,
        treatment: row.treatment.ok_or_else(corrupt)?,
        state: row.state.ok_or_else(corrupt)?,
    }
    .decode()
    .map(|arm| Some(Some(arm)))
}

/// The task an arm is assigned for and what the stratum matches on.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ArmSubject {
    pub task_id: i64,
    pub task_kind: String,
    pub human_review: bool,
    pub area: Option<AreaName>,
    pub runtime: fold_core::config::Runtime,
    pub model: Option<String>,
}

/// The task of task `T-<number>`, with its kind and human review mark.
pub async fn task_subject(
    executor: impl SqliteExecutor<'_>,
    task: TaskId,
) -> Result<Option<(i64, String, bool)>, StoreError> {
    let number = i64::from(task.number());
    Ok(sqlx::query!(
        r#"SELECT id, kind, human_review AS "human_review: bool" FROM tasks WHERE number = ?"#,
        number
    )
    .fetch_optional(executor)
    .await?
    .map(|row| (row.id, row.kind, row.human_review)))
}

/// The task of proposal `P-<number>`, with its kind and human review mark.
pub async fn proposal_subject(
    executor: impl SqliteExecutor<'_>,
    proposal: ProposalId,
) -> Result<Option<(i64, String, bool)>, StoreError> {
    let number = i64::from(proposal.number());
    Ok(sqlx::query!(
        r#"SELECT t.id, t.kind, t.human_review AS "human_review: bool"
           FROM proposals p JOIN tasks t ON t.id = p.task_id WHERE p.number = ?"#,
        number
    )
    .fetch_optional(executor)
    .await?
    .map(|row| (row.id, row.kind, row.human_review)))
}

/// The arm of the subject's task in `experiment`: the one it has, else the next of its stratum by [`next_arm`]. Runs in the project's single writer, so two launches of one stratum never take the same turn of the alternation. `None` once the experiment is decided, which a human can do between the launch's read and this write.
pub async fn assign(
    tx: &mut WriteTx,
    experiment: &ExperimentRow,
    subject: &ArmSubject,
    now: Timestamp,
) -> Result<Option<LaunchArm>, StoreError> {
    let state = sqlx::query_scalar!("SELECT state FROM experiments WHERE id = ?", experiment.id)
        .fetch_one(tx.conn())
        .await?;
    if state != ExperimentState::Running.as_str() {
        return Ok(None);
    }
    let area = match &subject.area {
        Some(name) => {
            let name = name.as_str();
            sqlx::query_scalar!("SELECT id FROM areas WHERE name = ?", name)
                .fetch_optional(tx.conn())
                .await?
        }
        None => None,
    };
    let existing = sqlx::query_scalar!(
        "SELECT id FROM experiment_arms WHERE experiment_id = ? AND task_id = ?",
        experiment.id,
        subject.task_id
    )
    .fetch_optional(tx.conn())
    .await?;
    let id = match existing {
        Some(id) => id,
        None => {
            let runtime = subject.runtime.as_str();
            let counts = sqlx::query!(
                r#"SELECT COALESCE(SUM(arm = 'control'), 0) AS "control!: i64",
                          COALESCE(SUM(arm = 'treatment'), 0) AS "treatment!: i64"
                   FROM experiment_arms
                   WHERE experiment_id = ? AND area_id IS ? AND task_kind = ? AND human_review = ?
                     AND runtime = ? AND model IS ?"#,
                experiment.id,
                area,
                subject.task_kind,
                subject.human_review,
                runtime,
                subject.model
            )
            .fetch_one(tx.conn())
            .await?;
            let count =
                |n: i64| u64::try_from(n).map_err(|_| StoreError::Corrupt("experiment_arms"));
            let arm = next_arm(count(counts.control)?, count(counts.treatment)?).as_str();
            let at = now.as_millis();
            sqlx::query_scalar!(
                "INSERT INTO experiment_arms
                     (experiment_id, task_id, arm, area_id, task_kind, human_review, runtime, model, assigned_at)
                 VALUES (?, ?, ?, ?, ?, ?, ?, ?, ?) RETURNING id AS \"id!\"",
                experiment.id,
                subject.task_id,
                arm,
                area,
                subject.task_kind,
                subject.human_review,
                runtime,
                subject.model,
                at
            )
            .fetch_one(tx.conn())
            .await?
        }
    };
    let row = sqlx::query_as!(
        RawArm,
        "SELECT a.id, a.arm, e.number, e.variable, e.control, e.treatment, e.state
         FROM experiment_arms a JOIN experiments e ON e.id = a.experiment_id WHERE a.id = ?",
        id
    )
    .fetch_one(tx.conn())
    .await?;
    row.decode().map(Some)
}

/// Each task of `experiment` with what its arm's launches did, for [`fold_core::experiments::experiment_report`]. A turn counts for the task when a launch in the task's arm ran it on that task or on one of its proposals, failed and interrupted ones too; a turn of such a launch on another task, or on no task, counts apart as outside the arm's tasks. A reviewer's arm starts with a version already under review, so its versions include the newest one made before the assignment.
pub async fn arm_tasks(
    executor: impl SqliteExecutor<'_>,
    experiment: i64,
) -> Result<Vec<ArmTask>, StoreError> {
    let rows = sqlx::query!(
        r#"WITH arm_turns AS (
               SELECT a.id AS arm_id, t.id AS turn_id, t.failed, t.interrupted, t.cost_micro_usd,
                      COALESCE(t.cost_reported, t.cost_micro_usd > 0) AS cost_known,
                      (1 - t.interrupted) * COALESCE(t.tokens_reported,
                          t.input_tokens > 0 OR t.output_tokens > 0 OR t.cache_read_tokens > 0 OR t.cache_write_tokens > 0)
                          AS tokens_known,
                      t.input_tokens, t.output_tokens, t.cache_read_tokens, t.cache_write_tokens
               FROM experiment_arms a
               JOIN worker_session_routes r ON r.experiment_arm_id = a.id
               JOIN worker_turns t ON t.launch_id = r.id
               WHERE a.experiment_id = ?1
                 AND (t.task_id = a.task_id
                      OR t.proposal_id IN (SELECT p.id FROM proposals p WHERE p.task_id = a.task_id))
           ),
           outside AS (
               SELECT a.id AS arm_id, t.cost_micro_usd, COALESCE(t.cost_reported, t.cost_micro_usd > 0) AS cost_known
               FROM experiment_arms a
               JOIN worker_session_routes r ON r.experiment_arm_id = a.id
               JOIN worker_turns t ON t.launch_id = r.id
               WHERE a.experiment_id = ?1
                 AND NOT COALESCE(t.task_id = a.task_id
                      OR t.proposal_id IN (SELECT p.id FROM proposals p WHERE p.task_id = a.task_id), 0)
           ),
           first_done AS (
               SELECT a.id AS arm_id, (
                   SELECT c.id FROM completions c
                   WHERE c.task_id = a.task_id AND c.kind = 'integration' AND c.created_at >= a.assigned_at
                   ORDER BY c.id LIMIT 1
               ) AS completion_id
               FROM experiment_arms a WHERE a.experiment_id = ?1
           )
           SELECT a.arm, a.assigned_at,
                  c.created_at AS "completed_at?: i64",
                  (SELECT r.created_at FROM task_reopens r WHERE r.completion_id = c.id) AS "reopened_at?: i64",
                  (SELECT MAX(k.state = 'passed') FROM check_runs k JOIN integrations i ON i.version_id = k.version_id
                   WHERE i.id = c.integration_id AND k.stage = 'integration'
                     AND k.state IN ('passed', 'failed')) AS "checks_passed?: bool",
                  (SELECT COUNT(*) FROM arm_turns x WHERE x.arm_id = a.id) AS "turns!: i64",
                  (SELECT COUNT(*) FROM arm_turns x WHERE x.arm_id = a.id AND x.failed AND NOT x.interrupted) AS "failed_turns!: i64",
                  (SELECT COUNT(*) FROM arm_turns x WHERE x.arm_id = a.id AND x.interrupted) AS "interrupted_turns!: i64",
                  (SELECT COALESCE(SUM(x.cost_micro_usd), 0) FROM arm_turns x WHERE x.arm_id = a.id AND x.cost_known) AS "cost!: i64",
                  (SELECT COUNT(*) FROM arm_turns x WHERE x.arm_id = a.id AND NOT x.cost_known) AS "cost_unknown!: i64",
                  (SELECT COALESCE(SUM(x.input_tokens), 0) FROM arm_turns x WHERE x.arm_id = a.id AND x.tokens_known) AS "input!: i64",
                  (SELECT COALESCE(SUM(x.output_tokens), 0) FROM arm_turns x WHERE x.arm_id = a.id AND x.tokens_known) AS "output!: i64",
                  (SELECT COALESCE(SUM(x.cache_read_tokens), 0) FROM arm_turns x WHERE x.arm_id = a.id AND x.tokens_known) AS "cache_read!: i64",
                  (SELECT COALESCE(SUM(x.cache_write_tokens), 0) FROM arm_turns x WHERE x.arm_id = a.id AND x.tokens_known) AS "cache_write!: i64",
                  (SELECT COUNT(*) FROM arm_turns x WHERE x.arm_id = a.id AND NOT x.tokens_known) AS "tokens_unknown!: i64",
                  (SELECT CASE WHEN x.tokens_known THEN x.input_tokens + x.cache_read_tokens + x.cache_write_tokens END
                   FROM arm_turns x WHERE x.arm_id = a.id ORDER BY x.turn_id LIMIT 1) AS "first_request?: i64",
                  (SELECT COUNT(*) FROM proposal_versions v JOIN proposals p ON p.id = v.proposal_id
                   WHERE p.task_id = a.task_id AND v.created_at >= a.assigned_at)
                  + (e.role = 'reviewer' AND EXISTS (
                       SELECT 1 FROM proposal_versions v JOIN proposals p ON p.id = v.proposal_id
                       WHERE p.task_id = a.task_id AND v.created_at < a.assigned_at)) AS "versions!: i64",
                  (SELECT COUNT(*) FROM check_runs k
                   WHERE k.task_id = a.task_id AND k.stage = 'proposal' AND k.state = 'failed'
                     AND k.created_at >= a.assigned_at) AS "failed_checks!: i64",
                  (SELECT COUNT(*) FROM reviews w JOIN proposal_versions v ON v.id = w.version_id
                   JOIN proposals p ON p.id = v.proposal_id
                   WHERE p.task_id = a.task_id AND w.verdict = 'request_changes' AND w.kept_from_review_id IS NULL
                     AND w.created_at >= a.assigned_at) AS "request_changes!: i64",
                  (SELECT COUNT(*) FROM outside o WHERE o.arm_id = a.id) AS "outside!: i64",
                  (SELECT COALESCE(SUM(o.cost_micro_usd), 0) FROM outside o WHERE o.arm_id = a.id AND o.cost_known) AS "outside_cost!: i64",
                  (SELECT COUNT(*) FROM outside o WHERE o.arm_id = a.id AND NOT o.cost_known) AS "outside_cost_unknown!: i64"
           FROM experiment_arms a
           JOIN experiments e ON e.id = a.experiment_id
           JOIN first_done f ON f.arm_id = a.id
           LEFT JOIN completions c ON c.id = f.completion_id
           WHERE a.experiment_id = ?1
           ORDER BY a.id"#,
        experiment
    )
    .fetch_all(executor)
    .await?;
    let count = |value: i64, column: &'static str| {
        u64::try_from(value).map_err(|_| StoreError::Corrupt(column))
    };
    rows.into_iter()
        .map(|row| {
            Ok(ArmTask {
                arm: Arm::parse(&row.arm).ok_or(StoreError::Corrupt("experiment_arms.arm"))?,
                assigned_at: time(row.assigned_at, "experiment_arms.assigned_at")?,
                completed_at: optional_time(row.completed_at, "completions.created_at")?,
                reopened_at: optional_time(row.reopened_at, "task_reopens.created_at")?,
                checks_passed: row.checks_passed,
                turns: count(row.turns, "worker_turns")?,
                failed_turns: count(row.failed_turns, "worker_turns.failed")?,
                interrupted_turns: count(row.interrupted_turns, "worker_turns.interrupted")?,
                cost_micro_usd: count(row.cost, "worker_turns.cost_micro_usd")?,
                cost_unknown_turns: count(row.cost_unknown, "worker_turns.cost_reported")?,
                input_tokens: count(row.input, "worker_turns.input_tokens")?,
                output_tokens: count(row.output, "worker_turns.output_tokens")?,
                cache_read_tokens: count(row.cache_read, "worker_turns.cache_read_tokens")?,
                cache_write_tokens: count(row.cache_write, "worker_turns.cache_write_tokens")?,
                tokens_unknown_turns: count(row.tokens_unknown, "worker_turns.tokens_reported")?,
                first_request_tokens: row
                    .first_request
                    .map(|tokens| count(tokens, "worker_turns.input_tokens"))
                    .transpose()?,
                versions: count(row.versions, "proposal_versions")?,
                failed_check_runs: count(row.failed_checks, "check_runs")?,
                request_changes: count(row.request_changes, "reviews")?,
                outside_turns: count(row.outside, "worker_turns")?,
                outside_cost_micro_usd: count(row.outside_cost, "worker_turns.cost_micro_usd")?,
                outside_cost_unknown_turns: count(
                    row.outside_cost_unknown,
                    "worker_turns.cost_reported",
                )?,
            })
        })
        .collect()
}
