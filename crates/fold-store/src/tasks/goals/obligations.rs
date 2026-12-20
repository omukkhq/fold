use std::collections::BTreeSet;

use fold_core::{GoalId, MessageId, MilestoneId, Timestamp};
use sqlx::SqliteConnection;

use crate::columns::time;
use crate::{StoreError, WriteTx};

/// Who establishes the proof of a criterion: main links a check run or a flow test, a person attests a human criterion.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Responsible {
    Main,
    Human,
}

impl Responsible {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Main => "main",
            Self::Human => "human",
        }
    }
}

/// Why an obligation opened.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ObligationCause {
    /// A published plan of this milestone serves the criterion.
    PlanPublished(MilestoneId),
    /// The criterion's work is complete and its proof is due.
    ProofDue,
}

/// One stored verification obligation. Its status is not stored: the reader derives it from the criterion's evidence.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ObligationRow {
    pub criterion: String,
    pub responsible: Responsible,
    pub target: String,
    pub cause: ObligationCause,
    pub created_at: Timestamp,
}

/// Opens the obligation of one criterion of an approved goal version unless it is open already. Returns whether it is new.
#[expect(
    clippy::too_many_arguments,
    reason = "each part names one column of the obligation"
)]
pub async fn open_obligation(
    tx: &mut WriteTx,
    goal: GoalId,
    version: u32,
    criterion: &str,
    responsible: Responsible,
    target: &str,
    cause: ObligationCause,
    now: Timestamp,
) -> Result<bool, StoreError> {
    let goal = goal.to_db();
    let version = i64::from(version);
    let responsible = responsible.as_str();
    let (cause, milestone) = match cause {
        ObligationCause::PlanPublished(milestone) => ("plan_published", Some(milestone.to_db())),
        ObligationCause::ProofDue => ("proof_due", None),
    };
    let now = now.as_millis();
    let result = sqlx::query!(
        "INSERT INTO verification_obligations
             (goal_id, version, criterion_key, responsible, target, cause, milestone_number, created_at)
         VALUES ((SELECT id FROM goals WHERE number = ?), ?, ?, ?, ?, ?, ?, ?)
         ON CONFLICT (goal_id, version, criterion_key) DO NOTHING",
        goal,
        version,
        criterion,
        responsible,
        target,
        cause,
        milestone,
        now
    )
    .execute(tx.conn())
    .await?;
    Ok(result.rows_affected() == 1)
}

/// The obligations of one goal version in criterion key order.
pub async fn obligations(
    conn: &mut SqliteConnection,
    goal: GoalId,
    version: u32,
) -> Result<Vec<ObligationRow>, StoreError> {
    let goal = goal.to_db();
    let version = i64::from(version);
    sqlx::query!(
        r#"SELECT o.criterion_key, o.responsible, o.target, o.cause, m.number AS "milestone?: i64", o.created_at
           FROM verification_obligations o
           JOIN goals g ON g.id = o.goal_id
           LEFT JOIN milestones m ON m.number = o.milestone_number
           WHERE g.number = ? AND o.version = ?
           ORDER BY o.criterion_key"#,
        goal,
        version
    )
    .fetch_all(conn)
    .await?
    .into_iter()
    .map(|row| {
        let corrupt = || StoreError::Corrupt("verification_obligations");
        Ok(ObligationRow {
            criterion: row.criterion_key,
            responsible: match row.responsible.as_str() {
                "main" => Responsible::Main,
                "human" => Responsible::Human,
                _ => return Err(corrupt()),
            },
            target: row.target,
            cause: match (row.cause.as_str(), row.milestone) {
                ("plan_published", Some(number)) => ObligationCause::PlanPublished(
                    MilestoneId::try_from_db(number).ok_or_else(corrupt)?,
                ),
                ("proof_due", None) => ObligationCause::ProofDue,
                _ => return Err(corrupt()),
            },
            created_at: time(row.created_at, "verification_obligations.created_at")?,
        })
    })
    .collect()
}

/// The states of one goal version that main was already told of.
pub async fn woken(
    conn: &mut SqliteConnection,
    goal: GoalId,
    version: u32,
) -> Result<BTreeSet<String>, StoreError> {
    let goal = goal.to_db();
    let version = i64::from(version);
    Ok(sqlx::query_scalar!(
        "SELECT w.subject FROM goal_wakes w JOIN goals g ON g.id = w.goal_id
         WHERE g.number = ? AND w.version = ?",
        goal,
        version
    )
    .fetch_all(conn)
    .await?
    .into_iter()
    .collect())
}

/// Records that `message` told main of each state in `subjects`, in the message's own transaction.
pub async fn record_wakes(
    tx: &mut WriteTx,
    goal: GoalId,
    version: u32,
    subjects: &BTreeSet<String>,
    message: MessageId,
    now: Timestamp,
) -> Result<(), StoreError> {
    let goal = goal.to_db();
    let version = i64::from(version);
    let message = message.to_db();
    let now = now.as_millis();
    for subject in subjects {
        sqlx::query!(
            "INSERT INTO goal_wakes (goal_id, version, subject, message_number, created_at)
             VALUES ((SELECT id FROM goals WHERE number = ?), ?, ?, ?, ?)",
            goal,
            version,
            subject,
            message,
            now
        )
        .execute(tx.conn())
        .await?;
    }
    Ok(())
}
