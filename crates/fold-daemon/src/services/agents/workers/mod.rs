use std::collections::{BTreeSet, HashMap};

use fold_core::accounts::AccountName;
use fold_core::events::types;
use fold_core::policy::{self, Starter};
use fold_core::reviews::ScopeChoice;
use fold_core::roles::{
    AreaProfile, AreaProfileChange, CacheTtl, ServerGain, StartFacts, check_model,
    default_worker_name, first_turn, model_of_tasks, outside_area, resolve_model, server_gain,
    session_uuid, task_models_differ,
};
use fold_core::tasks::areas::{check_led_area, check_new_area};
use fold_core::{
    Actor, AgentName, AreaName, FoldError, LabelName, MessageId, NewEvent, ProjectConfig,
    ProposalId, ReviewBatchId, ReviewPlanId, Role, TaskId, Timestamp, WorkerName, WorkerState,
    WorkspaceId, codes,
};
use fold_store::agents::routes::{self, Route};
use fold_store::agents::{
    self, AreaRow, NewWorkerProcess, PreviousSessionRow, WorkerProcessRow, WorkerRow,
};
use fold_store::{SqliteConnection, StoreError, WriteTx};
use fold_store::{tasks, workspaces};
use serde_json::json;

use super::{AgentError, AgentService, SessionContext, main_actor};
use crate::services::events::EventBuffer;
use crate::services::projects::load_config;
use crate::services::reviews::checks::CancelTarget;
use crate::services::reviews::{Assignment, assign_reviews_in_tx};
use crate::services::tasks::assign_in_tx;
use tokio::sync::OwnedMutexGuard;

pub(crate) mod account;
mod back_to_todo;
mod fresh;
mod handoff;
mod limits;
mod logins;
mod output;
mod park_waits;
mod pause;
mod process;
mod queue;
mod resume_groups;
mod streams;
mod team_mode;

pub use account::{AccountSwitch, ProjectAccount, SwitchAgent};
pub use back_to_todo::SentBackToTodo;
pub use limits::WorkerLimitsChanged;
pub use logins::Verified;
pub use park_waits::{MAX_PARK_TASKS, follow_park_waits};
pub use pause::PauseState;
#[cfg(feature = "dev-launcher")]
pub use process::{DEV_STUB_COMMAND, DEV_STUB_DIR};
pub use process::{
    GOAL_PAUSE_TURN, Launcher, LoginsApplied, MCP_RETRY_TURN, OWN_WORK_AGAIN, PAUSE_TURN, Park,
    RESTART_TURN, ResumeGroups, StopTimeouts, Supervisor, UNREAD_AFTER_RESTART,
};
pub(crate) use queue::drop_in_tx as drop_queued_start_in_tx;
pub(crate) use queue::ordered as ordered_starts;
pub use queue::{
    QUEUE_PASS_EVERY, QueueEntry, QueuePass, QueueRetries, QueuedWorkerStart, RestartOutcome,
    StartOutcome, WaitingFor, follow_queued_starts,
};
pub use resume_groups::{DEFAULT_RESUME_GAP, DEFAULT_RESUME_GROUP};
pub use streams::{StreamFacts, WorkerStreams};
pub use team_mode::TeamModeState;

/// The failure reason of a worker whose session fold found gone when it resumed the worker.
pub(crate) const SESSION_LOST: &str = "session_lost";

/// Whether fold found the session of `worker` gone, so the worker takes no turn in that session until a start begins a new one.
pub(crate) fn session_lost(worker: &WorkerProcessRow) -> bool {
    worker.state == WorkerState::Failed && worker.failed_reason.as_deref() == Some(SESSION_LOST)
}

/// What `start_worker` asks for. `area` names the area of an area lead; a task worker takes its lead's area. `tasks` binds a task worker, and `proposals` or the open proposals of `plan` a reviewer.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct StartWorker {
    pub role: Option<Role>,
    pub name: Option<AgentName>,
    pub area: Option<AreaName>,
    pub tasks: Vec<TaskId>,
    pub proposals: Vec<ProposalId>,
    /// The review plan whose open proposals a reviewer gets, in place of `proposals`.
    pub plan: Option<ReviewPlanId>,
    /// The scopes the review lead chooses for the reviews of some of a reviewer's proposals; the others follow fold's suggestion.
    pub scopes: Vec<ScopeChoice>,
    pub model: Option<String>,
    /// Content from the starter for the worker's first turn; it is stored only while a queued start waits, and never logged.
    pub instructions: Option<String>,
}

/// What `start_worker` gave. An area or the review role keeps one lead, so a start for a lead that exists and has ended resumes that lead under its own name instead of starting a new agent.
#[derive(Debug, Clone)]
pub struct StartedWorker {
    pub worker: WorkerProcessRow,
    /// The start resumed the existing lead.
    pub resumed: bool,
    /// The name the start asked for that the resumed lead does not have.
    pub unused_name: Option<AgentName>,
}

/// What `stop_worker` gave.
#[derive(Debug, Clone)]
pub struct StoppedWorker {
    pub worker: WorkerProcessRow,
    /// The stop ended the worker's park and its waits.
    pub park_ended: bool,
}

/// One bounded read of the launch history for the workers in a reply. Neither a changed project selection nor a later process of the same agent describes the listed generation.
pub(crate) struct WorkerFacts<'a> {
    supervisor: Option<&'a Supervisor>,
    generations: HashMap<i64, u64>,
    routes: HashMap<String, Route>,
    previous: HashMap<AgentName, Vec<PreviousSessionRow>>,
    moves: HashMap<i64, fold_store::agents::moves::RuntimeMove>,
}

fn live_generation(supervisor: &Supervisor, row: &WorkerProcessRow) -> Option<u64> {
    let pid = u32::try_from(row.pid?).ok()?;
    supervisor.live_generation(&row.agent, pid)
}

impl WorkerFacts<'_> {
    pub fn has_native(&self, workers: &[WorkerProcessRow]) -> bool {
        workers.iter().any(|row| {
            self.routes
                .get(&row.session_id)
                .is_some_and(|route| route.native)
        })
    }

    /// The launch of this session, and whether the same process was attached throughout the read. An interrupted resume can leave the last launch but no running process.
    pub fn take_route(&mut self, row: &WorkerProcessRow) -> Option<(Route, bool)> {
        let running = self.route_of(row)?.1;
        let route = self.routes.remove(&row.session_id)?;
        Some((route, running))
    }

    /// The move a person confirmed for the row's current session that waits for its next safe boundary.
    pub fn pending_move(
        &self,
        row: &WorkerProcessRow,
    ) -> Option<&fold_store::agents::moves::RuntimeMove> {
        self.moves
            .get(&row.id)
            .filter(|found| found.is_pending() && found.session_id == row.session_id)
    }

    /// [`WorkerFacts::take_route`] that leaves the route for a later take.
    pub fn route_of(&self, row: &WorkerProcessRow) -> Option<(&Route, bool)> {
        let route = self.routes.get(&row.session_id)?;
        if route.started_at > row.started_at {
            return None;
        }
        let running = row.state.is_running()
            && route.started_at == row.started_at
            && route.pid == row.pid
            && self.generations.get(&row.id).is_some_and(|generation| {
                self.supervisor
                    .and_then(|supervisor| live_generation(supervisor, row))
                    == Some(*generation)
            });
        Some((route, running))
    }

    pub fn take_previous(
        &mut self,
        row: &WorkerProcessRow,
    ) -> impl Iterator<
        Item = (
            PreviousSessionRow,
            Option<(fold_core::config::Runtime, AccountName)>,
        ),
    > {
        self.previous
            .remove(&row.agent)
            .unwrap_or_default()
            .into_iter()
            // A concurrent refresh can put the listed session itself into history after the worker read.
            .take_while(move |session| session.session_id != row.session_id)
            .map(move |session| {
                let account = self
                    .routes
                    .remove(&session.session_id)
                    .map(|route| (route.runtime, route.account));
                (session, account)
            })
    }

    /// A named native folder identifies a private login. Only the owner's terminal may see a path in that folder.
    pub async fn transcripts(
        &self,
        rows: &[WorkerProcessRow],
        native_paths: bool,
    ) -> Vec<Option<String>> {
        let Some(supervisor) = self.supervisor else {
            return vec![None; rows.len()];
        };
        supervisor
            .transcripts(rows, &self.routes, native_paths)
            .await
    }
}

/// The stable code of an agent error for a log line.
pub(crate) fn code_of(error: &AgentError) -> &'static str {
    error.log_code()
}

/// A fresh Claude Code session id for a new worker, a lead's fresh context or a worker whose session is gone.
fn new_session() -> Result<String, AgentError> {
    Ok(new_session_id()?)
}

/// A random Claude Code session id, for every session fold starts: a worker's, and a human's main session that `fld claude` starts.
pub fn new_session_id() -> Result<String, FoldError> {
    let mut bytes = [0_u8; 16];
    getrandom::fill(&mut bytes).map_err(|_| {
        FoldError::new(
            codes::INTERNAL_ERROR,
            "the system could not give random bytes",
        )
    })?;
    Ok(session_uuid(bytes))
}

/// The longest `wait_for` of a park, in characters: a few words that fit the chip's details.
pub const WAIT_FOR_MAX: usize = 200;

