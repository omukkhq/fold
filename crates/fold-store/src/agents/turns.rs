use fold_core::accounts::AccountName;
use fold_core::config::Runtime;
use std::collections::HashMap;

use fold_core::context_size::{CacheWrites, TurnContext, TurnContextFacts};
use fold_core::cost::{
    GroupHelpers, HelperModel, HelperRecord, HelperReports, HelperStatus, HelperUsage, ReworkCause,
    Tokens, TurnCoverage, TurnGroup, TurnHelpers, TurnLogin, TurnModel, TurnPhase, VersionFacts,
    group_helpers, helper_total, models_reconcile,
};
use fold_core::{
    AgentName, AreaName, GoalId, MilestoneId, ProposalId, Role, TaskId, Timestamp, WorkerState,
};
use sqlx::{Acquire, Sqlite, SqliteConnection, SqliteExecutor};

use super::workers::{TurnTotals, db_count};
use crate::columns::{count, time};
use crate::error::StoreError;
use crate::store::WriteTx;

/// Append one delta, pinning the actual launch and published assignment. A batch or
/// a lead stays shared; a single assignment counts even if its claim was released
/// before the result. A failure during a stop keeps its cost but is not a turn.
pub(super) async fn insert_turn(
    tx: &mut WriteTx,
    id: i64,
    cost_micro_usd: u64,
    totals: &TurnTotals,
    now: Timestamp,
    interrupted: bool,
) -> Result<(), StoreError> {
    let cost = db_count(cost_micro_usd);
    let input = db_count(totals.input_tokens);
    let output = db_count(totals.output_tokens);
    let read = db_count(totals.cache_read_tokens);
    let write = db_count(totals.cache_write_tokens);
    let failed = totals.failed || interrupted;
    let now = now.as_millis();
    let cost_reported = totals.cost_reported || totals.reported_micro_usd > 0;
    let advisor = totals.advisor;
    let subagent = totals.subagent;
    let thinking = totals.thinking_tokens.map(db_count);
    let context = totals
        .context
        .filter(|context| context.first <= context.peak);
    let first_context = context.map(|context| db_count(context.first));
    let peak_context = context.map(|context| db_count(context.peak));
    let cache_writes = totals.cache_writes.filter(|split| {
        CacheWrites::of(
            split.five_minutes,
            split.one_hour,
            totals.cache_write_tokens,
        )
        .is_some()
    });
    let write_5m = cache_writes.map(|split| db_count(split.five_minutes));
    let write_1h = cache_writes.map(|split| db_count(split.one_hour));
    let model_calls = totals.model_calls.filter(|calls| *calls > 0).map(db_count);
    let owner = turn_owner(tx, id).await?;
    let owned = |inherited: bool, source: &str| {
        owner
            .as_ref()
            .filter(|o| o.inherited == inherited && o.source == source)
            .and_then(|o| {
                if source == "move" {
                    o.move_id
                } else {
                    Some(o.number)
                }
            })
    };
    let (receipt, adoption, moved) = (
        owned(false, "receipt"),
        owned(false, "adoption"),
        owned(false, "move"),
    );
    let (via_receipt, via_adoption, via_moved) = (
        owned(true, "receipt"),
        owned(true, "adoption"),
        owned(true, "move"),
    );
    // The cause is copied only on the CASE branch that makes the phase `rework`, which the column's constraint requires.
    let turn = sqlx::query_scalar!(
        r#"INSERT INTO worker_turns (
               worker_process_id, role, area_id, task_id, proposal_id, model, cost_micro_usd,
               input_tokens, output_tokens, cache_read_tokens, cache_write_tokens, failed, interrupted,
               created_at, launch_id, owner_task_number, version_id, phase, cost_reported, tokens_reported,
               advisor_calls, advisor_input, advisor_output, advisor_read, advisor_write,
               subagent_calls, subagent_input, subagent_output, subagent_read, subagent_write,
               thinking_tokens, rework_cause, first_context_tokens, peak_context_tokens,
               cache_write_5m_tokens, cache_write_1h_tokens, owner_via_task_number, owner_adoption_task_number,
               owner_via_adoption_task_number, owner_move_id, owner_via_move_id, model_calls
           )
           SELECT w.id, w.role, w.area_id, w.turn_task_id, b.proposal_id, w.model, ?2, ?3, ?4, ?5, ?6, ?7,
                  ?21 OR (?7 AND w.state NOT IN ('starting', 'working', 'idle')), ?8,
                  (SELECT r.id FROM worker_session_routes r
                   WHERE r.worker_process_id = w.id AND r.session_id = w.session_id
                     AND r.started_at = w.started_at AND r.pid IS w.pid
                   ORDER BY r.id DESC LIMIT 1),
                  ?27, v.id,
                  CASE WHEN b.proposal_id IS NOT NULL THEN 'review'
                       WHEN w.turn_task_id IS NULL THEN 'shared'
                       WHEN v.id IS NOT NULL THEN 'rework'
                       ELSE 'build' END,
                  ?9, ?10, ?11, ?12, ?13, ?14, ?15, ?16, ?17, ?18, ?19, ?20, ?22,
                  CASE WHEN b.proposal_id IS NOT NULL OR w.turn_task_id IS NULL THEN NULL
                       WHEN v.id IS NOT NULL THEN w.turn_rework_cause END,
                  ?23, ?24, ?25, ?26, ?28, ?29, ?30, ?31, ?32, ?33
           FROM worker_processes w
           JOIN worker_turn_subjects b ON b.id = w.id
           LEFT JOIN proposal_versions v ON v.id = w.turn_version_id
             AND (v.proposal_id = b.proposal_id OR w.turn_task_id IS NOT NULL)
           WHERE w.id = ?1
           RETURNING id AS "id!: i64""#,
        id,
        cost,
        input,
        output,
        read,
        write,
        failed,
        now,
        cost_reported,
        totals.tokens_reported,
        advisor.map(|h| db_count(h.calls)),
        advisor.map(|h| db_count(h.tokens.input)),
        advisor.map(|h| db_count(h.tokens.output)),
        advisor.map(|h| db_count(h.tokens.cache_read)),
        advisor.map(|h| db_count(h.tokens.cache_write)),
        subagent.map(|h| db_count(h.calls)),
        subagent.map(|h| db_count(h.tokens.input)),
        subagent.map(|h| db_count(h.tokens.output)),
        subagent.map(|h| db_count(h.tokens.cache_read)),
        subagent.map(|h| db_count(h.tokens.cache_write)),
        interrupted,
        thinking,
        first_context,
        peak_context,
        write_5m,
        write_1h,
        receipt,
        via_receipt,
        adoption,
        via_adoption,
        moved,
        via_moved,
        model_calls
    )
    .fetch_optional(tx.conn())
    .await?;
    let Some(turn) = turn else {
        return Ok(());
    };
    if helpers_add_up(&totals.advisor_models, advisor) {
        insert_helper_models(tx, turn, "advisor", &totals.advisor_models).await?;
    }
    if helpers_add_up(&totals.subagent_models, subagent) {
        insert_helper_models(tx, turn, "subagent", &totals.subagent_models).await?;
    }
    if models_reconcile(&totals.models, cost_micro_usd)
        && totals.models.iter().all(|row| storable_model(&row.model))
    {
        for row in &totals.models {
            let cost = db_count(row.cost_micro_usd);
            let input = db_count(row.tokens.input);
            let output = db_count(row.tokens.output);
            let read = db_count(row.tokens.cache_read);
            let write = db_count(row.tokens.cache_write);
            let thinking = row.thinking_tokens.map(db_count);
            sqlx::query!(
                "INSERT INTO worker_turn_models (
                     turn_id, model, cost_micro_usd, input_tokens, output_tokens,
                     cache_read_tokens, cache_write_tokens, thinking_tokens
                 ) VALUES (?, ?, ?, ?, ?, ?, ?, ?)",
                turn,
                row.model,
                cost,
                input,
                output,
                read,
                write,
                thinking
            )
            .execute(tx.conn())
            .await?;
        }
    }
    Ok(())
}

