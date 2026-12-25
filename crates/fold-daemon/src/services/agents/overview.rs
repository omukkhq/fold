use std::collections::{BTreeSet, HashMap, HashSet};

use fold_core::claims::is_stale;
use fold_core::{
    AgentName, CheckpointId, Event, FoldError, MAIN_TAG, Presence, ProposalId, RevisionId, Tag,
    TaskId, Timestamp, WorkerName, WorkerState, WorkspaceId, codes, presence_of,
};
use fold_store::agents::{self, ClaimKind};
use fold_store::workspaces::WorkspaceState;
use fold_store::{StoreError, events};
use serde_json::json;

use super::presence::facts;
use super::{AgentError, AgentService};
use crate::live::LiveCheckRun;
use crate::push::PushReach;
use crate::services::tasks::{AttentionKind, stalled_tasks};

/// The most events one agent of the overview carries.
pub const MAX_OVERVIEW_EVENTS: usize = 50;

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct OverviewFilter {
    /// Only this agent; every agent when absent.
    pub agent: Option<AgentName>,
    /// How many of each agent's newest events to include, at most [`MAX_OVERVIEW_EVENTS`].
    pub events: usize,
    /// Only the agents the screens show: those without a worker process, those whose process is not stopped, the agents whose process stopped last, and those with a connected session or the `main` tag. Every agent otherwise. An `agent` the filter names is always read.
    pub current_only: bool,
}

/// What one agent and its workers are doing at the time of the read.
#[derive(Debug, Clone, PartialEq)]
pub struct AgentOverview {
    pub name: AgentName,
    pub tags: Vec<Tag>,
    pub presence: Presence,
    /// The newest call of any of the agent's sessions.
    pub last_call_at: Option<Timestamp>,
    /// How many of the agent's sessions are connected, with each omp main window that holds the main role before its first fold tool call connects it.
    pub open_session_count: u64,
    /// The connected sessions, oldest first.
    pub open_sessions: Vec<SessionSummary>,
    /// The `stalled` and `stale_claim` items of the tasks the agent's workers hold claims on, in worker and claim order.
    pub attention: Vec<AgentAttention>,
    /// The agent's worker, which holds its claims, workspaces and proposals.
    pub workers: Vec<WorkerOverview>,
    /// The newest events the agent's workers performed, newest first; empty unless the filter asks for events.
    pub events: Vec<Event>,
    /// The Claude Code process that fold supervises for the agent; `None` for an agent fold does not run, such as the main agent.
    pub process: Option<ProcessSummary>,
    /// How a notice to the agent would travel at the time of the read.
    pub push: PushReach,
}

/// The state of an agent's supervised process, and why it failed when it did.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ProcessSummary {
    pub state: WorkerState,
    pub failed_reason: Option<String>,
    pub last_error: Option<String>,
    /// Its turns fail without reaching the model, as [`fold_core::turn_errors::model_unreachable`] decides.
    pub model_unreachable: bool,
    /// The cause outside the worker its idle process's last turn waits for, which fold runs again once it has passed.
    pub waits_for: Option<fold_core::turn_waits::WaitReason>,
    /// The agent that parked the stopped process to wait for its go.
    pub parked_by: Option<AgentName>,
    /// See [`fold_store::agents::WorkerProcessRow::work_moved_on`].
    pub work_moved_on: bool,
}

/// A connected session of the agent. `cwd` is `None` for a session opened without a working directory.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SessionSummary {
    pub pid: i64,
    pub started_at: Timestamp,
    pub cwd: Option<String>,
}

/// One attention item of a task the agent holds a claim on, from the stall flag and the lease mark that the board reads too.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct AgentAttention {
    pub kind: AttentionKind,
    pub task: TaskId,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct WorkerOverview {
    pub name: WorkerName,
    pub last_call_at: Option<Timestamp>,
    /// The worker's last tool, followed by its task id when the call named one.
    pub activity: Option<String>,
    pub claims: Vec<ClaimSummary>,
    pub workspaces: Vec<WorkspaceSummary>,
    pub proposals: Vec<ProposalSummary>,
}

/// A claim the worker holds. `stale` is decided by the claim lease alone; a worker that holds a claim but makes no edits is stalled, which is a separate flag. `needs_person` says the lease sweeper marked it stale and the agent fold told of it let a window pass, or no agent can act on it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ClaimSummary {
    pub task: TaskId,
    pub kind: ClaimKind,
    pub acquired_at: Timestamp,
    pub renewed_at: Timestamp,
    pub stale: bool,
    pub needs_person: bool,
}