fn invalid(message: &str, hint: &str) -> AgentError {
    FoldError::new(codes::INVALID_REQUEST, message)
        .with_hint(hint)
        .into()
}

/// A start names each task or proposal once: the claim it gives for the first would refuse the second.
fn named_once<T: Ord>(ids: &[T], field: &str) -> Result<(), AgentError> {
    let distinct: std::collections::BTreeSet<&T> = ids.iter().collect();
    if distinct.len() == ids.len() {
        return Ok(());
    }
    Err(FoldError::new(
        codes::INVALID_REQUEST,
        format!("start_worker names each of its {field} once"),
    )
    .with_details([("field", json!(field))])
    .with_hint("call start_worker again without the repeated id")
    .into())
}

fn not_supervised(agent: &AgentName) -> AgentError {
    FoldError::new(
        codes::WORKER_PROCESS_NOT_FOUND,
        format!("fold runs no worker named {agent}"),
    )
    .with_details([("agent", json!(agent.as_str()))])
    .with_hint("call list_workers")
    .into()
}

/// Refuses a start inside the transaction that would move a row to `starting` while the project's agents are paused. An automatic resume that this refuses stays owed and is served at the resume.
pub(super) async fn refuse_while_paused(tx: &mut WriteTx) -> Result<(), AgentError> {
    refuse_while_paused_on(tx.conn()).await
}

/// [`refuse_while_paused`] on any connection, such as a read that checks a queued start's place before its start.
pub(super) async fn refuse_while_paused_on(conn: &mut SqliteConnection) -> Result<(), AgentError> {
    if agents::pause_state(conn).await?.is_paused() {
        return Err(FoldError::new(
            codes::PROJECT_PAUSED,
            "the agents of this project are paused, so fold starts no worker",
        )
        .with_hint("start it again after resume_project; only the user decides when to resume")
        .into());
    }
    Ok(())
}

/// Refuses, inside the transaction that would run the task worker `row` again, a row whose bound tasks a paused goal holds: its process stays ended with its claims, files and session, and the resume of the goal queues it to run again. `actor` chooses the refusal's hint. Every other role runs on, since a goal's pause is no freeze of its reviews or integrations.
pub(super) async fn refuse_while_goal_holds(
    conn: &mut SqliteConnection,
    actor: &Actor,
    row: &WorkerProcessRow,
) -> Result<(), AgentError> {
    if row.role != Role::TaskWorker {
        return Ok(());
    }
    match crate::services::tasks::hold_refusal(conn, actor, &row.tasks).await? {
        Some(refusal) => Err(refusal.into()),
        None => Ok(()),
    }
}

/// Whether `error` is the refusal of [`refuse_while_paused`], of [`refuse_while_goal_holds`] or of a worker that a goal's pause or cancellation stopped ([`fold_core::tasks::goal_control::stopped_by_goal`]): each leaves a resume that fold owes owed, for the resume of the project, the goal's queued start of the worker or a person's or lead's start to serve.
pub(super) fn is_paused_refusal(error: &AgentError) -> bool {
    matches!(error, AgentError::Fold(error) if [codes::PROJECT_PAUSED, codes::GOAL_PAUSED].contains(&error.code())
        || fold_core::tasks::goal_control::is_stopped_by_goal(error))
}

/// Whether `error` refused a task worker's start because a person paused the goal of its task, so a queued start waits for the goal's resume.
pub(super) fn is_goal_pause_refusal(error: &AgentError) -> bool {
    matches!(error, AgentError::Fold(error) if error.code() == codes::GOAL_PAUSED
        && !fold_core::tasks::goal_control::is_stopped_by_goal(error))
}

/// Whether `error` is a task worker start that the setup preflight of main refused: it failed, or its result is not there yet.
pub(super) fn is_preflight_refusal(error: &AgentError) -> bool {
    matches!(error, AgentError::Fold(error) if error.code() == codes::SETUP_PREFLIGHT_FAILED || error.code() == codes::SETUP_PREFLIGHT_PENDING)
}

/// Whether `error` is a start that the worker limits refused.
pub(super) fn is_limit_refusal(error: &AgentError) -> bool {
    matches!(error, AgentError::Fold(error) if error.code() == codes::WORKER_LIMIT_REACHED)
}

fn area_not_found(area: &AreaName) -> AgentError {
    area_missing(area).into()
}

fn area_missing(area: &AreaName) -> FoldError {
    FoldError::new(codes::AREA_NOT_FOUND, format!("area {area} does not exist"))
        .with_details([("area", json!(area.as_str()))])
        .with_hint("call list_workers to see the areas")
}

/// The area `name` for a read that a caller scopes to one area, or `area_not_found`.
pub(crate) async fn named_area<E: From<StoreError> + From<FoldError>>(
    pool: &fold_store::SqlitePool,
    name: &AreaName,
) -> Result<AreaRow, E> {
    agents::find_area(pool, name)
        .await?
        .ok_or_else(|| area_missing(name).into())
}

/// What a start's transaction gave the new worker besides its claims: the workspaces it adopted, whose live owner changes after the commit, and the batch made of its proposals.
#[derive(Default)]
struct Assigned {
    adopted: Vec<WorkspaceId>,
    batch: Option<ReviewBatchId>,
    /// The proposals the start gave the reviewer: its request's, or its plan's open ones.
    proposals: Vec<ProposalId>,
}

/// What a start found inside its transaction: a new worker, or a lead that exists and is stopped and resumes instead.
enum Started {
    New(Box<WorkerProcessRow>),
    Resume(AgentName),
}

impl AgentService {
    /// How many notices wait for the restart of `agent`, whose newest turn stopped. A test hook: the integration tests wait on it, and the daemon never calls it.
    #[doc(hidden)]
    pub fn notices_held_for_stop(&self, agent: &AgentName) -> usize {
        self.workers
            .as_ref()
            .map_or(0, |supervisor| supervisor.held_for_stop(agent))
    }

    fn supervisor(&self) -> Result<&Supervisor, AgentError> {
        self.workers.as_ref().ok_or_else(|| {
            FoldError::new(
                codes::INTERNAL_ERROR,
                "this service runs no worker processes",
            )
            .into()
        })
    }

    /// Who the actor is for the worker rules: a human, the main agent, an agent that is neither, a supervised worker of some role or the daemon.
    pub async fn starter(&self, actor: &Actor) -> Result<Starter, AgentError> {
        let supervised = match actor {
            Actor::Agent(agent) => {
                let mut conn = self
                    .store
                    .read()
                    .acquire()
                    .await
                    .map_err(StoreError::from)?;
                agents::find_worker_process(&mut conn, &agent.agent)
                    .await?
                    .map(|row| (row.role, row.area))
            }
            Actor::Human { .. } | Actor::System => None,
        };
        Ok(Starter::of(actor, supervised))
    }

    /// Defines area `name` over the tasks labelled `label`, with its `profile`. The label must exist; an area name or label that another area has is refused with `area_exists`, and a label that shares a task that is not archived with another area's label is refused with `two_areas` (`check_new_area`), so no task gains a second area.
    pub async fn define_area(
        &self,
        actor: &Actor,
        name: &AreaName,
        label: &LabelName,
        profile: &AreaProfile,
    ) -> Result<AreaRow, AgentError> {
        let starter = self.starter(actor).await?;
        policy::can_define_area(&starter).map_err(FoldError::from)?;
        let now = self.clock.now();
        let by = actor.event_actor();
        let mut buffer = EventBuffer::new();
        let area = self
            .store
            .write(async |tx| {
                let label_id = agents::label_id(tx.conn(), label).await?.ok_or_else(|| {
                    FoldError::new(
                        codes::LABEL_NOT_FOUND,
                        format!("label {label} does not exist"),
                    )
                    .with_details([("label", json!(label.as_str()))])
                    .with_hint("create it with create_label first")
                })?;
                let areas = agents::list_areas(tx.conn()).await?;
                let taken = areas
                    .iter()
                    .find(|area| area.name == *name || area.label_id == label_id);
                if let Some(taken) = taken {
                    return Err(FoldError::new(
                        codes::AREA_EXISTS,
                        format!("area {} already owns this name or label", taken.name),
                    )
                    .with_details([("area", json!(taken.name.as_str()))])
                    .with_hint("call list_workers to see the areas")
                    .into());
                }
                let labelled: Vec<(TaskId, Vec<LabelName>)> =
                    tasks::labels_by_task(tx.conn(), false)
                        .await?
                        .into_iter()
                        .map(|(task, labels)| {
                            (task, labels.into_iter().map(|label| label.name).collect())
                        })
                        .collect();
                let existing: Vec<(AreaName, LabelName)> = areas
                    .into_iter()
                    .map(|area| (area.name, area.label))
                    .collect();
                check_new_area(name, label, &labelled, &existing)?;
                let area_id = agents::insert_area(tx, name, label_id, by.as_str(), now).await?;
                if !profile.is_empty() {
                    agents::set_area_profile(tx, area_id, profile).await?;
                }
                let event = NewEvent::new(types::AREA_DEFINED, by.clone())?
                    .data(json!({"area": name.as_str(), "label": label.as_str()}))?;
                buffer.append(tx, &event, now).await?;
                agents::find_area(tx.conn(), name)
                    .await?
                    .ok_or(StoreError::Corrupt("areas"))
                    .map_err(AgentError::from)
            })
            .await?;
        self.bus.publish(buffer);
        Ok(area)
    }

