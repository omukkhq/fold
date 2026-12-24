use std::collections::VecDeque;
use std::fmt;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex};

use fold_core::object::ObjectHash;
use fold_core::{
    ChangesetId, CheckpointId, FoldError, IdKind, RevisionId, TaskId, WorkspaceId, codes,
};
use fold_store::workspaces::{self, WorkspaceState};
use fold_store::{Store, StoreError};
use fold_vcs::batch::{BatchConflict, BatchMember, MergedBatch, merged_batch_state};
use fold_vcs::browse::FileContent;
use fold_vcs::compare::{
    self as vcs, CarriedState, Comparison, FileChange, FileDiff, State, Totals,
};
use fold_vcs::objects::ObjectStore;
use fold_vcs::paths::RepoPath;
use fold_vcs::snapshot::Warning;
use serde_json::json;

use super::{WorkspaceError, WorkspaceService, blocking, capabilities, load_config, open_objects};
use crate::support::lock;

/// The name the diff route takes for the newest changeset of the live main workspace, so a link to the main agent's waiting change stays the same while it records the change again.
pub const MAIN_CHANGE: &str = "main-change";

/// A state of the project that can be compared. Working files and recorded states are different kinds, so a caller never mistakes live edits for history.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum StateRef {
    Revision(RevisionId),
    Changeset(ChangesetId),
    Checkpoint(CheckpointId),
    /// The working files of the workspace, compared against its own base revision when no other side is given.
    Workspace(WorkspaceId),
    /// A stored tree; it has no public id, so only the daemon builds one.
    Tree(ObjectHash),
}

impl StateRef {
    /// Reads `r<n>`, `C-<n>`, `ck-<n>` or `ws-<n>`. Any other text, a tree hash included, is `invalid_state_ref`.
    pub fn parse(text: &str) -> Result<Self, FoldError> {
        let parsed = if text.starts_with(IdKind::Revision.prefix()) {
            text.parse().map(Self::Revision)
        } else if text.starts_with(IdKind::Changeset.prefix()) {
            text.parse().map(Self::Changeset)
        } else if text.starts_with(IdKind::Checkpoint.prefix()) {
            text.parse().map(Self::Checkpoint)
        } else if text.starts_with(IdKind::Workspace.prefix()) {
            text.parse().map(Self::Workspace)
        } else {
            return Err(invalid_state_ref());
        };
        parsed.map_err(|_| invalid_state_ref())
    }

    pub fn kind(self) -> StateKind {
        match self {
            Self::Revision(_) => StateKind::Revision,
            Self::Changeset(_) => StateKind::Changeset,
            Self::Checkpoint(_) => StateKind::Checkpoint,
            Self::Workspace(_) => StateKind::Workspace,
            Self::Tree(_) => StateKind::Tree,
        }
    }
}

impl fmt::Display for StateRef {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Revision(id) => id.fmt(f),
            Self::Changeset(id) => id.fmt(f),
            Self::Checkpoint(id) => id.fmt(f),
            Self::Workspace(id) => id.fmt(f),
            Self::Tree(hash) => hash.fmt(f),
        }
    }
}

fn invalid_state_ref() -> FoldError {
    FoldError::new(
        codes::INVALID_STATE_REF,
        "a state is r<n>, C-<n>, ck-<n> or ws-<n>",
    )
    .with_hint(
        "pass a revision such as r17, a changeset C-40, a checkpoint ck-88 or a workspace ws-9",
    )
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum StateKind {
    Revision,
    Changeset,
    Checkpoint,
    Workspace,
    Tree,
}

impl StateKind {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Revision => "revision",
            Self::Changeset => "changeset",
            Self::Checkpoint => "checkpoint",
            Self::Workspace => "workspace",
            Self::Tree => "tree",
        }
    }
}

/// One side of a comparison as the daemon resolved it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct StateSummary {
    pub kind: StateKind,
    /// The public id, such as `r7`, `C-18`, `ck-31` or `ws-7`.
    pub label: String,
    /// The base revision fold recorded for a changeset, a checkpoint or a workspace; `None` for every other kind, and for a checkpoint made before checkpoints recorded one.
    pub base: Option<RevisionId>,
    /// The task a changeset or a workspace belongs to.
    pub task: Option<TaskId>,
    /// The worker of a workspace.
    pub worker: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ResolvedState {
    pub summary: StateSummary,
    /// The stored tree; `None` for working files, which no tree records.
    pub tree: Option<ObjectHash>,
    pub state: State,
    /// Working files the scan could not read, by path; each keeps its base entry. Empty for a recorded state.
    pub warnings: Vec<Warning>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct StateComparison {
    pub from: StateSummary,
    pub to: StateSummary,
    pub files: Vec<FileChange>,
    pub totals: Totals,
    /// The warnings of both sides, `from` first.
    pub warnings: Vec<Warning>,
}

/// A stored tree with its change against `base` carried onto the tree `onto` by the three-way merge, such as an earlier proposal version moved onto the base of a later one. All three are stored trees.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Carry {
    pub base: ObjectHash,
    pub tree: ObjectHash,
    pub onto: ObjectHash,
}

