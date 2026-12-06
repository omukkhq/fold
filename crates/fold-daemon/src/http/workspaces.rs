use axum::Json;
use axum::extract::Path;
use fold_core::tree::EntryKind;
use fold_core::{
    CheckRunId, CheckpointId, FoldError, ProposalId, RevisionId, TaskId, Timestamp, WorkspaceId,
};
use fold_store::workspaces::{WorkspaceKind, WorkspaceState};
use fold_vcs::browse::{DirEntry, FileContent, FlatDirEntry};
use fold_vcs::compare::{ChangeKind, FileChange, Totals};
use fold_vcs::scan::SkipReason;
use fold_vcs::snapshot::{Warning, WarningReason};
use serde::{Deserialize, Serialize};
use utoipa::{IntoParams, ToSchema};
use utoipa_axum::router::OpenApiRouter;
use utoipa_axum::routes;

use super::actor::Human;
use super::error::{ApiError, ApiJson, ApiQuery, ErrorEnvelope};
use super::events::LiveWorkspace;
use super::tasks::{AttentionItem, TaskChangeset, attention};
use super::{Project, SocketOnly};
use crate::daemon::AppState;
use crate::live::{CheckpointSummary, WatchMode};
use crate::services::workspaces::{
    DirectIntegration, ListedRevision, RepositoryGit, RepositoryState, RevisionDetail,
    RevisionOrigin, RevisionPage, RevisionPath, RevisionSummary, SharedFileKind, WaitingWorkspace,
    WorkspaceChanges, WorkspaceEntry, WorkspaceService,
};

pub fn routes() -> OpenApiRouter<AppState> {
    OpenApiRouter::new()
        .routes(routes!(get_repository_state))
        .routes(routes!(list_revisions))
        .routes(routes!(get_revision))
        .routes(routes!(read_revision_tree))
        .routes(routes!(list_revision_paths))
        .routes(routes!(read_revision_file))
        .routes(routes!(list_workspaces))
        .routes(routes!(get_workspace))
        .routes(routes!(get_workspace_changes))
        .routes(routes!(list_waiting_changes))
        .routes(routes!(read_workspace_tree))
        .routes(routes!(list_shared))
        .routes(routes!(share))
        .routes(routes!(unshare))
        .routes(routes!(dismiss_shared_changes))
        .routes(routes!(changed_shared_files))
        .routes(routes!(list_exclude_patterns, add_exclude_patterns))
        .routes(routes!(remove_exclude_patterns))
}

pub(super) fn service(project: &Project) -> WorkspaceService {
    WorkspaceService::for_project(&project.0)
}

fn revision(text: &str) -> Result<RevisionId, ApiError> {
    Ok(text.parse::<RevisionId>().map_err(FoldError::from)?)
}

fn workspace_id(text: &str) -> Result<WorkspaceId, ApiError> {
    Ok(text.parse::<WorkspaceId>().map_err(FoldError::from)?)
}

#[derive(Debug, Serialize, ToSchema)]
pub struct RepositoryView {
    /// The revision `main` names; null only before `r1` exists.
    #[schema(value_type = Option<String>, required = true, example = "r17")]
    pub head: Option<RevisionId>,
    /// The project folder, whose files follow main through fold's checkout of it.
    pub main_path: String,
    /// The main revision the project folder holds, apart from the changes no revision records, such as `r16`: behind `head` while the folder waits on such a change on a path main changed, or on the Git branch. Null before fold first wrote the folder.
    #[schema(value_type = Option<String>, required = true, example = "r16")]
    pub folder: Option<RevisionId>,
    /// The newest 10 revisions, newest first.
    pub recent: Vec<RevisionView>,
    /// The Git branch and remotes while Git sync is on; null while it is off or while `.fold/config.toml` cannot be read. Always sent.
    pub git: Option<RepositoryGitView>,
}

/// Git's names, which differ from fold's: fold's line of integrated revisions is always `main`, while the local branch and each remote branch have their own names.
#[derive(Debug, Serialize, ToSchema)]
pub struct RepositoryGitView {
    /// The `[git] branch` of `.fold/config.toml`: the local branch of the project folder's repository that every integration is committed to and that the folder has checked out. It is the configured name, not a read of `HEAD`.
    #[schema(example = "main")]
    pub branch: String,
    /// The remotes of `.fold/config.toml`, ordered by name.
    pub remotes: Vec<RepositoryRemoteView>,
}

#[derive(Debug, Serialize, ToSchema)]
pub struct RepositoryRemoteView {
    #[schema(example = "origin")]
    pub name: String,
    /// The branch of the remote that main is pushed to and pulled from.
    #[schema(example = "dev")]
    pub branch: String,
    /// Whether fold pushes to this remote after each integration.
    pub push_on_integrate: bool,
}

impl From<RepositoryGit> for RepositoryGitView {
    fn from(git: RepositoryGit) -> Self {
        Self {
            branch: git.branch,
            remotes: git
                .remotes
                .into_iter()
                .map(|remote| RepositoryRemoteView {
                    name: remote.name,
                    branch: remote.branch,
                    push_on_integrate: remote.push_on_integrate,
                })
                .collect(),
        }
    }
}

#[derive(Debug, Clone, Copy, Serialize, ToSchema)]
#[serde(rename_all = "snake_case")]
pub enum RevisionOriginView {
    Initial,
    Proposal,
    Pull,
    /// A direct change of the main agent, which the user approved in the conversation.
    Direct,
    /// A change of the project folder by a human: what fld record read from the folder, or a Git commit the human made there.
    Record,
}

#[derive(Debug, Serialize, ToSchema)]
pub struct RevisionView {
    #[schema(value_type = String, example = "r17")]
    pub id: RevisionId,
    #[schema(value_type = Option<String>, required = true, example = "r16")]
    pub parent: Option<RevisionId>,
    /// UTC milliseconds.
    #[schema(value_type = i64)]
    pub created_at: Timestamp,
    /// The hash of the revision's root tree.
    pub tree: String,
    pub origin: RevisionOriginView,
    #[schema(value_type = Option<String>, required = true, example = "T-12")]
    pub task: Option<TaskId>,
    #[schema(value_type = Option<String>, required = true, example = "P-3")]
    pub proposal: Option<ProposalId>,
    /// The title of the integrated proposal, the first line of a direct change's commit message, or the title of a change of the project folder that has one, such as the one `fld untrack` gives; null for the changes `fld record` reads.
    #[schema(required = true)]
    pub title: Option<String>,
    /// The agent whose proposal was integrated, the human who pulled, or the main agent that made a direct change.
    #[schema(required = true)]
    pub author: Option<String>,
    /// The remote commit a pull brought in.
    #[schema(required = true)]
    pub pull: Option<String>,
    /// The Git commit the revision became in the project folder's repository `.git`; null until it is written, just after the integration.
    #[schema(required = true)]
    pub commit: Option<String>,
    /// The review batch whose approved members integrated together with this proposal, each as its own revision.
    #[schema(value_type = Option<String>, required = true, example = "rb-3")]
    pub batch: Option<fold_core::ReviewBatchId>,
}

