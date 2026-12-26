use std::collections::{BTreeMap, BTreeSet};

use fold_core::events::types;
use fold_core::tasks::evidence::{self, Latest, Progress, Stage, Verdict, Waits, WorkRow};
use fold_core::tasks::goals::{ProofKind, check_request_key};
use fold_core::{
    Actor, AddressedAs, CheckRunId, EventActor, FoldError, GoalId, MessageBody, MessageId,
    MilestoneId, NewEvent, Recipient, RequestId, RevisionId, Target, TaskId, Timestamp, WorkerName,
    codes, policy,
};
use fold_store::tasks::evidence::{self as store, EvidenceRow, OutcomeRow};
use fold_store::tasks::goals::{self as saved, GoalVersion, ObligationCause, Responsible};
use fold_store::tasks::requests;
use fold_store::{SqliteConnection, StoreError, WriteTx};
use serde_json::json;

use super::{TaskError, TaskService, goals, views::main_agents};
use crate::services::agents::starter_of;
use crate::services::events::EventBuffer;
use crate::services::messages::send_from_fold_in_tx;

mod views;
pub use views::{
    CriterionProgress, DelegationProgress, DelegationUsageView, GoalEvidenceView, GoalMilestone,
    GoalMilestones, GoalProgress, MilestoneProgress, ObligationView, RetryUsageView,
    WorkCountsView,
};

#[derive(Debug)]
pub enum EvidenceSource {
    Human {
        revision: RevisionId,
        passed: bool,
    },
    Check {
        task: TaskId,
        run: CheckRunId,
    },
    Flow {
        task: TaskId,
        origin: String,
    },
    Regression {
        revision: RevisionId,
        request: RequestId,
    },
    Invalidate {
        number: u32,
    },
}

#[derive(Debug)]
pub struct LinkEvidence {
    pub version: u32,
    pub key: String,
    pub expected_scope: String,
    pub request_key: String,
    pub note: String,
    pub source: EvidenceSource,
}

pub(super) struct Assessment {
    pub progress: Progress,
    pub outcome: Option<OutcomeRow>,
    history: Vec<EvidenceRow>,
    work: Vec<WorkRow>,
}

impl TaskService {
    /// At a daemon start, tells main once of each state of an approved goal that needs it and that no earlier message told it of, such as a milestone that became ready to plan while no main agent existed. A state main was told of before the stop is not told again. Returns the number of goals whose state woke main.
    pub async fn rebuild_goal_wakes(&self) -> Result<usize, TaskError> {
        let mut events = EventBuffer::new();
        let woke = self
            .store
            .write(async |tx| rebuild_wakes(tx, &mut events, self.clock.now()).await)
            .await?;
        self.bus.publish(events);
        Ok(woke)
    }

    pub async fn goal_progress(
        &self,
        goal: GoalId,
        version: Option<u32>,
    ) -> Result<GoalProgress, TaskError> {
        if version == Some(0) {
            return Err(
                FoldError::new(codes::INVALID_REQUEST, "goal versions start at 1")
                    .with_hint("omit the version to inspect the latest draft")
                    .into(),
            );
        }
        let mut tx = self.store.read().begin().await.map_err(StoreError::from)?;
        let subject = goals::load(&mut tx, goal, version).await?;
        let status = assessment(&mut tx, &subject).await?;
        let result = views::present(&mut tx, subject, status, self.clock.now()).await?;
        tx.commit().await.map_err(StoreError::from)?;
        Ok(result)
    }

    /// The milestones of the latest or the given version of `goal`, each with its stage, published plan revision and work counts.
    pub async fn goal_milestones(
        &self,
        goal: GoalId,
        version: Option<u32>,
    ) -> Result<GoalMilestones, TaskError> {
        if version == Some(0) {
            return Err(
                FoldError::new(codes::INVALID_REQUEST, "goal versions start at 1")
                    .with_hint("omit the version to read the latest draft")
                    .into(),
            );
        }
        let mut tx = self.store.read().begin().await.map_err(StoreError::from)?;
        let subject = goals::load(&mut tx, goal, version).await?;
        let status = assessment(&mut tx, &subject).await?;
        let result = views::milestones(&mut tx, subject, &status.progress).await?;
        tx.commit().await.map_err(StoreError::from)?;
        Ok(result)
    }

