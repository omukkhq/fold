use std::collections::BTreeSet;

use fold_core::assignment::{
    ASSIGNMENT_DECISIONS, AssignedProposal, AssignedReview, AssignedTask, AssignedWorker,
    AssignedWorkspace, AssignmentFacts, FailedRun, Finding, LeadFacts, LeadProposal, MainFacts,
    NextActor, QueuedStart, changed_contracts, newest_decisions, render,
};
use fold_core::reviews::checks::{RunState, Stage};
use fold_core::reviews::{Verdict, human_approval_standing};
use fold_core::stall::ProposalTurn;
use fold_core::{
    AgentName, CheckRunId, EventActor, ProposalId, Role, TaskId, TaskStatus, Timestamp, WorkerName,
};
use fold_store::agents::{self, WorkerProcessRow};
use fold_store::reviews::{self, ProposalState, checks};
use fold_store::tasks::claims::{self, ClaimTarget};
use fold_store::tasks::{candidates, goals};
use fold_store::{SqliteConnection, Store, StoreError, tasks, workspaces};

use super::{AgentError, AgentService};
use crate::services::tasks::open_milestones;

/// How many check runs of a reviewer's version the summary names.
const REVIEW_RUNS: usize = 5;

/// How many goals or plans one read of the main agent's summary takes at a time.
const MAIN_PAGE: u32 = 100;

/// The longest assignment summary in the first turn of a new session, in characters.
pub(crate) const TURN_SUMMARY_CHARS: usize = 2000;

impl AgentService {
    /// The assignment facts of the supervised worker `agent` at the clock's time; `None` for an agent fold does not supervise.
    pub async fn assignment(
        &self,
        agent: &AgentName,
    ) -> Result<Option<AssignmentFacts>, AgentError> {
        let mut conn = self
            .store
            .read()
            .acquire()
            .await
            .map_err(StoreError::from)?;
        let Some(row) = agents::find_worker_process(&mut conn, agent).await? else {
            return Ok(None);
        };
        drop(conn);
        Ok(Some(
            read_assignment(&self.store, &row, self.clock.now()).await?,
        ))
    }
}

/// What the turn that carries a summary tells in full itself: the proposals of the requested changes and failed integration checks it names, and the failed proposal check runs it names.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub(crate) struct Told {
    pub proposals: BTreeSet<ProposalId>,
    pub runs: BTreeSet<CheckRunId>,
}

impl Told {
    /// `facts` without what `self` names, so each fact reaches the agent once.
    fn leave_out(&self, facts: &mut AssignmentFacts) {
        let AssignmentFacts::TaskWorker(tasks) = facts else {
            return;
        };
        for task in tasks {
            if let Some(proposal) = task.proposal.as_mut() {
                proposal.told = self.proposals.contains(&proposal.id);
            }
            task.failed_runs.retain(|run| !self.runs.contains(&run.id));
        }
    }
}

/// What fold knows of the work of the worker of `row` at `now`, for its role, read in one snapshot of the read pool so every fact belongs to the same state.
pub(crate) async fn read_assignment(
    store: &Store,
    row: &WorkerProcessRow,
    now: Timestamp,
) -> Result<AssignmentFacts, AgentError> {
    let mut tx = store.read().begin().await.map_err(StoreError::from)?;
    let facts = match row.role {
        Role::TaskWorker => AssignmentFacts::TaskWorker(task_facts(&mut tx, row, now).await?),
        Role::Reviewer => AssignmentFacts::Reviewer(review_facts(&mut tx, row).await?),
        Role::AreaLead | Role::ReviewLead => AssignmentFacts::Lead(lead_facts(&mut tx, row).await?),
        Role::Main => AssignmentFacts::Main(main_facts(&mut tx).await?),
    };
    tx.commit().await.map_err(StoreError::from)?;
    Ok(facts)
}

