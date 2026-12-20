use fold_core::{GoalId, MilestoneId, TaskId, Timestamp};
use sqlx::SqliteConnection;

use crate::columns::{count, time};
use crate::{StoreError, WriteTx};

/// How a milestone came to own a task.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum RecordKind {
    /// The milestone revision that created the task.
    Receipt,
    /// The existing task was adopted into the milestone.
    Adoption,
    /// The task was moved from the milestone that owned it.
    Transfer,
}

impl RecordKind {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Receipt => "receipt",
            Self::Adoption => "adoption",
            Self::Transfer => "transfer",
        }
    }
}

/// One ownership record of a task, oldest first in [`records`].
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct OwnerRecord {
    pub kind: RecordKind,
    pub goal: GoalId,
    pub goal_version: u32,
    pub milestone: MilestoneId,
    /// The milestone's published revision when the task joined it.
    pub plan_revision: u32,
    /// The milestone revision that made the record, for a receipt or an adoption.
    pub plan: Option<(String, u32)>,
    /// Who moved the task, why and when, for a transfer.
    pub transfer: Option<TransferFacts>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct TransferFacts {
    pub from: MilestoneId,
    pub actor: String,
    pub reason: String,
    pub at: Timestamp,
}

/// The ownership history of a task, oldest first, and whether its newest record owns it now: it does unless a cancellation of that record's goal released the task.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Ownership {
    pub records: Vec<OwnerRecord>,
    pub current: bool,
}

/// A move of a task to another milestone, as stored.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Transfer {
    pub task: TaskId,
    pub from: MilestoneId,
    pub to: MilestoneId,
    pub goal: GoalId,
    pub goal_version: u32,
    pub plan_revision: u32,
    pub actor: String,
    pub reason: String,
    pub request_key: String,
    pub at: Timestamp,
    pub grounds: Grounds,
}

/// Why an actor may make a move: a person on their own authority; the main agent with the user's words for it, or under the target goal's granted delegation, named by its digest.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Grounds {
    Person,
    UserWords(String),
    Delegation(String),
}

impl Grounds {
    /// The `route` of the move in events and history: as for a milestone revision.
    pub fn route(&self) -> &'static str {
        match self {
            Self::Person => "human",
            Self::UserWords(_) => "terminal",
            Self::Delegation(_) => "delegated",
        }
    }

    fn columns(&self) -> (Option<&str>, Option<&str>) {
        match self {
            Self::Person => (None, None),
            Self::UserWords(words) => (Some(words), None),
            Self::Delegation(digest) => (None, Some(digest)),
        }
    }

    fn from_columns(approval: Option<String>, digest: Option<String>) -> Result<Self, StoreError> {
        match (approval, digest) {
            (None, None) => Ok(Self::Person),
            (Some(words), None) => Ok(Self::UserWords(words)),
            (None, Some(digest)) => Ok(Self::Delegation(digest)),
            (Some(_), Some(_)) => Err(StoreError::Corrupt("milestone_task_moves.approval")),
        }
    }
}

pub struct NewTransfer<'a> {
    pub task: TaskId,
    pub from: MilestoneId,
    pub to: MilestoneId,
    pub goal_version: u32,
    pub plan_revision: u32,
    pub actor: &'a str,
    pub reason: &'a str,
    pub request_key: &'a str,
    pub now: Timestamp,
    pub grounds: &'a Grounds,
}

fn milestone(number: i64) -> Result<MilestoneId, StoreError> {
    MilestoneId::try_from_db(number).ok_or(StoreError::Corrupt("milestones.number"))
}

fn goal(number: i64) -> Result<GoalId, StoreError> {
    GoalId::try_from_db(number).ok_or(StoreError::Corrupt("goals.number"))
}

/// Records the transfer; the database refuses one whose `from` is not the task's current owner, whose target is not a milestone of the active version of a goal that runs or is paused, or whose delegation digest names no standing grant of that version.
pub async fn insert_transfer(
    tx: &mut WriteTx,
    new: &NewTransfer<'_>,
) -> Result<Transfer, StoreError> {
    let task = new.task.to_db();
    let (from, to) = (new.from.to_db(), new.to.to_db());
    let version = i64::from(new.goal_version);
    let revision = i64::from(new.plan_revision);
    let at = new.now.as_millis();
    let (approval, digest) = new.grounds.columns();
    sqlx::query!(
        "INSERT INTO milestone_task_moves
             (task_number, kind, milestone_number, goal_version, from_milestone_number, plan_revision,
              actor, reason, request_key, created_at, approval, delegation_digest)
         VALUES (?, 'transfer', ?, ?, ?, ?, ?, ?, ?, ?, ?, ?)",
        task,
        to,
        version,
        from,
        revision,
        new.actor,
        new.reason,
        new.request_key,
        at,
        approval,
        digest
    )
    .execute(tx.conn())
    .await?;
    transfer_receipt(tx.conn(), new.actor, new.request_key)
        .await?
        .ok_or(StoreError::Corrupt("milestone_task_moves"))
}