    /// Changes the profile of area `name`. While an active goal has open work in the area, a model of a provider its granted delegation does not list and a server the area's lead or task workers gain are a person's decision (`policy::can_widen_goal_area`). Running workers keep what they started with; the next start, restart or resume of a lead or a task worker of the area gets the new profile.
    pub async fn update_area(
        &self,
        actor: &Actor,
        name: &AreaName,
        change: &AreaProfileChange,
    ) -> Result<AreaRow, AgentError> {
        let starter = self.starter(actor).await?;
        policy::can_update_area(&starter).map_err(FoldError::from)?;
        check_led_area(name)?;
        let roles = self.worker_config().await.map_or([None, None], |config| {
            [Role::AreaLead, Role::TaskWorker].map(|role| config.role(role).mcp)
        });
        let now = self.clock.now();
        let by = actor.event_actor();
        let mut buffer = EventBuffer::new();
        let area = self
            .store
            .write(async |tx| {
                let area = agents::find_area(tx.conn(), name)
                    .await?
                    .ok_or_else(|| area_not_found(name))?;
                let profile = change.apply(&area.profile);
                let mode = self.main_mode(tx.conn(), actor).await?;
                let reach = GoalAreaReach {
                    starter: &starter,
                    mode,
                    area: name,
                    now,
                };
                reach
                    .require_area(tx.conn(), &area.profile, &profile, &roles)
                    .await?;
                agents::set_area_profile(tx, area.id, &profile).await?;
                let event = NewEvent::new(types::AREA_UPDATED, by.clone())?
                    .data(json!({"area": name.as_str(), "fields": change.fields()}))?;
                buffer.append(tx, &event, now).await?;
                agents::find_area(tx.conn(), name)
                    .await?
                    .ok_or(StoreError::Corrupt("areas"))
                    .map_err(AgentError::from)
            })
            .await?;
        self.bus.publish(buffer);
        Ok(area)
    }

    /// The areas a lead owns, in name order: every area but Main, which has no lead or profile.
    pub async fn list_areas(&self) -> Result<Vec<AreaRow>, AgentError> {
        let mut areas = agents::list_areas(self.store.read()).await?;
        areas.retain(|area| !area.name.is_main());
        Ok(areas)
    }

    /// [`AgentService::list_areas`], or only the area `area` when it is given; an unknown area is `area_not_found`.
    pub async fn list_areas_in(&self, area: Option<&AreaName>) -> Result<Vec<AreaRow>, AgentError> {
        match area {
            None => self.list_areas().await,
            Some(name) => Ok(vec![
                named_area::<AgentError>(self.store.read(), name).await?,
            ]),
        }
    }

    /// The project's worker settings from `.fold/config.toml`, or its defaults when there is no file; `None` when the service knows no project folder or the file does not parse, so a list still answers.
    pub async fn worker_config(&self) -> Option<ProjectConfig> {
        load_config(self.config_paths()?).await.ok()
    }

    /// The prompt cache lifetime of the worker process that runs `session`: the project's `cache_ttl` for the worker's role, or the role's default when the configuration cannot be read, as a launch would see it. `None` when no worker process of the session's own agent runs the session, such as the main agent's session or a session that a person opened by hand under a worker's name.
    pub async fn session_cache_ttl(&self, session: &SessionContext) -> Option<CacheTtl> {
        let agent = session.agent.as_ref()?;
        if session.peer.worker() != Some(agent) {
            return None;
        }
        let process = self.get_worker(agent).await.ok()?;
        Some(match self.worker_config().await {
            Some(config) => config.role(process.role).cache_ttl,
            None => process.role.default_cache_ttl(),
        })
    }

