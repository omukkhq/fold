use fold_core::{GoalId, MilestoneId, RequestId, RevisionId, TaskId, Timestamp};
use sqlx::SqliteConnection;

use crate::StoreError;
use crate::columns::{count, time};

/// What one entry of a goal's history records.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum HistoryKind {
    Version,
    Submitted,
    Approved,
    Returned,
    DelegationGranted,
    DelegationRevoked,
    /// A milestone revision was published.
    PlanPublished,
    /// A person returned a staged milestone revision.
    PlanReturned,
    Achieved,
    Regression,
    /// A person or the main agent moved a task into or out of one of the goal's milestones.
    TaskTransferred,
}

impl HistoryKind {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Version => "version",
            Self::Submitted => "submitted",
            Self::Approved => "approved",
            Self::Returned => "returned",
            Self::DelegationGranted => "delegation_granted",
            Self::DelegationRevoked => "delegation_revoked",
            Self::PlanPublished => "plan_published",
            Self::PlanReturned => "plan_returned",
            Self::Achieved => "achieved",
            Self::Regression => "regression",
            Self::TaskTransferred => "task_transferred",
        }
    }

    fn parse(text: &str) -> Option<Self> {
        Some(match text {
            "version" => Self::Version,
            "submitted" => Self::Submitted,
            "approved" => Self::Approved,
            "returned" => Self::Returned,
            "delegation_granted" => Self::DelegationGranted,
            "delegation_revoked" => Self::DelegationRevoked,
            "plan_published" => Self::PlanPublished,
            "plan_returned" => Self::PlanReturned,
            "achieved" => Self::Achieved,
            "regression" => Self::Regression,
            "task_transferred" => Self::TaskTransferred,
            _ => return None,
        })
    }
}

/// A milestone revision as the history names it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct HistoryPlan {
    pub milestone: MilestoneId,
    pub name: String,
    pub version: u32,
    /// The milestone's published revision this entry made; `None` for a return.
    pub revision: Option<u32>,
    pub kind: String,
    /// The stored decision action, from which the route follows.
    pub action: String,
}

/// A move of a task between milestones, by a person or the main agent, which the history of the goal of each side shows.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct HistoryTransfer {
    pub task: TaskId,
    pub from: MilestoneId,
    pub to: MilestoneId,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct HistoryRow {
    pub at: Timestamp,
    pub kind: HistoryKind,
    pub version: u32,
    pub actor: Option<String>,
    /// The reason of a return or a withdrawal, or the reason the change of a revision gives.
    pub reason: Option<String>,
    pub plan: Option<HistoryPlan>,
    /// The digest a grant names.
    pub digest: Option<String>,
    /// The revision an achievement was recorded at.
    pub revision: Option<RevisionId>,
    pub criterion: Option<String>,
    pub request: Option<RequestId>,
    pub transfer: Option<HistoryTransfer>,
}