/// The task whose current milestone owner owns a turn of worker `id`, the one owner the `worker_turns_owner` trigger accepts: the subject task itself when a milestone owns it now, else the nearest such task above it through parent links, fewest links first and then the lowest number. It is stored with the turn, so a move, a cancellation, a link or a parent removed later never moves the turn.
async fn turn_owner(tx: &mut WriteTx, id: i64) -> Result<Option<TurnOwner>, StoreError> {
    let owner = sqlx::query!(
        r#"WITH RECURSIVE above(task_id, depth) AS (
               SELECT COALESCE(w.turn_task_id, p.task_id), 0
               FROM worker_processes w JOIN worker_turn_subjects b ON b.id = w.id
               LEFT JOIN proposals p ON p.id = b.proposal_id
               WHERE w.id = ?1 AND COALESCE(w.turn_task_id, p.task_id) IS NOT NULL
               UNION
               SELECT c.task_id, h.depth + 1 FROM above h
               JOIN checklist_items i ON i.linked_task_id = h.task_id
               JOIN checklists c ON c.id = i.checklist_id
               WHERE h.depth < 64
           )
           SELECT n.number AS "number!: i64", h.depth > 0 AS "inherited!: bool",
                  o.source AS "source!: String", o.move_id AS "move_id?: i64"
           FROM above h JOIN tasks n ON n.id = h.task_id
           JOIN milestone_task_owners o ON o.task_number = n.number
           ORDER BY h.depth, n.number
           LIMIT 1"#,
        id
    )
    .fetch_optional(tx.conn())
    .await?;
    Ok(owner.map(|row| TurnOwner {
        number: row.number,
        inherited: row.inherited,
        source: row.source,
        move_id: row.move_id,
    }))
}

