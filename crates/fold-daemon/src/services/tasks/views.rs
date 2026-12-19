use std::cmp::Reverse;
use std::collections::{BTreeMap, BTreeSet};

use fold_core::claims::is_stale;
use fold_core::container::{FlowTestState, flow_test_state};
use fold_core::events::types;
use fold_core::reviews::ProposalStanding;
use fold_core::reviews::checks::{Purpose, Stage};
use fold_core::status::status_reason;
use fold_core::tasks::areas::{FeedbackReader, areas_conflict, feedback_readers};
use fold_core::tasks::dag::Dag;
use fold_core::tasks::holds::held_back_by;
use fold_core::{
    AgentName, AreaName, ChangesetId, CheckRunId, ChecklistName, DependencyOrigin, Event, HoldMark,
    LabelName, ProposalId, RevisionId, TaskId, TaskKind, TaskStatus, TaskTitle, Timestamp,
    WorkerName, WorkspaceId,
};
use fold_store::reviews::checks::{self, CheckRunRow};
use fold_store::reviews::{self, ProposalSummary, ReviewEntry};
use fold_store::tasks::checklists::{self, ItemContent};
use fold_store::tasks::claims;
use fold_store::tasks::flow_tests::FlowTestRow;
use fold_store::tasks::reopens::{self, TaskReopen};
use fold_store::tasks::reports;
use fold_store::tasks::{self, BoardSnapshot, EdgeRow, TaskRow};
use fold_store::workspaces::{self, Checkpoint};
use fold_store::{SqliteConnection, StoreError, agents, events};

pub use fold_store::tasks::{ChecklistCounts, TaskRef};

use super::attention::{AttentionItem, attention, attention_in, stalled_tasks};
use super::reopen::items_a_reopen_unticks;
use super::{
    ChecklistItemView, ClaimView, HumanReviewMark, LabelView, REPORT_LIMIT, ReportView, TaskError,
    TaskService, TaskView, area_labels, claim_to_send_back, label_view, task_not_found, view,
};
use crate::live::LiveCheckRun;
use crate::services::agents::named_area;
use crate::services::reviews::{ProposalPlan, proposal_plans};

/// How many Done cards the board returns: the most recently completed ones. The Done column's `total` counts them all.
pub const BOARD_DONE_LIMIT: usize = 20;

/// How many history rows a task read returns.
pub const HISTORY_LIMIT: usize = 50;

/// The live task workspace as the task shows it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct WorkspaceInfo {
    /// Relative to the project root.
    pub directory: String,
    pub base: RevisionId,
    pub main: RevisionId,
    /// How many revisions main moved since `base`.
    pub behind: u32,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ChangesetSummary {
    pub id: ChangesetId,
    pub message: String,
    pub created_at: Timestamp,
}

/// The newest proposal of the task that is open or integrated.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TaskProposal {
    pub id: ProposalId,
    pub title: String,
    pub standing: ProposalStanding,
    /// The worker that holds the unreleased review claim.
    pub review_claim: Option<String>,
    /// The files the current version changes.
    pub files: u32,
    pub version: u32,
    /// The integration checks of the current version failed.
    pub checks_failed: bool,
    /// The current version changes `fold-checks.toml` against its base.
    pub changes_checks_file: bool,
    /// Newest first.
    pub reviews: Vec<ReviewEntry>,
}

/// The integration that published the task's proposal.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TaskIntegration {
    pub revision: RevisionId,
    pub proposal: ProposalId,
    /// A worker name or `human:<name>`.
    pub by: String,
    pub at: Timestamp,
    /// The Git commit the revision became; `None` until it is written.
    pub commit: Option<String>,
}

/// The last tracked edit in the task's live workspace.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Activity {
    /// The file, when exactly one is changed.
    pub path: Option<String>,
    pub at: Timestamp,
}

/// The proposal pill of a board card.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CardProposal {
    pub id: ProposalId,
    pub standing: ProposalStanding,
    /// The highest version number.
    pub version: u32,
    /// The integration checks of the current version failed.
    pub checks_failed: bool,
    /// The revision an integrated proposal became.
    pub revision: Option<RevisionId>,
    /// The review plan the open proposal waits in.
    pub review_plan: Option<ProposalPlan>,
    /// The worker that holds the unreleased review claim.
    pub review_claim: Option<String>,
}

/// A check run in progress for a board card's task, read from the store so it holds after a daemon restart.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct CardCheckRun {
    pub run: CheckRunId,
    pub stage: Stage,
    pub purpose: Purpose,
    /// The proposal the run checks, or whose next version it makes; `None` for a `check` or `create_proposal` run.
    pub proposal: Option<ProposalId>,
    pub started_at: Timestamp,
}

