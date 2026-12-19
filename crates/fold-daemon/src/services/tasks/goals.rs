use fold_core::events::types;
use fold_core::tasks::delegation::DelegationStanding;
use fold_core::tasks::goals::{GoalDecision, GoalDecisionAction, GoalDraft, check_request_key};
use fold_core::{
    Actor, AddressedAs, FoldError, GoalId, MessageBody, MessageId, MilestoneId, NewEvent,
    Recipient, Target, Timestamp, WorkerName, codes, policy,
};
use fold_store::tasks::goals::{self, GoalCommand, GoalPage, GoalVersion, NewVersion};
use fold_store::{SqliteConnection, StoreError, WriteTx};
use serde_json::json;

use super::views::main_agents;
use super::{TaskError, TaskService};
use crate::services::agents::starter_of;
use crate::services::events::EventBuffer;
use crate::services::messages::send_from_fold_in_tx;

mod control;
mod delegation;
mod transfer;
pub use control::{
    ClaimImpactView, ControlCommand, GoalControlOutcome, GoalControlView, GoalImpactView,
    GoalLifecycleView, QueuedImpactView, WorkspaceImpactView,
};
pub(crate) use control::{
    ProgressFacts, cancelled, held_tasks, hold_refusal, lifecycle_view, refuse_goal_write,
};
pub use delegation::{DelegationView, MAX_REVOKE_REASON_CHARS};
pub use transfer::{OwnerRecordView, TaskOwnershipView, TaskTransferView, TransferCommand};

impl TaskService {
    /// A draft is a snapshot, not an approval or a plan. The same author's retry returns the
    /// original snapshot even after another author has drafted a successor.
    pub async fn draft_goal(
        &self,
        actor: &Actor,
        goal: Option<GoalId>,
        expected_goal_version: u32,
        request_key: &str,
        draft: &GoalDraft,
    ) -> Result<GoalVersion, TaskError> {
        check_request_key(request_key)?;
        if goal.is_none() != (expected_goal_version == 0) {
            return Err(FoldError::new(codes::INVALID_REQUEST, "the goal and base version do not match")
                .with_hint("use version 0 without a goal for a new draft, or give the goal and its current version")
                .into());
        }
        let checked = draft.validate()?;
        let author = actor.event_actor();
        let now = self.clock.now();
        let mut events = EventBuffer::new();
        let saved = self
            .store
            .write(async |tx| {
                let starter = starter_of(tx, actor).await?;
                policy::can_draft_goal(&starter).map_err(FoldError::from)?;
                super::evidence::require_unused_key(tx.conn(), author.as_str(), request_key)
                    .await?;
                if let Some((id, version, command)) =
                    goals::receipt(tx.conn(), author.as_str(), request_key).await?
                {
                    if command == GoalCommand::Draft
                        && goal.is_none_or(|goal| goal == id)
                        && expected_goal_version.checked_add(1) == Some(version)
                    {
                        let saved = load(tx.conn(), id, Some(version)).await?;
                        if &saved.draft == draft {
                            return Ok(saved);
                        }
                    }
                    return Err(TaskError::from(conflict(id, version)));
                }
                if let Some(id) = goal {
                    require_latest(tx.conn(), id, expected_goal_version).await?;
                    refuse_goal_write(tx.conn(), &starter, id).await?;
                }
                if let Some(terms) = &draft.delegation {
                    let areas: Vec<_> = fold_store::agents::list_areas(tx.conn())
                        .await?
                        .into_iter()
                        .map(|area| area.name)
                        .collect();
                    terms.validate(&areas, now)?;
                }
                let version = expected_goal_version.checked_add(1).ok_or_else(|| {
                    FoldError::new(codes::INVALID_REQUEST, "goal version limit reached")
                        .with_hint("start a new goal for the next outcome")
                })?;
                let saved = goals::insert(
                    tx,
                    NewVersion {
                        goal,
                        version,
                        actor: author.as_str(),
                        now,
                        request_key,
                        draft: checked,
                    },
                )
                .await?;
                let event = NewEvent::new(types::GOAL_DRAFTED, author)?
                    .data(json!({"goal": saved.summary.goal, "version": version}))?;
                events.append(tx, &event, now).await?;
                Ok(saved)
            })
            .await?;
        self.bus.publish(events);
        Ok(saved)
    }

    pub async fn submit_goal(
        &self,
        actor: &Actor,
        goal: GoalId,
        version: u32,
        request_key: &str,
    ) -> Result<GoalVersion, TaskError> {
        self.review_goal(actor, goal, version, request_key, None)
            .await
    }