impl From<RevisionSummary> for RevisionView {
    fn from(summary: RevisionSummary) -> Self {
        Self {
            id: summary.number,
            parent: summary.parent,
            created_at: summary.created_at,
            tree: summary.tree.to_string(),
            origin: match summary.origin {
                RevisionOrigin::Initial => RevisionOriginView::Initial,
                RevisionOrigin::Proposal => RevisionOriginView::Proposal,
                RevisionOrigin::Pull => RevisionOriginView::Pull,
                RevisionOrigin::Direct => RevisionOriginView::Direct,
                RevisionOrigin::Record => RevisionOriginView::Record,
            },
            task: summary.task,
            proposal: summary.proposal,
            title: summary.title,
            author: summary.author,
            pull: summary.pull,
            commit: summary.commit,
            batch: summary.batch,
        }
    }
}

impl From<RepositoryState> for RepositoryView {
    fn from(state: RepositoryState) -> Self {
        Self {
            head: state.head,
            main_path: state.main_path.to_string_lossy().into_owned(),
            folder: state.folder,
            recent: state.recent.into_iter().map(RevisionView::from).collect(),
            git: state.git.map(RepositoryGitView::from),
        }
    }
}

/// A revision of a page with its commit message and what it changed against its parent.
#[derive(Debug, Serialize, ToSchema)]
pub struct ListedRevisionView {
    #[serde(flatten)]
    pub revision: RevisionView,
    /// The commit message without fold's trailers: an integrated proposal's title and the intent of its version, a direct change's message as the main agent wrote it, or the title of a change of the project folder that has one. Null for a revision whose commit message fold makes from ids alone: the genesis, an import, a pull, a merged Git commit of the project folder and a change `fld record` read without a title.
    #[schema(required = true)]
    pub message: Option<String>,
    /// The files changed against the parent, or every file as added for the first revision, with their line counts; null unless the request asks for them with `totals=true`.
    #[schema(required = true)]
    pub totals: Option<ComparisonTotals>,
}

impl From<ListedRevision> for ListedRevisionView {
    fn from(listed: ListedRevision) -> Self {
        let message = listed.summary.message.clone();
        Self {
            revision: listed.summary.into(),
            message,
            totals: listed.totals.map(ComparisonTotals::from),
        }
    }
}

#[derive(Debug, Serialize, ToSchema)]
pub struct RevisionPageView {
    /// Newest first.
    pub revisions: Vec<ListedRevisionView>,
    /// Pass it as `before` for the next page; null once the page reaches the first revision, which has no parent.
    #[schema(value_type = Option<String>, required = true, example = "r40")]
    pub before: Option<RevisionId>,
}

impl From<RevisionPage> for RevisionPageView {
    fn from(page: RevisionPage) -> Self {
        Self {
            revisions: page
                .revisions
                .into_iter()
                .map(ListedRevisionView::from)
                .collect(),
            before: page.before,
        }
    }
}

#[derive(Debug, Clone, Copy, Serialize, ToSchema)]
#[serde(rename_all = "snake_case")]
pub enum FileChangeKind {
    Added,
    Modified,
    Deleted,
    Renamed,
    ModeChanged,
}

impl From<ChangeKind> for FileChangeKind {
    fn from(kind: ChangeKind) -> Self {
        match kind {
            ChangeKind::Added => Self::Added,
            ChangeKind::Modified => Self::Modified,
            ChangeKind::Deleted => Self::Deleted,
            ChangeKind::Renamed => Self::Renamed,
            ChangeKind::ModeChanged => Self::ModeChanged,
        }
    }
}

/// One changed file of a comparison. A binary file is compared by hash only, so its line counts are 0; a hash is null on the side where the file does not exist.
#[derive(Debug, Serialize, ToSchema)]
pub struct ComparedFile {
    pub path: String,
    /// The path before a rename; null for every other change.
    #[schema(required = true)]
    pub previous_path: Option<String>,
    pub change: FileChangeKind,
    pub binary: bool,
    #[schema(required = true)]
    pub old_hash: Option<String>,
    #[schema(required = true)]
    pub new_hash: Option<String>,
    pub added_lines: u32,
    pub removed_lines: u32,
}

impl From<FileChange> for ComparedFile {
    fn from(file: FileChange) -> Self {
        Self {
            path: file.path.to_string(),
            previous_path: file.old_path.map(|path| path.to_string()),
            change: file.change.into(),
            binary: file.binary,
            old_hash: file.old_hash.map(|hash| hash.to_string()),
            new_hash: file.new_hash.map(|hash| hash.to_string()),
            added_lines: file.added_lines,
            removed_lines: file.removed_lines,
        }
    }
}

#[derive(Debug, Serialize, ToSchema)]
pub struct ComparisonTotals {
    pub files: u32,
    pub added_lines: u32,
    pub removed_lines: u32,
}

impl From<Totals> for ComparisonTotals {
    fn from(totals: Totals) -> Self {
        Self {
            files: totals.files,
            added_lines: totals.added_lines,
            removed_lines: totals.removed_lines,
        }
    }
}

#[derive(Debug, Serialize, ToSchema)]
pub struct RevisionDetailView {
    pub revision: RevisionView,
    /// The commit message without fold's trailers, as a page of the revision list gives it; null when nobody wrote one.
    #[schema(required = true)]
    pub message: Option<String>,
    /// The files changed against the parent, or every file as added for `r1`.
    pub files: Vec<ComparedFile>,
    pub totals: ComparisonTotals,
}

impl From<RevisionDetail> for RevisionDetailView {
    fn from(detail: RevisionDetail) -> Self {
        Self {
            message: detail.summary.message.clone(),
            revision: detail.summary.into(),
            files: detail.files.into_iter().map(ComparedFile::from).collect(),
            totals: detail.totals.into(),
        }
    }
}

#[derive(Debug, Clone, Copy, Serialize, ToSchema)]
#[serde(rename_all = "snake_case")]
pub enum TreeEntryKind {
    Directory,
    File,
    Executable,
    Symlink,
}

impl From<EntryKind> for TreeEntryKind {
    fn from(kind: EntryKind) -> Self {
        match kind {
            EntryKind::Directory => Self::Directory,
            EntryKind::File => Self::File,
            EntryKind::Executable => Self::Executable,
            EntryKind::Symlink => Self::Symlink,
        }
    }
}

#[derive(Debug, Serialize, ToSchema)]
pub struct TreeEntryView {
    pub name: String,
    /// Relative to the revision's root.
    pub path: String,
    pub kind: TreeEntryKind,
    pub hash: String,
    /// Bytes of a file, or of a symlink's target text; null for a directory.
    #[schema(required = true)]
    pub size: Option<u64>,
    /// A symlink's target text, never followed. Absent for any other kind and for a target longer than 1 MiB.
    #[serde(skip_serializing_if = "Option::is_none")]
    #[schema(nullable = false, example = "../shared/config.ts")]
    pub target: Option<String>,
}

#[derive(Debug, Serialize, ToSchema)]
pub struct TreeView {
    /// The directory listed; empty for the root.
    pub path: String,
    /// In name order.
    pub entries: Vec<TreeEntryView>,
}