/// The transfer that `actor` recorded with `request_key`, if any.
pub async fn transfer_receipt(
    conn: &mut SqliteConnection,
    actor: &str,
    request_key: &str,
) -> Result<Option<Transfer>, StoreError> {
    let Some(row) = sqlx::query!(
        r#"SELECT v.task_number, v.milestone_number AS "to!: i64", v.from_milestone_number AS "from!: i64",
                  g.number AS goal, v.goal_version AS "goal_version!: i64", v.plan_revision AS "plan_revision!: i64",
                  v.actor AS "actor!: String", v.reason AS "reason!: String", v.request_key AS "request_key!: String",
                  v.created_at AS "at!: i64", v.approval, v.delegation_digest
           FROM milestone_task_moves v JOIN milestones m ON m.number = v.milestone_number
           JOIN goals g ON g.id = m.goal_id
           WHERE v.kind = 'transfer' AND v.actor = ? AND v.request_key = ?"#,
        actor,
        request_key
    )
    .fetch_optional(conn)
    .await?
    else {
        return Ok(None);
    };
    Ok(Some(Transfer {
        task: TaskId::try_from_db(row.task_number)
            .ok_or(StoreError::Corrupt("milestone_task_moves.task_number"))?,
        from: milestone(row.from)?,
        to: milestone(row.to)?,
        goal: goal(row.goal)?,
        goal_version: count(row.goal_version, "milestone_task_moves.goal_version")?,
        plan_revision: count(row.plan_revision, "milestone_task_moves.plan_revision")?,
        actor: row.actor,
        reason: row.reason,
        request_key: row.request_key,
        at: time(row.at, "milestone_task_moves.created_at")?,
        grounds: Grounds::from_columns(row.approval, row.delegation_digest)?,
    }))
}

/// Every ownership record of `task`, oldest first: its first owner, then each move. Empty when no milestone ever owned it.
pub async fn ownership(conn: &mut SqliteConnection, task: TaskId) -> Result<Ownership, StoreError> {
    let number = task.to_db();
    let rows = sqlx::query!(
        r#"SELECT r.seq AS "seq!: i64", r.source AS "source!: String", r.name AS "name?: String",
                  r.version AS "version?: i64",
                  r.milestone_number AS "milestone!: i64", r.plan_revision AS "plan_revision!: i64",
                  g.number AS "goal!: i64", r.goal_version AS "goal_version!: i64",
                  v.kind AS "move_kind?: String", v.from_milestone_number AS "from?: i64",
                  v.actor AS "actor?: String", v.reason AS "reason?: String", v.created_at AS "at?: i64",
                  EXISTS (SELECT 1 FROM milestone_task_owners o WHERE o.task_number = r.task_number AND o.seq = r.seq)
                      AS "current!: bool"
           FROM milestone_task_records r JOIN goals g ON g.id = r.goal_id
           LEFT JOIN milestone_task_moves v ON v.id = r.move_id
           WHERE r.task_number = ?
           ORDER BY r.seq"#,
        number
    )
    .fetch_all(conn)
    .await?;
    let mut ownership = Ownership::default();
    for row in rows {
        let kind = match (row.source.as_str(), row.move_kind.as_deref()) {
            ("receipt", None) => RecordKind::Receipt,
            ("adoption", None) | ("move", Some("adoption")) => RecordKind::Adoption,
            ("move", Some("transfer")) => RecordKind::Transfer,
            _ => return Err(StoreError::Corrupt("milestone_task_records.source")),
        };
        let plan = match (row.name, row.version) {
            (Some(name), Some(version)) => Some((name, count(version, "plan_candidates.version")?)),
            _ => None,
        };
        let transfer = match (row.from, row.actor, row.reason, row.at) {
            (Some(from), Some(actor), Some(reason), Some(at)) => Some(TransferFacts {
                from: milestone(from)?,
                actor,
                reason,
                at: time(at, "milestone_task_moves.created_at")?,
            }),
            _ => None,
        };
        ownership.current = row.current;
        ownership.records.push(OwnerRecord {
            kind,
            goal: goal(row.goal)?,
            goal_version: count(row.goal_version, "milestone_task_records.goal_version")?,
            milestone: milestone(row.milestone)?,
            plan_revision: count(row.plan_revision, "milestone_task_records.plan_revision")?,
            plan,
            transfer,
        });
    }
    Ok(ownership)
}
