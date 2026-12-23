use axum::Json;
use axum::extract::{Path, State};
use serde::{Deserialize, Serialize};
use utoipa::{IntoParams, ToSchema};
use utoipa_axum::router::OpenApiRouter;
use utoipa_axum::routes;

use super::actor::Human;
use super::agents::cost::time_param;
use super::error::{ApiError, ApiJson, ApiQuery, ErrorEnvelope};
use super::{Project, SocketOnly};
use crate::daemon::{AppState, StartedBy};
use crate::services::agents::{
    FolderDecision, FolderKeep, SessionDecision, SessionFiles, SessionKeep, WorkerFolder,
};
use crate::services::projects::{
    self, ProjectReset, PullOutcome, PushOutcome, RecordOutcome, RemoteTarget, ResetOutcome,
    ResetScope, StashDrop, StashEntry, StashOutcome, UnstashOutcome,
};
use crate::services::reviews::checks::{CleanupResult, CleanupRun};
use crate::services::workspaces::{ClosedDecision, ClosedDirectory, KeepReason, RemovalReason};
use fold_core::{Presence, TaskStatus, Timestamp};
use fold_vcs::git::Git;

mod agent_changes;
mod notify;

pub fn routes() -> OpenApiRouter<AppState> {
    OpenApiRouter::new()
        .routes(routes!(list, open))
        .routes(routes!(list_humans))
        .routes(routes!(show_daemon))
        .routes(routes!(show, remove))
        .routes(routes!(restore))
        .routes(routes!(show_git, enable_git))
        .routes(routes!(rename_git_branch))
        .routes(routes!(collect_garbage))
        .routes(routes!(check_remote))
        .routes(routes!(push))
        .routes(routes!(pull))
        .routes(routes!(record))
        .routes(routes!(list_stash, stash, clear_stash))
        .routes(routes!(drop_stash_entry))
        .routes(routes!(show_folder))
        .routes(routes!(reset_folder))
        .routes(routes!(reset_project))
        .routes(routes!(restore_folder_paths))
        .routes(routes!(unstash))
        .routes(routes!(untrack))
        .merge(notify::routes())
        .merge(agent_changes::routes())
}

#[derive(Debug, Serialize, ToSchema)]
pub struct ProjectSummary {
    pub slug: String,
    pub name: String,
    /// The project folder, which holds `.fold/`.
    pub root: String,
    /// False while the project failed to open or has not been opened yet, and for a project a person removed.
    pub available: bool,
    /// UTC milliseconds of the project's last use: when a person last opened it or its newest event happened, whichever is later, and its registration before either. The project switcher lists the most recent first.
    #[schema(value_type = i64)]
    pub last_used_at: Timestamp,
    /// UTC milliseconds of when a person removed the project from fold; null while it is in fold. A removed project keeps its data in its folder's `.fold/`, and the list shows it only when asked to.
    #[schema(value_type = Option<i64>, required = true)]
    pub removed_at: Option<Timestamp>,
    /// What is at the project folder.
    pub folder: ProjectFolderState,
    /// Null for a project that is not available, and for an open project whose store could not be read.
    #[schema(required = true)]
    pub overview: Option<ProjectOverview>,
}

/// What is at a project's folder. `present`: the folder holds `.fold/` with its database. `folder_missing`: the folder is gone, as on a disk that is not mounted; fold opens the project again when it is back. `fold_missing`: the folder is there without `.fold/`; only a removed project is listed so, since fold takes any other off by itself. `database_missing`: `.fold/` holds no database.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, ToSchema)]
#[serde(rename_all = "snake_case")]
pub enum ProjectFolderState {
    Present,
    FolderMissing,
    FoldMissing,
    DatabaseMissing,
}

impl From<crate::projects::ProjectFolder> for ProjectFolderState {
    fn from(folder: crate::projects::ProjectFolder) -> Self {
        use crate::projects::ProjectFolder;
        match folder {
            ProjectFolder::Present => Self::Present,
            ProjectFolder::RootMissing => Self::FolderMissing,
            ProjectFolder::FoldMissing => Self::FoldMissing,
            ProjectFolder::DatabaseMissing => Self::DatabaseMissing,
        }
    }
}

/// What the project list shows of an open project.
#[derive(Debug, Serialize, ToSchema)]
pub struct ProjectOverview {
    /// Unarchived tasks per board column.
    pub counts: BoardCounts,
    /// Agents with a connected session, by name.
    pub agents: Vec<ProjectAgent>,
    /// The revision `main` names, such as `r17`; null before `r1` exists.
    #[schema(required = true, example = "r17")]
    pub head: Option<String>,
    /// UTC milliseconds of the newest stored event; null when nothing happened yet.
    #[schema(value_type = Option<i64>, required = true)]
    pub last_change_at: Option<Timestamp>,
    /// What needs a person in the project as a whole, beside the attention items of its tasks; empty when nothing does.
    pub attention: Vec<ProjectAttentionKind>,
    /// UTC milliseconds of the pause of the project's agents, while they are paused; null otherwise.
    #[schema(value_type = Option<i64>, required = true)]
    pub paused_since: Option<Timestamp>,
    /// Who paused the agents, such as `human:ana` or the main agent's name, while they are paused; null otherwise.
    #[schema(required = true)]
    pub paused_by: Option<String>,
    pub cost: ProjectCostTotals,
}

/// What the project's supervised workers cost, in millionths of a US dollar, from the values their runtimes reported. The main agent is the user's own `fld claude` session or `fld omp` window, which fold does not supervise, so its cost is in none of them.
#[derive(Debug, Serialize, ToSchema)]
pub struct ProjectCostTotals {
    pub all_time_micro_usd: u64,
    /// The turns that ended since the start of the day the list was asked for with `today`, else since midnight UTC.
    pub today_micro_usd: u64,
    /// The turns that ended since the start of the week the list was asked for with `week`, else since midnight UTC six days ago.
    pub week_micro_usd: u64,
    /// Every token of every turn, each turn's own from the usage Claude Code reported.
    pub all_time_tokens: u64,
    /// False when the project has turns and none of them reported a cost: `all_time_micro_usd` is then unknown, not zero.
    pub all_time_reported: bool,
    /// False when turns ended today and none of them reported a cost.
    pub today_reported: bool,
    /// False when turns ended in the last seven days and none of them reported a cost.
    pub week_reported: bool,
}

/// Why the project, rather than one of its tasks, needs a person. The daemon decides every kind. `uncommitted_changes`: the project folder has changes that no revision records, which the human records with `fld record` or puts aside with `fld stash`; such a change on a path main changed, or the conflict markers of `fld unstash`, keep the whole folder where it is until then. `head_moved`: the Git branch or HEAD shows a change fold did not make, such as another branch checked out, a reset or a stash, so the project folder stops following main until the human brings the branch back.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, ToSchema)]
#[serde(rename_all = "snake_case")]
pub enum ProjectAttentionKind {
    UncommittedChanges,
    HeadMoved,
}

impl From<projects::ProjectAttention> for ProjectAttentionKind {
    fn from(attention: projects::ProjectAttention) -> Self {
        match attention {
            projects::ProjectAttention::UncommittedChanges => Self::UncommittedChanges,
            projects::ProjectAttention::HeadMoved => Self::HeadMoved,
        }
    }
}

/// The number of tasks in each board column.
#[derive(Debug, Default, Serialize, ToSchema)]
pub struct BoardCounts {
    pub backlog: u32,
    pub todo: u32,
    pub in_progress: u32,
    pub review: u32,
    pub done: u32,
}

#[derive(Debug, Serialize, ToSchema)]
pub struct ProjectAgent {
    pub name: String,
    #[schema(value_type = super::agents::PresenceState)]
    pub presence: Presence,
}

impl From<projects::ProjectOverview> for ProjectOverview {
    fn from(overview: projects::ProjectOverview) -> Self {
        let mut counts = BoardCounts::default();
        for (status, count) in overview.counts {
            match status {
                TaskStatus::Backlog => counts.backlog = count,
                TaskStatus::Todo => counts.todo = count,
                TaskStatus::InProgress => counts.in_progress = count,
                TaskStatus::Review => counts.review = count,
                TaskStatus::Done => counts.done = count,
            }
        }
        Self {
            counts,
            agents: overview
                .agents
                .into_iter()
                .map(|(name, presence)| ProjectAgent {
                    name: name.to_string(),
                    presence,
                })
                .collect(),
            head: overview.head.map(|head| head.to_string()),
            last_change_at: overview.last_change_at,
            attention: overview.attention.into_iter().map(Into::into).collect(),
            paused_since: overview.paused_since,
            paused_by: overview.paused_by,
            cost: ProjectCostTotals {
                all_time_micro_usd: overview.cost.all_time,
                today_micro_usd: overview.cost.today,
                week_micro_usd: overview.cost.week,
                all_time_tokens: overview.cost.all_time_tokens,
                all_time_reported: overview.cost.all_time_reported,
                today_reported: overview.cost.today_reported,
                week_reported: overview.cost.week_reported,
            },
        }
    }
}

impl From<projects::ProjectEntry> for ProjectSummary {
    fn from(entry: projects::ProjectEntry) -> Self {
        Self {
            slug: entry.slug,
            name: entry.name,
            root: entry.root.to_string_lossy().into_owned(),
            available: entry.available,
            last_used_at: entry.last_used_at,
            removed_at: entry.removed_at,
            folder: entry.folder.into(),
            overview: entry.overview.map(Into::into),
        }
    }
}

#[derive(Debug, Serialize, ToSchema)]
pub struct ProjectList {
    pub projects: Vec<ProjectSummary>,
}

#[derive(Debug, Deserialize, ToSchema)]
pub struct OpenProject {
    /// The slug of a project already in the registry.
    pub slug: String,
}

#[derive(Debug, Serialize, ToSchema)]
pub struct OpenedProject {
    pub slug: String,
    pub name: String,
}

#[derive(Debug, Deserialize, IntoParams)]
#[into_params(parameter_in = Query)]
pub struct ListProjectsQuery {
    /// List the projects a person removed from fold too; they are left out without it.
    #[serde(default)]
    pub include_removed: bool,
    /// UTC milliseconds of the start of the viewer's day, from which each project's cost of today counts; midnight UTC without it.
    pub today: Option<i64>,
    /// UTC milliseconds of the start of the viewer's last seven days, from which each project's cost of the week counts; midnight UTC six days ago without it.
    pub week: Option<i64>,
}

/// Where the viewer's day and week start, for the cost totals of the project an answer shows.
#[derive(Debug, Deserialize, IntoParams)]
#[into_params(parameter_in = Query)]
pub struct CostDaysQuery {
    /// UTC milliseconds of the start of the viewer's day, from which the project's cost of today counts; midnight UTC without it.
    pub today: Option<i64>,
    /// UTC milliseconds of the start of the viewer's last seven days, from which the project's cost of the week counts; midnight UTC six days ago without it.
    pub week: Option<i64>,
}

fn cost_days(today: Option<i64>, week: Option<i64>) -> Result<projects::CostDays, ApiError> {
    Ok(projects::CostDays {
        today: today.map(time_param).transpose()?,
        week: week.map(time_param).transpose()?,
    })
}

/// Every project in fold and whether the daemon has it open, ordered by slug; with `include_removed`, the projects a person removed too. A project whose `.fold/` was deleted is removed from fold before the list is read, so it is not in the list.
#[utoipa::path(
    get,
    path = "/api/v1/projects",
    operation_id = "list_projects",
    params(ListProjectsQuery),
    responses(
        (status = 200, description = "The registered projects", body = ProjectList),
        (status = 400, description = "`invalid_request`: `include_removed` is not `true` or `false`, or `today` or `week` is not a time", body = ErrorEnvelope),
        (status = 500, description = "Internal error", body = ErrorEnvelope),
    )
)]
pub async fn list(
    State(state): State<AppState>,
    ApiQuery(query): ApiQuery<ListProjectsQuery>,
) -> Result<Json<ProjectList>, ApiError> {
    let days = cost_days(query.today, query.week)?;
    let projects = projects::list_for(&state, query.include_removed, days)
        .await?
        .into_iter()
        .map(ProjectSummary::from)
        .collect();
    Ok(Json(ProjectList { projects }))
}

/// The people who use fold on this host.
#[derive(Debug, Serialize, ToSchema)]
pub struct HumanList {
    /// Human names without the `human:` prefix, ordered by name.
    pub humans: Vec<String>,
}

/// Every human the host registry knows, so the web interface can tell a person from a file when text mentions `@name`.
#[utoipa::path(
    get,
    path = "/api/v1/humans",
    operation_id = "list_humans",
    responses(
        (status = 200, description = "The known humans", body = HumanList),
        (status = 500, description = "Internal error", body = ErrorEnvelope),
    )
)]
pub async fn list_humans(State(state): State<AppState>) -> Result<Json<HumanList>, ApiError> {
    let humans = projects::list_humans(&state.registry).await?;
    Ok(Json(HumanList {
        humans: humans.iter().map(ToString::to_string).collect(),
    }))
}

