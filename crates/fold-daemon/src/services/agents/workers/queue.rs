use std::collections::{BTreeMap, BTreeSet};
use std::path::Path;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use fold_core::events::types;
use fold_core::roles::{DISK_FULL, FILES, OWED_RESUME_WAITS, owed_resume_area, owed_resume_hint};
use fold_core::start_queue::{QueuedStart, queue_order};
use fold_core::tasks::dag::Dag;
use fold_core::{
    Actor, AgentName, AreaName, EventActor, FoldError, LiveEvent, NewEvent, ProjectPaths,
    ProposalId, ReviewPlanId, Role, TaskId, TaskStatus, Timestamp, WorkerState, codes, policy,
};
use fold_store::agents::{self, DropReason, NewQueuedStart, QueuedStartRow, WorkerProcessRow};
use fold_store::reviews::ProposalState;
use fold_store::{SqliteConnection, StoreError, WriteTx, reviews, tasks};
use serde_json::json;
use tokio::sync::broadcast::{self, error::RecvError, error::TryRecvError};

use super::limits::{Turn, check_running};
use super::{
    AgentError, AgentService, Binding, StartWorker, StartedWorker, binding_area, check_start,
    direct_area, is_goal_pause_refusal, is_limit_refusal, is_preflight_refusal,
};
use crate::services::events::{BusMessage, EventBuffer, EventBus};
use crate::services::messages::tell_actor_in_tx;
use crate::services::projects::load_config;
use crate::support::lock;

/// How often the queue pump wakes to see whether a timer pass is due.
const QUEUE_TICK: Duration = Duration::from_secs(1);

/// How long after the end of a pass, by the project's clock, the pump runs the next pass by itself while a start waits, so a place that frees without an event, such as after a hand edit of `.fold/config.toml`, waits at most this long. It is also the back-off of a start whose try keeps failing for a cause that passes.
pub const QUEUE_PASS_EVERY: Duration = Duration::from_secs(10);

/// Where a start waits in the queue: `position` 1 runs first. `priority` starts go before every other waiting start. `merged` is true when the start joined a waiting start of the same work instead of a new entry.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct QueuedWorkerStart {
    pub position: usize,
    pub role: Role,
    pub area: Option<AreaName>,
    pub name: Option<AgentName>,
    pub priority: bool,
    pub merged: bool,
}

/// What `start_worker` gave when its caller lets it wait for a place.
#[derive(Debug, Clone)]
pub enum StartOutcome {
    Started(Box<StartedWorker>),
    Queued(QueuedWorkerStart),
}

/// What `restart_worker` gave when its caller lets it wait for a place.
#[derive(Debug, Clone)]
pub enum RestartOutcome {
    Restarted(Box<WorkerProcessRow>),
    Queued(QueuedWorkerStart),
}

/// One waiting start as `list_workers` shows it, in the order fold runs the queue.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct QueueEntry {
    pub position: usize,
    pub role: Role,
    pub area: Option<AreaName>,
    pub name: Option<AgentName>,
    pub tasks: Vec<TaskId>,
    pub proposals: Vec<ProposalId>,
    pub plan: Option<ReviewPlanId>,
    pub priority: bool,
    pub queued_by: String,
    pub queued_at: Timestamp,
    /// Why the start waits now.
    pub waiting_for: WaitingFor,
}

/// Why a waiting start has not started, as a pass of the queue finds it now. [`waiting_for`] reads it from the refusal that holds the start, and a later start that the pass skips gets the reason of an earlier start that held its role or its area for a cause that holds this start too ([`Held`]).
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum WaitingFor {
    /// Nothing holds it: the next pass starts it.
    Next,
    /// A resume that fold owes the stopped worker `agent` takes the free place first. `area` names the area when the resume takes the last free place of that area only, so only the starts of that area wait for it; `None` when it takes a place of the whole role.
    OwedResume {
        agent: AgentName,
        area: Option<AreaName>,
    },
    /// A task worker start waits while the setup preflight of main runs.
    SetupOfMain,
    /// The newest setup preflight of main failed, and no human let task worker starts continue.
    SetupOfMainFailed,
    /// The running workers fill the limit of the start's role.
    RoleLimit,
    /// The running workers fill the limit of the start's area.
    AreaLimit,
    /// The agents of the project are paused.
    ProjectPaused,
    /// A person paused the goal of one of its tasks: it waits for the goal's resume, and the starts of other goals go on.
    GoalPaused,
    /// Its work is taken or has ended, the worker it restarts runs again, or its start refuses it for a cause of its own, such as a task on hold: the next pass drops it.
    Drops,
    /// Its last try failed for a cause that passes, or fold cannot read what decides it now, such as a `config.toml` that does not parse: a later pass tries it again.
    Retry,
}

impl WaitingFor {
    pub fn as_str(&self) -> &'static str {
        match self {
            Self::Next => "next",
            Self::OwedResume { .. } => "owed_resume",
            Self::SetupOfMain => "setup_of_main",
            Self::SetupOfMainFailed => "setup_of_main_failed",
            Self::RoleLimit => "role_limit",
            Self::AreaLimit => "area_limit",
            Self::ProjectPaused => "project_paused",
            Self::GoalPaused => "goal_paused",
            Self::Drops => "drops",
            Self::Retry => "retry",
        }
    }

    /// Whether the reason holds the later starts of the role in the same pass: all but the limit of one area and an owed resume of one area, so a place that frees while a pass runs goes to the start that comes first in the order. Which of those starts it holds, [`WaitingFor::holds`] says.
    fn holds_role(&self) -> bool {
        !matches!(
            self,
            Self::AreaLimit
                | Self::OwedResume { area: Some(_), .. }
                | Self::GoalPaused
                | Self::Next
                | Self::Drops
                | Self::Retry
        )
    }

    /// Whether the reason that held an earlier start of the role or area also holds a later start that runs as `run`, since [`AgentService::queued_place`] would refuse it for the same cause: the setup preflight of main holds only a new start, as a restart does not meet it, and a resume fold owes `agent` holds every start but the restart of `agent` itself, which `check_owed_first` lets take the place owed to it.
    fn holds(&self, run: &QueuedRun) -> bool {
        match self {
            Self::SetupOfMain | Self::SetupOfMainFailed => !matches!(run, QueuedRun::Restart(_)),
            Self::OwedResume { agent, .. } => {
                !matches!(run, QueuedRun::Restart(restarting) if restarting == agent)
            }
            _ => true,
        }
    }
}

/// The reason a start waits for when `error` refused it: a pause, the setup preflight of main, a resume fold owes first or a full limit. `None` for any other refusal, which makes the pump drop the start or try it again at the next pass.
fn waiting_for(error: &AgentError) -> Option<WaitingFor> {
    let AgentError::Fold(error) = error else {
        return None;
    };
    let detail = |key: &str| error.details().and_then(|details| details.get(key));
    match error.code() {
        codes::PROJECT_PAUSED => Some(WaitingFor::ProjectPaused),
        codes::GOAL_PAUSED => Some(WaitingFor::GoalPaused),
        codes::SETUP_PREFLIGHT_PENDING => Some(WaitingFor::SetupOfMain),
        codes::SETUP_PREFLIGHT_FAILED => Some(WaitingFor::SetupOfMainFailed),
        codes::WORKER_LIMIT_REACHED => Some(
            match (
                detail("reason").and_then(serde_json::Value::as_str),
                detail("agent")
                    .and_then(serde_json::Value::as_str)
                    .and_then(|agent| AgentName::parse(agent).ok()),
            ) {
                (Some(OWED_RESUME_WAITS), Some(agent)) => WaitingFor::OwedResume {
                    agent,
                    area: owed_resume_area(error).and_then(|area| AreaName::parse(area).ok()),
                },
                _ if detail("max_per_area").is_some() => WaitingFor::AreaLimit,
                _ => WaitingFor::RoleLimit,
            },
        ),
        _ => None,
    }
}

/// The roles, and the areas of a role, that starts held in one pass of the queue, each with the reasons that held them in the order the pass met them. A later start of the role, or of the role in that area, waits for the first of those reasons that holds it ([`WaitingFor::holds`]). An owed resume that takes the last free place of one area holds only that area, so a start of another area with a free place still starts in the pass.
#[derive(Default)]
struct Held {
    roles: BTreeMap<Role, Vec<WaitingFor>>,
    areas: BTreeMap<(Role, AreaName), Vec<WaitingFor>>,
}

impl Held {
    /// The reason a start of `role` in `area` that runs as `run` waits for in the rest of the pass, the role's before the area's.
    fn of(&self, role: Role, area: Option<&AreaName>, run: &QueuedRun) -> Option<WaitingFor> {
        let first = |reasons: Option<&Vec<WaitingFor>>| {
            reasons
                .into_iter()
                .flatten()
                .find(|reason| reason.holds(run))
                .cloned()
        };
        first(self.roles.get(&role))
            .or_else(|| area.and_then(|area| first(self.areas.get(&(role, area.clone())))))
    }

    fn note(&mut self, role: Role, reason: &WaitingFor) {
        let reasons = if let WaitingFor::OwedResume {
            area: Some(area), ..
        } = reason
        {
            self.areas.entry((role, area.clone())).or_default()
        } else if reason.holds_role() {
            self.roles.entry(role).or_default()
        } else {
            return;
        };
        if !reasons.contains(reason) {
            reasons.push(reason.clone());
        }
    }
}

/// What a pass finds for a waiting start before its place: it drops, its start refuses it for a cause of its own ([`check_start`]), or it runs as a start or a restart.
enum Assessed {
    Drops(DropReason),
    Refused(FoldError),
    Runs {
        actor: Actor,
        name: Option<AgentName>,
        run: QueuedRun,
        existing: Option<Box<WorkerProcessRow>>,
    },
}

/// How fold runs a waiting start. A row with a `name` that is a supervised worker of the same role is that worker's queued `restart_worker`: it restarts in a new session while the worker has ended, and drops once the worker runs again. A row with a `name` of another agent drops, since a new agent cannot take it; a row with a free name or none is a queued `start_worker`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) enum QueuedRun {
    Start,
    Restart(AgentName),
    Drop(DropReason),
}

/// The [`QueuedRun`] of a waiting start of `role` with `name`: `existing` is the role and state of the supervised worker of that name, `agent_exists` whether any agent has it.
pub(super) fn queued_run(
    role: Role,
    name: Option<&AgentName>,
    existing: Option<(Role, WorkerState)>,
    agent_exists: bool,
) -> QueuedRun {
    let Some(name) = name else {
        return QueuedRun::Start;
    };
    match existing {
        Some((existing, state)) if existing == role => {
            if state.is_running() {
                QueuedRun::Drop(DropReason::Cancelled)
            } else {
                QueuedRun::Restart(name.clone())
            }
        }
        Some(_) => QueuedRun::Drop(DropReason::Cancelled),
        None if agent_exists => QueuedRun::Drop(DropReason::Cancelled),
        None => QueuedRun::Start,
    }
}