/// A task workspace in state `active` or `missing` that the worker owns, read from the workspace row's cached counts.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct WorkspaceSummary {
    pub ws: WorkspaceId,
    pub task: TaskId,
    pub state: WorkspaceState,
    pub base: RevisionId,
    pub changed_files: u32,
    pub last_activity_at: Option<Timestamp>,
    pub latest_checkpoint: Option<CheckpointId>,
    /// The check run that goes in the workspace, from the live state.
    pub check_run: Option<LiveCheckRun>,
}

/// An open proposal the worker wrote.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ProposalSummary {
    pub id: ProposalId,
    pub task: TaskId,
    pub title: String,
    pub conflicted: bool,
}

impl AgentService {
    /// Every agent in registration order, or the one agent of the filter, with presence calculated at the clock's time. All reads share one read transaction, so they see one state, and nothing is written.
    pub async fn overview(
        &self,
        filter: &OverviewFilter,
    ) -> Result<Vec<AgentOverview>, AgentError> {
        let lease_minutes = self.lease_minutes().await?;
        let now = self.clock.now();
        let mut tx = self.store.read().begin().await.map_err(StoreError::from)?;
        let mut rows = agents::list_agents(&mut *tx).await?;
        let current: Option<HashSet<i64>> = if filter.current_only && filter.agent.is_none() {
            Some(
                agents::list_current_agents(&mut tx)
                    .await?
                    .into_iter()
                    .map(|row| row.id)
                    .collect(),
            )
        } else {
            None
        };
        if let Some(name) = &filter.agent {
            rows.retain(|row| &row.name == name);
            if rows.is_empty() {
                return Err(FoldError::new(
                    codes::AGENT_NOT_FOUND,
                    format!("agent {name} does not exist"),
                )
                .with_details([("agent", json!(name.as_str()))])
                .with_hint("call list_agents to see the agents")
                .into());
            }
        }
        let tags = agents::all_tags(&mut *tx).await?;
        let mut workers = agents::all_workers(&mut *tx).await?;
        let mut sessions = agents::sessions_by_agent(&mut tx).await?;
        let mut open_rows = agents::open_sessions_by_agent(&mut *tx).await?;
        let claims = agents::held_claims(&mut *tx).await?;
        let workspaces = agents::owned_live_workspaces(&mut *tx).await?;
        let proposals = agents::open_proposals(&mut *tx).await?;
        // The current rows are the agents the screens show. An agent with a connected session or the `main` tag stays in them whatever its process did last, since `fld claude` and `fld doctor` read who is connected and who holds `main` from this list.
        let mut late = Vec::new();
        if let Some(current) = &current {
            rows.retain(|row| {
                let held = open_rows.contains_key(&row.id)
                    || tags
                        .iter()
                        .any(|(agent, tag)| *agent == row.id && tag.as_str() == MAIN_TAG);
                if current.contains(&row.id) {
                    return true;
                }
                if held {
                    late.push(row.name.clone());
                }
                held
            });
        }
        let process_rows = match &filter.agent {
            Some(name) => {
                agents::list_worker_processes_of_agents(&mut tx, std::slice::from_ref(name)).await?
            }
            None if current.is_some() => {
                let mut process_rows = agents::list_current_worker_processes(&mut tx).await?;
                if !late.is_empty() {
                    process_rows
                        .extend(agents::list_worker_processes_of_agents(&mut tx, &late).await?);
                }
                process_rows
            }
            None => agents::list_worker_processes(&mut tx).await?,
        };
        let mut processes: HashMap<i64, ProcessSummary> = process_rows
            .into_iter()
            .map(|row| {
                let waits_for = waits_for(&row);
                (
                    row.agent_id,
                    ProcessSummary {
                        state: row.state,
                        failed_reason: row.failed_reason,
                        last_error: row.last_error,
                        model_unreachable: fold_core::turn_errors::model_unreachable(
                            row.failed_turns,
                            row.state,
                        ),
                        waits_for,
                        parked_by: row.park.map(|park| park.by),
                        work_moved_on: row.work_moved_on,
                    },
                )
            })
            .collect();
        let limit = filter.events.min(MAX_OVERVIEW_EVENTS);
        let mut events_of = HashMap::new();
        if limit > 0 {
            for row in &rows {
                let events = events::newest_by_agent(&mut *tx, &row.name, limit).await?;
                events_of.insert(row.id, events);
            }
        }
        tx.commit().await.map_err(StoreError::from)?;
        let mut windows_of: HashMap<i64, u64> = HashMap::new();
        for row in &rows {
            self.load_lost(&row.name).await;
            if self.main_sessions.window_count(&row.name) > 0 {
                self.prune_main_windows(&row.name).await;
                let waiting = self.main_sessions.unconnected_windows(&row.name);
                windows_of.insert(row.id, u64::try_from(waiting).unwrap_or(u64::MAX));
            }
        }
        let stalled = stalled_tasks(self.live.as_ref());
        let mut tags_of: HashMap<i64, Vec<Tag>> = HashMap::new();
        for (agent_id, tag) in tags {
            tags_of.entry(agent_id).or_default().push(tag);
        }
        let mut claims_of: HashMap<i64, Vec<ClaimSummary>> = HashMap::new();
        for claim in claims {
            claims_of
                .entry(claim.worker_id)
                .or_default()
                .push(ClaimSummary {
                    task: claim.task,
                    kind: claim.kind,
                    acquired_at: claim.acquired_at,
                    renewed_at: claim.renewed_at,
                    stale: is_stale(claim.renewed_at, now, lease_minutes),
                    needs_person: claim.stale_needs_person,
                });
        }
        let mut workspaces_of: HashMap<i64, Vec<WorkspaceSummary>> = HashMap::new();
        for workspace in workspaces {
            workspaces_of
                .entry(workspace.worker_id)
                .or_default()
                .push(WorkspaceSummary {
                    ws: workspace.id,
                    task: workspace.task,
                    state: workspace.state,
                    base: workspace.base,
                    changed_files: workspace.changed_files,
                    last_activity_at: workspace.last_activity_at,
                    latest_checkpoint: workspace.latest_checkpoint,
                    check_run: self
                        .live
                        .as_ref()
                        .and_then(|live| live.get(workspace.id))
                        .and_then(|state| state.view.check_run),
                });
        }
        let mut proposals_of: HashMap<i64, Vec<ProposalSummary>> = HashMap::new();
        for proposal in proposals {
            proposals_of
                .entry(proposal.author_worker_id)
                .or_default()
                .push(ProposalSummary {
                    id: proposal.id,
                    task: proposal.task,
                    title: proposal.title,
                    conflicted: proposal.conflicted,
                });
        }
        workers.retain(|worker| worker.name.is_main());
        let mut workers_of: HashMap<i64, Vec<WorkerOverview>> = HashMap::new();
        for worker in workers {
            workers_of
                .entry(worker.agent_id)
                .or_default()
                .push(WorkerOverview {
                    last_call_at: worker.last_call_at,
                    activity: worker.activity,
                    claims: claims_of.remove(&worker.id).unwrap_or_default(),
                    workspaces: workspaces_of.remove(&worker.id).unwrap_or_default(),
                    proposals: proposals_of.remove(&worker.id).unwrap_or_default(),
                    name: worker.name,
                });
        }

        Ok(rows
            .into_iter()
            .map(|row| {
                let sessions = sessions.remove(&row.id).unwrap_or_default();
                let facts = facts(&sessions.open);
                let tags = tags_of.remove(&row.id).unwrap_or_default();
                let workers = workers_of.remove(&row.id).unwrap_or_default();
                AgentOverview {
                    presence: presence_of(now, &facts),
                    tags,
                    last_call_at: sessions.newest_call,
                    open_session_count: u64::try_from(facts.len())
                        .unwrap_or(u64::MAX)
                        .saturating_add(windows_of.remove(&row.id).unwrap_or_default()),
                    open_sessions: open_rows
                        .remove(&row.id)
                        .unwrap_or_default()
                        .into_iter()
                        .map(|session| SessionSummary {
                            pid: session.pid,
                            started_at: session.started_at,
                            cwd: session.cwd,
                        })
                        .collect(),
                    attention: agent_attention(&workers, &stalled),
                    workers,
                    events: events_of.remove(&row.id).unwrap_or_default(),
                    process: processes.remove(&row.id),
                    push: self.push.reach(&row.name),
                    name: row.name,
                }
            })
            .collect())
    }
}