/// What started the daemon process.
#[derive(Debug, Clone, Copy, Serialize, ToSchema)]
#[serde(rename_all = "snake_case")]
pub enum DaemonStartedBy {
    /// A person or a command such as `fld serve` or `fld claude`, outside the service.
    Hand,
    /// The systemd user service that `fld setup` installed.
    Systemd,
    /// The launchd agent that `fld setup` installed.
    Launchd,
}

impl From<StartedBy> for DaemonStartedBy {
    fn from(started_by: StartedBy) -> Self {
        match started_by {
            StartedBy::Hand => Self::Hand,
            StartedBy::Systemd => Self::Systemd,
            StartedBy::Launchd => Self::Launchd,
        }
    }
}

/// What the running daemon is, for `fld` and `fld doctor` to report it.
#[derive(Debug, Serialize, ToSchema)]
pub struct DaemonView {
    /// The fold version the daemon runs, such as `0.3.0`.
    pub version: String,
    /// Whether this daemon can launch the scripted workers of a disposable development project.
    pub dev_launcher: bool,
    /// The address and port the HTTP listener is bound to, such as `127.0.0.1:7420`.
    pub listen: String,
    /// The process id of the daemon.
    pub pid: u32,
    /// UTC milliseconds of the daemon's start.
    #[schema(value_type = i64)]
    pub started_at: Timestamp,
    pub started_by: DaemonStartedBy,
    /// The file name of the login shell the daemon ran at its start to read the workers' environment, such as `bash`; null when it knows none.
    #[schema(required = true, example = "bash")]
    pub shell: Option<String>,
    /// UTC milliseconds of the moment the daemon started to run that shell; a shell startup file changed after it holds changes the workers lack until `fld restart`. Null when it ran none.
    #[schema(value_type = Option<i64>, required = true)]
    pub shell_read_at: Option<Timestamp>,
}

/// The daemon's version, process and start, and the address its web interface listens on. Socket only, so a command learns the port the daemon got instead of the one its configuration asked for.
#[utoipa::path(
    get,
    path = "/api/v1/daemon",
    operation_id = "show_daemon",
    responses(
        (status = 200, description = "The running daemon", body = DaemonView),
        (status = 404, description = "Not on the socket", body = ErrorEnvelope),
        (status = 500, description = "Internal error", body = ErrorEnvelope),
    )
)]
pub async fn show_daemon(_socket: SocketOnly, State(state): State<AppState>) -> Json<DaemonView> {
    let start = state.projects.start();
    let environment = state.projects.environment();
    Json(DaemonView {
        version: env!("CARGO_PKG_VERSION").to_owned(),
        dev_launcher: cfg!(feature = "dev-launcher"),
        listen: state.listen.to_string(),
        pid: start.pid,
        started_at: start.started_at,
        started_by: start.started_by.into(),
        shell: environment.shell.clone(),
        shell_read_at: environment.shell_read_at,
    })
}

/// One open project. Reading it notes that a person uses the project now, which orders the recent projects of the project switcher.
#[utoipa::path(
    get,
    path = "/api/v1/projects/{slug}",
    operation_id = "show_project",
    params(("slug" = String, Path, description = "The project slug"), CostDaysQuery),
    responses(
        (status = 200, description = "The project", body = ProjectSummary),
        (status = 400, description = "`invalid_request`: `today` or `week` is not a time", body = ErrorEnvelope),
        (status = 404, description = "The slug is not registered", body = ErrorEnvelope),
        (status = 503, description = "The project failed to open", body = ErrorEnvelope),
        (status = 500, description = "Internal error", body = ErrorEnvelope),
    )
)]
pub async fn show(
    State(state): State<AppState>,
    Project(handle): Project,
    ApiQuery(query): ApiQuery<CostDaysQuery>,
) -> Result<Json<ProjectSummary>, ApiError> {
    let days = cost_days(query.today, query.week)?;
    Ok(Json(projects::show(&state, &handle, days).await?.into()))
}

/// A named human removes the project from fold: the daemon closes it and leaves it out of the project list, and its data stays in the folder's `.fold/`. `fld claude`, `fld new` or `fld init` in the folder, or the restore route, brings it back under its slug. Removing a removed project changes nothing. While a worker of the project runs, the removal is refused.
#[utoipa::path(
    delete,
    path = "/api/v1/projects/{slug}",
    operation_id = "remove_project",
    params(("slug" = String, Path, description = "The project slug"), CostDaysQuery),
    responses(
        (status = 200, description = "The project as the list shows it after the removal", body = ProjectSummary),
        (status = 400, description = "`invalid_request`: `today` or `week` is not a time", body = ErrorEnvelope),
        (status = 401, description = "`human_name_required`", body = ErrorEnvelope),
        (status = 404, description = "`project_not_found`: the slug is not registered", body = ErrorEnvelope),
        (status = 409, description = "`project_workers_running` with the running agents in `details.workers`: pause the project or stop them first", body = ErrorEnvelope),
        (status = 500, description = "Internal error", body = ErrorEnvelope),
    )
)]
pub async fn remove(
    human: Human,
    State(state): State<AppState>,
    Path(slug): Path<String>,
    ApiQuery(query): ApiQuery<CostDaysQuery>,
) -> Result<Json<ProjectSummary>, ApiError> {
    let days = cost_days(query.today, query.week)?;
    Ok(Json(
        projects::remove(&state, &human.actor(), &slug, days)
            .await?
            .into(),
    ))
}

/// A named human brings back a project a person removed, while its folder holds the project's `.fold/`: it is in fold again under its slug and the daemon opens it. A project in fold stays as it is.
#[utoipa::path(
    post,
    path = "/api/v1/projects/{slug}/restore",
    operation_id = "restore_project",
    params(("slug" = String, Path, description = "The project slug"), CostDaysQuery),
    responses(
        (status = 200, description = "The project as the list shows it after it came back", body = ProjectSummary),
        (status = 400, description = "`invalid_request`: `today` or `week` is not a time", body = ErrorEnvelope),
        (status = 401, description = "`human_name_required`", body = ErrorEnvelope),
        (status = 404, description = "`project_not_found`: the slug is not registered", body = ErrorEnvelope),
        (status = 503, description = "`project_unavailable` with `details.reason` `folder_missing`, `fold_missing` or `database_missing`: the folder does not hold the project, which stays removed", body = ErrorEnvelope),
        (status = 500, description = "Internal error", body = ErrorEnvelope),
    )
)]
pub async fn restore(
    human: Human,
    State(state): State<AppState>,
    Path(slug): Path<String>,
    ApiQuery(query): ApiQuery<CostDaysQuery>,
) -> Result<Json<ProjectSummary>, ApiError> {
    let days = cost_days(query.today, query.week)?;
    Ok(Json(
        projects::restore(&state, &human.actor(), &slug, days)
            .await?
            .into(),
    ))
}

/// The project's Git repository and the state of its remotes.
#[derive(Debug, Serialize, ToSchema)]
pub struct ProjectGit {
    /// The project folder, which holds the repository.
    pub repository: String,
    /// The branch every integration is committed to.
    pub branch: String,
    /// Ordered by name; empty when no remote is set.
    pub remotes: Vec<GitRemote>,
}

/// One Git remote of the project.
#[derive(Debug, Serialize, ToSchema)]
pub struct GitRemote {
    pub name: String,
    /// The URL or path, without credentials.
    pub location: String,
    /// The remote branch main is pushed to.
    pub branch: String,
    /// Whether fold pushes after each integration.
    pub push_on_integrate: bool,
    /// The newest push that reached the remote; null before the first.
    #[schema(required = true)]
    pub pushed: Option<GitPushed>,
    /// The failed push after the newest successful one; null when the last push succeeded or none failed.
    #[schema(required = true)]
    pub failed: Option<GitPushFailed>,
}

#[derive(Debug, Serialize, ToSchema)]
pub struct GitPushed {
    /// The newest revision the push sent.
    #[schema(example = "r17")]
    pub revision: String,
    /// The Git commit of that revision; null while it has none.
    #[schema(required = true)]
    pub commit: Option<String>,
    /// UTC milliseconds.
    #[schema(value_type = i64)]
    pub at: Timestamp,
}

#[derive(Debug, Serialize, ToSchema)]
pub struct GitPushFailed {
    /// The error code of the failed push.
    pub code: String,
    /// UTC milliseconds.
    #[schema(value_type = i64)]
    pub at: Timestamp,
}

impl From<projects::GitStatus> for ProjectGit {
    fn from(status: projects::GitStatus) -> Self {
        Self {
            repository: status.repository.to_string_lossy().into_owned(),
            branch: status.branch,
            remotes: status
                .remotes
                .into_iter()
                .map(|remote| GitRemote {
                    name: remote.name,
                    location: remote.location,
                    branch: remote.branch,
                    push_on_integrate: remote.push_on_integrate,
                    pushed: remote.pushed.map(|pushed| GitPushed {
                        revision: pushed.revision.to_string(),
                        commit: pushed.commit,
                        at: pushed.at,
                    }),
                    failed: remote.failed.map(|failed| GitPushFailed {
                        code: failed.code,
                        at: failed.at,
                    }),
                })
                .collect(),
        }
    }
}

/// The Git repository of one open project, its branch and its remotes with the last push of each.
#[utoipa::path(
    get,
    path = "/api/v1/projects/{slug}/git",
    operation_id = "show_project_git",
    params(("slug" = String, Path, description = "The project slug")),
    responses(
        (status = 200, description = "The Git state", body = ProjectGit),
        (status = 404, description = "The slug is not registered", body = ErrorEnvelope),
        (status = 503, description = "The project failed to open", body = ErrorEnvelope),
        (status = 500, description = "Internal error", body = ErrorEnvelope),
    )
)]
pub async fn show_git(Project(handle): Project) -> Result<Json<ProjectGit>, ApiError> {
    Ok(Json(projects::git_status(&handle).await?.into()))
}

/// Opens a project that was registered after the daemon started, for a `fld` command in its folder; a project a person removed comes back into fold first. Socket only; an open project answers the same again, unless its database was replaced: the daemon then closes it and opens the folder as it is now. A folder that is there without `.fold/`, as after its fold data was deleted, is removed from fold and answers `project_not_found`; a missing folder or a `.fold/` without its database keeps the project and answers `project_unavailable` with `details.reason` `folder_missing` or `database_missing`.
#[utoipa::path(
    post,
    path = "/api/v1/projects",
    operation_id = "open_project",
    request_body = OpenProject,
    responses(
        (status = 200, description = "The project is open", body = OpenedProject),
        (status = 400, description = "The body is not valid", body = ErrorEnvelope),
        (status = 404, description = "Not on the socket, or the slug is not registered", body = ErrorEnvelope),
        (status = 503, description = "The project failed to open", body = ErrorEnvelope),
        (status = 500, description = "Internal error", body = ErrorEnvelope),
    )
)]
pub async fn open(
    _socket: SocketOnly,
    State(state): State<AppState>,
    ApiJson(request): ApiJson<OpenProject>,
) -> Result<Json<OpenedProject>, ApiError> {
    let handle = projects::open(&state, &request.slug).await?;
    Ok(Json(OpenedProject {
        slug: handle.slug.clone(),
        name: handle.name.clone(),
    }))
}

#[derive(Debug, Default, Deserialize, ToSchema)]
pub struct GcRequest {
    /// Count what a run would remove and change nothing.
    #[serde(default)]
    pub dry_run: bool,
}

/// The counts of one garbage collection run, with each closed workspace directory and worker folder it looked at.
#[derive(Debug, Serialize, Deserialize, ToSchema)]
pub struct GcCounts {
    /// True when nothing was changed and the counts are what a run would do.
    pub dry_run: bool,
    /// Objects in the store when the sweep listed them.
    pub examined: u64,
    /// Unreferenced objects older than the grace period.
    pub deleted: u64,
    /// Disk bytes of the deleted objects.
    pub bytes_freed: u64,
    /// Abandoned scratch files of the object store.
    pub tmp_removed: u64,
    /// Objects a row reaches that the store does not hold.
    pub missing: u64,
    /// Directories of archived or abandoned workspaces that the run removed.
    pub workspaces_removed: u64,
    /// Automatic checkpoints beyond the kept number, and every checkpoint of a workspace closed for longer than `closed_workspace_days`.
    pub checkpoints_pruned: u64,
    /// Folders `.fold/workers/<name>` of finished task workers and reviewers that the run removed.
    #[serde(default)]
    #[schema(required = true)]
    pub workers_removed: u64,
    /// The bytes of the files in those folders.
    #[serde(default)]
    #[schema(required = true)]
    pub worker_bytes_freed: u64,
    /// Every closed workspace not recorded as removed, or whose directory came back after its removal, by id.
    #[serde(default)]
    #[schema(required = true)]
    pub workspaces: Vec<GcWorkspace>,
    /// Every folder of a task worker or reviewer that stopped longer than `closed_workspace_days` ago, by agent.
    #[serde(default)]
    #[schema(required = true)]
    pub workers: Vec<GcWorker>,
    /// Every cleanup the run ran, or in a dry run would run, sorted by folder: the check folder first, then workspaces by number.
    #[serde(default)]
    pub cleanups: Vec<GcCleanup>,
    /// Sessions whose files the run removed: in fold's accounts folder, transcripts of named native Claude Code logins and omp session files; in the person's own Claude Code folder, only the transcripts of this project's workers, in the folders Claude Code names after their start folders.
    #[serde(default)]
    #[schema(required = true)]
    pub sessions_removed: u64,
    /// The bytes of those files.
    #[serde(default)]
    #[schema(required = true)]
    pub session_bytes_freed: u64,
    /// The session files of each agent last used longer than `session_days` ago, by agent: one entry for what goes and one for each reason to keep.
    #[serde(default)]
    #[schema(required = true)]
    pub sessions: Vec<GcSession>,
}

