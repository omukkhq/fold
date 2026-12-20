use std::collections::{BTreeMap, BTreeSet};

use fold_core::events::types;
use fold_core::policy::{MainMode, PlanRoute, Starter, with_actor_hint};
use fold_core::roles::{Role, check_model};
use fold_core::tasks::amendments::{
    CandidateKind, Escalation, Exposure, Operation, check_amendment,
};
use fold_core::tasks::goals::check_request_key;
use fold_core::tasks::{PlanRef, PlannedTask, check_draft_plan, check_task_plan};
use fold_core::{
    Actor, AgentActor, AreaName, DependencyOrigin, FoldError, HumanName, LabelName, MessageId,
    MilestoneId, NewEvent, TaskId, Timestamp, WorkerName, codes, policy,
};
use fold_store::tasks::candidates::{self as store, MilestoneScope, PlanCandidate, PlanDecision};
use fold_store::tasks::plans::{self, Publication};
use fold_store::{SqliteConnection, Store, StoreError, WriteTx, agents, projects, tasks};
use serde_json::json;

use super::dependencies::add_edge_in_tx;
use super::plans::{PlanGate, insert_plan_in_tx};
use super::{ReviewAll, TaskError, TaskService, area_labels, drafts, recompute};
use crate::services::agents::{starter_in, starter_of};
use crate::services::events::EventBuffer;

mod adoption;
mod frozen;
mod notices;
mod route;
mod scope;

pub use adoption::{Adoption, AdoptionPreview};
pub use frozen::{FrozenStep, FrozenTask};

pub struct PlanOptions {
    pub name: String,
    pub expected_version: u32,
    pub request_key: String,
    pub summary: String,
    pub scope: Option<MilestoneScope>,
    pub thread: Option<MessageId>,
    pub dry_run: bool,
    pub approval: Option<String>,
    pub draft_digest: Option<String>,
    /// Anything but a plan needs a milestone scope and a reason.
    pub kind: CandidateKind,
    /// Why the revision changes the milestone's work.
    pub reason: Option<String>,
    /// The criteria of the goal version the revision serves.
    pub criteria: Vec<String>,
    /// The named changes of an amendment; empty for a plan.
    pub operations: Vec<Operation>,
    /// The providers, payers, spending and external resources the revision brings in, besides the providers of its tasks' models.
    pub exposure: Exposure,
    /// For an adoption main publishes itself: the digest of the adoption preview of exactly its tasks, so it adopts them only as main saw them.
    pub preview_digest: Option<String>,
}

/// A narrow change of a milestone's published work: the operations, the new tasks they name by key, and why.
pub struct ReplanInput {
    pub scope: MilestoneScope,
    pub name: String,
    pub expected_version: u32,
    pub request_key: String,
    pub summary: String,
    pub reason: String,
    pub criteria: Vec<String>,
    pub operations: Vec<Operation>,
    pub tasks: Vec<PlannedTask>,
    pub models: BTreeMap<String, String>,
    pub exposure: Exposure,
    pub thread: Option<MessageId>,
    pub dry_run: bool,
    pub approval: Option<String>,
    /// For adopt operations: the digest of the adoption preview of exactly those tasks.
    pub preview_digest: Option<String>,
}

pub enum PlanSource<'a> {
    Direct(Vec<PlannedTask>, BTreeMap<String, String>),
    Draft(&'a str),
}

#[derive(Debug)]
pub struct PlanPreview {
    pub candidate: Option<PlanCandidate>,
    pub problems: Vec<FoldError>,
    pub tasks: usize,
    pub draft_digest: Option<String>,
    /// How a milestone revision reaches the board; `None` for a stand-alone plan and for a replay.
    pub route: Option<PlanRoute>,
    /// Each way the revision goes beyond a granted delegation, with the step for the caller.
    pub escalations: Vec<(Escalation, &'static str)>,
}

impl PlanPreview {
    fn saved(candidate: PlanCandidate, tasks: usize) -> Self {
        Self {
            candidate: Some(candidate),
            draft_digest: None,
            problems: Vec::new(),
            tasks,
            route: None,
            escalations: Vec::new(),
        }
    }
}

/// What the route lets this preparation do.
enum Outcome {
    Stage,
    Delegated { digest: String, reason: String },
    Terminal(String),
}

fn check_change(options: &PlanOptions) -> Result<(), FoldError> {
    if let Some(reason) = &options.reason
        && (reason.trim().is_empty() || reason.contains('\0') || reason.chars().count() > 2000)
    {
        return Err(invalid("give a reason of 1 to 2000 characters"));
    }
    if options.kind != CandidateKind::Plan && options.reason.is_none() {
        return Err(invalid("give the reason for the change"));
    }
    options.exposure.check()?;
    if options.scope.is_none()
        && (options.kind != CandidateKind::Plan
            || !options.criteria.is_empty()
            || !options.exposure.is_empty())
    {
        return Err(invalid(
            "give the milestone scope; only milestone work changes published work, serves criteria or declares exposure",
        ));
    }
    Ok(())
}

async fn supervised_agent(
    conn: &mut SqliteConnection,
    actor: &Actor,
) -> Result<Option<i64>, StoreError> {
    let Actor::Agent(agent) = actor else {
        return Ok(None);
    };
    Ok(agents::find_worker_process(conn, &agent.agent)
        .await?
        .filter(|row| row.role == Role::Main)
        .map(|row| row.agent_id))
}

/// A frozen candidate's original publisher, not the human's current session.
async fn supervised(conn: &mut SqliteConnection, actor: &Actor) -> Result<bool, StoreError> {
    Ok(supervised_agent(conn, actor).await?.is_some())
}

/// How `actor` acts as the main agent: supervised when it is the agent of fold's main worker, unless `interactive_main` is the live session of the interactive main adapter bound to that same agent, which carries the user's words. Every other actor is `Personal`, which no main-only rule refuses.
pub(crate) async fn main_mode(
    conn: &mut SqliteConnection,
    actor: &Actor,
    interactive_main: Option<i64>,
) -> Result<MainMode, StoreError> {
    let Some(agent_id) = supervised_agent(conn, actor).await? else {
        return Ok(MainMode::Personal);
    };
    let Some(session_id) = interactive_main else {
        return Ok(MainMode::Supervised);
    };
    let personal = agents::find_session(conn, session_id)
        .await?
        .is_some_and(|session| session.agent_id == Some(agent_id) && session.ended_at.is_none());
    Ok(if personal {
        MainMode::Personal
    } else {
        MainMode::Supervised
    })
}

impl TaskService {
    /// A stopped main keeps its role. Only the live interactive connection bound to
    /// that same agent may use terminal consent; a worker never inherits it.
    pub(super) async fn supervised_in(
        &self,
        conn: &mut SqliteConnection,
        actor: &Actor,
    ) -> Result<bool, StoreError> {
        Ok(main_mode(conn, actor, self.interactive_main).await? == MainMode::Supervised)
    }