/// How many carried states a [`CarryCache`] keeps. One view of a review batch carries each member whose base moved, so a bound below the most members of a batch would evict every member before the next view reads it again; the rest leaves room for reviewers who read single proposals at the same time. An entry holds the flat tree of the carried state and only the files that both sides changed, so a few dozen of them stay small next to the project's object store.
pub(crate) const CARRY_CACHE_ENTRIES: usize = 32;

/// How many merged batches a [`BatchMergeCache`] keeps. An entry holds main's flat tree and the batch's merged one, so it is larger than a carried state; a few open batches are read at the same time at most.
pub(crate) const BATCH_MERGE_CACHE_ENTRIES: usize = 8;

/// The values the project's reads last built from stored trees, by the trees they were built from, such as the merge that a file list and each file read of one comparison share. The trees are content addresses, so an entry never goes stale; the least recently used ones leave when the cache holds too many entries or too much weight. A built value stays in memory and never reaches the object store.
pub struct MergeCache<K, V> {
    entries: Mutex<Entries<K, V>>,
    capacity: usize,
    /// The most bytes the values hold together, as `weigh` counts them. A value above it is given to its readers and not kept, so it never pushes every other one out.
    max_weight: usize,
    weigh: fn(&V) -> usize,
    hits: AtomicU64,
    misses: AtomicU64,
}

struct Entries<K, V> {
    /// The most recently used first, each with its weight.
    held: VecDeque<(K, Arc<V>, usize)>,
    weight: usize,
    /// The builds in progress, so a second read of the same key waits for the first instead of building the value again.
    building: Vec<(K, Slot<V>)>,
}

/// Locked while its value is built, and empty afterwards when the build failed.
type Slot<V> = Arc<Mutex<Option<Arc<V>>>>;

/// The carried states of revised proposals, by their three trees.
pub type CarryCache = MergeCache<Carry, CarriedState>;

/// The merged trees of review batches, by main's tree and the members' trees.
pub type BatchMergeCache = MergeCache<BatchMergeKey, BatchMergeView>;

impl Default for CarryCache {
    fn default() -> Self {
        Self::with_capacity(CARRY_CACHE_ENTRIES)
    }
}

impl Default for BatchMergeCache {
    fn default() -> Self {
        Self::with_capacity(BATCH_MERGE_CACHE_ENTRIES)
    }
}

/// The counts only: an entry holds file content, which never goes into a log line.
impl<K, V> fmt::Debug for MergeCache<K, V> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("MergeCache")
            .field("entries", &lock(&self.entries).held.len())
            .field("hits", &self.hits())
            .field("misses", &self.misses())
            .finish()
    }
}

impl<K, V> MergeCache<K, V> {
    /// The reads the cache answered without building the value.
    pub fn hits(&self) -> u64 {
        self.hits.load(Ordering::Relaxed)
    }

    /// The reads that built the value.
    pub fn misses(&self) -> u64 {
        self.misses.load(Ordering::Relaxed)
    }
}

impl<K: PartialEq + Clone, V> MergeCache<K, V> {
    /// A cache bounded by its entries alone.
    fn with_capacity(capacity: usize) -> Self {
        Self::weighted(capacity, usize::MAX, |_| 0)
    }

    /// A cache of at most `capacity` entries, whose lookup walks them all, and of at most `max_weight` bytes by `weigh`.
    pub(super) fn weighted(capacity: usize, max_weight: usize, weigh: fn(&V) -> usize) -> Self {
        Self {
            entries: Mutex::new(Entries {
                held: VecDeque::new(),
                weight: 0,
                building: Vec::new(),
            }),
            capacity,
            max_weight,
            weigh,
            hits: AtomicU64::new(0),
            misses: AtomicU64::new(0),
        }
    }

    /// The value of `key` when the cache holds it. It never waits for a build, so an async caller asks it before it goes to the blocking pool.
    pub(super) fn get(&self, key: &K) -> Option<Arc<V>> {
        let found = lock(&self.entries).take(key)?;
        self.hits.fetch_add(1, Ordering::Relaxed);
        Some(found)
    }

