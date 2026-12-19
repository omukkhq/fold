use fold_core::events::types;
use fold_core::tasks::delegation::{Delegation, DelegationStanding, standing};
use fold_core::tasks::goals::GoalDecisionAction;
use fold_core::{Actor, FoldError, GoalId, NewEvent, Timestamp, codes, policy};
use fold_store::tasks::goals::{self, DelegationState, GoalVersion};
use fold_store::{SqliteConnection, WriteTx};
use serde::{Deserialize, Serialize};
use serde_json::json;
use utoipa::ToSchema;

use super::{TaskError, TaskService, conflict, load, tell_main_text};
use crate::services::agents::starter_of;
use crate::services::events::EventBuffer;

/// The longest reason for withdrawing a delegation, in characters, as the database keeps it.
pub const MAX_REVOKE_REASON_CHARS: usize = 1000;

/// Where a version's delegation stands: `proposed` until a person grants it, `granted` while it holds, and `revoked`, `expired` or `superseded` once it has ended for good. Only `granted` lets main publish a plan without a person's decision on it.
#[derive(Serialize, ToSchema)]
#[schema(as = DelegationStanding)]
#[serde(rename_all = "snake_case")]
#[expect(dead_code, reason = "only the OpenAPI schema of DelegationStanding")]
pub(crate) enum StandingSchema {
    None,
    Proposed,
    Granted,
    Revoked,
    Expired,
    Superseded,
}

/// The state of the terms in `draft.delegation`: the digest a person grants, the grant and the withdrawal. `standing` is `granted` only while the version is the active approved version, the grant is not withdrawn and the terms have not expired.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
pub struct DelegationView {
    #[schema(value_type = StandingSchema)]
    pub standing: DelegationStanding,
    /// Names the exact terms; a grant gives it back, so a person grants only the terms they read.
    pub digest: String,
    /// UTC milliseconds after which the delegation ends; null when only a withdrawal or a newer approval ends it.
    #[schema(required = true)]
    pub expires_at: Option<i64>,
    /// The person who granted the terms.
    #[schema(required = true)]
    pub granted_by: Option<String>,
    /// UTC milliseconds.
    #[schema(required = true)]
    pub granted_at: Option<i64>,
    /// The person who withdrew the grant.
    #[schema(required = true)]
    pub revoked_by: Option<String>,
    /// UTC milliseconds.
    #[schema(required = true)]
    pub revoked_at: Option<i64>,
    /// Why the grant was withdrawn.
    #[schema(required = true)]
    pub revoke_reason: Option<String>,
}

impl DelegationView {
    /// `None` when the version proposes no terms.
    pub fn of(version: &GoalVersion, now: Timestamp) -> Option<Self> {
        let terms = version.draft.delegation.as_ref()?;
        let state = version.delegation.as_ref()?;
        Some(Self {
            standing: standing_of(version, terms, state, now),
            digest: state.digest.clone(),
            expires_at: terms.expires_at.map(Timestamp::as_millis),
            granted_by: state.grant.as_ref().map(|grant| grant.granted_by.clone()),
            granted_at: state.grant.as_ref().map(|grant| grant.at.as_millis()),
            revoked_by: state.revocation.as_ref().map(|r| r.revoked_by.clone()),
            revoked_at: state.revocation.as_ref().map(|r| r.at.as_millis()),
            revoke_reason: state.revocation.as_ref().map(|r| r.reason.clone()),
        })
    }
}

fn standing_of(
    version: &GoalVersion,
    terms: &Delegation,
    state: &DelegationState,
    now: Timestamp,
) -> DelegationStanding {
    standing(
        true,
        state.grant.is_some(),
        state.revocation.is_some(),
        terms.expires_at,
        version.summary.version,
        version.summary.review.active_version,
        now,
    )
}

/// Whether the grant was written with the approval itself, by the same person in the same transaction, rather than later on its own.
pub(super) fn granted_with_approval(version: &GoalVersion) -> bool {
    let review = &version.summary.review;
    version
        .delegation
        .as_ref()
        .and_then(|state| state.grant.as_ref())
        .is_some_and(|grant| {
            review.decided_by.as_deref() == Some(grant.granted_by.as_str())
                && review.decided_at == Some(grant.at)
        })
}

