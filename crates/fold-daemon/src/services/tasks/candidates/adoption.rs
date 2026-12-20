use std::collections::{BTreeMap, BTreeSet};

use fold_core::events::types;
use fold_core::policy::{self, Starter, with_actor_hint};
use fold_core::tasks::MAX_DRAFT_TASKS;
use fold_core::tasks::adoption::{AdoptionFact, AdoptionGroup, preview_digest, suggest};
use fold_core::tasks::amendments::{CandidateKind, Exposure, Operation, check_amendment};
use fold_core::tasks::goals::check_request_key;
use fold_core::{Actor, FoldError, GoalId, MilestoneId, NewEvent, TaskId, codes};
use fold_store::tasks::adoption::{self as rows, AdoptionRow};
use fold_store::tasks::candidates::{self as store, MilestoneScope, PlanCandidate, PlanDecision};
use fold_store::tasks::{self as task_rows, goals};
use fold_store::{SqliteConnection, StoreError, WriteTx};
use serde_json::json;

use super::{Context, TaskError, TaskService, area_labels, invalid, record_decision, route};
use crate::services::events::EventBuffer;

/// What a person or main sees before existing tasks join a milestone: the groups of tasks no milestone owns, and the facts of the listed tasks with the digest that names them.
#[derive(Debug)]
pub struct AdoptionPreview {
    pub goal: GoalId,
    /// The active approved version, whose milestone the tasks would join.
    pub goal_version: u32,
    pub milestone: MilestoneId,
    /// The milestone's published revision; an adoption is the next one.
    pub revision: u32,
    pub groups: Vec<AdoptionGroup>,
    /// The selected tasks, or every task no milestone owns and no archive closed when there is no selection, in task order.
    pub tasks: Vec<AdoptionRow>,
    /// Names the listed tasks' facts at this revision; an adoption of those tasks gives it back.
    pub digest: String,
}

/// A person's adoption of existing tasks into a milestone, as they saw it in a preview.
pub struct Adoption {
    pub milestone: MilestoneId,
    pub tasks: Vec<TaskId>,
    pub expected_plan_revision: u32,
    /// The digest of the preview of exactly these tasks.
    pub preview_digest: String,
    pub reason: String,
    pub request_key: String,
}

fn fact(row: &AdoptionRow) -> AdoptionFact {
    AdoptionFact {
        task: row.task,
        status: row.status,
        area: row.area.clone(),
        parent: row.parent,
        feature: row.feature,
        owned: row.milestone.is_some(),
        archived: row.archived,
        open_proposal: row.open_proposal,
        live_claim: row.live_claim,
    }
}

fn milestone_missing() -> FoldError {
    FoldError::new(codes::NOT_FOUND, "milestone not found in this goal")
        .with_hint("choose a milestone from milestone_ids of the goal's active version")
}

/// The active version of the milestone's goal that contains the milestone, refused like a plan of that milestone otherwise.
async fn active_scope(
    conn: &mut SqliteConnection,
    goal: Option<GoalId>,
    milestone: MilestoneId,
) -> Result<(GoalId, u32), TaskError> {
    let Some((owner, _)) = goals::milestone_goal(conn, milestone).await? else {
        return Err(milestone_missing().into());
    };
    if goal.is_some_and(|goal| goal != owner) {
        return Err(milestone_missing().into());
    }
    let Some(active) = goals::active_version(conn, owner).await? else {
        return Err(FoldError::new(
            codes::GOAL_NOT_APPROVED,
            "the milestone's goal has no approved version",
        )
        .with_details([("goal", json!(owner)), ("active_version", json!(null))])
        .with_hint("adopt tasks only into a milestone of an approved goal version")
        .into());
    };
    let version = goals::get(conn, owner, Some(active))
        .await?
        .ok_or(StoreError::Corrupt("goal_decisions.version"))?;
    if !version.milestone_ids.values().any(|&id| id == milestone) {
        return Err(FoldError::new(
            codes::MILESTONE_BLOCKED,
            "the milestone is outside the goal's active version",
        )
        .with_hint("choose a milestone from milestone_ids of the goal's active version")
        .into());
    }
    Ok((owner, active))
}