/// The assignment facts of the worker of `row` at `now`; see [`read_assignment`]. The summary only saves the agent reads of its own, so a read that fails is logged by its code and leaves the summary out rather than failing the start or the hook.
pub(crate) async fn assignment_or_none(
    store: &Store,
    row: &WorkerProcessRow,
    now: Timestamp,
) -> Option<AssignmentFacts> {
    match read_assignment(store, row, now).await {
        Ok(facts) => Some(facts),
        Err(error) => {
            tracing::warn!(agent = %row.agent, code = error.log_code(), "could not read the assignment summary");
            None
        }
    }
}

/// The assignment summary of the worker of `row` at `now` in at most `budget` characters, without what the same turn tells in full (`told`), or `None` when [`assignment_or_none`] has no facts.
pub(crate) async fn assignment_text(
    store: &Store,
    row: &WorkerProcessRow,
    now: Timestamp,
    budget: usize,
    told: &Told,
) -> Option<String> {
    let mut facts = assignment_or_none(store, row, now).await?;
    told.leave_out(&mut facts);
    Some(render(&facts, budget))
}

/// Whether the claim holder `worker` is a worker of `agent`.
fn holds(worker: &WorkerName, agent: &AgentName) -> bool {
    worker.agent() == *agent
}

/// Whether the review actor `actor` is a worker of `agent`.
fn reviewed_by(actor: &EventActor, agent: &AgentName) -> bool {
    WorkerName::parse(actor.as_str()).is_ok_and(|worker| holds(&worker, agent))
}

async fn task_facts(
    conn: &mut SqliteConnection,
    row: &WorkerProcessRow,
    now: Timestamp,
) -> Result<Vec<AssignedTask>, AgentError> {
    let mut ids: BTreeSet<TaskId> = row.tasks.iter().copied().collect();
    for claim in claims::unreleased_of_agent(&mut *conn, row.agent_id).await? {
        if let ClaimTarget::Task(task) = claim.target {
            ids.insert(task);
        }
    }
    let turns: Vec<(TaskId, ProposalTurn)> = reviews::open_turns(&mut *conn)
        .await?
        .into_iter()
        .map(|open| {
            (
                open.task,
                ProposalTurn::of(open.changes_requested_at, open.flagged_at),
            )
        })
        .collect();
    let mut facts = Vec::new();
    for id in ids {
        let Some(task) = tasks::fetch(&mut *conn, id).await? else {
            continue;
        };
        if task.archived_at.is_some() || task.status == TaskStatus::Done {
            continue;
        }
        let claim_minutes = claims::unreleased_for_task(&mut *conn, id)
            .await?
            .filter(|claim| holds(&claim.worker, &row.agent))
            .map(|claim| {
                now.duration_since(claim.acquired_at)
                    .map_or(0, |elapsed| elapsed.as_secs() / 60)
            });
        let live = workspaces::live_task_workspace(&mut *conn, id).await?;
        let summary = reviews::proposal_summaries(&mut *conn, Some(id))
            .await?
            .into_iter()
            .find(|summary| !summary.integrated);
        let last_run = match &live {
            Some(workspace) => checks::last_finished_proposal_run(&mut *conn, workspace.id).await?,
            None => None,
        };
        let mut failed_runs = Vec::new();
        let mut proposal = None;
        let mut recorded_after_version = None;
        // A workspace run that is older than the open proposal's newest version and read another tree checked work that version replaced.
        let mut last_run_applies = true;
        if let Some(summary) = summary {
            let versions = reviews::list_versions(&mut *conn, summary.id).await?;
            if let (Some(run), Some(newest)) = (&last_run, versions.last()) {
                last_run_applies = run.created_at > newest.created_at || run.tree == newest.tree;
            }
            if let (Some(workspace), Some(newest)) = (&live, versions.last()) {
                // The newest tree fold recorded of the workspace: its latest checkpoint or the tree its latest check run read.
                let checkpoint = workspaces::latest_checkpoint(&mut *conn, workspace.id)
                    .await?
                    .map(|checkpoint| (checkpoint.created_at, checkpoint.tree));
                let checked = last_run.as_ref().map(|run| (run.created_at, run.tree));
                recorded_after_version = Some(
                    checkpoint
                        .max(checked)
                        .is_some_and(|(at, tree)| at > newest.created_at && tree != newest.tree),
                );
            }
            let runs = checks::runs_of_version(&mut *conn, id, summary.id, summary.version).await?;
            // The newest run of each stage tells whether the version passes it now.
            for stage in [Stage::Integration, Stage::Proposal] {
                if let Some(run) = runs.iter().find(|run| run.stage == stage)
                    && run.state == RunState::Failed
                {
                    failed_runs.push((run.id, run.stage));
                }
            }
            let turn = turns
                .iter()
                .find(|(task, _)| *task == id)
                .map_or(ProposalTurn::Others, |(_, turn)| *turn);
            proposal = Some(AssignedProposal {
                id: summary.id,
                version: summary.version,
                verdict: summary.verdict,
                checks_failed: summary.checks_failed,
                conflicted: summary.conflicted,
                turn,
                findings: findings(&mut *conn, summary.id, summary.version).await?,
                told: false,
            });
        }
        if let Some(run) = &last_run
            && last_run_applies
            && run.state == RunState::Failed
            && !failed_runs.iter().any(|(id, _)| *id == run.id)
        {
            failed_runs.push((run.id, run.stage));
        }
        failed_runs.sort_by(|(a, _), (b, _)| b.cmp(a));
        let mut failed = Vec::with_capacity(failed_runs.len());
        for (run, stage) in failed_runs {
            let checks = checks::list_results(&mut *conn, run, false)
                .await?
                .into_iter()
                .filter(|result| result.required && result.outcome.is_failure())
                .map(|result| result.check.unwrap_or_else(|| "setup".to_owned()))
                .collect();
            failed.push(FailedRun {
                id: run,
                stage,
                checks,
            });
        }
        facts.push(AssignedTask {
            id,
            title: task.title.as_str().to_owned(),
            kind: task.kind,
            claim_minutes,
            workspace: live.map(|workspace| AssignedWorkspace {
                id: workspace.id,
                base: workspace.base,
                recorded_after_version,
            }),
            proposal,
            failed_runs: failed,
            decisions: newest_decisions(task.description.as_str(), ASSIGNMENT_DECISIONS),
        });
    }
    Ok(facts)
}