    /// The value of `key`, built by `build` when the cache does not hold it. The cache stays free while `build` runs, so a slow build holds up only the reads of the same key, which take its value. A failed build is not kept: each read that waited for it builds for itself. Blocking: call it through `spawn_blocking`.
    pub fn get_or_build(
        &self,
        key: K,
        build: impl FnOnce() -> Result<V, FoldError>,
    ) -> Result<Arc<V>, FoldError> {
        let slot = {
            let mut entries = lock(&self.entries);
            if let Some(found) = entries.take(&key) {
                self.hits.fetch_add(1, Ordering::Relaxed);
                return Ok(found);
            }
            entries.slot(&key)
        };
        let mut value = lock(&slot);
        if let Some(built) = &*value {
            self.hits.fetch_add(1, Ordering::Relaxed);
            return Ok(Arc::clone(built));
        }
        self.misses.fetch_add(1, Ordering::Relaxed);
        let built = build().map(Arc::new);
        if let Ok(built) = &built {
            *value = Some(Arc::clone(built));
        }
        let mut entries = lock(&self.entries);
        entries
            .building
            .retain(|(_, held)| !Arc::ptr_eq(held, &slot));
        if let Ok(built) = &built {
            self.keep(&mut entries, key, Arc::clone(built));
        }
        built
    }

    /// Keeps `value` as the state of `key` without a read, for a command that built it anyway.
    pub fn insert(&self, key: K, value: V) {
        self.keep(&mut lock(&self.entries), key, Arc::new(value));
    }

    fn keep(&self, entries: &mut Entries<K, V>, key: K, value: Arc<V>) {
        entries.remove(&key);
        let weight = (self.weigh)(&value);
        if weight > self.max_weight {
            return;
        }
        entries.weight += weight;
        entries.held.push_front((key, value, weight));
        while entries.held.len() > self.capacity || entries.weight > self.max_weight {
            let Some((_, _, weight)) = entries.held.pop_back() else {
                break;
            };
            entries.weight -= weight;
        }
    }
}

impl<K: PartialEq + Clone, V> Entries<K, V> {
    /// The value of `key`, moved to the front.
    fn take(&mut self, key: &K) -> Option<Arc<V>> {
        let position = self.held.iter().position(|(held, _, _)| held == key)?;
        let entry = self.held.remove(position)?;
        let found = Arc::clone(&entry.1);
        self.held.push_front(entry);
        Some(found)
    }

    fn remove(&mut self, key: &K) {
        if let Some(position) = self.held.iter().position(|(held, _, _)| held == key)
            && let Some((_, _, weight)) = self.held.remove(position)
        {
            self.weight -= weight;
        }
    }

    /// The build of `key` in progress, or a new one that the caller fills.
    fn slot(&mut self, key: &K) -> Slot<V> {
        if let Some((_, slot)) = self.building.iter().find(|(held, _)| held == key) {
            return Arc::clone(slot);
        }
        let slot = Slot::default();
        self.building.push((key.clone(), Arc::clone(&slot)));
        slot
    }
}

/// What a batch's merged tree is built from: main's tree and each member's base and own tree, in merge order.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct BatchMergeKey {
    pub main: ObjectHash,
    pub members: Vec<BatchMember>,
}

/// Both sides of a batch's merged change, as [`WorkspaceService::compare_batch_merge`] compares them.
#[derive(Debug)]
pub struct BatchMergeView {
    /// main's tree.
    pub from: State,
    pub merged: MergedBatch,
}

/// See [`WorkspaceService::compare_carried`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CarriedComparison {
    pub files: Vec<FileChange>,
    pub totals: Totals,
    /// Where the carried change conflicts with `onto`, in path order; each keeps the carried tree's side.
    pub conflicts: Vec<RepoPath>,
}

/// The change a batch's members make together on main: see [`WorkspaceService::compare_batch_merge`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct BatchMergeComparison {
    pub files: Vec<FileChange>,
    pub totals: Totals,
    /// How many members, from the first, the compared tree holds.
    pub merged: usize,
    /// The first member that does not merge; the tree holds the members before it.
    pub conflict: Option<BatchConflict>,
    /// The compared tree's hash; nothing stores it.
    pub tree: ObjectHash,
}

/// Where a state's entries come from before any file is read.
enum Source {
    Tree(ObjectHash),
    Working {
        workspace: WorkspaceId,
        root: std::path::PathBuf,
        base: ObjectHash,
    },
}

/// Both sides of a comparison before any file is read: see [`WorkspaceService::compared_sides`].
enum ComparedSides {
    Stored {
        from: StateSummary,
        to: StateSummary,
        old: ObjectHash,
        new: ObjectHash,
    },
    /// At least one side has working files.
    Working(Box<(ResolvedState, ResolvedState)>),
}