fn tree_view(path: String, entries: Vec<DirEntry>) -> TreeView {
    let entries = entries
        .into_iter()
        .map(|entry| {
            let name = String::from_utf8_lossy(&entry.name).into_owned();
            TreeEntryView {
                path: if path.is_empty() {
                    name.clone()
                } else {
                    format!("{path}/{name}")
                },
                name,
                kind: entry.kind.into(),
                hash: entry.hash.to_string(),
                size: entry.size,
                target: entry
                    .target
                    .map(|target| String::from_utf8_lossy(&target).into_owned()),
            }
        })
        .collect();
    TreeView { path, entries }
}

/// A file or a symlink of a revision.
#[derive(Debug, Serialize, ToSchema)]
pub struct RevisionPathView {
    /// Relative to the revision's root.
    #[schema(example = "src/lib.rs")]
    pub path: String,
    /// `file`, `executable` or `symlink`; never `directory`.
    pub kind: TreeEntryKind,
}

#[derive(Debug, Serialize, ToSchema)]
pub struct RevisionPathsView {
    /// Every file and symlink of the revision, in the byte order of the whole path, so `a-b` comes before `a/b`.
    pub paths: Vec<RevisionPathView>,
}

impl From<RevisionPath> for RevisionPathView {
    fn from(path: RevisionPath) -> Self {
        Self {
            path: path.path,
            kind: path.kind.into(),
        }
    }
}

/// A live workspace with the recorded work main does not hold yet.
#[derive(Debug, Serialize, ToSchema)]
pub struct WaitingWorkspaceView {
    #[schema(value_type = String, example = "ws-9")]
    pub id: WorkspaceId,
    /// `task` or `main`.
    pub kind: WorkspaceKindView,
    /// `active` or `missing`.
    pub state: WorkspaceStateView,
    /// Null for the main workspace, which belongs to no task.
    #[schema(value_type = Option<String>, required = true, example = "T-12")]
    pub task: Option<TaskId>,
    /// The title of the task; null for the main workspace.
    #[schema(required = true)]
    pub task_title: Option<String>,
    /// The worker that owns the workspace, such as `frontend`.
    #[schema(required = true)]
    pub owner: Option<String>,
    /// The revision the workspace is based on.
    #[schema(value_type = String, example = "r17")]
    pub base: RevisionId,
    /// The newest checkpoint that is not pruned; null before the first one.
    #[schema(required = true)]
    pub checkpoint: Option<CheckpointSummary>,
    /// The recorded changesets, newest first. The newest changeset of the main workspace is the direct change the main agent submits next.
    pub changesets: Vec<TaskChangeset>,
    /// Where the direct integration of the newest changeset stands; null for a task workspace. The state comes from the stored integration check runs and the live mark of a submit that waits for its integration turn or its merge. A conflicting direct merge stores nothing and ends its submit, so it shows as `none`. The live `direct_change.queue_changed` event tells when the mark changed.
    #[schema(required = true)]
    pub direct_integration: Option<DirectIntegrationView>,
}

/// The direct integration state of the main workspace's newest changeset, from its stored integration check runs and the live mark of its submits. A running run wins over the mark, and the mark wins over a run that ended.
#[derive(Debug, Serialize, ToSchema)]
#[serde(tag = "state", rename_all = "snake_case")]
pub enum DirectIntegrationView {
    /// No submit of the changeset is queued, and no integration run of it runs now or failed last: the changeset is not submitted, conflicted, or its newest run passed or stopped.
    None,
    /// A submit of the changeset waits for its integration turn or its merge, and its integration run is not stored yet. The mark lives only in the daemon's memory, so a restart gives `none`.
    Queued,
    /// The integration checks of the changeset run now.
    Running {
        #[schema(value_type = String, example = "cr-5")]
        check_run: CheckRunId,
    },
    /// The newest integration run of the changeset failed its checks.
    Failed {
        reason: DirectIntegrationFailure,
        #[schema(value_type = String, example = "cr-5")]
        check_run: CheckRunId,
    },
}

/// Why the last direct integration of the changeset failed.
#[derive(Debug, Serialize, ToSchema)]
#[serde(rename_all = "snake_case")]
pub enum DirectIntegrationFailure {
    ChecksFailed,
}

impl From<DirectIntegration> for DirectIntegrationView {
    fn from(state: DirectIntegration) -> Self {
        match state {
            DirectIntegration::None => Self::None,
            DirectIntegration::Queued => Self::Queued,
            DirectIntegration::Running { check_run } => Self::Running { check_run },
            DirectIntegration::ChecksFailed { check_run } => Self::Failed {
                reason: DirectIntegrationFailure::ChecksFailed,
                check_run,
            },
        }
    }
}

impl From<WaitingWorkspace> for WaitingWorkspaceView {
    fn from(waiting: WaitingWorkspace) -> Self {
        let workspace = waiting.workspace;
        Self {
            id: workspace.id,
            kind: workspace.kind.into(),
            state: workspace.state.into(),
            task: workspace.task,
            task_title: waiting.task_title.map(|title| title.as_str().to_owned()),
            owner: workspace.worker.map(|worker| worker.as_str().to_owned()),
            base: workspace.base,
            checkpoint: waiting.checkpoint.as_ref().map(CheckpointSummary::from),
            changesets: waiting
                .changesets
                .into_iter()
                .map(|changeset| TaskChangeset {
                    id: changeset.id.to_string(),
                    message: changeset.message,
                    created_at: changeset.created_at.as_millis(),
                })
                .collect(),
            direct_integration: waiting.direct_integration.map(DirectIntegrationView::from),
        }
    }
}

#[derive(Debug, Serialize, ToSchema)]
pub struct WaitingChangesView {
    /// The live main workspace first, then the active and missing task workspaces by id.
    pub workspaces: Vec<WaitingWorkspaceView>,
}

#[derive(Debug, Serialize, ToSchema)]
pub struct WorkspaceTreeEntryView {
    pub name: String,
    /// Relative to the workspace's root.
    pub path: String,
    pub kind: TreeEntryKind,
}

#[derive(Debug, Serialize, ToSchema)]
pub struct WorkspaceTreeView {
    /// The directory listed; empty for the root.
    pub path: String,
    /// In name order.
    pub entries: Vec<WorkspaceTreeEntryView>,
}

fn workspace_tree_view(path: String, entries: Vec<FlatDirEntry>) -> WorkspaceTreeView {
    let entries = entries
        .into_iter()
        .map(|entry| {
            let name = String::from_utf8_lossy(&entry.name).into_owned();
            WorkspaceTreeEntryView {
                path: if path.is_empty() {
                    name.clone()
                } else {
                    format!("{path}/{name}")
                },
                name,
                kind: entry.kind.into(),
            }
        })
        .collect();
    WorkspaceTreeView { path, entries }
}

#[derive(Debug, Serialize, ToSchema)]
pub struct FileContentView {
    pub path: String,
    pub kind: TreeEntryKind,
    /// The blob hash; the repository screen shows it for a binary file.
    pub hash: String,
    pub size: u64,
    pub binary: bool,
    /// The file is larger than 1 MiB, so only its size and hash are given; it is not checked for binary content.
    pub too_large: bool,
    /// The content as UTF-8, or a symlink's target text. Absent for a binary or too-large file.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub text: Option<String>,
}