    /// The association, any resulting deliveries and their notifications share one writer.
    /// A replay returns current progress, never a cached pass that was later withdrawn.
    pub async fn link_goal_evidence(
        &self,
        actor: &Actor,
        goal: GoalId,
        input: LinkEvidence,
    ) -> Result<GoalProgress, TaskError> {
        check_request_key(&input.request_key)?;
        let mut events = EventBuffer::new();
        let version = input.version;
        self.store.write(async |tx| {
            let starter = starter_of(tx,actor).await?;
            policy::can_link_goal_evidence(&starter,false).map_err(FoldError::from)?;
            let subject = goals::load(tx.conn(),goal,Some(version)).await?;
            super::refuse_goal_write(tx.conn(),&starter,goal).await?;
            let criterion = subject.draft.criteria.iter().find(|c| c.key == input.key)
                .ok_or_else(|| invalid("choose a criterion from this exact goal version"))?;
            policy::can_link_goal_evidence(&starter,criterion.proof == ProofKind::Human).map_err(FoldError::from)?;
            let author = actor.event_actor();
            if let Some((id,old)) = store::receipt(tx.conn(),author.as_str(),&input.request_key).await? {
                if id == goal && input.matches(goal,&old) {return Ok(());}
                return Err(TaskError::from(goals::conflict(id,old.version)));
            }
            if let Some((id,v,_)) = saved::receipt(tx.conn(),author.as_str(),&input.request_key).await? {
                return Err(goals::conflict(id,v).into());
            }
            if subject.summary.review.active_version != Some(version) {
                return Err(FoldError::new(codes::GOAL_NOT_APPROVED,"the evidence must name the active approved version")
                    .with_hint("read the active version in Goals and verify its criterion before linking evidence").into());
            }
            let note = input.note.trim();
            evidence::check_note(note)?;
            let mut status = assessment(tx.conn(),&subject).await?;
            let now = self.clock.now();
            let row = input.resolve(tx.conn(),goal,&status,criterion.proof,&author,now).await?;
            store::insert(tx,goal,&row).await?;
            let kind = if row.regression.is_some() {types::GOAL_REGRESSION_REPORTED} else {types::GOAL_EVIDENCE_LINKED};
            let event = NewEvent::new(kind,author)?.revision(row.revision)
                .data(json!({"goal":goal,"version":version,"criterion":row.key,"number":row.number,"passed":row.passed}))?;
            events.append(tx,&event,now).await?;
            status.history.push(row);
            status.progress = evaluate(tx.conn(),&subject,&status.work,&status.history).await?;
            settle(tx,&mut events,&subject,&status,now).await?;
            Ok(())
        }).await?;
        self.bus.publish(events);
        self.goal_progress(goal, Some(version)).await
    }
}

fn invalid(hint: &'static str) -> FoldError {
    FoldError::new(
        codes::GOAL_EVIDENCE_INVALID,
        "the result cannot establish this criterion",
    )
    .with_hint(hint)
}

fn stale() -> FoldError {
    FoldError::new(
        codes::GOAL_EVIDENCE_STALE,
        "the result does not cover the current work or evidence",
    )
    .with_hint("read the current evidence and tested revision, then verify the affected work again")
}