/// The `details.reason` of [`worker_stopping`].
const WORKER_STOPPING: &str = "worker_stopping";

/// The refusal of a queued start that resumes the session of `agent` while the worker still stops: a later pass, after its stop ends, runs it.
fn worker_stopping(agent: &AgentName) -> FoldError {
    FoldError::new(
        codes::WORKER_EXISTS,
        format!("worker {agent} is still stopping"),
    )
    .with_details([
        ("agent", json!(agent.as_str())),
        ("reason", json!(WORKER_STOPPING)),
    ])
    .with_hint("wait for its stop to end; the queue starts it then")
}

/// Whether a refusal of the worker limits names a limit of 0, which no stop frees a place under.
fn zero_limit(error: &FoldError) -> bool {
    error.details().is_some_and(|details| {
        ["max", "max_per_area"]
            .iter()
            .any(|key| details.get(*key).is_some_and(|max| max == 0))
    })
}

/// The refusal of a `priority` that the start cannot use.
fn priority_refused(message: &str, hint: &str) -> AgentError {
    FoldError::new(codes::INVALID_REQUEST, message)
        .with_details([("field", json!("priority"))])
        .with_hint(hint)
        .into()
}

/// A refused start or restart, which decides the call its hint names instead.
#[derive(Debug, Clone, Copy)]
pub(super) enum RefusedCall {
    /// `start_worker`: `no_queue` for `queue: false`, `scoped` for review scopes. Each keeps the start out of the queue.
    Start { no_queue: bool, scoped: bool },
    /// `restart_worker` without `queue: true`.
    Restart,
}

impl RefusedCall {
    /// The call to make instead, one that can wait in the queue: a start without what keeps it out, a restart with `queue: true`.
    fn queuing_call(self) -> &'static str {
        match self {
            Self::Restart => "restart_worker again with queue: true",
            Self::Start {
                no_queue: true,
                scoped: true,
            } => "start_worker again without queue: false and without scopes",
            Self::Start { scoped: true, .. } => "start_worker again without scopes",
            Self::Start { .. } => "start_worker again without queue: false",
        }
    }

    /// Where a reviewer's scope goes once its start leaves `scopes` out; empty for a call without scopes.
    fn scope_step(self) -> &'static str {
        match self {
            Self::Start { scoped: true, .. } => " (choose the scope with set_review_scope)",
            Self::Start { .. } | Self::Restart => "",
        }
    }

    /// The call that waits for a place instead.
    fn queued_step(self) -> String {
        format!(
            "call {}, and fold runs it when a place frees{}",
            self.queuing_call(),
            self.scope_step()
        )
    }
}

/// Gives a refusal of the worker limits the step that works for the refused `call`: the call that waits in the queue, or under a limit of 0, which no stop frees a place under, only the raise of the limit.
pub(super) fn with_limit_hint(error: AgentError, call: RefusedCall) -> AgentError {
    let AgentError::Fold(refusal) = error else {
        return error;
    };
    if refusal.code() != codes::WORKER_LIMIT_REACHED {
        return AgentError::Fold(refusal);
    }
    let detail = |key: &str| {
        refusal
            .details()
            .and_then(|details| details.get(key))
            .and_then(serde_json::Value::as_str)
    };
    let owed = detail("reason") == Some(OWED_RESUME_WAITS);
    let zero = zero_limit(&refusal);
    let hint = match (owed, detail("agent"), detail("role"), refusal.hint()) {
        (true, Some(agent), Some(role), _) => owed_resume_hint(agent, role, &call.queued_step()),
        (false, _, _, Some(hint)) if !zero => format!("{hint}; or {}", call.queued_step()),
        _ => return AgentError::Fold(refusal),
    };
    AgentError::Fold(refusal.with_hint(hint))
}

/// Why the waiting start `row` cannot run any more, read on `conn`: a task archived, deleted or Done, a task claimed by a running worker of another agent than `own` with a claim that is not stale, or a proposal that is no longer open. A claim of a worker that has ended, or a stale one, moves to the new worker, as the start itself moves it.
async fn drop_reason(
    conn: &mut SqliteConnection,
    tasks_of: &[TaskId],
    proposals: &[ProposalId],
    own: Option<&AgentName>,
) -> Result<Option<DropReason>, StoreError> {
    for task in tasks_of {
        let Some(row) = tasks::fetch(&mut *conn, *task).await? else {
            return Ok(Some(DropReason::TaskArchived));
        };
        if row.archived_at.is_some() {
            return Ok(Some(DropReason::TaskArchived));
        }
        if row.status == TaskStatus::Done {
            return Ok(Some(DropReason::TaskDone));
        }
        if let Some(claim) = tasks::claims::unreleased_for_task(&mut *conn, *task).await?
            && claim.stale_at.is_none()
            && own.is_none_or(|own| claim.worker.agent() != *own)
            && !crate::services::tasks::holder_has_ended(&mut *conn, &claim.worker).await?
        {
            return Ok(Some(DropReason::TaskClaimed));
        }
    }
    for proposal in proposals {
        let open = reviews::get_proposal(&mut *conn, *proposal)
            .await?
            .is_some_and(|row| row.state == ProposalState::Open);
        if !open {
            return Ok(Some(DropReason::ProposalEnded));
        }
    }
    Ok(None)
}

/// What a start puts in the queue that identifies it: its role, its name and its work.
struct StartKey<'a> {
    role: Role,
    name: Option<&'a str>,
    tasks: &'a [TaskId],
    proposals: &'a [ProposalId],
    plan: Option<ReviewPlanId>,
}

impl StartKey<'_> {
    fn of(row: &QueuedStartRow) -> StartKey<'_> {
        StartKey {
            role: row.role,
            name: row.name.as_deref(),
            tasks: &row.tasks,
            proposals: &row.proposals,
            plan: row.review_plan,
        }
    }

    /// Whether the two starts of one role have a task, a proposal or a review plan in common.
    fn shares_work(&self, other: &StartKey<'_>) -> bool {
        self.role == other.role
            && (self.tasks.iter().any(|task| other.tasks.contains(task))
                || self.proposals.iter().any(|p| other.proposals.contains(p))
                || (self.plan.is_some() && self.plan == other.plan))
    }

    /// Whether the two starts are one start: the same role, name, tasks, proposals and review plan, in any order.
    fn same_start(&self, other: &StartKey<'_>) -> bool {
        let set = |items: &[TaskId]| items.iter().copied().collect::<BTreeSet<_>>();
        let proposal_set = |items: &[ProposalId]| items.iter().copied().collect::<BTreeSet<_>>();
        self.role == other.role
            && self.name == other.name
            && self.plan == other.plan
            && set(self.tasks) == set(other.tasks)
            && proposal_set(self.proposals) == proposal_set(other.proposals)
    }
}