pub(super) fn file_view(path: String, content: FileContent) -> FileContentView {
    let size = content.size;
    let text = if content.binary || content.too_large {
        None
    } else {
        String::from_utf8(content.bytes).ok()
    };
    FileContentView {
        path,
        kind: content.kind.into(),
        hash: content.hash.to_string(),
        size,
        binary: content.binary,
        too_large: content.too_large,
        text,
    }
}

#[derive(Debug, Clone, Copy, Serialize, ToSchema)]
#[serde(rename_all = "snake_case")]
pub enum WorkspaceKindView {
    Task,
    /// A read-only checkout of a proposal version for its reviewer.
    Review,
    /// The main agent's workspace, which belongs to no task.
    Main,
}

impl From<WorkspaceKind> for WorkspaceKindView {
    fn from(kind: WorkspaceKind) -> Self {
        match kind {
            WorkspaceKind::Task => Self::Task,
            WorkspaceKind::Review => Self::Review,
            WorkspaceKind::Main => Self::Main,
        }
    }
}

#[derive(Debug, Clone, Copy, Serialize, ToSchema)]
#[serde(rename_all = "snake_case")]
pub enum WorkspaceStateView {
    Active,
    /// The directory is gone; the workspace still holds its task in progress.
    Missing,
    Archived,
    Abandoned,
}

impl From<WorkspaceState> for WorkspaceStateView {
    fn from(state: WorkspaceState) -> Self {
        match state {
            WorkspaceState::Active => Self::Active,
            WorkspaceState::Missing => Self::Missing,
            WorkspaceState::Archived => Self::Archived,
            WorkspaceState::Abandoned => Self::Abandoned,
        }
    }
}

/// A workspace with its live state and the attention items of its task.
#[derive(Debug, Serialize, ToSchema)]
pub struct WorkspaceEntryView {
    #[schema(value_type = String, example = "ws-9")]
    pub id: WorkspaceId,
    /// Null for the main workspace, which belongs to no task.
    #[schema(value_type = Option<String>, required = true, example = "T-12")]
    pub task: Option<TaskId>,
    /// The title of the task; null for the main workspace.
    #[schema(required = true)]
    pub task_title: Option<String>,
    /// The worker that owns the workspace, such as `frontend`.
    #[schema(required = true)]
    pub owner: Option<String>,
    pub kind: WorkspaceKindView,
    /// Relative to the project root.
    pub path: String,
    /// The revision the workspace is based on.
    #[schema(value_type = String, example = "r17")]
    pub base: RevisionId,
    pub state: WorkspaceStateView,
    #[schema(value_type = Option<String>, required = true, example = "P-3")]
    pub proposal: Option<ProposalId>,
    /// Changed files as the live state last saved them.
    pub changed_files: u32,
    /// Paths a sync left conflicted.
    pub conflicted: u32,
    /// UTC milliseconds.
    #[schema(value_type = Option<i64>, required = true)]
    pub last_activity_at: Option<Timestamp>,
    /// UTC milliseconds.
    #[schema(value_type = i64)]
    pub created_at: Timestamp,
    /// UTC milliseconds.
    #[schema(value_type = Option<i64>, required = true)]
    pub closed_at: Option<Timestamp>,
    /// The working changes now; null for a missing or closed workspace, for a review checkout, and for an active workspace whose first scan has not run yet after the project opened.
    #[schema(required = true)]
    pub live: Option<LiveWorkspace>,
    /// How the daemon follows the working files; null when `live` is null. A `workspace.watch_degraded` event reports the change to `degraded`, and a `workspace.watch_restored` event the change back to `watching` after an overflow.
    #[schema(required = true)]
    pub watch: Option<WatchModeView>,
    /// Why the task needs a person; empty when nothing does.
    pub attention: Vec<AttentionItem>,
}

impl From<WorkspaceEntry> for WorkspaceEntryView {
    fn from(entry: WorkspaceEntry) -> Self {
        let workspace = entry.workspace;
        Self {
            id: workspace.id,
            task: workspace.task,
            task_title: entry.task_title.map(|title| title.as_str().to_owned()),
            owner: workspace.worker.map(|worker| worker.as_str().to_owned()),
            kind: workspace.kind.into(),
            path: workspace.path,
            base: workspace.base,
            state: workspace.state.into(),
            proposal: workspace.proposal,
            changed_files: workspace.changed_files,
            conflicted: workspace.conflicted,
            last_activity_at: workspace.last_activity_at,
            created_at: workspace.created_at,
            closed_at: workspace.closed_at,
            watch: entry.live.as_ref().map(|live| live.watch.into()),
            live: entry.live.map(|live| live.view.clone()),
            attention: attention(entry.attention),
        }
    }
}

#[derive(Debug, Serialize, ToSchema)]
pub struct WorkspaceListView {
    /// The active and missing task workspaces and the live main workspace, by id.
    pub workspaces: Vec<WorkspaceEntryView>,
}

/// Where the files of a comparison come from.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, ToSchema)]
#[serde(rename_all = "snake_case")]
pub enum ChangeSource {
    /// A side is the working files of a workspace: changes nobody recorded yet, never history.
    Working,
    /// Both sides are recorded states.
    Recorded,
}

#[derive(Debug, Clone, Copy, Serialize, ToSchema)]
#[serde(rename_all = "snake_case")]
pub enum FileWarningReason {
    /// The file kept changing over three reads.
    Unstable,
    /// The file is over the size limit.
    TooLarge,
    /// A socket, FIFO or device.
    Special,
    /// The file could not be read for lack of permission.
    Unreadable,
    /// The file changed between the scan and the moment its content was stored.
    ChangedDuringSnapshot,
}

/// A working file that could not be read. It keeps its base entry, so it never shows as deleted.
#[derive(Debug, Serialize, ToSchema)]
pub struct FileWarning {
    pub path: String,
    pub reason: FileWarningReason,
}

impl From<&Warning> for FileWarning {
    fn from(warning: &Warning) -> Self {
        let reason = match warning.reason {
            WarningReason::Unstable => FileWarningReason::Unstable,
            WarningReason::ChangedDuringSnapshot => FileWarningReason::ChangedDuringSnapshot,
            WarningReason::Skipped(SkipReason::TooLarge) => FileWarningReason::TooLarge,
            WarningReason::Skipped(SkipReason::Special) => FileWarningReason::Special,
            WarningReason::Skipped(SkipReason::Unreadable) => FileWarningReason::Unreadable,
        };
        Self {
            path: warning.path.to_string(),
            reason,
        }
    }
}

#[derive(Debug, Clone, Copy, Serialize, ToSchema)]
#[serde(rename_all = "snake_case")]
pub enum WatchModeView {
    Watching,
    /// The platform refused a watch, so the workspace is scanned on a timer.
    Degraded,
}

impl From<WatchMode> for WatchModeView {
    fn from(mode: WatchMode) -> Self {
        match mode {
            WatchMode::Watching => Self::Watching,
            WatchMode::Degraded => Self::Degraded,
        }
    }
}