    /// The ordinary task, direct plan and named draft entry points all cross this gate.
    pub(super) async fn require_direct_authority(
        &self,
        tx: &mut WriteTx,
        actor: &Actor,
    ) -> Result<(), TaskError> {
        if self.supervised_in(tx.conn(), actor).await? {
            return Err(FoldError::new(codes::PLAN_APPROVAL_REQUIRED,"supervised main needs a human decision on the exact plan")
                .with_hint("pass candidate with name, expected_version, request_key and summary to stage the plan; wait for a human to approve it").into());
        }
        Ok(())
    }
}

impl TaskService {
    /// Supervised main changes the work of an active goal only through a decided plan, so removing a prerequisite of such a task, archiving it or deleting it is a person's step.
    pub(super) async fn require_goal_work_authority(
        &self,
        tx: &mut WriteTx,
        actor: &Actor,
        task: fold_core::TaskId,
    ) -> Result<(), TaskError> {
        let starter = starter_of(tx, actor).await?;
        let mode = if self.supervised_in(tx.conn(), actor).await? {
            MainMode::Supervised
        } else {
            MainMode::Personal
        };
        let owned = store::owned_by_active_goal(tx.conn(), task).await?;
        policy::can_change_goal_work(&starter, mode, owned).map_err(|denied| {
            TaskError::from(FoldError::from(denied).with_detail("task", json!(task.to_string())))
        })
    }
}

/// Refuses `starter` naming `model` for `task` when the model's omp provider would reach an active goal's work beyond its granted delegation (`policy::can_set_goal_model`). A model without an omp provider, and a task no active goal holds, pass.
pub(crate) async fn require_goal_model(
    conn: &mut SqliteConnection,
    starter: &Starter,
    mode: MainMode,
    task: fold_core::TaskId,
    model: &str,
    now: Timestamp,
) -> Result<(), TaskError> {
    let Some(provider) = fold_core::config::omp_provider(model) else {
        return Ok(());
    };
    let Some((goal, version)) = store::active_goal_of(conn, task).await? else {
        return Ok(());
    };
    let permitted = goal_permits_provider(conn, goal, version, provider, now).await?;
    policy::can_set_goal_model(starter, mode, permitted).map_err(|denied| {
        TaskError::from(FoldError::from(denied).with_details([
            ("task", json!(task.to_string())),
            ("provider", json!(provider)),
        ]))
    })
}

/// Whether the active version `version` of `goal` has a delegation granted at `now` whose terms list `provider`.
pub(crate) async fn goal_permits_provider(
    conn: &mut SqliteConnection,
    goal: fold_core::GoalId,
    version: u32,
    provider: &str,
    now: Timestamp,
) -> Result<bool, StoreError> {
    let record = fold_store::tasks::goals::delegation(conn, goal, version).await?;
    Ok(record.is_some_and(|record| {
        let standing = fold_core::tasks::delegation::standing(
            true,
            record.grant.is_some(),
            record.revocation.is_some(),
            record.terms.expires_at,
            version,
            Some(version),
            now,
        );
        standing == fold_core::tasks::delegation::DelegationStanding::Granted
            && record.terms.providers.contains(provider)
    }))
}

pub(super) async fn require_unfrozen(tx: &mut WriteTx, name: &str) -> Result<(), TaskError> {
    if store::pending_draft(tx.conn(), name).await? {
        return Err(FoldError::new(
            codes::PLAN_APPROVAL_REQUIRED,
            "this draft is awaiting a human decision",
        )
        .with_hint(
            "ask the human to return the plan for changes before editing or discarding its draft",
        )
        .into());
    }
    Ok(())
}

fn stale(latest: u32) -> FoldError {
    FoldError::new(codes::PLAN_VERSION_STALE,"the plan version or its effective settings changed")
        .with_detail("current_version",json!(latest))
        .with_hint("open the latest plan and compare it with the version you reviewed; request a fresh preview if its settings changed")
}

fn missing() -> FoldError {
    FoldError::new(codes::NOT_FOUND, "plan candidate not found")
        .with_hint("list plan reviews and choose an existing plan and version")
}

fn invalid(hint: &'static str) -> FoldError {
    FoldError::new(codes::INVALID_REQUEST, "invalid plan candidate").with_hint(hint)
}

fn conflict() -> FoldError {
    FoldError::new(
        codes::PLAN_DECISION_CONFLICT,
        "the plan already has a different decision",
    )
    .with_hint("inspect the decision and task mapping for that exact version")
}

fn valid_name(name: &str) -> Result<(), FoldError> {
    if name.is_empty()
        || name.len() > 80
        || !name
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'_' | b'-'))
    {
        return Err(invalid(
            "give the plan a name of 1 to 80 ASCII letters, numbers, underscores or hyphens",
        ));
    }
    Ok(())
}