    pub(crate) async fn worker_facts(
        &self,
        rows: &[WorkerProcessRow],
    ) -> Result<WorkerFacts<'_>, AgentError> {
        let supervisor = self.workers.as_ref();
        let generations = rows
            .iter()
            .filter_map(|row| {
                live_generation(supervisor?, row).map(|generation| (row.id, generation))
            })
            .collect();
        Ok(WorkerFacts {
            supervisor,
            generations,
            previous: self.previous_sessions_of(rows).await?,
            routes: routes::for_workers(self.store.read(), rows).await?,
            moves: fold_store::agents::moves::all(self.store.read())
                .await?
                .into_iter()
                .collect(),
        })
    }

    /// Whether the worker is idle or working in a session that last read other role, skill or tool text than the fld that runs the daemon gives its role, so its next turn starts with the update note, or, for an area lead or the review lead, its next turn end asks it to hand off; `false` for a worker that is starting, whose new session records the fingerprint only once its process is in place, for one that is stopping and takes no more turns, for one that does not run, and for a service that runs no worker processes.
    pub fn on_older_fold(&self, row: &WorkerProcessRow) -> bool {
        let Some(supervisor) = &self.workers else {
            return false;
        };
        matches!(
            row.state,
            fold_core::WorkerState::Idle | fold_core::WorkerState::Working
        ) && fold_core::roles::needs_update_note(
            row.fold_fingerprint.as_deref(),
            supervisor.fingerprint(row.role).as_deref(),
        )
    }

    pub async fn list_workers(&self) -> Result<Vec<WorkerProcessRow>, AgentError> {
        let mut conn = self
            .store
            .read()
            .acquire()
            .await
            .map_err(StoreError::from)?;
        Ok(agents::list_worker_processes(&mut conn).await?)
    }

    /// The worker processes the screens show, in start order: every one that is not stopped and the few that stopped last. [`AgentService::list_workers`] keeps the whole history.
    pub async fn list_current_workers(&self) -> Result<Vec<WorkerProcessRow>, AgentError> {
        let mut conn = self
            .store
            .read()
            .acquire()
            .await
            .map_err(StoreError::from)?;
        Ok(agents::list_current_worker_processes(&mut conn).await?)
    }

    /// [`AgentService::list_workers`], only the workers of the area `area` and of the role `role` when they are given; an unknown area is `area_not_found`.
    pub async fn list_workers_in(
        &self,
        area: Option<&AreaName>,
        role: Option<Role>,
    ) -> Result<Vec<WorkerProcessRow>, AgentError> {
        if let Some(name) = area {
            named_area::<AgentError>(self.store.read(), name).await?;
        }
        let mut workers = self.list_workers().await?;
        workers.retain(|worker| {
            area.is_none_or(|name| worker.area.as_ref() == Some(name))
                && role.is_none_or(|role| worker.role == role)
        });
        Ok(workers)
    }

    pub async fn get_worker(&self, agent: &AgentName) -> Result<WorkerProcessRow, AgentError> {
        let mut conn = self
            .store
            .read()
            .acquire()
            .await
            .map_err(StoreError::from)?;
        agents::find_worker_process(&mut conn, agent)
            .await?
            .ok_or_else(|| not_supervised(agent))
    }

    /// Whether a task worker start waits for the setup preflight of main: one runs its setup now, or main's checks file has no stored result, which this starts in the background. A service without the review service, such as the one that runs the queued starts, reads only the preflight lock: a preflight holds it from before it reads main until its result is stored, so a queued start that meets it waits for it to free and then tries again.
    async fn setup_preflight_due(&self) -> Result<bool, AgentError> {
        if let Some(reviews) = &self.reviews {
            return Ok(reviews.setup_preflight_due().await?);
        }
        Ok(self.preflight_held())
    }

    /// Whether a setup preflight of main holds its lock now; `false` for a service without the lock. The queue reads only this, as the start of a queued task worker does.
    fn preflight_held(&self) -> bool {
        self.preflight
            .as_ref()
            .is_some_and(|lock| lock.try_lock().is_err())
    }

    /// The live task workspaces of `tasks` that a new task worker may adopt, each with its operation lock held, taken before the start's transaction as `claim_task` takes it: the adoption then waits for a sync, restore or record of the old owner. Only a task worker is started for tasks.
    async fn lock_task_workspaces(
        &self,
        role: Role,
        tasks: &[TaskId],
    ) -> Result<Vec<(TaskId, WorkspaceId, OwnedMutexGuard<()>)>, AgentError> {
        let mut held = Vec::new();
        if role != Role::TaskWorker {
            return Ok(held);
        }
        let mut live = Vec::new();
        for task in tasks {
            if let Some(workspace) =
                workspaces::live_task_workspace(self.store.read(), *task).await?
            {
                live.push((*task, workspace.id));
            }
        }
        // In id order, so two starts with overlapping tasks never hold one lock each while waiting for the other's.
        live.sort_by_key(|(_, workspace)| *workspace);
        for (task, workspace) in live {
            held.push((task, workspace, self.ops.lock(workspace).await));
        }
        Ok(held)
    }

    /// Starts a worker agent: the agent and its main worker, its process row in state `starting`, its binding and its claims, in one transaction with `worker.started`; then its Claude Code process with its first turn. Only a lead claims, so the start gives the new worker its work: a task worker the implementation claim on each of its tasks (see [`assign_in_tx`]), a reviewer the review claim on its one proposal or a batch of its two or more (see [`assign_reviews_in_tx`]); a reviewer started for a review plan gets the plan's open proposals, the plan's waiting tasks leave it, and the plan records the reviewer and the batch with `review.plan_started`. A claim that cannot be given refuses the whole start, so no worker runs without its claims. A task worker is refused for a human task (`task_needs_human`) and for a task on hold (`task_on_hold`). A task worker's start is refused at once with `setup_preflight_pending` while the setup preflight of main runs or has no result for main's checks file, which the start then runs in the background, and with `setup_preflight_failed` while the newest result is a failure that no human let pass. An agent's start of a task worker or a reviewer that would take a place a resume fold owes waits for is refused with `worker_limit_reached` and the reason `owed_resume_waits`, so the owed resumes go first; a person's start obeys only the limits. A task worker whose tasks name different models is refused with `task_models_differ`. The start's `model` becomes the worker's requested model, which each later launch runs before the model of its tasks, area and role. A lead whose area or role already has a stopped or failed lead resumes that lead instead, under its own name whatever name the start asked for, with the start's `model` as its requested model or, without one, the request it has, and starts it in a new session when its old one is gone; [`StartedWorker`] says so.
    pub async fn start_worker(
        &self,
        actor: &Actor,
        request: StartWorker,
    ) -> Result<StartedWorker, AgentError> {
        self.start_worker_with(actor, request, None).await
    }

    /// [`AgentService::start_worker`] that, with `queued`, runs the queued start of that row id: the row ends `started` in the start's transaction, which a start that ended already refuses, the start lets the owed resumes go first whoever queued it, `worker.started` says `queued`, and its starter gets a notice in the same transaction.
    pub(super) async fn start_worker_with(
        &self,
        actor: &Actor,
        request: StartWorker,
        queued: Option<i64>,
    ) -> Result<StartedWorker, AgentError> {
        let supervisor = self.supervisor()?.clone();
        let (role, area) = {
            let mut conn = self
                .store
                .read()
                .acquire()
                .await
                .map_err(StoreError::from)?;
            let mode = self.main_mode(&mut conn, actor).await?;
            let checked = check_start(&mut conn, actor, &request, self.clock.now(), mode).await?;
            (checked.role, checked.area)
        };
        let config = load_config(supervisor.paths()).await?;
        let role_config = config.role(role);
        if role == Role::Reviewer
            && role_config.runtime == fold_core::config::Runtime::Omp
            && (request.plan.is_some() || request.proposals.len() != 1)
        {
            return Err(FoldError::new(
                codes::INVALID_REQUEST,
                "omp needs a single proposal, not a review plan or batch",
            )
            .with_hint("start one reviewer per proposal or ask a human to select Claude Code")
            .into());
        }
        // An omp role needs its login now. A Claude Code role is refused here only for an account without a Claude Code login; any other miss waits at launch for a working login.
        if let Err(refusal) = supervisor
            .resolve_account(&config, role_config.runtime, role_config.model.as_deref())
            .await
            && (role_config.runtime == fold_core::config::Runtime::Omp
                || refusal.code() == codes::ACCOUNT_RUNTIME_MISMATCH)
        {
            // The fix is a choice in Settings or a login on the host, which only a person makes.
            let starter = self.starter(actor).await?;
            let step = refusal
                .hint()
                .map(|step| policy::account_step(&starter, step));
            return Err(match step {
                Some(step) => refusal.with_hint(step),
                None => refusal,
            }
            .into());
        }
        // A new task worker or reviewer never ran on a login, so a drain refuses it as a disable does; a lead's start can resume a session that a drain lets go on, and its launch decides.
        if matches!(role, Role::TaskWorker | Role::Reviewer) {
            let starter = self.starter(actor).await?;
            if let Some(refusal) = supervisor
                .new_binding_refusal(
                    &config,
                    role_config.runtime,
                    role_config.model.as_deref(),
                    |step| policy::account_step(&starter, step),
                )
                .await
            {
                return Err(refusal.into());
            }
        }
        let session = new_session()?;
        let by = actor.event_actor();
        let clock = &*self.clock;
        let limits = config.workers.limits();
        let lease_minutes = self.lease_minutes().await?;
        if role == Role::TaskWorker && self.setup_preflight_due().await? {
            return Err(crate::services::reviews::checks::setup_preflight_pending().into());
        }
        let held = self.lock_task_workspaces(role, &request.tasks).await?;
        let own = match actor {
            Actor::Agent(agent) => Some(&agent.agent),
            Actor::Human { .. } | Actor::System => None,
        };
        let mut buffer = EventBuffer::new();
        let mut assigned = Assigned::default();
        let started = self
            .store
            .write(async |tx| {
                // The versions of a new reviewer's proposals can be dated past the clock by the floor of `start_ordered_now`, so its start takes the floor too. Another role keeps the clock: a new agent has no rows of its own work from before its start, except a review of a proposal a new task worker takes over, which at worst resumes it once more.
                let now = if role == Role::Reviewer {
                    crate::services::start_ordered_now(tx, clock).await?
                } else {
                    clock.now()
                };
                let StartChecks {
                    area_row,
                    task_models,
                    ..
                } = {
                    let mode = self.main_mode(tx.conn(), actor).await?;
                    check_start(tx.conn(), actor, &request, now, mode).await?
                };
                refuse_while_paused(tx).await?;
                let requested = request.model.as_deref();
                match role {
                    Role::AreaLead => {
                        if let Some(lead) = area_row.as_ref().and_then(|area| area.lead.clone()) {
                            return existing_lead(tx, lead, requested).await;
                        }
                    }
                    Role::ReviewLead => {
                        if let Some(lead) = agents::review_lead(tx.conn()).await? {
                            return existing_lead(tx, lead, requested).await;
                        }
                    }
                    Role::TaskWorker => {
                        if let Some(row) =
                            fold_store::reviews::preflight::latest_preflight(tx.conn()).await?
                            && row.refuses_starts()
                        {
                            return Err(crate::services::reviews::checks::setup_preflight_refusal(
                                &row,
                            )
                            .into());
                        }
                    }
                    Role::Reviewer | Role::Main => {}
                }
                let task_model = model_of_tasks(
                    task_models
                        .iter()
                        .map(|(task, model)| (*task, model.as_deref())),
                );
                let model = resolve_model(
                    role,
                    requested,
                    task_model,
                    area_row.as_ref().map(|area| &area.profile),
                    &role_config,
                )
                .map(str::to_owned);
                role_config.runtime.check_launch_models(role,role_config.model.as_deref(),[requested,task_model,model.as_deref()])?;
                let turn = match queued {
                    Some(_) => limits::Turn::Owed {
                        agent: None,
                        tool: "start_worker",
                    },
                    None => limits::Turn::of(actor, "start_worker"),
                };
                limits::check_running(
                    tx.conn(),
                    limits,
                    role,
                    area_row.as_ref().map(|area| (area.id, &area.name)),
                    turn,
                )
                .await?;
                let name = match &request.name {
                    Some(name) => {
                        if agents::find_agent(tx.conn(), name).await?.is_some() {
                            return Err(FoldError::new(
                                codes::WORKER_EXISTS,
                                format!("an agent named {name} exists"),
                            )
                            .with_details([("agent", json!(name.as_str()))])
                            .with_hint("pick another name or leave name out")
                            .into());
                        }
                        name.clone()
                    }
                    None => free_name(tx, role, area.as_ref()).await?,
                };
                let agent_id = agents::insert_agent(tx, &name, now).await?;
                let main = WorkerName::main(&name);
                let worker_id = agents::insert_worker(tx, agent_id, &main, now).await?;
                for (kind, data) in [
                    (types::AGENT_REGISTERED, json!({"agent": name.as_str()})),
                    (
                        types::WORKER_REGISTERED,
                        json!({"agent": name.as_str(), "worker": main.as_str()}),
                    ),
                ] {
                    let event = NewEvent::new(kind, main_actor(&name))?.data(data)?;
                    buffer.append(tx, &event, now).await?;
                }
                let id = agents::insert_worker_process(
                    tx,
                    &NewWorkerProcess {
                        agent_id,
                        role,
                        area_id: area_row.as_ref().map(|area| area.id),
                        model: model.as_deref(),
                        session_id: &session,
                        started_by: by.as_str(),
                        now,
                    },
                )
                .await?;
                agents::set_requested_model(tx, id, requested).await?;
                routes::plan(tx, id, role_config.runtime, role_config.model.as_deref()).await?;
                if let Some(queued) = queued {
                    queue::mark_started(tx, queued, id, now).await?;
                }
                for task in &request.tasks {
                    agents::bind_task(tx, id, *task).await?;
                }
                let plan_start = match request.plan {
                    Some(plan) => {
                        Some(crate::services::reviews::take_plan_for_start(tx, plan, now).await?)
                    }
                    None => None,
                };
                let proposals = plan_start.as_ref().map_or_else(
                    || request.proposals.clone(),
                    |start| start.proposals.clone(),
                );
                for proposal in &proposals {
                    if role_config.runtime==fold_core::config::Runtime::Omp {
                        super::reviewer::pending_version(tx.conn(),*proposal,&name).await?;
                        if fold_store::reviews::batches::open_batch_of(tx.conn(),*proposal).await?.is_some() {
                            return Err(FoldError::new(codes::INVALID_REQUEST,"omp cannot take a batch review")
                                .with_hint("leave the batch with its reviewer or select Claude Code before assignment").into());
                        }
                    }
                    if !agents::bind_proposal(tx, id, *proposal).await? {
                        return Err(crate::services::reviews::proposal_missing(*proposal).into());
                    }
                }
                if role == Role::AreaLead
                    && let Some(area) = &area_row
                {
                    agents::set_area_lead(tx, area.id, agent_id).await?;
                }
                let mut data = json!({
                    "agent": name.as_str(),
                    "role": role.as_str(),
                    "area": area.as_ref().map(AreaName::as_str),
                    "tasks": request.tasks.iter().map(ToString::to_string).collect::<Vec<_>>(),
                    "proposals": proposals.iter().map(ToString::to_string).collect::<Vec<_>>(),
                    "plan": request.plan.map(|plan| plan.to_string()),
                    "model": model,
                });
                if queued.is_some() {
                    data["queued"] = json!(true);
                }
                let event = NewEvent::new(types::WORKER_STARTED, by.clone())?.data(data)?;
                buffer.append(tx, &event, now).await?;
                if queued.is_some() {
                    queue::tell_started_in_tx(
                        tx,
                        &mut buffer,
                        &by,
                        &name,
                        &request.tasks,
                        &proposals,
                        now,
                    )
                    .await?;
                }
                let worker = WorkerRow {
                    id: worker_id,
                    agent_id,
                    name: main,
                    last_call_at: None,
                    activity: None,
                };
                for task in &request.tasks {
                    let workspace = held
                        .iter()
                        .find(|(held, _, _)| held == task)
                        .map(|(_, workspace, _)| *workspace);
                    let assign = crate::services::tasks::Assign {
                        task: *task,
                        workspace,
                        starter: own,
                    };
                    let claimed =
                        assign_in_tx(tx, &mut buffer, &worker, assign, now, lease_minutes).await?;
                    if let (true, Some(workspace)) = (claimed.adopted, claimed.workspace) {
                        assigned.adopted.push(workspace);
                    }
                }
                let lease = lease_minutes;
                crate::services::reviews::free_reviews_for_start(
                    tx,
                    &mut buffer,
                    &worker,
                    &proposals,
                    own,
                    lease,
                    now,
                )
                .await?;
                if !proposals.is_empty() {
                    let assignment = Assignment {
                        proposals: &proposals,
                        scopes: &request.scopes,
                        by: &by,
                    };
                    assigned.batch = assign_reviews_in_tx(
                        tx,
                        &mut buffer,
                        &worker,
                        &assignment,
                        lease_minutes,
                        now,
                    )
                    .await?;
                }
                if let Some(start) = &plan_start {
                    crate::services::reviews::mark_plan_started(
                        tx,
                        &mut buffer,
                        &by,
                        start,
                        &name,
                        assigned.batch,
                        now,
                    )
                    .await?;
                }
                assigned.proposals = proposals;
                let row = agents::find_worker_process(tx.conn(), &name)
                    .await?
                    .ok_or(StoreError::Corrupt("worker_processes"))?;
                Ok::<_, AgentError>(Started::New(Box::new(row)))
            })
            .await?;
        drop(held);
        self.bus.publish(buffer);
        if let (Some(live), Started::New(row)) = (&self.live, &started) {
            let holder = WorkerName::main(&row.agent);
            for workspace in &assigned.adopted {
                live.set_worker(*workspace, &holder);
            }
            // `worker.started` went out before the adopted workspaces named their new owner, so the watches follow the owner again now.
            if !assigned.adopted.is_empty() {
                live.follow_owners().await;
            }
        }
        let area_now = match &area {
            Some(area) => agents::find_area(self.store.read(), area).await?,
            None => None,
        };
        let label = area_now.as_ref().map(|area| area.label.clone());
        let coordinator = own.filter(|_| {
            role == Role::TaskWorker && area_now.as_ref().is_some_and(|area| area.lead.is_none())
        });
        let knowledge = {
            let mut conn = self
                .store
                .read()
                .acquire()
                .await
                .map_err(StoreError::from)?;
            fold_store::tasks::knowledge::switch(&mut conn)
                .await?
                .is_some_and(|row| row.enabled)
        };
        let turn = |name: &AgentName| {
            first_turn(&StartFacts {
                role,
                name,
                area: area.as_ref().zip(label.as_ref()),
                tasks: &request.tasks,
                proposals: &assigned.proposals,
                batch: assigned.batch,
                coordinator,
                knowledge,
                instructions: request.instructions.as_deref(),
            })
        };
        match started {
            Started::New(row) => {
                supervisor
                    .launch(&row, false, Some(turn(&row.agent)))
                    .await?;
                Ok(StartedWorker {
                    worker: self.get_worker(&row.agent).await?,
                    resumed: false,
                    unused_name: None,
                })
            }
            Started::Resume(agent) => {
                let text = turn(&agent);
                let resumed = supervisor
                    .resume_as(&agent, text, "start_worker", process::Asker::of(actor))
                    .await?;
                if let Some(watch) = resumed {
                    tokio::spawn(supervisor.clone().restart_lost(
                        agent.clone(),
                        watch,
                        request.instructions.clone(),
                    ));
                }
                Ok(StartedWorker {
                    worker: self.get_worker(&agent).await?,
                    resumed: true,
                    unused_name: request.name.filter(|name| *name != agent),
                })
            }
        }
    }

    /// Stops a running worker on request: see [`Supervisor`] for the steps. Whoever may start a worker of its role may stop it. A worker that is not running keeps its state. The stop ends the park of a parked worker, running or ended, with its waits, and says so in `park_ended` and in the `worker.stopped` data, so fold tells the parker nothing more and the worker's claims go stale after their lease; the stop of a parked worker that has ended starts no process and appends that `worker.stopped` as `actor`. When the call stopped a running worker, each running proposal-stage check run that the worker asked for or that runs in its own task workspace is then cancelled by `actor`, with the stop of the worker as its cause, as [`AgentService::cancel_check_runs`] does; a run of another agent's workspace or review checkout of the same task keeps running, and a worker that had ended already, such as one fold stopped once its proposal was sent, keeps its runs, because fold resumes it with their result. A human's stop of the supervised main holds it: fold starts it for no work of its own until a human starts it again.
    pub async fn stop_worker(
        &self,
        actor: &Actor,
        agent: &AgentName,
    ) -> Result<StoppedWorker, AgentError> {
        let supervisor = self.supervisor()?.clone();
        let row = self.get_worker(agent).await?;
        let starter = self.starter(actor).await?;
        policy::can_stop_worker(&starter, row.role, row.area.as_ref()).map_err(FoldError::from)?;
        let hold = row.role == Role::Main && matches!(actor, Actor::Human { .. });
        let stop = supervisor
            .stop_plain(agent, hold, actor.event_actor())
            .await?;
        if stop.stopped {
            self.cancel_check_runs(actor, CancelTarget::Worker(agent.clone()))
                .await;
        }
        Ok(StoppedWorker {
            worker: self.get_worker(agent).await?,
            park_ended: stop.park_ended,
        })
    }

    /// Stops the worker `agent` as [`AgentService::stop_worker`] does and parks it: it waits for the go of the agent that calls, which `wait_for` describes in a few words. While that agent runs, fold keeps the worker's claims from going stale, and every view shows the wait instead of a stall; the caller's message, or a person's, resumes it in its own session, and another agent's message waits for that go. A worker that has ended already is parked without a stop and keeps its check runs; a worker that the park stops has its running check runs cancelled as for a stop. Only an agent parks a worker; `wait_for` is refused with `invalid_request` when it is blank, holds a line break or is longer than [`WAIT_FOR_MAX`] characters.
    ///
    /// `tasks` (1 to [`MAX_PARK_TASKS`], a repeat counted once) and `ask` name what the go waits for: once every named task is Done or archived and the ask is answered or closed, fold tells the caller with one message (see [`follow_park_waits`]). Either one parks the worker without `wait_for`, which then gets a text that names them. Each park replaces the waits of the last, and a start of the worker ends them. The checks of the waits are those of the park transaction: `task_not_found`, `task_closed` for an archived task that is not Done, `message_not_found` and `ask_not_open`.
    pub async fn park_worker(
        &self,
        actor: &Actor,
        agent: &AgentName,
        wait_for: Option<&str>,
        tasks: Option<&[TaskId]>,
        ask: Option<MessageId>,
    ) -> Result<WorkerProcessRow, AgentError> {
        let tasks: Vec<TaskId> = match tasks {
            None => Vec::new(),
            Some(tasks) => {
                let distinct: BTreeSet<TaskId> = tasks.iter().copied().collect();
                if distinct.is_empty() || distinct.len() > MAX_PARK_TASKS {
                    return Err(FoldError::new(
                        codes::INVALID_REQUEST,
                        format!("wait_for_tasks names 1 to {MAX_PARK_TASKS} tasks"),
                    )
                    .with_details([("field", json!("wait_for_tasks"))])
                    .with_hint("pass the tasks the worker waits for, or leave wait_for_tasks out")
                    .into());
                }
                distinct.into_iter().collect()
            }
        };
        let wait_for = match wait_for.map(str::trim) {
            Some(text) => {
                if text.is_empty()
                    || text.contains(['\n', '\r'])
                    || text.chars().count() > WAIT_FOR_MAX
                {
                    return Err(invalid(
                        "wait_for must be a few words on one line, at most 200 characters",
                        "pass what the worker waits for, such as wait_for: \"my go after the T-288 migration\", or leave wait_for, wait_for_tasks and wait_for_ask out for a plain stop",
                    ));
                }
                text.to_owned()
            }
            None => park_waits::default_wait_for(&tasks, ask).ok_or_else(|| {
                invalid(
                    "a park names wait_for, wait_for_tasks or wait_for_ask",
                    "pass what the worker waits for, or call stop_worker with only name for a plain stop",
                )
            })?,
        };
        let Actor::Agent(parker) = actor else {
            return Err(invalid(
                "only an agent parks a worker, to wait for its own go",
                "call stop_worker without wait_for, wait_for_tasks and wait_for_ask",
            ));
        };
        let supervisor = self.supervisor()?.clone();
        let row = self.get_worker(agent).await?;
        let starter = self.starter(actor).await?;
        policy::can_stop_worker(&starter, row.role, row.area.as_ref()).map_err(FoldError::from)?;
        let park = Park {
            actor: actor.event_actor(),
            by: parker.agent.clone(),
            wait_for,
            tasks,
            ask,
        };
        if supervisor.stop_and_park(agent, &park).await? {
            self.cancel_check_runs(actor, CancelTarget::Worker(agent.clone()))
                .await;
        }
        self.get_worker(agent).await
    }

    /// Cancels the running check runs of `target` as `actor`, through the cancel command of the review service. A stop or a pause has happened already, so no failure of the cancel undoes or fails it: a run that ended meanwhile is no cancel, and a refusal or an error is logged by its code.
    pub(super) async fn cancel_check_runs(&self, actor: &Actor, target: CancelTarget) {
        let Some(reviews) = &self.reviews else {
            return;
        };
        match reviews.cancel_check_runs(actor, target).await {
            Ok(runs) if runs.is_empty() => {}
            Ok(runs) => tracing::info!(runs = runs.len(), "a stop cancelled check runs"),
            Err(error) => {
                let error = FoldError::from(error);
                tracing::warn!(code = error.code(), "a stop left its check runs running");
            }
        }
    }

    /// Starts a stopped or failed worker again in the same agent and session with `--resume`, and sends it `turn`, followed by the worker's own owed work that the start marks served, such as requested changes. Whoever may stop the worker may resume it. The worker counts against the limits again, and an agent's resume lets the resumes fold owes other workers of the role go first; a person's obeys only the limits. A running worker is refused with `worker_exists`, and a task worker that a paused goal holds with `goal_paused` and the step for `actor`. A worker that a goal's pause or cancellation stopped runs again here, since the command is the person's or the lead's own.
    pub async fn resume_worker(
        &self,
        actor: &Actor,
        agent: &AgentName,
        turn: String,
    ) -> Result<WorkerProcessRow, AgentError> {
        let supervisor = self.supervisor()?.clone();
        let row = self.get_worker(agent).await?;
        let starter = self.starter(actor).await?;
        policy::can_stop_worker(&starter, row.role, row.area.as_ref()).map_err(FoldError::from)?;
        {
            let mut conn = self
                .store
                .read()
                .acquire()
                .await
                .map_err(StoreError::from)?;
            refuse_while_goal_holds(&mut conn, actor, &row).await?;
        }
        supervisor
            .resume_as(agent, turn, "resume_worker", process::Asker::of(actor))
            .await?;
        self.get_worker(agent).await
    }
}