/// The owning task of [`turn_owner`] and the table of its current ownership record: `receipt`, `adoption` or `move`. An adopted task is owned through its adoption even when a stand-alone plan published it.
struct TurnOwner {
    number: i64,
    inherited: bool,
    source: String,
    move_id: Option<i64>,
}

/// Whether per-model helper rows may be stored beside the turn's helper columns: the rows with tokens must add up to those columns exactly, and rows without tokens leave the columns unmeasured. Repeated models would break the one row per model.
fn helpers_add_up(models: &[HelperModel], measured: Option<HelperUsage>) -> bool {
    let mut names: Vec<Option<&str>> = models.iter().map(|row| row.model.as_deref()).collect();
    names.sort_unstable();
    names.dedup();
    if models.is_empty()
        || names.len() != models.len()
        || !names.iter().flatten().all(|name| storable_model(name))
    {
        return false;
    }
    match (helper_total(models), measured) {
        (Some(sum), Some(measured)) => sum == measured,
        (None, None) => models.iter().all(|row| row.tokens.is_none()),
        _ => false,
    }
}

/// A model name the per-model tables take, so that a name the runtime made too long leaves the split unknown instead of failing the turn's own row.
fn storable_model(name: &str) -> bool {
    (1..=128).contains(&name.len())
}

async fn insert_helper_models(
    tx: &mut WriteTx,
    turn: i64,
    kind: &str,
    models: &[HelperModel],
) -> Result<(), StoreError> {
    for row in models {
        let calls = db_count(row.calls);
        let tokens = row.tokens;
        let input = tokens.map(|t| db_count(t.input));
        let output = tokens.map(|t| db_count(t.output));
        let read = tokens.map(|t| db_count(t.cache_read));
        let write = tokens.map(|t| db_count(t.cache_write));
        sqlx::query!(
            "INSERT INTO worker_turn_helper_models (
                 turn_id, kind, model, calls, input_tokens, output_tokens, cache_read_tokens, cache_write_tokens
             ) VALUES (?, ?, ?, ?, ?, ?, ?, ?)",
            turn,
            kind,
            row.model,
            calls,
            input,
            output,
            read,
            write
        )
        .execute(tx.conn())
        .await?;
    }
    Ok(())
}

/// A helper's measured turns of a group; `untokened` of them saw calls without their tokens.
fn helper_reports(
    reports: i64,
    untokened: i64,
    calls: i64,
    input: i64,
    output: i64,
    read: i64,
    write: i64,
) -> Result<Option<HelperReports>, StoreError> {
    if reports == 0 {
        return Ok(None);
    }
    const COLUMN: &str = "worker_turns helper counts";
    Ok(Some(HelperReports {
        reports: count(reports, COLUMN)?,
        calls: count(calls, COLUMN)?,
        tokens: if untokened > 0 {
            None
        } else {
            Some(Tokens {
                input: count(input, COLUMN)?,
                output: count(output, COLUMN)?,
                cache_read: count(read, COLUMN)?,
                cache_write: count(write, COLUMN)?,
            })
        },
    }))
}