/// Two stored trees as the sides of a comparison, with only the entries in which they differ.
fn stored_sides(
    objects: &ObjectStore,
    old: &ObjectHash,
    new: &ObjectHash,
) -> Result<(State, State), FoldError> {
    let differing = vcs::load_differing(objects, old, new)?;
    Ok((
        State::recorded(differing.old),
        State::recorded(differing.new),
    ))
}

impl WorkspaceService {
    /// Reads the tree of a recorded state from its row, or scans the working files of a workspace with the project's largest file. Unknown numbers give `revision_not_found`, `workspace_not_found`, or `not_found` naming the changeset or checkpoint; an archived, abandoned or missing workspace, or one whose directory is gone, is `workspace_not_active`.
    pub async fn resolve_state(&self, state: StateRef) -> Result<ResolvedState, WorkspaceError> {
        let (summary, source) = self.locate(state).await?;
        self.load_state(summary, source).await
    }

    async fn load_state(
        &self,
        summary: StateSummary,
        source: Source,
    ) -> Result<ResolvedState, WorkspaceError> {
        let max_file_bytes = match &source {
            Source::Working { .. } => load_config(&self.paths).await?.max_file_bytes,
            Source::Tree(_) => 0,
        };
        let paths = self.paths.clone();
        let probed = Arc::clone(&self.caps);
        let (tree, state, warnings) = blocking(move || {
            let objects = open_objects(&paths)?;
            match source {
                Source::Tree(tree) => Ok((
                    Some(tree),
                    State::recorded(vcs::load_flat(&objects, &tree)?),
                    Vec::new(),
                )),
                Source::Working {
                    workspace,
                    root,
                    base,
                } => {
                    if !root.is_dir() {
                        return Err(inactive_workspace(workspace, WorkspaceState::Missing));
                    }
                    let caps = capabilities(&probed, &paths)?;
                    let index = paths.workspace_index(workspace);
                    let working =
                        vcs::working_state(&objects, &root, &index, &base, caps, max_file_bytes)?;
                    Ok((None, working.state, working.warnings))
                }
            }
        })
        .await?;
        Ok(ResolvedState {
            summary,
            tree,
            state,
            warnings,
        })
    }

    /// Reads `text` as [`StateRef::parse`] does, and [`MAIN_CHANGE`] as the newest changeset of the live main workspace, the direct change the main agent submits next. Without a live main workspace, or before it holds a changeset, `main-change` is `not_found` with reason `no_main_change`.
    pub async fn state_named(&self, text: &str) -> Result<StateRef, WorkspaceError> {
        if text != MAIN_CHANGE {
            return Ok(StateRef::parse(text)?);
        }
        let mut read = self
            .store
            .read()
            .acquire()
            .await
            .map_err(StoreError::from)?;
        let newest = match workspaces::live_main_workspace(&mut *read).await? {
            Some(main) => workspaces::latest_changeset(&mut *read, main.id).await?,
            None => None,
        };
        newest
            .map(|changeset| StateRef::Changeset(changeset.id))
            .ok_or_else(|| no_main_change().into())
    }

    /// The side to compare `to` with when the caller names none: the base revision fold recorded for a changeset or a checkpoint. An unknown number is `not_found`, as when the caller names both sides. Any other kind is `invalid_request` with reason `from_required`, and a checkpoint made before checkpoints recorded a base is `invalid_request` with reason `no_recorded_base`.
    pub async fn recorded_base(&self, to: StateRef) -> Result<StateRef, WorkspaceError> {
        let base = match to {
            StateRef::Changeset(id) => changeset(&self.store, id).await?.base_revision,
            StateRef::Checkpoint(id) => checkpoint(&self.store, id)
                .await?
                .base
                .ok_or_else(|| no_recorded_base(id))?,
            StateRef::Revision(_) | StateRef::Workspace(_) | StateRef::Tree(_) => {
                return Err(from_required(to).into());
            }
        };
        Ok(StateRef::Revision(base))
    }