/// [`AgentService::starter`] read inside a write transaction, so a command of another domain decides it with the rows it changes.
pub(crate) async fn starter_of(tx: &mut WriteTx, actor: &Actor) -> Result<Starter, StoreError> {
    starter_in(tx.conn(), actor).await
}

/// [`starter_of`] on any connection, such as a reader's.
pub(crate) async fn starter_in(
    conn: &mut SqliteConnection,
    actor: &Actor,
) -> Result<Starter, StoreError> {
    let supervised = match actor {
        Actor::Agent(agent) => agents::find_worker_process(conn, &agent.agent)
            .await?
            .map(|row| (row.role, row.area)),
        Actor::Human { .. } | Actor::System => None,
    };
    Ok(Starter::of(actor, supervised))
}

/// What the start's own checks found: its role, the area it binds with that area's row, and for a task worker each task with the model it names.
pub(super) struct StartChecks {
    pub(super) role: Role,
    pub(super) area: Option<AreaName>,
    pub(super) area_row: Option<AreaRow>,
    pub(super) task_models: Vec<(TaskId, Option<String>)>,
}

/// Who reaches the open work of the active goals of an area, and how: an area change or a lead's start whose model or servers the goals' granted delegations do not cover is refused with `policy::can_widen_goal_area`.
struct GoalAreaReach<'a> {
    starter: &'a Starter,
    mode: policy::MainMode,
    area: &'a AreaName,
    now: Timestamp,
}