/// The entries of one directory of an active task workspace or of the main workspace as its files are now, for suggesting `@ws-N:` paths.
#[utoipa::path(
    get,
    path = "/api/v1/projects/{slug}/workspaces/{id}/tree",
    operation_id = "read_workspace_tree",
    params(
        ("slug" = String, Path, description = "The project slug"),
        ("id" = String, Path, description = "The workspace, such as ws-9"),
        PathQuery,
    ),
    responses(
        (status = 200, description = "The directory's entries", body = WorkspaceTreeView),
        (status = 400, description = "The workspace id or the path is not valid", body = ErrorEnvelope),
        (status = 404, description = "The workspace, the directory or the slug does not exist", body = ErrorEnvelope),
        (status = 409, description = "The workspace is not active", body = ErrorEnvelope),
        (status = 503, description = "The project failed to open", body = ErrorEnvelope),
        (status = 500, description = "Internal error", body = ErrorEnvelope),
    )
)]
pub async fn read_workspace_tree(
    project: Project,
    Path((_slug, id)): Path<(String, String)>,
    ApiQuery(query): ApiQuery<PathQuery>,
) -> Result<Json<WorkspaceTreeView>, ApiError> {
    let path = query.path.unwrap_or_default();
    let entries = service(&project)
        .read_workspace_tree(workspace_id(&id)?, &path)
        .await?;
    Ok(Json(workspace_tree_view(path, entries)))
}

/// The working changes of an active task workspace or of the main workspace, read after a full scan.
#[derive(Debug, Serialize, ToSchema)]
pub struct WorkspaceChangesView {
    /// Always `working`.
    pub source: ChangeSource,
    #[serde(flatten)]
    pub live: LiveWorkspace,
    pub watch: WatchModeView,
    /// Files the scan could not read, by path.
    pub warnings: Vec<FileWarning>,
    /// The checkpoint of a sync or restore that stopped after it began to write files. Its agent finishes it with `sync_workspace` or `restore_checkpoint`; until then `record_changes` refuses.
    #[schema(value_type = Option<String>, required = true, example = "ck-88")]
    pub unfinished_write: Option<CheckpointId>,
}

impl From<WorkspaceChanges> for WorkspaceChangesView {
    fn from(changes: WorkspaceChanges) -> Self {
        let state = &changes.live;
        Self {
            source: ChangeSource::Working,
            live: state.view.clone(),
            watch: state.watch.into(),
            warnings: state.warnings.iter().map(FileWarning::from).collect(),
            unfinished_write: changes.unfinished,
        }
    }
}

#[derive(Debug, Deserialize, IntoParams)]
#[into_params(parameter_in = Query)]
pub struct RevisionListQuery {
    /// At most this many revisions; 50 when absent, at least 1 and at most 1000.
    pub limit: Option<usize>,
    /// Only revisions numbered below this one, such as `r40`.
    pub before: Option<String>,
    /// Give each revision the totals of what it changed against its parent; false when absent. Each total compares two trees, so a page with totals takes longer.
    pub totals: Option<bool>,
}

#[derive(Debug, Deserialize, IntoParams)]
#[into_params(parameter_in = Query)]
pub struct PathQuery {
    /// A path relative to the revision's root, such as `src/lib.rs`; empty or absent for the root.
    pub path: Option<String>,
}

/// The head of main, the main directory and the newest 10 revisions.
#[utoipa::path(
    get,
    path = "/api/v1/projects/{slug}/repository",
    operation_id = "get_repository_state",
    params(("slug" = String, Path, description = "The project slug")),
    responses(
        (status = 200, description = "The repository state", body = RepositoryView),
        (status = 404, description = "The slug is not registered", body = ErrorEnvelope),
        (status = 503, description = "The project failed to open", body = ErrorEnvelope),
        (status = 500, description = "Internal error", body = ErrorEnvelope),
    )
)]
pub async fn get_repository_state(project: Project) -> Result<Json<RepositoryView>, ApiError> {
    Ok(Json(service(&project).get_repository_state().await?.into()))
}

/// Main revisions, newest first, one page at a time.
#[utoipa::path(
    get,
    path = "/api/v1/projects/{slug}/revisions",
    operation_id = "list_revisions",
    params(("slug" = String, Path, description = "The project slug"), RevisionListQuery),
    responses(
        (status = 200, description = "One page of revisions", body = RevisionPageView),
        (status = 400, description = "The query is not valid", body = ErrorEnvelope),
        (status = 404, description = "The slug is not registered", body = ErrorEnvelope),
        (status = 503, description = "The project failed to open", body = ErrorEnvelope),
        (status = 500, description = "Internal error", body = ErrorEnvelope),
    )
)]
pub async fn list_revisions(
    project: Project,
    ApiQuery(query): ApiQuery<RevisionListQuery>,
) -> Result<Json<RevisionPageView>, ApiError> {
    let before = query.before.as_deref().map(revision).transpose()?;
    let page = service(&project)
        .list_revisions(query.limit, before, query.totals.unwrap_or(false))
        .await?;
    Ok(Json(page.into()))
}

/// One revision and the files it changed against its parent, without hunks.
#[utoipa::path(
    get,
    path = "/api/v1/projects/{slug}/revisions/{r}",
    operation_id = "get_revision",
    params(
        ("slug" = String, Path, description = "The project slug"),
        ("r" = String, Path, description = "The revision, such as r17"),
    ),
    responses(
        (status = 200, description = "The revision", body = RevisionDetailView),
        (status = 400, description = "The revision id is not valid", body = ErrorEnvelope),
        (status = 404, description = "The revision or the slug does not exist", body = ErrorEnvelope),
        (status = 503, description = "The project failed to open", body = ErrorEnvelope),
        (status = 500, description = "Internal error", body = ErrorEnvelope),
    )
)]
pub async fn get_revision(
    project: Project,
    Path((_slug, r)): Path<(String, String)>,
) -> Result<Json<RevisionDetailView>, ApiError> {
    let detail = service(&project).get_revision(revision(&r)?).await?;
    Ok(Json(detail.into()))
}

/// The entries of one directory of a revision.
#[utoipa::path(
    get,
    path = "/api/v1/projects/{slug}/revisions/{r}/tree",
    operation_id = "read_revision_tree",
    params(
        ("slug" = String, Path, description = "The project slug"),
        ("r" = String, Path, description = "The revision, such as r17"),
        PathQuery,
    ),
    responses(
        (status = 200, description = "The directory's entries", body = TreeView),
        (status = 400, description = "The revision id or the path is not valid", body = ErrorEnvelope),
        (status = 404, description = "The revision, the directory or the slug does not exist", body = ErrorEnvelope),
        (status = 503, description = "The project failed to open", body = ErrorEnvelope),
        (status = 500, description = "Internal error", body = ErrorEnvelope),
    )
)]
pub async fn read_revision_tree(
    project: Project,
    Path((_slug, r)): Path<(String, String)>,
    ApiQuery(query): ApiQuery<PathQuery>,
) -> Result<Json<TreeView>, ApiError> {
    let path = query.path.unwrap_or_default();
    let entries = service(&project).read_tree(revision(&r)?, &path).await?;
    Ok(Json(tree_view(path, entries)))
}