    /// The files that differ from `from` to `to`, with line counts. A read: it takes no actor and writes nothing.
    pub async fn compare_states(
        &self,
        from: StateRef,
        to: StateRef,
    ) -> Result<StateComparison, WorkspaceError> {
        let (from, to) = match self.compared_sides(from, to).await? {
            ComparedSides::Stored { from, to, old, new } => {
                let comparison = self.stored_comparison(old, new).await?;
                return Ok(StateComparison {
                    from,
                    to,
                    files: comparison.files.clone(),
                    totals: comparison.totals,
                    warnings: Vec::new(),
                });
            }
            ComparedSides::Working(sides) => *sides,
        };
        let paths = self.paths.clone();
        let (from_state, to_state) = (from.state, to.state);
        let mut warnings = from.warnings;
        warnings.extend(to.warnings);
        let comparison = blocking(move || {
            let objects = open_objects(&paths)?;
            vcs::compare(&objects, &from_state, &to_state)
        })
        .await?;
        Ok(StateComparison {
            from: from.summary,
            to: to.summary,
            files: comparison.files,
            totals: comparison.totals,
            warnings,
        })
    }

    /// The files that differ between two stored trees, from the project's [`TreeReads`](super::TreeReads).
    async fn stored_comparison(
        &self,
        old: ObjectHash,
        new: ObjectHash,
    ) -> Result<Arc<Comparison>, WorkspaceError> {
        let key = (old, new);
        if let Some(comparison) = self.tree_reads.compared.get(&key) {
            return Ok(comparison);
        }
        let paths = self.paths.clone();
        let reads = Arc::clone(&self.tree_reads);
        blocking(move || {
            reads.compared.get_or_build(key, || {
                let objects = open_objects(&paths)?;
                let (from, to) = stored_sides(&objects, &old, &new)?;
                vcs::compare(&objects, &from, &to)
            })
        })
        .await
    }

    /// The hunks of one changed file. A path the comparison does not list is `path_not_in_comparison`.
    pub async fn diff_file(
        &self,
        from: StateRef,
        to: StateRef,
        path: &str,
    ) -> Result<FileDiff, WorkspaceError> {
        let path = RepoPath::parse(path.as_bytes()).map_err(FoldError::from)?;
        let sides = self.compared_sides(from, to).await?;
        let paths = self.paths.clone();
        blocking(move || {
            let objects = open_objects(&paths)?;
            let (from, to) = match sides {
                ComparedSides::Stored { old, new, .. } => stored_sides(&objects, &old, &new)?,
                ComparedSides::Working(sides) => (sides.0.state, sides.1.state),
            };
            vcs::file_diff(&objects, &from, &to, &path)
        })
        .await
    }

    /// Both sides of a comparison. Two stored trees stay unread, because their comparison needs only the entries in which they differ; a side with working files needs both states whole.
    async fn compared_sides(
        &self,
        from: StateRef,
        to: StateRef,
    ) -> Result<ComparedSides, WorkspaceError> {
        let (from, from_source) = self.locate(from).await?;
        let Source::Tree(old) = from_source else {
            let from = self.load_state(from, from_source).await?;
            let to = self.resolve_state(to).await?;
            return Ok(ComparedSides::Working(Box::new((from, to))));
        };
        let (to, to_source) = self.locate(to).await?;
        let Source::Tree(new) = to_source else {
            let from = self.load_state(from, Source::Tree(old)).await?;
            let to = self.load_state(to, to_source).await?;
            return Ok(ComparedSides::Working(Box::new((from, to))));
        };
        Ok(ComparedSides::Stored { from, to, old, new })
    }

    /// The files that differ from the carried state `from` to the stored tree `to`, with line counts, and the paths where the carried change conflicts. A read: it writes nothing, the line-merged files stay in memory, and the service's [`CarryCache`] keeps the carried state for the next read of the same carry.
    pub async fn compare_carried(
        &self,
        from: Carry,
        to: ObjectHash,
    ) -> Result<CarriedComparison, WorkspaceError> {
        let paths = self.paths.clone();
        let carries = Arc::clone(&self.carries);
        blocking(move || {
            let objects = open_objects(&paths)?;
            let carried = carries.get_or_build(from, || {
                vcs::carried_state(&objects, &from.base, &from.tree, &from.onto)
            })?;
            let to = State::recorded(vcs::load_flat(&objects, &to)?);
            let comparison = vcs::compare(&objects, &carried.state, &to)?;
            Ok(CarriedComparison {
                files: comparison.files,
                totals: comparison.totals,
                conflicts: carried.conflicts.clone(),
            })
        })
        .await
    }

    /// The hunks of one file of [`WorkspaceService::compare_carried`]. A path the comparison does not list is `path_not_in_comparison`.
    pub async fn diff_file_carried(
        &self,
        from: Carry,
        to: ObjectHash,
        path: &str,
    ) -> Result<FileDiff, WorkspaceError> {
        let path = RepoPath::parse(path.as_bytes()).map_err(FoldError::from)?;
        let paths = self.paths.clone();
        let carries = Arc::clone(&self.carries);
        blocking(move || {
            let objects = open_objects(&paths)?;
            let carried = carries.get_or_build(from, || {
                vcs::carried_state(&objects, &from.base, &from.tree, &from.onto)
            })?;
            let to = State::recorded(vcs::load_flat(&objects, &to)?);
            vcs::file_diff(&objects, &carried.state, &to, &path)
        })
        .await
    }