/// The reviews of `version` that requested changes, one finding for each reviewer in the order of its first such review, with the ids of that reviewer's comments on the version.
async fn findings(
    conn: &mut SqliteConnection,
    proposal: ProposalId,
    version: u32,
) -> Result<Vec<Finding>, StoreError> {
    let reviews = reviews::list_reviews(&mut *conn, proposal).await?;
    let mut reviewers: Vec<&EventActor> = Vec::new();
    for review in &reviews {
        if review.version == version
            && review.verdict == Verdict::RequestChanges
            && !reviewers.contains(&&review.reviewer)
        {
            reviewers.push(&review.reviewer);
        }
    }
    if reviewers.is_empty() {
        return Ok(Vec::new());
    }
    let comments = reviews::list_comments(&mut *conn, proposal, Some(version)).await?;
    Ok(reviewers
        .into_iter()
        .map(|reviewer| Finding {
            version,
            reviewer: reviewer.to_string(),
            comments: comments
                .iter()
                .filter(|comment| {
                    comment.author == *reviewer && comment.verdict == Verdict::RequestChanges
                })
                .map(|comment| comment.id)
                .collect(),
        })
        .collect())
}

async fn review_facts(
    conn: &mut SqliteConnection,
    row: &WorkerProcessRow,
) -> Result<Vec<AssignedReview>, AgentError> {
    let mut ids: BTreeSet<ProposalId> = row.proposals.iter().copied().collect();
    let mut workers = Vec::new();
    for claim in claims::unreleased_of_agent(&mut *conn, row.agent_id).await? {
        if let ClaimTarget::Review { proposal, .. } = claim.target {
            ids.insert(proposal);
            workers.push((proposal, claim.worker_id));
        }
    }
    let mut facts = Vec::new();
    for id in ids {
        let Some(proposal) = reviews::get_proposal(&mut *conn, id).await? else {
            continue;
        };
        if proposal.state != ProposalState::Open {
            continue;
        }
        let version = proposal.current_version;
        let own_verdict = reviews::list_reviews(&mut *conn, id)
            .await?
            .into_iter()
            .filter(|review| {
                review.verdict != Verdict::Comment && reviewed_by(&review.reviewer, &row.agent)
            })
            .map(|review| (review.version, review.verdict))
            .next_back();
        let scope = reviews::latest_scope_choice(&mut *conn, id, version)
            .await?
            .map(|choice| choice.scope);
        let runs = checks::runs_of_version(&mut *conn, proposal.task, id, version)
            .await?
            .into_iter()
            .take(REVIEW_RUNS)
            .map(|run| (run.id, run.stage, run.state))
            .collect();
        let contracts = reviews::list_versions(&mut *conn, id)
            .await?
            .into_iter()
            .find(|row| row.version == version)
            .and_then(|row| row.intent)
            .map(|intent| changed_contracts(&intent.contracts))
            .unwrap_or_default();
        let checkout = match workers.iter().find(|(proposal, _)| *proposal == id) {
            Some((_, worker)) => {
                workspaces::active_review_checkout(&mut *conn, id, version, *worker).await?
            }
            None => None,
        };
        facts.push(AssignedReview {
            proposal: id,
            task: proposal.task,
            version,
            own_verdict,
            scope,
            runs,
            checkout,
            contracts,
            earlier_findings: earlier_findings(&mut *conn, id, version).await?,
        });
    }
    Ok(facts)
}