/// Reads the helper and per-model records of `turns` and gives each group its helpers.
async fn turn_helpers(
    conn: &mut SqliteConnection,
    turns: &[i64],
) -> Result<HashMap<i64, TurnHelpers>, StoreError> {
    let ids = serde_json::Value::from(turns.to_vec()).to_string();
    let rows = sqlx::query!(
        r#"SELECT x.id AS "id!: i64", x.interrupted AS "interrupted!: bool",
                  x.advisor_calls AS "advisor_calls?: i64", x.subagent_calls AS "subagent_calls?: i64",
                  r.runtime AS "runtime?: String", IFNULL(r.advisor_disabled, 0) AS "advisor_off!: bool"
           FROM worker_turns x
           LEFT JOIN worker_session_routes r ON r.id = x.launch_id
           WHERE x.id IN (SELECT value FROM json_each(?1))"#,
        ids
    )
    .fetch_all(&mut *conn)
    .await?;
    let helpers = sqlx::query!(
        r#"SELECT turn_id AS "turn!: i64", kind AS "kind!: String", model AS "model?: String",
                  calls AS "calls!: i64", input_tokens AS "input?: i64", output_tokens AS "output?: i64",
                  cache_read_tokens AS "read?: i64", cache_write_tokens AS "write?: i64"
           FROM worker_turn_helper_models
           WHERE turn_id IN (SELECT value FROM json_each(?1))
           ORDER BY id"#,
        ids
    )
    .fetch_all(&mut *conn)
    .await?;
    let models = sqlx::query!(
        r#"SELECT turn_id AS "turn!: i64", model AS "model!: String", cost_micro_usd AS "cost!: i64",
                  input_tokens AS "input!: i64", output_tokens AS "output!: i64",
                  cache_read_tokens AS "read!: i64", cache_write_tokens AS "write!: i64",
                  thinking_tokens AS "thinking?: i64"
           FROM worker_turn_models
           WHERE turn_id IN (SELECT value FROM json_each(?1))
           ORDER BY id"#,
        ids
    )
    .fetch_all(&mut *conn)
    .await?;
    const HELPERS: &str = "worker_turn_helper_models";
    const MODELS: &str = "worker_turn_models";
    let mut by_kind: HashMap<(i64, bool), Vec<HelperModel>> = HashMap::new();
    for row in helpers {
        let tokens = match (row.input, row.output, row.read, row.write) {
            (Some(input), Some(output), Some(read), Some(write)) => Some(Tokens {
                input: count(input, HELPERS)?,
                output: count(output, HELPERS)?,
                cache_read: count(read, HELPERS)?,
                cache_write: count(write, HELPERS)?,
            }),
            _ => None,
        };
        let advisor = match row.kind.as_str() {
            "advisor" => true,
            "subagent" => false,
            _ => return Err(StoreError::Corrupt("worker_turn_helper_models.kind")),
        };
        by_kind
            .entry((row.turn, advisor))
            .or_default()
            .push(HelperModel {
                model: row.model,
                calls: count(row.calls, HELPERS)?,
                tokens,
            });
    }
    let mut by_turn: HashMap<i64, Vec<TurnModel>> = HashMap::new();
    for row in models {
        by_turn.entry(row.turn).or_default().push(TurnModel {
            model: row.model,
            cost_micro_usd: count(row.cost, MODELS)?,
            tokens: Tokens {
                input: count(row.input, MODELS)?,
                output: count(row.output, MODELS)?,
                cache_read: count(row.read, MODELS)?,
                cache_write: count(row.write, MODELS)?,
            },
            thinking_tokens: row.thinking.map(|n| count(n, MODELS)).transpose()?,
        });
    }
    // Recorded calls win; a helper the launch ruled out and that recorded nothing made no call, which is a record by model of nothing.
    let record =
        |calls: Option<i64>, rows: Option<Vec<HelperModel>>, ruled_out: bool| match (rows, calls) {
            (Some(rows), _) => HelperRecord::ByModel(rows),
            (None, Some(0)) => HelperRecord::ByModel(Vec::new()),
            (None, Some(_)) => HelperRecord::Counted,
            (None, None) if ruled_out => HelperRecord::ByModel(Vec::new()),
            (None, None) => HelperRecord::Unknown,
        };
    Ok(rows
        .into_iter()
        .map(|row| {
            let omp = row.runtime.as_deref().and_then(Runtime::parse) == Some(Runtime::Omp);
            let helpers = TurnHelpers {
                interrupted: row.interrupted,
                models: by_turn.remove(&row.id).unwrap_or_default(),
                advisor: record(
                    row.advisor_calls,
                    by_kind.remove(&(row.id, true)),
                    omp || row.advisor_off,
                ),
                subagent: record(row.subagent_calls, by_kind.remove(&(row.id, false)), omp),
            };
            (row.id, helpers)
        })
        .collect())
}

/// The turns that ended at or after `since`, every turn without it, in groups of one worker, launch model, model and subject, in worker start order. A stop's interrupt adds its cost but is not counted as a turn. With `task`, only the turns that built the task or reviewed one of its proposals. With `goal`, only the turns whose owner is the goal, and those of the goal's tasks with no owner; [`TurnGroup::in_goal`] then leaves out the shared work among them. The queries read one snapshot.
///
/// A turn's owner is the one adoption or milestone receipt recorded with it: its subject's own, or for a task that a lead split off, that of the nearest owned task above it, found when the turn was recorded. Each stored column is resolved through its own table, never through the task number alone, so an adoption, link or deletion that comes later never moves a turn already counted. A turn recorded with both a stand-alone receipt and an adoption counts for the adoption. Groups split by the owning goal version and milestone, never by plan, so a turn that names a stand-alone receipt, which owns nothing, groups with the turns that name no owner.
pub async fn cost_groups<'c>(
    executor: impl Acquire<'c, Database = Sqlite>,
    since: Option<Timestamp>,
    task: Option<TaskId>,
    goal: Option<GoalId>,
) -> Result<Vec<TurnGroup>, StoreError> {
    let mut tx = executor.begin().await?;
    let groups = read_cost_groups(&mut tx, since, task, goal).await?;
    tx.commit().await?;
    Ok(groups)
}

