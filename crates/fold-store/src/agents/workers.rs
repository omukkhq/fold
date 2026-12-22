use std::collections::{HashMap, HashSet};

use fold_core::accounts::AccountName;
use fold_core::config::Runtime;
use fold_core::recovery::TurnStop;
use fold_core::roles::AreaProfile;
use fold_core::turn_waits::{LimitKind, TurnWait, WaitGroup, WaitReason};
use fold_core::{
    AgentName, AreaName, LabelName, MessageId, ProposalId, Role, TaskId, Timestamp, WorkerState,
};
use sqlx::{SqliteConnection, SqliteExecutor};

use super::optional_time;
use crate::columns::{count, time};
use crate::error::StoreError;
use crate::store::WriteTx;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AreaRow {
    pub id: i64,
    pub name: AreaName,
    pub label_id: i64,
    pub label: LabelName,
    pub lead: Option<AgentName>,
    pub profile: AreaProfile,
    pub created_by: String,
    pub created_at: Timestamp,
}

/// A worker agent's supervised process with what it is bound to.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct WorkerProcessRow {
    pub id: i64,
    pub agent_id: i64,
    pub agent: AgentName,
    pub role: Role,
    pub area_id: Option<i64>,
    pub area: Option<AreaName>,
    /// The model the row shows, for display, cost and the context window: the model Claude Code reported at the newest turn start, or before the first turn the start's model. It is never a request.
    pub model: Option<String>,
    /// The model that the latest `start_worker` call asked for, written only by [`set_requested_model`]. `None` follows the task, area, role and default model.
    pub requested_model: Option<String>,
    /// The role selection pinned for this assignment, independent of the last launch.
    pub planned_runtime: Runtime,
    pub planned_model: Option<String>,
    /// The wire API and base URL that omp reported the first time this assignment ran its model; `None` before that and for Claude Code.
    pub planned_destination: Option<(String, String)>,
    /// The session an omp process of this assignment last opened and registered; a start of another session has nothing to resume.
    pub omp_registered_session: Option<String>,
    pub session_id: String,
    pub pid: Option<i64>,
    pub state: WorkerState,
    pub started_by: String,
    pub started_at: Timestamp,
    pub stopped_at: Option<Timestamp>,
    pub idle_since: Option<Timestamp>,
    pub turns: u64,
    pub cost_micro_usd: u64,
    pub cache_read_tokens: u64,
    pub cache_write_tokens: u64,
    pub context_tokens: u64,
    pub exit_code: Option<i64>,
    /// Why the latest process failed, such as `exited` or `mcp_unavailable`; `None` unless the row is `failed`, and for a row that failed before fold stored the reason.
    pub failed_reason: Option<String>,
    /// Claude Code's error of the latest failed turn, or the stderr of the latest process that exited with an error; `None` once a turn ends without an error.
    pub last_error: Option<String>,
    pub last_error_at: Option<Timestamp>,
    /// The turns in a row that failed before any token reached the model.
    pub failed_turns: u64,
    /// The fingerprint of the skill texts that the current session last read; `None` for a session that a fold without fingerprints started. See [`fold_core::roles::session_fingerprint`].
    pub fold_fingerprint: Option<String>,
    /// The cause outside the worker that its last turn ended for, which fold owes a re-run; `None` when its last turn ended for any other reason.
    pub wait: Option<StoredWait>,
    /// Why the newest failed turn stopped when no timed retry passes the cause, such as a spend limit; it ends with `last_error`.
    pub stop: Option<TurnStop>,
    /// The agent that stopped the worker to wait for its go, with what it waits for; `None` for every other worker. Every start of the row clears it.
    pub park: Option<WorkerPark>,
    pub tasks: Vec<TaskId>,
    pub proposals: Vec<ProposalId>,
    /// The process failed, and its work went on without it: each task bound to it is Done, archived or claimed by another agent's worker, and each proposal bound to it is no longer open or under another agent's review claim. A failed row without bound work never counts. The screens show such a row as ended and offer no restart, since a restart would start work that others did or do.
    pub work_moved_on: bool,
}

/// A worker's turn that ended for a cause outside it, as its row keeps it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct StoredWait {
    pub reason: WaitReason,
    /// The limit of a `UsageLimit` wait.
    pub limit: Option<LimitKind>,
    /// The end of the first turn of the wait.
    pub since: Timestamp,
    /// The end of the newest turn of the wait.
    pub tried_at: Timestamp,
    /// The turns of the wait after its first, each of which ended for the same cause.
    pub tries: u32,
    /// Claude Code's wording of a limit's reset, such as `1:50am (Asia/Tokyo)`.
    pub reset: Option<String>,
    /// A limit's reset instant, when Claude Code's message gives one.
    pub resets_at: Option<Timestamp>,
    /// The account whose login the API refused in a `Login` wait, `default` for Claude Code's own login: the account the process ran with, which can differ from the project's after a switch.
    pub account: Option<AccountName>,
}

impl StoredWait {
    pub fn group(&self) -> WaitGroup {
        WaitGroup {
            reason: self.reason,
            limit: self.limit,
        }
    }
}

/// An agent stopped the worker with `stop_worker`'s `wait_for`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct WorkerPark {
    pub by: AgentName,
    /// What the worker waits for, in the parking agent's words.
    pub wait_for: String,
    pub at: Timestamp,
    /// The tasks whose Done the park waits for, in number order; a deleted task leaves the list.
    pub tasks: Vec<TaskId>,
    /// The ask whose answer the park waits for.
    pub ask: Option<MessageId>,
}

pub struct NewWorkerProcess<'a> {
    pub agent_id: i64,
    pub role: Role,
    pub area_id: Option<i64>,
    /// The model the row shows until a turn start reports one. The insert leaves `requested_model` empty; the start sets a request with [`set_requested_model`].
    pub model: Option<&'a str>,
    pub session_id: &'a str,
    pub started_by: &'a str,
    pub now: Timestamp,
}

/// A runtime's cumulative session equivalent and the turn's own token counts.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct TurnTotals {
    pub reported_micro_usd: u64,
    /// An authenticated session total immediately before this turn. It can include
    /// unmeasured earlier work that must not be charged to this assignment.
    pub baseline_micro_usd: Option<u64>,
    /// Presence of the runtime's equivalent and complete usage counters, including explicit zero.
    pub cost_reported: bool,
    pub tokens_reported: bool,
    pub subagent: Option<super::HelperUsage>,
    /// The subagents' calls by model; rows with tokens are stored only when they add up to `subagent`.
    pub subagent_models: Vec<super::HelperModel>,
    /// The runtime's per-model counts since its previous result; stored only when their dollars reconcile with the turn's cost.
    pub models: Vec<super::TurnModel>,
    pub thinking_tokens: Option<u64>,
    pub input_tokens: u64,
    pub output_tokens: u64,
    pub cache_read_tokens: u64,
    pub cache_write_tokens: u64,
    /// The context of the turn's caller requests; `None` when the runtime reported no caller request.
    pub context: Option<fold_core::context_size::TurnContext>,
    /// The turn's cache writes by lifetime; `None` when the runtime gave no split that adds up to `cache_write_tokens`.
    pub cache_writes: Option<fold_core::context_size::CacheWrites>,
    /// The requests of the worker's own model in the turn; `None` when the runtime gave no count of requests a model answered.
    pub model_calls: Option<u64>,
    /// The turn ended in Claude Code's error.
    pub failed: bool,
    /// The turn ended for a cause outside the worker, the network, a usage limit or a working login, and fold runs it again: it is no turn of the worker's own count, so a wait never uses up the turns a lead has for its hand-off note.
    pub waited: bool,
}

pub(super) fn db_count(value: u64) -> i64 {
    i64::try_from(value).unwrap_or(i64::MAX)
}

fn id_list(ids: &[i64]) -> String {
    serde_json::Value::from(ids.to_vec()).to_string()
}

/// The counts of `rows` by worker, with 0 for each id of `ids` that has no row.
fn counts_by_worker(
    ids: &[i64],
    rows: impl Iterator<Item = (i64, i64)>,
    column: &'static str,
) -> Result<HashMap<i64, u64>, StoreError> {
    let mut counts: HashMap<i64, u64> = ids.iter().map(|id| (*id, 0)).collect();
    for (worker, value) in rows {
        counts.insert(worker, count(value, column)?);
    }
    Ok(counts)
}

/// One `areas` row with its label, lead and profile, as the area queries select it.
struct RawArea {
    id: i64,
    name: String,
    label_id: i64,
    label: String,
    lead: Option<String>,
    instructions: Option<String>,
    model: Option<String>,
    mcp: String,
    deny_commands: String,
    created_by: String,
    created_at: i64,
}

fn area_row(raw: RawArea) -> Result<AreaRow, StoreError> {
    let mcp: Vec<String> =
        serde_json::from_str(&raw.mcp).map_err(|_| StoreError::Corrupt("area_mcp_servers"))?;
    let deny: Vec<String> = serde_json::from_str(&raw.deny_commands)
        .map_err(|_| StoreError::Corrupt("area_deny_commands"))?;
    Ok(AreaRow {
        id: raw.id,
        name: AreaName::parse(&raw.name).map_err(|_| StoreError::Corrupt("areas.name"))?,
        label_id: raw.label_id,
        label: LabelName::parse(&raw.label).map_err(|_| StoreError::Corrupt("labels.name"))?,
        lead: raw
            .lead
            .map(|lead| AgentName::parse(&lead).map_err(|_| StoreError::Corrupt("agents.name")))
            .transpose()?,
        profile: AreaProfile {
            instructions: raw.instructions,
            model: raw.model,
            mcp: (!mcp.is_empty()).then_some(mcp),
            deny_commands: (!deny.is_empty()).then_some(deny),
        },
        created_by: raw.created_by,
        created_at: time(raw.created_at, "areas.created_at")?,
    })
}

/// The label's row id, or `None` when no label has the name.
pub async fn label_id(
    executor: impl SqliteExecutor<'_>,
    label: &LabelName,
) -> Result<Option<i64>, StoreError> {
    let name = label.as_str();
    Ok(sqlx::query_scalar!(
        r#"SELECT id AS "id!: i64" FROM labels WHERE name = ?"#,
        name
    )
    .fetch_optional(executor)
    .await?)
}

/// Inserts an area. A taken name fails on `areas.name`, a label of another area on `areas.label_id`.
pub async fn insert_area(
    tx: &mut WriteTx,
    name: &AreaName,
    label_id: i64,
    created_by: &str,
    now: Timestamp,
) -> Result<i64, StoreError> {
    let name = name.as_str();
    let now = now.as_millis();
    Ok(sqlx::query_scalar!(
        r#"INSERT INTO areas (name, label_id, created_by, created_at) VALUES (?, ?, ?, ?)
           RETURNING id AS "id!: i64""#,
        name,
        label_id,
        created_by,
        now
    )
    .fetch_one(tx.conn())
    .await?)
}

pub async fn find_area(
    executor: impl SqliteExecutor<'_>,
    name: &AreaName,
) -> Result<Option<AreaRow>, StoreError> {
    let name = name.as_str();
    let row = sqlx::query_as!(
        RawArea,
        r#"SELECT a.id AS "id!: i64", a.name, a.label_id, l.name AS label, g.name AS "lead?: String",
                  a.instructions, a.model,
                  (SELECT json_group_array(m.name ORDER BY m.position) FROM area_mcp_servers m
                   WHERE m.area_id = a.id) AS "mcp!: String",
                  (SELECT json_group_array(d.rule ORDER BY d.position) FROM area_deny_commands d
                   WHERE d.area_id = a.id) AS "deny_commands!: String",
                  a.created_by, a.created_at
           FROM areas a JOIN labels l ON l.id = a.label_id LEFT JOIN agents g ON g.id = a.lead_agent_id
           WHERE a.name = ?"#,
        name
    )
    .fetch_optional(executor)
    .await?;
    row.map(area_row).transpose()
}