impl TaskService {
    pub async fn supervised_main(&self, actor: &Actor) -> Result<bool, TaskError> {
        let mut conn = self
            .store
            .read()
            .acquire()
            .await
            .map_err(StoreError::from)?;
        Ok(self.supervised_in(&mut conn, actor).await?)
    }

    pub async fn require_plan_reader(&self, actor: &Actor) -> Result<(), TaskError> {
        let mut conn = self
            .store
            .read()
            .acquire()
            .await
            .map_err(StoreError::from)?;
        let starter = starter_in(&mut conn, actor).await?;
        policy::can_prepare_plan(&starter).map_err(FoldError::from)?;
        Ok(())
    }

    pub async fn plan_candidate(
        &self,
        name: &str,
        version: Option<u32>,
    ) -> Result<PlanCandidate, TaskError> {
        valid_name(name)?;
        let mut tx = self.store.read().begin().await.map_err(StoreError::from)?;
        let result = store::get(&mut tx, name, version)
            .await?
            .ok_or_else(missing)?;
        tx.commit().await.map_err(StoreError::from)?;
        Ok(result)
    }

    /// Each way the undecided latest version of milestone work goes beyond its goal version's granted delegation, read now; empty for any other candidate and without a granted delegation.
    pub async fn plan_escalations(
        &self,
        candidate: &PlanCandidate,
    ) -> Result<Vec<Escalation>, TaskError> {
        let Some(scope) = candidate.scope else {
            return Ok(Vec::new());
        };
        if candidate.decision.is_some() || candidate.version != candidate.latest_version {
            return Ok(Vec::new());
        }
        let (plan, models) = command(candidate, None)?;
        let mut tx = self.store.read().begin().await.map_err(StoreError::from)?;
        let areas = area_labels(&mut tx).await?;
        let change = route::Change {
            kind: candidate.kind,
            scope,
            plan: &plan,
            models: &models,
            operations: &candidate.operations,
            criteria: &candidate.criteria,
            exposure: &candidate.exposure,
        };
        let facts = route::facts(&mut tx, &change, &areas).await?;
        let terms = route::terms(&mut tx, scope, self.clock.now()).await?;
        tx.commit().await.map_err(StoreError::from)?;
        Ok(terms.escalations(&facts))
    }

    /// The plans of `plans`, by name and version, whose undecided latest version of milestone work goes beyond its goal version's granted delegation ([`Self::plan_escalations`]). A decided or older version, or a plan without a milestone, never does and costs no read.
    pub async fn beyond_delegation(
        &self,
        plans: &[PlanCandidate],
    ) -> Result<std::collections::BTreeSet<(String, u32)>, TaskError> {
        let mut beyond = std::collections::BTreeSet::new();
        for plan in plans {
            if plan.scope.is_none()
                || plan.decision.is_some()
                || plan.version != plan.latest_version
            {
                continue;
            }
            if !self.plan_escalations(plan).await?.is_empty() {
                beyond.insert((plan.name.clone(), plan.version));
            }
        }
        Ok(beyond)
    }

    pub async fn plan_candidates(
        &self,
        pending_only: bool,
        after: Option<&str>,
        limit: Option<u32>,
    ) -> Result<(Vec<PlanCandidate>, Option<String>), TaskError> {
        let limit = crate::services::page_limit(limit, 100)?.unwrap_or(25);
        if let Some(name) = after {
            valid_name(name)?;
        }
        let mut tx = self.store.read().begin().await.map_err(StoreError::from)?;
        let mut plans = store::list(&mut tx, pending_only, after, limit + 1).await?;
        tx.commit().await.map_err(StoreError::from)?;
        let more = plans.len() > limit as usize;
        plans.truncate(limit as usize);
        let next = plans.last().filter(|_| more).map(|p| p.name.clone());
        Ok((plans, next))
    }

    pub async fn milestone_plans(
        &self,
        milestone: MilestoneId,
    ) -> Result<(u32, Vec<PlanCandidate>), TaskError> {
        let mut tx = self.store.read().begin().await.map_err(StoreError::from)?;
        if tasks::goals::milestone_goal(&mut tx, milestone)
            .await?
            .is_none()
        {
            return Err(FoldError::new(codes::NOT_FOUND, "milestone not found")
                .with_hint("choose a milestone from the goal outline")
                .into());
        }
        let revision = store::revision(&mut tx, milestone).await?;
        let plans = store::milestone_plans(&mut tx, milestone).await?;
        tx.commit().await.map_err(StoreError::from)?;
        Ok((revision, plans))
    }