async fn read_cost_groups(
    conn: &mut SqliteConnection,
    since: Option<Timestamp>,
    task: Option<TaskId>,
    goal: Option<GoalId>,
) -> Result<Vec<TurnGroup>, StoreError> {
    let since = since.map_or(i64::MIN, Timestamp::as_millis);
    let task = task.map(TaskId::to_db);
    let goal = goal.map(GoalId::to_db);
    let rows = sqlx::query!(
        r#"SELECT g.name AS "agent!: String", x.role AS "role!: String", a.name AS "area?: String",
                  r.runtime AS "runtime?: String", r.model AS "launch_model?: String",
                  x.phase AS "phase?: String",
                  r.account AS "account?: String", r.account_added_at AS "account_added_at?: i64",
                  goal.number AS "goal?: i64", COALESCE(c.goal_version, mv.goal_version) AS "goal_version?: i64",
                  sg.number AS "subject_goal?: i64",
                  COALESCE(d.milestone_number, mv.milestone_number) AS "milestone?: i64",
                  vp.number AS "revision_proposal?: i64", v.version AS "version?: i64",
                  SUM(x.interrupted) AS "interrupted!: i64",
                  SUM(COALESCE(x.cost_reported, x.cost_micro_usd > 0)) AS "cost_reports!: i64",
                  SUM((1 - x.interrupted) * COALESCE(x.tokens_reported,
                      x.input_tokens > 0 OR x.output_tokens > 0 OR x.cache_read_tokens > 0 OR x.cache_write_tokens > 0))
                      AS "token_reports!: i64",
                  COUNT(x.model_calls) FILTER (WHERE NOT x.interrupted) AS "call_reports!: i64",
                  SUM(IFNULL(x.model_calls, 0) * (1 - x.interrupted)) AS "model_calls!: i64",
                  COUNT(x.advisor_calls) FILTER (WHERE NOT x.interrupted) AS "advisors!: i64",
                  SUM(IFNULL(x.advisor_calls, 0) * (1 - x.interrupted)) AS "advisor_calls!: i64",
                  SUM(IFNULL(x.advisor_input, 0) * (1 - x.interrupted)) AS "advisor_input!: i64",
                  SUM(IFNULL(x.advisor_output, 0) * (1 - x.interrupted)) AS "advisor_output!: i64",
                  SUM(IFNULL(x.advisor_read, 0) * (1 - x.interrupted)) AS "advisor_read!: i64",
                  SUM(IFNULL(x.advisor_write, 0) * (1 - x.interrupted)) AS "advisor_write!: i64",
                  SUM(IFNULL(r.advisor_disabled, 0) * (1 - x.interrupted)) AS "advisor_off!: i64",
                  COUNT(*) FILTER (WHERE NOT x.interrupted AND (x.subagent_calls IS NOT NULL OR EXISTS (
                      SELECT 1 FROM worker_turn_helper_models h WHERE h.turn_id = x.id AND h.kind = 'subagent'
                  ))) AS "subagents!: i64",
                  COUNT(*) FILTER (WHERE NOT x.interrupted AND x.subagent_calls IS NULL AND EXISTS (
                      SELECT 1 FROM worker_turn_helper_models h WHERE h.turn_id = x.id AND h.kind = 'subagent'
                  )) AS "subagents_untokened!: i64",
                  SUM(COALESCE(x.subagent_calls, (
                      SELECT SUM(h.calls) FROM worker_turn_helper_models h WHERE h.turn_id = x.id AND h.kind = 'subagent'
                  ), 0) * (1 - x.interrupted)) AS "subagent_calls!: i64",
                  SUM(IFNULL(x.subagent_input, 0) * (1 - x.interrupted)) AS "subagent_input!: i64",
                  SUM(IFNULL(x.subagent_output, 0) * (1 - x.interrupted)) AS "subagent_output!: i64",
                  SUM(IFNULL(x.subagent_read, 0) * (1 - x.interrupted)) AS "subagent_read!: i64",
                  SUM(IFNULL(x.subagent_write, 0) * (1 - x.interrupted)) AS "subagent_write!: i64",
                  w.state AS "state!: String", x.model AS "model?: String",
                  t.number AS "task?: i64", p.number AS "proposal?: i64",
                  COALESCE(t.number, pt.number) AS "subject?: i64",
                  COALESCE(t.title, pt.title) AS "title?: String",
                  SUM(1 - x.interrupted) AS "turns!: i64", SUM(x.cost_micro_usd) AS "cost!: i64",
                  SUM(x.input_tokens * (1 - x.interrupted)) AS "input!: i64",
                  SUM(x.output_tokens * (1 - x.interrupted)) AS "output!: i64",
                  SUM(x.cache_read_tokens * (1 - x.interrupted)) AS "cache_read!: i64",
                  SUM(x.cache_write_tokens * (1 - x.interrupted)) AS "cache_write!: i64",
                  MIN(x.created_at) AS "first_at!: i64", MAX(x.created_at) AS "last_at!: i64",
                  x.rework_cause AS "rework_cause?: String", v.conflict_only AS "conflict_only?: bool",
                  (SELECT COUNT(*) FROM proposal_versions f
                   WHERE f.proposal_id = v.proposal_id AND f.fixed_in_checkout_id IS NOT NULL) AS "fixes!: i64",
                  json_group_array(x.id) AS "turn_ids!: String"
           FROM worker_turns x
           JOIN worker_processes w ON w.id = x.worker_process_id
           JOIN agents g ON g.id = w.agent_id
           LEFT JOIN areas a ON a.id = x.area_id
           LEFT JOIN tasks t ON t.id = x.task_id
           LEFT JOIN proposals p ON p.id = x.proposal_id
           LEFT JOIN tasks pt ON pt.id = p.task_id
           LEFT JOIN worker_session_routes r ON r.id = x.launch_id
           LEFT JOIN milestone_task_moves mv ON mv.id = COALESCE(x.owner_move_id, x.owner_via_move_id)
           LEFT JOIN milestones mm ON mm.number = mv.milestone_number
           LEFT JOIN milestone_adoptions adopted
             ON adopted.task_number = COALESCE(x.owner_adoption_task_number, x.owner_via_adoption_task_number)
           LEFT JOIN plan_candidate_tasks receipt
             ON receipt.task_number = COALESCE(x.owner_task_number, x.owner_via_task_number)
             AND adopted.task_number IS NULL AND mv.id IS NULL
           LEFT JOIN plan_candidates c ON c.name = COALESCE(mv.name, adopted.name, receipt.name)
             AND c.version = COALESCE(mv.version, adopted.version, receipt.version)
           LEFT JOIN plan_decisions d ON d.name = c.name AND d.version = c.version
           LEFT JOIN goals goal ON goal.id = COALESCE(c.goal_id, mm.goal_id)
           LEFT JOIN proposal_versions v ON v.id = x.version_id
           LEFT JOIN proposals vp ON vp.id = v.proposal_id
           LEFT JOIN milestone_task_owners sr ON sr.task_number = COALESCE(t.number, pt.number)
           LEFT JOIN goals sg ON sg.id = sr.goal_id
           WHERE x.created_at >= ?1 AND (?2 IS NULL OR t.number = ?2 OR pt.number = ?2)
             AND (?3 IS NULL OR goal.number = ?3 OR (goal.id IS NULL AND sg.number = ?3))
           GROUP BY x.worker_process_id, x.model, x.task_id, x.proposal_id,
                    r.runtime, r.model, r.account, r.account_added_at,
                    goal.id, COALESCE(c.goal_version, mv.goal_version), COALESCE(d.milestone_number, mv.milestone_number),
                    x.version_id, x.phase, x.rework_cause
           ORDER BY x.worker_process_id, MIN(x.created_at), MIN(x.id)"#,
        since,
        task,
        goal
    )
    .fetch_all(&mut *conn)
    .await?;
    let mut ids = Vec::new();
    for row in &rows {
        let turns: Vec<i64> = serde_json::from_str(&row.turn_ids)
            .map_err(|_| StoreError::Corrupt("worker_turns.id"))?;
        ids.push(turns);
    }
    let all: Vec<i64> = ids.iter().flatten().copied().collect();
    let mut records = turn_helpers(conn, &all).await?;
    rows.into_iter()
        .zip(ids)
        .map(|(row, turns)| {
            let turns: Vec<TurnHelpers> =
                turns.iter().filter_map(|id| records.remove(id)).collect();
            let group_helpers: GroupHelpers = group_helpers(row.model.as_deref(), &turns);
            let runtime = row
                .runtime
                .as_deref()
                .map(|name| {
                    Runtime::parse(name).ok_or(StoreError::Corrupt("worker_session_routes.runtime"))
                })
                .transpose()?;
            let login = row
                .account
                .map(|name| {
                    Ok::<_, StoreError>(TurnLogin {
                        account: AccountName::parse(&name)
                            .map_err(|_| StoreError::Corrupt("worker_session_routes.account"))?,
                        added_at: row
                            .account_added_at
                            .map(|at| time(at, "worker_session_routes.account_added_at"))
                            .transpose()?,
                    })
                })
                .transpose()?;
            // omp runs no advisor and no subagent tool; a group whose every turn ran on a launch that turned the advisor off has none either.
            let helpers = runtime != Some(Runtime::Omp);
            let advisor_off = row.turns > 0 && row.advisor_off == row.turns;
            let task_of = |number: i64| {
                TaskId::try_from_db(number).ok_or(StoreError::Corrupt("tasks.number"))
            };
            Ok(TurnGroup {
                agent: AgentName::parse(&row.agent)
                    .map_err(|_| StoreError::Corrupt("agents.name"))?,
                role: Role::parse(&row.role).ok_or(StoreError::Corrupt("worker_processes.role"))?,
                area: row
                    .area
                    .map(|area| {
                        AreaName::parse(&area).map_err(|_| StoreError::Corrupt("areas.name"))
                    })
                    .transpose()?,
                state: WorkerState::parse(&row.state)
                    .ok_or(StoreError::Corrupt("worker_processes.state"))?,
                model: row.model,
                launch_model: row.launch_model,
                task: row.task.map(task_of).transpose()?,
                proposal: row
                    .proposal
                    .map(|number| {
                        ProposalId::try_from_db(number)
                            .ok_or(StoreError::Corrupt("proposals.number"))
                    })
                    .transpose()?,
                subject: match (row.subject, row.title) {
                    (Some(number), Some(title)) => Some((task_of(number)?, title)),
                    _ => None,
                },
                turns: count(row.turns, "worker_turns")?,
                cost_micro_usd: count(row.cost, "worker_turns.cost_micro_usd")?,
                tokens: Tokens {
                    input: count(row.input, "worker_turns.input_tokens")?,
                    output: count(row.output, "worker_turns.output_tokens")?,
                    cache_read: count(row.cache_read, "worker_turns.cache_read_tokens")?,
                    cache_write: count(row.cache_write, "worker_turns.cache_write_tokens")?,
                },
                first_at: time(row.first_at, "worker_turns.created_at")?,
                last_at: time(row.last_at, "worker_turns.created_at")?,
                coverage: TurnCoverage {
                    runtime,
                    phase: match row.phase.as_deref() {
                        Some("build") => TurnPhase::Build,
                        Some("rework") => TurnPhase::Rework,
                        Some("review") => TurnPhase::Review,
                        Some("shared") => TurnPhase::Shared,
                        Some("unknown") | None => TurnPhase::Unknown,
                        _ => return Err(StoreError::Corrupt("worker_turns.phase")),
                    },
                    owner: match (row.goal, row.goal_version, row.milestone) {
                        (Some(goal), Some(version), Some(milestone)) => Some((
                            GoalId::try_from_db(goal).ok_or(StoreError::Corrupt("goals.number"))?,
                            count(version, "plan_candidates.goal_version")?,
                            MilestoneId::try_from_db(milestone)
                                .ok_or(StoreError::Corrupt("milestones.number"))?,
                        )),
                        (None, None, None) => None,
                        _ => return Err(StoreError::Corrupt("worker_turns.owner")),
                    },
                    subject_goal: row
                        .subject_goal
                        .map(|goal| {
                            GoalId::try_from_db(goal).ok_or(StoreError::Corrupt("goals.number"))
                        })
                        .transpose()?,
                    version: VersionFacts {
                        conflict_only: row.conflict_only.unwrap_or(false),
                        reviewer_fix_versions: count(
                            row.fixes,
                            "proposal_versions.fixed_in_checkout_id",
                        )?,
                    },
                    rework_cause: match row.rework_cause.as_deref() {
                        None => None,
                        Some("changes") => Some(ReworkCause::Changes),
                        Some("checks") => Some(ReworkCause::Checks),
                        Some("both") => Some(ReworkCause::Both),
                        Some(_) => return Err(StoreError::Corrupt("worker_turns.rework_cause")),
                    },
                    revision: match (row.revision_proposal, row.version) {
                        (Some(proposal), Some(version)) => Some((
                            ProposalId::try_from_db(proposal)
                                .ok_or(StoreError::Corrupt("proposals.number"))?,
                            count(version, "proposal_versions.version")?,
                        )),
                        (None, None) => None,
                        _ => return Err(StoreError::Corrupt("worker_turns.version_id")),
                    },
                    interrupted: count(row.interrupted, "worker_turns.interrupted")?,
                    cost_reports: count(row.cost_reports, "worker_turns.cost_reported")?,
                    token_reports: count(row.token_reports, "worker_turns.tokens_reported")?,
                    call_reports: count(row.call_reports, "worker_turns.model_calls")?,
                    model_calls: count(row.model_calls, "worker_turns.model_calls")?,
                    advisor: HelperStatus::of(
                        helper_reports(
                            row.advisors,
                            0,
                            row.advisor_calls,
                            row.advisor_input,
                            row.advisor_output,
                            row.advisor_read,
                            row.advisor_write,
                        )?,
                        helpers && !advisor_off,
                    ),
                    subagent: HelperStatus::of(
                        helper_reports(
                            row.subagents,
                            row.subagents_untokened,
                            row.subagent_calls,
                            row.subagent_input,
                            row.subagent_output,
                            row.subagent_read,
                            row.subagent_write,
                        )?,
                        helpers,
                    ),
                },
                helpers: group_helpers,
                login,
            })
        })
        .collect()
}