    /// main's tree `main` against `members` merged onto it in merge order, by the merge a batch checkout is made with. The merged tree is built in memory and nothing is written, so a read never adds objects to the store; the service's [`BatchMergeCache`] keeps it for the file reads of the same change.
    pub async fn compare_batch_merge(
        &self,
        main: ObjectHash,
        members: Vec<BatchMember>,
    ) -> Result<BatchMergeComparison, WorkspaceError> {
        let paths = self.paths.clone();
        let merges = Arc::clone(&self.batch_merges);
        blocking(move || {
            let objects = open_objects(&paths)?;
            let view = batch_merge_view(&merges, &objects, main, members)?;
            let comparison = vcs::compare(&objects, &view.from, &view.merged.state)?;
            Ok(BatchMergeComparison {
                files: comparison.files,
                totals: comparison.totals,
                merged: view.merged.merged,
                conflict: view.merged.conflict.clone(),
                tree: view.merged.tree,
            })
        })
        .await
    }

    /// The hunks of one file of [`WorkspaceService::compare_batch_merge`]. A path the comparison does not list is `path_not_in_comparison`.
    pub async fn diff_file_batch_merge(
        &self,
        main: ObjectHash,
        members: Vec<BatchMember>,
        path: &str,
    ) -> Result<FileDiff, WorkspaceError> {
        let path = RepoPath::parse(path.as_bytes()).map_err(FoldError::from)?;
        let paths = self.paths.clone();
        let merges = Arc::clone(&self.batch_merges);
        blocking(move || {
            let objects = open_objects(&paths)?;
            let view = batch_merge_view(&merges, &objects, main, members)?;
            vcs::file_diff(&objects, &view.from, &view.merged.state, &path)
        })
        .await
    }

    /// One file of the merged tree of [`WorkspaceService::compare_batch_merge`], from the same cached merge, so a line-merged file the store does not hold is read from memory. It writes nothing.
    pub async fn read_batch_merge_file(
        &self,
        main: ObjectHash,
        members: Vec<BatchMember>,
        path: RepoPath,
    ) -> Result<FileContent, WorkspaceError> {
        let paths = self.paths.clone();
        let merges = Arc::clone(&self.batch_merges);
        blocking(move || {
            let objects = open_objects(&paths)?;
            let view = batch_merge_view(&merges, &objects, main, members)?;
            vcs::read_state_file(&objects, &view.merged.state, &path)
        })
        .await
    }

    async fn locate(&self, state: StateRef) -> Result<(StateSummary, Source), WorkspaceError> {
        let read = self.store.read();
        let mut summary = StateSummary {
            kind: state.kind(),
            label: state.to_string(),
            base: None,
            task: None,
            worker: None,
        };
        let source = match state {
            StateRef::Revision(id) => {
                Source::Tree(workspaces::get_by_number(read, id).await?.tree_hash)
            }
            StateRef::Changeset(id) => {
                let changeset = changeset(&self.store, id).await?;
                summary.task = changeset.task;
                summary.base = Some(changeset.base_revision);
                Source::Tree(changeset.tree)
            }
            StateRef::Checkpoint(id) => {
                let checkpoint = checkpoint(&self.store, id).await?;
                summary.base = checkpoint.base;
                summary.task = workspace(&self.store, checkpoint.workspace).await?.task;
                Source::Tree(checkpoint.tree)
            }
            StateRef::Workspace(id) => {
                let row = workspace(&self.store, id).await?;
                if row.state != WorkspaceState::Active {
                    return Err(inactive_workspace(id, row.state).into());
                }
                let base = workspaces::get_by_number(read, row.base).await?;
                summary.base = Some(row.base);
                summary.task = row.task;
                summary.worker = row.worker.map(|worker| worker.to_string());
                Source::Working {
                    workspace: id,
                    root: self.paths.root().join(&row.path),
                    base: base.tree_hash,
                }
            }
            StateRef::Tree(hash) => Source::Tree(hash),
        };
        Ok((summary, source))
    }
}

async fn workspace(
    store: &Store,
    id: WorkspaceId,
) -> Result<workspaces::WorkspaceRow, WorkspaceError> {
    workspaces::get_workspace(store.read(), id)
        .await?
        .ok_or_else(|| {
            FoldError::new(codes::WORKSPACE_NOT_FOUND, format!("{id} does not exist"))
                .with_details([("workspace", json!(id))])
                .into()
        })
}