/// The stored facts of one goal in time order: versions, submissions, decisions, delegation grants and withdrawals, milestone revisions, achievements, regressions, and the moves of tasks into or out of its milestones, whose version is the target's for a move in and the version that was active at the move for a move out. Entries of one time keep this order of kinds, then version and number, so a reader with a fixed clock sees one order. `offset` skips that many entries.
pub async fn history(
    conn: &mut SqliteConnection,
    goal: GoalId,
    offset: u32,
    limit: u32,
) -> Result<Vec<HistoryRow>, StoreError> {
    let number = goal.to_db();
    let offset = i64::from(offset);
    let limit = i64::from(limit);
    let rows = sqlx::query!(
        r#"WITH g AS (SELECT id FROM goals WHERE number = ?1),
           entries (at, rank, kind, version, actor, reason, milestone, plan_name, plan_version, plan_revision,
                    plan_kind, action, digest, revision, criterion, request, tiebreak,
                    task, from_milestone, to_milestone) AS (
               SELECT v.created_at, 1, 'version', v.version, v.created_by, NULL, NULL, NULL, NULL, NULL,
                      NULL, NULL, NULL, NULL, NULL, NULL, 0, NULL, NULL, NULL
               FROM goal_versions v JOIN g ON g.id = v.goal_id
               UNION ALL
               SELECT s.created_at, 2, 'submitted', s.version, s.submitted_by, NULL, NULL, NULL, NULL, NULL,
                      NULL, NULL, NULL, NULL, NULL, NULL, 0, NULL, NULL, NULL
               FROM goal_submissions s JOIN g ON g.id = s.goal_id
               UNION ALL
               SELECT d.created_at, 3, CASE d.action WHEN 'approve' THEN 'approved' ELSE 'returned' END, d.version,
                      d.decided_by, d.reason, NULL, NULL, NULL, NULL, NULL, NULL, NULL, NULL, NULL, NULL, 0, NULL, NULL, NULL
               FROM goal_decisions d JOIN g ON g.id = d.goal_id
               UNION ALL
               SELECT a.created_at, 4, 'delegation_granted', a.version, a.granted_by, NULL, NULL, NULL, NULL, NULL,
                      NULL, NULL, a.digest, NULL, NULL, NULL, 0, NULL, NULL, NULL
               FROM goal_delegation_grants a JOIN g ON g.id = a.goal_id
               UNION ALL
               SELECT r.created_at, 5, 'delegation_revoked', r.version, r.revoked_by, r.reason, NULL, NULL, NULL, NULL,
                      NULL, NULL, NULL, NULL, NULL, NULL, 0, NULL, NULL, NULL
               FROM goal_delegation_revocations r JOIN g ON g.id = r.goal_id
               UNION ALL
               SELECT d.created_at, 6, CASE d.action WHEN 'request_changes' THEN 'plan_returned' ELSE 'plan_published' END,
                      c.goal_version, d.actor, CASE d.action WHEN 'request_changes' THEN d.reason ELSE c.reason END, m.number, c.name, c.version,
                      CASE WHEN d.milestone_number IS NULL THEN NULL ELSE d.expected_plan_revision + 1 END,
                      c.kind, d.action, d.delegation_digest, NULL, NULL, NULL, COALESCE(d.expected_plan_revision, -1), NULL, NULL, NULL
               FROM plan_decisions d
               JOIN plan_candidates c ON c.name = d.name AND c.version = d.version
               JOIN g ON g.id = c.goal_id
               JOIN milestones m ON m.goal_id = c.goal_id AND m.key = c.milestone_key
               UNION ALL
               SELECT o.created_at, 7, 'achieved', o.version, NULL, NULL, NULL, NULL, NULL, NULL,
                      NULL, NULL, NULL, o.revision_number, NULL, NULL, 0, NULL, NULL, NULL
               FROM goal_outcomes o JOIN g ON g.id = o.goal_id
               UNION ALL
               SELECT e.created_at, 8, 'regression', e.version, e.actor, NULL, NULL, NULL, NULL, NULL,
                      NULL, NULL, NULL, e.revision_number, e.criterion_key, e.regression, e.id, NULL, NULL, NULL
               FROM criterion_evidence e JOIN g ON g.id = e.goal_id
               WHERE e.regression IS NOT NULL
               UNION ALL
               SELECT v.created_at, 9, 'task_transferred',
                      CASE WHEN tm.goal_id = g.id THEN v.goal_version
                           ELSE (SELECT MAX(x.version) FROM goal_decisions x
                                 WHERE x.goal_id = g.id AND x.action = 'approve' AND x.created_at <= v.created_at) END,
                      v.actor, v.reason, NULL, NULL, NULL, NULL, NULL, NULL, NULL, NULL, NULL, NULL, v.id,
                      v.task_number, fm.number, tm.number
               FROM milestone_task_moves v
               JOIN milestones fm ON fm.number = v.from_milestone_number
               JOIN milestones tm ON tm.number = v.milestone_number
               JOIN g ON g.id IN (fm.goal_id, tm.goal_id)
               WHERE v.kind = 'transfer'
           )
           SELECT at AS "at!: i64", kind AS "kind!: String", version AS "version!: i64",
                  actor AS "actor?: String", reason AS "reason?: String", milestone AS "milestone?: i64",
                  plan_name AS "plan_name?: String", plan_version AS "plan_version?: i64",
                  plan_revision AS "plan_revision?: i64", plan_kind AS "plan_kind?: String",
                  action AS "action?: String", digest AS "digest?: String", revision AS "revision?: i64",
                  criterion AS "criterion?: String", request AS "request?: i64",
                  task AS "task?: i64", from_milestone AS "from_milestone?: i64", to_milestone AS "to_milestone?: i64"
           FROM entries ORDER BY at, rank, version, tiebreak, plan_name, plan_version
           LIMIT ?2 OFFSET ?3"#,
        number,
        limit,
        offset
    )
    .fetch_all(conn)
    .await?;
    rows.into_iter()
        .map(|row| {
            let corrupt = || StoreError::Corrupt("goal history");
            let plan = match (
                row.milestone,
                row.plan_name,
                row.plan_version,
                row.plan_kind,
                row.action,
            ) {
                (Some(milestone), Some(name), Some(version), Some(kind), Some(action)) => {
                    Some(HistoryPlan {
                        milestone: MilestoneId::try_from_db(milestone).ok_or_else(corrupt)?,
                        name,
                        version: count(version, "plan_candidates.version")?,
                        revision: row
                            .plan_revision
                            .map(|revision| {
                                count(revision, "plan_decisions.expected_plan_revision")
                            })
                            .transpose()?,
                        kind,
                        action,
                    })
                }
                (None, None, None, None, None) => None,
                _ => return Err(corrupt()),
            };
            Ok(HistoryRow {
                at: time(row.at, "goal history time")?,
                kind: HistoryKind::parse(&row.kind).ok_or_else(corrupt)?,
                version: count(row.version, "goal_versions.version")?,
                actor: row.actor,
                reason: row.reason,
                plan,
                digest: row.digest,
                revision: row
                    .revision
                    .map(|number| RevisionId::try_from_db(number).ok_or_else(corrupt))
                    .transpose()?,
                criterion: row.criterion,
                request: row
                    .request
                    .map(|number| RequestId::try_from_db(number).ok_or_else(corrupt))
                    .transpose()?,
                transfer: match (row.task, row.from_milestone, row.to_milestone) {
                    (Some(task), Some(from), Some(to)) => Some(HistoryTransfer {
                        task: TaskId::try_from_db(task).ok_or_else(corrupt)?,
                        from: MilestoneId::try_from_db(from).ok_or_else(corrupt)?,
                        to: MilestoneId::try_from_db(to).ok_or_else(corrupt)?,
                    }),
                    (None, None, None) => None,
                    _ => return Err(corrupt()),
                },
            })
        })
        .collect()
}