/// Names what holds the criterion back; the message shows the first few ids and the details hold them all.
fn blocked(waits: &Waits) -> FoldError {
    const SHOWN: usize = 5;
    let tasks: Vec<String> = waits.tasks.iter().map(ToString::to_string).collect();
    let unplanned: Vec<String> = waits.unplanned.iter().map(ToString::to_string).collect();
    let mut causes = Vec::new();
    if !tasks.is_empty() {
        let more = match tasks.len().saturating_sub(SHOWN) {
            0 => String::new(),
            more => format!(" and {more} more"),
        };
        let shown = &tasks[..tasks.len().min(SHOWN)];
        causes.push(format!("unfinished tasks {}{more}", shown.join(", ")));
    }
    if !unplanned.is_empty() {
        causes.push(format!(
            "milestones without planned work {}",
            unplanned.join(", ")
        ));
    }
    FoldError::new(
        codes::GOAL_EVIDENCE_BLOCKED,
        format!(
            "the work for this criterion is not complete: {}",
            causes.join("; ")
        ),
    )
    .with_details([("tasks", json!(tasks)), ("unplanned", json!(unplanned))])
    .with_hint(
        "finish or archive the tasks in details.tasks and plan the milestones in details.unplanned, then link the evidence again",
    )
}

pub(super) async fn require_unused_key(
    conn: &mut SqliteConnection,
    actor: &str,
    key: &str,
) -> Result<(), TaskError> {
    if let Some((goal, row)) = store::receipt(conn, actor, key).await? {
        return Err(goals::conflict(goal, row.version).into());
    }
    Ok(())
}

/// A revision alone cannot distinguish a scope extension, a non-code completion or
/// a concurrent correction. This is a precondition, not an authorization token.
fn snapshot(goal: GoalId, version: u32, key: &str, scope: &str, number: u32) -> String {
    let mut hash = blake3::Hasher::new_derive_key("fold criterion review v1");
    hash.update(&goal.number().to_le_bytes());
    hash.update(&version.to_le_bytes());
    hash.update(&number.to_le_bytes());
    hash.update(scope.as_bytes());
    hash.update(key.as_bytes());
    hash.finalize().to_hex().to_string()
}

impl LinkEvidence {
    fn matches(&self, goal: GoalId, row: &EvidenceRow) -> bool {
        if self.expected_scope != snapshot(goal, row.version, &row.key, &row.scope, row.number - 1)
        {
            return false;
        }
        if self.version != row.version || self.key != row.key || self.note.trim() != row.note {
            return false;
        }
        match &self.source {
            EvidenceSource::Human { revision, passed } => {
                row.task.is_none()
                    && row.regression.is_none()
                    && row.invalidates.is_none()
                    && row.revision == *revision
                    && row.passed == *passed
            }
            EvidenceSource::Check { task, run } => {
                row.task == Some(*task) && row.check == Some(*run)
            }
            EvidenceSource::Flow { task, origin } => {
                row.task == Some(*task) && row.origin.as_ref() == Some(origin)
            }
            EvidenceSource::Regression { revision, request } => {
                row.regression == Some(*request) && row.revision == *revision
            }
            EvidenceSource::Invalidate { number } => row.invalidates == Some(*number),
        }
    }