/// The reviews that requested changes on the versions of `proposal` before `version`, newest version first, one finding for each reviewer and version with the ids of that reviewer's comments on the version.
async fn earlier_findings(
    conn: &mut SqliteConnection,
    proposal: ProposalId,
    version: u32,
) -> Result<Vec<Finding>, StoreError> {
    let mut found: Vec<(u32, &EventActor)> = Vec::new();
    let reviews = reviews::list_reviews(&mut *conn, proposal).await?;
    for review in &reviews {
        let key = (review.version, &review.reviewer);
        if review.version < version
            && review.verdict == Verdict::RequestChanges
            && !found.contains(&key)
        {
            found.push(key);
        }
    }
    if found.is_empty() {
        return Ok(Vec::new());
    }
    found.sort_by(|(a, _), (b, _)| b.cmp(a));
    let comments = reviews::list_comments(&mut *conn, proposal, None).await?;
    Ok(found
        .into_iter()
        .map(|(version, reviewer)| Finding {
            version,
            reviewer: reviewer.to_string(),
            comments: comments
                .iter()
                .filter(|comment| {
                    comment.version == version
                        && comment.author == *reviewer
                        && comment.verdict == Verdict::RequestChanges
                })
                .map(|comment| comment.id)
                .collect(),
        })
        .collect())
}

/// What the supervised main reads: the open milestones, the goal versions that wait for a person's decision and the plans that wait for a decision.
async fn main_facts(conn: &mut SqliteConnection) -> Result<MainFacts, AgentError> {
    let milestones = open_milestones(&mut *conn).await?;
    let mut goals_waiting = Vec::new();
    let mut after = None;
    loop {
        let page = goals::list(&mut *conn, after, MAIN_PAGE, goals::GoalFilter::Awaiting).await?;
        goals_waiting.extend(
            page.goals
                .iter()
                .filter(|goal| goal.review.submitted_at.is_some() && goal.review.decision.is_none())
                .map(|goal| (goal.goal, goal.version)),
        );
        match page.next {
            Some(next) => after = Some(next),
            None => break,
        }
    }
    let mut plans_waiting = Vec::new();
    let mut after: Option<String> = None;
    loop {
        let page = candidates::list(&mut *conn, true, after.as_deref(), MAIN_PAGE).await?;
        let full = page.len() == MAIN_PAGE as usize;
        after = page.last().map(|plan| plan.name.clone());
        plans_waiting.extend(page.into_iter().map(|plan| (plan.name, plan.version)));
        if !full {
            break;
        }
    }
    Ok(MainFacts {
        milestones,
        goals_waiting,
        plans_waiting,
    })
}