/// Why the run removes or keeps the files of an agent's sessions.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
#[serde(rename_all = "snake_case")]
pub enum GcSessionReason {
    /// Nothing can resume the sessions: the agent left them for newer ones, or its row ended with nothing owed to it.
    Unused,
    /// It is the main agent's newest session, which `fld claude` continues.
    MainSession,
    /// Its last turn ended for a cause outside it, and fold owes it a re-run.
    Waiting,
    /// An agent stopped the worker to wait for its go.
    Parked,
    /// fold owes the worker a resume.
    OwedResume,
    /// A message waits for the worker.
    OwedMessage,
    /// A queued start names the agent.
    Queued,
    /// A file is no plain file or folder, or a folder above it is a symlink.
    InvalidPath,
    /// The removal failed; the next run tries again.
    Failed,
}

impl GcSessionReason {
    /// Every reason, so the reference can be checked against the names `fld gc` answers with.
    pub const ALL: [Self; 9] = [
        Self::Unused,
        Self::MainSession,
        Self::Waiting,
        Self::Parked,
        Self::OwedResume,
        Self::OwedMessage,
        Self::Queued,
        Self::InvalidPath,
        Self::Failed,
    ];
}

/// The session files of one agent that the run removed, or would remove, or kept for one reason.
#[derive(Debug, Serialize, Deserialize, ToSchema)]
pub struct GcSession {
    /// The agent name.
    pub agent: String,
    /// How many sessions had files.
    pub sessions: u64,
    /// The bytes of those files.
    pub bytes: u64,
    pub action: GcAction,
    pub reason: GcSessionReason,
}

impl From<&SessionFiles> for GcSession {
    fn from(files: &SessionFiles) -> Self {
        let (action, reason) = match files.decision {
            SessionDecision::Remove => (GcAction::Remove, GcSessionReason::Unused),
            SessionDecision::Keep(keep) => (
                GcAction::Keep,
                match keep {
                    SessionKeep::MainSession => GcSessionReason::MainSession,
                    SessionKeep::Waiting => GcSessionReason::Waiting,
                    SessionKeep::Parked => GcSessionReason::Parked,
                    SessionKeep::OwedResume => GcSessionReason::OwedResume,
                    SessionKeep::OwedMessage => GcSessionReason::OwedMessage,
                    SessionKeep::Queued => GcSessionReason::Queued,
                    SessionKeep::InvalidPath => GcSessionReason::InvalidPath,
                    SessionKeep::Failed => GcSessionReason::Failed,
                },
            ),
        };
        Self {
            agent: files.agent.to_string(),
            sessions: files.sessions,
            bytes: files.bytes,
            action,
            reason,
        }
    }
}

/// How a cleanup ended; `would_run` marks one that a dry run lists and does not run.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
#[serde(rename_all = "snake_case")]
pub enum GcCleanupResult {
    Passed,
    Failed,
    TimedOut,
    WouldRun,
}

/// One cleanup that the run ran, or would run.
#[derive(Debug, Serialize, Deserialize, ToSchema)]
pub struct GcCleanup {
    /// The workspace id such as `ws-12`, or `checks` for fold's check folder.
    pub folder: String,
    pub result: GcCleanupResult,
    /// The stable error code of a failure; absent for a pass and for `would_run`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub code: Option<String>,
    /// The exit code of the command; absent when it had none.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub exit_code: Option<i32>,
}

impl From<&CleanupRun> for GcCleanup {
    fn from(run: &CleanupRun) -> Self {
        Self {
            folder: run.folder.clone(),
            result: match run.result {
                CleanupResult::Passed => GcCleanupResult::Passed,
                CleanupResult::Failed => GcCleanupResult::Failed,
                CleanupResult::TimedOut => GcCleanupResult::TimedOut,
                CleanupResult::WouldRun => GcCleanupResult::WouldRun,
            },
            code: run.code.map(str::to_owned),
            exit_code: run.exit_code,
        }
    }
}

/// Whether the run removed a directory or folder, or would in a dry run, or kept it.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
#[serde(rename_all = "snake_case")]
pub enum GcAction {
    Remove,
    Keep,
}

/// Why the run removes or keeps the directory of a closed workspace.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
#[serde(rename_all = "snake_case")]
pub enum GcWorkspaceReason {
    /// Its owning agent has no worker process that has not ended and no open session.
    OwnerEnded,
    /// It closed longer than `closed_workspace_days` ago.
    PastWindow,
    /// A worker process of its owning agent has not ended, and the window has not passed.
    OwnerProcess,
    /// Its owning agent has an open session, and the window has not passed.
    OwnerSession,
    /// An open session works in the directory.
    SessionInside,
    /// The path names no directory directly below `.fold/ws/`.
    InvalidPath,
    /// The directory, or one below it, is on another file system than `.fold/ws/`, such as a mount; fold never deletes across it.
    OtherFilesystem,
    /// The removal failed with `code`; the next run tries again.
    Failed,
}

impl GcWorkspaceReason {
    /// Every reason, so the reference can be checked against the names `fld gc` answers with.
    pub const ALL: [Self; 8] = [
        Self::OwnerEnded,
        Self::PastWindow,
        Self::OwnerProcess,
        Self::OwnerSession,
        Self::SessionInside,
        Self::InvalidPath,
        Self::OtherFilesystem,
        Self::Failed,
    ];
}

/// One closed workspace not recorded as removed, or whose directory came back.
#[derive(Debug, Serialize, Deserialize, ToSchema)]
pub struct GcWorkspace {
    /// The workspace id, such as `ws-9`.
    pub workspace: String,
    /// The directory relative to the project folder.
    pub path: String,
    /// The worker that owns the workspace.
    #[schema(required = true)]
    pub owner: Option<String>,
    /// fold had removed the directory, and a directory was at its path again.
    pub returned: bool,
    pub action: GcAction,
    pub reason: GcWorkspaceReason,
    /// The error code of a removal that failed.
    #[schema(required = true)]
    pub code: Option<String>,
}

/// Why the run removes or keeps the folder of a finished task worker or reviewer.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
#[serde(rename_all = "snake_case")]
pub enum GcWorkerReason {
    /// The worker can never run again on its own.
    Finished,
    /// A worker row of the agent holds an unreleased claim.
    Claim,
    /// The agent has an open session, or an open session works in the folder.
    Session,
    /// An agent stopped the worker to wait for its go.
    Parked,
    /// Its last turn ended for a cause outside it, and fold owes it a re-run.
    Waiting,
    /// fold owes the worker a resume.
    OwedResume,
    /// A message waits for the worker.
    OwedMessage,
    /// The folder is no directory, or a symlink.
    InvalidPath,
    /// The removal failed; the next run tries again.
    Failed,
}

impl GcWorkerReason {
    /// Every reason, so the reference can be checked against the names `fld gc` answers with.
    pub const ALL: [Self; 9] = [
        Self::Finished,
        Self::Claim,
        Self::Session,
        Self::Parked,
        Self::Waiting,
        Self::OwedResume,
        Self::OwedMessage,
        Self::InvalidPath,
        Self::Failed,
    ];
}

/// One folder `.fold/workers/<name>` of a task worker or reviewer that stopped longer than `closed_workspace_days` ago.
#[derive(Debug, Serialize, Deserialize, ToSchema)]
pub struct GcWorker {
    /// The worker's agent name.
    pub agent: String,
    /// The bytes of the files in the folder.
    pub bytes: u64,
    pub action: GcAction,
    pub reason: GcWorkerReason,
}

impl From<&ClosedDirectory> for GcWorkspace {
    fn from(closed: &ClosedDirectory) -> Self {
        let (action, reason, code) = match closed.decision {
            ClosedDecision::Remove(RemovalReason::OwnerEnded) => {
                (GcAction::Remove, GcWorkspaceReason::OwnerEnded, None)
            }
            ClosedDecision::Remove(RemovalReason::PastWindow) => {
                (GcAction::Remove, GcWorkspaceReason::PastWindow, None)
            }
            ClosedDecision::Keep(reason) => {
                let (reason, code) = match reason {
                    KeepReason::OwnerProcess => (GcWorkspaceReason::OwnerProcess, None),
                    KeepReason::OwnerSession => (GcWorkspaceReason::OwnerSession, None),
                    KeepReason::SessionInside => (GcWorkspaceReason::SessionInside, None),
                    KeepReason::InvalidPath => (GcWorkspaceReason::InvalidPath, None),
                    KeepReason::OtherFilesystem => (
                        GcWorkspaceReason::OtherFilesystem,
                        Some(fold_core::codes::DIRECTORY_OTHER_FILESYSTEM.to_owned()),
                    ),
                    KeepReason::Failed(code) => (GcWorkspaceReason::Failed, Some(code.to_owned())),
                };
                (GcAction::Keep, reason, code)
            }
        };
        Self {
            workspace: closed.workspace.to_string(),
            path: closed.path.clone(),
            owner: closed.owner.clone(),
            returned: closed.returned,
            action,
            reason,
            code,
        }
    }
}

impl From<&WorkerFolder> for GcWorker {
    fn from(folder: &WorkerFolder) -> Self {
        let (action, reason) = match folder.decision {
            FolderDecision::Remove => (GcAction::Remove, GcWorkerReason::Finished),
            FolderDecision::Keep(keep) => (
                GcAction::Keep,
                match keep {
                    FolderKeep::Claim => GcWorkerReason::Claim,
                    FolderKeep::Session => GcWorkerReason::Session,
                    FolderKeep::Parked => GcWorkerReason::Parked,
                    FolderKeep::Waiting => GcWorkerReason::Waiting,
                    FolderKeep::OwedResume => GcWorkerReason::OwedResume,
                    FolderKeep::OwedMessage => GcWorkerReason::OwedMessage,
                    FolderKeep::InvalidPath => GcWorkerReason::InvalidPath,
                    FolderKeep::Failed => GcWorkerReason::Failed,
                },
            ),
        };
        Self {
            agent: folder.agent.to_string(),
            bytes: folder.bytes,
            action,
            reason,
        }
    }
}

/// Collects the project's garbage: prunes checkpoints, removes the closed workspace directories that are due, the folders of finished task workers and reviewers and the files of unused sessions in fold's accounts folder and of this project's workers in the person's own Claude Code folder, and deletes unreferenced objects. Socket only; used by `fld gc`.
#[utoipa::path(
    post,
    path = "/api/v1/projects/{slug}/gc",
    operation_id = "run_gc",
    params(("slug" = String, Path, description = "The project slug")),
    request_body = GcRequest,
    responses(
        (status = 200, description = "The run finished", body = GcCounts),
        (status = 400, description = "The body is not valid", body = ErrorEnvelope),
        (status = 404, description = "Not on the socket, or the slug is not registered", body = ErrorEnvelope),
        (status = 409, description = "A run of this project is in progress (`gc_in_progress`)", body = ErrorEnvelope),
        (status = 503, description = "The project failed to open", body = ErrorEnvelope),
        (status = 500, description = "Internal error", body = ErrorEnvelope),
    )
)]
pub async fn collect_garbage(
    _socket: SocketOnly,
    Project(handle): Project,
    ApiJson(request): ApiJson<GcRequest>,
) -> Result<Json<GcCounts>, ApiError> {
    let report = projects::gc(&handle, request.dry_run).await?;
    Ok(Json(GcCounts {
        dry_run: request.dry_run,
        examined: report.examined,
        deleted: report.deleted,
        bytes_freed: report.bytes_freed,
        tmp_removed: report.tmp_removed,
        missing: u64::try_from(report.missing.len()).unwrap_or(u64::MAX),
        workspaces_removed: report.workspaces_removed,
        checkpoints_pruned: report.checkpoints_pruned,
        workers_removed: report.workers_removed,
        worker_bytes_freed: report.worker_bytes_freed,
        workspaces: report.workspaces.iter().map(GcWorkspace::from).collect(),
        workers: report.workers.iter().map(GcWorker::from).collect(),
        cleanups: report.cleanups.iter().map(GcCleanup::from).collect(),
        sessions_removed: report.sessions_removed,
        session_bytes_freed: report.session_bytes_freed,
        sessions: report.sessions.iter().map(GcSession::from).collect(),
    }))
}