impl GoalAreaReach<'_> {
    /// Refuses a change of the area's profile from `before` to `after` that sets a model of a provider an active goal's granted delegation leaves out, or that gives the area's lead or task workers a server, with `roles` the server lists of those two roles in `.fold/config.toml`.
    async fn require_area(
        &self,
        conn: &mut SqliteConnection,
        before: &AreaProfile,
        after: &AreaProfile,
        roles: &[Option<Vec<String>>; 2],
    ) -> Result<(), AgentError> {
        let model = after
            .model
            .as_deref()
            .filter(|_| after.model != before.model);
        let gain = roles
            .iter()
            .map(|role| server_gain(before.mcp.as_deref(), after.mcp.as_deref(), role.as_deref()))
            .fold(ServerGain::None, |all, gain| match (all, gain) {
                (ServerGain::Every, _) | (_, ServerGain::Every) => ServerGain::Every,
                (ServerGain::None, gain) | (gain, ServerGain::None) => gain,
                (ServerGain::Named(mut all), ServerGain::Named(more)) => {
                    all.extend(more);
                    all.sort();
                    all.dedup();
                    ServerGain::Named(all)
                }
            });
        if model.is_none() && gain == ServerGain::None {
            return Ok(());
        }
        let goals =
            fold_store::tasks::candidates::active_goals_of_area(conn, self.area.as_str()).await?;
        if let Some(model) = model {
            self.require_model(conn, &goals, model, policy::AreaReach::Provider)
                .await?;
        }
        let Some((goal, _)) = goals.first() else {
            return Ok(());
        };
        let servers = match gain {
            ServerGain::None => return Ok(()),
            ServerGain::Named(servers) => json!(servers),
            ServerGain::Every => json!("every"),
        };
        policy::can_widen_goal_area(self.starter, self.mode, policy::AreaReach::Tool).map_err(
            |denied| {
                AgentError::from(FoldError::from(denied).with_details([
                    ("reason", json!(policy::AreaReach::Tool.reason())),
                    ("area", json!(self.area.as_str())),
                    ("goal", json!(goal.to_string())),
                    ("servers", servers),
                ]))
            },
        )
    }

    /// Refuses `model` when it is an omp model whose provider the granted delegation of any of `goals` does not list. A Claude Code model or a gateway alias names no provider the delegation bounds.
    async fn require_model(
        &self,
        conn: &mut SqliteConnection,
        goals: &[(fold_core::GoalId, u32)],
        model: &str,
        reach: policy::AreaReach,
    ) -> Result<(), AgentError> {
        let Some(provider) = fold_core::config::omp_provider(model) else {
            return Ok(());
        };
        for (goal, version) in goals {
            if crate::services::tasks::goal_permits_provider(
                &mut *conn, *goal, *version, provider, self.now,
            )
            .await?
            {
                continue;
            }
            policy::can_widen_goal_area(self.starter, self.mode, reach).map_err(|denied| {
                AgentError::from(FoldError::from(denied).with_details([
                    ("reason", json!(reach.reason())),
                    ("area", json!(self.area.as_str())),
                    ("goal", json!(goal.to_string())),
                    ("provider", json!(provider)),
                ]))
            })?;
        }
        Ok(())
    }
}