    /// The published revisions of a milestone in revision order, and its current revision.
    pub async fn milestone_replans(
        &self,
        milestone: MilestoneId,
    ) -> Result<(u32, Vec<PlanCandidate>), TaskError> {
        let mut tx = self.store.read().begin().await.map_err(StoreError::from)?;
        if tasks::goals::milestone_goal(&mut tx, milestone)
            .await?
            .is_none()
        {
            return Err(FoldError::new(codes::NOT_FOUND, "milestone not found")
                .with_hint("choose a milestone from the goal outline")
                .into());
        }
        let revision = store::revision(&mut tx, milestone).await?;
        let revisions = store::milestone_revisions(&mut tx, milestone).await?;
        tx.commit().await.map_err(StoreError::from)?;
        Ok((revision, revisions))
    }

    pub async fn prepare_plan(
        &self,
        actor: &Actor,
        source: PlanSource<'_>,
        mut options: PlanOptions,
        registry: Option<&Store>,
    ) -> Result<PlanPreview, TaskError> {
        valid_name(&options.name)?;
        check_request_key(&options.request_key)?;
        if options.summary.trim().is_empty() {
            return Err(invalid("give a summary of the entire plan").into());
        }
        check_change(&options)?;
        options.criteria.sort();
        options.criteria.dedup();
        let context = Context::read(self, registry).await?;
        let mut buffer = EventBuffer::new();
        let preview = self.store.write(async |tx| {
            // Read inside the write, so a publish that waited for the writer past a delegation's expiry routes as expired.
            let now = self.clock.now();
            let starter = starter_of(tx, actor).await?;
            policy::can_prepare_plan(&starter).map_err(FoldError::from)?;
            let supervised = self.supervised_in(tx.conn(), actor).await?;
            let mode = if supervised { MainMode::Supervised } else { MainMode::Personal };
            let author = actor.event_actor();
            let areas = area_labels(tx.conn()).await?;
            if !options.dry_run
                && let Some(previous) = store::receipt(tx.conn(), author.as_str(), &options.request_key).await?
            {
                return replay(previous, &options, &source, &areas);
            }
            let latest = store::get(tx.conn(), &options.name, None).await?;
            let base = latest.as_ref().map_or(0, |p| p.version);
            if base != options.expected_version {
                return Err(stale(base).into());
            }
            if let Some(old) = &latest {
                if old.decision.as_ref().is_some_and(|d| d.action != "request_changes") {
                    return Err(conflict().into());
                }
                if old.author != author.as_str() {
                    return Err(invalid("choose a new plan name; this candidate belongs to another author").into());
                }
            }
            let (plan, models, source_draft) = match source {
                PlanSource::Direct(plan, models) => {
                    if plan.len() > fold_core::tasks::MAX_PLAN_TASKS {check_task_plan(&plan)?;}
                    if options.draft_digest.is_some() {
                        return Err(invalid("only named drafts use a draft digest").into());
                    }
                    (plan, models, None)
                }
                PlanSource::Draft(name) => {
                    let row = plans::find_plan(tx.conn(), name).await?.ok_or_else(|| drafts::plan_missing(name))?;
                    let plan = drafts::visible_draft(tx.conn(), &starter, &areas, &row).await?;
                    if !latest.as_ref().is_some_and(|p| p.source_draft.as_deref() == Some(name) && p.decision.is_none()) {
                        require_unfrozen(tx, name).await?;
                    }
                    (plan, BTreeMap::new(), Some(name.to_owned()))
                }
            };
            let count = plan.len();
            let mut problems = context.problems(tx, options.kind, &plan, &models, &areas, options.scope, &options.operations).await?;
            if !problems.is_empty() && !options.dry_run {
                return Err(drafts::draft_refused(&options.name, &problems).into());
            }
            let mut route = None;
            let mut escalations = Vec::new();
            let mut digest_of_terms = None;
            let mut fit = None;
            if let Some(scope) = options.scope {
                let change = route::Change {
                    kind: options.kind, scope, plan: &plan, models: &models,
                    operations: &options.operations, criteria: &options.criteria,
                    exposure: &options.exposure,
                };
                let facts = route::facts(tx.conn(), &change, &areas).await?;
                let terms = route::terms(tx.conn(), scope, now).await?;
                let shape: Vec<FoldError> = if options.dry_run {
                    check_amendment(&facts).into_iter().map(|e| with_actor_hint(e, &starter)).collect()
                } else {
                    Vec::new()
                };
                if shape.is_empty() {
                    let words = options.dry_run || options.approval.as_deref().is_some_and(|s| !s.trim().is_empty());
                    match route::route(&starter, mode, scope, &facts, &terms, words) {
                        Ok(routing) => {
                            escalations = routing.escalations.into_iter()
                                .map(|e| { let hint = policy::escalation_hint(&starter, mode, e.reason); (e, hint) })
                                .collect();
                            route = Some(routing.route);
                        }
                        Err(error) if options.dry_run => problems.push(error),
                        Err(error) => return Err(error.into()),
                    }
                } else {
                    problems.extend(shape);
                }
                digest_of_terms = terms.digest;
                fit = Some(route::fit_reason(&change));
            }
            let outcome = match &route {
                Some(PlanRoute::Delegated) => Outcome::Delegated {
                    digest: digest_of_terms.ok_or(StoreError::Corrupt("goal_delegations.digest"))?,
                    reason: fit.unwrap_or_default(),
                },
                Some(PlanRoute::Terminal) => Outcome::Terminal(options.approval.clone().unwrap_or_default()),
                Some(PlanRoute::Human { .. }) => Outcome::Stage,
                None if supervised || options.dry_run => Outcome::Stage,
                None => return Err(invalid("personal main uses candidate for milestone work only; publish a standalone plan without candidate").into()),
            };
            if let Some(scope) = options.scope {
                match super::refuse_goal_write(tx.conn(), &starter, scope.goal).await {
                    Err(TaskError::Fold(error)) if options.dry_run => problems.push(error),
                    other => other?,
                }
            }
            if problems.is_empty() && (options.dry_run || matches!(outcome, Outcome::Stage)) {
                let result = tx.preview(async |preview| {
                    let mut discarded = EventBuffer::new();
                    insert_change(preview, &mut discarded, actor, &starter, &plan, &options.operations, context.review_all, now).await
                }).await;
                match result {
                    Ok(_) => {}
                    Err(TaskError::Fold(error)) => problems.push(error),
                    Err(other) => return Err(other),
                }
            }
            if !problems.is_empty() {
                if options.dry_run {
                    return Ok(PlanPreview { candidate: None, problems, tasks: count, draft_digest: None, route, escalations });
                }
                return Err(drafts::draft_refused(&options.name, &problems).into());
            }
            let command = serde_json::to_string(&frozen::freeze(&plan, &models, &areas))
                .map_err(|_| StoreError::Invalid("plan command"))?;
            let review_all = context.review_all != ReviewAll::Off;
            let digest = source_draft.as_deref().map(|name| draft_digest(&command, review_all, name, &options));
            if options.dry_run {
                return Ok(PlanPreview { candidate: None, problems, tasks: count, draft_digest: digest, route, escalations });
            }
            if let Some(digest) = digest {
                match options.draft_digest.as_deref() {
                    None if matches!(outcome, Outcome::Terminal(_)) => return Err(invalid("run publish_task_plan with candidate and dry_run true; include its draft_digest with terminal consent").into()),
                    Some(value) if value != digest => return Err(FoldError::new(codes::PLAN_VERSION_STALE, "the previewed draft changed")
                        .with_detail("reason", json!("draft_changed"))
                        .with_hint("run publish_task_plan with dry_run true and review the new draft before approving").into()),
                    _ => {}
                }
            }
            let version = base.checked_add(1).ok_or_else(|| invalid("choose a new plan name"))?;
            let exposure = options.exposure.with_models(models.values());
            let mut candidate = PlanCandidate {
                name: options.name.clone(), version, latest_version: version, summary: options.summary.clone(),
                author: author.to_string(), created_at: now, source_draft, scope: options.scope,
                command, review_all, request_key: options.request_key.clone(), thread: options.thread,
                supplied_thread: options.thread.is_some(), kind: options.kind, reason: options.reason.clone(),
                criteria: options.criteria.clone(), operations: options.operations.clone(), exposure,
                decision: None,
            };
            let notify = supervised && matches!(outcome, Outcome::Stage);
            notices::stage(tx, &mut buffer, &mut candidate, &context.humans, notify).await?;
            store::insert(tx, &candidate).await?;
            let event = NewEvent::new(types::PLAN_STAGED, author)?.data(json!({"plan":candidate.name,"version":version}))?;
            buffer.append(tx, &event, now).await?;
            let decision = match outcome {
                Outcome::Stage => None,
                Outcome::Terminal(approval) => Some(PlanDecision {
                    action: "terminal_consent".into(), actor: candidate.author.clone(), at: now,
                    reason: Some(approval), tasks: vec![], delegation_digest: None,
                }),
                Outcome::Delegated { digest, reason } => Some(PlanDecision {
                    action: "delegated".into(), actor: candidate.author.clone(), at: now,
                    reason: Some(reason), tasks: vec![], delegation_digest: Some(digest),
                }),
            };
            if let Some(decision) = decision {
                candidate.decision = Some(if candidate.kind == CandidateKind::Adoption {
                    adoption::publish(tx, &mut buffer, &candidate, options.preview_digest.as_deref(), decision).await?
                } else {
                    publish(tx, &mut buffer, actor, &candidate, (plan, models), context.review_all, decision).await?
                });
            }
            let mut saved = PlanPreview::saved(candidate, count);
            saved.route = route;
            saved.escalations = escalations;
            #[cfg(feature = "failpoints")]
            fail::fail_point!("plan_prepare_in_transaction", |_| Err(
                crate::services::fired("plan_prepare_in_transaction").into()
            ));
            Ok(saved)
        }).await?;
        #[cfg(feature = "failpoints")]
        fail::fail_point!("plan_prepare_after_commit", |_| Err(
            crate::services::fired("plan_prepare_after_commit").into()
        ));
        self.bus.publish(buffer);
        Ok(preview)
    }