/// Every area in name order.
pub async fn list_areas(executor: impl SqliteExecutor<'_>) -> Result<Vec<AreaRow>, StoreError> {
    let rows = sqlx::query_as!(
        RawArea,
        r#"SELECT a.id AS "id!: i64", a.name, a.label_id, l.name AS label, g.name AS "lead?: String",
                  a.instructions, a.model,
                  (SELECT json_group_array(m.name ORDER BY m.position) FROM area_mcp_servers m
                   WHERE m.area_id = a.id) AS "mcp!: String",
                  (SELECT json_group_array(d.rule ORDER BY d.position) FROM area_deny_commands d
                   WHERE d.area_id = a.id) AS "deny_commands!: String",
                  a.created_by, a.created_at
           FROM areas a JOIN labels l ON l.id = a.label_id LEFT JOIN agents g ON g.id = a.lead_agent_id
           ORDER BY a.name"#
    )
    .fetch_all(executor)
    .await?;
    rows.into_iter().map(area_row).collect()
}

/// Replaces the area's profile: its instructions, its model, and its MCP servers and denied commands in their order.
pub async fn set_area_profile(
    tx: &mut WriteTx,
    area_id: i64,
    profile: &AreaProfile,
) -> Result<(), StoreError> {
    sqlx::query!(
        "UPDATE areas SET instructions = ?, model = ? WHERE id = ?",
        profile.instructions,
        profile.model,
        area_id
    )
    .execute(tx.conn())
    .await?;
    sqlx::query!("DELETE FROM area_mcp_servers WHERE area_id = ?", area_id)
        .execute(tx.conn())
        .await?;
    for (position, name) in profile.mcp.iter().flatten().enumerate() {
        let position = i64::try_from(position).unwrap_or(i64::MAX);
        sqlx::query!(
            "INSERT INTO area_mcp_servers (area_id, position, name) VALUES (?, ?, ?)",
            area_id,
            position,
            name
        )
        .execute(tx.conn())
        .await?;
    }
    sqlx::query!("DELETE FROM area_deny_commands WHERE area_id = ?", area_id)
        .execute(tx.conn())
        .await?;
    for (position, rule) in profile.deny_commands.iter().flatten().enumerate() {
        let position = i64::try_from(position).unwrap_or(i64::MAX);
        sqlx::query!(
            "INSERT INTO area_deny_commands (area_id, position, rule) VALUES (?, ?, ?)",
            area_id,
            position,
            rule
        )
        .execute(tx.conn())
        .await?;
    }
    Ok(())
}

/// The areas of the tasks of the proposals bound to the worker process, each once in name order, without `main`: the areas whose denied commands a reviewer gets.
pub async fn areas_of_bound_proposals(
    executor: impl SqliteExecutor<'_>,
    worker_process_id: i64,
) -> Result<Vec<AreaName>, StoreError> {
    let names = sqlx::query_scalar!(
        r#"SELECT DISTINCT a.name AS "name!: String"
           FROM worker_proposals b
           JOIN proposals p ON p.id = b.proposal_id
           JOIN task_labels tl ON tl.task_id = p.task_id
           JOIN areas a ON a.label_id = tl.label_id
           WHERE b.worker_process_id = ? AND a.name <> 'main'
           ORDER BY a.name"#,
        worker_process_id
    )
    .fetch_all(executor)
    .await?;
    names
        .iter()
        .map(|name| AreaName::parse(name).map_err(|_| StoreError::Corrupt("areas.name")))
        .collect()
}

/// Makes `agent_id` the area's lead. The `areas_lead_once` trigger refuses a second lead.
pub async fn set_area_lead(
    tx: &mut WriteTx,
    area_id: i64,
    agent_id: i64,
) -> Result<(), StoreError> {
    sqlx::query!(
        "UPDATE areas SET lead_agent_id = ? WHERE id = ?",
        agent_id,
        area_id
    )
    .execute(tx.conn())
    .await?;
    Ok(())
}

pub async fn insert_worker_process(
    tx: &mut WriteTx,
    new: &NewWorkerProcess<'_>,
) -> Result<i64, StoreError> {
    let role = new.role.as_str();
    let now = new.now.as_millis();
    Ok(sqlx::query_scalar!(
        r#"INSERT INTO worker_processes (agent_id, role, area_id, model, session_id, state, started_by, started_at)
           VALUES (?, ?, ?, ?, ?, 'starting', ?, ?) RETURNING id AS "id!: i64""#,
        new.agent_id,
        role,
        new.area_id,
        new.model,
        new.session_id,
        new.started_by,
        now
    )
    .fetch_one(tx.conn())
    .await?)
}

/// Binds a task worker to `task`. A task bound already stays bound and counts as bound, so a list that names a task twice binds it once; an unknown task binds nothing and returns false.
pub async fn bind_task(
    tx: &mut WriteTx,
    worker_process_id: i64,
    task: TaskId,
) -> Result<bool, StoreError> {
    let number = task.to_db();
    sqlx::query!(
        "INSERT OR IGNORE INTO worker_tasks (worker_process_id, task_id)
         SELECT ?, id FROM tasks WHERE number = ?",
        worker_process_id,
        number
    )
    .execute(tx.conn())
    .await?;
    Ok(sqlx::query_scalar!(
        r#"SELECT EXISTS (SELECT 1 FROM tasks WHERE number = ?) AS "known!: bool""#,
        number
    )
    .fetch_one(tx.conn())
    .await?)
}

/// Binds a reviewer to `proposal`. A proposal bound already stays bound and counts as bound, so a list that names a proposal twice binds it once; an unknown proposal binds nothing and returns false.
pub async fn bind_proposal(
    tx: &mut WriteTx,
    worker_process_id: i64,
    proposal: ProposalId,
) -> Result<bool, StoreError> {
    let number = proposal.to_db();
    sqlx::query!(
        "INSERT OR IGNORE INTO worker_proposals (worker_process_id, proposal_id)
         SELECT ?, id FROM proposals WHERE number = ?",
        worker_process_id,
        number
    )
    .execute(tx.conn())
    .await?;
    Ok(sqlx::query_scalar!(
        r#"SELECT EXISTS (SELECT 1 FROM proposals WHERE number = ?) AS "known!: bool""#,
        number
    )
    .fetch_one(tx.conn())
    .await?)
}

struct RawProcess {
    id: i64,
    agent_id: i64,
    agent: String,
    role: String,
    area_id: Option<i64>,
    area: Option<String>,
    model: Option<String>,
    requested_model: Option<String>,
    planned_runtime: String,
    planned_model: Option<String>,
    planned_api: Option<String>,
    planned_base_url: Option<String>,
    omp_registered_session: Option<String>,
    session_id: String,
    pid: Option<i64>,
    state: String,
    started_by: String,
    started_at: i64,
    stopped_at: Option<i64>,
    idle_since: Option<i64>,
    turns: i64,
    cost_micro_usd: i64,
    cache_read_tokens: i64,
    cache_write_tokens: i64,
    context_tokens: i64,
    exit_code: Option<i64>,
    failed_reason: Option<String>,
    last_error: Option<String>,
    last_error_at: Option<i64>,
    failed_turns: i64,
    fold_fingerprint: Option<String>,
    wait_reason: Option<String>,
    wait_limit: Option<String>,
    wait_since: Option<i64>,
    wait_tried_at: Option<i64>,
    wait_tries: i64,
    wait_reset: Option<String>,
    wait_resets_at: Option<i64>,
    wait_account: Option<String>,
    stop_reason: Option<String>,
    parked_by: Option<String>,
    parked_for: Option<String>,
    parked_at: Option<i64>,
}

impl RawProcess {
    fn wait(&self) -> Result<Option<StoredWait>, StoreError> {
        let Some(reason) = self.wait_reason.as_deref() else {
            return Ok(None);
        };
        let reason =
            WaitReason::parse(reason).ok_or(StoreError::Corrupt("worker_processes.wait_reason"))?;
        let limit = self
            .wait_limit
            .as_deref()
            .map(|limit| {
                LimitKind::parse(limit).ok_or(StoreError::Corrupt("worker_processes.wait_limit"))
            })
            .transpose()?;
        let since = optional_time(self.wait_since, "worker_processes.wait_since")?
            .ok_or(StoreError::Corrupt("worker_processes.wait_since"))?;
        let tried_at = optional_time(self.wait_tried_at, "worker_processes.wait_tried_at")?
            .ok_or(StoreError::Corrupt("worker_processes.wait_tried_at"))?;
        Ok(Some(StoredWait {
            reason,
            limit,
            since,
            tried_at,
            tries: count(self.wait_tries, "worker_processes.wait_tries")?,
            reset: self.wait_reset.clone(),
            resets_at: optional_time(self.wait_resets_at, "worker_processes.wait_resets_at")?,
            account: self
                .wait_account
                .as_deref()
                .map(|name| {
                    AccountName::parse(name)
                        .map_err(|_| StoreError::Corrupt("worker_processes.wait_account"))
                })
                .transpose()?,
        }))
    }

    fn into_row(self) -> Result<WorkerProcessRow, StoreError> {
        let wait = self.wait()?;
        Ok(WorkerProcessRow {
            id: self.id,
            agent_id: self.agent_id,
            agent: AgentName::parse(&self.agent).map_err(|_| StoreError::Corrupt("agents.name"))?,
            role: Role::parse(&self.role).ok_or(StoreError::Corrupt("worker_processes.role"))?,
            area_id: self.area_id,
            area: self
                .area
                .map(|area| AreaName::parse(&area).map_err(|_| StoreError::Corrupt("areas.name")))
                .transpose()?,
            model: self.model,
            requested_model: self.requested_model,
            planned_runtime: self
                .planned_runtime
                .parse()
                .map_err(|_| StoreError::Corrupt("worker_processes.planned_runtime"))?,
            planned_model: self.planned_model,
            planned_destination: self.planned_api.zip(self.planned_base_url),
            omp_registered_session: self.omp_registered_session,
            session_id: self.session_id,
            pid: self.pid,
            state: WorkerState::parse(&self.state)
                .ok_or(StoreError::Corrupt("worker_processes.state"))?,
            started_by: self.started_by,
            started_at: time(self.started_at, "worker_processes.started_at")?,
            stopped_at: optional_time(self.stopped_at, "worker_processes.stopped_at")?,
            idle_since: optional_time(self.idle_since, "worker_processes.idle_since")?,
            turns: count(self.turns, "worker_processes.turns")?,
            cost_micro_usd: count(self.cost_micro_usd, "worker_processes.cost_micro_usd")?,
            cache_read_tokens: count(self.cache_read_tokens, "worker_processes.cache_read_tokens")?,
            cache_write_tokens: count(
                self.cache_write_tokens,
                "worker_processes.cache_write_tokens",
            )?,
            context_tokens: count(self.context_tokens, "worker_processes.context_tokens")?,
            exit_code: self.exit_code,
            failed_reason: self.failed_reason,
            last_error: self.last_error,
            last_error_at: optional_time(self.last_error_at, "worker_processes.last_error_at")?,
            failed_turns: count(self.failed_turns, "worker_processes.failed_turns")?,
            fold_fingerprint: self.fold_fingerprint,
            wait,
            stop: self
                .stop_reason
                .as_deref()
                .map(|stop| {
                    TurnStop::parse(stop).ok_or(StoreError::Corrupt("worker_processes.stop_reason"))
                })
                .transpose()?,
            park: match (self.parked_by, self.parked_for, self.parked_at) {
                (Some(by), Some(wait_for), Some(at)) => Some(WorkerPark {
                    by: AgentName::parse(&by).map_err(|_| StoreError::Corrupt("agents.name"))?,
                    wait_for,
                    at: time(at, "worker_processes.parked_at")?,
                    tasks: Vec::new(),
                    ask: None,
                }),
                _ => None,
            },
            tasks: Vec::new(),
            proposals: Vec::new(),
            work_moved_on: false,
        })
    }
}