/// Every file and symlink path of a revision with its kind, for a filter that finds a file without opening each folder.
#[utoipa::path(
    get,
    path = "/api/v1/projects/{slug}/revisions/{r}/paths",
    operation_id = "list_revision_paths",
    params(
        ("slug" = String, Path, description = "The project slug"),
        ("r" = String, Path, description = "The revision, such as r17"),
    ),
    responses(
        (status = 200, description = "The paths of the revision", body = RevisionPathsView),
        (status = 400, description = "The revision id is not valid", body = ErrorEnvelope),
        (status = 404, description = "The revision or the slug does not exist", body = ErrorEnvelope),
        (status = 503, description = "The project failed to open", body = ErrorEnvelope),
        (status = 500, description = "Internal error", body = ErrorEnvelope),
    )
)]
pub async fn list_revision_paths(
    project: Project,
    Path((_slug, r)): Path<(String, String)>,
) -> Result<Json<RevisionPathsView>, ApiError> {
    let paths = service(&project).list_paths(revision(&r)?).await?;
    Ok(Json(RevisionPathsView {
        paths: paths.into_iter().map(RevisionPathView::from).collect(),
    }))
}

/// One file of a revision. A symlink gives its target text and is never followed.
#[utoipa::path(
    get,
    path = "/api/v1/projects/{slug}/revisions/{r}/file",
    operation_id = "read_revision_file",
    params(
        ("slug" = String, Path, description = "The project slug"),
        ("r" = String, Path, description = "The revision, such as r17"),
        PathQuery,
    ),
    responses(
        (status = 200, description = "The file", body = FileContentView),
        (status = 400, description = "The revision id or the path is not valid", body = ErrorEnvelope),
        (status = 404, description = "The revision, the file or the slug does not exist", body = ErrorEnvelope),
        (status = 503, description = "The project failed to open", body = ErrorEnvelope),
        (status = 500, description = "Internal error", body = ErrorEnvelope),
    )
)]
pub async fn read_revision_file(
    project: Project,
    Path((_slug, r)): Path<(String, String)>,
    ApiQuery(query): ApiQuery<PathQuery>,
) -> Result<Json<FileContentView>, ApiError> {
    let path = query.path.unwrap_or_default();
    let content = service(&project).read_file(revision(&r)?, &path).await?;
    Ok(Json(file_view(path, content)))
}

/// The project's active and missing task workspaces and its live main workspace, with their live states and the attention items of their tasks.
#[utoipa::path(
    get,
    path = "/api/v1/projects/{slug}/workspaces",
    operation_id = "list_workspaces",
    params(("slug" = String, Path, description = "The project slug")),
    responses(
        (status = 200, description = "The live task workspaces and the live main workspace", body = WorkspaceListView),
        (status = 404, description = "The slug is not registered", body = ErrorEnvelope),
        (status = 503, description = "The project failed to open", body = ErrorEnvelope),
        (status = 500, description = "Internal error", body = ErrorEnvelope),
    )
)]
pub async fn list_workspaces(project: Project) -> Result<Json<WorkspaceListView>, ApiError> {
    let entries = service(&project).list_workspaces().await?;
    Ok(Json(WorkspaceListView {
        workspaces: entries.into_iter().map(WorkspaceEntryView::from).collect(),
    }))
}

/// One workspace in any state, in the shape of a list entry.
#[utoipa::path(
    get,
    path = "/api/v1/projects/{slug}/workspaces/{id}",
    operation_id = "get_workspace",
    params(
        ("slug" = String, Path, description = "The project slug"),
        ("id" = String, Path, description = "The workspace, such as ws-9"),
    ),
    responses(
        (status = 200, description = "The workspace", body = WorkspaceEntryView),
        (status = 400, description = "The workspace id is not valid", body = ErrorEnvelope),
        (status = 404, description = "The workspace or the slug does not exist", body = ErrorEnvelope),
        (status = 503, description = "The project failed to open", body = ErrorEnvelope),
        (status = 500, description = "Internal error", body = ErrorEnvelope),
    )
)]
pub async fn get_workspace(
    project: Project,
    Path((_slug, id)): Path<(String, String)>,
) -> Result<Json<WorkspaceEntryView>, ApiError> {
    let entry = service(&project)
        .workspace_entry(workspace_id(&id)?)
        .await?;
    Ok(Json(entry.into()))
}

/// The working changes of an active task workspace or of the main workspace after a full scan, compared against its own base revision.
#[utoipa::path(
    get,
    path = "/api/v1/projects/{slug}/workspaces/{id}/changes",
    operation_id = "get_workspace_changes",
    params(
        ("slug" = String, Path, description = "The project slug"),
        ("id" = String, Path, description = "The workspace, such as ws-9"),
    ),
    responses(
        (status = 200, description = "The working changes", body = WorkspaceChangesView),
        (status = 400, description = "The workspace id is not valid", body = ErrorEnvelope),
        (status = 404, description = "The workspace or the slug does not exist", body = ErrorEnvelope),
        (status = 409, description = "The workspace is missing, closed or a review checkout (`workspace_not_active`)", body = ErrorEnvelope),
        (status = 503, description = "The project failed to open", body = ErrorEnvelope),
        (status = 500, description = "A working file could not be read (`workspace_io`), or an internal error", body = ErrorEnvelope),
    )
)]
pub async fn get_workspace_changes(
    project: Project,
    Path((_slug, id)): Path<(String, String)>,
) -> Result<Json<WorkspaceChangesView>, ApiError> {
    let changes = service(&project).changes(workspace_id(&id)?).await?;
    Ok(Json(changes.into()))
}

/// The recorded work that main does not hold yet: the live main workspace with the changeset the main agent submits next, and each active or missing task workspace with its task, worker, newest checkpoint and changesets. The project folder's unrecorded changes come from `GET /folder/diff`, and each workspace's working changes from its live state. For a human, over the socket or over HTTP with the session cookie.
#[utoipa::path(
    get,
    path = "/api/v1/projects/{slug}/waiting-changes",
    operation_id = "list_waiting_changes",
    params(("slug" = String, Path, description = "The project slug")),
    responses(
        (status = 200, description = "The live workspaces with their recorded work", body = WaitingChangesView),
        (status = 401, description = "`human_name_required`: the request names no human", body = ErrorEnvelope),
        (status = 403, description = "`worker_peer_refused`: the request comes from the process tree of a worker that fold started or of a check command that fold runs", body = ErrorEnvelope),
        (status = 404, description = "The slug is not registered", body = ErrorEnvelope),
        (status = 503, description = "The project failed to open", body = ErrorEnvelope),
        (status = 500, description = "Internal error", body = ErrorEnvelope),
    )
)]
pub async fn list_waiting_changes(
    _human: Human,
    project: Project,
) -> Result<Json<WaitingChangesView>, ApiError> {
    let waiting = service(&project).waiting_changes().await?;
    Ok(Json(WaitingChangesView {
        workspaces: waiting
            .into_iter()
            .map(WaitingWorkspaceView::from)
            .collect(),
    }))
}

#[cfg(test)]
mod tests {
    use fold_core::object::{ObjectKind, hash_object};

    use super::*;

    #[test]
    fn a_too_large_file_answers_with_its_size_and_no_text() {
        let content = FileContent {
            kind: EntryKind::File,
            hash: hash_object(ObjectKind::Blob, b"x"),
            size: 5 * 1024 * 1024,
            bytes: Vec::new(),
            binary: false,
            too_large: true,
        };
        let view = file_view("big.txt".into(), content);
        assert!(view.too_large && !view.binary);
        assert_eq!(view.size, 5 * 1024 * 1024);
        assert_eq!(view.text, None);
        let body = serde_json::to_value(&view).unwrap();
        assert!(body.get("text").is_none());
    }
}