/// What a new start finds among the waiting starts.
#[derive(Debug, PartialEq, Eq)]
enum Overlap<'a> {
    /// No waiting start shares its work: it waits as a new entry.
    Free,
    /// The one waiting start that shares its work is the same start: it merges into that entry.
    Same(&'a QueuedStartRow),
    /// A waiting start shares only part of its work, or has another name, or more than one shares it: the start is refused.
    Partial(&'a QueuedStartRow),
}

/// How the start `new` meets the `waiting` starts, oldest first.
fn overlap<'a>(new: &StartKey<'_>, waiting: &'a [QueuedStartRow]) -> Overlap<'a> {
    let mut sharing = waiting
        .iter()
        .filter(|row| new.shares_work(&StartKey::of(row)));
    match (sharing.next(), sharing.next()) {
        (None, _) => Overlap::Free,
        (Some(row), None) if new.same_start(&StartKey::of(row)) => Overlap::Same(row),
        (Some(row), _) => Overlap::Partial(row),
    }
}

/// The refusal of a start that shares only part of its work with the waiting start `row`; `restart` for a queued `restart_worker`.
fn overlap_refused(row: &QueuedStartRow, restart: bool) -> AgentError {
    let hint = if restart {
        "call list_workers: a waiting start holds part of this worker's work; wait until it runs or drops, then restart the worker"
    } else {
        "call list_workers: a waiting start holds part of this work; queue a start with exactly its tasks, proposals and name to merge into it, or leave the shared work out"
    };
    FoldError::new(
        codes::INVALID_REQUEST,
        "a waiting start holds part of the work of this start",
    )
    .with_details([
        ("reason", json!(QUEUED_START_OVERLAPS)),
        ("tasks", json!(ids(&row.tasks))),
        ("proposals", json!(ids(&row.proposals))),
        ("name", json!(row.name)),
    ])
    .with_hint(hint)
    .into()
}

/// The `details.reason` of a start refused because a waiting start holds part of its work.
const QUEUED_START_OVERLAPS: &str = "queued_start_overlaps";

/// The refusal of a write to a queued start that ended in the meantime.
fn queued_start_ended() -> AgentError {
    FoldError::new(codes::INVALID_REQUEST, "the queued start ended already")
        .with_details([("reason", json!("queued_start_ended"))])
        .with_hint("call list_workers")
        .into()
}

/// The agent of a stored actor label, `None` for a human and for fold.
fn agent_of(label: &EventActor) -> Option<AgentName> {
    AgentName::parse(label.agent()?).ok()
}

fn ids<T: ToString>(items: &[T]) -> Vec<String> {
    items.iter().map(ToString::to_string).collect()
}

/// The work of a start in words for a notice, such as "for T-3, T-4".
fn work_text(tasks_of: &[TaskId], proposals: &[ProposalId]) -> String {
    let listed: Vec<String> = ids(tasks_of).into_iter().chain(ids(proposals)).collect();
    if listed.is_empty() {
        String::new()
    } else {
        format!(" for {}", listed.join(", "))
    }
}

/// The waiting start ids in the order fold runs them: [`queue_order`] over the waiting starts, each with its priority and its tasks (a reviewer's, the tasks of its proposals), on the dependency graph below those tasks and the time each area last ran a queued start.
pub(crate) async fn ordered(
    conn: &mut SqliteConnection,
) -> Result<Vec<QueuedStartRow>, StoreError> {
    let waiting = agents::waiting_starts(&mut *conn).await?;
    let mut starts = Vec::with_capacity(waiting.len());
    let mut seeds = BTreeSet::new();
    for row in &waiting {
        let mut tasks_of = row.tasks.clone();
        for proposal in &row.proposals {
            if let Some(found) = reviews::get_proposal(&mut *conn, *proposal).await? {
                tasks_of.push(found.task);
            }
        }
        seeds.extend(tasks_of.iter().copied());
        starts.push(QueuedStart {
            key: row.id,
            area: row.area.clone(),
            tasks: tasks_of,
            priority: row.priority,
            queued_at: row.queued_at,
        });
    }
    let seeds: Vec<TaskId> = seeds.into_iter().collect();
    let dag = Dag::from_edges(tasks::dependent_edges(&mut *conn, &seeds).await?);
    let last = agents::last_queued_starts_by_area(&mut *conn).await?;
    let mut rows = waiting;
    let mut order = Vec::with_capacity(rows.len());
    for key in queue_order(&starts, &dag, &last) {
        if let Some(at) = rows.iter().position(|row| row.id == key) {
            order.push(rows.swap_remove(at));
        }
    }
    Ok(order)
}

/// Ends the queued start `id` with the worker process `worker_process_id` it started, inside that start's transaction. A start that ended already, such as one a second run started, refuses, so the whole start rolls back and runs once.
pub(super) async fn mark_started(
    tx: &mut WriteTx,
    id: i64,
    worker_process_id: i64,
    now: Timestamp,
) -> Result<(), AgentError> {
    if agents::mark_queued_start_started(tx, id, worker_process_id, now).await? {
        return Ok(());
    }
    Err(queued_start_ended())
}

/// Tells the starter `by` that its queued worker `agent` started.
pub(super) async fn tell_started_in_tx(
    tx: &mut WriteTx,
    buffer: &mut EventBuffer,
    by: &EventActor,
    agent: &AgentName,
    tasks_of: &[TaskId],
    proposals: &[ProposalId],
    now: Timestamp,
) -> Result<(), AgentError> {
    let text = format!(
        "fold started @{agent}{}, the worker start you queued, now that a place is free.",
        work_text(tasks_of, proposals)
    );
    tell_actor_in_tx(
        tx,
        buffer,
        by,
        tasks_of.first().copied(),
        proposals.first().copied(),
        text,
        now,
    )
    .await?;
    Ok(())
}

/// What a waiting start ran into.
enum Ran {
    Started,
    Dropped,
    /// A refusal that [`waiting_for`] names held it. Later starts of the role or area it holds still drop when their work is gone.
    Waits(WaitingFor),
    /// It failed for a cause that passes, or another run ended its row: it holds no role, and the next pass tries it again.
    Retries,
    /// Its launch failed on the worker files and it waits in the queue again: the pass ends, since every later start would fail the same way.
    LaunchFailed,
}

/// Whether a start failed for a cause that passes, such as a config file that does not parse for a moment, a file system error, or a login that the host drains or disabled until an enable or another selection, so its queued start waits instead of dropping. A launch that fails on the worker files after the start's transaction, such as on a full disk, never reaches this check: the start succeeds with a failed worker, and [`AgentService::requeue`] puts it back in the queue.
fn passing(error: &FoldError) -> bool {
    [
        codes::INVALID_CONFIG,
        codes::WORKSPACE_IO,
        codes::INTERNAL_ERROR,
        codes::ACCOUNT_DISABLED,
        codes::ACCOUNT_DRAINING,
    ]
    .contains(&error.code())
}

/// How many queued starts in a row may fail at launch on the worker files after a write check of the workers' folder passed, following the first such failure, before the queue stops trying by itself until a person starts or queues a worker.
pub const LAUNCH_FAILURES_MAX: u32 = 3;

/// The longest wait between two tries of the queue after launches that failed on the worker files.
const LAUNCH_BACKOFF_MAX: Duration = Duration::from_secs(10 * 60);

/// The waiting starts whose last try failed for a cause that passes, by queue row id, and the hold of the whole queue after a launch that failed on the worker files. The project's queue pump notes them and every queue view reads them, so a view shows [`WaitingFor::Retry`] for such a start whatever service reads it.
#[derive(Debug, Clone, Default)]
pub struct QueueRetries {
    ids: Arc<Mutex<BTreeSet<i64>>>,
    launch: Arc<Mutex<LaunchHold>>,
}

/// The queue's hold after queued starts failed at launch on the worker files, such as on a full disk: the cause is the host's, so every waiting start would fail the same way.
#[derive(Debug, Default)]
struct LaunchHold {
    /// The launches in a row that failed so after a write check passed, which every launch after the first failure follows; [`LAUNCH_FAILURES_MAX`] of them stop the tries.
    failures: u32,
    /// The tries since the first failure, launches and write checks, which set the back-off.
    tries: u32,
    /// No start runs before this time.
    until: Option<Timestamp>,
}

impl QueueRetries {
    /// Notes `id`; true when its last try had not failed so.
    fn note(&self, id: i64) -> bool {
        lock(&self.ids).insert(id)
    }

    fn clear(&self, id: i64) {
        lock(&self.ids).remove(&id);
    }

    fn has(&self, id: i64) -> bool {
        lock(&self.ids).contains(&id)
    }

    /// Forgets every start that no longer waits.
    fn keep(&self, waiting: &[QueuedStartRow]) {
        lock(&self.ids).retain(|id| waiting.iter().any(|row| row.id == *id));
    }

    /// Whether a launch failed on the worker files since the last start that ran, so the next start waits for a write check.
    fn launch_failing(&self) -> bool {
        lock(&self.launch).tries > 0
    }

    /// Whether the hold keeps every start waiting at `now`: its back-off has not passed, or [`LAUNCH_FAILURES_MAX`] launches failed.
    fn launch_held(&self, now: Timestamp) -> bool {
        let hold = lock(&self.launch);
        hold.failures >= LAUNCH_FAILURES_MAX || hold.until.is_some_and(|until| now < until)
    }

    /// Notes a try that failed at `now`, a launch with `launched`, and holds the queue for the next back-off: [`QUEUE_PASS_EVERY`], doubled for each try, at most [`LAUNCH_BACKOFF_MAX`]. The first failed launch had no write check before it, so it does not count toward [`LAUNCH_FAILURES_MAX`].
    fn note_launch_try(&self, now: Timestamp, launched: bool) {
        let mut hold = lock(&self.launch);
        if launched && hold.tries > 0 {
            hold.failures = hold.failures.saturating_add(1);
        }
        hold.tries = hold.tries.saturating_add(1);
        let doubled = QUEUE_PASS_EVERY.saturating_mul(1 << hold.tries.saturating_sub(1).min(16));
        hold.until = now.checked_add(doubled.min(LAUNCH_BACKOFF_MAX));
    }

    /// Ends the hold: a start ran, or a person started or queued a worker.
    pub fn clear_launch_hold(&self) {
        *lock(&self.launch) = LaunchHold::default();
    }
}

/// Whether the queued start that made `worker` failed at launch because fold could not write the worker's files, so the start waits in the queue again.
fn failed_on_files(worker: &WorkerProcessRow) -> bool {
    worker.state == WorkerState::Failed
        && worker.turns == 0
        && matches!(worker.failed_reason.as_deref(), Some(DISK_FULL | FILES))
}

/// Whether fold can write a file in the workers' folder `dir` now, checked before the queue tries a start again after a launch failed on the worker files.
fn worker_files_writable(dir: &Path) -> bool {
    #[cfg(feature = "failpoints")]
    fail::fail_point!("worker_files_write", |_| false);
    let check = dir.join(".write-check");
    let written = std::fs::create_dir_all(dir).and_then(|()| {
        let mut file = std::fs::File::create(&check)?;
        std::io::Write::write_all(&mut file, &[0; 4096])?;
        file.sync_all()
    });
    let _ = std::fs::remove_file(&check);
    written.is_ok()
}

/// What one pass of the queue pump found: whether a start met the held lock of the setup preflight, and whether a start may still wait, which keeps the timer pass armed.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct QueuePass {
    pub met_preflight: bool,
    pub waiting: bool,
}

/// The start a waiting `row` makes, with its parsed `name`.
fn queued_request(row: &QueuedStartRow, name: Option<AgentName>) -> StartWorker {
    StartWorker {
        role: Some(row.role),
        name,
        area: None,
        tasks: row.tasks.clone(),
        proposals: row.proposals.clone(),
        plan: row.review_plan,
        scopes: Vec::new(),
        model: row.model.clone(),
        instructions: row.instructions.clone(),
    }
}

/// What a refusal of a waiting start makes of it, for the pass that runs it ([`AgentService::refused`]) and the view that shows it ([`shown_refusal`]) alike.
#[derive(Debug)]
enum Refusal {
    /// A refusal that [`waiting_for`] names: the start waits for it.
    Waits(WaitingFor),
    /// Another run ended its row: a later pass reads the queue again.
    Ended,
    /// A cause that passes ([`passing`]): a later pass tries it again.
    Passing(FoldError),
    /// Any other refusal: the pass drops the start.
    Drops(FoldError),
}

/// Sorts the refusal `error` of a waiting start; an error that is not a refusal, such as a store error, is given back.
fn refusal(error: AgentError) -> Result<Refusal, AgentError> {
    if let Some(reason) = waiting_for(&error) {
        return Ok(Refusal::Waits(reason));
    }
    let reason = |error: &FoldError, code: &str, reason: &str| {
        error.code() == code
            && error
                .details()
                .and_then(|details| details.get("reason"))
                .is_some_and(|found| found == reason)
    };
    match error {
        AgentError::Fold(error)
            if reason(&error, codes::INVALID_REQUEST, "queued_start_ended")
                || reason(&error, codes::WORKER_EXISTS, WORKER_STOPPING) =>
        {
            Ok(Refusal::Ended)
        }
        AgentError::Fold(error) if passing(&error) => Ok(Refusal::Passing(error)),
        AgentError::Fold(error) => Ok(Refusal::Drops(error)),
        other => Err(other),
    }
}

/// The reason a view shows for a waiting start that `error` refuses, read from the same [`refusal`] that a pass acts on.
fn shown_refusal(error: AgentError) -> Result<WaitingFor, AgentError> {
    Ok(match refusal(error)? {
        Refusal::Waits(reason) => reason,
        Refusal::Ended | Refusal::Passing(_) => WaitingFor::Retry,
        Refusal::Drops(_) => WaitingFor::Drops,
    })
}