/// The listed rows and their digest: the selection in task order, or every task no milestone owns and no archive closed.
fn listed(
    all: &[AdoptionRow],
    selection: Option<&[TaskId]>,
    milestone: MilestoneId,
    goal_version: u32,
    revision: u32,
) -> Result<(Vec<AdoptionRow>, String), FoldError> {
    let rows: Vec<AdoptionRow> = match selection {
        Some(selection) => {
            let by_task: BTreeMap<TaskId, &AdoptionRow> =
                all.iter().map(|row| (row.task, row)).collect();
            let wanted: BTreeSet<TaskId> = selection.iter().copied().collect();
            wanted
                .into_iter()
                .map(|task| {
                    by_task
                        .get(&task)
                        .map(|row| (*row).clone())
                        .ok_or_else(|| super::super::task_missing(task))
                })
                .collect::<Result<_, _>>()?
        }
        None => all
            .iter()
            .filter(|row| row.milestone.is_none() && !row.archived)
            .cloned()
            .collect(),
    };
    let facts: Vec<AdoptionFact> = rows.iter().map(fact).collect();
    let digest = preview_digest(milestone, goal_version, revision, &facts);
    Ok((rows, digest))
}

/// The adoption records name each adopted task at the position of its operation.
fn mapping(operations: &[Operation]) -> Vec<(String, TaskId)> {
    operations
        .iter()
        .filter_map(|op| match op {
            Operation::Adopt { task } => Some((task.to_string(), *task)),
            _ => None,
        })
        .collect()
}

/// Checks an adoption in the write that seals it: the milestone and its order and the amendment rules, among them a task another milestone owns, with a person's steps.
async fn check(
    tx: &mut WriteTx,
    context: &Context,
    candidate: &PlanCandidate,
) -> Result<(), TaskError> {
    let scope = candidate
        .scope
        .ok_or(StoreError::Corrupt("plan_candidates.goal_id"))?;
    let areas = area_labels(tx.conn()).await?;
    let problems = context
        .problems(
            tx,
            candidate.kind,
            &[],
            &BTreeMap::new(),
            &areas,
            Some(scope),
            &candidate.operations,
        )
        .await?;
    if let Some(problem) = problems.into_iter().next() {
        return Err(problem.into());
    }
    let models = BTreeMap::new();
    let change = route::Change {
        kind: candidate.kind,
        scope,
        plan: &[],
        models: &models,
        operations: &candidate.operations,
        criteria: &candidate.criteria,
        exposure: &candidate.exposure,
    };
    let facts = route::facts(tx.conn(), &change, &areas).await?;
    if let Some(problem) = check_amendment(&facts).into_iter().next() {
        return Err(with_actor_hint(problem, &Starter::Human).into());
    }
    Ok(())
}

/// Records the person's approval with the adoption records that make the milestone own the adopted tasks. Creates no task, edge, claim or completion, changes no status, and leaves the receipt of a stand-alone plan that created a task as it is.
async fn seal(
    tx: &mut WriteTx,
    buffer: &mut EventBuffer,
    candidate: &PlanCandidate,
    mut decision: PlanDecision,
) -> Result<PlanDecision, TaskError> {
    decision.tasks = mapping(&candidate.operations);
    record_decision(tx, buffer, candidate, &decision).await?;
    Ok(decision)
}