impl CardCheckRun {
    fn of(run: &CheckRunRow) -> Self {
        Self {
            run: run.id,
            stage: run.stage,
            purpose: run.purpose,
            proposal: run.proposal,
            started_at: run.created_at,
        }
    }
}

/// The running run of each task: the newest integration-stage run, else the newest proposal-stage run, as a task can have one of each at once.
fn running_by_task(runs: &[CheckRunRow]) -> BTreeMap<TaskId, CardCheckRun> {
    let mut by_task: BTreeMap<TaskId, CardCheckRun> = BTreeMap::new();
    for run in runs {
        let Some(task) = run.task else {
            continue;
        };
        let replace = by_task
            .get(&task)
            .is_none_or(|kept| kept.stage != Stage::Integration || run.stage == Stage::Integration);
        if replace {
            by_task.insert(task, CardCheckRun::of(run));
        }
    }
    by_task
}

/// A checklist item with the title and status of the task it links.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DetailItem {
    pub item: ChecklistItemView,
    pub linked: Option<TaskRef>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DetailChecklist {
    pub name: ChecklistName,
    pub items: Vec<DetailItem>,
}

/// One end of an edge as the task at the other end sees it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DetailEdge {
    pub task: TaskRef,
    pub origin: DependencyOrigin,
}

/// Everything one task shows, with public ids only.
#[derive(Debug, Clone, PartialEq)]
pub struct TaskDetail {
    pub task: TaskView,
    pub checklists: Vec<DetailChecklist>,
    pub progress: ChecklistCounts,
    /// The tasks this task needs.
    pub needs: Vec<DetailEdge>,
    /// The tasks that need this task.
    pub needed_by: Vec<DetailEdge>,
    pub claim: Option<ClaimView>,
    pub workspace: Option<WorkspaceId>,
    pub attention: Vec<AttentionItem>,
    /// When the human review mark was last set: the time of the newest `task.human_review_set` event. `None` without a mark.
    pub human_review_set_at: Option<Timestamp>,
    /// The held tasks upstream of this one, directly or through open prerequisites, sorted by id; empty when none. Calculated on each read, never stored.
    pub held_by: Vec<TaskId>,
    /// The rule of the status calculation that decided the status, named with the ids it used, and the tasks of `held_by`.
    pub status_reason: String,
    pub workspace_info: Option<WorkspaceInfo>,
    pub activity: Option<Activity>,
    /// See [`TaskService::edits_after_version`].
    pub edits_after_version: Option<bool>,
    /// See [`TaskService::check_run`].
    pub check_run: Option<LiveCheckRun>,
    /// Of the live workspace, or of the latest one when none is live; newest first.
    pub changesets: Vec<ChangesetSummary>,
    /// Of the live workspace, or of the latest one when none is live; pruned ones left out, newest first.
    pub checkpoints: Vec<Checkpoint>,
    pub proposal: Option<TaskProposal>,
    pub integration: Option<TaskIntegration>,
    /// The task worker's reports on a task without a proposal, newest first, at most [`REPORT_LIMIT`]; the first is the open one while the task waits for a lead check.
    pub reports: Vec<ReportView>,
    /// Every reopen of the task, newest first.
    pub reopens: Vec<TaskReopen>,
    /// The task's newest [`HISTORY_LIMIT`] events, newest first.
    pub history: Vec<Event>,
    /// The task can be put on hold or get a new hold reason now: it is not archived and no agent has started it (`policy::can_hold_task`). Who may set it is decided by the command.
    pub hold_allowed: bool,
    /// The checks of a send-back to To-do on the task's state pass now. Who may send it back is decided by the command.
    pub send_back_allowed: bool,
    /// The checks of a reopen on the task's state pass now. Who may reopen it is decided by the command.
    pub reopen_allowed: bool,
    /// The task is a feature parent: it is Done only after a flow test passed.
    pub feature: bool,
    /// Flow tests, newest first, independent of the current feature mark.
    pub flow_tests: Vec<FlowTestRow>,
    /// See [`BoardCard::flow_test_state`].
    pub flow_test_state: Option<FlowTestState>,
    /// The files or folders the task is expected to change, in the planner's order.
    pub expected_paths: Vec<String>,
}

/// The task graph as `graph` reads it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TaskGraph {
    pub tasks: Vec<GraphTask>,
    /// Every Done task that is not archived, also when `tasks` leaves them out.
    pub done_count: usize,
}