    async fn resolve(
        &self,
        conn: &mut SqliteConnection,
        goal: GoalId,
        status: &Assessment,
        kind: ProofKind,
        author: &EventActor,
        now: Timestamp,
    ) -> Result<EvidenceRow, TaskError> {
        let criterion = &status.progress.criteria[&self.key];
        let mut history = status
            .history
            .iter()
            .rev()
            .filter(|row| row.key == self.key);
        let last = history.clone().next();
        if self.expected_scope
            != snapshot(
                goal,
                self.version,
                &self.key,
                &criterion.scope,
                last.map_or(0, |r| r.number),
            )
        {
            return Err(stale().into());
        }
        let number = last
            .map_or(0, |row| row.number)
            .checked_add(1)
            .ok_or_else(|| invalid("submit a successor goal version"))?;
        let head = store::head(conn).await?;
        let mut row = EvidenceRow {
            version: self.version,
            key: self.key.clone(),
            number,
            actor: author.to_string(),
            created_at: now,
            passed: false,
            revision: head,
            check: None,
            task: None,
            origin: None,
            note: self.note.trim().to_owned(),
            scope: criterion.scope.clone(),
            request_key: self.request_key.clone(),
            regression: None,
            invalidates: None,
        };
        let source = match &self.source {
            EvidenceSource::Invalidate { number } => {
                if !last.is_some_and(|r| r.number == *number && r.invalidates.is_none()) {
                    return Err(stale().into());
                }
                row.invalidates = Some(*number);
                return Ok(row);
            }
            EvidenceSource::Regression { revision, request } => {
                if *revision != head || criterion.state == Verdict::Regressed {
                    return Err(stale().into());
                }
                if criterion.state != Verdict::Passed
                    && (status.outcome.is_none()
                        || !store::achievement_proof(conn, goal, self.version)
                            .await?
                            .iter()
                            .any(|(key, _)| key == &self.key))
                {
                    return Err(stale().into());
                }
                if requests::fetch(conn, *request).await?.is_none() {
                    return Err(
                        invalid("create a corrective request and give its request id").into(),
                    );
                }
                row.regression = Some(*request);
                return Ok(row);
            }
            EvidenceSource::Human { revision, passed } if kind == ProofKind::Human => {
                if !criterion.ready {
                    return Err(blocked(&criterion.waits).into());
                }
                if *revision != head {
                    return Err(stale().into());
                }
                row.passed = *passed;
                return Ok(row);
            }
            EvidenceSource::Check { task, run } if kind == ProofKind::Check => {
                row.check = Some(*run);
                store::check_source(conn, *run, *task)
                    .await?
                    .ok_or_else(|| {
                        invalid("choose a passed integration check for the published task and tree")
                    })?
            }
            EvidenceSource::Flow { task, origin } if kind == ProofKind::Flow => {
                row.origin = Some(origin.clone());
                store::flow_source(conn, *task, origin)
                    .await?
                    .ok_or_else(stale)?
            }
            _ => {
                return Err(
                    invalid("use the proof kind specified by the approved criterion").into(),
                );
            }
        };
        if !status
            .work
            .iter()
            .any(|w| w.owned && w.task == source.task && criterion.owners.contains(&w.milestone))
        {
            return Err(invalid(
                "select a task published for a milestone that owns this criterion",
            )
            .into());
        }
        if !criterion.ready && source.passed {
            return Err(blocked(&criterion.waits).into());
        }
        if row.origin.is_some()
            && status.work.iter().any(|work| {
                work.task != source.task
                    && criterion.owners.contains(&work.milestone)
                    && work.completion > source.boundary
            })
        {
            return Err(stale().into());
        }
        if let Some(regression) = history.clone().find(|r| r.regression.is_some())
            && (source.revision < regression.revision
                || !store::newer_than_regression(conn, goal, self.version, &self.key, source.order)
                    .await?)
        {
            return Err(stale().into());
        }
        if source.revision > head
            || criterion
                .revision
                .is_some_and(|required| source.revision < required)
        {
            return Err(stale().into());
        }
        if let Some(previous) = history.find(|r| r.task.is_some()) {
            let order = store::source_order(conn, previous)
                .await?
                .ok_or(StoreError::Corrupt("criterion_evidence source"))?;
            if source.order < order
                || previous.revision > source.revision
                || (source.order == order
                    && (previous.scope != criterion.scope
                        || last.is_some_and(|r| r.regression.is_some())))
            {
                return Err(stale().into());
            }
        }
        row.task = Some(source.task);
        row.revision = source.revision;
        row.passed = source.passed;
        Ok(row)
    }
}

/// How many goals one read of [`open_milestones`] takes at a time.
const GOAL_PAGE: u32 = 100;