/// Main publishes its own adoption, with the user's words or under the goal's delegation, after the route and the milestone's rules let it: it adopts the tasks only as the preview main read showed them.
pub(super) async fn publish(
    tx: &mut WriteTx,
    buffer: &mut EventBuffer,
    candidate: &PlanCandidate,
    preview_digest: Option<&str>,
    decision: PlanDecision,
) -> Result<PlanDecision, TaskError> {
    let scope = candidate
        .scope
        .ok_or(StoreError::Corrupt("plan_candidates.goal_id"))?;
    let Some(preview_digest) = preview_digest.filter(|digest| !digest.is_empty()) else {
        return Err(FoldError::new(
            codes::INVALID_REQUEST,
            "an adoption main publishes needs the digest of its preview",
        )
        .with_details([("field", json!("preview_digest")), ("reason", json!("preview_required"))])
        .with_hint("call get_adoption_preview with exactly these tasks and pass its digest as preview_digest")
        .into());
    };
    let tasks: Vec<TaskId> = mapping(&candidate.operations)
        .into_iter()
        .map(|(_, task)| task)
        .collect();
    let all = rows::rows(tx.conn()).await?;
    let revision = store::revision(tx.conn(), scope.milestone).await?;
    let (_, digest) = listed(
        &all,
        Some(&tasks),
        scope.milestone,
        scope.goal_version,
        revision,
    )?;
    if digest != preview_digest {
        let conflict = FoldError::new(
            codes::ADOPTION_CONFLICT,
            "the tasks changed after the adoption preview",
        )
        .with_detail("reason", json!("preview_changed"));
        return Err(with_actor_hint(conflict, &Starter::MainAgent).into());
    }
    seal(tx, buffer, candidate, decision).await
}

/// A person approves an adoption main staged.
pub(super) async fn approve(
    tx: &mut WriteTx,
    buffer: &mut EventBuffer,
    context: &Context,
    candidate: &PlanCandidate,
    decision: PlanDecision,
) -> Result<PlanDecision, TaskError> {
    check(tx, context, candidate).await.map_err(for_staged)?;
    seal(tx, buffer, candidate, decision).await
}

fn check_input(adoption: &Adoption) -> Result<(), FoldError> {
    check_request_key(&adoption.request_key)?;
    let reason = &adoption.reason;
    if reason.trim().is_empty() || reason.contains('\0') || reason.chars().count() > 2000 {
        return Err(invalid("give a reason of 1 to 2000 characters"));
    }
    let distinct: BTreeSet<&TaskId> = adoption.tasks.iter().collect();
    if adoption.tasks.is_empty()
        || adoption.tasks.len() > MAX_DRAFT_TASKS
        || distinct.len() != adoption.tasks.len()
    {
        return Err(invalid("name 1 to 1000 different tasks to adopt"));
    }
    if adoption.preview_digest.is_empty() {
        return Err(invalid(
            "give the digest of the adoption preview of exactly these tasks",
        ));
    }
    Ok(())
}

/// A stable plan name for a person's adoption, from who adopts and their request key.
fn adoption_name(milestone: MilestoneId, author: &str, request_key: &str) -> String {
    let mut hash = blake3::Hasher::new_derive_key("fold adoption name v1");
    for value in [author, request_key] {
        hash.update(&(value.len() as u64).to_le_bytes());
        hash.update(value.as_bytes());
    }
    let hex = hash.finalize().to_hex();
    format!("adopt-{milestone}-{}", &hex[..12])
}

impl TaskService {
    /// What adopting tasks into `milestone` of `goal` would mean now. With `selection`, the listed facts and the digest are those of exactly those tasks, as an adoption of them checks them; without it, of every task that could join.
    pub async fn adoption_preview(
        &self,
        goal: GoalId,
        milestone: MilestoneId,
        selection: Option<&[TaskId]>,
    ) -> Result<AdoptionPreview, TaskError> {
        let mut tx = self.store.read().begin().await.map_err(StoreError::from)?;
        let (goal, goal_version) = active_scope(&mut tx, Some(goal), milestone).await?;
        let revision = store::revision(&mut tx, milestone).await?;
        let all = rows::rows(&mut tx).await?;
        let edges: Vec<(TaskId, TaskId)> = task_rows::edges_conn(&mut tx)
            .await?
            .into_iter()
            .map(|edge| (edge.task, edge.needs))
            .collect();
        tx.commit().await.map_err(StoreError::from)?;
        let facts: Vec<AdoptionFact> = all.iter().map(fact).collect();
        let groups = suggest(&facts, &edges);
        let (tasks, digest) = listed(&all, selection, milestone, goal_version, revision)?;
        Ok(AdoptionPreview {
            goal,
            goal_version,
            milestone,
            revision,
            groups,
            tasks,
            digest,
        })
    }