/// One node of the task graph.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct GraphTask {
    pub id: TaskId,
    pub title: TaskTitle,
    pub status: TaskStatus,
    pub blocked: bool,
    pub kind: TaskKind,
    pub labels: Vec<LabelView>,
    /// Every direct prerequisite, Done or not.
    pub needs: Vec<TaskId>,
    pub holder: Option<WorkerName>,
    /// `None` while the task is not on hold.
    pub hold: Option<HoldMark>,
    /// See [`TaskDetail::held_by`].
    pub held_by: Vec<TaskId>,
    /// The task is a feature parent.
    pub feature: bool,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct BoardCard {
    pub id: TaskId,
    pub owner: Option<tasks::candidates::TaskOwner>,
    pub title: TaskTitle,
    pub status: TaskStatus,
    pub blocked: bool,
    pub kind: TaskKind,
    /// The note of the task worker's open report on a task without a proposal: the card waits for a lead check.
    pub report: Option<String>,
    pub labels: Vec<LabelView>,
    /// The labels hold two or more areas' labels, as [`TaskView::areas_conflict`] says.
    pub areas_conflict: bool,
    pub checklist: ChecklistCounts,
    /// Every direct prerequisite.
    pub needs: Vec<TaskId>,
    /// The direct prerequisites that are not Done.
    pub blocked_by: Vec<TaskId>,
    /// How many direct dependents that are not Done wait for this task; 0 once it is Done.
    pub blocks: u32,
    pub holder: Option<WorkerName>,
    pub workspace: Option<WorkspaceId>,
    pub human_review: Option<HumanReviewMark>,
    /// `None` while the task is not on hold.
    pub hold: Option<HoldMark>,
    /// See [`TaskDetail::held_by`].
    pub held_by: Vec<TaskId>,
    /// How many messages name the task.
    pub messages: u32,
    pub completed_at: Option<Timestamp>,
    pub attention: Vec<AttentionItem>,
    pub proposal: Option<CardProposal>,
    pub activity: Option<Activity>,
    /// See [`TaskService::edits_after_version`].
    pub edits_after_version: Option<bool>,
    /// The check run in progress for the task, as the store holds it; `None` while none goes.
    pub check_run: Option<CardCheckRun>,
    /// The flow test state of a feature parent by [`flow_test_state`]; `None` for any other task and for a feature parent with a child that is not Done.
    pub flow_test_state: Option<FlowTestState>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct BoardColumn {
    pub status: TaskStatus,
    pub cards: Vec<BoardCard>,
    /// Every matching task with this status; more than `cards.len()` only in a Done column cut at [`BOARD_DONE_LIMIT`].
    pub total: u32,
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub enum BoardGoal {
    #[default]
    All,
    Unassigned,
    Id(fold_core::GoalId),
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct BoardFilter {
    pub goal: BoardGoal,
    pub goal_version: Option<u32>,
    pub milestone: Option<fold_core::MilestoneId>,
}

impl BoardFilter {
    fn matches(self, owner: Option<tasks::candidates::TaskOwner>) -> bool {
        let Some(owner) = owner else {
            return !matches!(self.goal, BoardGoal::Id(_))
                && self.goal_version.is_none()
                && self.milestone.is_none();
        };
        (self.goal == BoardGoal::All || self.goal == BoardGoal::Id(owner.goal))
            && self.goal_version.is_none_or(|v| v == owner.goal_version)
            && self.milestone.is_none_or(|id| id == owner.milestone)
    }
}

/// The five columns in board order.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Board {
    pub columns: Vec<BoardColumn>,
    /// All scopes on unarchived tasks, including cards outside this filter or the Done limit.
    pub ownership: BTreeSet<tasks::candidates::TaskOwner>,
}

fn standing(summary: &ProposalSummary) -> ProposalStanding {
    ProposalStanding::of(summary.integrated, summary.conflicted, summary.verdict)
}

/// Whether the checks of a command pass now: a refusal is a no, and a failed read stays an error.
fn passes<T>(check: Result<T, TaskError>) -> Result<bool, TaskError> {
    match check {
        Ok(_) => Ok(true),
        Err(TaskError::Fold(_)) => Ok(false),
        Err(error) => Err(error),
    }
}

fn counts_of(items: &[checklists::ItemRow]) -> ChecklistCounts {
    let mut counts = ChecklistCounts::default();
    for item in items {
        let done = u32::from(item.done_at.is_some());
        match item.content {
            ItemContent::Step(_) => {
                counts.steps_total += 1;
                counts.steps_done += done;
            }
            ItemContent::Linked(_) => {
                counts.linked_total += 1;
                counts.linked_done += done;
            }
        }
    }
    counts
}

fn total(count: usize) -> u32 {
    u32::try_from(count).unwrap_or(u32::MAX)
}

/// Read models shared by the MCP tools and the HTTP routes.
impl TaskService {
    /// One task with its checklists, both directions of its edges, its claim and its live workspace, read in one transaction. An archived task is found too. The lease is read only when the task has a claim, so a task without one stays readable under an invalid configuration.
    pub async fn get_view(&self, id: TaskId) -> Result<TaskDetail, TaskError> {
        let now = self.clock.now();
        let mut tx = self.store.read().begin().await.map_err(StoreError::from)?;
        let row = tasks::fetch(&mut tx, id)
            .await?
            .ok_or_else(|| task_not_found(id))?;
        let labels = tasks::labels_for_conn(&mut tx, id).await?;
        let areas = area_labels(&mut tx).await?;
        let names = checklists::checklists(&mut tx, id).await?;
        let items = checklists::items(&mut tx, id).await?;
        let edges = tasks::edges_of(&mut tx, id).await?;
        let claim = claims::unreleased_for_task(&mut *tx, id).await?;
        let loaded = tasks::load_facts(&mut tx, &[id])
            .await?
            .pop()
            .ok_or_else(|| task_not_found(id))?;
        let feature = loaded.container.feature;
        let state = flow_test_state(&loaded.container);
        let facts = loaded.facts;
        let expected_paths = tasks::expected_paths(&mut tx, id).await?;
        let flow_tests = if loaded.container.newest_flow_test.is_some() {
            tasks::flow_tests::list(&mut tx, id, state).await?
        } else {
            Vec::new()
        };
        let live = workspaces::live_task_workspace(&mut *tx, id).await?;
        let workspace = live.as_ref().map(|row| row.id);
        let main = workspaces::main_head(&mut *tx).await?;
        let info = match (&live, main) {
            (Some(live), Some(main)) => Some(WorkspaceInfo {
                directory: live.path.clone(),
                base: live.base,
                main,
                behind: main.number().saturating_sub(live.base.number()),
            }),
            _ => None,
        };
        let latest = match &live {
            Some(_) => None,
            None => workspaces::latest_task_workspace(&mut *tx, id).await?,
        };
        let changesets = match live.as_ref().or(latest.as_ref()) {
            Some(row) => workspaces::list_changesets(&mut *tx, row.id)
                .await?
                .into_iter()
                .rev()
                .map(|changeset| ChangesetSummary {
                    id: changeset.id,
                    message: changeset.message,
                    created_at: changeset.created_at,
                })
                .collect(),
            None => Vec::new(),
        };
        let checkpoints = match live.as_ref().or(latest.as_ref()) {
            Some(row) => {
                let mut checkpoints = workspaces::list_checkpoints(&mut *tx, row.id, false).await?;
                checkpoints.reverse();
                checkpoints
            }
            None => Vec::new(),
        };
        let hold_allowed = row.archived_at.is_none()
            && fold_core::policy::can_hold_task(&fold_core::policy::TaskStart {
                status: row.status,
                claimed: claim.is_some(),
                workspace: workspace.is_some(),
                open_proposal: reviews::open_for_task(&mut *tx, id).await?.is_some(),
            })
            .is_ok();
        let send_back_allowed = passes(claim_to_send_back(&mut tx, id).await)?;
        let reopen_allowed = passes(items_a_reopen_unticks(&mut tx, id).await)?;
        let summary = reviews::proposal_summaries(&mut tx, Some(id)).await?.pop();
        let integration = summary.as_ref().and_then(|summary| {
            summary.integration.as_ref().map(|record| TaskIntegration {
                revision: record.revision,
                proposal: summary.id,
                by: record.actor.clone(),
                at: record.at,
                commit: record.commit.clone(),
            })
        });
        let proposal = match summary {
            Some(summary) => Some(TaskProposal {
                standing: standing(&summary),
                title: summary.title.clone(),
                review_claim: summary.review_claim.clone(),
                files: summary.files,
                version: summary.version,
                checks_failed: summary.checks_failed,
                changes_checks_file: summary.changes_checks_file,
                reviews: reviews::review_entries(&mut tx, summary.id).await?,
                id: summary.id,
            }),
            None => None,
        };
        let reports = reports::for_task(&mut *tx, id, REPORT_LIMIT)
            .await?
            .into_iter()
            .map(ReportView::from)
            .collect();
        let reopens = reopens::list_for_task(&mut *tx, id).await?;
        let history = events::newest_for_task(&mut *tx, id, HISTORY_LIMIT).await?;
        let human_review_set_at = match row.human_review {
            Some(_) => {
                events::newest_at_for_task(&mut *tx, id, types::TASK_HUMAN_REVIEW_SET).await?
            }
            None => None,
        };

        let needs: Vec<(TaskId, DependencyOrigin)> = edges
            .iter()
            .filter(|edge| edge.task == id)
            .map(|edge| (edge.needs, edge.origin))
            .collect();
        let needed_by: Vec<(TaskId, DependencyOrigin)> = edges
            .iter()
            .filter(|edge| edge.needs == id)
            .map(|edge| (edge.task, edge.origin))
            .collect();
        let mut related: BTreeSet<TaskId> = needs.iter().chain(&needed_by).map(|e| e.0).collect();
        related.extend(items.iter().filter_map(|item| match item.content {
            ItemContent::Linked(child) => Some(child),
            ItemContent::Step(_) => None,
        }));
        let related: Vec<TaskId> = related.into_iter().collect();
        let refs: BTreeMap<TaskId, TaskRef> = tasks::task_refs(&mut tx, &related)
            .await?
            .into_iter()
            .map(|task| (task.id, task))
            .collect();
        let stalled = stalled_tasks(self.live.as_ref());
        let attention = attention_in(&mut tx, &[id], &stalled)
            .await?
            .remove(&id)
            .unwrap_or_default();
        let all_tasks = tasks::list_conn(&mut tx, false).await?;
        let all_edges = tasks::edges_conn(&mut tx).await?;
        let held_by = held_by_of(&all_tasks, &all_edges)
            .remove(&id)
            .unwrap_or_default();
        tx.commit().await.map_err(StoreError::from)?;
        if let Some(row) = &live {
            self.scan_waiting(row.id, row.state).await;
        }

        let edge = |(task, origin): &(TaskId, DependencyOrigin)| {
            refs.get(task).map(|task| DetailEdge {
                task: task.clone(),
                origin: *origin,
            })
        };
        let progress = counts_of(&items);
        let mut checklists: Vec<DetailChecklist> = names
            .into_iter()
            .map(|name| DetailChecklist {
                name,
                items: Vec::new(),
            })
            .collect();
        for item in items {
            let linked = match item.content {
                ItemContent::Linked(child) => refs.get(&child).cloned(),
                ItemContent::Step(_) => None,
            };
            if let Some(list) = checklists
                .iter_mut()
                .find(|list| list.name == item.checklist)
            {
                list.items.push(DetailItem {
                    item: item.into(),
                    linked,
                });
            }
        }
        let claim = match claim {
            Some(claim) => Some(ClaimView {
                task: id,
                stale: is_stale(claim.renewed_at, now, self.lease_minutes().await?),
                holder: claim.worker,
                acquired_at: claim.acquired_at,
                renewed_at: claim.renewed_at,
            }),
            None => None,
        };
        let activity = self.activity_of(
            workspace,
            live.as_ref().and_then(|w| w.last_activity_at),
            live.as_ref().map(|w| w.created_at),
        );
        let open = proposal
            .as_ref()
            .filter(|p| p.standing != ProposalStanding::Integrated)
            .map(|p| p.id);
        let edits_after_version = self.edits_after_version(workspace, open);
        let check_run = self.check_run(workspace);
        let status_reason = with_holds(status_reason(&facts, workspace, open), &held_by);
        Ok(TaskDetail {
            task: view(row, labels, &areas),
            checklists,
            progress,
            needs: needs.iter().filter_map(edge).collect(),
            needed_by: needed_by.iter().filter_map(edge).collect(),
            claim,
            workspace,
            attention,
            human_review_set_at,
            held_by,
            status_reason,
            workspace_info: info,
            activity,
            edits_after_version,
            check_run,
            changesets,
            checkpoints,
            proposal,
            integration,
            reports,
            reopens,
            history,
            hold_allowed,
            send_back_allowed,
            reopen_allowed,
            feature,
            flow_tests,
            flow_test_state: state,
            expected_paths,
        })
    }

    /// Scans an active workspace that has no live entry yet, because its first scan still waits for its watch group after the project opened. The scan publishes `workspace.changed`, so a reader of the event stream gets the working changes instead of an empty list until the group comes.
    async fn scan_waiting(&self, workspace: WorkspaceId, state: workspaces::WorkspaceState) {
        let Some(live) = &self.live else {
            return;
        };
        if state != workspaces::WorkspaceState::Active || live.get(workspace).is_some() {
            return;
        }
        if let Err(error) = live.attach(workspace).await {
            tracing::warn!(workspace = %workspace, code = error.log_code(), "the first scan for the task read failed; the watch group scans it later");
        }
    }

    /// The last edit of a live workspace: the time from the live state when it holds the workspace, else the stored column, and the file when the live state names exactly one changed. `None` for a workspace without an edit: its last activity starts at its creation, `created`, and only a scan that sees an edit moves it.
    fn activity_of(
        &self,
        workspace: Option<WorkspaceId>,
        stored: Option<Timestamp>,
        created: Option<Timestamp>,
    ) -> Option<Activity> {
        let live = workspace.and_then(|id| self.live.as_ref()?.get(id));
        let at = live.as_ref().map(|w| w.view.last_activity_at).or(stored)?;
        if created.is_some_and(|created| at <= created) {
            return None;
        }
        let path = live.and_then(|w| match w.view.files.as_slice() {
            [only] => Some(only.path.clone()),
            _ => None,
        });
        Some(Activity { path, at })
    }

    /// Whether the files of the live workspace differ from the tree of the open proposal's newest version and, after a reviewer's version, from the tree of the author's own newest version, as the live state compared them on its last scan: content, never times, so an automatic checkpoint of unchanged files is no edit. `None` without an open proposal, or while the live state does not hold the workspace or has not compared it with that proposal.
    fn edits_after_version(
        &self,
        workspace: Option<WorkspaceId>,
        open: Option<ProposalId>,
    ) -> Option<bool> {
        let open = open?;
        let live = workspace.and_then(|id| self.live.as_ref()?.get(id))?;
        if live.view.proposal != Some(open) {
            return None;
        }
        live.view.edits_after_version
    }

    /// The check run that goes in the live workspace, as the live state holds it. `None` while no run goes, and while the live state does not hold the workspace.
    fn check_run(&self, workspace: Option<WorkspaceId>) -> Option<LiveCheckRun> {
        let live = workspace.and_then(|id| self.live.as_ref()?.get(id))?;
        live.view.check_run
    }

    /// The readers a human's feedback on the task goes to, the default first, as [`feedback_readers`] chooses them, read in one read transaction.
    pub async fn readers(&self, id: TaskId) -> Result<Vec<FeedbackReader>, TaskError> {
        let mut tx = self.store.read().begin().await.map_err(StoreError::from)?;
        tasks::fetch(&mut tx, id)
            .await?
            .ok_or_else(|| task_not_found(id))?;
        let readers = readers_in(&mut tx, id).await?;
        tx.commit().await.map_err(StoreError::from)?;
        Ok(readers)
    }

    /// The tasks that are not archived, in number order, with their direct prerequisites and claim holders. Done tasks only when `include_done`; `done_count` counts them either way.
    pub async fn graph(&self, include_done: bool) -> Result<TaskGraph, TaskError> {
        self.graph_in(include_done, None).await
    }

    /// [`TaskService::graph`], or only the tasks that carry the label of the area `area` when it is given, with `done_count` counting the Done tasks of the area; `needs` still names a prerequisite outside it. An unknown area is `area_not_found`.
    pub async fn graph_in(
        &self,
        include_done: bool,
        area: Option<&AreaName>,
    ) -> Result<TaskGraph, TaskError> {
        let mut snapshot = tasks::board_snapshot(self.store.read()).await?;
        let mut held_by = held_by_of(&snapshot.tasks, &snapshot.edges);
        if let Some(name) = area {
            let label = named_area::<TaskError>(self.store.read(), name)
                .await?
                .label;
            let labels = &snapshot.labels;
            snapshot.tasks.retain(|row| {
                labels
                    .get(&row.id)
                    .is_some_and(|own| own.iter().any(|own| own.name == label))
            });
        }
        let needs = needs_by_task(&snapshot);
        let done_count = snapshot
            .tasks
            .iter()
            .filter(|row| row.status == TaskStatus::Done)
            .count();
        let tasks = std::mem::take(&mut snapshot.tasks)
            .into_iter()
            .filter(|row| include_done || row.status != TaskStatus::Done)
            .map(|row| GraphTask {
                needs: needs.get(&row.id).cloned().unwrap_or_default(),
                labels: labels_of(&mut snapshot, row.id),
                holder: snapshot.holders.remove(&row.id),
                id: row.id,
                title: row.title,
                status: row.status,
                blocked: row.blocked,
                kind: row.kind,
                hold: row.hold,
                held_by: held_by.remove(&row.id).unwrap_or_default(),
                feature: false,
            })
            .collect();
        let mut tasks: Vec<GraphTask> = tasks;
        let ids: Vec<TaskId> = tasks.iter().map(|task| task.id).collect();
        let mut conn = self
            .store
            .read()
            .acquire()
            .await
            .map_err(StoreError::from)?;
        let features: BTreeSet<TaskId> = tasks::load_facts(&mut conn, &ids)
            .await?
            .into_iter()
            .filter(|loaded| loaded.container.feature)
            .map(|loaded| loaded.task)
            .collect();
        for task in &mut tasks {
            task.feature = features.contains(&task.id);
        }
        Ok(TaskGraph { tasks, done_count })
    }

    /// The five columns in board order. Backlog to Review hold every task in number order; Done holds the [`BOARD_DONE_LIMIT`] most recently completed tasks, newest first, and counts the rest in `total`.
    pub async fn board(&self) -> Result<Board, TaskError> {
        self.board_in(BoardFilter::default()).await
    }

    /// Apply ownership to cards and column totals, never to the graph that determines their status, holds and dependencies.
    pub async fn board_in(&self, filter: BoardFilter) -> Result<Board, TaskError> {
        let mut snapshot = tasks::board_snapshot(self.store.read()).await?;
        let mut conn = self
            .store
            .read()
            .acquire()
            .await
            .map_err(StoreError::from)?;
        let areas = area_labels(&mut conn).await?;
        let mut plans = proposal_plans(&mut conn).await?;
        let mut running = running_by_task(&checks::running_runs(&mut *conn).await?);
        let mut flow_states: BTreeMap<TaskId, FlowTestState> = tasks::feature_facts(&mut conn)
            .await?
            .into_iter()
            .filter_map(|loaded| Some((loaded.task, flow_test_state(&loaded.container)?)))
            .collect();
        drop(conn);
        let statuses: BTreeMap<TaskId, TaskStatus> = snapshot
            .tasks
            .iter()
            .map(|row| (row.id, row.status))
            .collect();
        let is_done = |task: &TaskId| statuses.get(task) == Some(&TaskStatus::Done);
        let needs = needs_by_task(&snapshot);
        let mut held_by = held_by_of(&snapshot.tasks, &snapshot.edges);
        let mut blocks: BTreeMap<TaskId, u32> = BTreeMap::new();
        for edge in &snapshot.edges {
            if !is_done(&edge.task) && !is_done(&edge.needs) {
                *blocks.entry(edge.needs).or_default() += 1;
            }
        }
        let mut ownership = BTreeSet::new();
        for &owner in snapshot.owners.values() {
            ownership.insert(owner);
        }
        if filter != BoardFilter::default() {
            snapshot
                .tasks
                .retain(|row| filter.matches(snapshot.owners.get(&row.id).copied()));
        }
        let ids: Vec<TaskId> = snapshot.tasks.iter().map(|row| row.id).collect();
        let stalled = stalled_tasks(self.live.as_ref());
        let mut attention = attention(&self.store, &ids, &stalled).await?;
        let mut columns: Vec<BoardColumn> = TaskStatus::ALL
            .iter()
            .map(|status| BoardColumn {
                status: *status,
                cards: Vec::new(),
                total: 0,
            })
            .collect();
        for row in std::mem::take(&mut snapshot.tasks) {
            let needs = needs.get(&row.id).cloned().unwrap_or_default();
            let labels = labels_of(&mut snapshot, row.id);
            let proposal = snapshot.proposals.get(&row.id).map(|summary| CardProposal {
                id: summary.id,
                standing: standing(summary),
                version: summary.version,
                checks_failed: summary.checks_failed,
                revision: summary.integration.as_ref().map(|record| record.revision),
                review_plan: plans.remove(&summary.id),
                review_claim: summary.review_claim.clone(),
            });
            let edits_after_version = self.edits_after_version(
                snapshot.workspaces.get(&row.id).copied(),
                proposal
                    .as_ref()
                    .filter(|p| p.standing != ProposalStanding::Integrated)
                    .map(|p| p.id),
            );
            let card = BoardCard {
                owner: snapshot.owners.get(&row.id).copied(),
                areas_conflict: card_areas_conflict(&labels, &areas),
                blocked_by: needs
                    .iter()
                    .filter(|need| !is_done(need))
                    .copied()
                    .collect(),
                needs,
                blocks: blocks.get(&row.id).copied().unwrap_or(0),
                labels,
                checklist: snapshot
                    .checklists
                    .get(&row.id)
                    .copied()
                    .unwrap_or_default(),
                holder: snapshot.holders.remove(&row.id),
                workspace: snapshot.workspaces.get(&row.id).copied(),
                human_review: row.human_review,
                hold: row.hold,
                held_by: held_by.remove(&row.id).unwrap_or_default(),
                messages: snapshot.messages.get(&row.id).copied().unwrap_or(0),
                completed_at: snapshot.completions.get(&row.id).copied(),
                proposal,
                edits_after_version,
                check_run: running.remove(&row.id),
                flow_test_state: flow_states.remove(&row.id),
                activity: {
                    let times = snapshot.activity.get(&row.id);
                    self.activity_of(
                        snapshot.workspaces.get(&row.id).copied(),
                        times.map(|t| t.last_activity_at),
                        times.map(|t| t.created_at),
                    )
                },
                attention: attention.remove(&row.id).unwrap_or_default(),
                report: snapshot.reports.remove(&row.id),
                id: row.id,
                title: row.title,
                status: row.status,
                blocked: row.blocked,
                kind: row.kind,
            };
            if let Some(column) = columns.iter_mut().find(|c| c.status == card.status) {
                column.cards.push(card);
            }
        }
        for column in &mut columns {
            column.total = total(column.cards.len());
            if column.status == TaskStatus::Done {
                column
                    .cards
                    .sort_by_key(|card| Reverse((card.completed_at, card.id)));
                column.cards.truncate(BOARD_DONE_LIMIT);
            }
        }
        Ok(Board { columns, ownership })
    }
}

/// The held tasks upstream of each task of `rows` that is not Done, as [`held_back_by`] calculates them over `edges`.
pub(super) fn held_by_of(rows: &[TaskRow], edges: &[EdgeRow]) -> BTreeMap<TaskId, Vec<TaskId>> {
    let dag = Dag::from_edges(edges.iter().map(|edge| (edge.task, edge.needs)));
    let held: BTreeSet<TaskId> = rows
        .iter()
        .filter(|row| row.hold.is_some())
        .map(|row| row.id)
        .collect();
    held_back_by(
        &dag,
        rows.iter()
            .map(|row| (row.id, row.status == TaskStatus::Done)),
        &held,
    )
}

/// `reason` with ", held through T-x" appended when `held_by` names a task, the ids joined by ", ".
fn with_holds(reason: String, held_by: &[TaskId]) -> String {
    if held_by.is_empty() {
        return reason;
    }
    let ids: Vec<String> = held_by.iter().map(ToString::to_string).collect();
    format!("{reason}, held through {}", ids.join(", "))
}

fn needs_by_task(snapshot: &BoardSnapshot) -> BTreeMap<TaskId, Vec<TaskId>> {
    let mut needs: BTreeMap<TaskId, Vec<TaskId>> = BTreeMap::new();
    for edge in &snapshot.edges {
        needs.entry(edge.task).or_default().push(edge.needs);
    }
    for list in needs.values_mut() {
        list.sort();
    }
    needs
}

fn card_areas_conflict(labels: &[LabelView], areas: &[(AreaName, LabelName)]) -> bool {
    let names: Vec<LabelName> = labels.iter().map(|label| label.name.clone()).collect();
    areas_conflict(&names, areas)
}

fn labels_of(snapshot: &mut BoardSnapshot, task: TaskId) -> Vec<LabelView> {
    snapshot
        .labels
        .remove(&task)
        .unwrap_or_default()
        .into_iter()
        .map(label_view)
        .collect()
}

/// The readers of a human's feedback on `task`, read on `conn`: the task listing and the feedback send choose them from the same rows.
pub(crate) async fn readers_in(
    conn: &mut SqliteConnection,
    task: TaskId,
) -> Result<Vec<FeedbackReader>, StoreError> {
    let labels: Vec<LabelName> = tasks::labels_for_conn(conn, task)
        .await?
        .into_iter()
        .map(|label| label.name)
        .collect();
    let areas: Vec<_> = agents::list_areas(&mut *conn)
        .await?
        .into_iter()
        .map(|area| (area.name, area.label, area.lead))
        .collect();
    let holder = claims::unreleased_for_task(&mut *conn, task)
        .await?
        .map(|claim| claim.worker);
    let main_agents = main_agents(conn).await?;
    Ok(feedback_readers(
        holder.as_ref(),
        &labels,
        &areas,
        &main_agents,
    ))
}

/// The agents with the `main` tag, in the order `list_agents` reads them.
pub(super) async fn main_agents(conn: &mut SqliteConnection) -> Result<Vec<AgentName>, StoreError> {
    let main: BTreeSet<i64> = agents::all_tags(&mut *conn)
        .await?
        .into_iter()
        .filter(|(_, tag)| tag.is_main())
        .map(|(agent, _)| agent)
        .collect();
    Ok(agents::list_agents(&mut *conn)
        .await?
        .into_iter()
        .filter(|agent| main.contains(&agent.id))
        .map(|agent| agent.name)
        .collect())
}