/// The cost of the turns of one role in one slot, whose length [`fold_core::cost::slot_millis`] picks.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CostSlot {
    pub start: Timestamp,
    pub role: Role,
    pub cost_micro_usd: u64,
    /// Every token of the slot's turns, as [`Tokens::total`] counts them.
    pub tokens: u64,
}

/// The cost of the turns that ended at or after `since` by slot of `slot_millis` and role, oldest first; a slot without a turn is left out.
pub async fn cost_slots(
    executor: impl SqliteExecutor<'_>,
    since: Option<Timestamp>,
    slot_millis: i64,
) -> Result<Vec<CostSlot>, StoreError> {
    let since = since.map_or(i64::MIN, Timestamp::as_millis);
    let rows = sqlx::query!(
        r#"SELECT (created_at / ?2) * ?2 AS "start!: i64", role AS "role!: String",
                  SUM(cost_micro_usd) AS "cost!: i64",
                  SUM((input_tokens + output_tokens + cache_read_tokens + cache_write_tokens) * (1 - interrupted))
                      AS "tokens!: i64"
           FROM worker_turns WHERE created_at >= ?1
           GROUP BY created_at / ?2, role
           ORDER BY created_at / ?2, role"#,
        since,
        slot_millis
    )
    .fetch_all(executor)
    .await?;
    rows.into_iter()
        .map(|row| {
            Ok(CostSlot {
                start: time(row.start, "worker_turns.created_at")?,
                role: Role::parse(&row.role).ok_or(StoreError::Corrupt("worker_turns.role"))?,
                cost_micro_usd: count(row.cost, "worker_turns.cost_micro_usd")?,
                tokens: count(row.tokens, "worker_turns.input_tokens")?,
            })
        })
        .collect()
}