/// The milestones of the active version of every approved goal that are not verified yet, in id order, all read on `conn`.
pub(crate) async fn open_milestones(
    conn: &mut SqliteConnection,
) -> Result<Vec<(fold_core::MilestoneId, Stage)>, TaskError> {
    let mut open = Vec::new();
    let mut after = None;
    loop {
        let page = saved::list(conn, after, GOAL_PAGE, saved::GoalFilter::Approved).await?;
        for summary in &page.goals {
            let Some(active) = summary.review.active_version else {
                continue;
            };
            let subject = goals::load(conn, summary.goal, Some(active)).await?;
            let assessed = assessment(conn, &subject).await?;
            open.extend(
                assessed
                    .progress
                    .milestones
                    .into_iter()
                    .filter(|(_, milestone)| milestone.stage != Stage::Verified)
                    .map(|(id, milestone)| (id, milestone.stage)),
            );
        }
        match page.next {
            Some(next) => after = Some(next),
            None => break,
        }
    }
    open.sort_by_key(|(id, _)| *id);
    Ok(open)
}

pub(super) async fn assessment(
    conn: &mut SqliteConnection,
    subject: &GoalVersion,
) -> Result<Assessment, TaskError> {
    let (goal, version) = (subject.summary.goal, subject.summary.version);
    let work = store::work(conn, goal, version).await?;
    let history = store::history(conn, goal, version).await?;
    let outcome = store::outcome(conn, goal, version).await?;
    let progress = evaluate(conn, subject, &work, &history).await?;
    Ok(Assessment {
        progress,
        outcome,
        history,
        work,
    })
}

async fn evaluate(
    conn: &mut SqliteConnection,
    subject: &GoalVersion,
    work: &[WorkRow],
    history: &[EvidenceRow],
) -> Result<Progress, TaskError> {
    let mut latest = BTreeMap::new();
    for row in history.iter().rev() {
        if latest.contains_key(row.key.as_str()) {
            continue;
        }
        let verdict = if row.invalidates.is_some() {
            Verdict::Invalidated
        } else if row.regression.is_some() {
            Verdict::Regressed
        } else if let (Some(task), Some(origin)) = (row.task, row.origin.as_deref()) {
            match store::flow_source(conn, task, origin).await? {
                None => Verdict::Stale,
                Some(source) if source.passed => Verdict::Passed,
                Some(_) => Verdict::Failed,
            }
        } else if row.passed {
            Verdict::Passed
        } else {
            Verdict::Failed
        };
        latest.insert(
            row.key.as_str(),
            Latest {
                number: row.number,
                verdict,
                scope: &row.scope,
                revision: row.revision,
            },
        );
    }
    let active = subject.summary.review.active_version == Some(subject.summary.version);
    Ok(evidence::evaluate(
        &subject.draft,
        &subject.milestone_ids,
        work,
        &latest,
        active,
    )?)
}

pub(super) async fn settle_changed(
    tx: &mut WriteTx,
    buffer: &mut EventBuffer,
    tasks: &[TaskId],
    now: Timestamp,
) -> Result<(), TaskError> {
    for (goal, version) in store::affected(tx.conn(), tasks).await? {
        settle_goal(tx, buffer, goal, version, None, now).await?;
    }
    Ok(())
}

/// Settles one goal version after a change of its work. `published` names the milestone whose plan was just published, which opens the obligations of the criteria it serves.
pub(super) async fn settle_goal(
    tx: &mut WriteTx,
    buffer: &mut EventBuffer,
    goal: GoalId,
    version: u32,
    published: Option<MilestoneId>,
    now: Timestamp,
) -> Result<(), TaskError> {
    // A cancelled goal takes no derived write: no verification, achievement or notice.
    if goals::cancelled(tx.conn(), goal).await? {
        return Ok(());
    }
    let subject = goals::load(tx.conn(), goal, Some(version)).await?;
    let status = assessment(tx.conn(), &subject).await?;
    open_obligations(tx, &subject, &status.progress, published, now).await?;
    settle(tx, buffer, &subject, &status, now).await
}