/// The remote to check: `url` or `name`, one of the two.
#[derive(Debug, Deserialize, ToSchema)]
#[serde(deny_unknown_fields)]
pub struct RemoteCheckRequest {
    /// A URL or absolute path of a Git repository, which the project's config need not hold.
    #[serde(default)]
    pub url: Option<String>,
    /// The name of a remote in the project's config.
    #[serde(default)]
    pub name: Option<String>,
}

#[derive(Debug, Serialize, ToSchema)]
pub struct RemoteCheckResult {
    /// Always true: a remote that cannot be read answers with an error.
    pub ok: bool,
    /// The branch the remote's `HEAD` names; null when it has none, as an empty repository has none.
    #[schema(required = true, example = "main")]
    pub branch: Option<String>,
    /// The account the daemon runs as, whose SSH key and `known_hosts` file Git used; null when the daemon's environment does not name it.
    #[schema(required = true)]
    pub user: Option<String>,
}

/// Reads a Git remote with `git ls-remote` as the user the daemon runs as, and changes nothing. Socket only.
#[utoipa::path(
    post,
    path = "/api/v1/projects/{slug}/remotes/check",
    operation_id = "check_remote",
    params(("slug" = String, Path, description = "The project slug")),
    request_body = RemoteCheckRequest,
    responses(
        (status = 200, description = "The remote answered", body = RemoteCheckResult),
        (status = 400, description = "The body does not give one of `url` and `name`, the URL or name is not valid, or Git sync is off (`reason` `git_sync_off`)", body = ErrorEnvelope),
        (status = 404, description = "Not on the socket, or the slug is not registered", body = ErrorEnvelope),
        (status = 409, description = "The project has no remote of that name (`remote_not_set`), or the config is invalid", body = ErrorEnvelope),
        (status = 502, description = "Git could not read the remote: `git_key_refused`, `git_host_key_unknown`, `git_repository_not_found`, `git_network_unreachable`, or `git_failed` for any other cause", body = ErrorEnvelope),
        (status = 503, description = "The project failed to open, or git is not on PATH", body = ErrorEnvelope),
        (status = 500, description = "Internal error", body = ErrorEnvelope),
    )
)]
pub async fn check_remote(
    _socket: SocketOnly,
    Project(handle): Project,
    ApiJson(body): ApiJson<RemoteCheckRequest>,
) -> Result<Json<RemoteCheckResult>, ApiError> {
    let target = match (body.url, body.name) {
        (Some(url), None) => RemoteTarget::Url(url),
        (None, Some(name)) => RemoteTarget::Name(name),
        _ => {
            return Err(ApiError::invalid_request(
                "give `url` or `name`, one of the two",
            ));
        }
    };
    let check = projects::check_remote_access(&handle, &Git::default(), target).await?;
    Ok(Json(RemoteCheckResult {
        ok: true,
        branch: check.branch,
        user: check.user,
    }))
}

#[derive(Debug, Serialize, ToSchema)]
#[serde(rename_all = "snake_case")]
pub enum PushState {
    /// Every main revision was on the remote already; nothing was written.
    UpToDate,
    /// New commits were sent to the remote branch.
    Pushed,
}

/// Which remote a push or pull uses.
#[derive(Debug, Deserialize, IntoParams)]
#[into_params(parameter_in = Query)]
pub struct RemoteQuery {
    /// The remote's name; left out, the only remote.
    #[serde(default)]
    pub remote: Option<String>,
}

#[derive(Debug, Serialize, ToSchema)]
pub struct PushResult {
    pub outcome: PushState,
    /// The remote's name.
    pub remote: String,
    /// The remote branch.
    pub branch: String,
    /// The first revision of this push; null when up to date.
    #[schema(required = true)]
    pub first: Option<String>,
    /// The newest revision on the remote.
    #[schema(required = true)]
    pub last: Option<String>,
    pub commits: usize,
    /// The commit the remote branch points to; null when up to date.
    #[schema(required = true)]
    pub head: Option<String>,
}

impl From<PushOutcome> for PushResult {
    fn from(outcome: PushOutcome) -> Self {
        match outcome {
            PushOutcome::UpToDate {
                remote,
                branch,
                last,
            } => Self {
                outcome: PushState::UpToDate,
                remote,
                branch,
                first: None,
                last: last.map(|last| last.to_string()),
                commits: 0,
                head: None,
            },
            PushOutcome::Synced {
                remote,
                branch,
                first,
                last,
                commits,
                head,
            } => Self {
                outcome: PushState::Pushed,
                remote,
                branch,
                first: Some(first.to_string()),
                last: Some(last.to_string()),
                commits,
                head: Some(head.to_string()),
            },
        }
    }
}

/// Pushes the main revisions not yet on the Git remote of the project, without force. Socket only; the human comes from `x-fold-human`.
#[utoipa::path(
    post,
    path = "/api/v1/projects/{slug}/push",
    operation_id = "push_project",
    params(("slug" = String, Path, description = "The project slug"), RemoteQuery),
    responses(
        (status = 200, description = "The remote branch holds main", body = PushResult),
        (status = 400, description = "The human name or the query is not valid, or the project has several remotes and the query names none", body = ErrorEnvelope),
        (status = 401, description = "`human_name_required`: the request names no human", body = ErrorEnvelope),
        (status = 404, description = "Not on the socket, or the slug is not registered", body = ErrorEnvelope),
        (status = 409, description = "No remote is set, the remote is ahead or diverged, or the config or sync map is invalid", body = ErrorEnvelope),
        (status = 502, description = "A Git command failed", body = ErrorEnvelope),
        (status = 503, description = "The project failed to open, or git is not on PATH", body = ErrorEnvelope),
        (status = 500, description = "Internal error", body = ErrorEnvelope),
    )
)]
pub async fn push(
    _socket: SocketOnly,
    human: Human,
    Project(handle): Project,
    ApiQuery(query): ApiQuery<RemoteQuery>,
) -> Result<Json<PushResult>, ApiError> {
    let outcome = projects::push(
        &handle,
        &human.actor(),
        &Git::default(),
        query.remote.as_deref(),
    )
    .await?;
    Ok(Json(outcome.into()))
}

#[derive(Debug, Serialize, ToSchema)]
#[serde(rename_all = "snake_case")]
pub enum PullState {
    /// Main holds the remote branch already, or the remote has no such branch.
    UpToDate,
    /// The remote commit merged cleanly into main as a new revision.
    Integrated,
    /// The merge conflicted and main did not move; the sync task resolves it.
    Conflicted,
}

/// One path whose merge conflicted.
#[derive(Debug, Serialize, ToSchema)]
pub struct PullConflict {
    pub path: String,
    /// `both_modified_text`, `both_modified_binary`, `modify_delete`, `add_add` or `type_change`.
    pub kind: String,
}

#[derive(Debug, Serialize, ToSchema)]
pub struct PullResult {
    pub outcome: PullState,
    /// The remote's name.
    pub remote: String,
    /// The remote branch.
    pub branch: String,
    /// The fetched tip of the remote branch; null when the remote has no such branch.
    #[schema(required = true)]
    pub remote_commit: Option<String>,
    /// The revision the pull integration made; null unless integrated.
    #[schema(required = true, example = "r18")]
    pub revision: Option<String>,
    /// The sync task that resolves a conflict; null unless conflicted.
    #[schema(required = true, example = "T-12")]
    pub task: Option<String>,
    /// The sync task's workspace; null unless conflicted.
    #[schema(required = true, example = "ws-9")]
    pub workspace: Option<String>,
    /// In path order; empty unless conflicted.
    pub conflicted: Vec<PullConflict>,
    /// False when an open sync task for the same commit existed already and nothing was created.
    pub created: bool,
}

impl From<PullOutcome> for PullResult {
    fn from(outcome: PullOutcome) -> Self {
        match outcome {
            PullOutcome::UpToDate {
                remote,
                branch,
                remote_commit,
            } => Self {
                outcome: PullState::UpToDate,
                remote,
                branch,
                remote_commit: remote_commit.map(|commit| commit.to_string()),
                revision: None,
                task: None,
                workspace: None,
                conflicted: Vec::new(),
                created: false,
            },
            PullOutcome::Integrated {
                remote,
                branch,
                remote_commit,
                revision,
            } => Self {
                outcome: PullState::Integrated,
                remote,
                branch,
                remote_commit: Some(remote_commit.to_string()),
                revision: Some(revision.to_string()),
                task: None,
                workspace: None,
                conflicted: Vec::new(),
                created: false,
            },
            PullOutcome::Conflicted {
                remote,
                branch,
                remote_commit,
                task,
                workspace,
                conflicted,
                created,
            } => Self {
                outcome: PullState::Conflicted,
                remote,
                branch,
                remote_commit: Some(remote_commit.to_string()),
                revision: None,
                task: Some(task.to_string()),
                workspace: workspace.map(|workspace| workspace.to_string()),
                conflicted: conflicted
                    .into_iter()
                    .map(|conflict| PullConflict {
                        path: conflict.path,
                        kind: conflict.kind.as_str().to_owned(),
                    })
                    .collect(),
                created,
            },
        }
    }
}

/// Brings the remote branch into main: a clean merge integrates, a conflict creates a sync task with a workspace that holds the merge. Socket only; the human comes from `x-fold-human`.
#[utoipa::path(
    post,
    path = "/api/v1/projects/{slug}/pull",
    operation_id = "pull_project",
    params(("slug" = String, Path, description = "The project slug"), RemoteQuery),
    responses(
        (status = 200, description = "Main holds the remote branch, or a sync task resolves the conflict", body = PullResult),
        (status = 400, description = "The human name or the query is not valid, or the project has several remotes and the query names none", body = ErrorEnvelope),
        (status = 401, description = "`human_name_required`: the request names no human", body = ErrorEnvelope),
        (status = 404, description = "Not on the socket, or the slug is not registered", body = ErrorEnvelope),
        (status = 409, description = "No remote is set, main moved during every attempt, the mirror diverged, or the config or sync map is invalid", body = ErrorEnvelope),
        (status = 502, description = "A Git command failed", body = ErrorEnvelope),
        (status = 503, description = "The project failed to open, git is not on PATH, or the objects of the integration could not be stored", body = ErrorEnvelope),
        (status = 500, description = "Internal error", body = ErrorEnvelope),
    )
)]
pub async fn pull(
    _socket: SocketOnly,
    human: Human,
    Project(handle): Project,
    ApiQuery(query): ApiQuery<RemoteQuery>,
) -> Result<Json<PullResult>, ApiError> {
    let outcome = projects::pull(
        &handle,
        &human.actor(),
        &Git::default(),
        query.remote.as_deref(),
    )
    .await?;
    Ok(Json(outcome.into()))
}

#[derive(Debug, Serialize, ToSchema)]
#[serde(rename_all = "snake_case")]
pub enum RecordState {
    /// The project folder holds no change that is not recorded.
    UpToDate,
    /// The human change merged cleanly into main as a new revision, and the project folder follows main.
    Recorded,
    /// The merge conflicted and main did not move; the main agent prepares the merge with the human.
    Conflicted,
}

/// A file of the project folder that fold leaves out, as an import does.
#[derive(Debug, Serialize, ToSchema)]
pub struct RecordSkipped {
    pub path: String,
    /// Why it is left out, such as `too_large`.
    pub reason: String,
}

/// An open task workspace whose own changes touch a file the human changed.
#[derive(Debug, Serialize, ToSchema)]
pub struct RecordTouched {
    #[schema(example = "T-12")]
    pub task: String,
    #[schema(example = "ws-9")]
    pub workspace: String,
}

#[derive(Debug, Serialize, ToSchema)]
pub struct RecordResult {
    pub outcome: RecordState,
    /// The Git commit of the new revision while Git sync is on; null otherwise.
    #[schema(required = true)]
    pub commit: Option<String>,
    /// Main's head: the new revision of a recorded change, else the head main stays on.
    #[schema(example = "r18")]
    pub revision: String,
    /// The files the human changed, in path order; empty unless recorded.
    pub files: Vec<String>,
    /// In path order; empty unless conflicted.
    pub conflicted: Vec<PullConflict>,
    pub touched: Vec<RecordTouched>,
    pub skipped: Vec<RecordSkipped>,
    /// False when the same conflicted change waited already and nothing was written.
    pub created: bool,
    /// The unstash that a stop had left part-way, which this command finished first; null when none was finished.
    #[schema(required = true)]
    pub unstash: Option<UnstashResult>,
}