    /// A person adopts the tasks of a preview into a milestone of the active goal version: one write records the adoption, its operations, the person's approval and the adoption records that make the milestone own them. A task that a person's stand-alone plan created joins too, and keeps that plan's receipt. Statuses, completions, claims and workspaces stay as they are, no delegation is granted, and turns before the adoption keep the owner they were recorded with, often none. A retry with the same key gives the same adoption.
    pub async fn adopt(
        &self,
        actor: &Actor,
        mut adoption: Adoption,
    ) -> Result<PlanCandidate, TaskError> {
        policy::can_decide_adoption(&Starter::of(actor, None)).map_err(FoldError::from)?;
        check_input(&adoption)?;
        // A retry that names the same tasks in another order is the same adoption, as its preview digest and the CLI's request key are.
        adoption.tasks.sort_unstable();
        let operations: Vec<Operation> = adoption
            .tasks
            .iter()
            .map(|task| Operation::Adopt { task: *task })
            .collect();
        let context = Context::read(self, None).await?;
        let mut buffer = EventBuffer::new();
        let adopted = self
            .store
            .write(async |tx| {
                let now = self.clock.now();
                let author = actor.event_actor();
                if let Some(previous) =
                    store::receipt(tx.conn(), author.as_str(), &adoption.request_key).await?
                {
                    return replay(previous, &adoption, &operations);
                }
                let (goal, goal_version) =
                    active_scope(tx.conn(), None, adoption.milestone).await?;
                let scope = MilestoneScope {
                    goal,
                    goal_version,
                    milestone: adoption.milestone,
                    expected_plan_revision: adoption.expected_plan_revision,
                };
                let name =
                    adoption_name(adoption.milestone, author.as_str(), &adoption.request_key);
                let version = store::get(tx.conn(), &name, None)
                    .await?
                    .map_or(1, |previous| previous.version + 1);
                let listed_tasks = summary_of(&adoption.tasks);
                let mut candidate = PlanCandidate {
                    name,
                    version,
                    latest_version: version,
                    summary: format!("Adopt {listed_tasks} into {}", adoption.milestone),
                    author: author.to_string(),
                    created_at: now,
                    source_draft: None,
                    scope: Some(scope),
                    command: "[]".to_owned(),
                    review_all: context.review_all != super::ReviewAll::Off,
                    request_key: adoption.request_key.clone(),
                    thread: None,
                    supplied_thread: false,
                    kind: CandidateKind::Adoption,
                    reason: Some(adoption.reason.clone()),
                    criteria: Vec::new(),
                    operations: operations.clone(),
                    exposure: Exposure::default(),
                    decision: None,
                };
                // The rules of the milestone and of each task come first, so an owned or closed task gives its own refusal; a task that changed in another way since the preview gives a conflict.
                check(tx, &context, &candidate).await.map_err(for_person)?;
                let all = rows::rows(tx.conn()).await?;
                let revision = store::revision(tx.conn(), adoption.milestone).await?;
                let (_, digest) = listed(
                    &all,
                    Some(&adoption.tasks),
                    adoption.milestone,
                    goal_version,
                    revision,
                )?;
                if digest != adoption.preview_digest {
                    let conflict = FoldError::new(
                        codes::ADOPTION_CONFLICT,
                        "the tasks changed after the adoption preview",
                    )
                    .with_detail("reason", json!("preview_changed"));
                    return Err(with_actor_hint(conflict, &Starter::Human).into());
                }
                store::insert(tx, &candidate).await?;
                let event = NewEvent::new(types::PLAN_STAGED, author)?
                    .data(json!({"plan": candidate.name, "version": candidate.version}))?;
                buffer.append(tx, &event, now).await?;
                let decision = PlanDecision {
                    action: "approve_and_publish".into(),
                    actor: candidate.author.clone(),
                    at: now,
                    reason: None,
                    tasks: Vec::new(),
                    delegation_digest: None,
                };
                candidate.decision = Some(seal(tx, &mut buffer, &candidate, decision).await?);
                #[cfg(feature = "failpoints")]
                fail::fail_point!("adoption_in_transaction", |_| Err(crate::services::fired(
                    "adoption_in_transaction"
                )
                .into()));
                Ok(candidate)
            })
            .await?;
        #[cfg(feature = "failpoints")]
        fail::fail_point!("adoption_after_commit", |_| Err(crate::services::fired(
            "adoption_after_commit"
        )
        .into()));
        self.bus.publish(buffer);
        Ok(adopted)
    }
}