/// The ignored files and folders that every workspace links to, read-only, and those no worker sees. Names and counts only.
#[derive(Debug, Serialize, ToSchema)]
pub struct SharedView {
    /// The shared paths, relative to the project folder, in path order; a folder ends with `/`, read without following a link.
    #[schema(example = json!(["design/", "docs/spec.pdf"]))]
    pub shared: Vec<String>,
    /// The first ignored files and folders of the project folder that no workspace holds or links to, in path order; a folder ends with `/`. fold's own data, Git's folder, fold's skills and the local Claude Code settings are left out.
    #[schema(example = json!([".env", "notes/"]))]
    pub unseen: Vec<String>,
    /// How many ignored paths no worker sees, `unseen` and the rest.
    pub unseen_count: usize,
}

/// The shared reference paths and the ignored paths workers cannot see.
#[utoipa::path(
    get,
    path = "/api/v1/projects/{slug}/shared",
    operation_id = "list_shared_paths",
    params(("slug" = String, Path, description = "The project slug")),
    responses(
        (status = 200, description = "The shared paths", body = SharedView),
        (status = 404, description = "The slug is not registered", body = ErrorEnvelope),
        (status = 503, description = "The project failed to open", body = ErrorEnvelope),
        (status = 500, description = "Internal error", body = ErrorEnvelope),
    )
)]
pub async fn list_shared(project: Project) -> Result<Json<SharedView>, ApiError> {
    let state = service(&project).shared_state().await?;
    Ok(Json(SharedView {
        shared: state.shared,
        unseen: state.unseen,
        unseen_count: state.unseen_count,
    }))
}

/// The paths a share or an unshare names.
#[derive(Debug, Deserialize, ToSchema)]
pub struct SharedPathsRequest {
    /// Paths relative to the project folder, such as `design/` or `docs/spec.pdf`; 1 to 50.
    pub paths: Vec<String>,
}

#[derive(Debug, Serialize, ToSchema)]
pub struct SharedAdded {
    /// The paths added to `.fold/shared`, in the order given; a path shared already is left out.
    pub added: Vec<String>,
}

#[derive(Debug, Serialize, ToSchema)]
pub struct SharedRemoved {
    /// The paths taken off `.fold/shared`; a path that was not shared is left out.
    pub removed: Vec<String>,
}

/// Shares ignored files or folders of the project folder with every workspace, read-only, as `fld share` asks: each workspace links to them at its next create or sync. Socket only; the human comes from `x-fold-human`.
#[utoipa::path(
    post,
    path = "/api/v1/projects/{slug}/share",
    operation_id = "share_project_paths",
    params(("slug" = String, Path, description = "The project slug")),
    request_body = SharedPathsRequest,
    responses(
        (status = 200, description = "The paths are shared", body = SharedAdded),
        (status = 400, description = "No path or more than 50 are named, a path is not a relative, normalised path inside the project folder (`invalid_path`), or a path cannot be shared (`reason` `missing`, `link`, `not_ignored` or `overlaps`)", body = ErrorEnvelope),
        (status = 401, description = "`human_name_required`: the request names no human", body = ErrorEnvelope),
        (status = 404, description = "Not on the socket, or the slug is not registered", body = ErrorEnvelope),
        (status = 503, description = "The project failed to open", body = ErrorEnvelope),
        (status = 500, description = "Internal error", body = ErrorEnvelope),
    )
)]
pub async fn share(
    _socket: SocketOnly,
    human: Human,
    project: Project,
    ApiJson(body): ApiJson<SharedPathsRequest>,
) -> Result<Json<SharedAdded>, ApiError> {
    let added = service(&project)
        .share_paths(&human.actor(), body.paths)
        .await?;
    Ok(Json(SharedAdded { added }))
}

/// Takes paths off the shared list, as `fld unshare` asks: each workspace drops its link at its next sync. Socket only; the human comes from `x-fold-human`.
#[utoipa::path(
    post,
    path = "/api/v1/projects/{slug}/unshare",
    operation_id = "unshare_project_paths",
    params(("slug" = String, Path, description = "The project slug")),
    request_body = SharedPathsRequest,
    responses(
        (status = 200, description = "The paths are no longer shared", body = SharedRemoved),
        (status = 400, description = "No path or more than 50 are named, or a path is not a relative, normalised path inside the project folder (`invalid_path`)", body = ErrorEnvelope),
        (status = 401, description = "`human_name_required`: the request names no human", body = ErrorEnvelope),
        (status = 404, description = "Not on the socket, or the slug is not registered", body = ErrorEnvelope),
        (status = 503, description = "The project failed to open", body = ErrorEnvelope),
        (status = 500, description = "Internal error", body = ErrorEnvelope),
    )
)]
pub async fn unshare(
    _socket: SocketOnly,
    human: Human,
    project: Project,
    ApiJson(body): ApiJson<SharedPathsRequest>,
) -> Result<Json<SharedRemoved>, ApiError> {
    let removed = service(&project)
        .unshare_paths(&human.actor(), body.paths)
        .await?;
    Ok(Json(SharedRemoved { removed }))
}

/// The project's local ignore rules in `.fold/exclude`.
#[derive(Debug, Serialize, ToSchema)]
pub struct ExcludeView {
    /// The patterns in file order, each one line of `.gitignore` syntax; fold's own `/.fold/` line, blank lines and comments are left out.
    #[schema(example = json!(["build/", "*.log"]))]
    pub patterns: Vec<String>,
}

/// The patterns an add or a remove names.
#[derive(Debug, Deserialize, ToSchema)]
#[serde(deny_unknown_fields)]
pub struct ExcludePatternsRequest {
    /// 1 to 50 patterns, each one line of `.gitignore` syntax of at most 500 bytes, such as `build/` or `*.log`.
    pub patterns: Vec<String>,
}

#[derive(Debug, Serialize, ToSchema)]
pub struct ExcludeAdded {
    /// The patterns added to `.fold/exclude`, in the order given; a pattern the file lists already is left out.
    pub added: Vec<String>,
}

#[derive(Debug, Serialize, ToSchema)]
pub struct ExcludeRemoved {
    /// The patterns taken out of `.fold/exclude`, in file order; a pattern the file does not list is left out.
    pub removed: Vec<String>,
}

const EXCLUDE_REFUSALS: &str = "`invalid_request`: no pattern or more than 50 are named (`field` `patterns`), a pattern is not one line of `.gitignore` syntax of at most 500 bytes (`index`), or a `!` pattern would bring `.fold` back into Git (`index`)";

/// The patterns of the project's `.fold/exclude`, the local rules of what is never recorded, imported or proposed and that Git leaves out too.
#[utoipa::path(
    get,
    path = "/api/v1/projects/{slug}/exclude",
    operation_id = "list_exclude_patterns",
    params(("slug" = String, Path, description = "The project slug")),
    responses(
        (status = 200, description = "The patterns", body = ExcludeView),
        (status = 404, description = "The slug is not registered", body = ErrorEnvelope),
        (status = 503, description = "The project failed to open", body = ErrorEnvelope),
        (status = 500, description = "Internal error", body = ErrorEnvelope),
    )
)]
pub async fn list_exclude_patterns(project: Project) -> Result<Json<ExcludeView>, ApiError> {
    let patterns = service(&project).exclude_patterns().await?;
    Ok(Json(ExcludeView { patterns }))
}