impl From<RecordOutcome> for RecordResult {
    fn from(outcome: RecordOutcome) -> Self {
        let touched = |touched: Vec<projects::TouchedTask>| {
            touched
                .into_iter()
                .map(|touched| RecordTouched {
                    task: touched.task.to_string(),
                    workspace: touched.workspace.to_string(),
                })
                .collect()
        };
        let skipped = |skipped: Vec<fold_vcs::scan::Skipped>| {
            skipped
                .into_iter()
                .map(|skipped| RecordSkipped {
                    path: skipped.path.to_string(),
                    reason: skipped.reason.as_str().to_owned(),
                })
                .collect()
        };
        match outcome {
            RecordOutcome::UpToDate { revision } => Self {
                outcome: RecordState::UpToDate,
                commit: None,
                revision: revision.to_string(),
                files: Vec::new(),
                conflicted: Vec::new(),
                touched: Vec::new(),
                skipped: Vec::new(),
                created: false,
                unstash: None,
            },
            RecordOutcome::Recorded {
                commit,
                revision,
                files,
                touched: found,
                skipped: left,
            } => Self {
                outcome: RecordState::Recorded,
                commit: commit.map(|commit| commit.to_string()),
                revision: revision.to_string(),
                files,
                conflicted: Vec::new(),
                touched: touched(found),
                skipped: skipped(left),
                created: true,
                unstash: None,
            },
            RecordOutcome::Conflicted {
                head,
                conflicted,
                touched: found,
                skipped: left,
                created,
            } => Self {
                outcome: RecordState::Conflicted,
                commit: None,
                revision: head.to_string(),
                files: Vec::new(),
                conflicted: conflicted
                    .into_iter()
                    .map(|conflict| PullConflict {
                        path: conflict.path,
                        kind: conflict.kind.as_str().to_owned(),
                    })
                    .collect(),
                touched: touched(found),
                skipped: skipped(left),
                created,
                unstash: None,
            },
        }
    }
}

/// Records the human's changes in the project folder on main, as `fld record` asks: what the folder holds against the entries fold last wrote there is one change of the human's, which a clean merge integrates with no review, and the folder follows main; a conflict leaves main as it is and waits in Needs you while the main agent prepares the merge. While Git sync is on, the human's Git commits on the branch are recorded first, and a project whose branch or HEAD shows a change fold did not make is refused until the human undoes it. Socket only; the human comes from `x-fold-human`, and a process under a worker fold started is refused.
#[utoipa::path(
    post,
    path = "/api/v1/projects/{slug}/record",
    operation_id = "record_project",
    params(("slug" = String, Path, description = "The project slug"), RecordQuery),
    responses(
        (status = 200, description = "Main holds the human change, or it waits for the main agent", body = RecordResult),
        (status = 400, description = "The human name is not valid, the branch or HEAD shows a change fold did not make (`reason` `head_moved`), or files still hold the conflict of `fld unstash` (`reason` `stash_markers`, the files in `paths`)", body = ErrorEnvelope),
        (status = 401, description = "`human_name_required`: the request names no human", body = ErrorEnvelope),
        (status = 404, description = "Not on the socket, or the slug is not registered", body = ErrorEnvelope),
        (status = 409, description = "`record_needs_confirmation`: the change empties a tracked file, adds many empty files or holds files that changed while a worker worked, and `confirm` does not name its tree; the details name the files of each reason with their counts, the agents, and the `tree` to confirm. Otherwise main moved during every attempt, or the config or sync map is invalid", body = ErrorEnvelope),
        (status = 502, description = "A Git command failed", body = ErrorEnvelope),
        (status = 503, description = "The project failed to open, git is not on PATH, or the objects of the change could not be stored", body = ErrorEnvelope),
        (status = 500, description = "Internal error", body = ErrorEnvelope),
    )
)]
pub async fn record(
    _socket: SocketOnly,
    human: Human,
    Project(handle): Project,
    ApiQuery(query): ApiQuery<RecordQuery>,
) -> Result<Json<RecordResult>, ApiError> {
    record_as(&handle, &human, &query).await
}

/// The confirmation of a record that asked for one.
#[derive(Debug, Deserialize, IntoParams)]
#[into_params(parameter_in = Query)]
pub struct RecordQuery {
    /// The `tree` of a `record_needs_confirmation` refusal: the record goes on while the folder still holds that tree.
    pub confirm: Option<String>,
}

/// Records the project folder for `human`, as `fld record` and the web's record of a worker's change ask.
pub(crate) async fn record_as(
    handle: &std::sync::Arc<crate::projects::ProjectHandle>,
    human: &Human,
    query: &RecordQuery,
) -> Result<Json<RecordResult>, ApiError> {
    let confirm = query
        .confirm
        .as_deref()
        .map(|tree| {
            tree.parse::<fold_core::object::ObjectHash>().map_err(|_| {
                fold_core::FoldError::new(
                    fold_core::codes::INVALID_REQUEST,
                    "confirm is not a tree hash",
                )
                .with_details([("field", serde_json::json!("confirm"))])
            })
        })
        .transpose()?;
    let done = projects::record(handle, &human.actor(), &Git::default(), confirm).await?;
    let mut result = RecordResult::from(done.outcome);
    result.unstash = done.unstash.map(UnstashResult::from);
    Ok(Json(result))
}

/// The paths `fld untrack` removes from main.
#[derive(Debug, Deserialize, ToSchema)]
pub struct UntrackRequest {
    /// Paths relative to the project folder; a directory stands for every tracked path below it.
    #[schema(example = json!(["config/local.env"]))]
    pub paths: Vec<String>,
}

#[derive(Debug, Serialize, ToSchema)]
pub struct UntrackResult {
    /// The new revision, which no longer holds the paths.
    #[schema(example = "r18")]
    pub revision: String,
    /// The Git commit of the new revision while Git sync is on; null otherwise.
    #[schema(required = true)]
    pub commit: Option<String>,
    /// The tracked paths the revision removes, in path order.
    pub files: Vec<String>,
    /// The paths of `files` that no ignore rule matches, so the next `fld record` records them again.
    pub unignored: Vec<String>,
    pub touched: Vec<RecordTouched>,
    /// The unstash that a stop had left part-way, which this command finished first; null when none was finished.
    #[schema(required = true)]
    pub unstash: Option<UnstashResult>,
}

/// Stops tracking files of the project folder, as `fld untrack` asks: one revision of the human removes every path main tracks at or below each named path, and the files stay in the folder. Other changes of the folder stay unrecorded. Older revisions keep the files. Socket only; the human comes from `x-fold-human`.
#[utoipa::path(
    post,
    path = "/api/v1/projects/{slug}/untrack",
    operation_id = "untrack_project_paths",
    params(("slug" = String, Path, description = "The project slug")),
    request_body = UntrackRequest,
    responses(
        (status = 200, description = "Main no longer tracks the paths", body = UntrackResult),
        (status = 400, description = "A path is not valid, no path is named, the branch or HEAD shows a change fold did not make (`reason` `head_moved`), the human's Git commits wait for the main agent (`reason` `git_commits_wait`), or main changed a path since the folder's revision (`reason` `main_changed`, the paths in `paths`)", body = ErrorEnvelope),
        (status = 401, description = "`human_name_required`: the request names no human", body = ErrorEnvelope),
        (status = 404, description = "Not on the socket, the slug is not registered, or main does not track a path (`path_not_tracked`, the paths in `paths`)", body = ErrorEnvelope),
        (status = 409, description = "Main moved during every attempt, or the config or sync map is invalid", body = ErrorEnvelope),
        (status = 502, description = "A Git command failed", body = ErrorEnvelope),
        (status = 503, description = "The project failed to open, or git is not on PATH", body = ErrorEnvelope),
        (status = 500, description = "Internal error", body = ErrorEnvelope),
    )
)]
pub async fn untrack(
    _socket: SocketOnly,
    human: Human,
    Project(handle): Project,
    ApiJson(body): ApiJson<UntrackRequest>,
) -> Result<Json<UntrackResult>, ApiError> {
    let done = projects::untrack(&handle, &human.actor(), &Git::default(), &body.paths).await?;
    let outcome = done.outcome;
    Ok(Json(UntrackResult {
        revision: outcome.revision.to_string(),
        commit: outcome.commit.map(|commit| commit.to_string()),
        files: outcome.files,
        unignored: outcome.unignored,
        touched: outcome
            .touched
            .into_iter()
            .map(|touched| RecordTouched {
                task: touched.task.to_string(),
                workspace: touched.workspace.to_string(),
            })
            .collect(),
        unstash: done.unstash.map(UnstashResult::from),
    }))
}

#[derive(Debug, Serialize, ToSchema)]
#[serde(rename_all = "snake_case")]
pub enum StashState {
    /// The project folder holds no change that is not recorded; nothing was stashed.
    Nothing,
    /// The changes are the newest entry, `stash@{0}`, and the project folder follows main.
    Stashed,
}

#[derive(Debug, Serialize, ToSchema)]
pub struct StashResult {
    pub outcome: StashState,
    /// The main revision the project folder holds now.
    #[schema(example = "r18")]
    pub revision: String,
    /// The paths of the new entry, in path order; empty when nothing was stashed.
    pub files: Vec<String>,
    /// The entries on the stack now.
    pub entries: u32,
    /// New files the read of the folder left out, such as one over the size limit: they stay in the folder and are not in the entry.
    pub skipped: Vec<RecordSkipped>,
    /// The unstash that a stop had left part-way, which this command finished first; null when none was finished.
    #[schema(required = true)]
    pub unstash: Option<UnstashResult>,
}

impl From<StashOutcome> for StashResult {
    fn from(outcome: StashOutcome) -> Self {
        let skipped = |skipped: Vec<fold_vcs::scan::Skipped>| {
            skipped
                .into_iter()
                .map(|skipped| RecordSkipped {
                    path: skipped.path.to_string(),
                    reason: skipped.reason.as_str().to_owned(),
                })
                .collect()
        };
        match outcome {
            StashOutcome::Nothing {
                revision,
                entries,
                skipped: left,
            } => Self {
                outcome: StashState::Nothing,
                revision: revision.to_string(),
                files: Vec::new(),
                entries: u32::try_from(entries).unwrap_or(u32::MAX),
                skipped: skipped(left),
                unstash: None,
            },
            StashOutcome::Stashed {
                revision,
                files,
                entries,
                skipped: left,
            } => Self {
                outcome: StashState::Stashed,
                revision: revision.to_string(),
                files,
                entries: u32::try_from(entries).unwrap_or(u32::MAX),
                skipped: skipped(left),
                unstash: None,
            },
        }
    }
}

/// Puts the human's changes in the project folder aside, as `fld stash` asks: what the folder holds against the entries fold last wrote there becomes the newest entry of fold's own stash, those paths go back to fold's entries, and the folder follows main. While Git sync is on, the index entries of those paths go back too; no Git stash is made. A conflicted human change from an earlier `fld record` that waits for the main agent is closed with `human_change.withdrawn`, since the entry holds its changes. A project whose branch or HEAD shows a change fold did not make is refused, and so is one whose unstash conflict waits or that holds a file fold tracks and cannot read. Socket only; the human comes from `x-fold-human`.
#[utoipa::path(
    post,
    path = "/api/v1/projects/{slug}/stash",
    operation_id = "stash_project",
    params(("slug" = String, Path, description = "The project slug")),
    responses(
        (status = 200, description = "The changes are stashed, or there were none", body = StashResult),
        (status = 400, description = "The human name is not valid; the branch or HEAD shows a change fold did not make (`reason` `head_moved`); the human's Git commits wait for the main agent (`reason` `git_commits_wait`); an unstash conflict waits (`reason` `stash_conflicted`); files still hold the conflict of `fld unstash` (`reason` `stash_markers`, the files in `paths`); a file fold tracks is too large or unreadable to stash (`reason` `skipped_tracked`, the files in `paths`); or files changed while fold stashed them (`reason` `changed_during_stash`)", body = ErrorEnvelope),
        (status = 401, description = "`human_name_required`: the request names no human", body = ErrorEnvelope),
        (status = 404, description = "Not on the socket, or the slug is not registered", body = ErrorEnvelope),
        (status = 409, description = "The config or sync map is invalid", body = ErrorEnvelope),
        (status = 502, description = "A Git command failed", body = ErrorEnvelope),
        (status = 503, description = "The project failed to open, git is not on PATH, or the objects of the entry could not be stored", body = ErrorEnvelope),
        (status = 500, description = "Internal error", body = ErrorEnvelope),
    )
)]
pub async fn stash(
    _socket: SocketOnly,
    human: Human,
    Project(handle): Project,
) -> Result<Json<StashResult>, ApiError> {
    let done = projects::stash(&handle, &human.actor(), &Git::default()).await?;
    let mut result = StashResult::from(done.outcome);
    result.unstash = done.unstash.map(UnstashResult::from);
    Ok(Json(result))
}

#[derive(Debug, Serialize, ToSchema)]
#[serde(rename_all = "snake_case")]
pub enum UnstashState {
    /// The newest entry merged cleanly into the project folder and left the stack; its files are changes that no revision records again.
    Applied,
    /// The merge conflicted: the folder holds conflict markers, or the stash's side beside a file, and the entry stays until `fld record` finds them fixed.
    Conflicted,
}