/// What each turn that ended at or after `since`, or of all time, measured of its context, oldest first. A stop's interrupt is no turn and is left out.
pub async fn turn_contexts(
    executor: impl SqliteExecutor<'_>,
    since: Option<Timestamp>,
) -> Result<Vec<TurnContextFacts>, StoreError> {
    let since = since.map_or(i64::MIN, Timestamp::as_millis);
    let rows = sqlx::query!(
        r#"SELECT role, first_context_tokens, peak_context_tokens,
                  cache_write_5m_tokens, cache_write_1h_tokens
           FROM worker_turns WHERE created_at >= ?1 AND NOT interrupted
           ORDER BY created_at, id"#,
        since
    )
    .fetch_all(executor)
    .await?;
    rows.into_iter()
        .map(|row| {
            let context = match (row.first_context_tokens, row.peak_context_tokens) {
                (Some(first), Some(peak)) => Some(TurnContext {
                    first: count(first, "worker_turns.first_context_tokens")?,
                    peak: count(peak, "worker_turns.peak_context_tokens")?,
                }),
                _ => None,
            };
            let cache_writes = match (row.cache_write_5m_tokens, row.cache_write_1h_tokens) {
                (Some(five_minutes), Some(one_hour)) => Some(CacheWrites {
                    five_minutes: count(five_minutes, "worker_turns.cache_write_5m_tokens")?,
                    one_hour: count(one_hour, "worker_turns.cache_write_1h_tokens")?,
                }),
                _ => None,
            };
            Ok(TurnContextFacts {
                role: Role::parse(&row.role).ok_or(StoreError::Corrupt("worker_turns.role"))?,
                context,
                cache_writes,
            })
        })
        .collect()
}