impl AgentService {
    /// [`AgentService::start_worker`] that, with `queue`, puts a task worker's or a reviewer's start that the worker limits or a failed setup preflight of main refuse in the queue instead: see [`AgentService::queue_start`]. `queue` left out queues a task worker's or a reviewer's start without review scopes, except under a limit of 0, which no stop frees a place under; it does not queue the other starts. A refusal of the limits names in its hint the call that queues, or under a limit of 0 the raise of the limit. `queue` with review scopes is refused with `invalid_request`, since the queue does not keep scopes. `priority` puts the queued start before every other waiting start; it needs a start that queues, else `invalid_request`.
    pub async fn start_or_queue_worker(
        &self,
        actor: &Actor,
        request: StartWorker,
        queue: Option<bool>,
        priority: bool,
    ) -> Result<StartOutcome, AgentError> {
        // A person's start is the step that lets the queue try again after launches failed on the worker files.
        if matches!(actor, Actor::Human { .. }) {
            self.retries.clear_launch_hold();
        }
        let queues = request
            .role
            .is_some_and(|role| matches!(role, Role::TaskWorker | Role::Reviewer));
        let scoped = !request.scopes.is_empty();
        let reviewer = request.role == Some(Role::Reviewer);
        if priority && !queues {
            return Err(priority_refused(
                "only a task worker's or a reviewer's start waits in the queue",
                if scoped {
                    "leave priority and scopes out for this role"
                } else {
                    "leave priority out for this role"
                },
            ));
        }
        let chosen = queue.is_some();
        let call = RefusedCall::Start {
            no_queue: queue == Some(false),
            scoped,
        };
        let queue = queue.unwrap_or(queues && !scoped);
        if priority && !queue {
            let choose = if reviewer { call.scope_step() } else { "" };
            return Err(priority_refused(
                "priority puts a queued start first, and this start does not queue",
                &format!(
                    "call {}, and fold starts it, or queues it with priority when it cannot start yet{choose}",
                    call.queuing_call()
                ),
            ));
        }
        if queue && scoped {
            return Err(FoldError::new(
                codes::INVALID_REQUEST,
                "a queued start keeps no review scopes",
            )
            .with_details([("field", json!("scopes"))])
            .with_hint(if reviewer {
                "leave scopes out, then call set_review_scope after the start"
            } else {
                "leave scopes out"
            })
            .into());
        }
        match self.start_worker(actor, request.clone()).await {
            Ok(started) => Ok(StartOutcome::Started(Box::new(started))),
            Err(AgentError::Fold(error))
                if !chosen && error.code() == codes::WORKER_LIMIT_REACHED && zero_limit(&error) =>
            {
                Err(with_limit_hint(AgentError::Fold(error), call))
            }
            Err(error)
                if queue
                    && (is_limit_refusal(&error)
                        || is_preflight_refusal(&error)
                        || is_goal_pause_refusal(&error)) =>
            {
                self.queue_start(actor, &request, None, priority)
                    .await
                    .map(StartOutcome::Queued)
            }
            Err(error) => Err(with_limit_hint(error, call)),
        }
    }

    /// [`AgentService::restart_worker`] that, with `queue`, puts the restart of a stopped task worker or reviewer that the worker limits refuse in the queue instead, as a start named after the worker with its tasks or proposals. A refusal of the limits names `queue: true` in its hint, or under a limit of 0 the raise of the limit. `priority` puts the queued restart before every other waiting start; without `queue` it is refused with `invalid_request`.
    pub async fn restart_or_queue_worker(
        &self,
        actor: &Actor,
        agent: &AgentName,
        instructions: Option<&str>,
        queue: bool,
        priority: bool,
    ) -> Result<RestartOutcome, AgentError> {
        if matches!(actor, Actor::Human { .. }) {
            self.retries.clear_launch_hold();
        }
        if priority && !queue {
            return Err(priority_refused(
                "priority puts a queued restart first, and this restart does not queue",
                "pass queue: true with priority",
            ));
        }
        match self.restart_worker(actor, agent, instructions).await {
            Ok(row) => Ok(RestartOutcome::Restarted(Box::new(row))),
            Err(error) if queue && (is_limit_refusal(&error) || is_goal_pause_refusal(&error)) => {
                let row = self.get_worker(agent).await?;
                let request = StartWorker {
                    role: Some(row.role),
                    name: Some(agent.clone()),
                    tasks: row.tasks.clone(),
                    proposals: row.proposals.clone(),
                    instructions: instructions.map(str::to_owned),
                    ..StartWorker::default()
                };
                self.queue_start(actor, &request, Some(&row), priority)
                    .await
                    .map(RestartOutcome::Queued)
            }
            Err(error) => Err(with_limit_hint(error, RefusedCall::Restart)),
        }
    }

    /// Stores the start in the queue with `worker.start_queued` in one transaction, and gives its place in the order. A new start's name must be free (`worker_exists`). A start whose tasks or proposals already make it drop is refused with `invalid_request` and the drop reason. `restart` is the stopped worker of a queued restart; a `priority` start goes before every other waiting start. A start that is the same as a waiting start of its role (see [`overlap`]) merges into that entry: the entry keeps its place and its starter, takes the higher priority and the model and instructions of this start when it gives them, and the result and the event carry `merged`. A start that shares only part of its work with waiting starts is refused with `invalid_request` and the reason `queued_start_overlaps`.
    async fn queue_start(
        &self,
        actor: &Actor,
        request: &StartWorker,
        restart: Option<&WorkerProcessRow>,
        priority: bool,
    ) -> Result<QueuedWorkerStart, AgentError> {
        let role = request.role.ok_or_else(|| {
            FoldError::new(codes::INVALID_REQUEST, "start_worker needs a role")
                .with_hint("pass task_worker or reviewer")
        })?;
        let starter = self.starter(actor).await?;
        let area = match restart {
            Some(row) => row.area.clone(),
            None => match binding_area(role, &starter, request)? {
                Binding::Area(area) => area,
                Binding::TaskArea => {
                    let mut conn = self
                        .store
                        .read()
                        .acquire()
                        .await
                        .map_err(StoreError::from)?;
                    Some(direct_area(&mut conn, &request.tasks).await?)
                }
            },
        };
        let by = actor.event_actor();
        let own = match restart {
            Some(row) => Some(row.agent.clone()),
            None => agent_of(&by),
        };
        let now = self.clock.now();
        let mut buffer = EventBuffer::new();
        let queued = self
            .store
            .write(async |tx| {
                if restart.is_none()
                    && let Some(name) = &request.name
                    && agents::find_agent(tx.conn(), name).await?.is_some()
                {
                    return Err(FoldError::new(
                        codes::WORKER_EXISTS,
                        format!("an agent named {name} exists"),
                    )
                    .with_details([("agent", json!(name.as_str()))])
                    .with_hint("pick another name or leave name out")
                    .into());
                }
                if let Some(reason) =
                    drop_reason(tx.conn(), &request.tasks, &request.proposals, own.as_ref()).await?
                {
                    return Err(FoldError::new(
                        codes::INVALID_REQUEST,
                        "the start cannot wait in the queue: its work is taken or has ended",
                    )
                    .with_details([("reason", json!(reason.as_str()))])
                    .with_hint("call get_task or get_proposal for its work")
                    .into());
                }
                let name = request.name.as_ref().map(AgentName::as_str);
                let waiting = agents::waiting_starts(tx.conn()).await?;
                let key = StartKey {
                    role,
                    name,
                    tasks: &request.tasks,
                    proposals: &request.proposals,
                    plan: request.plan,
                };
                let (id, priority, merged) = match overlap(&key, &waiting) {
                    Overlap::Partial(row) => return Err(overlap_refused(row, restart.is_some())),
                    Overlap::Same(row) => {
                        if !agents::merge_into_queued_start(
                            tx,
                            row.id,
                            priority,
                            request.model.as_deref(),
                            request.instructions.as_deref(),
                        )
                        .await?
                        {
                            return Err(queued_start_ended());
                        }
                        (row.id, row.priority || priority, true)
                    }
                    Overlap::Free => {
                        let area_id = match (&area, role) {
                            (Some(area), Role::TaskWorker) => Some(
                                agents::find_area(tx.conn(), area)
                                    .await?
                                    .ok_or(StoreError::Corrupt("areas"))?
                                    .id,
                            ),
                            _ => None,
                        };
                        let id = agents::insert_queued_start(
                            tx,
                            &NewQueuedStart {
                                role,
                                area_id,
                                name,
                                tasks: &request.tasks,
                                proposals: &request.proposals,
                                review_plan: request.plan,
                                model: request.model.as_deref(),
                                instructions: request.instructions.as_deref(),
                                priority,
                                resumes_session: false,
                                queued_by: by.as_str(),
                                now,
                            },
                        )
                        .await?;
                        (id, priority, false)
                    }
                };
                let position = ordered(tx.conn())
                    .await?
                    .iter()
                    .position(|row| row.id == id)
                    .map_or(0, |at| at + 1);
                let mut data = json!({
                    "role": role.as_str(),
                    "area": area.as_ref().map(AreaName::as_str),
                    "name": name,
                    "tasks": ids(&request.tasks),
                    "proposals": ids(&request.proposals),
                    "plan": request.plan.map(|plan| plan.to_string()),
                    "restart": restart.is_some(),
                    "priority": priority,
                    "position": position,
                });
                if merged {
                    data["merged"] = json!(true);
                }
                let event = NewEvent::new(types::WORKER_START_QUEUED, by.clone())?.data(data)?;
                buffer.append(tx, &event, now).await?;
                Ok::<_, AgentError>(QueuedWorkerStart {
                    position,
                    role,
                    area: area.clone(),
                    name: request.name.clone(),
                    priority,
                    merged,
                })
            })
            .await?;
        self.bus.publish(buffer);
        Ok(queued)
    }

    /// The waiting starts in the order fold runs them, each with the reason it waits for now: the pass of [`AgentService::run_queued_starts`] read without a start, through the same [`AgentService::assess`], [`AgentService::queued_place`] and [`Held`], with [`WaitingFor::Retry`] for a start whose last try in a pass failed for a cause that passes. Two starts of one role can both show [`WaitingFor::Next`] while one place is free: the second then waits for the place the first takes.
    pub async fn queued_starts(&self) -> Result<Vec<QueueEntry>, AgentError> {
        let order = {
            let mut conn = self
                .store
                .read()
                .acquire()
                .await
                .map_err(StoreError::from)?;
            ordered(&mut conn).await?
        };
        let mut held = Held::default();
        let mut entries = Vec::with_capacity(order.len());
        for (at, row) in order.into_iter().enumerate() {
            let waiting_for = self.waiting_for_now(&row, &held).await?;
            held.note(row.role, &waiting_for);
            entries.push(QueueEntry {
                position: at + 1,
                role: row.role,
                area: row.area,
                name: row.name.and_then(|name| AgentName::parse(&name).ok()),
                tasks: row.tasks,
                proposals: row.proposals,
                plan: row.review_plan,
                priority: row.priority,
                queued_by: row.queued_by,
                queued_at: row.queued_at,
                waiting_for,
            });
        }
        Ok(entries)
    }

    /// Why the waiting `row` waits now, as the pump's pass would find it behind the starts that `held` its role or its area earlier in the pass.
    async fn waiting_for_now(
        &self,
        row: &QueuedStartRow,
        held: &Held,
    ) -> Result<WaitingFor, AgentError> {
        let (run, existing) = match self.assess(row).await? {
            Assessed::Drops(_) => return Ok(WaitingFor::Drops),
            Assessed::Refused(error) => return shown_refusal(error.into()),
            Assessed::Runs { run, existing, .. } => (run, existing),
        };
        if let Some(reason) = held.of(row.role, row.area.as_ref(), &run) {
            return Ok(reason);
        }
        match self.queued_place(row, &run, existing.as_deref()).await {
            Ok(()) if self.retries.has(row.id) || self.retries.launch_failing() => {
                Ok(WaitingFor::Retry)
            }
            Ok(()) => Ok(WaitingFor::Next),
            Err(error) => shown_refusal(error),
        }
    }