/// One path where the unstash conflicted with the project folder.
#[derive(Debug, Serialize, ToSchema)]
pub struct UnstashConflictView {
    pub path: String,
    /// `both_modified_text`, `both_modified_binary`, `modify_delete`, `add_add` or `type_change`.
    pub kind: String,
    /// The file or directory beside the path that holds the stash's side of a conflict that takes no markers; null for a text conflict, which holds markers.
    #[schema(required = true, example = "logo.png.fold-stash")]
    pub sidecar: Option<String>,
}

#[derive(Debug, Serialize, ToSchema)]
pub struct UnstashResult {
    pub outcome: UnstashState,
    /// The main revision the project folder holds, which the conflict markers name; null when the merge was clean.
    #[schema(required = true, example = "r18")]
    pub revision: Option<String>,
    /// The paths of the entry, in path order.
    pub files: Vec<String>,
    /// In path order; empty unless conflicted.
    pub conflicted: Vec<UnstashConflictView>,
    /// The entries on the stack now.
    pub entries: u32,
}

impl From<UnstashOutcome> for UnstashResult {
    fn from(outcome: UnstashOutcome) -> Self {
        let count = |entries: usize| u32::try_from(entries).unwrap_or(u32::MAX);
        match outcome {
            UnstashOutcome::Applied { files, entries } => Self {
                outcome: UnstashState::Applied,
                revision: None,
                files,
                conflicted: Vec::new(),
                entries: count(entries),
            },
            UnstashOutcome::Conflicted {
                revision,
                files,
                conflicted,
                entries,
            } => Self {
                outcome: UnstashState::Conflicted,
                revision: Some(revision.to_string()),
                files,
                conflicted: conflicted
                    .into_iter()
                    .map(|conflict| UnstashConflictView {
                        path: conflict.path,
                        kind: conflict.kind.as_str().to_owned(),
                        sidecar: conflict.sidecar,
                    })
                    .collect(),
                entries: count(entries),
            },
        }
    }
}

/// Merges the newest entry of the stash into the project folder as it is now, as `fld unstash` asks, with the human's newer unrecorded changes. A clean merge writes the files, which are changes that no revision records again, and removes the entry. A conflict writes conflict markers labelled `main (r<n>)` and `stash@{0}`, or the stash's side as `<path>.fold-stash`, keeps the entry, and holds the folder until `fld record` finds the files fixed. Socket only; the human comes from `x-fold-human`.
#[utoipa::path(
    post,
    path = "/api/v1/projects/{slug}/unstash",
    operation_id = "unstash_project",
    params(("slug" = String, Path, description = "The project slug")),
    responses(
        (status = 200, description = "The entry is applied, or it conflicted and stays", body = UnstashResult),
        (status = 400, description = "The human name is not valid; the stash is empty (`reason` `stash_empty`); an unstash conflict waits (`reason` `stash_conflicted`); files still hold the markers of an earlier unstash (`reason` `stash_markers`); the folder holds a file fold leaves out, such as an ignored one, where the unstash writes (`reason` `unstash_path_occupied`, the files in `paths`); files changed while fold read them (`reason` `changed_during_unstash`); the branch or HEAD shows a change fold did not make (`reason` `head_moved`); or the human's Git commits wait (`reason` `git_commits_wait`)", body = ErrorEnvelope),
        (status = 401, description = "`human_name_required`: the request names no human", body = ErrorEnvelope),
        (status = 404, description = "Not on the socket, or the slug is not registered", body = ErrorEnvelope),
        (status = 409, description = "The config or sync map is invalid", body = ErrorEnvelope),
        (status = 502, description = "A Git command failed", body = ErrorEnvelope),
        (status = 503, description = "The project failed to open, or git is not on PATH", body = ErrorEnvelope),
        (status = 500, description = "Internal error", body = ErrorEnvelope),
    )
)]
pub async fn unstash(
    _socket: SocketOnly,
    human: Human,
    Project(handle): Project,
) -> Result<Json<UnstashResult>, ApiError> {
    let outcome = projects::unstash(&handle, &human.actor(), &Git::default()).await?;
    Ok(Json(outcome.into()))
}

/// One entry of the stash.
#[derive(Debug, Serialize, ToSchema)]
pub struct StashEntryView {
    /// Its name on the stack: `stash@{0}` is the newest.
    #[schema(example = "stash@{0}")]
    pub stash: String,
    /// The entry's number, which stays the same while its place on the stack moves and is never reused; a drop names it.
    #[schema(example = 7)]
    pub number: i64,
    /// UTC milliseconds of the stash.
    #[schema(value_type = i64)]
    pub created_at: Timestamp,
    /// The main revision the project folder held then.
    #[schema(example = "r8")]
    pub base: String,
    /// Who stashed, such as `human:ana`.
    pub actor: String,
    /// The paths of the entry, in path order.
    pub files: Vec<String>,
    /// The paths whose unstash conflict waits in the folder; empty otherwise.
    pub conflicted: Vec<String>,
}

#[derive(Debug, Serialize, ToSchema)]
pub struct StashList {
    /// Newest first.
    pub entries: Vec<StashEntryView>,
}

/// The stash of the project folder, newest entry first, as `fld stash list` and the web app show it: names and counts, never content.
#[utoipa::path(
    get,
    path = "/api/v1/projects/{slug}/stash",
    operation_id = "list_project_stash",
    params(("slug" = String, Path, description = "The project slug")),
    responses(
        (status = 200, description = "The entries", body = StashList),
        (status = 404, description = "The slug is not registered", body = ErrorEnvelope),
        (status = 503, description = "The project failed to open", body = ErrorEnvelope),
        (status = 500, description = "Internal error", body = ErrorEnvelope),
    )
)]
pub async fn list_stash(Project(handle): Project) -> Result<Json<StashList>, ApiError> {
    let entries = projects::stash_list(&handle).await?;
    Ok(Json(StashList {
        entries: entries.into_iter().map(StashEntryView::from).collect(),
    }))
}

impl From<StashEntry> for StashEntryView {
    fn from(entry: StashEntry) -> Self {
        Self {
            stash: format!("stash@{{{}}}", entry.position),
            number: entry.number,
            created_at: entry.created_at,
            base: entry.base.to_string(),
            actor: entry.actor,
            files: entry.files,
            conflicted: entry.conflicted,
        }
    }
}

#[derive(Debug, Serialize, ToSchema)]
pub struct StashDropResult {
    /// The dropped entries, newest first, each named by its place on the stack before the drop; empty when `fld stash clear` found the stash empty.
    pub dropped: Vec<StashEntryView>,
    /// The entries left on the stack.
    pub entries: usize,
}

/// What the human saw of the entry that `fld stash drop` drops.
#[derive(Debug, Deserialize, IntoParams)]
#[into_params(parameter_in = Query)]
pub struct DropStashQuery {
    /// The `number` of the entry the human saw at this place; another entry there now refuses the drop with `stash_changed`.
    pub number: i64,
}

/// What the human saw of the stack that `fld stash clear` drops.
#[derive(Debug, Deserialize, IntoParams)]
#[into_params(parameter_in = Query)]
pub struct ClearStashQuery {
    /// How many entries the human saw.
    pub entries: usize,
    /// The `number` of the newest entry the human saw, `stash@{0}`; left out for an empty stash.
    pub newest: Option<i64>,
}

const DROP_REFUSALS: &str = "The human name is not valid; the query is missing or not valid; the place is not a number (`reason` `invalid_entry`); the stack is no longer the one the human saw, so nothing is dropped (`reason` `stash_changed`, the stack's length in `entries`); the stash is empty (`reason` `stash_empty`); no entry has that place (`reason` `stash_entry_missing`, the stack's length in `entries`); the entry's unstash conflict waits in the folder (`reason` `stash_conflicted`, the files in `paths`); or, while an unstash that stopped part-way is finished first, the branch or HEAD shows a change fold did not make (`reason` `head_moved`) or the human's Git commits wait (`reason` `git_commits_wait`)";

/// Drops one entry of the stash, as `fld stash drop` asks: its changes leave the stack for good, its objects stay until `fld gc`, and no file of the project folder changes. Only a named human drops, over the socket or signed in to the web app. The query names the entry the human saw at that place, so a stack that changed meanwhile drops nothing. An entry whose unstash conflict waits in the folder is refused.
#[utoipa::path(
    delete,
    path = "/api/v1/projects/{slug}/stash/{entry}",
    operation_id = "drop_project_stash_entry",
    params(
        ("slug" = String, Path, description = "The project slug"),
        ("entry" = String, Path, description = "The entry's place on the stack: `0` is `stash@{0}`, the newest"),
        DropStashQuery,
    ),
    responses(
        (status = 200, description = "The entry is dropped", body = StashDropResult),
        (status = 400, description = DROP_REFUSALS, body = ErrorEnvelope),
        (status = 401, description = "`human_name_required`: the request names no human", body = ErrorEnvelope),
        (status = 403, description = "`human_required`: only a human drops entries of the stash", body = ErrorEnvelope),
        (status = 404, description = "The slug is not registered", body = ErrorEnvelope),
        (status = 409, description = "The config is invalid", body = ErrorEnvelope),
        (status = 503, description = "The project failed to open", body = ErrorEnvelope),
        (status = 500, description = "Internal error", body = ErrorEnvelope),
    )
)]
pub async fn drop_stash_entry(
    human: Human,
    Project(handle): Project,
    Path((_slug, entry)): Path<(String, String)>,
    ApiQuery(query): ApiQuery<DropStashQuery>,
) -> Result<Json<StashDropResult>, ApiError> {
    let position = entry
        .strip_prefix("stash@{")
        .and_then(|rest| rest.strip_suffix('}'))
        .unwrap_or(&entry)
        .parse::<usize>()
        .map_err(|_| {
            fold_core::FoldError::new(
                fold_core::codes::INVALID_REQUEST,
                "the entry must be its place on the stack, such as 0 for stash@{0}",
            )
            .with_hint("`fld stash list` names each entry")
            .with_details([("reason", serde_json::json!("invalid_entry"))])
        })?;
    drop_entries(
        &handle,
        &human,
        StashDrop::One {
            position,
            number: query.number,
        },
    )
    .await
}

/// Drops every entry of the stash, as `fld stash clear` asks: their changes leave the stack for good, their objects stay until `fld gc`, and no file of the project folder changes. Only a named human clears, over the socket or signed in to the web app. The query names the stack the human saw, its length and its newest entry, so a stack that changed meanwhile drops nothing. A stash whose newest entry's unstash conflict waits in the folder is refused as a whole.
#[utoipa::path(
    delete,
    path = "/api/v1/projects/{slug}/stash",
    operation_id = "clear_project_stash",
    params(("slug" = String, Path, description = "The project slug"), ClearStashQuery),
    responses(
        (status = 200, description = "Every entry is dropped, or the stash was empty", body = StashDropResult),
        (status = 400, description = DROP_REFUSALS, body = ErrorEnvelope),
        (status = 401, description = "`human_name_required`: the request names no human", body = ErrorEnvelope),
        (status = 403, description = "`human_required`: only a human drops entries of the stash", body = ErrorEnvelope),
        (status = 404, description = "The slug is not registered", body = ErrorEnvelope),
        (status = 409, description = "The config is invalid", body = ErrorEnvelope),
        (status = 503, description = "The project failed to open", body = ErrorEnvelope),
        (status = 500, description = "Internal error", body = ErrorEnvelope),
    )
)]
pub async fn clear_stash(
    human: Human,
    Project(handle): Project,
    ApiQuery(query): ApiQuery<ClearStashQuery>,
) -> Result<Json<StashDropResult>, ApiError> {
    drop_entries(
        &handle,
        &human,
        StashDrop::All {
            entries: query.entries,
            newest: query.newest,
        },
    )
    .await
}

async fn drop_entries(
    handle: &std::sync::Arc<crate::projects::ProjectHandle>,
    human: &Human,
    target: StashDrop,
) -> Result<Json<StashDropResult>, ApiError> {
    let done =
        projects::drop_stash_entries(handle, &human.actor(), &Git::default(), target).await?;
    Ok(Json(StashDropResult {
        dropped: done.dropped.into_iter().map(StashEntryView::from).collect(),
        entries: done.entries,
    }))
}

#[derive(Debug, Serialize, ToSchema)]
pub struct DroppedChangeView {
    /// The human's Git commit; null for a change `fld record` read from the project folder.
    #[schema(required = true)]
    pub commit: Option<String>,
    /// The paths that conflicted with main, in path order.
    pub conflicted: Vec<String>,
    /// The main workspace that holds its merge; null when the main agent had opened none.
    #[schema(required = true, example = "ws-9")]
    pub workspace: Option<String>,
    /// Whether fold abandoned that workspace, as a reset does; after a restore the main agent abandons it.
    pub workspace_abandoned: bool,
}