    /// Prepares an amendment or an adoption through the same route as a plan: under a granted delegation that covers it, main publishes it; otherwise a person decides it, or personal main publishes it with the user's words.
    pub async fn propose_replan(
        &self,
        actor: &Actor,
        input: ReplanInput,
        registry: Option<&Store>,
    ) -> Result<PlanPreview, TaskError> {
        // Only adopt operations make an adoption; a mix is refused by the amendment rules.
        let kind = if !input.operations.is_empty()
            && input
                .operations
                .iter()
                .all(|op| matches!(op, Operation::Adopt { .. }))
        {
            CandidateKind::Adoption
        } else {
            CandidateKind::Amendment
        };
        let options = PlanOptions {
            name: input.name,
            expected_version: input.expected_version,
            request_key: input.request_key,
            summary: input.summary,
            scope: Some(input.scope),
            thread: input.thread,
            dry_run: input.dry_run,
            approval: input.approval,
            draft_digest: None,
            kind,
            reason: Some(input.reason),
            criteria: input.criteria,
            operations: input.operations,
            exposure: input.exposure,
            preview_digest: input.preview_digest,
        };
        self.prepare_plan(
            actor,
            PlanSource::Direct(input.tasks, input.models),
            options,
            registry,
        )
        .await
    }

    pub async fn decide_plan(
        &self,
        actor: &Actor,
        name: &str,
        version: u32,
        approve: bool,
        reason: Option<&str>,
        registry: Option<&Store>,
    ) -> Result<PlanCandidate, TaskError> {
        policy::can_decide_plan(&Starter::of(actor, None)).map_err(FoldError::from)?;
        valid_name(name)?;
        if version == 0
            || (approve && reason.is_some())
            || (!approve && reason.is_none_or(|s| s.trim().is_empty()))
        {
            return Err(invalid(
                "choose a positive plan version; give a reason only when requesting changes",
            )
            .into());
        }
        let action = if approve {
            "approve_and_publish"
        } else {
            "request_changes"
        };
        let context = Context::read(self, registry).await?;
        let mut buffer = EventBuffer::new();
        let result = self
            .store
            .write(async |tx| {
                let now = self.clock.now();
                let mut candidate = store::get(tx.conn(), name, Some(version))
                    .await?
                    .ok_or_else(missing)?;
                if let Some(previous) = &candidate.decision {
                    if previous.action == action && previous.reason.as_deref() == reason {
                        return Ok(candidate);
                    }
                    return Err(TaskError::from(conflict()));
                }
                if candidate.latest_version != version {
                    return Err(stale(candidate.latest_version).into());
                }
                let decision = PlanDecision {
                    action: action.into(),
                    actor: actor.event_actor().to_string(),
                    at: now,
                    reason: reason.map(str::to_owned),
                    tasks: vec![],
                    delegation_digest: None,
                };
                let decision = if approve && candidate.kind == CandidateKind::Adoption {
                    adoption::approve(tx, &mut buffer, &context, &candidate, decision).await?
                } else if approve {
                    if let Some(scope) = candidate.scope {
                        super::refuse_goal_write(tx.conn(), &Starter::Human, scope.goal).await?;
                    }
                    let publisher = publisher(tx, &candidate).await?;
                    let areas = area_labels(tx.conn()).await?;
                    let (plan, models) = restore(&candidate, &areas, context.review_all)?;
                    let problems = context
                        .problems(
                            tx,
                            candidate.kind,
                            &plan,
                            &models,
                            &areas,
                            candidate.scope,
                            &candidate.operations,
                        )
                        .await?;
                    if !problems.is_empty() {
                        return Err(drafts::draft_refused(name, &problems).into());
                    }
                    if let Some(scope) = candidate.scope {
                        let change = route::Change {
                            kind: candidate.kind,
                            scope,
                            plan: &plan,
                            models: &models,
                            operations: &candidate.operations,
                            criteria: &candidate.criteria,
                            exposure: &candidate.exposure,
                        };
                        let facts = route::facts(tx.conn(), &change, &areas).await?;
                        if let Some(problem) = check_amendment(&facts).into_iter().next() {
                            return Err(with_actor_hint(problem, &Starter::Human).into());
                        }
                    }
                    // An edge of an operation that someone added or made impossible after staging refuses here, and the person's step is to return the change.
                    publish(
                        tx,
                        &mut buffer,
                        &publisher,
                        &candidate,
                        (plan, models),
                        context.review_all,
                        decision,
                    )
                    .await
                    .map_err(|error| match error {
                        TaskError::Fold(error) if candidate.kind != CandidateKind::Plan => {
                            TaskError::Fold(with_actor_hint(error, &Starter::Human))
                        }
                        other => other,
                    })?
                } else {
                    record_decision(tx, &mut buffer, &candidate, &decision).await?;
                    decision
                };
                notices::decided(tx, &mut buffer, &candidate, &decision).await?;
                candidate.decision = Some(decision);
                #[cfg(feature = "failpoints")]
                fail::fail_point!("plan_decide_in_transaction", |_| Err(
                    crate::services::fired("plan_decide_in_transaction").into()
                ));
                Ok(candidate)
            })
            .await?;
        #[cfg(feature = "failpoints")]
        fail::fail_point!("plan_decide_after_commit", |_| Err(crate::services::fired(
            "plan_decide_after_commit"
        )
        .into()));
        self.bus.publish(buffer);
        Ok(result)
    }
}