/// The columns of [`RawProcess`] and the joins that give them, followed by the tail of each read: every worker row maps the same way.
macro_rules! select_processes {
    ($tail:literal $(, $arg:expr)* $(,)?) => {
        sqlx::query_as!(
            RawProcess,
            r#"SELECT w.id AS "id!: i64", w.agent_id, g.name AS agent, w.role, w.area_id, a.name AS "area?: String",
                      w.model, w.requested_model, w.planned_runtime, w.planned_model,
                      w.planned_api, w.planned_base_url, w.omp_registered_session, w.session_id, w.pid, w.state, w.started_by, w.started_at, w.stopped_at,
                      w.idle_since, w.turns, w.cost_micro_usd, w.cache_read_tokens, w.cache_write_tokens,
                      w.context_tokens, w.exit_code, w.failed_reason, w.last_error, w.last_error_at,
                      w.failed_turns, w.fold_fingerprint, w.wait_reason, w.wait_limit, w.wait_since,
                      w.wait_tried_at, w.wait_tries, w.wait_reset, w.wait_resets_at, w.wait_account,
                      w.stop_reason, pa.name AS "parked_by?: String",
                      w.parked_for, w.parked_at
               FROM worker_processes w JOIN agents g ON g.id = w.agent_id LEFT JOIN areas a ON a.id = w.area_id
               LEFT JOIN agents pa ON pa.id = w.parked_by
               "# + $tail
            $(, $arg)*
        )
    };
}

/// The rows with the tasks and proposals each is bound to, read with one query per binding table.
async fn with_bindings(
    conn: &mut SqliteConnection,
    raw: Vec<RawProcess>,
) -> Result<Vec<WorkerProcessRow>, StoreError> {
    if raw.is_empty() {
        return Ok(Vec::new());
    }
    let ids =
        serde_json::Value::from(raw.iter().map(|row| row.id).collect::<Vec<i64>>()).to_string();
    let mut tasks: HashMap<i64, Vec<TaskId>> = HashMap::new();
    for row in sqlx::query!(
        r#"SELECT w.worker_process_id AS "worker!: i64", t.number AS "number!: i64"
           FROM worker_tasks w JOIN tasks t ON t.id = w.task_id
           WHERE w.worker_process_id IN (SELECT value FROM json_each(?1))
           ORDER BY w.worker_process_id, t.number"#,
        ids
    )
    .fetch_all(&mut *conn)
    .await?
    {
        let task = TaskId::try_from_db(row.number).ok_or(StoreError::Corrupt("tasks.number"))?;
        tasks.entry(row.worker).or_default().push(task);
    }
    let mut proposals: HashMap<i64, Vec<ProposalId>> = HashMap::new();
    for row in sqlx::query!(
        r#"SELECT w.worker_process_id AS "worker!: i64", p.number AS "number!: i64"
           FROM worker_proposals w JOIN proposals p ON p.id = w.proposal_id
           WHERE w.worker_process_id IN (SELECT value FROM json_each(?1))
           ORDER BY w.worker_process_id, p.number"#,
        ids
    )
    .fetch_all(&mut *conn)
    .await?
    {
        let proposal =
            ProposalId::try_from_db(row.number).ok_or(StoreError::Corrupt("proposals.number"))?;
        proposals.entry(row.worker).or_default().push(proposal);
    }
    let mut waits: HashMap<i64, (Vec<TaskId>, Option<MessageId>)> = HashMap::new();
    for row in sqlx::query!(
        r#"SELECT x.worker_process_id AS "worker!: i64", t.number AS "task?: i64", m.number AS "message?: i64"
           FROM worker_park_waits x
           LEFT JOIN tasks t ON t.id = x.task_id
           LEFT JOIN messages m ON m.id = x.message_id
           WHERE x.worker_process_id IN (SELECT value FROM json_each(?1))
           ORDER BY x.worker_process_id, t.number"#,
        ids
    )
    .fetch_all(&mut *conn)
    .await?
    {
        let entry = waits.entry(row.worker).or_default();
        if let Some(number) = row.task {
            entry.0.push(TaskId::try_from_db(number).ok_or(StoreError::Corrupt("tasks.number"))?);
        }
        if let Some(number) = row.message {
            entry.1 =
                Some(MessageId::try_from_db(number).ok_or(StoreError::Corrupt("messages.number"))?);
        }
    }
    let moved_on: HashSet<i64> = sqlx::query_scalar!(
        r#"SELECT p.id AS "id!: i64"
           FROM worker_processes p
           WHERE p.id IN (SELECT value FROM json_each(?1)) AND p.state = 'failed'
             AND (EXISTS (SELECT 1 FROM worker_tasks x WHERE x.worker_process_id = p.id)
                  OR EXISTS (SELECT 1 FROM worker_proposals x WHERE x.worker_process_id = p.id))
             AND NOT EXISTS (
                 SELECT 1 FROM worker_tasks x JOIN tasks t ON t.id = x.task_id
                 WHERE x.worker_process_id = p.id AND t.status <> 'done' AND t.archived_at IS NULL
                   AND NOT EXISTS (
                       SELECT 1 FROM claims c JOIN workers cw ON cw.id = c.worker_id
                       WHERE c.task_id = t.id AND c.kind = 'implementation'
                         AND c.released_at IS NULL AND cw.agent_id <> p.agent_id))
             AND NOT EXISTS (
                 SELECT 1 FROM worker_proposals x JOIN proposals pr ON pr.id = x.proposal_id
                 WHERE x.worker_process_id = p.id AND pr.state = 'open'
                   AND NOT EXISTS (
                       SELECT 1 FROM claims c JOIN workers cw ON cw.id = c.worker_id
                       WHERE c.proposal_id = pr.id AND c.kind = 'review'
                         AND c.released_at IS NULL AND cw.agent_id <> p.agent_id))"#,
        ids
    )
    .fetch_all(&mut *conn)
    .await?
    .into_iter()
    .collect();
    raw.into_iter()
        .map(|raw| {
            let mut row = raw.into_row()?;
            row.work_moved_on = moved_on.contains(&row.id);
            row.tasks = tasks.remove(&row.id).unwrap_or_default();
            row.proposals = proposals.remove(&row.id).unwrap_or_default();
            if let Some(park) = &mut row.park
                && let Some((tasks, ask)) = waits.remove(&row.id)
            {
                park.tasks = tasks;
                park.ask = ask;
            }
            Ok(row)
        })
        .collect()
}

/// The worker process of `agent`, or `None` for an agent fold does not supervise.
pub async fn find_worker_process(
    conn: &mut SqliteConnection,
    agent: &AgentName,
) -> Result<Option<WorkerProcessRow>, StoreError> {
    let name = agent.as_str();
    let raw = select_processes!("WHERE g.name = ?", name)
        .fetch_optional(&mut *conn)
        .await?;
    Ok(with_bindings(conn, raw.into_iter().collect()).await?.pop())
}

/// Every worker process in start order.
pub async fn list_worker_processes(
    conn: &mut SqliteConnection,
) -> Result<Vec<WorkerProcessRow>, StoreError> {
    let raw = select_processes!("ORDER BY w.id")
        .fetch_all(&mut *conn)
        .await?;
    with_bindings(conn, raw).await
}

/// Every worker process that is not `stopped` or `failed`, in start order: the rows of [`list_worker_processes`] without the ended ones.
pub async fn list_running_worker_processes(
    conn: &mut SqliteConnection,
) -> Result<Vec<WorkerProcessRow>, StoreError> {
    let raw = select_processes!(
        "WHERE w.state IN ('starting', 'working', 'idle', 'stopping') ORDER BY w.id"
    )
    .fetch_all(&mut *conn)
    .await?;
    with_bindings(conn, raw).await
}

/// Every worker process that is not `stopped`, in start order: the running rows and the `failed` ones. The state list, not `<> 'stopped'`, lets SQLite use the state index.
pub async fn list_unstopped_worker_processes(
    conn: &mut SqliteConnection,
) -> Result<Vec<WorkerProcessRow>, StoreError> {
    let raw = select_processes!(
        "WHERE w.state IN ('starting', 'working', 'idle', 'stopping', 'failed') ORDER BY w.id"
    )
    .fetch_all(&mut *conn)
    .await?;
    with_bindings(conn, raw).await
}

/// How many `stopped` worker processes [`list_current_worker_processes`] adds to the unstopped ones.
pub const RECENTLY_STOPPED_WORKERS: i64 = 5;

/// The worker processes the screens show, in start order: every one that is not `stopped` (the running rows and the `failed` ones) and the [`RECENTLY_STOPPED_WORKERS`] ended ones that stopped last, the newest `stopped_at` first and the higher id first on a tie. A `failed` row whose work moved on ([`WorkerProcessRow::work_moved_on`]) counts as ended: it is shown only while it is among those last stopped. Every row is a row of [`list_worker_processes`], so the read costs the running rows, the failed ones and a few more, however long the history is.
pub async fn list_current_worker_processes(
    conn: &mut SqliteConnection,
) -> Result<Vec<WorkerProcessRow>, StoreError> {
    let rows = unstopped_and_recently_stopped(conn).await?;
    let mut ended: Vec<&WorkerProcessRow> = rows
        .iter()
        .filter(|row| row.state == WorkerState::Stopped || row.work_moved_on)
        .collect();
    ended.sort_by(|a, b| b.stopped_at.cmp(&a.stopped_at).then(b.id.cmp(&a.id)));
    let shown: HashSet<i64> = ended
        .iter()
        .take(usize::try_from(RECENTLY_STOPPED_WORKERS).unwrap_or(usize::MAX))
        .map(|row| row.id)
        .collect();
    Ok(rows
        .into_iter()
        .filter(|row| {
            (row.state != WorkerState::Stopped && !row.work_moved_on) || shown.contains(&row.id)
        })
        .collect())
}

/// Every worker process that is not `stopped` and the [`RECENTLY_STOPPED_WORKERS`] `stopped` ones that stopped last, in start order: the rows that [`list_current_worker_processes`] chooses from.
async fn unstopped_and_recently_stopped(
    conn: &mut SqliteConnection,
) -> Result<Vec<WorkerProcessRow>, StoreError> {
    let raw = select_processes!(
        "WHERE w.id IN (
             SELECT id FROM worker_processes WHERE state IN ('starting', 'working', 'idle', 'stopping', 'failed')
             UNION
             SELECT id FROM (
                 SELECT id FROM worker_processes WHERE state = 'stopped' ORDER BY stopped_at DESC, id DESC LIMIT ?
             )
         ) ORDER BY w.id",
        RECENTLY_STOPPED_WORKERS
    )
    .fetch_all(&mut *conn)
    .await?;
    with_bindings(conn, raw).await
}

/// Every worker process of `role` in start order, ended ones included.
pub async fn list_worker_processes_of_role(
    conn: &mut SqliteConnection,
    role: Role,
) -> Result<Vec<WorkerProcessRow>, StoreError> {
    let role = role.as_str();
    let raw = select_processes!("WHERE w.role = ? ORDER BY w.id", role)
        .fetch_all(&mut *conn)
        .await?;
    with_bindings(conn, raw).await
}

/// The worker processes of `agents` in start order; an agent with no process adds no row.
pub async fn list_worker_processes_of_agents(
    conn: &mut SqliteConnection,
    agents: &[AgentName],
) -> Result<Vec<WorkerProcessRow>, StoreError> {
    let names = serde_json::Value::from(
        agents
            .iter()
            .map(|agent| agent.as_str())
            .collect::<Vec<_>>(),
    )
    .to_string();
    let raw = select_processes!(
        "WHERE g.name IN (SELECT value FROM json_each(?)) ORDER BY w.id",
        names
    )
    .fetch_all(&mut *conn)
    .await?;
    with_bindings(conn, raw).await
}