/// The refusals of a start that come from the start itself, read on `conn` and never from its place (a pause, the setup preflight of main, the limits): a role left out; a starter whose rights, read again from its worker process, do not let it start the role; a binding the role does not take; an area that is Main or does not exist; a model that is not valid; for an area lead an omp `model` of a provider that the granted delegation of an active goal with open work in the area does not list, unless `main_mode` and the starter let a person's decision stand; and for a task worker a task that is missing, on hold or needs a human, tasks that name different models, a task without the area's label and an omp `model` that `require_goal_model` refuses under `main_mode`. [`AgentService::start_worker_with`] calls it before it reads the configuration and again in its transaction, and the queue calls it for each waiting start before the start's place, so a waiting start that can never run drops at the next pass even while no place is free.
pub(super) async fn check_start(
    conn: &mut SqliteConnection,
    actor: &Actor,
    request: &StartWorker,
    now: Timestamp,
    main_mode: policy::MainMode,
) -> Result<StartChecks, AgentError> {
    let role = request.role.ok_or_else(|| {
        invalid(
            "start_worker needs a role",
            "pass area_lead, review_lead, task_worker or reviewer",
        )
    })?;
    let starter = starter_in(&mut *conn, actor).await?;
    let mode = agents::team_mode(&mut *conn)
        .await?
        .map(|row| row.mode)
        .unwrap_or_default();
    policy::can_start_worker(&starter, role, mode).map_err(FoldError::from)?;
    let area = match binding_area(role, &starter, request)? {
        Binding::Area(area) => area,
        Binding::TaskArea => Some(direct_area(&mut *conn, &request.tasks).await?),
    };
    if let Some(area) = &area {
        check_led_area(area)?;
    }
    if let Some(model) = &request.model {
        check_model(model)?;
    }
    let area_row = match &area {
        Some(area) => Some(
            agents::find_area(&mut *conn, area)
                .await?
                .ok_or_else(|| area_not_found(area))?,
        ),
        None => None,
    };
    if role == Role::TaskWorker
        && starter == Starter::MainAgent
        && let Some(area) = &area_row
        && let Some(lead) = &area.lead
    {
        return Err(FoldError::new(
            codes::WORKER_START_DENIED,
            format!("area {} has the lead {lead}, which starts its task workers", area.name),
        )
        .with_details([("area", json!(area.name.as_str())), ("lead", json!(lead.as_str()))])
        .with_hint("call send_message to the area's lead to start the task worker; start a task worker yourself only for a task whose area has no lead")
        .into());
    }
    if let (Role::AreaLead, Some(model), Some(area)) = (role, &request.model, &area) {
        let goals =
            fold_store::tasks::candidates::active_goals_of_area(&mut *conn, area.as_str()).await?;
        let reach = GoalAreaReach {
            starter: &starter,
            mode: main_mode,
            area,
            now,
        };
        reach
            .require_model(&mut *conn, &goals, model, policy::AreaReach::LeadProvider)
            .await?;
    }
    let mut task_models = Vec::new();
    if role == Role::TaskWorker {
        let label = area_row
            .as_ref()
            .map(|area| area.label.clone())
            .ok_or(StoreError::Corrupt("areas"))?;
        let mut facts = Vec::new();
        for task in &request.tasks {
            let Some(row) = tasks::fetch(&mut *conn, *task).await? else {
                return Err(crate::services::tasks::task_missing(*task)
                    .with_details([("task", json!(task.to_string()))])
                    .into());
            };
            if let Some(refusal) = crate::services::tasks::agent_refusal(&row) {
                return Err(refusal.into());
            }
            let labels = tasks::labels_for_conn(&mut *conn, *task)
                .await?
                .into_iter()
                .map(|label| label.name)
                .collect();
            facts.push((*task, labels));
            task_models.push((*task, row.model));
        }
        if task_models_differ(task_models.iter().map(|(_, model)| model.as_deref())) {
            return Err(models_differ(&task_models).into());
        }
        // The start's model runs before the task's own.
        if let Some(model) = &request.model {
            for task in &request.tasks {
                crate::services::tasks::require_goal_model(
                    &mut *conn, &starter, main_mode, *task, model, now,
                )
                .await?;
            }
        }
        if let Some(refusal) =
            crate::services::tasks::hold_refusal(&mut *conn, actor, &request.tasks).await?
        {
            return Err(refusal.into());
        }
        if let Some(task) = outside_area(&label, &facts) {
            return Err(FoldError::new(
                codes::TASK_OUTSIDE_AREA,
                format!("task {task} does not carry the area's label {label}"),
            )
            .with_details([("task", json!(task.to_string()))])
            .with_hint("start task workers only for tasks of your own area")
            .into());
        }
    }
    Ok(StartChecks {
        role,
        area,
        area_row,
        task_models,
    })
}

/// The area of a start, as [`binding_area`] finds it.
#[derive(Debug, PartialEq, Eq)]
pub(super) enum Binding {
    Area(Option<AreaName>),
    /// A task worker that the main agent starts in the compact team: the area is the one whose label its tasks carry, which [`direct_area`] reads.
    TaskArea,
}

/// The one area whose label every task of a direct start carries. The main agent names no area: the task's labels decide it, as they decide the area of a task an area lead plans.
pub(super) async fn direct_area(
    conn: &mut SqliteConnection,
    tasks: &[TaskId],
) -> Result<AreaName, AgentError> {
    let areas = agents::list_areas(&mut *conn).await?;
    let mut found: Option<AreaName> = None;
    for task in tasks {
        let labels = tasks::labels_for_conn(&mut *conn, *task).await?;
        let mut of_task = areas
            .iter()
            .filter(|area| labels.iter().any(|label| label.name == area.label));
        let (Some(area), None) = (of_task.next(), of_task.next()) else {
            return Err(FoldError::new(
                codes::TASK_OUTSIDE_AREA,
                format!("task {task} does not carry the label of exactly one area"),
            )
            .with_details([("task", json!(task.to_string()))])
            .with_hint("give the task the label of one area with update_task, then call start_worker again")
            .into());
        };
        match &found {
            Some(first) if *first != area.name => {
                return Err(FoldError::new(
                    codes::TASK_OUTSIDE_AREA,
                    "the tasks of one task worker belong to one area",
                )
                .with_details([("task", json!(task.to_string()))])
                .with_hint("start one task worker for each area's tasks")
                .into());
            }
            Some(_) => {}
            None => found = Some(area.name.clone()),
        }
    }
    found.ok_or_else(|| {
        invalid(
            "a task worker is bound to one or more tasks",
            "pass the task ids in tasks",
        )
    })
}

/// The area a start binds: an area lead names its own, a task worker takes its lead's, or for the main agent in the compact team the area of its tasks; the other roles have none. It also checks that each role gets only its own kind of binding.
pub(super) fn binding_area(
    role: Role,
    starter: &Starter,
    request: &StartWorker,
) -> Result<Binding, AgentError> {
    let no_tasks = request.tasks.is_empty();
    let no_proposals = request.proposals.is_empty() && request.plan.is_none();
    if request.plan.is_some() && !request.proposals.is_empty() {
        return Err(invalid(
            "a reviewer gets the proposals of its plan or the proposals it names, not both",
            "pass plan alone, or proposals alone",
        ));
    }
    if role != Role::Reviewer && !request.scopes.is_empty() {
        return Err(invalid(
            "only a reviewer's start takes review scopes",
            "leave scopes out",
        ));
    }
    match role {
        Role::AreaLead => {
            if !no_tasks || !no_proposals {
                return Err(invalid(
                    "an area lead is bound to its area, not to tasks or proposals",
                    "pass area alone",
                ));
            }
            request
                .area
                .clone()
                .map(|area| Binding::Area(Some(area)))
                .ok_or_else(|| invalid("an area lead needs an area", "pass the area's name"))
        }
        Role::ReviewLead => {
            if !no_tasks || !no_proposals || request.area.is_some() {
                return Err(invalid(
                    "the review lead takes no area, tasks or proposals",
                    "leave area, tasks and proposals out",
                ));
            }
            Ok(Binding::Area(None))
        }
        Role::TaskWorker => {
            if no_tasks || !no_proposals {
                return Err(invalid(
                    "a task worker is bound to one or more tasks",
                    "pass the task ids in tasks",
                ));
            }
            named_once(&request.tasks, "tasks")?;
            let own = match starter {
                Starter::AreaLead(own) => own,
                // `can_start_worker` lets the main agent start a task worker only in the compact team.
                Starter::MainAgent if request.area.is_none() => return Ok(Binding::TaskArea),
                Starter::MainAgent => {
                    return Err(invalid(
                        "the task's label decides the area of a task worker the main agent starts",
                        "leave area out",
                    ));
                }
                _ => {
                    return Err(invalid(
                        "a task worker needs an area lead",
                        "ask an area lead",
                    ));
                }
            };
            if request.area.as_ref().is_some_and(|area| area != own) {
                return Err(FoldError::new(
                    codes::WORKER_START_DENIED,
                    "an area lead starts task workers only in its own area",
                )
                .with_hint("leave area out")
                .into());
            }
            Ok(Binding::Area(Some(own.clone())))
        }
        // `can_start_worker` refuses every start of the supervised main before its binding is read.
        Role::Main => Err(invalid(
            "fold starts the supervised main agent itself",
            "set supervised = true under [main] in .fold/config.toml",
        )),
        Role::Reviewer => {
            if no_proposals || !no_tasks || request.area.is_some() {
                return Err(invalid(
                    "a reviewer is bound to one or more proposals",
                    "pass the proposal ids in proposals, or a review plan in plan",
                ));
            }
            named_once(&request.proposals, "proposals")?;
            Ok(Binding::Area(None))
        }
    }
}

/// A lead that exists: a running one refuses the start and keeps its model until its next restart; a stopped or failed one resumes, with the start's `model` as its request. A start without `model` keeps the request the lead has, because a request lasts until the next start that names a model.
async fn existing_lead(
    tx: &mut WriteTx,
    lead: AgentName,
    model: Option<&str>,
) -> Result<Started, AgentError> {
    let row = agents::find_worker_process(tx.conn(), &lead)
        .await?
        .ok_or(StoreError::Corrupt("areas.lead_agent_id"))?;
    if row.state.is_running() {
        let code = if row.role == Role::AreaLead {
            codes::AREA_HAS_LEAD
        } else {
            codes::WORKER_EXISTS
        };
        let hint = if model.is_some() {
            "the running lead keeps its model until its next restart; to change it, call stop_worker for it, then start_worker with model to resume it; else message the lead"
        } else {
            "call list_workers; message the lead instead"
        };
        return Err(
            FoldError::new(code, format!("lead {lead} is already running"))
                .with_details([("agent", json!(lead.as_str()))])
                .with_hint(hint)
                .into(),
        );
    }
    if model.is_some() {
        agents::set_requested_model(tx, row.id, model).await?;
    }
    Ok(Started::Resume(lead))
}