/// The project's areas and the time decide whether terms can still be granted: an area removed since the draft, or an expiry already passed, would let a grant allow what the plan commands refuse.
pub(super) async fn check_grantable(
    conn: &mut SqliteConnection,
    goal: GoalId,
    version: u32,
    terms: &Delegation,
    now: Timestamp,
) -> Result<(), TaskError> {
    if terms.expires_at.is_some_and(|at| at <= now) {
        return Err(inactive(
            goal,
            version,
            DelegationStanding::Expired,
            "the terms have expired; approve the goal plan by plan, or draft a new goal version with a later expiry",
        )
        .into());
    }
    let areas: Vec<_> = fold_store::agents::list_areas(conn)
        .await?
        .into_iter()
        .map(|area| area.name)
        .collect();
    terms.validate(&areas, now).map_err(|error| {
        error.with_hint(
            "the terms name an area the project no longer has; approve the goal plan by plan, or draft a new goal version",
        )
    })?;
    Ok(())
}

fn inactive(
    goal: GoalId,
    version: u32,
    standing: DelegationStanding,
    hint: &'static str,
) -> FoldError {
    FoldError::new(
        codes::DELEGATION_INACTIVE,
        format!("the delegation of {goal} version {version} has ended"),
    )
    .with_details([
        ("goal", json!(goal)),
        ("version", json!(version)),
        ("standing", json!(standing.as_str())),
    ])
    .with_hint(hint)
}

fn no_terms(goal: GoalId, version: u32) -> FoldError {
    FoldError::new(
        codes::INVALID_REQUEST,
        format!("{goal} version {version} proposes no delegation"),
    )
    .with_details([
        ("goal", json!(goal)),
        ("version", json!(version)),
        ("reason", json!("no_delegation")),
    ])
    .with_hint("the goal is planned plan by plan; a person decides each plan")
}

fn not_active(goal: GoalId, version: u32, active: Option<u32>) -> FoldError {
    match active {
        Some(active) if active > version => inactive(
            goal,
            version,
            DelegationStanding::Superseded,
            "a newer approved version ended this delegation; read the active version in Goals",
        ),
        _ => FoldError::new(
            codes::GOAL_NOT_APPROVED,
            format!("{goal} version {version} is not the active approved version"),
        )
        .with_details([("goal", json!(goal)), ("active_version", json!(active))])
        .with_hint("approve the goal version with its delegation first"),
    }
}

fn check_revoke_reason(reason: &str) -> Result<(), FoldError> {
    if reason.trim().is_empty()
        || reason.contains('\0')
        || reason.chars().count() > MAX_REVOKE_REASON_CHARS
    {
        return Err(
            FoldError::new(codes::INVALID_REQUEST, "invalid reason for the withdrawal")
                .with_details([
                    ("field", json!("reason")),
                    ("max_chars", json!(MAX_REVOKE_REASON_CHARS)),
                ])
                .with_hint("say in 1 to 1000 characters why the delegation ends"),
        );
    }
    Ok(())
}

/// Records the grant of `terms` in the transaction of `version`'s approval or on its own, with its event and the main agent's notice.
pub(super) async fn record_grant(
    tx: &mut WriteTx,
    events: &mut EventBuffer,
    version: &mut GoalVersion,
    actor: &Actor,
    now: Timestamp,
) -> Result<(), TaskError> {
    let (goal, number) = (version.summary.goal, version.summary.version);
    let author = actor.event_actor();
    let Some(state) = version.delegation.as_mut() else {
        return Err(no_terms(goal, number).into());
    };
    goals::grant(tx, goal, number, &state.digest, author.as_str(), now).await?;
    state.grant = Some(goals::Grant {
        digest: state.digest.clone(),
        granted_by: author.as_str().to_owned(),
        at: now,
    });
    let event = NewEvent::new(types::GOAL_DELEGATION_GRANTED, author)?.data(json!({
        "goal": goal, "version": number, "digest": state.digest
    }))?;
    events.append(tx, &event, now).await?;
    Ok(())
}