/// The agent and state of every worker process that is not `stopped` or `failed`, in start order.
pub async fn running_worker_states(
    executor: impl SqliteExecutor<'_>,
) -> Result<Vec<(AgentName, WorkerState)>, StoreError> {
    let rows = sqlx::query!(
        r#"SELECT g.name AS agent, w.state
           FROM worker_processes w JOIN agents g ON g.id = w.agent_id
           WHERE w.state IN ('starting', 'working', 'idle', 'stopping')
           ORDER BY w.id"#
    )
    .fetch_all(executor)
    .await?;
    rows.into_iter()
        .map(|row| {
            let agent =
                AgentName::parse(&row.agent).map_err(|_| StoreError::Corrupt("agents.name"))?;
            let state = WorkerState::parse(&row.state)
                .ok_or(StoreError::Corrupt("worker_processes.state"))?;
            Ok((agent, state))
        })
        .collect()
}

/// The agents of every worker process of `role` in start order, ended ones included.
pub async fn worker_agents_of_role(
    executor: impl SqliteExecutor<'_>,
    role: Role,
) -> Result<Vec<AgentName>, StoreError> {
    let role = role.as_str();
    let rows = sqlx::query_scalar!(
        r#"SELECT g.name FROM worker_processes w JOIN agents g ON g.id = w.agent_id
           WHERE w.role = ? ORDER BY w.id"#,
        role
    )
    .fetch_all(executor)
    .await?;
    rows.into_iter()
        .map(|name| AgentName::parse(&name).map_err(|_| StoreError::Corrupt("agents.name")))
        .collect()
}

/// The time each supervised agent's process last started: a start, a resume or a hand-off moves it.
pub async fn process_starts(
    executor: impl SqliteExecutor<'_>,
) -> Result<Vec<(AgentName, Timestamp)>, StoreError> {
    let rows = sqlx::query!(
        r#"SELECT g.name AS agent, w.started_at
           FROM worker_processes w JOIN agents g ON g.id = w.agent_id
           ORDER BY w.id"#
    )
    .fetch_all(executor)
    .await?;
    rows.into_iter()
        .map(|row| {
            let agent =
                AgentName::parse(&row.agent).map_err(|_| StoreError::Corrupt("agents.name"))?;
            Ok((agent, time(row.started_at, "worker_processes.started_at")?))
        })
        .collect()
}

/// The latest `started_at` of any worker process, ended ones included, or `None` before the first start.
pub async fn newest_process_start(
    executor: impl SqliteExecutor<'_>,
) -> Result<Option<Timestamp>, StoreError> {
    let newest =
        sqlx::query_scalar!(r#"SELECT MAX(started_at) AS "newest: i64" FROM worker_processes"#)
            .fetch_one(executor)
            .await?;
    optional_time(newest, "worker_processes.started_at")
}

/// The agent of the project's review lead, the first one started, or `None` before any.
pub async fn review_lead(
    executor: impl SqliteExecutor<'_>,
) -> Result<Option<AgentName>, StoreError> {
    let name = sqlx::query_scalar!(
        "SELECT g.name FROM worker_processes w JOIN agents g ON g.id = w.agent_id
         WHERE w.role = 'review_lead' ORDER BY w.id LIMIT 1"
    )
    .fetch_optional(executor)
    .await?;
    name.map(|name| AgentName::parse(&name).map_err(|_| StoreError::Corrupt("agents.name")))
        .transpose()
}

/// How many worker processes of `role` are running, in the whole project and in area `area_id`. Running is [`WorkerState::is_running`]: a `stopping` worker still has its process, so it holds its place under the limits until it exits.
pub async fn running_counts(
    executor: impl SqliteExecutor<'_>,
    role: Role,
    area_id: Option<i64>,
) -> Result<(u64, u64), StoreError> {
    let role = role.as_str();
    let row = sqlx::query!(
        r#"SELECT COUNT(*) AS "total!: i64",
                  COALESCE(SUM(area_id IS ?2), 0) AS "in_area!: i64"
           FROM worker_processes WHERE role = ?1 AND state NOT IN ('stopped', 'failed')"#,
        role,
        area_id
    )
    .fetch_one(executor)
    .await?;
    Ok((
        count(row.total, "worker_processes")?,
        count(row.in_area, "worker_processes")?,
    ))
}

/// Moves the row to `state`. `idle_since` follows an idle state and `stopped_at` a final one, as the table's checks require, and a running state ends the park and the goal stop.
pub async fn set_worker_state(
    tx: &mut WriteTx,
    id: i64,
    state: WorkerState,
    now: Timestamp,
) -> Result<(), StoreError> {
    let state = state.as_str();
    let now = now.as_millis();
    sqlx::query!(
        "UPDATE worker_processes
         SET state = ?2,
             idle_since = CASE WHEN ?2 = 'idle' THEN COALESCE(idle_since, ?3) ELSE NULL END,
             stopped_at = CASE WHEN ?2 IN ('stopped', 'failed') THEN ?3 ELSE NULL END,
             failed_reason = CASE WHEN ?2 = 'failed' THEN failed_reason ELSE NULL END,
             parked_by = CASE WHEN ?2 IN ('stopping', 'stopped', 'failed') THEN parked_by ELSE NULL END,
             parked_for = CASE WHEN ?2 IN ('stopping', 'stopped', 'failed') THEN parked_for ELSE NULL END,
             parked_at = CASE WHEN ?2 IN ('stopping', 'stopped', 'failed') THEN parked_at ELSE NULL END,
             parked_on_waits = CASE WHEN ?2 IN ('stopping', 'stopped', 'failed') THEN parked_on_waits ELSE 0 END,
             goal_stop_id = CASE WHEN ?2 IN ('stopping', 'stopped', 'failed') THEN goal_stop_id ELSE NULL END
         WHERE id = ?1",
        id,
        state,
        now
    )
    .execute(tx.conn())
    .await?;
    Ok(())
}

/// A turn began: a starting or idle worker is working. A stopping or ended worker keeps its state.
pub async fn mark_worker_working(tx: &mut WriteTx, id: i64) -> Result<bool, StoreError> {
    let result = sqlx::query!(
        "UPDATE worker_processes SET state = 'working', idle_since = NULL
         WHERE id = ? AND state IN ('starting', 'idle')",
        id
    )
    .execute(tx.conn())
    .await?;
    Ok(result.rows_affected() == 1)
}

/// Records that the row's current session read the role text of `fingerprint`.
pub async fn set_fold_fingerprint(
    tx: &mut WriteTx,
    id: i64,
    fingerprint: &str,
) -> Result<(), StoreError> {
    sqlx::query!(
        "UPDATE worker_processes SET fold_fingerprint = ? WHERE id = ?",
        fingerprint,
        id
    )
    .execute(tx.conn())
    .await?;
    Ok(())
}

pub async fn set_worker_pid(tx: &mut WriteTx, id: i64, pid: Option<u32>) -> Result<(), StoreError> {
    let pid = pid.map(i64::from);
    sqlx::query!("UPDATE worker_processes SET pid = ? WHERE id = ?", pid, id)
        .execute(tx.conn())
        .await?;
    Ok(())
}

/// Records that a human stopped the supervised main of row `id`, which must be stopping or ended: fold then starts it for no work of its own until a start of the row clears the mark.
pub async fn hold_worker(tx: &mut WriteTx, id: i64, now: Timestamp) -> Result<(), StoreError> {
    let now = now.as_millis();
    sqlx::query!(
        "UPDATE worker_processes SET held_at = ?2 WHERE id = ?1",
        id,
        now
    )
    .execute(tx.conn())
    .await?;
    Ok(())
}

/// Records that the agent `by_agent_id` parked the stopping or ended row `id` at `now` to wait for its go, for `wait_for`, and for the Done of `tasks` and the answer of `ask` when it names them. A later park replaces an earlier one with its waits. It runs inside the caller's write transaction; an unknown task or message is refused as `StoreError::Invalid`.
pub async fn park_worker(
    tx: &mut WriteTx,
    id: i64,
    by_agent_id: i64,
    wait_for: &str,
    tasks: &[TaskId],
    ask: Option<MessageId>,
    now: Timestamp,
) -> Result<(), StoreError> {
    let now = now.as_millis();
    let on_waits = !tasks.is_empty() || ask.is_some();
    sqlx::query!(
        "UPDATE worker_processes SET parked_by = ?2, parked_for = ?3, parked_at = ?4, parked_on_waits = ?5 WHERE id = ?1",
        id,
        by_agent_id,
        wait_for,
        now,
        on_waits
    )
    .execute(tx.conn())
    .await?;
    sqlx::query!(
        "DELETE FROM worker_park_waits WHERE worker_process_id = ?",
        id
    )
    .execute(tx.conn())
    .await?;
    for task in tasks {
        let number = task.to_db();
        let inserted = sqlx::query!(
            "INSERT INTO worker_park_waits (worker_process_id, task_id)
             SELECT ?1, id FROM tasks WHERE number = ?2",
            id,
            number
        )
        .execute(tx.conn())
        .await?;
        if inserted.rows_affected() == 0 {
            return Err(StoreError::Invalid("a park waits for an unknown task"));
        }
    }
    if let Some(ask) = ask {
        let number = ask.to_db();
        let inserted = sqlx::query!(
            "INSERT INTO worker_park_waits (worker_process_id, message_id)
             SELECT ?1, id FROM messages WHERE number = ?2",
            id,
            number
        )
        .execute(tx.conn())
        .await?;
        if inserted.rows_affected() == 0 {
            return Err(StoreError::Invalid("a park waits for an unknown message"));
        }
    }
    Ok(())
}

/// Deletes the waits of the parked row `id` inside the caller's write transaction, once fold told the parker that they are met; the park itself stays until the parker's go.
pub async fn clear_park_waits(tx: &mut WriteTx, id: i64) -> Result<(), StoreError> {
    sqlx::query!(
        "DELETE FROM worker_park_waits WHERE worker_process_id = ?",
        id
    )
    .execute(tx.conn())
    .await?;
    sqlx::query!(
        "UPDATE worker_processes SET parked_on_waits = 0 WHERE id = ?",
        id
    )
    .execute(tx.conn())
    .await?;
    Ok(())
}

/// Ends the park of row `id` with its waits inside the caller's write transaction, for a plain stop of a parked worker; the row keeps its state. Returns whether the row was parked.
pub async fn end_park(tx: &mut WriteTx, id: i64) -> Result<bool, StoreError> {
    clear_park_waits(tx, id).await?;
    let ended = sqlx::query!(
        "UPDATE worker_processes SET parked_by = NULL, parked_for = NULL, parked_at = NULL
         WHERE id = ? AND parked_at IS NOT NULL",
        id
    )
    .execute(tx.conn())
    .await?;
    Ok(ended.rows_affected() == 1)
}

/// A parked row whose waits are all met (see [`met_park_waits`]).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MetPark {
    /// The `worker_processes` row id.
    pub id: i64,
    /// The parked worker's agent.
    pub agent: AgentName,
    /// The agent whose go the worker waits for.
    pub by: AgentName,
    /// The waited tasks that are Done, in number order.
    pub done: Vec<TaskId>,
    /// The waited tasks that are archived without being Done, in number order.
    pub archived: Vec<TaskId>,
    /// The waited ask, which is no longer open.
    pub ask: Option<MessageId>,
}