    /// A version that proposes delegation terms takes [`GoalDecisionAction::ApproveWithDelegation`] or [`GoalDecisionAction::ApproveWithoutDelegation`]; the grant goes in the transaction of the approval.
    pub async fn decide_goal(
        &self,
        actor: &Actor,
        goal: GoalId,
        version: u32,
        request_key: &str,
        action: impl Into<GoalDecisionAction>,
        reason: Option<&str>,
    ) -> Result<GoalVersion, TaskError> {
        self.review_goal(
            actor,
            goal,
            version,
            request_key,
            Some((action.into(), reason)),
        )
        .await
    }

    /// The time a read of a goal version is shown at, which decides whether its delegation has expired.
    pub(crate) fn now(&self) -> Timestamp {
        self.clock.now()
    }

    async fn review_goal(
        &self,
        actor: &Actor,
        goal: GoalId,
        version: u32,
        request_key: &str,
        decision: Option<(GoalDecisionAction, Option<&str>)>,
    ) -> Result<GoalVersion, TaskError> {
        check_request_key(request_key)?;
        if version == 0 {
            return Err(
                FoldError::new(codes::INVALID_REQUEST, "goal versions start at 1")
                    .with_hint("read the latest goal and use its exact version")
                    .into(),
            );
        }
        let author = actor.event_actor();
        let person = actor;
        let mut events = EventBuffer::new();
        let saved = self
            .store
            .write(async |tx| {
                let starter = starter_of(tx, actor).await?;
                let command = match &decision {
                    Some((action, reason)) => {
                        policy::can_decide_goal(&starter).map_err(FoldError::from)?;
                        action.decision().check_reason(*reason)?;
                        GoalCommand::Decide(action.decision())
                    }
                    None => {
                        policy::can_submit_goal(&starter).map_err(FoldError::from)?;
                        GoalCommand::Submit
                    }
                };
                let actor = author.as_str();
                super::evidence::require_unused_key(tx.conn(), actor, request_key).await?;
                if let Some((id, revision, recorded)) =
                    goals::receipt(tx.conn(), actor, request_key).await?
                {
                    if (goal, version, command) != (id, revision, recorded) {
                        return Err(TaskError::from(conflict(id, revision)));
                    }
                    let saved = load(tx.conn(), goal, Some(version)).await?;
                    if let Some((action, reason)) = &decision {
                        action.check_choice(digest_of(&saved))?;
                        if *reason != saved.summary.review.reason.as_deref()
                            || !same_grant(action, &saved)
                        {
                            return Err(conflict(goal, version).into());
                        }
                    }
                    return Ok(saved);
                }
                require_latest(tx.conn(), goal, version).await?;
                refuse_goal_write(tx.conn(), &starter, goal).await?;
                let mut saved = load(tx.conn(), goal, Some(version)).await?;
                if let Some((action, _)) = &decision {
                    action.check_choice(digest_of(&saved))?;
                }
                let review = &saved.summary.review;
                let now = self.clock.now();
                let event = match &decision {
                    Some((action, reason)) => {
                        if review.submitted_at.is_none() {
                            return Err(not_pending(
                                goal,
                                version,
                                "submit the draft for review before deciding it",
                            )
                            .into());
                        }
                        if let Some(previous) = review.decision {
                            if previous == GoalDecision::Approve
                                && matches!(action, GoalDecisionAction::ApproveWithDelegation { .. })
                                && DelegationView::of(&saved, now)
                                    .is_some_and(|view| view.standing == DelegationStanding::Proposed)
                            {
                                return Err(not_pending(
                                    goal,
                                    version,
                                    "the version was approved plan by plan; grant its delegation with Grant delegation in Goals or with fld goal delegation grant",
                                )
                                .into());
                            }
                            if previous != action.decision()
                                || review.reason.as_deref() != *reason
                                || !same_grant(action, &saved)
                            {
                                return Err(already_decided(goal, version).into());
                            }
                            None
                        } else {
                            let grants = matches!(
                                action,
                                GoalDecisionAction::ApproveWithDelegation { .. }
                            );
                            if grants && let Some(terms) = &saved.draft.delegation {
                                delegation::check_grantable(tx.conn(), goal, version, terms, now)
                                    .await?;
                            }
                            goals::decide(
                                tx,
                                &mut saved.summary,
                                actor,
                                now,
                                action.decision(),
                                *reason,
                            )
                            .await?;
                            if action.decision() == GoalDecision::Approve {
                                check_active_order(tx.conn()).await?;
                            }
                            Some((
                                types::GOAL_DECIDED,
                                json!({"goal": goal, "version": version, "action": action.decision()}),
                            ))
                        }
                    }
                    None => {
                        if review.decision.is_some() {
                            return Err(already_decided(goal, version).into());
                        }
                        if review.submitted_at.is_none() {
                            saved.draft.check_submission()?;
                            if let Some(terms) = &saved.draft.delegation {
                                let areas: Vec<_> = fold_store::agents::list_areas(tx.conn())
                                    .await?
                                    .into_iter()
                                    .map(|area| area.name)
                                    .collect();
                                terms.validate(&areas, now)?;
                            }
                            goals::submit(tx, &mut saved.summary, actor, now).await?;
                            Some((
                                types::GOAL_SUBMITTED,
                                json!({"goal": goal, "version": version}),
                            ))
                        } else {
                            None
                        }
                    }
                };
                goals::record_receipt(tx, &saved.summary, actor, request_key, now).await?;
                if let Some((kind, data)) = event {
                    let event = NewEvent::new(kind, author)?.data(data)?;
                    events.append(tx, &event, now).await?;
                    if let Some((action, _)) = &decision {
                        if matches!(action, GoalDecisionAction::ApproveWithDelegation { .. }) {
                            delegation::record_grant(tx, &mut events, &mut saved, person, now)
                                .await?;
                        }
                        let text = decision_text(goal, version, action, saved.draft.delegation.is_some());
                        let told = tell_main_text(tx, &mut events, text, now).await?;
                        // The approval asks main for the next plan, so it is the planning wake of each milestone that needs one.
                        if let Some(message) = told
                            && action.decision() == GoalDecision::Approve
                        {
                            super::evidence::told_main(tx, goal, version, message, now).await?;
                        }
                    }
                }
                Ok(saved)
            })
            .await?;
        self.bus.publish(events);
        Ok(saved)
    }