/// Adds patterns to the project's `.fold/exclude` with the checks of the `add_exclude_patterns` tool: the next scan of every workspace and the next `fld record` leave the paths out, and Git does too. Socket only; the human comes from `x-fold-human`.
#[utoipa::path(
    post,
    path = "/api/v1/projects/{slug}/exclude",
    operation_id = "add_exclude_patterns",
    params(("slug" = String, Path, description = "The project slug")),
    request_body = ExcludePatternsRequest,
    responses(
        (status = 200, description = "The patterns are in `.fold/exclude`", body = ExcludeAdded),
        (status = 400, description = EXCLUDE_REFUSALS, body = ErrorEnvelope),
        (status = 401, description = "`human_name_required`: the request names no human", body = ErrorEnvelope),
        (status = 404, description = "Not on the socket, or the slug is not registered", body = ErrorEnvelope),
        (status = 503, description = "The project failed to open", body = ErrorEnvelope),
        (status = 500, description = "Internal error", body = ErrorEnvelope),
    )
)]
pub async fn add_exclude_patterns(
    _socket: SocketOnly,
    human: Human,
    project: Project,
    ApiJson(body): ApiJson<ExcludePatternsRequest>,
) -> Result<Json<ExcludeAdded>, ApiError> {
    let added = service(&project)
        .add_exclude_patterns(&human.actor(), body.patterns)
        .await?;
    Ok(Json(ExcludeAdded { added }))
}

/// Takes patterns out of the project's `.fold/exclude`, with the checks of an add: the next scan of every workspace and the next `fld record` see the paths again. fold's own `/.fold/` line always stays. Socket only; the human comes from `x-fold-human`.
#[utoipa::path(
    post,
    path = "/api/v1/projects/{slug}/exclude/remove",
    operation_id = "remove_exclude_patterns",
    params(("slug" = String, Path, description = "The project slug")),
    request_body = ExcludePatternsRequest,
    responses(
        (status = 200, description = "The patterns are out of `.fold/exclude`", body = ExcludeRemoved),
        (status = 400, description = "A refusal of the add, or a pattern is the line of a shared folder (`reason` `shared_path`, `index`): unshare the folder instead", body = ErrorEnvelope),
        (status = 401, description = "`human_name_required`: the request names no human", body = ErrorEnvelope),
        (status = 404, description = "Not on the socket, or the slug is not registered", body = ErrorEnvelope),
        (status = 503, description = "The project failed to open", body = ErrorEnvelope),
        (status = 500, description = "Internal error", body = ErrorEnvelope),
    )
)]
pub async fn remove_exclude_patterns(
    _socket: SocketOnly,
    human: Human,
    project: Project,
    ApiJson(body): ApiJson<ExcludePatternsRequest>,
) -> Result<Json<ExcludeRemoved>, ApiError> {
    let removed = service(&project)
        .remove_exclude_patterns(&human.actor(), body.patterns)
        .await?;
    Ok(Json(ExcludeRemoved { removed }))
}

/// What a changed shared path is in the project folder now.
#[derive(Debug, Clone, Copy, Serialize, ToSchema)]
#[serde(rename_all = "snake_case")]
pub enum SharedFileKindView {
    File,
    Folder,
    /// A symbolic link, reported and never followed.
    Symlink,
    /// Gone from the project folder.
    Missing,
}

/// A changed shared path by name, size and change time; ignored files have no history, so these stand for a diff.
#[derive(Debug, Serialize, ToSchema)]
pub struct SharedFileView {
    #[schema(example = "design/home.pen")]
    pub path: String,
    pub kind: SharedFileKindView,
    /// Bytes of a file or a link; null for a folder or a missing path.
    #[schema(required = true)]
    pub size: Option<u64>,
    /// UTC milliseconds of the last change; null for a missing path.
    #[schema(required = true, value_type = Option<i64>)]
    pub modified: Option<Timestamp>,
}

#[derive(Debug, Serialize, ToSchema)]
pub struct ChangedSharedFiles {
    /// Each path of the open changes once, in path order.
    pub files: Vec<SharedFileView>,
}

/// The paths of the shared files that changed during a worker's tool call and wait in Needs you, with their size and change time now. Names, sizes and times only, never content. For a human, over the socket or over HTTP with the session cookie.
#[utoipa::path(
    get,
    path = "/api/v1/projects/{slug}/shared/changes",
    operation_id = "changed_shared_files",
    params(("slug" = String, Path, description = "The project slug")),
    responses(
        (status = 200, description = "The changed shared files", body = ChangedSharedFiles),
        (status = 401, description = "`human_name_required`: the request names no human", body = ErrorEnvelope),
        (status = 404, description = "The slug is not registered", body = ErrorEnvelope),
        (status = 503, description = "The project failed to open", body = ErrorEnvelope),
        (status = 500, description = "Internal error", body = ErrorEnvelope),
    )
)]
pub async fn changed_shared_files(
    _human: Human,
    project: Project,
) -> Result<Json<ChangedSharedFiles>, ApiError> {
    let files = service(&project).changed_shared_files().await?;
    Ok(Json(ChangedSharedFiles {
        files: files
            .into_iter()
            .map(|file| SharedFileView {
                path: file.path,
                kind: match file.kind {
                    SharedFileKind::File => SharedFileKindView::File,
                    SharedFileKind::Folder => SharedFileKindView::Folder,
                    SharedFileKind::Symlink => SharedFileKindView::Symlink,
                    SharedFileKind::Missing => SharedFileKindView::Missing,
                },
                size: file.size,
                modified: file.modified,
            })
            .collect(),
    }))
}

#[derive(Debug, Serialize, ToSchema)]
pub struct SharedChangesDismissed {
    /// How many Needs you items of changed shared files ended.
    pub dismissed: u64,
}

/// Ends the Needs you items of shared files that changed during a worker's tool call, as `fld share --dismiss` asks once the human checked the files. For a human, over the socket or over HTTP with the session cookie, so the Needs you item can be dismissed from the web app.
#[utoipa::path(
    post,
    path = "/api/v1/projects/{slug}/shared/dismiss",
    operation_id = "dismiss_shared_changes",
    params(("slug" = String, Path, description = "The project slug")),
    responses(
        (status = 200, description = "The items ended", body = SharedChangesDismissed),
        (status = 401, description = "`human_name_required`: the request names no human", body = ErrorEnvelope),
        (status = 404, description = "The slug is not registered", body = ErrorEnvelope),
        (status = 503, description = "The project failed to open", body = ErrorEnvelope),
        (status = 500, description = "Internal error", body = ErrorEnvelope),
    )
)]
pub async fn dismiss_shared_changes(
    human: Human,
    project: Project,
) -> Result<Json<SharedChangesDismissed>, ApiError> {
    let dismissed = service(&project)
        .dismiss_shared_changes(&human.actor())
        .await?;
    Ok(Json(SharedChangesDismissed { dismissed }))
}