/// The parked rows that named waits and whose every wait is met, in row order. A task wait is met when the task is Done or archived, and a deleted task's wait has gone with it, so a park whose last wait went that way is met with empty lists. An ask wait is met while the message is not in the `open_human_questions` view: answered or closed, and not reopened since. A row that a start or a resume left is not parked, so its waits are never met.
pub async fn met_park_waits(conn: &mut SqliteConnection) -> Result<Vec<MetPark>, StoreError> {
    let rows = sqlx::query!(
        r#"SELECT p.id AS "id!: i64", g.name AS "agent!: String", pa.name AS "by!: String"
           FROM worker_processes p
           JOIN agents g ON g.id = p.agent_id
           JOIN agents pa ON pa.id = p.parked_by
           WHERE p.parked_at IS NOT NULL AND p.parked_on_waits = 1
             AND NOT EXISTS (
                 SELECT 1 FROM worker_park_waits x
                 LEFT JOIN tasks t ON t.id = x.task_id
                 WHERE x.worker_process_id = p.id
                   AND ((x.task_id IS NOT NULL AND t.status <> 'done' AND t.archived_at IS NULL)
                        OR EXISTS (SELECT 1 FROM open_human_questions q WHERE q.id = x.message_id)))
           ORDER BY p.id"#
    )
    .fetch_all(&mut *conn)
    .await?;
    let mut met = Vec::with_capacity(rows.len());
    for row in rows {
        let mut park = MetPark {
            id: row.id,
            agent: AgentName::parse(&row.agent).map_err(|_| StoreError::Corrupt("agents.name"))?,
            by: AgentName::parse(&row.by).map_err(|_| StoreError::Corrupt("agents.name"))?,
            done: Vec::new(),
            archived: Vec::new(),
            ask: None,
        };
        for wait in sqlx::query!(
            r#"SELECT t.number AS "task?: i64", t.status = 'done' AS "done?: bool", m.number AS "message?: i64"
               FROM worker_park_waits x
               LEFT JOIN tasks t ON t.id = x.task_id
               LEFT JOIN messages m ON m.id = x.message_id
               WHERE x.worker_process_id = ?1
               ORDER BY t.number"#,
            row.id
        )
        .fetch_all(&mut *conn)
        .await?
        {
            if let Some(number) = wait.task {
                let task = TaskId::try_from_db(number).ok_or(StoreError::Corrupt("tasks.number"))?;
                if wait.done == Some(true) {
                    park.done.push(task);
                } else {
                    park.archived.push(task);
                }
            }
            if let Some(number) = wait.message {
                park.ask = Some(
                    MessageId::try_from_db(number).ok_or(StoreError::Corrupt("messages.number"))?,
                );
            }
        }
        met.push(park);
    }
    Ok(met)
}

/// The workers, by `workers.id`, whose agent's row is parked, each with whether the agent that parked it runs: its process runs, or it has an open session. Their claims hold their lease while it runs.
pub async fn parked_holders(
    executor: impl SqliteExecutor<'_>,
) -> Result<Vec<(i64, bool)>, StoreError> {
    let rows = sqlx::query!(
        r#"SELECT w.id AS "worker!: i64",
                  (EXISTS (SELECT 1 FROM worker_processes q
                           WHERE q.agent_id = p.parked_by AND q.state IN ('starting', 'working', 'idle', 'stopping'))
                   OR EXISTS (SELECT 1 FROM sessions s
                              WHERE s.agent_id = p.parked_by AND s.ended_at IS NULL)) AS "parker_runs!: bool"
           FROM worker_processes p JOIN workers w ON w.agent_id = p.agent_id
           WHERE p.parked_at IS NOT NULL
           ORDER BY w.id"#
    )
    .fetch_all(executor)
    .await?;
    Ok(rows
        .into_iter()
        .map(|row| (row.worker, row.parker_runs))
        .collect())
}

/// The workers, by `workers.id`, whose agent's row holds a turn that waits for the network, a usage limit or a working login, each with the row's state, which says whether the wait shows (see [`fold_core::turn_waits::shows_wait`]).
pub async fn turn_waiting_holders(
    executor: impl SqliteExecutor<'_>,
) -> Result<Vec<(i64, WorkerState)>, StoreError> {
    let rows = sqlx::query!(
        r#"SELECT w.id AS "worker!: i64", p.state
           FROM worker_processes p JOIN workers w ON w.agent_id = p.agent_id
           WHERE p.wait_reason IS NOT NULL
           ORDER BY w.id"#
    )
    .fetch_all(executor)
    .await?;
    rows.into_iter()
        .map(|row| {
            let state = WorkerState::parse(&row.state)
                .ok_or(StoreError::Corrupt("worker_processes.state"))?;
            Ok((row.worker, state))
        })
        .collect()
}

/// Whether a human stopped row `id` and nothing started it since.
pub async fn worker_held<'e>(db: impl SqliteExecutor<'e>, id: i64) -> Result<bool, StoreError> {
    let held = sqlx::query_scalar!(
        r#"SELECT held_at IS NOT NULL AS "held!: bool" FROM worker_processes WHERE id = ?"#,
        id
    )
    .fetch_optional(db)
    .await?;
    Ok(held.unwrap_or(false))
}

/// Forgets the pid of the row's ended process `pid`. A row that records another pid keeps it: a new start of the row can run while the process it let go of is still ending.
pub async fn clear_worker_pid(tx: &mut WriteTx, id: i64, pid: u32) -> Result<(), StoreError> {
    let pid = i64::from(pid);
    sqlx::query!(
        "UPDATE worker_processes SET pid = NULL WHERE id = ?1 AND pid = ?2",
        id,
        pid
    )
    .execute(tx.conn())
    .await?;
    Ok(())
}

/// The model Claude Code reports, which can resolve an alias, and the context size of its newest request. It never changes `requested_model`.
pub async fn set_worker_context(
    tx: &mut WriteTx,
    id: i64,
    model: Option<&str>,
    context_tokens: Option<u64>,
) -> Result<(), StoreError> {
    let context = context_tokens.map(db_count);
    sqlx::query!(
        "UPDATE worker_processes SET model = COALESCE(?2, model), context_tokens = COALESCE(?3, context_tokens)
         WHERE id = ?1",
        id,
        model,
        context
    )
    .execute(tx.conn())
    .await?;
    Ok(())
}

/// Sets the model that the latest `start_worker` call asked for, or clears it with `None`, so the worker follows the task, area, role and default model.
pub async fn set_requested_model(
    tx: &mut WriteTx,
    id: i64,
    requested_model: Option<&str>,
) -> Result<(), StoreError> {
    sqlx::query!(
        "UPDATE worker_processes SET requested_model = ?2 WHERE id = ?1",
        id,
        requested_model
    )
    .execute(tx.conn())
    .await?;
    Ok(())
}

/// Forgets a model name that Claude Code made up, such as `<synthetic>`, which no start asked for; a real name stays.
pub async fn forget_made_up_model(tx: &mut WriteTx, id: i64) -> Result<(), StoreError> {
    sqlx::query!(
        "UPDATE worker_processes SET model = NULL WHERE id = ? AND model LIKE '<%'",
        id
    )
    .execute(tx.conn())
    .await?;
    Ok(())
}

/// Counts one finished turn, except one that [`TurnTotals::waited`], appends its `worker_turns` row with the cost [`fold_core::cost::session_turn`] finds in the reported total, adds that cost to the row and makes the worker idle.
pub async fn record_turn(
    tx: &mut WriteTx,
    id: i64,
    totals: TurnTotals,
    now: Timestamp,
) -> Result<(), StoreError> {
    settle_turn(tx, id, totals, now, false).await
}

/// A detached process can settle a paid request after a pause. Its caller
/// verifies the launch in this transaction. Keep the receipt and advance the
/// session baseline without touching the worker's state, waits or turn counts.
pub async fn record_interruption(
    tx: &mut WriteTx,
    id: i64,
    totals: TurnTotals,
    now: Timestamp,
) -> Result<(), StoreError> {
    settle_turn(tx, id, totals, now, true).await
}

async fn settle_turn(
    tx: &mut WriteTx,
    id: i64,
    totals: TurnTotals,
    now: Timestamp,
    interrupted: bool,
) -> Result<(), StoreError> {
    let before = sqlx::query!(
        r#"SELECT cost_micro_usd AS "cost!: i64", session_cost_micro_usd AS "session!: i64"
           FROM worker_processes WHERE id = ?"#,
        id
    )
    .fetch_optional(tx.conn())
    .await?;
    let Some(before) = before else {
        return Ok(());
    };
    let previous = count::<u64>(before.session, "worker_processes.session_cost_micro_usd")?;
    let (added, session) = match totals.baseline_micro_usd {
        // Native totals are monotonic within the authenticated session. Neither
        // a missed report nor a late settlement can belong to the next turn.
        Some(observed) => {
            let baseline = observed.max(previous);
            let session = totals.reported_micro_usd.max(baseline);
            (session - baseline, session)
        }
        None => fold_core::cost::session_turn(totals.reported_micro_usd, previous),
    };
    super::turns::insert_turn(tx, id, added, &totals, now, interrupted).await?;
    let cost = db_count(
        count::<u64>(before.cost, "worker_processes.cost_micro_usd")?.saturating_add(added),
    );
    let session = db_count(session);
    if interrupted {
        sqlx::query!(
            "UPDATE worker_processes SET cost_micro_usd = ?, session_cost_micro_usd = ? WHERE id = ?",
            cost,
            session,
            id
        )
        .execute(tx.conn())
        .await?;
        return Ok(());
    }
    let read = db_count(totals.cache_read_tokens);
    let write = db_count(totals.cache_write_tokens);
    let counted = i64::from(!totals.waited);
    let now = now.as_millis();
    sqlx::query!(
        "UPDATE worker_processes
         SET turns = turns + ?7, cost_micro_usd = ?2, session_cost_micro_usd = ?3,
             cache_read_tokens = cache_read_tokens + ?4, cache_write_tokens = cache_write_tokens + ?5,
             state = CASE WHEN state IN ('starting', 'working') THEN 'idle' ELSE state END,
             idle_since = CASE WHEN state IN ('starting', 'working') THEN ?6 ELSE idle_since END
         WHERE id = ?1",
        id,
        cost,
        session,
        read,
        write,
        now,
        counted
    )
    .execute(tx.conn())
    .await?;
    Ok(())
}

/// Records a turn that ended in Claude Code's `error`: it becomes the row's last error, and the count of failed turns in a row grows by one, or starts again at 0 for a turn that `reached_model`. A turn that `stop` names, such as one at a spend limit, keeps its stop on the row and is no turn that cannot reach the model, so the count starts again at 0. A row that is stopping or has ended is left as it is, because the interrupt of a stop ends its turn in an error too. Returns the new count, or `None` for a row left as it was.
pub async fn record_turn_error(
    tx: &mut WriteTx,
    id: i64,
    error: &str,
    reached_model: bool,
    stop: Option<TurnStop>,
    now: Timestamp,
) -> Result<Option<u64>, StoreError> {
    let now = now.as_millis();
    let stop = stop.map(TurnStop::as_str);
    let turns = sqlx::query_scalar!(
        r#"UPDATE worker_processes
           SET last_error = ?2, last_error_at = ?3, stop_reason = ?5,
               failed_turns = CASE WHEN ?4 OR ?5 IS NOT NULL THEN 0 ELSE failed_turns + 1 END
           WHERE id = ?1 AND state IN ('starting', 'working', 'idle')
           RETURNING failed_turns AS "failed_turns!: i64""#,
        id,
        error,
        now,
        reached_model,
        stop
    )
    .fetch_optional(tx.conn())
    .await?;
    turns
        .map(|turns| count(turns, "worker_processes.failed_turns"))
        .transpose()
}