impl TaskService {
    /// Grants the terms of the active approved version that a person approved plan by plan. A version takes one grant: a retry by the same person returns it, and a grant that was withdrawn or ended never comes back.
    pub async fn grant_delegation(
        &self,
        actor: &Actor,
        goal: GoalId,
        version: u32,
        digest: &str,
    ) -> Result<GoalVersion, TaskError> {
        let author = actor.event_actor();
        let mut events = EventBuffer::new();
        let saved = self
            .store
            .write(async |tx| {
                // The expiry is judged at the time of the write: a grant can wait for the writer past it.
                let now = self.clock.now();
                let starter = starter_of(tx, actor).await?;
                policy::can_grant_delegation(&starter).map_err(FoldError::from)?;
                super::refuse_goal_write(tx.conn(), &starter, goal, false).await?;
                let mut saved = load(tx.conn(), goal, Some(version)).await?;
                let (Some(terms), Some(state)) = (&saved.draft.delegation, &saved.delegation)
                else {
                    return Err(TaskError::from(no_terms(goal, version)));
                };
                GoalDecisionAction::ApproveWithDelegation {
                    digest: digest.to_owned(),
                }
                .check_choice(Some(&state.digest))?;
                match standing_of(&saved, terms, state, now) {
                    DelegationStanding::Granted => {
                        if state
                            .grant
                            .as_ref()
                            .is_some_and(|grant| grant.granted_by == author.as_str())
                        {
                            return Ok(saved);
                        }
                        return Err(conflict(goal, version)
                            .with_hint("another person already granted these terms; read the goal in Goals")
                            .into());
                    }
                    DelegationStanding::Revoked => {
                        return Err(inactive(goal, version, DelegationStanding::Revoked,
                            "a version takes one grant; approve plans one by one, or draft a new goal version with the terms").into());
                    }
                    DelegationStanding::Expired => {
                        return Err(inactive(goal, version, DelegationStanding::Expired,
                            "the terms have expired; approve plans one by one, or draft a new goal version with a later expiry").into());
                    }
                    DelegationStanding::Superseded
                    | DelegationStanding::Proposed
                    | DelegationStanding::None => {}
                }
                let active = saved.summary.review.active_version;
                if active != Some(version) {
                    return Err(not_active(goal, version, active).into());
                }
                check_grantable(tx.conn(), goal, version, terms, now).await?;
                record_grant(tx, &mut events, &mut saved, actor, now).await?;
                tell_main_text(
                    tx,
                    &mut events,
                    format!(
                        "A human granted the delegation of #{goal} version {version}. Read its terms in the delegation block of get_goal. A plan the terms do not cover still needs separate approval."
                    ),
                    now,
                )
                .await?;
                Ok(saved)
            })
            .await?;
        self.bus.publish(events);
        Ok(saved)
    }

    /// Withdraws a granted delegation of the active version. It changes no task, claim or plan; it stops new delegated writes. A retry by the same person with the same reason returns the withdrawal.
    pub async fn revoke_delegation(
        &self,
        actor: &Actor,
        goal: GoalId,
        version: u32,
        reason: &str,
    ) -> Result<GoalVersion, TaskError> {
        check_revoke_reason(reason)?;
        let author = actor.event_actor();
        let mut events = EventBuffer::new();
        let saved = self
            .store
            .write(async |tx| {
                // As in a grant: a withdrawal can wait for the writer past the expiry.
                let now = self.clock.now();
                let starter = starter_of(tx, actor).await?;
                policy::can_revoke_delegation(&starter).map_err(FoldError::from)?;
                let mut saved = load(tx.conn(), goal, Some(version)).await?;
                let Some(state) = saved.delegation.as_ref() else {
                    return Err(TaskError::from(no_terms(goal, version)));
                };
                if let Some(revocation) = &state.revocation {
                    if revocation.revoked_by == author.as_str() && revocation.reason == reason {
                        return Ok(saved);
                    }
                    return Err(conflict(goal, version)
                        .with_hint("the delegation is already withdrawn; read the goal in Goals")
                        .into());
                }
                if state.grant.is_none() {
                    return Err(FoldError::new(
                        codes::INVALID_REQUEST,
                        format!("the delegation of {goal} version {version} was never granted"),
                    )
                    .with_details([
                        ("goal", json!(goal)),
                        ("version", json!(version)),
                        ("reason", json!("not_granted")),
                    ])
                    .with_hint("nothing to withdraw: main publishes no plan of this version without a person's decision")
                    .into());
                }
                let active = saved.summary.review.active_version;
                if active != Some(version) {
                    return Err(not_active(goal, version, active).into());
                }
                if saved
                    .draft
                    .delegation
                    .as_ref()
                    .and_then(|terms| terms.expires_at)
                    .is_some_and(|at| at <= now)
                {
                    return Err(inactive(
                        goal,
                        version,
                        DelegationStanding::Expired,
                        "the delegation already expired; nothing to withdraw",
                    )
                    .into());
                }
                let Some(state) = saved.delegation.as_mut() else {
                    return Err(TaskError::from(no_terms(goal, version)));
                };
                goals::revoke(tx, goal, version, author.as_str(), reason, now).await?;
                state.revocation = Some(goals::Revocation {
                    revoked_by: author.as_str().to_owned(),
                    reason: reason.to_owned(),
                    at: now,
                });
                let event = NewEvent::new(types::GOAL_DELEGATION_REVOKED, author.clone())?
                    .data(json!({"goal": goal, "version": version}))?;
                events.append(tx, &event, now).await?;
                tell_main_text(
                    tx,
                    &mut events,
                    format!(
                        "A human withdrew the delegation of #{goal} version {version}. Each further plan needs separate approval; the existing work stays as it is."
                    ),
                    now,
                )
                .await?;
                Ok(saved)
            })
            .await?;
        self.bus.publish(events);
        Ok(saved)
    }
}