/// The cost of every turn, and of the turns that ended at or after `today` and `week`, with every token of all of them, as [`Tokens::total`] counts them. Each `*_reported` is false when the range holds turns and none of them reported a cost, so its amount is unknown rather than zero.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct CostTotals {
    pub all_time: u64,
    pub today: u64,
    pub week: u64,
    pub all_time_tokens: u64,
    pub all_time_reported: bool,
    pub today_reported: bool,
    pub week_reported: bool,
}

impl Default for CostTotals {
    fn default() -> Self {
        Self {
            all_time: 0,
            today: 0,
            week: 0,
            all_time_tokens: 0,
            all_time_reported: true,
            today_reported: true,
            week_reported: true,
        }
    }
}

pub async fn cost_totals(
    executor: impl SqliteExecutor<'_>,
    today: Timestamp,
    week: Timestamp,
) -> Result<CostTotals, StoreError> {
    let today = today.as_millis();
    let week = week.as_millis();
    let row = sqlx::query!(
        r#"SELECT COALESCE(SUM(cost_micro_usd), 0) AS "all_time!: i64",
                  COALESCE(SUM(CASE WHEN created_at >= ?1 THEN cost_micro_usd END), 0) AS "today!: i64",
                  COALESCE(SUM(CASE WHEN created_at >= ?2 THEN cost_micro_usd END), 0) AS "week!: i64",
                  COALESCE(SUM((input_tokens + output_tokens + cache_read_tokens + cache_write_tokens) * (1 - interrupted)), 0)
                      AS "tokens!: i64",
                  COUNT(*) = 0 OR SUM(COALESCE(cost_reported, cost_micro_usd > 0)) > 0
                      AS "all_time_reported!: bool",
                  COALESCE(SUM(created_at >= ?1), 0) = 0
                      OR SUM(CASE WHEN created_at >= ?1 THEN COALESCE(cost_reported, cost_micro_usd > 0) END) > 0
                      AS "today_reported!: bool",
                  COALESCE(SUM(created_at >= ?2), 0) = 0
                      OR SUM(CASE WHEN created_at >= ?2 THEN COALESCE(cost_reported, cost_micro_usd > 0) END) > 0
                      AS "week_reported!: bool"
           FROM worker_turns"#,
        today,
        week
    )
    .fetch_one(executor)
    .await?;
    Ok(CostTotals {
        all_time: count(row.all_time, "worker_turns.cost_micro_usd")?,
        today: count(row.today, "worker_turns.cost_micro_usd")?,
        week: count(row.week, "worker_turns.cost_micro_usd")?,
        all_time_tokens: count(row.tokens, "worker_turns.input_tokens")?,
        all_time_reported: row.all_time_reported,
        today_reported: row.today_reported,
        week_reported: row.week_reported,
    })
}