    /// One pass of the queue pump: [`AgentService::run_queued_starts`], then the view of [`AgentService::queued_starts`]. When the view differs from `published`, the view the pump last told of, it publishes the live `worker.queue_changed` with the number of waiting starts and keeps the view in `published`. A pass or a view that fails is logged by its code, and the timer pass stays armed.
    pub async fn pass_queue(&self, published: &mut Vec<QueueEntry>) -> QueuePass {
        let met_preflight = self.run_queued_starts().await.unwrap_or_else(|error| {
            tracing::warn!(
                code = super::code_of(&error),
                "the queued worker starts did not run; the next pass runs them"
            );
            false
        });
        let view = match self.queued_starts().await {
            Ok(view) => view,
            Err(error) => {
                tracing::warn!(
                    code = super::code_of(&error),
                    "fold could not read the queue of worker starts"
                );
                return QueuePass {
                    met_preflight,
                    waiting: true,
                };
            }
        };
        let waiting = !view.is_empty();
        if view != *published {
            let count = view.len();
            match LiveEvent::new(types::WORKER_QUEUE_CHANGED, None, json!({ "count": count })) {
                Ok(event) => {
                    *published = view;
                    self.bus.publish_live(event);
                }
                Err(error) => {
                    tracing::error!(%error, "the worker.queue_changed event could not be made");
                }
            }
        }
        QueuePass {
            met_preflight,
            waiting,
        }
    }

    /// Runs the waiting starts while places are free, one write transaction for each start, in the order of [`queue_order`] read again after each start. A start that [`check_start`] refuses drops before its place is read, even while no place is free. A start that [`AgentService::queued_place`] or its own start refuses for a [`WaitingFor`] reason waits, and one whose try fails for a cause that passes waits as [`WaitingFor::Retry`]; one whose work was claimed, Done, archived or ended drops with `worker.queued_start_dropped` and a notice to its starter, and so does one whose start fails for another reason. Two runs at once start each row once, since the start's own transaction ends its row. Gives true when a start waits because the setup preflight holds its lock.
    pub async fn run_queued_starts(&self) -> Result<bool, AgentError> {
        let now = self.clock.now();
        if self.retries.launch_held(now) {
            return Ok(false);
        }
        if self.retries.launch_failing() && !self.worker_files_writable().await {
            self.retries.note_launch_try(now, false);
            return Ok(false);
        }
        loop {
            let order = {
                let mut conn = self
                    .store
                    .read()
                    .acquire()
                    .await
                    .map_err(StoreError::from)?;
                ordered(&mut conn).await?
            };
            self.retries.keep(&order);
            let mut started = false;
            let mut held = Held::default();
            let mut met_preflight = false;
            for row in order {
                let ran = self.run_one(&row, &held).await?;
                if !matches!(ran, Ran::Retries) {
                    self.retries.clear(row.id);
                }
                match ran {
                    Ran::Started => {
                        self.retries.clear_launch_hold();
                        started = true;
                        break;
                    }
                    Ran::LaunchFailed => return Ok(met_preflight),
                    Ran::Waits(reason) => {
                        met_preflight |= reason == WaitingFor::SetupOfMain;
                        held.note(row.role, &reason);
                    }
                    Ran::Dropped | Ran::Retries => {}
                }
            }
            if !started {
                return Ok(met_preflight);
            }
        }
    }

    /// Waits until the lock of the setup preflight is free; never ends for a service without the lock.
    async fn preflight_unlocked(&self) {
        match &self.preflight {
            Some(lock) => drop(lock.lock().await),
            None => std::future::pending().await,
        }
    }

    /// The starter of a queued start with its rights as they are now: a human, or an agent's worker with the agent's tags read again; `None` for a label of fold or of an agent that no longer exists.
    async fn queued_starter(&self, label: &str) -> Result<Option<Actor>, AgentError> {
        let Some(actor) = crate::services::reviews::queued_actor(label) else {
            return Ok(None);
        };
        let Actor::Agent(mut agent) = actor else {
            return Ok(Some(actor));
        };
        let Some(row) = agents::find_agent(self.store.read(), &agent.agent).await? else {
            return Ok(None);
        };
        agent.tags = agents::tags(self.store.read(), row.id).await?;
        Ok(Some(Actor::Agent(agent)))
    }

    /// Whether the waiting `row` drops, read without a write: its starter is gone, the worker it names runs again or is another agent, or its work is taken or has ended (see [`drop_reason`]); or, for a queued `start_worker`, whether [`check_start`] refuses it with its starter's rights as they are now. Else how it runs. A queued restart keeps its own checks, which its restart makes.
    async fn assess(&self, row: &QueuedStartRow) -> Result<Assessed, AgentError> {
        let Some(actor) = self.queued_starter(&row.queued_by).await? else {
            return Ok(Assessed::Drops(DropReason::Cancelled));
        };
        let name = row
            .name
            .as_deref()
            .map(AgentName::parse)
            .transpose()
            .map_err(|_| StoreError::Corrupt("worker_start_queue.name"))?;
        let mut conn = self
            .store
            .read()
            .acquire()
            .await
            .map_err(StoreError::from)?;
        let (existing, agent_exists) = match &name {
            None => (None, false),
            Some(name) => {
                let existing = agents::find_worker_process(&mut conn, name)
                    .await?
                    .map(Box::new);
                let exists = agents::find_agent(&mut *conn, name).await?.is_some();
                (existing, exists)
            }
        };
        // A goal's resume can queue a worker whose stop for the pause still ends its process; its start waits for that end instead of dropping.
        if row.resumes_session
            && let Some(worker) = &existing
            && worker.role == row.role
            && worker.state == WorkerState::Stopping
        {
            return Ok(Assessed::Refused(worker_stopping(&worker.agent)));
        }
        let run = queued_run(
            row.role,
            name.as_ref(),
            existing.as_ref().map(|worker| (worker.role, worker.state)),
            agent_exists,
        );
        let own = match &run {
            QueuedRun::Drop(reason) => return Ok(Assessed::Drops(*reason)),
            QueuedRun::Restart(agent) => Some(agent.clone()),
            QueuedRun::Start => agent_of(&actor.event_actor()),
        };
        if let Some(reason) =
            drop_reason(&mut conn, &row.tasks, &row.proposals, own.as_ref()).await?
        {
            return Ok(Assessed::Drops(reason));
        }
        if run == QueuedRun::Start {
            let mode = self.main_mode(&mut conn, &actor).await?;
            match check_start(
                &mut conn,
                &actor,
                &queued_request(row, name.clone()),
                self.clock.now(),
                mode,
            )
            .await
            {
                Ok(_) => {}
                Err(AgentError::Fold(error)) => return Ok(Assessed::Refused(error)),
                Err(other) => return Err(other),
            }
        }
        Ok(Assessed::Runs {
            actor,
            name,
            run,
            existing,
        })
    }

    /// Refuses the waiting `row` when it has no place now, read without a write and in the order its start meets the same refusals: a pause; for a new task worker the setup preflight of main, while it holds its lock or while its newest result refuses starts; then the limits, with the resumes fold owes going first ([`check_running`]). A restart runs as the stopped worker `existing`, in its role and area. The pump calls it before each try, so a pass that only finds no place never makes a restart outside the queue fail with `worker_exists`; the start or restart checks the same again in its own transaction. [`AgentService::queued_starts`] calls it for `waiting_for`.
    async fn queued_place(
        &self,
        row: &QueuedStartRow,
        run: &QueuedRun,
        existing: Option<&WorkerProcessRow>,
    ) -> Result<(), AgentError> {
        let paths = self.config_paths().ok_or_else(|| {
            FoldError::new(
                codes::INTERNAL_ERROR,
                "this service knows no project folder",
            )
        })?;
        let limits = load_config(paths).await?.workers.limits();
        let mut conn = self
            .store
            .read()
            .acquire()
            .await
            .map_err(StoreError::from)?;
        super::refuse_while_paused_on(&mut conn).await?;
        let (role, area, turn) = match (run, existing) {
            (QueuedRun::Restart(agent), Some(worker)) => (
                worker.role,
                worker.area_id.zip(worker.area.as_ref()),
                Turn::Owed {
                    agent: Some(agent),
                    tool: "restart_worker",
                },
            ),
            _ => {
                if row.role == Role::TaskWorker {
                    if self.preflight_held() {
                        return Err(
                            crate::services::reviews::checks::setup_preflight_pending().into()
                        );
                    }
                    if let Some(preflight) =
                        fold_store::reviews::preflight::latest_preflight(&mut *conn).await?
                        && preflight.refuses_starts()
                    {
                        return Err(crate::services::reviews::checks::setup_preflight_refusal(
                            &preflight,
                        )
                        .into());
                    }
                }
                (
                    row.role,
                    row.area_id.zip(row.area.as_ref()),
                    Turn::Owed {
                        agent: None,
                        tool: "start_worker",
                    },
                )
            }
        };
        check_running(&mut conn, limits, role, area, turn).await
    }

    /// Drops the waiting `row` when [`AgentService::assess`] says so or finds its start refuses it; else it waits for the reason of an earlier start that `held` its role or its area in this pass and holds this start too ([`Held::of`]), or for the refusal of [`AgentService::queued_place`]; else fold tries its start.
    async fn run_one(&self, row: &QueuedStartRow, held: &Held) -> Result<Ran, AgentError> {
        let (actor, name, run, existing) = match self.assess(row).await? {
            Assessed::Drops(reason) => {
                self.drop_start(row, reason, None).await?;
                return Ok(Ran::Dropped);
            }
            Assessed::Refused(error) => return self.refused(row, error.into()).await,
            Assessed::Runs {
                actor,
                name,
                run,
                existing,
            } => (actor, name, run, existing),
        };
        if let Some(reason) = held.of(row.role, row.area.as_ref(), &run) {
            return Ok(Ran::Waits(reason));
        }
        if let Err(error) = self.queued_place(row, &run, existing.as_deref()).await {
            return self.refused(row, error).await;
        }
        let result = match run {
            QueuedRun::Restart(agent) if row.resumes_session => {
                let resumed = self
                    .supervisor()?
                    .resume_queued_start(&agent, super::GOAL_PAUSE_TURN.to_owned(), row.id)
                    .await;
                if resumed.is_ok()
                    && let Some(worker) = self.relaunch_failed_on_files(&agent).await?
                {
                    return self.requeue(row, &worker, true).await;
                }
                resumed
            }
            QueuedRun::Restart(agent) => {
                let starter = self.starter(&actor).await?;
                let started_it = existing
                    .as_ref()
                    .and_then(|worker| crate::push::starter_agent(&worker.started_by))
                    .zip(agent_of(&actor.event_actor()))
                    .is_some_and(|(started, acting)| started == acting);
                match policy::can_restart_worker(&starter, started_it) {
                    Err(error) => Err(AgentError::from(FoldError::from(error))),
                    Ok(()) => {
                        let restarted = self
                            .supervisor()?
                            .restart_fresh(
                                &agent,
                                &actor.event_actor(),
                                row.instructions.as_deref(),
                                Some(row.id),
                            )
                            .await
                            .map(|_| ());
                        if restarted.is_ok()
                            && let Some(worker) = self.relaunch_failed_on_files(&agent).await?
                        {
                            return self.requeue(row, &worker, true).await;
                        }
                        restarted
                    }
                }
            }
            QueuedRun::Start | QueuedRun::Drop(_) => {
                match self
                    .start_worker_with(&actor, queued_request(row, name), Some(row.id))
                    .await
                {
                    Ok(started) if failed_on_files(&started.worker) => {
                        return self.requeue(row, &started.worker, false).await;
                    }
                    other => other.map(|_| ()),
                }
            }
        };
        match result {
            Ok(()) => Ok(Ran::Started),
            Err(error) => self.refused(row, error).await,
        }
    }