    pub async fn goal(&self, goal: GoalId, version: Option<u32>) -> Result<GoalVersion, TaskError> {
        if version == Some(0) {
            return Err(
                FoldError::new(codes::INVALID_REQUEST, "goal versions start at 1")
                    .with_hint("omit the version to read the latest draft")
                    .into(),
            );
        }
        let mut conn = self
            .store
            .read()
            .acquire()
            .await
            .map_err(StoreError::from)?;
        load(&mut conn, goal, version).await
    }

    pub async fn goals(
        &self,
        after: Option<GoalId>,
        limit: Option<u32>,
        filter: goals::GoalFilter,
    ) -> Result<GoalPage, TaskError> {
        let limit = crate::services::page_limit(limit, 100)?.unwrap_or(25);
        let mut conn = self
            .store
            .read()
            .acquire()
            .await
            .map_err(StoreError::from)?;
        Ok(goals::list(&mut conn, after, limit, filter).await?)
    }

    /// Return the last version that included the milestone, with its criteria and prerequisites.
    pub async fn milestone(&self, id: MilestoneId) -> Result<GoalVersion, TaskError> {
        let mut conn = self
            .store
            .read()
            .acquire()
            .await
            .map_err(StoreError::from)?;
        let (goal, version) = goals::milestone_goal(&mut conn, id).await?.ok_or_else(|| {
            FoldError::new(codes::NOT_FOUND, format!("milestone {id} not found"))
                .with_hint("open the goal and choose a milestone from its outline")
        })?;
        load(&mut conn, goal, Some(version)).await
    }
}

impl TaskService {
    /// One page of a goal's history in time order, and the offset of the next page.
    pub async fn goal_history(
        &self,
        goal: GoalId,
        after: Option<u32>,
        limit: Option<u32>,
    ) -> Result<(Vec<goals::HistoryRow>, Option<u32>), TaskError> {
        let limit = crate::services::page_limit(limit, 500)?.unwrap_or(100);
        let offset = after.unwrap_or(0);
        let mut tx = self.store.read().begin().await.map_err(StoreError::from)?;
        if goals::latest_version(&mut tx, goal).await?.is_none() {
            return Err(missing(goal).into());
        }
        let mut rows = goals::history(&mut tx, goal, offset, limit + 1).await?;
        tx.commit().await.map_err(StoreError::from)?;
        let more = rows.len() > limit as usize;
        rows.truncate(limit as usize);
        let next = more.then(|| offset.saturating_add(limit));
        Ok((rows, next))
    }
}

fn digest_of(version: &GoalVersion) -> Option<&str> {
    version
        .delegation
        .as_ref()
        .map(|state| state.digest.as_str())
}

/// Two approvals of one version differ only in the grant written with them, so a retry or a second person's approval matches the recorded one only when it grants exactly as it did.
fn same_grant(action: &GoalDecisionAction, version: &GoalVersion) -> bool {
    match action {
        GoalDecisionAction::ApproveWithDelegation { .. } => {
            delegation::granted_with_approval(version)
        }
        GoalDecisionAction::ApproveWithoutDelegation => !delegation::granted_with_approval(version),
        GoalDecisionAction::Approve | GoalDecisionAction::Return => true,
    }
}