fn from_required(to: StateRef) -> FoldError {
    FoldError::new(
        codes::INVALID_REQUEST,
        format!(
            "{to} has no recorded base: only a changeset or a checkpoint can be compared without from"
        ),
    )
    .with_details([("reason", json!("from_required")), ("to", json!(to.to_string()))])
    .with_hint("pass from, such as the revision r17 to compare with")
}

fn no_main_change() -> FoldError {
    FoldError::new(
        codes::NOT_FOUND,
        "no main workspace is open with a recorded changeset",
    )
    .with_details([("reason", json!("no_main_change"))])
    .with_hint("the main agent opens the main workspace and records a change first")
}

fn no_recorded_base(id: CheckpointId) -> FoldError {
    FoldError::new(
        codes::INVALID_REQUEST,
        format!("checkpoint {id} was made before fold recorded a base revision for checkpoints"),
    )
    .with_details([
        ("reason", json!("no_recorded_base")),
        ("checkpoint", json!(id)),
    ])
    .with_hint("pass from, such as the revision r17 to compare with")
}

/// Only an active workspace with its directory has working files. fold removes a closed workspace's directory once it closes, and a missing one has lost it, so comparing either would show every file as deleted.
fn inactive_workspace(id: WorkspaceId, state: WorkspaceState) -> FoldError {
    let hint = match state {
        WorkspaceState::Missing => {
            "the directory is gone; compare one of its checkpoints ck-<n> instead"
        }
        _ => "compare the workspace's last changeset C-<n> instead",
    };
    FoldError::new(
        codes::WORKSPACE_NOT_ACTIVE,
        format!("{id} is {}", state.as_str()),
    )
    .with_details([("workspace", json!(id)), ("state", json!(state.as_str()))])
    .with_hint(hint)
}

async fn changeset(
    store: &Store,
    id: ChangesetId,
) -> Result<workspaces::Changeset, WorkspaceError> {
    workspaces::get_changeset(store.read(), id)
        .await?
        .ok_or_else(|| {
            FoldError::new(codes::NOT_FOUND, format!("changeset {id} does not exist"))
                .with_details([("changeset", json!(id))])
                .into()
        })
}

async fn checkpoint(
    store: &Store,
    id: CheckpointId,
) -> Result<workspaces::Checkpoint, WorkspaceError> {
    workspaces::get_checkpoint(store.read(), id)
        .await?
        .ok_or_else(|| {
            FoldError::new(codes::NOT_FOUND, format!("checkpoint {id} does not exist"))
                .with_details([("checkpoint", json!(id))])
                .into()
        })
}

/// Both sides of a batch's merged change, from `merges` or merged now. Blocking.
fn batch_merge_view(
    merges: &BatchMergeCache,
    objects: &ObjectStore,
    main: ObjectHash,
    members: Vec<BatchMember>,
) -> Result<Arc<BatchMergeView>, FoldError> {
    let key = BatchMergeKey {
        main,
        members: members.clone(),
    };
    merges.get_or_build(key, || {
        Ok(BatchMergeView {
            from: State::recorded(vcs::load_flat(objects, &main)?),
            merged: merged_batch_state(objects, &main, &members)?,
        })
    })
}

#[cfg(test)]
mod tests {
    use std::cell::Cell;
    use std::sync::mpsc;

    use fold_core::object::{ObjectKind, hash_object};
    use fold_core::tree::FlatTree;

    use super::*;

    fn hash(n: usize) -> ObjectHash {
        hash_object(ObjectKind::Blob, n.to_string().as_bytes())
    }

    fn key(n: usize) -> Carry {
        Carry {
            base: hash(0),
            tree: hash(n),
            onto: hash(1),
        }
    }

    fn carried(conflict: &str) -> CarriedState {
        CarriedState {
            state: State::recorded(FlatTree::new()),
            conflicts: vec![RepoPath::parse(conflict.as_bytes()).unwrap()],
        }
    }

    #[test]
    fn a_second_read_of_a_carry_reuses_the_first_merge() {
        let cache = CarryCache::default();
        let merges = Cell::new(0);
        let carry = || {
            merges.set(merges.get() + 1);
            Ok(carried("src/lib.rs"))
        };
        let first = cache.get_or_build(key(2), carry).unwrap();
        let second = cache
            .get_or_build(key(2), || panic!("the second read merged again"))
            .unwrap();
        assert!(Arc::ptr_eq(&first, &second));
        assert_eq!(merges.get(), 1);
        assert_eq!((cache.hits(), cache.misses()), (1, 1));
        let other = cache.get_or_build(key(3), carry).unwrap();
        assert!(!Arc::ptr_eq(&first, &other));
        assert_eq!(merges.get(), 2);
        assert_eq!(
            format!("{cache:?}"),
            "MergeCache { entries: 2, hits: 1, misses: 2 }"
        );
    }