/// Records a turn that ended in Claude Code's `error` for the cause outside the worker that `wait` names: the error becomes the row's last error, without counting as a failed turn, and the row holds the wait. A wait ends the row's run of failed turns, so a worker that waits is never one that cannot reach the model. A wait for the same cause keeps its start and counts one more try; any other starts again. A login wait names `account`, the account the process ran with, as the newest refused one. A row that is stopping or has ended is left as it is. Returns whether the wait is new, or `None` for a row left as it was.
pub async fn record_turn_wait(
    tx: &mut WriteTx,
    id: i64,
    error: &str,
    wait: &TurnWait,
    account: &AccountName,
    now: Timestamp,
) -> Result<Option<bool>, StoreError> {
    let now = now.as_millis();
    let group = wait.group();
    let reason = group.reason.as_str();
    let limit = group.limit.map(LimitKind::as_str);
    let (reset, resets_at) = match wait {
        TurnWait::Network | TurnWait::Login => (None, None),
        TurnWait::UsageLimit {
            reset, resets_at, ..
        } => (reset.as_deref(), resets_at.map(Timestamp::as_millis)),
    };
    let account = matches!(wait, TurnWait::Login).then(|| account.as_str());
    let tries = sqlx::query_scalar!(
        r#"UPDATE worker_processes
           SET last_error = ?2, last_error_at = ?3, failed_turns = 0, stop_reason = NULL,
               wait_tries = CASE WHEN wait_reason IS ?4 AND wait_limit IS ?5 THEN wait_tries + 1 ELSE 0 END,
               wait_since = CASE WHEN wait_reason IS ?4 AND wait_limit IS ?5 THEN wait_since ELSE ?3 END,
               wait_reason = ?4, wait_limit = ?5, wait_tried_at = ?3, wait_reset = ?6, wait_resets_at = ?7,
               wait_account = ?8,
               wait_route_id = CASE WHEN ?4 IN ('login', 'usage_limit') THEN (
                   SELECT max(r.id) FROM worker_session_routes r
                   WHERE r.worker_process_id = ?1 AND r.session_id = worker_processes.session_id
               ) END
           WHERE id = ?1 AND state IN ('starting', 'working', 'idle')
           RETURNING wait_tries AS "wait_tries!: i64""#,
        id,
        error,
        now,
        reason,
        limit,
        reset,
        resets_at,
        account
    )
    .fetch_optional(tx.conn())
    .await?;
    Ok(tries.map(|tries| tries == 0))
}

/// Puts the row in a login wait for `account` that no launch met: fold kept the row from a login that the host drains or disabled, so no route is the launch that failed, and a later launch's own refusal takes the wait over. Returns whether the wait is new, `None` for a row that is not starting, working or idle.
pub async fn record_login_hold(
    tx: &mut WriteTx,
    id: i64,
    error: &str,
    account: &AccountName,
    now: Timestamp,
) -> Result<Option<bool>, StoreError> {
    let now = now.as_millis();
    let account = account.as_str();
    let tries = sqlx::query_scalar!(
        r#"UPDATE worker_processes
           SET last_error = ?2, last_error_at = ?3, failed_turns = 0,
               wait_tries = CASE WHEN wait_reason IS 'login' THEN wait_tries + 1 ELSE 0 END,
               wait_since = CASE WHEN wait_reason IS 'login' THEN wait_since ELSE ?3 END,
               wait_reason = 'login', wait_limit = NULL, wait_tried_at = ?3, wait_reset = NULL,
               wait_resets_at = NULL, wait_account = ?4, wait_route_id = NULL
           WHERE id = ?1 AND state IN ('starting', 'working', 'idle')
           RETURNING wait_tries AS "wait_tries!: i64""#,
        id,
        error,
        now,
        account
    )
    .fetch_optional(tx.conn())
    .await?;
    Ok(tries.map(|tries| tries == 0))
}

/// Records that a turn on `account` found its login refused at `now`, the newest refusal of that account.
pub async fn record_refused_login(
    tx: &mut WriteTx,
    account: &AccountName,
    now: Timestamp,
) -> Result<(), StoreError> {
    let account = account.as_str();
    let now = now.as_millis();
    sqlx::query!(
        "INSERT INTO refused_logins (account, refused_at) VALUES (?1, ?2)
         ON CONFLICT (account) DO UPDATE SET refused_at = max(refused_at, excluded.refused_at)",
        account,
        now
    )
    .execute(tx.conn())
    .await?;
    Ok(())
}

/// Forgets the refusals of `account`, whose login a turn showed to work: only Claude Code's own login, which has no token whose date tells a new login from the refused one.
pub async fn clear_refused_login(
    tx: &mut WriteTx,
    account: &AccountName,
) -> Result<(), StoreError> {
    let account = account.as_str();
    sqlx::query!("DELETE FROM refused_logins WHERE account = ?", account)
        .execute(tx.conn())
        .await?;
    Ok(())
}

/// Every account with a refused login and its newest refusal, by name.
pub async fn refused_logins(
    executor: impl SqliteExecutor<'_>,
) -> Result<Vec<(AccountName, Timestamp)>, StoreError> {
    sqlx::query!(
        r#"SELECT account AS "account!: String", refused_at AS "refused_at!: i64" FROM refused_logins ORDER BY account"#
    )
    .fetch_all(executor)
    .await?
    .into_iter()
    .map(|row| {
        Ok((
            AccountName::parse(&row.account)
                .map_err(|_| StoreError::Corrupt("refused_logins.account"))?,
            time(row.refused_at, "refused_logins.refused_at")?,
        ))
    })
    .collect()
}

/// Ends the row's wait, because a turn ended for another reason. Returns the group it waited in, or `None` when it waited for nothing.
pub async fn clear_turn_wait(tx: &mut WriteTx, id: i64) -> Result<Option<WaitGroup>, StoreError> {
    let held = sqlx::query!(
        "SELECT wait_reason, wait_limit FROM worker_processes WHERE id = ? AND wait_reason IS NOT NULL",
        id
    )
    .fetch_optional(tx.conn())
    .await?;
    let Some(held) = held else {
        return Ok(None);
    };
    let reason = held
        .wait_reason
        .as_deref()
        .and_then(WaitReason::parse)
        .ok_or(StoreError::Corrupt("worker_processes.wait_reason"))?;
    let limit = held
        .wait_limit
        .as_deref()
        .map(|limit| {
            LimitKind::parse(limit).ok_or(StoreError::Corrupt("worker_processes.wait_limit"))
        })
        .transpose()?;
    sqlx::query!(
        "UPDATE worker_processes
         SET wait_reason = NULL, wait_limit = NULL, wait_since = NULL, wait_tried_at = NULL, wait_tries = 0,
             wait_reset = NULL, wait_resets_at = NULL, wait_account = NULL, wait_route_id = NULL
         WHERE id = ?",
        id
    )
    .execute(tx.conn())
    .await?;
    Ok(Some(WaitGroup { reason, limit }))
}

/// A turn ended without an error, so the worker reaches the model: the last error goes and the count of failed turns starts again.
pub async fn clear_turn_error(tx: &mut WriteTx, id: i64) -> Result<(), StoreError> {
    sqlx::query!(
        "UPDATE worker_processes SET last_error = NULL, last_error_at = NULL, failed_turns = 0,
             stop_reason = NULL
         WHERE id = ?",
        id
    )
    .execute(tx.conn())
    .await?;
    Ok(())
}

/// Ends the row's stop at a spend limit or a full context, for a restart a person or a lead asked for: the new session's first turn runs, and the notices that waited for the stop reach it. A turn that stops again records its stop again.
pub async fn clear_turn_stop(tx: &mut WriteTx, id: i64) -> Result<(), StoreError> {
    sqlx::query!(
        "UPDATE worker_processes SET stop_reason = NULL WHERE id = ?",
        id
    )
    .execute(tx.conn())
    .await?;
    Ok(())
}

/// Puts `stop` back on the row `id` in its session `session`, after a person's continue ended the stop and then could not run the worker's turn, so the stop, its Needs you item and the messages that wait for it stay until the person tries again. A row that left the session, starts or runs a turn, or holds a stop again is left as it is. Returns whether it put the stop back.
pub async fn restore_turn_stop(
    tx: &mut WriteTx,
    id: i64,
    session: &str,
    stop: TurnStop,
) -> Result<bool, StoreError> {
    let stop = stop.as_str();
    let restored = sqlx::query!(
        "UPDATE worker_processes SET stop_reason = ?3
         WHERE id = ?1 AND session_id = ?2 AND stop_reason IS NULL
           AND state IN ('idle', 'stopped', 'failed')",
        id,
        session,
        stop
    )
    .execute(tx.conn())
    .await?;
    Ok(restored.rows_affected() == 1)
}

/// Makes `error`, the stderr of a process that exited with an error, the row's last error.
pub async fn set_exit_error(
    tx: &mut WriteTx,
    id: i64,
    error: &str,
    now: Timestamp,
) -> Result<(), StoreError> {
    let now = now.as_millis();
    sqlx::query!(
        "UPDATE worker_processes SET last_error = ?2, last_error_at = ?3, stop_reason = NULL
         WHERE id = ?1",
        id,
        error,
        now
    )
    .execute(tx.conn())
    .await?;
    Ok(())
}

/// How a worker's process ended: `stopped`, or `failed` for a reason such as `exited`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ProcessEnd<'a> {
    Stopped,
    Failed(&'a str),
}

/// Ends the process of the row as `end` says, with its exit code.
pub async fn record_exit(
    tx: &mut WriteTx,
    id: i64,
    end: ProcessEnd<'_>,
    exit_code: Option<i32>,
    now: Timestamp,
) -> Result<(), StoreError> {
    let (state, reason) = match end {
        ProcessEnd::Stopped => (WorkerState::Stopped.as_str(), None),
        ProcessEnd::Failed(reason) => (WorkerState::Failed.as_str(), Some(reason)),
    };
    let now = now.as_millis();
    sqlx::query!(
        "UPDATE worker_processes SET state = ?2, stopped_at = ?3, idle_since = NULL, pid = NULL, exit_code = ?4,
             failed_reason = ?5
         WHERE id = ?1",
        id,
        state,
        now,
        exit_code,
        reason
    )
    .execute(tx.conn())
    .await?;
    Ok(())
}

/// Starts the row again for a new process of the same session.
pub async fn restart_worker_process(
    tx: &mut WriteTx,
    id: i64,
    now: Timestamp,
) -> Result<(), StoreError> {
    let now = now.as_millis();
    sqlx::query!(
        "UPDATE worker_processes
         SET state = 'starting', started_at = ?2, stopped_at = NULL, idle_since = NULL, pid = NULL, exit_code = NULL,
             failed_reason = NULL, held_at = NULL, goal_stop_id = NULL, parked_by = NULL, parked_for = NULL, parked_at = NULL,
             parked_on_waits = 0
         WHERE id = ?1",
        id,
        now
    )
    .execute(tx.conn())
    .await?;
    Ok(())
}

/// Records on the failed row `id` that its Claude Code session is gone, as the failure reason `reason`, so a message to it goes on to a lead without another `--resume`. The next start of the row clears it.
pub async fn mark_session_lost(tx: &mut WriteTx, id: i64, reason: &str) -> Result<(), StoreError> {
    sqlx::query!(
        "UPDATE worker_processes SET failed_reason = ?2 WHERE id = ?1 AND state = 'failed'",
        id,
        reason
    )
    .execute(tx.conn())
    .await?;
    Ok(())
}

/// A running worker process bound to a task or proposal: its row id and its agent.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct BoundWorker {
    pub id: i64,
    pub agent: AgentName,
}

/// The running task workers bound to `task`. A `stopping` task worker is left out with the ended ones: it takes no more work, so nothing waits for it.
pub async fn task_workers_of_task(
    executor: impl SqliteExecutor<'_>,
    task: TaskId,
) -> Result<Vec<BoundWorker>, StoreError> {
    let number = task.to_db();
    let rows = sqlx::query!(
        r#"SELECT w.id AS "id!: i64", g.name FROM worker_tasks b
           JOIN tasks t ON t.id = b.task_id
           JOIN worker_processes w ON w.id = b.worker_process_id
           JOIN agents g ON g.id = w.agent_id
           WHERE t.number = ? AND w.state NOT IN ('stopped', 'failed', 'stopping')
           ORDER BY w.id"#,
        number
    )
    .fetch_all(executor)
    .await?;
    rows.into_iter()
        .map(|row| {
            Ok(BoundWorker {
                id: row.id,
                agent: AgentName::parse(&row.name)
                    .map_err(|_| StoreError::Corrupt("agents.name"))?,
            })
        })
        .collect()
}