/// Opens the verification obligation of each criterion that a just published plan serves or whose proof is due. An obligation that is open already stays as it is.
async fn open_obligations(
    tx: &mut WriteTx,
    subject: &GoalVersion,
    progress: &Progress,
    published: Option<MilestoneId>,
    now: Timestamp,
) -> Result<(), TaskError> {
    let (goal, version) = (subject.summary.goal, subject.summary.version);
    if subject.summary.review.active_version != Some(version) {
        return Ok(());
    }
    for criterion in &subject.draft.criteria {
        let state = &progress.criteria[&criterion.key];
        let cause = match published {
            Some(milestone) if state.owners.contains(&milestone) => {
                ObligationCause::PlanPublished(milestone)
            }
            _ if state.ready => ObligationCause::ProofDue,
            _ => continue,
        };
        let responsible = match criterion.proof {
            ProofKind::Human => Responsible::Human,
            ProofKind::Check | ProofKind::Flow => Responsible::Main,
        };
        saved::open_obligation(
            tx,
            goal,
            version,
            &criterion.key,
            responsible,
            &criterion.target,
            cause,
            now,
        )
        .await?;
    }
    Ok(())
}

/// Each required check or flow criterion of the version whose proof is due, with the review snapshot of its current scope and latest evidence.
fn due_proofs(subject: &GoalVersion, status: &Assessment) -> Vec<(String, String)> {
    let (goal, version) = (subject.summary.goal, subject.summary.version);
    subject
        .draft
        .criteria
        .iter()
        .filter(|c| c.required && c.proof != ProofKind::Human)
        .filter_map(|c| {
            let state = &status.progress.criteria[&c.key];
            if !state.ready || state.state == Verdict::Passed {
                return None;
            }
            let number = status
                .history
                .iter()
                .rev()
                .find(|r| r.key == c.key)
                .map_or(0, |r| r.number);
            Some((
                c.key.clone(),
                snapshot(goal, version, &c.key, &state.scope, number),
            ))
        })
        .collect()
}

/// The states of an active goal version that main owes an action for: each milestone that needs a plan, and each required check or flow criterion whose proof is due. Each is named by its milestone or by the criterion's review snapshot, so a daemon start finds the names the live path wrote.
fn owed(subject: &GoalVersion, status: &Assessment) -> BTreeSet<String> {
    let version = subject.summary.version;
    if subject.summary.review.active_version != Some(version) || status.progress.achieved {
        return BTreeSet::new();
    }
    let mut subjects: BTreeSet<String> = status
        .progress
        .milestones
        .iter()
        .filter(|(_, milestone)| milestone.stage == Stage::NeedsPlan)
        .map(|(id, _)| format!("needs_plan:{id}"))
        .collect();
    subjects.extend(
        due_proofs(subject, status)
            .into_iter()
            .map(|(_, snapshot)| format!("verify:{snapshot}")),
    );
    subjects
}

/// Tells every main agent of the states in `subjects` that it was not told of yet, in one message, and records them with it. With no main agent nothing is recorded, so the next settle or daemon start tells the main agent that exists then.
async fn wake_main(
    tx: &mut WriteTx,
    buffer: &mut EventBuffer,
    subject: &GoalVersion,
    status: &Assessment,
    subjects: BTreeSet<String>,
    now: Timestamp,
) -> Result<bool, TaskError> {
    let (goal, version) = (subject.summary.goal, subject.summary.version);
    let told = saved::woken(tx.conn(), goal, version).await?;
    let fresh: BTreeSet<String> = subjects.difference(&told).cloned().collect();
    if fresh.is_empty() {
        return Ok(false);
    }
    let recipients: Vec<_> = main_agents(tx.conn())
        .await?
        .iter()
        .map(|name| Recipient {
            target: Target::Worker(WorkerName::main(name)),
            addressed_as: AddressedAs::Agent,
        })
        .collect();
    if recipients.is_empty() {
        return Ok(false);
    }
    let next = views::next(subject, &status.progress);
    let body = MessageBody::parse(format!(
        "Progress on #{goal} v{version}. {next} Read get_goal_progress before acting."
    ))?;
    let message = send_from_fold_in_tx(tx, buffer, recipients, (None, None), &body, now)
        .await
        .map_err(FoldError::from)?;
    saved::record_wakes(tx, goal, version, &fresh, message.id, now).await?;
    Ok(true)
}