#[derive(Debug, Serialize, ToSchema)]
pub struct ResetResult {
    /// The main revision the project folder holds now, apart from the changes that no revision records.
    #[schema(example = "r8")]
    pub revision: String,
    /// False while something still keeps the folder on an older revision than main's head, such as unrecorded changes that a restore left on a path main changed.
    pub at_head: bool,
    /// The paths that went back to fold's entries, in path order.
    pub files: Vec<String>,
    /// Whether the discarded changes are the newest stash entry, `stash@{0}`, which `fld unstash` brings back.
    pub stashed: bool,
    /// The entries on the stack now.
    pub entries: usize,
    /// The named paths of a restore where the folder held no change.
    pub unchanged: Vec<String>,
    /// The conflicted paths of the stash entry whose unstash conflict waited in the folder, which the reset dropped; the safety entry holds those files with their markers.
    pub dropped_unstash: Vec<String>,
    /// The conflicted human change that waited for the main agent, which the command withdrew; null when none waited or a restore left changes of it.
    #[schema(required = true)]
    pub dropped_change: Option<DroppedChangeView>,
    /// New files the read left out, which stay in the folder.
    pub skipped: Vec<RecordSkipped>,
    /// The unstash that a stop had left part-way, which this command finished first; null when none was finished.
    #[schema(required = true)]
    pub unstash: Option<UnstashResult>,
}

impl From<ResetOutcome> for ResetResult {
    fn from(outcome: ResetOutcome) -> Self {
        Self {
            revision: outcome.revision.to_string(),
            at_head: outcome.at_head,
            files: outcome.files,
            stashed: outcome.stashed,
            entries: outcome.entries,
            unchanged: outcome.unchanged,
            dropped_unstash: outcome.dropped_unstash,
            dropped_change: outcome.dropped_change.map(|change| DroppedChangeView {
                commit: change.commit,
                conflicted: change.conflicted,
                workspace: change.workspace.map(|workspace| workspace.to_string()),
                workspace_abandoned: change.workspace_abandoned,
            }),
            skipped: outcome
                .skipped
                .into_iter()
                .map(|skipped| RecordSkipped {
                    path: skipped.path.to_string(),
                    reason: skipped.reason.as_str().to_owned(),
                })
                .collect(),
            unstash: outcome.unstash.map(UnstashResult::from),
        }
    }
}

const RESET_REFUSALS: &str = "The human name is not valid; the branch or HEAD shows a change fold did not make (`reason` `head_moved`); the human's Git commits wait for the main agent (`reason` `git_commits_wait`); a file fold tracks is too large or unreadable to stash (`reason` `skipped_tracked`, the files in `paths`); or files changed while fold put them back (`reason` `changed_during_stash`)";

/// Puts the whole project folder back to the files fold last wrote there, as `fld reset` asks, so it follows main: the changes that no revision records are first stashed as `stash@{0}`, which `fld unstash` brings back, then their paths go back. The conflicted human change that waits for the main agent is dropped with `human_change.withdrawn`, and the main workspace its merge made is abandoned in the same transaction. A stash entry whose unstash conflict waits in the folder is dropped with `stash.discarded`; the safety entry holds the files with their markers. A reset never moves Git. Only a named human resets, over the socket or signed in to the web app.
#[utoipa::path(
    post,
    path = "/api/v1/projects/{slug}/folder/reset",
    operation_id = "reset_project_folder",
    params(("slug" = String, Path, description = "The project slug")),
    responses(
        (status = 200, description = "The folder is back on fold's files, or held nothing to put back", body = ResetResult),
        (status = 400, description = RESET_REFUSALS, body = ErrorEnvelope),
        (status = 401, description = "`human_name_required`: the request names no human", body = ErrorEnvelope),
        (status = 403, description = "`human_required`: only a human resets the project folder", body = ErrorEnvelope),
        (status = 404, description = "The slug is not registered", body = ErrorEnvelope),
        (status = 409, description = "The config or sync map is invalid", body = ErrorEnvelope),
        (status = 502, description = "A Git command failed", body = ErrorEnvelope),
        (status = 503, description = "The project failed to open, git is not on PATH, or the objects of the safety entry could not be stored", body = ErrorEnvelope),
        (status = 500, description = "Internal error", body = ErrorEnvelope),
    )
)]
pub async fn reset_folder(
    human: Human,
    Project(handle): Project,
) -> Result<Json<ResetResult>, ApiError> {
    let outcome =
        projects::reset(&handle, &human.actor(), &Git::default(), ResetScope::Folder).await?;
    Ok(Json(outcome.into()))
}

/// What a project reset did.
#[derive(Debug, Serialize, ToSchema)]
pub struct ProjectResetResult {
    /// The backup folder relative to the project folder, such as `.fold/backup-2026-12-03T09-30-00Z`: the old database, objects, workspaces and checks, never deleted.
    #[schema(example = ".fold/backup-2026-12-03T09-30-00Z")]
    pub backup: String,
    /// The entries of `.fold/` that moved into the backup, in name order.
    #[schema(example = json!(["checks", "fold.db", "objects", "ws"]))]
    pub moved: Vec<String>,
    /// The entries of `.fold/` that stayed: `config.toml` with the remotes and the account, `exclude`, `shared`, `shared-excludes`, `roles`, lock files and earlier backups.
    #[schema(example = json!(["config.toml", "exclude", "shared"]))]
    pub kept: Vec<String>,
    /// The newest revision of the new project, which the folder holds.
    #[schema(example = "r1")]
    pub revision: String,
    /// Whether Git sync is on in the new project, as it was in the old one.
    pub git_sync: bool,
}

impl From<ProjectReset> for ProjectResetResult {
    fn from(reset: ProjectReset) -> Self {
        Self {
            backup: reset.backup,
            moved: reset.moved,
            kept: reset.kept,
            revision: reset.revision.to_string(),
            git_sync: reset.git_sync,
        }
    }
}

/// Starts the project again with its setup, as `fld init --reset` asks: the daemon stops the project's workers and closes it, moves the old `.fold/` data (database, objects, workspaces, checks, sessions and worker folders) into a new dated backup folder inside `.fold/`, and makes a new project from the folder, which must hold main. `.fold/config.toml` with the remotes and the account, the exclude patterns, the shared paths and the role prompts stay, and so do the slug, the name and the project's humans. The backup is never deleted. A stop part-way is undone when the project opens again, so the old project or the new one is whole. Only a named human resets, over the socket.
#[utoipa::path(
    post,
    path = "/api/v1/projects/{slug}/reset",
    operation_id = "reset_project",
    params(("slug" = String, Path, description = "The project slug")),
    responses(
        (status = 200, description = "The new project is open; the old data is in the backup", body = ProjectResetResult),
        (status = 400, description = "`invalid_request`: Git sync is on but the folder is no Git repository (`reason` `no_repository`), or a refusal of `fld init --with-git` for its repository", body = ErrorEnvelope),
        (status = 401, description = "`human_name_required`: the request names no human", body = ErrorEnvelope),
        (status = 403, description = "`human_required`: only a human resets the project", body = ErrorEnvelope),
        (status = 404, description = "Not on the socket, or the slug is not registered", body = ErrorEnvelope),
        (status = 409, description = "`integration_running`: an integration or a direct change runs or waits; `unrecorded_changes`: the folder holds changes main does not record (`reason` `folder_changes` or `uncommitted_changes`), the stash holds entries (`reason` `stash_entries`), or, without Git sync, main tracks a file that an ignore rule matches (`reason` `ignored_tracked`) or that the read skips (`reason` `skipped_tracked`)", body = ErrorEnvelope),
        (status = 502, description = "A Git command failed", body = ErrorEnvelope),
        (status = 503, description = "The project failed to open, its reset or an init of its folder runs (`reason` `resetting`), or git is not on PATH", body = ErrorEnvelope),
        (status = 500, description = "Internal error, or the data could not be moved (`workspace_io`); the moves are undone", body = ErrorEnvelope),
    )
)]
pub async fn reset_project(
    _socket: SocketOnly,
    human: Human,
    State(state): State<AppState>,
    Path(slug): Path<String>,
) -> Result<Json<ProjectResetResult>, ApiError> {
    let reset = projects::reset_project(&state, &human.actor(), &slug, &Git::default()).await?;
    Ok(Json(reset.into()))
}

#[derive(Debug, Deserialize, ToSchema)]
#[serde(deny_unknown_fields)]
pub struct RestoreRequest {
    /// The files or directories to put back, relative to the project folder, such as `src/app.rs`.
    pub paths: Vec<String>,
}

/// Puts the named files and directories of the project folder back to the files fold last wrote there, as `fld restore` asks: their changes that no revision records are first stashed as `stash@{0}`, which `fld unstash` brings back. The conflicted human change that waits for the main agent is withdrawn with `human_change.withdrawn` only when the named paths held every unrecorded change; the main workspace that holds its merge stays open, and the main agent's notice asks it to abandon the workspace. Only a named human restores, over the socket or signed in to the web app.
#[utoipa::path(
    post,
    path = "/api/v1/projects/{slug}/folder/restore",
    operation_id = "restore_project_folder_paths",
    params(("slug" = String, Path, description = "The project slug")),
    request_body = RestoreRequest,
    responses(
        (status = 200, description = "The paths are back on fold's files, or held nothing to put back", body = ResetResult),
        (status = 400, description = "No path is named (`reason` `no_paths`); a path is not inside the project folder (`reason` `invalid_path`); an unstash conflict waits in the folder (`reason` `stash_conflicted`, the files in `paths`); or a refusal of `fld reset`", body = ErrorEnvelope),
        (status = 401, description = "`human_name_required`: the request names no human", body = ErrorEnvelope),
        (status = 403, description = "`human_required`: only a human resets the project folder", body = ErrorEnvelope),
        (status = 404, description = "The slug is not registered", body = ErrorEnvelope),
        (status = 409, description = "The config or sync map is invalid", body = ErrorEnvelope),
        (status = 502, description = "A Git command failed", body = ErrorEnvelope),
        (status = 503, description = "The project failed to open, git is not on PATH, or the objects of the safety entry could not be stored", body = ErrorEnvelope),
        (status = 500, description = "Internal error", body = ErrorEnvelope),
    )
)]
pub async fn restore_folder_paths(
    human: Human,
    Project(handle): Project,
    ApiJson(body): ApiJson<RestoreRequest>,
) -> Result<Json<ResetResult>, ApiError> {
    let outcome = projects::reset(
        &handle,
        &human.actor(),
        &Git::default(),
        ResetScope::Paths(body.paths),
    )
    .await?;
    Ok(Json(outcome.into()))
}

/// How a path of the project folder differs from what fold knows it holds. `modified` covers other content and a changed executable bit; `type_changed` is a symlink where a file was, or a file where a symlink was.
#[derive(Debug, Clone, Copy, Serialize, ToSchema)]
#[serde(rename_all = "snake_case")]
pub enum FolderChangeKind {
    Added,
    Modified,
    Deleted,
    TypeChanged,
}

/// What a path holds: the folder's entry, or the record's for a deleted path.
#[derive(Debug, Clone, Copy, Serialize, ToSchema)]
#[serde(rename_all = "snake_case")]
pub enum FolderEntryKind {
    File,
    Executable,
    Symlink,
}

/// One path that `fld record` would record now.
#[derive(Debug, Serialize, ToSchema)]
pub struct FolderChangeView {
    pub path: String,
    pub kind: FolderChangeKind,
    pub entry: FolderEntryKind,
    /// Main changed the path too since the folder's revision, so the change holds the folder where it is until it is recorded or taken back.
    pub held: bool,
    /// The agents whose supervised workers' tool calls ran when the path changed, in name order: fold does not offer the change as the human's until it is recorded, restored or ignored. Empty for a change of the human's.
    #[schema(example = json!(["reviewer-35"]))]
    pub agents: Vec<String>,
}

/// What keeps the project folder from following main, or the human's changes off main. `head_moved`: the Git branch or HEAD shows a change fold did not make. `commits_waiting`: the Git branch holds commits of the human's that fold has not recorded yet. `unstash_open`: an unstash stopped part-way and waits to be finished. `unstash_conflicted`: the conflict markers of `fld unstash` wait in the files. `human_change`: a change of the human's conflicts with main and waits for the main agent. `folder_held`: paths main changed hold changes of the human's that no revision records.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, ToSchema)]
#[serde(rename_all = "snake_case")]
pub enum FolderBlockerKind {
    HeadMoved,
    CommitsWaiting,
    UnstashOpen,
    UnstashConflicted,
    HumanChange,
    FolderHeld,
}

impl From<fold_core::folder::BlockerKind> for FolderBlockerKind {
    fn from(kind: fold_core::folder::BlockerKind) -> Self {
        use fold_core::folder::BlockerKind;
        match kind {
            BlockerKind::HeadMoved => Self::HeadMoved,
            BlockerKind::CommitsWaiting => Self::CommitsWaiting,
            BlockerKind::UnstashOpen => Self::UnstashOpen,
            BlockerKind::UnstashConflicted => Self::UnstashConflicted,
            BlockerKind::HumanChange => Self::HumanChange,
            BlockerKind::FolderHeld => Self::FolderHeld,
        }
    }
}