/// The running reviewers bound to `proposal`. A `stopping` reviewer is left out with the ended ones: it takes no more work, so nothing waits for it.
pub async fn reviewers_of_proposal(
    executor: impl SqliteExecutor<'_>,
    proposal: ProposalId,
) -> Result<Vec<BoundWorker>, StoreError> {
    let number = proposal.to_db();
    let rows = sqlx::query!(
        r#"SELECT w.id AS "id!: i64", g.name FROM worker_proposals b
           JOIN proposals p ON p.id = b.proposal_id
           JOIN worker_processes w ON w.id = b.worker_process_id
           JOIN agents g ON g.id = w.agent_id
           WHERE p.number = ? AND w.state NOT IN ('stopped', 'failed', 'stopping')
           ORDER BY w.id"#,
        number
    )
    .fetch_all(executor)
    .await?;
    rows.into_iter()
        .map(|row| {
            Ok(BoundWorker {
                id: row.id,
                agent: AgentName::parse(&row.name)
                    .map_err(|_| StoreError::Corrupt("agents.name"))?,
            })
        })
        .collect()
}

/// How many bound tasks of each worker in `worker_process_ids` still wait for its work; every id has an entry. A Backlog task waits for its prerequisites, not for the worker, so it is left out, read from the stored status cache: a worker whose other bound task waits for the one it proposed gives up its place. A task is finished when it is Done, when it is archived, when it has an integrated proposal (a proposal can integrate before fold looks), when it is a task without a proposal whose report waits for a lead check, or when it has an open proposal whose integration checks did not fail and whose latest verdict on its newest version is not `request_changes`, read with the rule `reviews::get_proposal` uses. A requested change or failed integration checks therefore keep the task worker bound until it sends the next version; a conflict alone does not, because the approving reviewer, the review lead or the main agent fixes it, never the author, as for [`owed_starts`].
pub async fn tasks_awaiting_proposal(
    executor: impl SqliteExecutor<'_>,
    worker_process_ids: &[i64],
) -> Result<HashMap<i64, u64>, StoreError> {
    let ids = id_list(worker_process_ids);
    let rows = sqlx::query!(
        r#"SELECT b.worker_process_id AS "worker!: i64", COUNT(*) AS "count!: i64"
           FROM worker_tasks b JOIN tasks t ON t.id = b.task_id
           WHERE b.worker_process_id IN (SELECT value FROM json_each(?1)) AND t.status NOT IN ('done', 'backlog') AND t.archived_at IS NULL
             AND NOT EXISTS (SELECT 1 FROM proposals p WHERE p.task_id = b.task_id AND p.state = 'integrated')
             AND NOT EXISTS (SELECT 1 FROM task_reports r WHERE r.task_id = b.task_id AND r.resolution IS NULL)
             AND NOT EXISTS (
                 SELECT 1 FROM proposals p
                 WHERE p.task_id = b.task_id AND p.state = 'open' AND NOT p.checks_failed
                   AND COALESCE((
                       SELECT pv.verdict FROM proposal_verdicts pv WHERE pv.proposal_id = p.id
                   ), '') <> 'request_changes'
             )
           GROUP BY b.worker_process_id"#,
        ids
    )
    .fetch_all(executor)
    .await?;
    counts_by_worker(
        worker_process_ids,
        rows.into_iter().map(|row| (row.worker, row.count)),
        "worker_tasks",
    )
}

/// How many unreleased claims, of either kind, the workers of each worker process's agent in `worker_process_ids` hold; every id has an entry.
pub async fn claims_held(
    executor: impl SqliteExecutor<'_>,
    worker_process_ids: &[i64],
) -> Result<HashMap<i64, u64>, StoreError> {
    let ids = id_list(worker_process_ids);
    let rows = sqlx::query!(
        r#"SELECT w.id AS "worker!: i64", COUNT(*) AS "count!: i64"
           FROM worker_processes w
           JOIN workers k ON k.agent_id = w.agent_id
           JOIN claims c ON c.worker_id = k.id AND c.released_at IS NULL
           WHERE w.id IN (SELECT value FROM json_each(?1))
           GROUP BY w.id"#,
        ids
    )
    .fetch_all(executor)
    .await?;
    counts_by_worker(
        worker_process_ids,
        rows.into_iter().map(|row| (row.worker, row.count)),
        "claims",
    )
}

/// The newest version of an open proposal that waits on its author, a task worker, for a change that task worker has not been started for since.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PendingResume {
    pub agent: AgentName,
    pub proposal: ProposalId,
    pub version: u32,
    /// The latest verdict on the version requests changes, given after the task worker last started.
    pub changes: bool,
    /// The integration checks of the version failed after the task worker last started.
    pub checks: bool,
}

/// The requested changes and failed integration checks that no start of their author has served, for task workers in one of `states`: each start moves the row's `started_at`, so a change recorded later than `started_at` is still owed. A resume that the worker limits refused leaves the row as it was, so it stays here until a start succeeds. For a running task worker it is the change its current process has been running beside.
pub async fn pending_resumes(
    executor: impl SqliteExecutor<'_>,
    states: &[WorkerState],
) -> Result<Vec<PendingResume>, StoreError> {
    let states = serde_json::Value::from(
        states
            .iter()
            .map(|state| state.as_str())
            .collect::<Vec<_>>(),
    )
    .to_string();
    let rows = sqlx::query!(
        r#"WITH owed AS (
               SELECT w.id AS worker, g.name AS agent, p.number AS proposal, v.version AS version,
                      COALESCE((
                          SELECT pv.verdict FROM proposal_verdicts pv WHERE pv.proposal_id = p.id
                      ), '') = 'request_changes'
                      AND EXISTS (
                          SELECT 1 FROM reviews r
                          WHERE r.version_id = v.id AND r.verdict = 'request_changes' AND r.created_at > w.started_at
                      ) AS changes,
                      p.checks_failed AND EXISTS (
                          SELECT 1 FROM check_runs r
                          WHERE r.version_id = v.id AND r.stage = 'integration' AND r.state = 'failed'
                            AND r.finished_at > w.started_at
                      ) AS checks
               FROM worker_processes w
               JOIN agents g ON g.id = w.agent_id
               JOIN worker_tasks b ON b.worker_process_id = w.id
               JOIN proposals p ON p.task_id = b.task_id AND p.state = 'open'
               JOIN workers k ON k.id = p.author_worker_id AND k.agent_id = w.agent_id
               JOIN proposal_versions v ON v.proposal_id = p.id
               WHERE w.role = 'task_worker' AND w.state IN (SELECT value FROM json_each(?1))
                 AND v.version = (SELECT MAX(x.version) FROM proposal_versions x WHERE x.proposal_id = p.id)
           )
           SELECT agent AS "agent!: String", proposal AS "proposal!: i64", version AS "version!: i64",
                  changes AS "changes!: bool", checks AS "checks!: bool"
           FROM owed WHERE changes OR checks
           ORDER BY worker, proposal"#,
        states
    )
    .fetch_all(executor)
    .await?;
    rows.into_iter()
        .map(|row| {
            Ok(PendingResume {
                agent: AgentName::parse(&row.agent)
                    .map_err(|_| StoreError::Corrupt("agents.name"))?,
                proposal: ProposalId::try_from_db(row.proposal)
                    .ok_or(StoreError::Corrupt("proposals.number"))?,
                version: count(row.version, "proposal_versions.version")?,
                changes: row.changes,
                checks: row.checks,
            })
        })
        .collect()
}

/// The newest version of an open proposal that waits on a reviewer: the reviewer is bound to the proposal and its agent still holds the unreleased review claim, the version has no verdict, and the version came, or a human sent it for review again, after the reviewer last started.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct OwedReview {
    pub agent: AgentName,
    pub proposal: ProposalId,
    pub version: u32,
}

/// The reviews owed to the reviewers whose row is in one of `states`, by reviewer and proposal; the caller chooses the states, such as stopped and failed for the reviewers a resume serves, or the row's own state for a start that reads it inside its transaction. Each start moves the row's `started_at`, so a version that a resumed reviewer did not review before it stopped again is not owed a second time; a resume that the worker limits or a pause refused leaves the row as it was, so the review stays owed until a start succeeds. With `proposal`, only that proposal, whose new version an event just announced, whatever the times: the event itself says the version came after the reviewer's verdict.
pub async fn reviews_owed_to_reviewers(
    executor: impl SqliteExecutor<'_>,
    states: &[WorkerState],
    proposal: Option<ProposalId>,
) -> Result<Vec<OwedReview>, StoreError> {
    let states = serde_json::Value::from(
        states
            .iter()
            .map(|state| state.as_str())
            .collect::<Vec<_>>(),
    )
    .to_string();
    let number = proposal.map(ProposalId::to_db);
    let rows = sqlx::query!(
        r#"SELECT g.name AS "agent!: String", p.number AS "proposal!: i64", v.version AS "version!: i64"
           FROM worker_processes w
           JOIN agents g ON g.id = w.agent_id
           JOIN worker_proposals b ON b.worker_process_id = w.id
           JOIN proposals p ON p.id = b.proposal_id AND p.state = 'open'
           JOIN proposal_versions v ON v.proposal_id = p.id
           JOIN claims c ON c.proposal_id = p.id AND c.kind = 'review' AND c.released_at IS NULL
           JOIN workers k ON k.id = c.worker_id AND k.agent_id = w.agent_id
           WHERE w.role = 'reviewer' AND w.state IN (SELECT value FROM json_each(?2))
             AND v.version = (SELECT MAX(x.version) FROM proposal_versions x WHERE x.proposal_id = p.id)
             AND (SELECT pv.verdict FROM proposal_verdicts pv WHERE pv.proposal_id = p.id) IS NULL
             AND CASE WHEN ?1 IS NULL
                      THEN v.created_at > w.started_at
                           OR EXISTS (SELECT 1 FROM review_again_requests q
                                      WHERE q.version_id = v.id AND q.created_at > w.started_at)
                      ELSE p.number = ?1 END
           ORDER BY w.id, p.number"#,
        number,
        states
    )
    .fetch_all(executor)
    .await?;
    rows.into_iter()
        .map(|row| {
            Ok(OwedReview {
                agent: AgentName::parse(&row.agent)
                    .map_err(|_| StoreError::Corrupt("agents.name"))?,
                proposal: ProposalId::try_from_db(row.proposal)
                    .ok_or(StoreError::Corrupt("proposals.number"))?,
                version: count(row.version, "proposal_versions.version")?,
            })
        })
        .collect()
}

/// A resume that fold owes a stopped or failed task worker or reviewer, with the role it starts as.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct OwedStart {
    pub role: Role,
    pub resume: fold_core::roles::OwedResume,
}