struct Context {
    review_all: ReviewAll,
    humans: BTreeSet<HumanName>,
}

impl Context {
    async fn read(service: &TaskService, registry: Option<&Store>) -> Result<Self, TaskError> {
        let humans = match registry {
            Some(registry) => projects::list_humans(registry.read())
                .await?
                .into_iter()
                .collect(),
            None => BTreeSet::new(),
        };
        Ok(Self {
            humans,
            review_all: service.human_review_all().await,
        })
    }

    /// An amendment may create no task, so only a plan needs at least one.
    #[expect(
        clippy::too_many_arguments,
        reason = "the plan's own inputs plus the operations whose adopted tasks join the milestone order"
    )]
    async fn problems(
        &self,
        tx: &mut WriteTx,
        kind: CandidateKind,
        plan: &[PlannedTask],
        models: &BTreeMap<String, String>,
        areas: &[(AreaName, LabelName)],
        scope: Option<MilestoneScope>,
        operations: &[Operation],
    ) -> Result<Vec<FoldError>, TaskError> {
        let facts = drafts::draft_facts(tx.conn(), plan, areas.to_vec()).await?;
        let mut problems = if plan.is_empty() && kind != CandidateKind::Plan {
            Vec::new()
        } else {
            check_draft_plan(plan, &facts)
        };
        for (index, task) in plan.iter().enumerate() {
            if let Some(name) = task.human_review.as_ref().and_then(|r| r.reviewer.as_ref())
                && !self.humans.contains(name)
            {
                problems.push(
                    FoldError::new(codes::UNKNOWN_HUMAN, "a named reviewer is not registered")
                        .with_detail("position", json!(index + 1))
                        .with_hint("select a registered reviewer or remove the reviewer name"),
                );
            }
            if let Some(model) = models.get(&task.key) {
                check_model(model)?;
            }
        }
        if let Some(scope) = scope {
            let adopted: Vec<TaskId> = operations
                .iter()
                .filter_map(|op| match op {
                    Operation::Adopt { task } => Some(*task),
                    _ => None,
                })
                .collect();
            scope::check(tx.conn(), kind, scope, plan, &adopted, &facts).await?;
        } else if problems.is_empty() && plan.iter().any(|task| task.parent.is_some()) {
            let needs = store::prerequisites(tx.conn()).await?;
            if !needs.is_empty() {
                let owners = store::owners(tx.conn()).await?;
                fold_core::tasks::milestones::check_order(
                    None,
                    plan,
                    &facts.edges,
                    &owners,
                    &needs,
                )?;
            }
        }
        Ok(problems)
    }
}