#[derive(Debug, Serialize, ToSchema)]
pub struct FolderBlockerView {
    pub kind: FolderBlockerKind,
    /// The paths it is about, in path order; empty for the Git branch.
    pub paths: Vec<String>,
    /// The step that ends it.
    #[schema(example = "run `fld record`, or take the changes back")]
    pub next: String,
}

/// `stashed`: the entry waits on the stack. `conflicted`: its unstash wrote conflict markers that wait in the folder. `unstashing`: its unstash stopped part-way and waits to be finished.
#[derive(Debug, Clone, Copy, Serialize, ToSchema)]
#[serde(rename_all = "snake_case")]
pub enum FolderStashState {
    Stashed,
    Conflicted,
    Unstashing,
}

#[derive(Debug, Serialize, ToSchema)]
pub struct FolderStashView {
    #[schema(example = "stash@{0}")]
    pub stash: String,
    pub state: FolderStashState,
    /// UTC milliseconds of the stash.
    #[schema(value_type = i64)]
    pub created_at: Timestamp,
    /// The main revision the project folder held then.
    #[schema(example = "r8")]
    pub base: String,
    /// Who stashed, such as `human:ana`.
    pub actor: String,
    /// How many paths the entry changes.
    pub files: usize,
    /// `fld unstash` applies this entry, or finishes its unstash, when it runs next.
    pub next: bool,
}

/// A file of the project folder that fold leaves out.
#[derive(Debug, Serialize, ToSchema)]
pub struct FolderSkippedView {
    pub path: String,
    /// Why it is left out, such as `too_large`.
    pub reason: String,
    /// Main tracks the path, so it keeps the version it recorded; `fld untrack` removes it from main.
    pub tracked: bool,
}

/// The project folder against main, as `fld status` shows it.
#[derive(Debug, Serialize, ToSchema)]
pub struct FolderStatusView {
    /// Main's head.
    #[schema(example = "r12")]
    pub head: String,
    /// The main revision the project folder holds, apart from the changes no revision records.
    #[schema(example = "r12")]
    pub folder: String,
    /// The folder holds main's head.
    pub at_main: bool,
    /// While the folder holds an older revision, the first blocker that keeps it there; null when it holds main's head, or when nothing blocks it and fold brings it to main on its next follow.
    #[schema(required = true)]
    pub behind_because: Option<FolderBlockerKind>,
    /// The Git branch fold syncs main with; null while Git sync is off.
    #[schema(required = true, example = "main")]
    pub branch: Option<String>,
    /// What `fld record` would record now, in path order.
    pub changes: Vec<FolderChangeView>,
    /// The files fold leaves out, as `fld record` leaves them out.
    pub skipped: Vec<FolderSkippedView>,
    /// The files main tracks that an ignore rule matches, in path order. They stay tracked, so `fld record` records their changes, until `fld untrack` removes them from main.
    pub ignored_tracked: Vec<String>,
    /// The first decides first.
    pub blockers: Vec<FolderBlockerView>,
    /// Newest first.
    pub stash: Vec<FolderStashView>,
    /// The ignored paths every workspace links to, read-only, in path order.
    pub shared: Vec<String>,
    /// The first ignored files and folders of the folder that no workspace holds or links to, in path order; a folder ends with `/`.
    pub unseen: Vec<String>,
    /// How many ignored paths no worker sees, `unseen` and the rest.
    pub unseen_count: usize,
}

impl From<projects::FolderStatus> for FolderStatusView {
    fn from(status: projects::FolderStatus) -> Self {
        use fold_core::folder::{FolderPlace, UnrecordedKind};
        use fold_core::tree::EntryKind;
        let behind_because = match status.place {
            FolderPlace::AtMain => None,
            FolderPlace::Behind { why } => why.map(FolderBlockerKind::from),
        };
        Self {
            head: status.head.to_string(),
            folder: status.folder.to_string(),
            at_main: status.place == FolderPlace::AtMain,
            behind_because,
            branch: status.branch,
            changes: status
                .changes
                .into_iter()
                .map(|change| FolderChangeView {
                    path: change.path,
                    kind: match change.kind {
                        UnrecordedKind::Added => FolderChangeKind::Added,
                        UnrecordedKind::Modified => FolderChangeKind::Modified,
                        UnrecordedKind::Deleted => FolderChangeKind::Deleted,
                        UnrecordedKind::TypeChanged => FolderChangeKind::TypeChanged,
                    },
                    entry: match change.entry {
                        EntryKind::Executable => FolderEntryKind::Executable,
                        EntryKind::Symlink => FolderEntryKind::Symlink,
                        EntryKind::File | EntryKind::Directory => FolderEntryKind::File,
                    },
                    held: change.held,
                    agents: change.agents.iter().map(ToString::to_string).collect(),
                })
                .collect(),
            skipped: status
                .skipped
                .into_iter()
                .map(|left| FolderSkippedView {
                    path: left.skipped.path.to_string(),
                    reason: left.skipped.reason.as_str().to_owned(),
                    tracked: left.tracked,
                })
                .collect(),
            ignored_tracked: status.ignored_tracked,
            blockers: status
                .blockers
                .iter()
                .map(|blocker| FolderBlockerView {
                    kind: blocker.kind().into(),
                    paths: blocker.paths().to_vec(),
                    next: blocker.next(),
                })
                .collect(),
            stash: status
                .stash
                .into_iter()
                .map(|entry| FolderStashView {
                    stash: format!("stash@{{{}}}", entry.position),
                    state: match entry.state {
                        projects::StashEntryState::Stashed => FolderStashState::Stashed,
                        projects::StashEntryState::Conflicted => FolderStashState::Conflicted,
                        projects::StashEntryState::Unstashing => FolderStashState::Unstashing,
                    },
                    created_at: entry.created_at,
                    base: entry.base.to_string(),
                    actor: entry.actor,
                    files: entry.files,
                    next: entry.next,
                })
                .collect(),
            shared: status.shared,
            unseen: status.unseen,
            unseen_count: status.unseen_count,
        }
    }
}

/// The project folder against main, as `fld status` shows it: main's head and the revision the folder holds, what `fld record` would record now with the paths main changed too, what keeps the folder where it is with the step that ends each, and the stash. A read: it records nothing, does not follow main and changes no stash entry. Socket only.
#[utoipa::path(
    get,
    path = "/api/v1/projects/{slug}/folder",
    operation_id = "show_project_folder",
    params(("slug" = String, Path, description = "The project slug")),
    responses(
        (status = 200, description = "The folder's state", body = FolderStatusView),
        (status = 404, description = "Not on the socket, or the slug is not registered", body = ErrorEnvelope),
        (status = 503, description = "The project failed to open", body = ErrorEnvelope),
        (status = 500, description = "Internal error", body = ErrorEnvelope),
    )
)]
pub async fn show_folder(
    _socket: SocketOnly,
    Project(handle): Project,
) -> Result<Json<FolderStatusView>, ApiError> {
    Ok(Json(
        projects::folder_status(&handle, &Git::default())
            .await?
            .into(),
    ))
}

/// The Git identity for the project's own Git config, as `fld init --with-git` settled it; a value left out is not written.
#[derive(Debug, Default, Deserialize, ToSchema)]
pub struct EnableGit {
    /// `user.name` for the repository's own config; no control character, `<` or `>`.
    #[schema(required = false, example = "Ana Lima")]
    pub git_name: Option<String>,
    /// `user.email` for the repository's own config; no control character, `<` or `>`.
    #[schema(required = false, example = "ana@example.com")]
    pub git_email: Option<String>,
}

/// What turning Git on did.
#[derive(Debug, Serialize, ToSchema)]
pub struct GitEnabledView {
    /// Main's head.
    #[schema(example = "r4")]
    pub revision: String,
    /// The revision that records the `.gitignore` fold wrote or changed; null when it changed none.
    #[schema(required = true, example = "r4")]
    pub gitignore: Option<String>,
    /// The commit the Git branch points to; null while main holds only the empty genesis.
    #[schema(required = true)]
    pub commit: Option<String>,
    /// The configured remotes, by name.
    pub remotes: Vec<String>,
}

/// Turns Git on in a project whose Git sync is off, as `fld init --with-git` asks in its folder: fold creates `.git` when it is missing, writes the identity into its config, records the `.gitignore` copy rule as the human's revision, turns Git sync on with `git.sync_enabled` and writes the commit of every revision after the empty genesis, with the branch and the index on the newest. Git sync never goes off again. Socket only; the human comes from `x-fold-human`.
#[utoipa::path(
    post,
    path = "/api/v1/projects/{slug}/git",
    operation_id = "enable_project_git",
    params(("slug" = String, Path, description = "The project slug")),
    request_body = EnableGit,
    responses(
        (status = 200, description = "Git sync is on", body = GitEnabledView),
        (status = 400, description = "Git sync is on already (`reason` `git_sync_on`), the folder holds a `.git` with commits of its own (`reason` `git_history`) or a `.git` that is no directory (`reason` `git_dir_elsewhere`), or `git_name` or `git_email` cannot go into an author line", body = ErrorEnvelope),
        (status = 401, description = "`human_name_required`: the request names no human", body = ErrorEnvelope),
        (status = 404, description = "Not on the socket, or the slug is not registered", body = ErrorEnvelope),
        (status = 502, description = "A Git command failed", body = ErrorEnvelope),
        (status = 503, description = "The project failed to open, or git is not on PATH", body = ErrorEnvelope),
        (status = 500, description = "Internal error", body = ErrorEnvelope),
    )
)]
pub async fn enable_git(
    _socket: SocketOnly,
    human: Human,
    Project(handle): Project,
    ApiJson(body): ApiJson<EnableGit>,
) -> Result<Json<GitEnabledView>, ApiError> {
    let identity = projects::GitIdentity {
        name: body.git_name,
        email: body.git_email,
    };
    let enabled = projects::enable_git(&handle, &human.actor(), &Git::default(), identity).await?;
    Ok(Json(GitEnabledView {
        revision: enabled.head.to_string(),
        gitignore: enabled.gitignore.map(|revision| revision.to_string()),
        commit: enabled.commit.map(|commit| commit.to_string()),
        remotes: enabled.remotes,
    }))
}

/// The new name of the project's local Git branch.
#[derive(Debug, Deserialize, ToSchema)]
pub struct RenameGitBranch {
    /// The branch name, as `git check-ref-format --branch` accepts it, such as `dev`.
    #[schema(example = "dev")]
    pub to: String,
}

/// What renaming the project's Git branch did.
#[derive(Debug, Serialize, ToSchema)]
pub struct GitBranchRenamedView {
    /// The `[git] branch` before the call.
    #[schema(example = "main")]
    pub from: String,
    /// The `[git] branch` now, which the project folder has checked out.
    #[schema(example = "dev")]
    pub to: String,
    /// False when the branch had the name already and nothing changed.
    pub changed: bool,
}

/// Renames the local Git branch of the project folder's repository and the `[git] branch` of `.fold/config.toml` together, as `fld git branch <name>` asks, so the next integration commits to the new name. The commits, the working tree, the index, the remotes and the remote branches stay as they are. A call after a rename that stopped between its two steps finishes it. Socket only; the human comes from `x-fold-human`.
#[utoipa::path(
    post,
    path = "/api/v1/projects/{slug}/git/branch",
    operation_id = "rename_git_branch",
    params(("slug" = String, Path, description = "The project slug")),
    request_body = RenameGitBranch,
    responses(
        (status = 200, description = "The branch has the new name, or had it already", body = GitBranchRenamedView),
        (status = 400, description = "The body or the branch name is not valid, or the rename is refused with `invalid_request` and `details.reason`: `git_sync_off`, `legacy_remote` (`[git] remote` names the remote), `branch_exists` (the new branch exists), `head_moved` (the folder is not on the project's branch) or `folder_held` (a Git operation waits half-done, or `fld status` lists a blocker)", body = ErrorEnvelope),
        (status = 401, description = "`human_name_required`: the request names no human", body = ErrorEnvelope),
        (status = 403, description = "`human_required`: only a human renames the branch", body = ErrorEnvelope),
        (status = 404, description = "Not on the socket, or the slug is not registered", body = ErrorEnvelope),
        (status = 409, description = "The config or the sync map is invalid", body = ErrorEnvelope),
        (status = 502, description = "A Git command failed", body = ErrorEnvelope),
        (status = 503, description = "The project failed to open, or git is not on PATH", body = ErrorEnvelope),
        (status = 500, description = "Internal error", body = ErrorEnvelope),
    )
)]
pub async fn rename_git_branch(
    _socket: SocketOnly,
    human: Human,
    Project(handle): Project,
    ApiJson(body): ApiJson<RenameGitBranch>,
) -> Result<Json<GitBranchRenamedView>, ApiError> {
    let renamed =
        projects::rename_branch(&handle, &human.actor(), &Git::default(), &body.to).await?;
    Ok(Json(GitBranchRenamedView {
        from: renamed.from,
        to: renamed.to,
        changed: renamed.changed,
    }))
}
