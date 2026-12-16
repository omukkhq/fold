use fold_core::tasks::goals::GoalDecision;
use fold_core::{GoalId, Timestamp};
use sqlx::SqliteConnection;

use super::{GoalSummary, goal_id, version_number};
use crate::columns::optional_time;
use crate::{StoreError, WriteTx};

/// The submission and decision belong to the requested version. The active version belongs
/// to the goal, so a replacement draft can show which approval still governs planning.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct GoalReview {
    pub active_version: Option<u32>,
    pub submitted_by: Option<String>,
    pub submitted_at: Option<Timestamp>,
    pub decision: Option<GoalDecision>,
    pub decided_by: Option<String>,
    pub decided_at: Option<Timestamp>,
    pub reason: Option<String>,
}

impl GoalReview {
    pub(super) fn from_columns(
        active_version: Option<i64>,
        submitted_by: Option<String>,
        submitted_at: Option<i64>,
        action: Option<String>,
        decided_by: Option<String>,
        decided_at: Option<i64>,
        reason: Option<String>,
    ) -> Result<Self, StoreError> {
        Ok(Self {
            active_version: active_version.map(version_number).transpose()?,
            submitted_by,
            submitted_at: optional_time(submitted_at, "goal_submissions.created_at")?,
            decision: action.as_deref().map(decision).transpose()?,
            decided_by,
            decided_at: optional_time(decided_at, "goal_decisions.created_at")?,
            reason,
        })
    }
}

fn decision(action: &str) -> Result<GoalDecision, StoreError> {
    GoalDecision::parse(action).ok_or(StoreError::Corrupt("goal_decisions.action"))
}

pub async fn active_version(
    conn: &mut SqliteConnection,
    goal: GoalId,
) -> Result<Option<u32>, StoreError> {
    let number = goal.to_db();
    sqlx::query_scalar!(
        "SELECT d.version FROM goals g JOIN goal_decisions d ON d.goal_id = g.id
         WHERE g.number = ? AND d.action = 'approve' ORDER BY d.version DESC LIMIT 1",
        number
    )
    .fetch_optional(conn)
    .await?
    .map(version_number)
    .transpose()
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum GoalCommand {
    Draft,
    Submit,
    Decide(GoalDecision),
}

/// The exact command this actor committed, even after a successor was drafted. The draft
/// or reason is on the immutable version or decision, not a second copy in the receipt.
pub async fn receipt(
    conn: &mut SqliteConnection,
    actor: &str,
    request_key: &str,
) -> Result<Option<(GoalId, u32, GoalCommand)>, StoreError> {
    let Some(row) = sqlx::query!(
        r#"SELECT g.number AS "number!: i64", v.version AS "version!: i64", 'draft' AS "command!: String"
           FROM goal_versions v JOIN goals g ON g.id = v.goal_id
           WHERE v.created_by = ?1 AND v.request_key = ?2
           UNION ALL
           SELECT g.number, r.version, COALESCE(r.action, 'submit')
           FROM goal_review_receipts r JOIN goals g ON g.id = r.goal_id
           WHERE r.actor = ?1 AND r.request_key = ?2"#,
        actor,
        request_key
    )
    .fetch_optional(conn)
    .await? else {
        return Ok(None);
    };
    let command = match row.command.as_str() {
        "draft" => GoalCommand::Draft,
        "submit" => GoalCommand::Submit,
        action => GoalCommand::Decide(decision(action)?),
    };
    Ok(Some((
        goal_id(row.number)?,
        version_number(row.version)?,
        command,
    )))
}

pub async fn submit(
    tx: &mut WriteTx,
    summary: &mut GoalSummary,
    actor: &str,
    now: Timestamp,
) -> Result<(), StoreError> {
    let number = summary.goal.to_db();
    let version = i64::from(summary.version);
    let created_at = now.as_millis();
    sqlx::query!(
        "INSERT INTO goal_submissions (goal_id, version, submitted_by, created_at)
         VALUES ((SELECT id FROM goals WHERE number = ?), ?, ?, ?)",
        number,
        version,
        actor,
        created_at
    )
    .execute(tx.conn())
    .await?;
    summary.review.submitted_by = Some(actor.to_owned());
    summary.review.submitted_at = Some(now);
    Ok(())
}

pub async fn decide(
    tx: &mut WriteTx,
    summary: &mut GoalSummary,
    actor: &str,
    now: Timestamp,
    decision: GoalDecision,
    reason: Option<&str>,
) -> Result<(), StoreError> {
    let number = summary.goal.to_db();
    let version = i64::from(summary.version);
    let created_at = now.as_millis();
    let action = decision.as_str();
    sqlx::query!(
        "INSERT INTO goal_decisions (goal_id, version, action, decided_by, created_at, reason)
         VALUES ((SELECT id FROM goals WHERE number = ?), ?, ?, ?, ?, ?)",
        number,
        version,
        action,
        actor,
        created_at,
        reason
    )
    .execute(tx.conn())
    .await?;
    let review = &mut summary.review;
    review.decision = Some(decision);
    review.decided_by = Some(actor.to_owned());
    review.decided_at = Some(now);
    review.reason = reason.map(str::to_owned);
    if decision == GoalDecision::Approve {
        review.active_version = Some(summary.version);
    }
    Ok(())
}

pub async fn record_receipt(
    tx: &mut WriteTx,
    summary: &GoalSummary,
    actor: &str,
    request_key: &str,
    now: Timestamp,
) -> Result<(), StoreError> {
    let number = summary.goal.to_db();
    let version = i64::from(summary.version);
    let created_at = now.as_millis();
    let action = summary.review.decision.map(GoalDecision::as_str);
    sqlx::query!(
        "INSERT INTO goal_review_receipts (actor, request_key, goal_id, version, action, created_at)
         VALUES (?, ?, (SELECT id FROM goals WHERE number = ?), ?, ?, ?)",
        actor,
        request_key,
        number,
        version,
        action,
        created_at
    )
    .execute(tx.conn())
    .await?;
    Ok(())
}