/// Records the states main owes an action for as told by `message`, which the caller already sent to main, so neither a later settle nor a daemon start tells main of them again.
pub(super) async fn told_main(
    tx: &mut WriteTx,
    goal: GoalId,
    version: u32,
    message: MessageId,
    now: Timestamp,
) -> Result<(), TaskError> {
    let subject = goals::load(tx.conn(), goal, Some(version)).await?;
    let status = assessment(tx.conn(), &subject).await?;
    let told = saved::woken(tx.conn(), goal, version).await?;
    let fresh: BTreeSet<String> = owed(&subject, &status).difference(&told).cloned().collect();
    saved::record_wakes(tx, goal, version, &fresh, message, now).await?;
    Ok(())
}

/// Rebuilds the wakes main is owed from the stored state of every approved goal, as a daemon start does: a state main was told of stays told, and each other state that needs main reaches it once. Returns the number of goals whose state woke main.
pub(super) async fn rebuild_wakes(
    tx: &mut WriteTx,
    buffer: &mut EventBuffer,
    now: Timestamp,
) -> Result<usize, TaskError> {
    let mut woke = 0;
    let mut after = None;
    loop {
        let page = saved::list(tx.conn(), after, GOAL_PAGE, saved::GoalFilter::Approved).await?;
        for summary in &page.goals {
            let Some(active) = summary.review.active_version else {
                continue;
            };
            let subject = goals::load(tx.conn(), summary.goal, Some(active)).await?;
            let status = assessment(tx.conn(), &subject).await?;
            let subjects = owed(&subject, &status);
            woke += usize::from(wake_main(tx, buffer, &subject, &status, subjects, now).await?);
        }
        match page.next {
            Some(next) => after = Some(next),
            None => break,
        }
    }
    Ok(woke)
}

async fn settle(
    tx: &mut WriteTx,
    buffer: &mut EventBuffer,
    subject: &GoalVersion,
    status: &Assessment,
    now: Timestamp,
) -> Result<(), TaskError> {
    let (goal, version) = (subject.summary.goal, subject.summary.version);
    let mut subjects = owed(subject, status);
    for (&id, milestone) in &status.progress.milestones {
        if milestone.stage == Stage::Verified
            && store::verified(tx, goal, version, id, &milestone.scope, now).await?
        {
            let event = NewEvent::new(types::MILESTONE_VERIFIED, EventActor::fold())?
                .data(json!({"goal":goal,"version":version,"milestone":id}))?;
            buffer.append(tx, &event, now).await?;
            subjects.insert(format!("verified:{id}:{}", milestone.scope));
        }
    }
    if status.progress.achieved && status.outcome.is_none() {
        let revision = store::head(tx.conn()).await?;
        let mut proof = Vec::new();
        for criterion in subject.draft.criteria.iter().filter(|c| c.required) {
            let row = status
                .history
                .iter()
                .rev()
                .find(|row| row.key == criterion.key)
                .ok_or(StoreError::Corrupt("goal outcome proof"))?;
            proof.push((criterion.key.clone(), row.number));
        }
        store::achieve(tx, goal, version, revision, &proof, now).await?;
        let event = NewEvent::new(types::GOAL_ACHIEVED, EventActor::fold())?
            .revision(revision)
            .data(json!({"goal":goal,"version":version}))?;
        buffer.append(tx, &event, now).await?;
        subjects.insert("achieved".to_owned());
    }
    let mut due = false;
    for (key, snapshot) in due_proofs(subject, status) {
        due |= store::notify(tx, goal, version, &key, &snapshot, now).await?;
    }
    if due {
        let event = NewEvent::new(types::GOAL_VERIFICATION_NEEDED, EventActor::fold())?
            .data(json!({"goal":goal,"version":version}))?;
        buffer.append(tx, &event, now).await?;
    }
    wake_main(tx, buffer, subject, status, subjects, now).await?;
    Ok(())
}