/// The board's `stalled` and `stale_claim` items, narrowed to the claim each concerns: `stalled` to the implementation claim, whose workspace the stall job watches, and `stale_claim` to the stale claim that needs a person, so another worker's lapsed claim on the same task never shows here.
fn agent_attention(workers: &[WorkerOverview], stalled: &BTreeSet<TaskId>) -> Vec<AgentAttention> {
    let mut items = Vec::new();
    for claim in workers.iter().flat_map(|worker| &worker.claims) {
        let kinds = [
            (claim.kind == ClaimKind::Implementation && stalled.contains(&claim.task))
                .then_some(AttentionKind::Stalled),
            claim.needs_person.then_some(AttentionKind::StaleClaim),
        ];
        for kind in kinds.into_iter().flatten() {
            let item = AgentAttention {
                kind,
                task: claim.task,
            };
            if !items.contains(&item) {
                items.push(item);
            }
        }
    }
    items
}

/// The cause outside the worker that `row`'s idle process waits for, as every view shows it.
pub fn waits_for(row: &agents::WorkerProcessRow) -> Option<fold_core::turn_waits::WaitReason> {
    row.wait
        .as_ref()
        .filter(|_| fold_core::turn_waits::shows_wait(row.state))
        .map(|wait| wait.reason)
}