    #[test]
    fn a_failed_merge_is_not_kept() {
        let cache = CarryCache::default();
        let failed = cache.get_or_build(key(2), || Err(FoldError::new(codes::NOT_FOUND, "gone")));
        assert_eq!(failed.unwrap_err().code(), codes::NOT_FOUND);
        cache.get_or_build(key(2), || Ok(carried("a"))).unwrap();
        assert_eq!((cache.hits(), cache.misses()), (0, 2));
        assert!(lock(&cache.entries).building.is_empty());
    }

    #[test]
    fn reads_of_one_key_at_the_same_time_build_it_once() {
        let cache = CarryCache::default();
        let (started, first_builds) = mpsc::channel();
        let (go, may_end) = mpsc::channel::<()>();
        std::thread::scope(|scope| {
            let first = scope.spawn(|| {
                cache
                    .get_or_build(key(2), move || {
                        started.send(()).unwrap();
                        may_end.recv().unwrap();
                        Ok(carried("a"))
                    })
                    .unwrap()
            });
            first_builds.recv().unwrap();
            let second = scope.spawn(|| {
                cache
                    .get_or_build(key(2), || panic!("the second read built it again"))
                    .unwrap()
            });
            // The build in progress is held by the list, the first read and, once it waits, the second one.
            while lock(&cache.entries)
                .building
                .first()
                .is_some_and(|(_, slot)| Arc::strong_count(slot) < 3)
            {
                std::thread::yield_now();
            }
            cache
                .get_or_build(key(3), || Ok(carried("b")))
                .expect("another key does not wait");
            go.send(()).unwrap();
            assert!(Arc::ptr_eq(&first.join().unwrap(), &second.join().unwrap()));
        });
        assert_eq!((cache.hits(), cache.misses()), (1, 2));
    }

    #[test]
    fn a_read_that_waited_for_a_failed_build_builds_for_itself() {
        let cache = CarryCache::default();
        let slot = lock(&cache.entries).slot(&key(2));
        let failing = lock(&slot);
        std::thread::scope(|scope| {
            let waiting = scope.spawn(|| cache.get_or_build(key(2), || Ok(carried("a"))));
            while Arc::strong_count(&slot) < 3 {
                std::thread::yield_now();
            }
            drop(failing);
            waiting.join().unwrap().unwrap();
        });
        assert_eq!((cache.hits(), cache.misses()), (0, 1));
        assert!(cache.get(&key(2)).is_some());
    }

    #[test]
    fn a_weighted_cache_stays_under_its_weight() {
        let cache: MergeCache<usize, Vec<u8>> = MergeCache::weighted(100, 10, Vec::len);
        let put = |n: usize, bytes: usize| cache.get_or_build(n, || Ok(vec![0; bytes])).unwrap();
        put(1, 4);
        put(2, 4);
        put(1, 0);
        put(3, 4);
        assert!(cache.get(&2).is_none(), "the least recently used one left");
        assert!(cache.get(&1).is_some() && cache.get(&3).is_some());
        assert_eq!(put(4, 11).len(), 11);
        assert!(cache.get(&4).is_none(), "a value above the bound is kept");
        assert!(
            cache.get(&1).is_some() && cache.get(&3).is_some(),
            "a value above the bound pushed the others out"
        );
        cache.insert(1, vec![0; 6]);
        assert_eq!(lock(&cache.entries).weight, 10);
    }

    #[test]
    fn a_full_cache_lets_the_least_recently_used_carry_go() {
        let cache = CarryCache::default();
        for n in 0..CARRY_CACHE_ENTRIES {
            cache.get_or_build(key(n), || Ok(carried("a"))).unwrap();
        }
        cache
            .get_or_build(key(0), || panic!("the first carry left too early"))
            .unwrap();
        cache
            .get_or_build(key(CARRY_CACHE_ENTRIES), || Ok(carried("a")))
            .unwrap();
        cache
            .get_or_build(key(0), || panic!("the most recently read carry left"))
            .unwrap();
        let merges = Cell::new(0);
        cache
            .get_or_build(key(1), || {
                merges.set(1);
                Ok(carried("a"))
            })
            .unwrap();
        assert_eq!(merges.get(), 1, "the least recently used carry stayed");
        assert_eq!(lock(&cache.entries).held.len(), CARRY_CACHE_ENTRIES);
    }
}