    /// What the refusal `error` of the waiting `row`, from [`check_start`], from [`AgentService::queued_place`] or from its start, makes of it: it waits for the reason [`waiting_for`] names; it tries again at a later pass after a cause that passes, noted in the shared [`QueueRetries`] and logged only at its first such failure, or after another run ended its row; any other refusal drops it.
    async fn refused(&self, row: &QueuedStartRow, error: AgentError) -> Result<Ran, AgentError> {
        match refusal(error)? {
            Refusal::Waits(reason) => {
                #[cfg(feature = "failpoints")]
                if reason == WaitingFor::SetupOfMain {
                    fail::fail_point!("queued_start_met_the_preflight");
                }
                Ok(Ran::Waits(reason))
            }
            Refusal::Ended => Ok(Ran::Retries),
            Refusal::Passing(error) => {
                if self.retries.note(row.id) {
                    tracing::warn!(
                        code = error.code(),
                        "a queued worker start failed for now; a later pass tries it again"
                    );
                }
                Ok(Ran::Retries)
            }
            Refusal::Drops(error) => {
                let reason = if error.code() == codes::ALREADY_CLAIMED {
                    DropReason::TaskClaimed
                } else {
                    DropReason::Cancelled
                };
                self.drop_start(row, reason, Some(error.code())).await?;
                Ok(Ran::Dropped)
            }
        }
    }

    /// Puts the queued start `row`, whose launch of `worker` failed on the worker files, back in the queue in its place with `worker.start_queued` by fold, which has `requeued: true` and `restart` when `row` ran as a restart or resume, tells its starter, and holds the queue for the back-off of [`QueueRetries`] before the event can start a pass.
    async fn requeue(
        &self,
        row: &QueuedStartRow,
        worker: &WorkerProcessRow,
        restart: bool,
    ) -> Result<Ran, AgentError> {
        let now = self.clock.now();
        let why = match worker.failed_reason.as_deref() {
            Some(DISK_FULL) => "the disk is full",
            _ => "fold could not write its files",
        };
        let mut buffer = EventBuffer::new();
        self.store
            .write(async |tx| {
                let Some(id) = agents::requeue_started(tx, row.id, worker.id).await? else {
                    return Ok(());
                };
                let position = ordered(tx.conn())
                    .await?
                    .iter()
                    .position(|waiting| waiting.id == id)
                    .map_or(0, |at| at + 1);
                let event = NewEvent::new(types::WORKER_START_QUEUED, EventActor::fold())?.data(
                    json!({
                        "role": row.role.as_str(),
                        "area": row.area.as_ref().map(AreaName::as_str),
                        "name": row.name,
                        "tasks": ids(&row.tasks),
                        "proposals": ids(&row.proposals),
                        "plan": row.review_plan.map(|plan| plan.to_string()),
                        "restart": restart,
                        "priority": row.priority,
                        "position": position,
                        "resumes_session": row.resumes_session,
                        "requeued": true,
                    }),
                )?;
                buffer.append(tx, &event, now).await?;
                if let Ok(by) = EventActor::parse(&row.queued_by) {
                    let text = format!(
                        "@{} could not start{}: {why}. Your start waits in the queue again in its place. fold tries it once it can write worker files, and after repeated failed launches only once a person starts or queues a worker.",
                        worker.agent,
                        work_text(&row.tasks, &row.proposals)
                    );
                    tell_actor_in_tx(
                        tx,
                        &mut buffer,
                        &by,
                        row.tasks.first().copied(),
                        row.proposals.first().copied(),
                        text,
                        now,
                    )
                    .await?;
                }
                Ok::<_, AgentError>(())
            })
            .await?;
        // The hold comes before the event, whose pass would otherwise launch the next start.
        self.retries.note_launch_try(now, true);
        self.bus.publish(buffer);
        tracing::warn!(agent = %worker.agent, "a queued worker start failed at launch on its files; it waits in the queue again");
        Ok(Ran::LaunchFailed)
    }

    /// The worker of `agent` when the queued restart or resume that just returned without an error left it failed because fold could not write its files. Its launch is the only step that fails a worker for that reason, and a launch that ran leaves the row in another state, so such a row is this launch's.
    async fn relaunch_failed_on_files(
        &self,
        agent: &AgentName,
    ) -> Result<Option<WorkerProcessRow>, AgentError> {
        let mut conn = self
            .store
            .read()
            .acquire()
            .await
            .map_err(StoreError::from)?;
        Ok(agents::find_worker_process(&mut conn, agent)
            .await?
            .filter(|worker| {
                worker.state == WorkerState::Failed
                    && matches!(worker.failed_reason.as_deref(), Some(DISK_FULL | FILES))
            }))
    }

    /// Whether fold can write in the workers' folder now; a service without a project folder writes no worker files.
    async fn worker_files_writable(&self) -> bool {
        let Some(dir) = self.config_paths().map(ProjectPaths::workers_dir) else {
            return true;
        };
        tokio::task::spawn_blocking(move || worker_files_writable(&dir))
            .await
            .unwrap_or(false)
    }

    /// Ends the waiting `row` without a worker for `reason` ([`drop_in_tx`]).
    async fn drop_start(
        &self,
        row: &QueuedStartRow,
        reason: DropReason,
        refusal: Option<&'static str>,
    ) -> Result<(), AgentError> {
        let now = self.clock.now();
        let mut buffer = EventBuffer::new();
        self.store
            .write(async |tx| drop_in_tx(tx, &mut buffer, row, reason, refusal, now).await)
            .await?;
        self.bus.publish(buffer);
        Ok(())
    }
}

/// Ends the waiting `row` without a worker for `reason` inside `tx`, with `worker.queued_start_dropped` and a notice to its starter. `refusal` is the code of the start that failed or of the command that ended its work, when one did. A row that has ended already changes nothing and gives false.
pub(crate) async fn drop_in_tx(
    tx: &mut WriteTx,
    buffer: &mut EventBuffer,
    row: &QueuedStartRow,
    reason: DropReason,
    refusal: Option<&'static str>,
    now: Timestamp,
) -> Result<bool, AgentError> {
    if !agents::drop_queued_start(tx, row.id, reason, now).await? {
        return Ok(false);
    }
    let event =
        NewEvent::new(types::WORKER_QUEUED_START_DROPPED, EventActor::fold())?.data(json!({
            "role": row.role.as_str(),
            "area": row.area.as_ref().map(AreaName::as_str),
            "name": row.name,
            "tasks": ids(&row.tasks),
            "proposals": ids(&row.proposals),
            "reason": reason.as_str(),
            "refusal": refusal,
        }))?;
    buffer.append(tx, &event, now).await?;
    if let Ok(by) = EventActor::parse(&row.queued_by) {
        let who = row.name.as_deref().map_or_else(
            || format!("a {}", row.role.as_str().replace('_', " ")),
            |name| format!("@{name}"),
        );
        let why = match refusal {
            Some(codes::GOAL_CANCELLED) => "a person cancelled the goal of its work".to_owned(),
            Some(code) => format!("its start failed with {code}"),
            None => drop_words(reason).to_owned(),
        };
        let text = format!(
            "fold dropped the worker start you queued for {who}{}: {why}. Read the work again before you start a worker for it.",
            work_text(&row.tasks, &row.proposals)
        );
        tell_actor_in_tx(
            tx,
            buffer,
            &by,
            row.tasks.first().copied(),
            row.proposals.first().copied(),
            text,
            now,
        )
        .await?;
    }
    Ok(true)
}

fn drop_words(reason: DropReason) -> &'static str {
    match reason {
        DropReason::TaskClaimed => "another worker claimed its task",
        DropReason::TaskDone => "its task is Done",
        DropReason::TaskArchived => "its task was archived or deleted",
        DropReason::ProposalEnded => "its proposal is no longer open",
        DropReason::Cancelled => "the worker it names runs again or is no longer the same worker",
    }
}

/// The stored events after which a queued start may run or drop: a worker that started, resumed or restarted outside the queue, which can make a queued restart drop or leave a place an owed resume did not take, a worker process that ended, new limits, a new team mode, the end of a pause of the project or of a goal, a goal's pause, which leaves its task workers' places to other work, a goal's cancellation, which drops its starts, a new queued start, a task or proposal that a start waits for that was claimed, Done, archived or ended, and a setup preflight of main that ended or that a human let pass.
fn moves_the_queue(event: &fold_core::Event) -> bool {
    [
        types::WORKER_STARTED,
        types::WORKER_RESUMED,
        types::WORKER_REFRESHED,
        types::WORKER_STOPPED,
        types::WORKER_FAILED,
        types::WORKERS_LIMITS_CHANGED,
        types::TEAM_MODE_CHANGED,
        types::PROJECT_RESUMED,
        types::GOAL_PAUSED,
        types::GOAL_RESUMED,
        types::GOAL_CANCELLED,
        types::WORKER_START_QUEUED,
        types::CLAIM_ACQUIRED,
        types::TASK_COMPLETED,
        types::TASK_ARCHIVED,
        types::TASK_DELETED,
        types::PROPOSAL_CLOSED,
        types::PROPOSAL_INTEGRATED,
        types::SETUP_PREFLIGHT_FINISHED,
        types::SETUP_PREFLIGHT_OVERRIDDEN,
    ]
    .contains(&event.event_type)
}