/// Every resume that fold owes a stopped or failed task worker or reviewer, one per worker, oldest first: for the author the requested changes and failed integration checks of [`pending_resumes`], never a conflict, which the approving reviewer, the review lead or the main agent fixes; the send-backs of `reports::owed_send_backs`, the failed proposal checks of `checks::owed_gate_runs`, the reviews of [`reviews_owed_to_reviewers`] for stopped and failed reviewers and the conflicts, or lane failures of integration checks, of an open proposal whose newest version the reviewer approved and whose review claim it holds, while the latest verdict does not request changes and the reviewer's session is not gone, each dated by the time its work came after the worker last started. A worker owed several is dated by its oldest. Each comes with the running workers of its role in its area, so the limits can say whether it can take a place.
pub async fn owed_starts(executor: impl SqliteExecutor<'_>) -> Result<Vec<OwedStart>, StoreError> {
    let rows = sqlx::query!(
        r#"WITH latest AS (
               SELECT p.id AS proposal_id, v.id AS version_id, v.created_at AS created_at
               FROM proposals p JOIN proposal_versions v ON v.proposal_id = p.id
               WHERE p.state = 'open'
                 AND v.version = (SELECT MAX(x.version) FROM proposal_versions x WHERE x.proposal_id = p.id)
           ),
           authored AS (
               SELECT w.id AS worker, w.started_at AS started_at, p.id AS proposal_id, p.number AS proposal,
                      t.number AS task, l.version_id AS version_id,
                      p.checks_failed AS checks_failed,
                      COALESCE((SELECT pv.verdict FROM proposal_verdicts pv WHERE pv.proposal_id = p.id), '') AS verdict
               FROM worker_processes w
               JOIN worker_tasks b ON b.worker_process_id = w.id
               JOIN proposals p ON p.task_id = b.task_id AND p.state = 'open'
               JOIN tasks t ON t.id = p.task_id
               JOIN workers k ON k.id = p.author_worker_id AND k.agent_id = w.agent_id
               JOIN latest l ON l.proposal_id = p.id
               WHERE w.role = 'task_worker' AND w.state IN ('stopped', 'failed')
           ),
           items(worker, since, task, proposal) AS (
               SELECT a.worker,
                      (SELECT MIN(r.created_at) FROM reviews r
                       WHERE r.version_id = a.version_id AND r.verdict = 'request_changes' AND r.created_at > a.started_at),
                      a.task, a.proposal
               FROM authored a WHERE a.verdict = 'request_changes'
               UNION ALL
               SELECT a.worker,
                      (SELECT MIN(r.finished_at) FROM check_runs r
                       WHERE r.version_id = a.version_id AND r.stage = 'integration' AND r.state = 'failed'
                         AND r.finished_at > a.started_at),
                      a.task, a.proposal
               FROM authored a WHERE a.checks_failed
               UNION ALL
               SELECT w.id, r.resolved_at, t.number, NULL
               FROM task_reports r
               JOIN tasks t ON t.id = r.task_id
               JOIN workers k ON k.id = r.worker_id
               JOIN worker_processes w ON w.agent_id = k.agent_id
               WHERE r.resolution = 'sent_back' AND r.resolved_at > w.started_at
                 AND w.role = 'task_worker' AND w.state IN ('stopped', 'failed')
                 AND t.archived_at IS NULL
                 AND r.id = (SELECT MAX(x.id) FROM task_reports x WHERE x.task_id = r.task_id)
               UNION ALL
               SELECT w.id, c.finished_at, t.number, NULL
               FROM check_runs c
               JOIN tasks t ON t.id = c.task_id
               JOIN workers k ON k.id = c.worker_id
               JOIN worker_processes w ON w.agent_id = k.agent_id
               WHERE c.stage = 'proposal' AND c.purpose IN ('create_proposal', 'update_proposal')
                 AND c.state IN ('failed', 'stopped') AND c.finished_at > w.started_at
                 AND w.role = 'task_worker' AND w.state IN ('stopped', 'failed')
                 AND c.id = (
                     SELECT MAX(x.id) FROM check_runs x
                     WHERE x.workspace_id = c.workspace_id AND x.state <> 'running'
                 )
               UNION ALL
               SELECT w.id,
                      CASE WHEN l.created_at > w.started_at THEN l.created_at
                           ELSE (SELECT MIN(q.created_at) FROM review_again_requests q
                                 WHERE q.version_id = l.version_id AND q.created_at > w.started_at) END,
                      t.number, p.number
               FROM worker_processes w
               JOIN worker_proposals b ON b.worker_process_id = w.id
               JOIN proposals p ON p.id = b.proposal_id AND p.state = 'open'
               JOIN tasks t ON t.id = p.task_id
               JOIN latest l ON l.proposal_id = p.id
               JOIN claims c ON c.proposal_id = p.id AND c.kind = 'review' AND c.released_at IS NULL
               JOIN workers k ON k.id = c.worker_id AND k.agent_id = w.agent_id
               WHERE w.role = 'reviewer' AND w.state IN ('stopped', 'failed')
                 AND (SELECT pv.verdict FROM proposal_verdicts pv WHERE pv.proposal_id = p.id) IS NULL
               UNION ALL
               SELECT w.id,
                      COALESCE(
                          (SELECT MIN(i.created_at) FROM integrations i
                           WHERE i.version_id = l.version_id AND i.result = 'conflicted' AND i.created_at > w.started_at),
                          (SELECT MIN(r.finished_at) FROM check_runs r
                           WHERE r.version_id = l.version_id AND r.stage = 'integration' AND r.state = 'failed'
                             AND r.finished_at > w.started_at)),
                      t.number, p.number
               FROM worker_processes w
               JOIN worker_proposals b ON b.worker_process_id = w.id
               JOIN proposals p ON p.id = b.proposal_id AND p.state = 'open' AND p.conflicted
               JOIN tasks t ON t.id = p.task_id
               JOIN latest l ON l.proposal_id = p.id
               JOIN claims c ON c.proposal_id = p.id AND c.kind = 'review' AND c.released_at IS NULL
               JOIN workers k ON k.id = c.worker_id AND k.agent_id = w.agent_id
               WHERE w.role = 'reviewer' AND w.state IN ('stopped', 'failed')
                 AND w.failed_reason IS NOT 'session_lost'
                 AND EXISTS (SELECT 1 FROM reviews r JOIN workers rw ON rw.id = r.reviewer_worker_id
                             WHERE r.version_id = l.version_id AND r.verdict = 'approve'
                               AND rw.agent_id = w.agent_id)
                 AND COALESCE((SELECT pv.verdict FROM proposal_verdicts pv WHERE pv.proposal_id = p.id), '') <> 'request_changes'
           )
           SELECT g.name AS "agent!: String", w.role AS "role!: String", ar.name AS "area?: String",
                  (SELECT COUNT(*) FROM worker_processes y
                   WHERE y.role = w.role AND y.area_id IS w.area_id AND y.state NOT IN ('stopped', 'failed'))
                      AS "area_running!: i64",
                  i.since AS "since!: i64", i.task AS "task?: i64", i.proposal AS "proposal?: i64"
           FROM items i
           JOIN worker_processes w ON w.id = i.worker
           JOIN agents g ON g.id = w.agent_id
           LEFT JOIN areas ar ON ar.id = w.area_id
           WHERE i.since IS NOT NULL
           ORDER BY i.since, g.name, i.task, i.proposal"#
    )
    .fetch_all(executor)
    .await?;
    let mut owed: Vec<OwedStart> = Vec::new();
    for row in rows {
        let agent = AgentName::parse(&row.agent).map_err(|_| StoreError::Corrupt("agents.name"))?;
        if owed.iter().any(|seen| seen.resume.agent == agent) {
            continue;
        }
        let area = match row.area {
            Some(name) => Some((
                AreaName::parse(&name).map_err(|_| StoreError::Corrupt("areas.name"))?,
                count(row.area_running, "worker_processes")?,
            )),
            None => None,
        };
        owed.push(OwedStart {
            role: Role::parse(&row.role).ok_or(StoreError::Corrupt("worker_processes.role"))?,
            resume: fold_core::roles::OwedResume {
                agent,
                area,
                since: time(row.since, "owed resume time")?,
                task: row
                    .task
                    .map(|task| {
                        TaskId::try_from_db(task).ok_or(StoreError::Corrupt("tasks.number"))
                    })
                    .transpose()?,
                proposal: row
                    .proposal
                    .map(|number| {
                        ProposalId::try_from_db(number)
                            .ok_or(StoreError::Corrupt("proposals.number"))
                    })
                    .transpose()?,
            },
        });
    }
    Ok(owed)
}

/// The open proposals, in number order, whose unreleased review claim a worker of `agent` holds while its reviewer process has ended, and whose newest version has no verdict. A comment is not a verdict.
pub async fn unreviewed_claims_of_ended_reviewer(
    executor: impl SqliteExecutor<'_>,
    agent: &AgentName,
) -> Result<Vec<ProposalId>, StoreError> {
    let name = agent.as_str();
    let rows = sqlx::query_scalar!(
        r#"SELECT p.number AS "proposal!: i64"
           FROM worker_processes w
           JOIN agents g ON g.id = w.agent_id
           JOIN workers k ON k.agent_id = w.agent_id
           JOIN claims c ON c.worker_id = k.id AND c.kind = 'review' AND c.released_at IS NULL
           JOIN proposals p ON p.id = c.proposal_id AND p.state = 'open'
           WHERE g.name = ?1 AND w.role = 'reviewer' AND w.state IN ('stopped', 'failed')
             AND (SELECT pv.verdict FROM proposal_verdicts pv WHERE pv.proposal_id = p.id) IS NULL
           ORDER BY p.number"#,
        name
    )
    .fetch_all(executor)
    .await?;
    rows.into_iter()
        .map(|number| {
            ProposalId::try_from_db(number).ok_or(StoreError::Corrupt("proposals.number"))
        })
        .collect()
}

/// How many bound proposals of each worker in `worker_process_ids` are open and have no verdict on their newest version; every id has an entry. A comment is not a verdict.
pub async fn proposals_without_verdict(
    executor: impl SqliteExecutor<'_>,
    worker_process_ids: &[i64],
) -> Result<HashMap<i64, u64>, StoreError> {
    let ids = id_list(worker_process_ids);
    let rows = sqlx::query!(
        r#"SELECT b.worker_process_id AS "worker!: i64", COUNT(*) AS "count!: i64"
           FROM worker_proposals b
           JOIN proposals p ON p.id = b.proposal_id
           WHERE b.worker_process_id IN (SELECT value FROM json_each(?1)) AND p.state = 'open'
             AND (SELECT pv.verdict FROM proposal_verdicts pv WHERE pv.proposal_id = p.id) IS NULL
           GROUP BY b.worker_process_id"#,
        ids
    )
    .fetch_all(executor)
    .await?;
    counts_by_worker(
        worker_process_ids,
        rows.into_iter().map(|row| (row.worker, row.count)),
        "worker_proposals",
    )
}

/// A task worker or reviewer whose process stopped or failed before a cutoff, with what still ties it to work.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct EndedWorker {
    pub agent: AgentName,
    pub role: Role,
    pub stopped_at: Timestamp,
    /// A worker row of the agent holds an unreleased claim of either kind.
    pub claim: bool,
    /// The agent has an open session.
    pub session: bool,
    /// An agent stopped the worker to wait for its go.
    pub parked: bool,
    /// Its last turn ended for a cause outside it, which fold owes a re-run.
    pub waiting: bool,
}

/// The task workers and reviewers in state `stopped` or `failed` whose process stopped before `cutoff`, by agent name, or only `agent` when it is one of them. Leads and the main agent are long-lived and never listed.
pub async fn ended_short_lived_workers(
    executor: impl SqliteExecutor<'_>,
    cutoff: Timestamp,
    agent: Option<&AgentName>,
) -> Result<Vec<EndedWorker>, StoreError> {
    let cutoff = cutoff.as_millis();
    let agent = agent.map(AgentName::as_str);
    let rows = sqlx::query!(
        r#"SELECT g.name AS "agent!: String", p.role AS "role!: String",
                  p.stopped_at AS "stopped_at!: i64",
                  EXISTS (SELECT 1 FROM claims c JOIN workers k ON k.id = c.worker_id
                          WHERE k.agent_id = p.agent_id AND c.released_at IS NULL) AS "claim!: bool",
                  EXISTS (SELECT 1 FROM sessions s
                          WHERE s.agent_id = p.agent_id AND s.ended_at IS NULL) AS "session!: bool",
                  p.parked_at IS NOT NULL AS "parked!: bool",
                  p.wait_reason IS NOT NULL AS "waiting!: bool"
           FROM worker_processes p JOIN agents g ON g.id = p.agent_id
           WHERE p.role IN ('task_worker', 'reviewer') AND p.state IN ('stopped', 'failed')
             AND p.stopped_at < ?1 AND (?2 IS NULL OR g.name = ?2)
           ORDER BY g.name"#,
        cutoff,
        agent
    )
    .fetch_all(executor)
    .await?;
    rows.into_iter()
        .map(|row| {
            Ok(EndedWorker {
                agent: AgentName::parse(&row.agent)
                    .map_err(|_| StoreError::Corrupt("agents.name"))?,
                role: Role::parse(&row.role).ok_or(StoreError::Corrupt("worker_processes.role"))?,
                stopped_at: time(row.stopped_at, "worker_processes.stopped_at")?,
                claim: row.claim,
                session: row.session,
                parked: row.parked,
                waiting: row.waiting,
            })
        })
        .collect()
}