/// The refusal of a task worker start whose tasks name different models, with each task that names one: one Claude Code process runs one model.
fn models_differ(tasks: &[(TaskId, Option<String>)]) -> FoldError {
    let named: serde_json::Map<String, serde_json::Value> = tasks
        .iter()
        .filter_map(|(task, model)| Some((task.to_string(), json!(model.as_deref()?))))
        .collect();
    FoldError::new(
        codes::TASK_MODELS_DIFFER,
        "the tasks of this start name different models, and one worker runs one model",
    )
    .with_details([("models", serde_json::Value::Object(named))])
    .with_hint("start one task worker for each model: pass in tasks only the tasks that name the same model or none, or give the tasks one model with update_task")
}

async fn free_name(
    tx: &mut WriteTx,
    role: Role,
    area: Option<&AreaName>,
) -> Result<AgentName, AgentError> {
    let taken: BTreeSet<String> = agents::list_agents(tx.conn())
        .await?
        .into_iter()
        .map(|agent| agent.name.as_str().to_owned())
        .collect();
    pick_free_name(role, area, &taken)
        .ok_or_else(|| invalid("fold found no free name for the worker", "pass a name"))
}

/// The default name for a new worker of `role`: the number after the highest one `taken` already uses for this role and area, else the first free number. A number counts as used only when its name is exactly the default name of that number, so a shortened prefix and a hand-picked name such as `web-worker-x` are read correctly. `None` only when no number gives a valid free name.
fn pick_free_name(
    role: Role,
    area: Option<&AreaName>,
    taken: &BTreeSet<String>,
) -> Option<AgentName> {
    let free = |attempt: u32| {
        default_worker_name(role, area, attempt).filter(|name| !taken.contains(name.as_str()))
    };
    let highest = taken
        .iter()
        .filter_map(|name| name_number(name))
        .filter(|&attempt| {
            default_worker_name(role, area, attempt)
                .is_some_and(|name| taken.contains(name.as_str()))
        })
        .max();
    if let Some(name) = highest
        .and_then(|highest| highest.checked_add(1))
        .and_then(free)
    {
        return Some(name);
    }
    let bound = u32::try_from(taken.len())
        .unwrap_or(u32::MAX)
        .saturating_add(1);
    (1..=bound).find_map(free)
}

/// The number a default worker name carries: the digits after its last `-`, or 1 for a name without them.
fn name_number(name: &str) -> Option<u32> {
    match name.rsplit_once('-') {
        Some((_, digits))
            if !digits.is_empty() && digits.bytes().all(|byte| byte.is_ascii_digit()) =>
        {
            digits.parse().ok().filter(|&number| number >= 2)
        }
        _ => Some(1),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn taken(names: &[&str]) -> BTreeSet<String> {
        names.iter().map(|name| (*name).to_owned()).collect()
    }

    fn picked(role: Role, area: Option<&AreaName>, names: &[&str]) -> String {
        pick_free_name(role, area, &taken(names))
            .unwrap()
            .as_str()
            .to_owned()
    }

    #[test]
    fn the_free_name_follows_the_highest_used_number() {
        let web = area("web");
        assert_eq!(picked(Role::TaskWorker, Some(&web), &[]), "web-worker");
        assert_eq!(
            picked(Role::TaskWorker, Some(&web), &["web-worker"]),
            "web-worker-2"
        );
        assert_eq!(
            picked(
                Role::TaskWorker,
                Some(&web),
                &["web-worker", "web-worker-99", "web-lead", "api-worker-400"]
            ),
            "web-worker-100"
        );
        let many: Vec<String> = (2..=150).map(|n| format!("web-worker-{n}")).collect();
        let mut names: Vec<&str> = many.iter().map(String::as_str).collect();
        names.push("web-worker");
        assert_eq!(
            picked(Role::TaskWorker, Some(&web), &names),
            "web-worker-151"
        );
        assert_eq!(
            picked(Role::Reviewer, None, &["reviewer", "reviewer-7"]),
            "reviewer-8"
        );
    }

    #[test]
    fn names_that_only_look_like_defaults_are_not_counted() {
        let web = area("web");
        assert_eq!(
            picked(
                Role::TaskWorker,
                Some(&web),
                &[
                    "web-worker-x",
                    "web-worker-02",
                    "web-worker-1",
                    "web-worker-"
                ]
            ),
            "web-worker"
        );
        assert_eq!(name_number("web-worker"), Some(1));
        assert_eq!(name_number("web-worker-1"), None);
        assert_eq!(name_number("web-worker-12"), Some(12));
        assert_eq!(name_number("web-worker-"), Some(1));
    }

    #[test]
    fn a_long_area_shortens_its_prefix_for_every_number() {
        let long = area("a-very-long-area-name-for-names");
        let first = picked(Role::TaskWorker, Some(&long), &[]);
        let ninth = default_worker_name(Role::TaskWorker, Some(&long), 9).unwrap();
        let next = picked(Role::TaskWorker, Some(&long), &[&first, ninth.as_str()]);
        assert_eq!(
            next,
            default_worker_name(Role::TaskWorker, Some(&long), 10)
                .unwrap()
                .as_str()
        );
        assert!(next.len() <= 32, "{next}");
        assert!(next.ends_with("-worker-10"), "{next}");
        let huge = default_worker_name(Role::TaskWorker, Some(&long), u32::MAX).unwrap();
        let after = picked(Role::TaskWorker, Some(&long), &[huge.as_str()]);
        assert_eq!(after, first);
    }

    fn area(name: &str) -> AreaName {
        AreaName::parse(name).unwrap()
    }

    #[test]
    fn each_role_takes_only_its_own_binding() {
        let task = TaskId::from_number(1).unwrap();
        let proposal = ProposalId::from_number(1).unwrap();
        let lead = Starter::AreaLead(area("web"));
        let request =
            |area: Option<&str>, tasks: Vec<TaskId>, proposals: Vec<ProposalId>| StartWorker {
                area: area.map(|name| AreaName::parse(name).unwrap()),
                tasks,
                proposals,
                ..StartWorker::default()
            };
        assert_eq!(
            binding_area(
                Role::AreaLead,
                &Starter::MainAgent,
                &request(Some("web"), vec![], vec![])
            )
            .unwrap(),
            Binding::Area(Some(area("web")))
        );
        assert!(
            binding_area(
                Role::AreaLead,
                &Starter::MainAgent,
                &request(None, vec![], vec![])
            )
            .is_err()
        );
        assert!(
            binding_area(
                Role::AreaLead,
                &Starter::MainAgent,
                &request(Some("web"), vec![task], vec![])
            )
            .is_err()
        );
        assert_eq!(
            binding_area(
                Role::ReviewLead,
                &Starter::MainAgent,
                &request(None, vec![], vec![])
            )
            .unwrap(),
            Binding::Area(None)
        );
        assert!(
            binding_area(
                Role::ReviewLead,
                &Starter::MainAgent,
                &request(Some("web"), vec![], vec![])
            )
            .is_err()
        );
        assert_eq!(
            binding_area(Role::TaskWorker, &lead, &request(None, vec![task], vec![])).unwrap(),
            Binding::Area(Some(area("web")))
        );
        assert!(binding_area(Role::TaskWorker, &lead, &request(None, vec![], vec![])).is_err());
        assert_eq!(
            binding_area(
                Role::TaskWorker,
                &Starter::MainAgent,
                &request(None, vec![task], vec![])
            )
            .unwrap(),
            Binding::TaskArea,
            "the task's label decides the area of a direct start"
        );
        assert!(
            binding_area(
                Role::TaskWorker,
                &Starter::MainAgent,
                &request(Some("web"), vec![task], vec![])
            )
            .is_err()
        );
        assert!(
            binding_area(
                Role::TaskWorker,
                &Starter::ReviewLead,
                &request(None, vec![task], vec![])
            )
            .is_err()
        );
        let other = binding_area(
            Role::TaskWorker,
            &lead,
            &request(Some("api"), vec![task], vec![]),
        )
        .unwrap_err();
        assert!(
            matches!(other, AgentError::Fold(error) if error.code() == codes::WORKER_START_DENIED)
        );
        assert_eq!(
            binding_area(
                Role::Reviewer,
                &Starter::ReviewLead,
                &request(None, vec![], vec![proposal])
            )
            .unwrap(),
            Binding::Area(None)
        );
        assert!(
            binding_area(
                Role::Reviewer,
                &Starter::ReviewLead,
                &request(None, vec![], vec![])
            )
            .is_err()
        );
        for (role, starter, twice) in [
            (
                Role::TaskWorker,
                &lead,
                request(None, vec![task, task], vec![]),
            ),
            (
                Role::Reviewer,
                &Starter::ReviewLead,
                request(None, vec![], vec![proposal, proposal]),
            ),
        ] {
            let repeated = binding_area(role, starter, &twice).unwrap_err();
            assert!(
                matches!(repeated, AgentError::Fold(error) if error.code() == codes::INVALID_REQUEST),
                "{role:?}"
            );
        }
    }
}