/// The first five tasks by id, and how many more.
fn summary_of(tasks: &[TaskId]) -> String {
    const NAMED: usize = 5;
    let named = tasks
        .iter()
        .take(NAMED)
        .map(ToString::to_string)
        .collect::<Vec<_>>()
        .join(", ");
    match tasks.len().saturating_sub(NAMED) {
        0 => named,
        1 => format!("{named} and 1 more task"),
        more => format!("{named} and {more} more tasks"),
    }
}

/// A person who adopts tasks directly reads the refusals of the milestone's own rules with a step they take in Goals or with fld goal adopt.
fn for_person(error: TaskError) -> TaskError {
    let TaskError::Fold(error) = error else {
        return error;
    };
    let hint = match error.code() {
        codes::PLAN_VERSION_STALE => {
            "open a new adoption preview; another change of the milestone was published"
        }
        codes::MILESTONE_BLOCKED
            if error
                .details()
                .is_some_and(|d| d.get("reason") == Some(&json!("goal_achieved"))) =>
        {
            "the goal version is achieved: draft a successor goal version in Goals, and adopt the tasks into its milestone once a person approves it"
        }
        codes::DEPENDENCY_CYCLE => {
            "adopt the task into a milestone whose order fits the milestones of the tasks it needs and that need it, or remove the dependency on the board"
        }
        _ => return TaskError::Fold(error),
    };
    TaskError::Fold(error.with_hint(hint))
}

/// A person who decides main's staged adoption after the milestone or the goal moved on asks main for a new one, or adopts the tasks in Goals; the other refusals read as for a direct adoption.
fn for_staged(error: TaskError) -> TaskError {
    match error {
        TaskError::Fold(fold)
            if matches!(
                fold.code(),
                codes::PLAN_VERSION_STALE | codes::GOAL_NOT_APPROVED
            ) =>
        {
            TaskError::Fold(fold.with_hint(
                "request changes so main prepares the adoption again for the milestone as it is now, or adopt the tasks in Goals",
            ))
        }
        other => for_person(other),
    }
}

fn replay(
    previous: PlanCandidate,
    adoption: &Adoption,
    operations: &[Operation],
) -> Result<PlanCandidate, TaskError> {
    let same = previous.kind == CandidateKind::Adoption
        && previous.operations == operations
        && previous.reason.as_deref() == Some(adoption.reason.as_str())
        && previous.scope.is_some_and(|scope| {
            scope.milestone == adoption.milestone
                && scope.expected_plan_revision == adoption.expected_plan_revision
        });
    if !same {
        return Err(FoldError::new(
            codes::PLAN_REQUEST_CONFLICT,
            "this key names a different request",
        )
        .with_details([
            ("plan", json!(previous.name)),
            ("version", json!(previous.version)),
        ])
        .with_hint("use a new request key for a different adoption")
        .into());
    }
    Ok(previous)
}
