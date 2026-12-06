use std::collections::BTreeMap;
use std::collections::btree_map::Entry;
use std::path::PathBuf;

use fold_core::object::ObjectHash;
use fold_core::tree::{EntryKind, FlatTree};
use fold_core::{ProposalId, ReviewBatchId, RevisionId, TaskId, Timestamp, WorkspaceId};
use fold_store::workspaces::{self, IntegrationKind, RevisionRow};
use fold_vcs::browse::{self, DirEntry, FileContent, FlatDirEntry};
use fold_vcs::compare::{self as vcs, Comparison, FileChange, State, Totals};
use fold_vcs::diff::line_count;
use fold_vcs::objects::ObjectStore;
use fold_vcs::paths::RepoPath;

use super::{WorkspaceError, WorkspaceService, blocking, open_objects};

/// How many revisions the repository state lists.
pub const RECENT_REVISIONS: usize = 10;

/// How many revisions one page lists when the caller names no limit.
pub const DEFAULT_REVISION_PAGE: usize = 50;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RevisionOrigin {
    /// The genesis `r0`, which every project starts from: the empty tree, or the `HEAD` commit of a Git repository.
    Initial,
    Proposal,
    /// A revision `fld pull` made from a remote commit.
    Pull,
    /// A direct change of the main agent, on the user's word.
    Direct,
    /// A change of the project folder by a human: what `fld record` read from the folder, or a Git commit the human made there.
    Record,
}

impl RevisionOrigin {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Initial => "initial",
            Self::Proposal => "proposal",
            Self::Pull => "pull",
            Self::Direct => "direct",
            Self::Record => "record",
        }
    }
}

/// One main revision with public ids only.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RevisionSummary {
    pub number: RevisionId,
    pub parent: Option<RevisionId>,
    pub created_at: Timestamp,
    pub tree: ObjectHash,
    pub origin: RevisionOrigin,
    pub task: Option<TaskId>,
    pub proposal: Option<ProposalId>,
    /// The title of the integrated proposal, the first line of a direct change's commit message, or the title of a change of the project folder that has one, such as the one `fld untrack` gives; null for the changes `fld record` reads.
    pub title: Option<String>,
    /// The commit message without fold's trailers, as [`crate::services::projects::authored_message`] gives it: `None` when nobody wrote one.
    pub message: Option<String>,
    /// The agent whose proposal was integrated, the human who pulled, or the main agent that made a direct change.
    pub author: Option<String>,
    /// The remote commit a pull brought in.
    pub pull: Option<String>,
    /// The Git commit the revision became in the project folder's repository `.git`; `None` until it is written.
    pub commit: Option<String>,
    /// The review batch whose members integrated together with this proposal.
    pub batch: Option<ReviewBatchId>,
}