async fn lead_facts(
    conn: &mut SqliteConnection,
    row: &WorkerProcessRow,
) -> Result<LeadFacts, AgentError> {
    let (mut ready, mut blocked, mut others, mut unreviewed, mut proposals) =
        (Vec::new(), Vec::new(), Vec::new(), Vec::new(), Vec::new());
    let led = match row.role {
        Role::AreaLead => Role::TaskWorker,
        _ => Role::Reviewer,
    };
    if row.role == Role::AreaLead {
        let label = match &row.area {
            Some(area) => agents::find_area(&mut *conn, area)
                .await?
                .map(|area| area.label_id),
            None => None,
        };
        // A lead without an area of its own oversees no tasks rather than every task.
        if label.is_some() {
            let states = agents::area_task_states(&mut *conn, label).await?;
            proposals = area_proposals(&mut *conn, &states).await?;
            for task in states {
                if task.ready {
                    ready.push(task.id);
                } else if task.blocked {
                    blocked.push(task.id);
                } else {
                    others.push((task.id, task.status));
                }
            }
        }
    } else {
        unreviewed = reviews::proposal_summaries(&mut *conn, None)
            .await?
            .into_iter()
            .filter(|summary| {
                !summary.integrated && summary.review_claim.is_none() && summary.verdict.is_none()
            })
            .map(|summary| (summary.id, summary.version))
            .collect();
    }
    let ours = |role: Role, area_id: Option<i64>| {
        role == led && (row.role == Role::ReviewLead || area_id == row.area_id)
    };
    let workers = agents::list_unstopped_worker_processes(&mut *conn)
        .await?
        .into_iter()
        .filter(|worker| ours(worker.role, worker.area_id))
        .map(|worker| AssignedWorker {
            name: worker.agent,
            role: worker.role,
            state: worker.state,
            tasks: worker.tasks,
            proposals: worker.proposals,
        })
        .collect();
    let queued = agents::waiting_starts(&mut *conn)
        .await?
        .into_iter()
        .filter(|start| ours(start.role, start.area_id))
        .map(|start| QueuedStart {
            role: start.role,
            tasks: start.tasks,
            proposals: start.proposals,
        })
        .collect();
    Ok(LeadFacts {
        role: row.role,
        area: row.area.clone(),
        ready,
        blocked,
        others,
        unreviewed,
        proposals,
        workers,
        queued,
    })
}

/// The open proposals of the tasks of `states`, in id order, each with whose move is next.
async fn area_proposals(
    conn: &mut SqliteConnection,
    states: &[agents::AreaTaskState],
) -> Result<Vec<LeadProposal>, AgentError> {
    let turns = reviews::open_turns(&mut *conn).await?;
    let mut proposals = Vec::new();
    for summary in reviews::proposal_summaries(&mut *conn, None).await? {
        if summary.integrated || !states.iter().any(|state| state.id == summary.task) {
            continue;
        }
        let turn = turns
            .iter()
            .find(|open| open.proposal == summary.id)
            .map_or(ProposalTurn::Others, |open| {
                ProposalTurn::of(open.changes_requested_at, open.flagged_at)
            });
        let person_owed = match summary.verdict {
            Some(Verdict::Approve) => {
                match reviews::integration_facts(&mut *conn, summary.id).await? {
                    Some(facts) => {
                        !(facts.human_approval_kept
                            || human_approval_standing(
                                facts.human_review.as_ref(),
                                &facts.reviews,
                                None,
                            ))
                    }
                    None => false,
                }
            }
            _ => false,
        };
        proposals.push(LeadProposal {
            id: summary.id,
            task: summary.task,
            version: summary.version,
            next: NextActor::of(turn, summary.verdict, summary.conflicted, person_owed),
        });
    }
    proposals.sort_by_key(|proposal| proposal.id);
    Ok(proposals)
}