fn draft_digest(command: &str, review_all: bool, draft: &str, options: &PlanOptions) -> String {
    let mut hash = blake3::Hasher::new_derive_key("fold milestone draft preview v1");
    for value in [draft, &options.name, &options.summary, command] {
        hash.update(&(value.len() as u64).to_le_bytes());
        hash.update(value.as_bytes());
    }
    hash.update(&options.expected_version.to_le_bytes());
    hash.update(&[u8::from(review_all)]);
    if let Some(scope) = options.scope {
        for n in [
            scope.goal.number(),
            scope.goal_version,
            scope.milestone.number(),
            scope.expected_plan_revision,
        ] {
            hash.update(&n.to_le_bytes());
        }
    }
    hash.finalize().to_hex().to_string()
}

fn replay(
    previous: PlanCandidate,
    options: &PlanOptions,
    source: &PlanSource<'_>,
    areas: &[(AreaName, LabelName)],
) -> Result<PlanPreview, TaskError> {
    let requested_thread = previous.thread.filter(|_| previous.supplied_thread);
    let command = frozen::read(&previous.command)?;
    let same_source = match source {
        PlanSource::Draft(name) => {
            previous.source_draft.as_deref() == Some(*name)
                && options.draft_digest.as_deref().is_none_or(|value| {
                    value == draft_digest(&previous.command, previous.review_all, name, options)
                })
        }
        PlanSource::Direct(tasks, models) => {
            let mut incoming = frozen::freeze(tasks, models, areas);
            for (task, old) in incoming.iter_mut().zip(&command) {
                task.area = old.area.clone();
            }
            previous.source_draft.is_none() && incoming == command
        }
    };
    let (_, frozen_models) = self::command(&previous, None)?;
    let same_exposure = previous.exposure == options.exposure.with_models(frozen_models.values());
    let same_consent = previous.decision.as_ref().is_none_or(|d| {
        d.action != "terminal_consent"
            || (d.reason == options.approval
                && (previous.source_draft.is_none() || options.draft_digest.is_some()))
    });
    if !same_source
        || !same_exposure
        || !same_consent
        || previous.kind != options.kind
        || previous.reason != options.reason
        || previous.criteria != options.criteria
        || previous.operations != options.operations
        || previous.name != options.name
        || Some(previous.version) != options.expected_version.checked_add(1)
        || previous.summary != options.summary
        || previous.scope != options.scope
        || options.thread != requested_thread
    {
        return Err(FoldError::new(codes::PLAN_REQUEST_CONFLICT,"this key names a different plan command")
            .with_details([("plan",json!(previous.name)),("version",json!(previous.version))])
            .with_hint("call get_plan_candidate to recover the existing receipt or use a new key for a different command").into());
    }
    Ok(PlanPreview::saved(previous, command.len()))
}

async fn publisher(tx: &mut WriteTx, candidate: &PlanCandidate) -> Result<Actor, TaskError> {
    let worker = WorkerName::parse(&candidate.author)
        .map_err(|_| StoreError::Corrupt("plan_candidates.author"))?;
    let agent = worker.agent();
    let row = agents::find_agent(tx.conn(), &agent)
        .await?
        .ok_or_else(|| stale(candidate.version))?;
    let tags = agents::tags(tx.conn(), row.id).await?;
    let author = Actor::Agent(AgentActor {
        worker,
        agent,
        tags,
    });
    if !supervised(tx.conn(), &author).await? {
        return Err(stale(candidate.version).into());
    }
    Ok(author)
}

type Command = (Vec<PlannedTask>, BTreeMap<String, String>);

fn restore(
    candidate: &PlanCandidate,
    areas: &[(AreaName, LabelName)],
    review_all: ReviewAll,
) -> Result<Command, TaskError> {
    if (review_all != ReviewAll::Off) != candidate.review_all {
        return Err(stale(candidate.version).into());
    }
    command(candidate, Some(areas))
}