impl From<RevisionRow> for RevisionSummary {
    fn from(row: RevisionRow) -> Self {
        let message = crate::services::projects::authored_message(&row);
        let integration = row.integration;
        let origin = match integration.as_ref().map(|info| info.kind) {
            None => RevisionOrigin::Initial,
            Some(IntegrationKind::Proposal) => RevisionOrigin::Proposal,
            Some(IntegrationKind::Pull) => RevisionOrigin::Pull,
            Some(IntegrationKind::Direct) => RevisionOrigin::Direct,
            Some(IntegrationKind::Record) => RevisionOrigin::Record,
        };
        let proposal = integration.as_ref().and_then(|info| info.proposal.clone());
        let author = match (&proposal, &integration) {
            (Some(proposal), _) => Some(proposal.agent.clone()),
            (None, Some(info))
                if matches!(
                    info.kind,
                    IntegrationKind::Pull | IntegrationKind::Direct | IntegrationKind::Record
                ) =>
            {
                Some(info.actor.clone())
            }
            _ => None,
        };
        Self {
            number: row.number,
            parent: row.parent,
            created_at: row.created_at,
            tree: row.tree_hash,
            origin,
            task: proposal.as_ref().map(|proposal| proposal.task),
            proposal: proposal.as_ref().map(|proposal| proposal.number),
            title: match proposal {
                Some(proposal) => Some(proposal.title),
                // The subject line of the commit message the main agent wrote, or the title of a change of the project folder.
                None => integration
                    .as_ref()
                    .and_then(|info| info.message.as_deref())
                    .and_then(|message| {
                        message.lines().map(str::trim).find(|line| !line.is_empty())
                    })
                    .map(str::to_owned),
            },
            message,
            author,
            batch: integration.as_ref().and_then(|info| info.batch),
            pull: integration
                .filter(|info| info.kind != IntegrationKind::Record)
                .and_then(|info| info.remote_commit),
            commit: row.commit,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RepositoryState {
    /// `None` only before `r1` exists.
    pub head: Option<RevisionId>,
    /// The project folder, whose files follow main through fold's checkout of it.
    pub main_path: PathBuf,
    /// The main revision the project folder holds, apart from the changes no revision records: behind `head` while the folder waits on such a change on a path main changed, or on the Git branch. `None` before fold first wrote the folder.
    pub folder: Option<RevisionId>,
    /// The newest revisions, newest first.
    pub recent: Vec<RevisionSummary>,
    /// The Git branch and remotes while Git sync is on; `None` while it is off or while `.fold/config.toml` cannot be read.
    pub git: Option<RepositoryGit>,
}

/// The Git branch of the project folder and the remotes main is pushed to, as `.fold/config.toml` names them. fold's own line of revisions is always `main`; these are Git's names.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RepositoryGit {
    /// The `[git] branch`: the local branch of the project folder's repository that every integration is committed to.
    pub branch: String,
    /// Ordered by name.
    pub remotes: Vec<RepositoryRemote>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RepositoryRemote {
    pub name: String,
    /// The branch of the remote that main is pushed to and pulled from.
    pub branch: String,
    pub push_on_integrate: bool,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RevisionPage {
    pub revisions: Vec<ListedRevision>,
    /// Pass it as `before` for the next page; `None` once the page reaches the first revision, which has no parent.
    pub before: Option<RevisionId>,
}

/// One revision of a page with the totals of what it changed against its parent.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ListedRevision {
    pub summary: RevisionSummary,
    /// `None` unless the caller asked for totals.
    pub totals: Option<Totals>,
}

/// A file or a symlink of a revision, as [`WorkspaceService::list_paths`] lists it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RevisionPath {
    /// Relative to the revision's root; a name that is not UTF-8 is read lossily, as the tree routes read it.
    pub path: String,
    pub kind: EntryKind,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RevisionDetail {
    pub summary: RevisionSummary,
    /// The files changed against the parent, or against the empty tree for `r1`, without hunks.
    pub files: Vec<FileChange>,
    pub totals: Totals,
}

impl WorkspaceService {
    pub async fn get_repository_state(&self) -> Result<RepositoryState, WorkspaceError> {
        let read = self.store.read();
        let head = workspaces::head(read).await?.map(|row| row.number);
        let recent = workspaces::list_recent(read, RECENT_REVISIONS, None).await?;
        let folder = workspaces::checkout(read).await?.map(|row| row.revision);
        let git = match workspaces::git_sync(read).await? {
            Some(_) => self.repository_git().await,
            None => None,
        };
        Ok(RepositoryState {
            head,
            main_path: self.paths.root().to_path_buf(),
            folder,
            recent: recent.into_iter().map(RevisionSummary::from).collect(),
            git,
        })
    }

    /// The Git part of the state; `None` for a `.fold/config.toml` that cannot be read, which the state is no less readable for: the commands that need the config refuse with its error.
    async fn repository_git(&self) -> Option<RepositoryGit> {
        let config = match crate::services::projects::load_config(&self.paths).await {
            Ok(config) => config,
            Err(error) => {
                tracing::warn!(
                    code = error.log_code(),
                    "the repository state leaves out Git: the project configuration cannot be read"
                );
                return None;
            }
        };
        Some(RepositoryGit {
            branch: config.git.branch,
            remotes: config
                .remotes
                .into_iter()
                .map(|(name, remote)| RepositoryRemote {
                    name,
                    branch: remote.branch,
                    push_on_integrate: remote.push_on_integrate,
                })
                .collect(),
        })
    }

    /// Newest first, at most `limit` (50 when `None`, at least 1, at most 1000), below `before` when it is given. With `with_totals` each revision gets the totals of what it changed against its parent, which costs a tree compare per revision.
    pub async fn list_revisions(
        &self,
        limit: Option<usize>,
        before: Option<RevisionId>,
        with_totals: bool,
    ) -> Result<RevisionPage, WorkspaceError> {
        // A page of none would end the paging with a null `before` while older revisions remain.
        let limit = limit
            .unwrap_or(DEFAULT_REVISION_PAGE)
            .clamp(1, workspaces::MAX_PAGE);
        let read = self.store.read();
        let rows = workspaces::list_recent(read, limit, before).await?;
        let summaries: Vec<RevisionSummary> = rows.into_iter().map(RevisionSummary::from).collect();
        let totals = if with_totals {
            self.page_totals(&summaries)
                .await?
                .into_iter()
                .map(Some)
                .collect()
        } else {
            vec![None; summaries.len()]
        };
        // Only the first revision of the history has no parent: the genesis `r0`, or `r1` in a project made before the genesis existed.
        let before = summaries
            .last()
            .filter(|last| last.parent.is_some())
            .map(|last| last.number);
        let revisions = summaries
            .into_iter()
            .zip(totals)
            .map(|(summary, totals)| ListedRevision { summary, totals })
            .collect();
        Ok(RevisionPage { revisions, before })
    }

    /// The totals of each revision of a page against its parent, in one blocking task that loads each tree once and holds at most two at a time: the parent of one revision is the revision listed after it.
    async fn page_totals(
        &self,
        summaries: &[RevisionSummary],
    ) -> Result<Vec<Totals>, WorkspaceError> {
        let read = self.store.read();
        let mut trees: BTreeMap<RevisionId, ObjectHash> = summaries
            .iter()
            .map(|summary| (summary.number, summary.tree))
            .collect();
        for parent in summaries.iter().filter_map(|summary| summary.parent) {
            if let Entry::Vacant(slot) = trees.entry(parent) {
                slot.insert(workspaces::get_by_number(read, parent).await?.tree_hash);
            }
        }
        let pairs: Vec<(Option<ObjectHash>, ObjectHash)> = summaries
            .iter()
            .map(|summary| {
                let parent = summary
                    .parent
                    .and_then(|parent| trees.get(&parent).copied());
                (parent, summary.tree)
            })
            .collect();
        let paths = self.paths.clone();
        blocking(move || {
            let objects = open_objects(&paths)?;
            let load = |tree: Option<&ObjectHash>| -> Result<State, fold_core::FoldError> {
                Ok(State::recorded(match tree {
                    Some(tree) => vcs::load_flat(&objects, tree)?,
                    None => FlatTree::new(),
                }))
            };
            // The page is newest first, so the parent side of one revision is the tree of the next: it is the only tree kept.
            let mut kept: Option<(ObjectHash, State)> = None;
            let mut totals = Vec::with_capacity(pairs.len());
            for (parent, tree) in &pairs {
                let to = match kept.take() {
                    Some((hash, state)) if hash == *tree => state,
                    _ => load(Some(tree))?,
                };
                let from = load(parent.as_ref())?;
                totals.push(vcs::compare(&objects, &from, &to)?.totals);
                kept = parent.map(|parent| (parent, from));
            }
            Ok(totals)
        })
        .await
    }

    pub async fn get_revision(&self, number: RevisionId) -> Result<RevisionDetail, WorkspaceError> {
        let read = self.store.read();
        let row = workspaces::get_by_number(read, number).await?;
        let parent_tree = match row.parent {
            Some(parent) => Some(workspaces::get_by_number(read, parent).await?.tree_hash),
            None => None,
        };
        let summary = RevisionSummary::from(row);
        let tree = summary.tree;
        let paths = self.paths.clone();
        let comparison =
            blocking(move || revision_changes(&open_objects(&paths)?, parent_tree.as_ref(), &tree))
                .await?;
        Ok(RevisionDetail {
            summary,
            files: comparison.files,
            totals: comparison.totals,
        })
    }

    /// Every file and symlink of a revision in path order, the byte order of the whole path, so `a-b` comes before `a/b`.
    pub async fn list_paths(
        &self,
        number: RevisionId,
    ) -> Result<Vec<RevisionPath>, WorkspaceError> {
        let tree = workspaces::get_by_number(self.store.read(), number)
            .await?
            .tree_hash;
        let paths = self.paths.clone();
        blocking(move || {
            Ok(vcs::load_flat(&open_objects(&paths)?, &tree)?
                .into_iter()
                .map(|(path, entry)| RevisionPath {
                    path: String::from_utf8_lossy(&path).into_owned(),
                    kind: entry.kind,
                })
                .collect::<Vec<_>>())
        })
        .await
    }

    /// The entries of one directory of a revision; an empty `path` lists the root.
    pub async fn read_tree(
        &self,
        number: RevisionId,
        path: &str,
    ) -> Result<Vec<DirEntry>, WorkspaceError> {
        let path = browse::parse_path(path)?;
        let tree = workspaces::get_by_number(self.store.read(), number)
            .await?
            .tree_hash;
        let paths = self.paths.clone();
        blocking(move || browse::read_dir(&open_objects(&paths)?, &tree, path.as_ref())).await
    }

    /// The entries of one directory of an active workspace's working files, from a scan of the whole workspace; an empty `path` lists the root. Nothing is stored. An absent directory is `not_found`; a workspace that is not active is `workspace_not_active`.
    pub async fn read_workspace_tree(
        &self,
        workspace: WorkspaceId,
        path: &str,
    ) -> Result<Vec<FlatDirEntry>, WorkspaceError> {
        let path = browse::parse_path(path)?;
        let resolved = self
            .resolve_state(super::compare::StateRef::Workspace(workspace))
            .await?;
        browse::list_flat_dir(resolved.state.entries(), path.as_ref()).map_err(Into::into)
    }

    /// One file of a revision. A symlink gives its target text.
    pub async fn read_file(
        &self,
        number: RevisionId,
        path: &str,
    ) -> Result<FileContent, WorkspaceError> {
        let path = file_path(path)?;
        let tree = workspaces::get_by_number(self.store.read(), number)
            .await?
            .tree_hash;
        self.read_tree_file(tree, path).await
    }

    /// One file of a stored tree, such as a proposal version's. A symlink gives its target text.
    pub(crate) async fn read_tree_file(
        &self,
        tree: ObjectHash,
        path: RepoPath,
    ) -> Result<FileContent, WorkspaceError> {
        let paths = self.paths.clone();
        blocking(move || browse::read_file(&open_objects(&paths)?, &tree, &path)).await
    }

    /// The line count of each file asked for, read from stored trees in one blocking task. `None` for a path that is absent or names a directory, a symlink, a binary file or a file too large to show inline: nothing a line comment can point into.
    pub(crate) async fn text_line_counts(
        &self,
        files: Vec<(ObjectHash, RepoPath)>,
    ) -> Result<Vec<Option<u32>>, WorkspaceError> {
        let paths = self.paths.clone();
        blocking(move || {
            let objects = open_objects(&paths)?;
            files
                .iter()
                .map(
                    |(tree, path)| match browse::read_file(&objects, tree, path) {
                        Ok(file)
                            if file.kind == EntryKind::File && !file.binary && !file.too_large =>
                        {
                            Ok(Some(line_count(&String::from_utf8_lossy(&file.bytes))))
                        }
                        Ok(_) => Ok(None),
                        Err(error) if error.code() == fold_core::codes::NOT_FOUND => Ok(None),
                        Err(error) => Err(error),
                    },
                )
                .collect()
        })
        .await
    }

    /// The text of the file at `path` in `tree`, `None` when the tree holds no text file there: no entry, a directory, a symlink, a binary file or one too large to show.
    pub(crate) async fn text_file(
        &self,
        tree: ObjectHash,
        path: RepoPath,
    ) -> Result<Option<String>, WorkspaceError> {
        let paths = self.paths.clone();
        blocking(move || {
            let objects = open_objects(&paths)?;
            match browse::read_file(&objects, &tree, &path) {
                Ok(file) if file.kind == EntryKind::File && !file.binary && !file.too_large => {
                    Ok(Some(String::from_utf8_lossy(&file.bytes).into_owned()))
                }
                Ok(_) => Ok(None),
                Err(error) if error.code() == fold_core::codes::NOT_FOUND => Ok(None),
                Err(error) => Err(error),
            }
        })
        .await
    }
}

/// The files `tree` changed against `parent`, or every file as added when there is no parent, without hunks.
fn revision_changes(
    objects: &ObjectStore,
    parent: Option<&ObjectHash>,
    tree: &ObjectHash,
) -> Result<Comparison, fold_core::FoldError> {
    let from = match parent {
        Some(parent) => vcs::load_flat(objects, parent)?,
        None => FlatTree::new(),
    };
    let to = vcs::load_flat(objects, tree)?;
    vcs::compare(objects, &State::recorded(from), &State::recorded(to))
}

/// A file path as a caller writes it: relative, normalised and not empty, so the root is refused with `invalid_path`.
pub(crate) fn file_path(path: &str) -> Result<RepoPath, WorkspaceError> {
    Ok(browse::parse_path(path)?.ok_or_else(|| {
        fold_core::FoldError::new(fold_core::codes::INVALID_PATH, "a file path is required")
            .with_details([("path", serde_json::json!(""))])
    })?)
}