fn decision_text(goal: GoalId, version: u32, action: &GoalDecisionAction, terms: bool) -> String {
    match action {
        GoalDecisionAction::ApproveWithDelegation { .. } => format!(
            "A human approved #{goal} version {version} and granted its delegation. Read the terms in the delegation block of get_goal, then prepare the next milestone plan. A plan the terms do not cover still needs separate approval."
        ),
        GoalDecisionAction::Approve | GoalDecisionAction::ApproveWithoutDelegation => {
            let delegation = if terms { " without its delegation" } else { "" };
            format!(
                "A human approved #{goal} version {version}{delegation}. Read it with get_goal and prepare the next milestone plan. Each plan needs separate approval."
            )
        }
        GoalDecisionAction::Return => format!(
            "A human returned #{goal} version {version}. Read the reason with get_goal and save corrections as a new version."
        ),
    }
}

/// Tells every main agent of a human's goal decision through its Fold inbox, which wakes a supervised main that does not run. Returns the message, `None` when no main agent exists.
async fn tell_main_text(
    tx: &mut WriteTx,
    events: &mut EventBuffer,
    message: String,
    now: Timestamp,
) -> Result<Option<MessageId>, TaskError> {
    let main = main_agents(tx.conn()).await?;
    if main.is_empty() {
        return Ok(None);
    }
    let recipients = main
        .iter()
        .map(|agent| Recipient {
            target: Target::Worker(WorkerName::main(agent)),
            addressed_as: AddressedAs::Agent,
        })
        .collect();
    let body = MessageBody::parse(message)?;
    let sent = send_from_fold_in_tx(tx, events, recipients, (None, None), &body, now)
        .await
        .map_err(|error| TaskError::Fold(FoldError::from(error)))?;
    Ok(Some(sent.id))
}

/// Recheck after inserting a goal approval, before its transaction can commit.
async fn check_active_order(conn: &mut SqliteConnection) -> Result<(), TaskError> {
    use fold_store::tasks::{candidates, edges_conn};
    let needs = candidates::prerequisites(conn).await?;
    if needs.is_empty() {
        return Ok(());
    }
    let owners = candidates::owners(conn).await?;
    if owners.is_empty() {
        return Ok(());
    }
    let edges: Vec<_> = edges_conn(conn)
        .await?
        .into_iter()
        .map(|e| (e.task, e.needs))
        .collect();
    fold_core::tasks::milestones::check_order(None, &[], &edges, &owners, &needs)?;
    Ok(())
}

async fn require_latest(
    conn: &mut SqliteConnection,
    goal: GoalId,
    version: u32,
) -> Result<(), TaskError> {
    let current = goals::latest_version(conn, goal)
        .await?
        .ok_or_else(|| missing(goal))?;
    if current != version {
        return Err(FoldError::new(
            codes::GOAL_VERSION_STALE,
            format!("{goal} is at version {current}"),
        )
        .with_details([("goal", json!(goal)), ("current_version", json!(current))])
        .with_hint("read the latest goal and compare the changes before acting on that version")
        .into());
    }
    Ok(())
}

pub(super) fn conflict(goal: GoalId, version: u32) -> FoldError {
    FoldError::new(
        codes::GOAL_REQUEST_CONFLICT,
        format!("this request key already identifies {goal} version {version}"),
    )
    .with_details([("goal", json!(goal)), ("version", json!(version))])
    .with_hint("inspect the recorded version and use a new request key for a different command")
}

fn already_decided(goal: GoalId, version: u32) -> FoldError {
    not_pending(
        goal,
        version,
        "read the decision and save any changes in a new draft",
    )
}

fn not_pending(goal: GoalId, version: u32, hint: &'static str) -> FoldError {
    FoldError::new(
        codes::GOAL_NOT_PENDING,
        format!("{goal} version {version} is not awaiting a decision"),
    )
    .with_details([("goal", json!(goal)), ("version", json!(version))])
    .with_hint(hint)
}

pub(super) async fn load(
    conn: &mut SqliteConnection,
    goal: GoalId,
    version: Option<u32>,
) -> Result<GoalVersion, TaskError> {
    goals::get(conn, goal, version)
        .await?
        .ok_or_else(|| missing(goal).into())
}

fn missing(goal: GoalId) -> FoldError {
    FoldError::new(codes::NOT_FOUND, format!("no matching draft of {goal}"))
        .with_hint("list the goals in this project and choose an existing goal and version")
}