/// Runs a pass of the queue ([`AgentService::pass_queue`]) after each commit that can free a place or end a queued start's work; after a pass in which a start met the held lock of the setup preflight, once that lock is free (a check that finds main's result stored holds the lock and commits nothing); and, while a start waits, once [`QUEUE_PASS_EVERY`] has passed on the project's clock since the last pass, so a place that frees without an event, such as a limit raised by a hand edit of `.fold/config.toml` or a cause of a failed try that passed, gets its start. Each pass publishes the live `worker.queue_changed` when the queue view changed. A queued start runs after the resumes fold owes, since its start lets those take the free places first. It ends when the project closes.
pub async fn follow_queued_starts(
    service: AgentService,
    bus: EventBus,
    mut events: broadcast::Receiver<BusMessage>,
) {
    let mut closing = bus.closing();
    let mut ticks = tokio::time::interval(QUEUE_TICK);
    ticks.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
    let mut published = Vec::new();
    // The starts a stopped daemon left in the queue run once at the open.
    let mut due = true;
    let mut pass = QueuePass {
        met_preflight: false,
        waiting: false,
    };
    let mut last_pass = service.clock.now();
    loop {
        if due {
            // Everything sent so far was committed before it was sent, so the run below covers it.
            while !matches!(
                events.try_recv(),
                Err(TryRecvError::Empty | TryRecvError::Closed)
            ) {}
            pass = service.pass_queue(&mut published).await;
            last_pass = service.clock.now();
        }
        due = tokio::select! {
            biased;
            _ = closing.wait_for(|closed| *closed) => return,
            received = events.recv() => match received {
                Ok(BusMessage::Durable(event)) => moves_the_queue(&event),
                Ok(BusMessage::Live(_)) => false,
                Err(RecvError::Lagged(_)) => true,
                Err(RecvError::Closed) => return,
            },
            () = service.preflight_unlocked(), if pass.met_preflight => true,
            _ = ticks.tick(), if pass.waiting => last_pass
                .checked_add(QUEUE_PASS_EVERY)
                .is_none_or(|at| service.clock.now() >= at),
        };
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use fold_core::roles::OWED_RESUME_AREA;

    fn name(text: &str) -> AgentName {
        AgentName::parse(text).unwrap()
    }

    fn area(text: &str) -> AreaName {
        AreaName::parse(text).unwrap()
    }

    #[test]
    fn the_queue_stops_after_three_launches_that_failed_although_the_write_check_passed() {
        let retries = QueueRetries::default();
        let later = |at: Timestamp| at.checked_add(LAUNCH_BACKOFF_MAX).unwrap();
        // The first failed launch had no write check before it, so it holds the queue only for its back-off.
        let mut at = Timestamp::from_millis(1_000).unwrap();
        retries.note_launch_try(at, true);
        assert!(retries.launch_failing());
        assert!(retries.launch_held(at));
        at = later(at);
        assert!(!retries.launch_held(at));
        retries.note_launch_try(at, false);
        for _ in 1..LAUNCH_FAILURES_MAX {
            at = later(at);
            assert!(!retries.launch_held(at));
            retries.note_launch_try(at, true);
        }
        assert!(!retries.launch_held(later(at)));
        retries.note_launch_try(later(at), true);
        assert!(retries.launch_held(later(later(at))));
        retries.clear_launch_hold();
        assert!(!retries.launch_failing());
        assert!(!retries.launch_held(at));
    }

    #[test]
    fn the_view_shows_what_the_pass_does_with_each_refusal() {
        let refused = |code: &'static str| -> AgentError { FoldError::new(code, "refused").into() };
        assert!(matches!(
            refusal(refused(codes::PROJECT_PAUSED)),
            Ok(Refusal::Waits(WaitingFor::ProjectPaused))
        ));
        assert_eq!(
            shown_refusal(refused(codes::PROJECT_PAUSED)).unwrap(),
            WaitingFor::ProjectPaused
        );
        assert!(matches!(
            refusal(refused(codes::GOAL_PAUSED)),
            Ok(Refusal::Waits(WaitingFor::GoalPaused))
        ));
        assert_eq!(
            shown_refusal(refused(codes::GOAL_PAUSED)).unwrap(),
            WaitingFor::GoalPaused
        );
        assert!(
            matches!(
                refusal(refused(codes::GOAL_CANCELLED)),
                Ok(Refusal::Drops(_))
            ),
            "a cancelled goal starts its work no more, so its queued start drops"
        );
        assert!(matches!(refusal(queued_start_ended()), Ok(Refusal::Ended)));
        assert_eq!(
            shown_refusal(queued_start_ended()).unwrap(),
            WaitingFor::Retry,
            "the pass tries an ended row again, so the view never shows it as dropping"
        );
        assert!(matches!(
            refusal(refused(codes::INVALID_CONFIG)),
            Ok(Refusal::Passing(_))
        ));
        assert_eq!(
            shown_refusal(refused(codes::INVALID_CONFIG)).unwrap(),
            WaitingFor::Retry
        );
        assert!(matches!(
            refusal(refused(codes::TASK_ON_HOLD)),
            Ok(Refusal::Drops(_))
        ));
        assert_eq!(
            shown_refusal(refused(codes::TASK_ON_HOLD)).unwrap(),
            WaitingFor::Drops
        );
    }

    #[test]
    fn a_row_without_a_name_or_with_a_free_one_is_a_start() {
        assert_eq!(
            queued_run(Role::TaskWorker, None, None, false),
            QueuedRun::Start
        );
        assert_eq!(
            queued_run(Role::TaskWorker, Some(&name("w-1")), None, false),
            QueuedRun::Start
        );
    }

    #[test]
    fn a_row_named_after_an_ended_worker_of_its_role_restarts_it() {
        for state in [WorkerState::Stopped, WorkerState::Failed] {
            assert_eq!(
                queued_run(
                    Role::Reviewer,
                    Some(&name("reviewer-2")),
                    Some((Role::Reviewer, state)),
                    true
                ),
                QueuedRun::Restart(name("reviewer-2"))
            );
        }
    }

    #[test]
    fn a_row_whose_worker_runs_again_or_is_another_agent_drops() {
        assert_eq!(
            queued_run(
                Role::TaskWorker,
                Some(&name("w-1")),
                Some((Role::TaskWorker, WorkerState::Idle)),
                true
            ),
            QueuedRun::Drop(DropReason::Cancelled)
        );
        assert_eq!(
            queued_run(
                Role::TaskWorker,
                Some(&name("w-1")),
                Some((Role::Reviewer, WorkerState::Stopped)),
                true
            ),
            QueuedRun::Drop(DropReason::Cancelled)
        );
        assert_eq!(
            queued_run(Role::TaskWorker, Some(&name("w-1")), None, true),
            QueuedRun::Drop(DropReason::Cancelled)
        );
    }

    fn hint_of(error: FoldError, call: RefusedCall) -> Option<String> {
        let AgentError::Fold(hinted) = with_limit_hint(error.into(), call) else {
            panic!("a fold error stays one");
        };
        hinted.hint().map(str::to_owned)
    }

    fn full(max: u64) -> FoldError {
        FoldError::new(codes::WORKER_LIMIT_REACHED, "full")
            .with_details([("role", json!("reviewer")), ("max", json!(max))])
            .with_hint("wait")
    }

    fn owed(max: u64) -> FoldError {
        FoldError::new(codes::WORKER_LIMIT_REACHED, "owed")
            .with_details([
                ("reason", json!(OWED_RESUME_WAITS)),
                ("role", json!("reviewer")),
                ("agent", json!("reviewer-1")),
                ("max", json!(max)),
            ])
            .with_hint("call start_worker again with queue: true")
    }

    #[test]
    fn a_limit_refusal_names_the_call_that_queues_for_what_was_asked() {
        for (no_queue, scoped, step) in [
            (
                true,
                false,
                "call start_worker again without queue: false, and fold runs it when a place frees",
            ),
            (
                false,
                true,
                "call start_worker again without scopes, and fold runs it when a place frees (choose the scope with set_review_scope)",
            ),
            (
                true,
                true,
                "call start_worker again without queue: false and without scopes, and fold runs it when a place frees (choose the scope with set_review_scope)",
            ),
        ] {
            let call = RefusedCall::Start { no_queue, scoped };
            assert_eq!(hint_of(full(1), call), Some(format!("wait; or {step}")));
            assert_eq!(
                hint_of(owed(1), call),
                Some(format!(
                    "fold resumes @reviewer-1 first: {step}, then end the turn; or ask the main agent or a human to raise the reviewer limit with set_worker_limits"
                ))
            );
        }
        assert_eq!(
            hint_of(full(1), RefusedCall::Restart).as_deref(),
            Some(
                "wait; or call restart_worker again with queue: true, and fold runs it when a place frees"
            )
        );
    }

    #[test]
    fn a_limit_of_0_names_only_the_raise_of_the_limit() {
        let calls = [
            RefusedCall::Start {
                no_queue: false,
                scoped: true,
            },
            RefusedCall::Start {
                no_queue: true,
                scoped: false,
            },
            RefusedCall::Restart,
        ];
        for call in calls {
            assert_eq!(hint_of(full(0), call).as_deref(), Some("wait"));
        }
        let area = FoldError::new(codes::WORKER_LIMIT_REACHED, "none")
            .with_details([("max_per_area", json!(0))])
            .with_hint("raise it");
        assert_eq!(
            hint_of(area, RefusedCall::Restart).as_deref(),
            Some("raise it")
        );
    }

    #[test]
    fn another_refusal_keeps_its_hint() {
        let other = FoldError::new(codes::INVALID_REQUEST, "no");
        assert_eq!(hint_of(other, RefusedCall::Restart), None);
    }

    #[test]
    fn each_refusal_that_holds_a_start_names_its_reason() {
        let reason = |error: FoldError| waiting_for(&error.into());
        assert_eq!(reason(full(2)), Some(WaitingFor::RoleLimit));
        assert_eq!(
            reason(owed(2)),
            Some(WaitingFor::OwedResume {
                agent: name("reviewer-1"),
                area: None,
            })
        );
        let owed_in_web = FoldError::new(codes::WORKER_LIMIT_REACHED, "owed").with_details([
            ("reason", json!(OWED_RESUME_WAITS)),
            ("agent", json!("w-1")),
            (OWED_RESUME_AREA, json!("web")),
        ]);
        assert_eq!(
            reason(owed_in_web),
            Some(WaitingFor::OwedResume {
                agent: name("w-1"),
                area: Some(area("web")),
            })
        );
        let area = FoldError::new(codes::WORKER_LIMIT_REACHED, "area")
            .with_details([("max_per_area", json!(1))]);
        assert_eq!(reason(area), Some(WaitingFor::AreaLimit));
        for (code, expected) in [
            (codes::PROJECT_PAUSED, WaitingFor::ProjectPaused),
            (codes::GOAL_PAUSED, WaitingFor::GoalPaused),
            (codes::SETUP_PREFLIGHT_PENDING, WaitingFor::SetupOfMain),
            (codes::SETUP_PREFLIGHT_FAILED, WaitingFor::SetupOfMainFailed),
        ] {
            assert_eq!(reason(FoldError::new(code, "held")), Some(expected));
        }
        for code in [
            codes::INVALID_CONFIG,
            codes::ALREADY_CLAIMED,
            codes::INVALID_REQUEST,
        ] {
            assert_eq!(reason(FoldError::new(code, "other")), None);
        }
    }

    #[test]
    fn a_paused_goal_holds_only_its_own_start() {
        let mut held = Held::default();
        held.note(Role::TaskWorker, &WaitingFor::GoalPaused);
        assert_eq!(
            held.of(Role::TaskWorker, Some(&area("web")), &QueuedRun::Start),
            None,
            "a start of another goal in the same role and area goes on"
        );
    }

    #[test]
    fn only_the_limit_of_one_area_leaves_the_role_to_later_starts() {
        let mut held = Held::default();
        held.note(Role::TaskWorker, &WaitingFor::AreaLimit);
        assert_eq!(
            held.of(Role::TaskWorker, Some(&area("web")), &QueuedRun::Start),
            None
        );
        held.note(Role::TaskWorker, &WaitingFor::SetupOfMain);
        held.note(Role::TaskWorker, &WaitingFor::RoleLimit);
        assert_eq!(
            held.of(Role::TaskWorker, None, &QueuedRun::Start),
            Some(WaitingFor::SetupOfMain)
        );
        assert_eq!(held.of(Role::Reviewer, None, &QueuedRun::Start), None);
        for reason in [
            WaitingFor::OwedResume {
                agent: name("w-1"),
                area: None,
            },
            WaitingFor::SetupOfMainFailed,
            WaitingFor::ProjectPaused,
        ] {
            assert!(reason.holds_role(), "{}", reason.as_str());
        }
        for reason in [WaitingFor::Next, WaitingFor::Drops, WaitingFor::AreaLimit] {
            assert!(!reason.holds_role(), "{}", reason.as_str());
        }
    }

    #[test]
    fn an_owed_resume_of_one_area_holds_only_the_starts_of_that_area() {
        let in_web = WaitingFor::OwedResume {
            agent: name("w-1"),
            area: Some(area("web")),
        };
        assert!(!in_web.holds_role());
        let mut held = Held::default();
        held.note(Role::TaskWorker, &in_web);
        assert_eq!(
            held.of(Role::TaskWorker, Some(&area("web")), &QueuedRun::Start),
            Some(in_web.clone())
        );
        assert_eq!(
            held.of(Role::TaskWorker, Some(&area("api")), &QueuedRun::Start),
            None
        );
        assert_eq!(held.of(Role::TaskWorker, None, &QueuedRun::Start), None);
        assert_eq!(
            held.of(Role::Reviewer, Some(&area("web")), &QueuedRun::Start),
            None
        );

        let whole_role = WaitingFor::OwedResume {
            agent: name("w-2"),
            area: None,
        };
        held.note(Role::TaskWorker, &whole_role);
        for of in [Some(area("web")), Some(area("api")), None] {
            assert_eq!(
                held.of(Role::TaskWorker, of.as_ref(), &QueuedRun::Start),
                Some(whole_role.clone()),
                "a hold of the role comes before the hold of an area"
            );
        }
    }

    #[test]
    fn a_hold_skips_only_the_starts_that_its_cause_holds() {
        let new = QueuedRun::Start;
        let owed_one = QueuedRun::Restart(name("w-1"));
        let other = QueuedRun::Restart(name("w-2"));
        let owed = WaitingFor::OwedResume {
            agent: name("w-1"),
            area: None,
        };

        for setup in [WaitingFor::SetupOfMain, WaitingFor::SetupOfMainFailed] {
            let mut held = Held::default();
            held.note(Role::TaskWorker, &setup);
            assert_eq!(held.of(Role::TaskWorker, None, &new), Some(setup.clone()));
            assert_eq!(
                held.of(Role::TaskWorker, None, &other),
                None,
                "a restart does not meet the setup preflight of main"
            );
            held.note(Role::TaskWorker, &WaitingFor::RoleLimit);
            assert_eq!(held.of(Role::TaskWorker, None, &new), Some(setup.clone()));
            assert_eq!(
                held.of(Role::TaskWorker, None, &other),
                Some(WaitingFor::RoleLimit),
                "a restart waits for the first reason that holds it"
            );
        }

        let mut held = Held::default();
        held.note(Role::TaskWorker, &owed);
        assert_eq!(held.of(Role::TaskWorker, None, &new), Some(owed.clone()));
        assert_eq!(held.of(Role::TaskWorker, None, &other), Some(owed.clone()));
        assert_eq!(
            held.of(Role::TaskWorker, None, &owed_one),
            None,
            "the owed worker's own restart takes the place owed to it"
        );
        let in_web = WaitingFor::OwedResume {
            agent: name("w-1"),
            area: Some(area("web")),
        };
        let mut held = Held::default();
        held.note(Role::TaskWorker, &in_web);
        assert_eq!(
            held.of(Role::TaskWorker, Some(&area("web")), &owed_one),
            None
        );
        assert_eq!(
            held.of(Role::TaskWorker, Some(&area("web")), &other),
            Some(in_web)
        );

        for whole in [WaitingFor::RoleLimit, WaitingFor::ProjectPaused] {
            let mut held = Held::default();
            held.note(Role::TaskWorker, &whole);
            for run in [&new, &owed_one, &other] {
                assert_eq!(
                    held.of(Role::TaskWorker, None, run),
                    Some(whole.clone()),
                    "{run:?}"
                );
            }
        }
    }

    fn waiting_row(
        id: i64,
        role: Role,
        name: Option<&str>,
        tasks: &[u32],
        proposals: &[u32],
        plan: Option<u32>,
    ) -> QueuedStartRow {
        QueuedStartRow {
            id,
            role,
            area_id: None,
            area: None,
            name: name.map(str::to_owned),
            tasks: tasks
                .iter()
                .map(|n| TaskId::from_number(*n).unwrap())
                .collect(),
            proposals: proposals
                .iter()
                .map(|n| ProposalId::from_number(*n).unwrap())
                .collect(),
            review_plan: plan.map(|n| ReviewPlanId::from_number(n).unwrap()),
            model: None,
            instructions: None,
            priority: false,
            resumes_session: false,
            queued_by: "web-lead".to_owned(),
            queued_at: Timestamp::from_millis(id).unwrap(),
            end: None,
        }
    }

    /// The id of the waiting row `found` names, with `"same"`, `"partial"` or `"free"`.
    fn found(found: &Overlap<'_>) -> (&'static str, Option<i64>) {
        match found {
            Overlap::Free => ("free", None),
            Overlap::Same(row) => ("same", Some(row.id)),
            Overlap::Partial(row) => ("partial", Some(row.id)),
        }
    }

    #[test]
    fn a_start_of_the_same_work_merges_and_one_of_part_of_it_is_refused() {
        let waiting = [
            waiting_row(1, Role::TaskWorker, None, &[1, 2], &[], None),
            waiting_row(2, Role::Reviewer, None, &[], &[5], None),
            waiting_row(3, Role::TaskWorker, Some("w-3"), &[3], &[], None),
            waiting_row(4, Role::Reviewer, None, &[], &[], Some(7)),
        ];
        let start = waiting_row;
        let cases = [
            (
                start(0, Role::TaskWorker, None, &[2, 1], &[], None),
                ("same", Some(1)),
            ),
            (
                start(0, Role::TaskWorker, None, &[1], &[], None),
                ("partial", Some(1)),
            ),
            (
                start(0, Role::TaskWorker, None, &[1, 2, 4], &[], None),
                ("partial", Some(1)),
            ),
            (
                start(0, Role::TaskWorker, Some("w-9"), &[1, 2], &[], None),
                ("partial", Some(1)),
            ),
            (
                start(0, Role::TaskWorker, Some("w-3"), &[3], &[], None),
                ("same", Some(3)),
            ),
            (
                start(0, Role::TaskWorker, None, &[3], &[], None),
                ("partial", Some(3)),
            ),
            (
                start(0, Role::TaskWorker, None, &[2, 3], &[], None),
                ("partial", Some(1)),
            ),
            (
                start(0, Role::Reviewer, None, &[], &[5], None),
                ("same", Some(2)),
            ),
            (
                start(0, Role::Reviewer, None, &[], &[6], Some(7)),
                ("partial", Some(4)),
            ),
            (
                start(0, Role::Reviewer, None, &[1], &[6], None),
                ("free", None),
            ),
            (
                start(0, Role::Reviewer, None, &[], &[], None),
                ("free", None),
            ),
        ];
        for (new, expected) in &cases {
            assert_eq!(
                found(&overlap(&StartKey::of(new), &waiting)),
                *expected,
                "{new:?}"
            );
        }
    }

    #[test]
    fn a_refused_overlap_names_the_waiting_work_and_a_step_for_the_call() {
        let row = waiting_row(1, Role::TaskWorker, Some("w-1"), &[1, 2], &[], None);
        for (restart, step) in [
            (false, "queue a start with exactly its tasks"),
            (true, "then restart the worker"),
        ] {
            let AgentError::Fold(error) = overlap_refused(&row, restart) else {
                panic!("a fold error");
            };
            assert_eq!(error.code(), codes::INVALID_REQUEST);
            let details = error.details().unwrap();
            assert_eq!(details["reason"], QUEUED_START_OVERLAPS);
            assert_eq!(details["tasks"], json!(["T-1", "T-2"]));
            assert_eq!(details["proposals"], json!([]));
            assert_eq!(details["name"], "w-1");
            assert!(error.hint().unwrap().contains(step), "{:?}", error.hint());
        }
    }

    #[test]
    fn a_notice_lists_the_work_of_the_start() {
        let task = TaskId::from_number(3).unwrap();
        let proposal = ProposalId::from_number(4).unwrap();
        assert_eq!(work_text(&[task], &[proposal]), " for T-3, P-4");
        assert_eq!(work_text(&[], &[]), "");
    }

    #[test]
    fn a_queued_start_on_a_held_login_waits_for_it_instead_of_dropping() {
        let name = fold_core::accounts::AccountName::parse("work-a").unwrap();
        for state in [
            fold_core::accounts::LoginState::Draining,
            fold_core::accounts::LoginState::Disabled,
        ] {
            let refused = fold_core::accounts::login_refused(state, "anthropic", &name, "x");
            assert!(
                matches!(refusal(refused.into()), Ok(Refusal::Passing(_))),
                "{state:?}"
            );
        }
        let gone = FoldError::new(codes::ACCOUNT_NOT_FOUND, "gone");
        assert!(matches!(refusal(gone.into()), Ok(Refusal::Drops(_))));
    }
}