/// The frozen command as tasks and models. With `areas`, a task whose area changed since the plan was frozen makes the candidate stale.
fn command(
    candidate: &PlanCandidate,
    areas: Option<&[(AreaName, LabelName)]>,
) -> Result<Command, TaskError> {
    let frozen = frozen::read(&candidate.command)?;
    let mut tasks = Vec::with_capacity(frozen.len());
    let mut models = BTreeMap::new();
    for mut item in frozen {
        if let Some(model) = item.model.take() {
            models.insert(item.key.clone(), model);
        }
        let area = item.area.take();
        let task = item.into_task()?;
        if let Some(areas) = areas {
            let current = areas
                .iter()
                .find(|(_, label)| task.labels.contains(label))
                .map(|(name, _)| name.as_str());
            if area.as_deref() != current {
                return Err(stale(candidate.version).into());
            }
        }
        tasks.push(task);
    }
    Ok((tasks, models))
}

async fn publish(
    tx: &mut WriteTx,
    buffer: &mut EventBuffer,
    actor: &Actor,
    candidate: &PlanCandidate,
    (plan, models): Command,
    review_all: ReviewAll,
    mut decision: PlanDecision,
) -> Result<PlanDecision, TaskError> {
    let starter = starter_of(tx, actor).await?;
    policy::can_prepare_plan(&starter).map_err(FoldError::from)?;
    let now = decision.at;
    let created = insert_change(
        tx,
        buffer,
        actor,
        &starter,
        &plan,
        &candidate.operations,
        review_all,
        now,
    )
    .await?;
    for (key, id) in &created {
        if let Some(model) = models.get(key) {
            tasks::set_model(tx, *id, Some(model), now).await?;
        }
    }
    if let Some(name) = &candidate.source_draft {
        let draft = plans::find_plan(tx.conn(), name)
            .await?
            .ok_or_else(|| drafts::plan_missing(name))?;
        let receipt = format!(
            "{} approved {} v{}",
            decision.actor, candidate.name, candidate.version
        );
        let publication = Publication {
            summary: &candidate.summary,
            approval: decision.reason.as_deref().unwrap_or(&receipt),
            approved_at: now,
            now,
        };
        plans::publish(tx, draft.id, &publication, &created).await?;
    }
    decision.tasks = created;
    record_decision(tx, buffer, candidate, &decision).await?;
    Ok(decision)
}

async fn record_decision(
    tx: &mut WriteTx,
    buffer: &mut EventBuffer,
    candidate: &PlanCandidate,
    decision: &PlanDecision,
) -> Result<(), TaskError> {
    store::decide(tx, candidate, decision).await?;
    let by = fold_core::EventActor::parse(&decision.actor)?;
    let event = NewEvent::new(types::PLAN_DECIDED, by.clone())?.data(
        json!({"plan":candidate.name,"version":candidate.version,"action":decision.action}),
    )?;
    buffer.append(tx, &event, decision.at).await?;
    if let Some(scope) = candidate.scope
        && let Some(route) = route_of(&decision.action)
    {
        let event = NewEvent::new(types::MILESTONE_PLAN_PUBLISHED,by)?.data(json!({"plan":candidate.name,"version":candidate.version,"milestone":scope.milestone,"goal":scope.goal,"goal_version":scope.goal_version,"revision":u64::from(scope.expected_plan_revision)+1,"kind":candidate.kind.as_str(),"route":route}))?;
        buffer.append(tx, &event, decision.at).await?;
        super::evidence::settle_goal(
            tx,
            buffer,
            scope.goal,
            scope.goal_version,
            Some(scope.milestone),
            decision.at,
        )
        .await?;
    }
    Ok(())
}

/// How a published decision reached the board; `None` for a return.
pub fn route_of(action: &str) -> Option<&'static str> {
    match action {
        "delegated" => Some("delegated"),
        "approve_and_publish" => Some("human"),
        "terminal_consent" => Some("terminal"),
        _ => None,
    }
}

/// Inserts the revision's new tasks, then the edges its operations add, and recomputes the tasks they change. A split and a retry are placed by the parent links of their new tasks; an order and a prerequisite add a direct edge, through the same DAG rules as `add_dependency`.
#[expect(
    clippy::too_many_arguments,
    reason = "the plan insert's own inputs plus the operations"
)]
async fn insert_change(
    tx: &mut WriteTx,
    buffer: &mut EventBuffer,
    actor: &Actor,
    starter: &Starter,
    plan: &[PlannedTask],
    operations: &[Operation],
    review_all: ReviewAll,
    now: Timestamp,
) -> Result<Vec<(String, TaskId)>, TaskError> {
    let created = if plan.is_empty() {
        Vec::new()
    } else {
        insert_plan_in_tx(
            tx,
            buffer,
            actor,
            PlanGate::Publisher(starter),
            plan,
            review_all,
            now,
        )
        .await?
    };
    let mut seeds = Vec::new();
    for operation in operations {
        let (task, needs) = match operation {
            Operation::Order { task, after } => (*task, *after),
            Operation::AddPrerequisite { task, needs } => {
                let needs = match needs {
                    PlanRef::Existing(id) => *id,
                    PlanRef::Key(key) => created
                        .iter()
                        .find(|(created, _)| created == key)
                        .map(|(_, id)| *id)
                        .ok_or(StoreError::Corrupt("plan_operations.new_key"))?,
                };
                (*task, needs)
            }
            _ => continue,
        };
        add_edge_in_tx(
            tx,
            buffer,
            task,
            needs,
            DependencyOrigin::Direct,
            actor,
            now,
        )
        .await?;
        seeds.push(task);
    }
    if !seeds.is_empty() {
        buffer.extend(recompute(tx, &seeds, now).await?.events);
    }
    Ok(created)
}
