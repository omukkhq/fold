use fold_core::tasks::knowledge::{
    KnowledgeAction, KnowledgeKind, KnowledgeScope, KnowledgeStatus,
};
use fold_core::{
    AreaName, CheckRunId, CommentId, GoalId, IdKind, KnowledgeId, MilestoneId, ProposalId,
    RevisionId, TaskId, Timestamp,
};
use sqlx::SqliteConnection;

use crate::columns::time;
use crate::counters;
use crate::error::StoreError;
use crate::store::WriteTx;

/// The sources of an entry's evidence; a stored entry names at least one.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct Sources {
    pub task: Option<TaskId>,
    pub proposal: Option<ProposalId>,
    pub comment: Option<CommentId>,
    pub check_run: Option<CheckRunId>,
}

impl Sources {
    pub fn is_empty(&self) -> bool {
        self.task.is_none()
            && self.proposal.is_none()
            && self.comment.is_none()
            && self.check_run.is_none()
    }
}

/// Where an entry holds, with the item of its scope.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ScopeRef {
    Project,
    Area(AreaName),
    Goal(GoalId),
    Milestone(MilestoneId),
}

impl ScopeRef {
    pub fn kind(&self) -> KnowledgeScope {
        match self {
            ScopeRef::Project => KnowledgeScope::Project,
            ScopeRef::Area(_) => KnowledgeScope::Area,
            ScopeRef::Goal(_) => KnowledgeScope::Goal,
            ScopeRef::Milestone(_) => KnowledgeScope::Milestone,
        }
    }
}

pub struct NewEntry<'a> {
    pub kind: KnowledgeKind,
    pub title: &'a str,
    pub body: &'a str,
    pub scope: &'a ScopeRef,
    pub revision: RevisionId,
    pub sources: Sources,
    pub evidence: Option<&'a str>,
    pub recorded_by: &'a str,
    pub now: Timestamp,
}

/// One decision on an entry.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DecisionRow {
    pub action: KnowledgeAction,
    pub superseded_by: Option<KnowledgeId>,
    pub decided_by: String,
    pub reason: Option<String>,
    pub at: Timestamp,
}

/// One stored entry with its decisions, oldest first, and the entries it superseded.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct EntryRow {
    pub id: i64,
    pub number: KnowledgeId,
    pub kind: KnowledgeKind,
    pub title: String,
    pub body: String,
    pub scope: ScopeRef,
    pub revision: RevisionId,
    pub sources: Sources,
    pub evidence: Option<String>,
    pub recorded_by: String,
    pub recorded_at: Timestamp,
    pub decisions: Vec<DecisionRow>,
    pub supersedes: Vec<KnowledgeId>,
}

impl EntryRow {
    pub fn status(&self) -> KnowledgeStatus {
        KnowledgeStatus::of(self.decisions.iter().map(|decision| decision.action))
    }
}

/// The first item of `scope`, `revision` or `sources` that the project does not have, by its field name; `None` when each exists.
pub async fn missing_ref(
    conn: &mut SqliteConnection,
    scope: &ScopeRef,
    revision: RevisionId,
    sources: Sources,
) -> Result<Option<&'static str>, StoreError> {
    let (area, goal, milestone) = match scope {
        ScopeRef::Project => (None, None, None),
        ScopeRef::Area(area) => (Some(area.as_str()), None, None),
        ScopeRef::Goal(goal) => (None, Some(goal.to_db()), None),
        ScopeRef::Milestone(milestone) => (None, None, Some(milestone.to_db())),
    };
    let revision = revision.to_db();
    let task = sources.task.map(TaskId::to_db);
    let proposal = sources.proposal.map(ProposalId::to_db);
    let comment = sources.comment.map(CommentId::to_db);
    let check_run = sources.check_run.map(CheckRunId::to_db);
    let row = sqlx::query!(
        r#"SELECT
             (?1 IS NULL OR EXISTS (SELECT 1 FROM areas WHERE name = ?1)) AS "area!: bool",
             (?2 IS NULL OR EXISTS (SELECT 1 FROM goals WHERE number = ?2)) AS "goal!: bool",
             (?3 IS NULL OR EXISTS (SELECT 1 FROM milestones WHERE number = ?3)) AS "milestone!: bool",
             EXISTS (SELECT 1 FROM revisions WHERE number = ?4) AS "revision!: bool",
             (?5 IS NULL OR EXISTS (SELECT 1 FROM tasks WHERE number = ?5)) AS "task!: bool",
             (?6 IS NULL OR EXISTS (SELECT 1 FROM proposals WHERE number = ?6)) AS "proposal!: bool",
             (?7 IS NULL OR EXISTS (SELECT 1 FROM review_comments WHERE number = ?7)) AS "comment!: bool",
             (?8 IS NULL OR EXISTS (SELECT 1 FROM check_runs WHERE number = ?8)) AS "check_run!: bool""#,
        area,
        goal,
        milestone,
        revision,
        task,
        proposal,
        comment,
        check_run
    )
    .fetch_one(&mut *conn)
    .await?;
    Ok([
        ("area", row.area),
        ("goal", row.goal),
        ("milestone", row.milestone),
        ("revision", row.revision),
        ("task", row.task),
        ("proposal", row.proposal),
        ("comment", row.comment),
        ("check_run", row.check_run),
    ]
    .into_iter()
    .find_map(|(field, exists)| (!exists).then_some(field)))
}

/// Stores a new entry under the next `K-` number; the caller checked its items with [`missing_ref`] in the same transaction.
pub async fn insert_entry(
    tx: &mut WriteTx,
    entry: &NewEntry<'_>,
) -> Result<(i64, KnowledgeId), StoreError> {
    let number = counters::allocate(tx, IdKind::Knowledge).await?;
    let id = KnowledgeId::from_number(number).ok_or(StoreError::Corrupt("counters.next"))?;
    let (area, goal, milestone) = match entry.scope {
        ScopeRef::Project => (None, None, None),
        ScopeRef::Area(area) => (Some(area.as_str()), None, None),
        ScopeRef::Goal(goal) => (None, Some(goal.to_db()), None),
        ScopeRef::Milestone(milestone) => (None, None, Some(milestone.to_db())),
    };
    let number = i64::from(number);
    let kind = entry.kind.as_str();
    let scope = entry.scope.kind().as_str();
    let revision = entry.revision.to_db();
    let task = entry.sources.task.map(TaskId::to_db);
    let proposal = entry.sources.proposal.map(ProposalId::to_db);
    let comment = entry.sources.comment.map(CommentId::to_db);
    let check_run = entry.sources.check_run.map(CheckRunId::to_db);
    let at = entry.now.as_millis();
    let row = sqlx::query_scalar!(
        r#"INSERT INTO knowledge_entries (
             number, kind, title, body, scope, area_id, goal_id, milestone_id, revision_id,
             task_id, proposal_id, comment_id, check_run_id, evidence, recorded_by, created_at)
           VALUES (?1, ?2, ?3, ?4, ?5,
             (SELECT id FROM areas WHERE name = ?6),
             (SELECT id FROM goals WHERE number = ?7),
             (SELECT id FROM milestones WHERE number = ?8),
             (SELECT id FROM revisions WHERE number = ?9),
             (SELECT id FROM tasks WHERE number = ?10),
             (SELECT id FROM proposals WHERE number = ?11),
             (SELECT id FROM review_comments WHERE number = ?12),
             (SELECT id FROM check_runs WHERE number = ?13),
             ?14, ?15, ?16)
           RETURNING id AS "id!: i64""#,
        number,
        kind,
        entry.title,
        entry.body,
        scope,
        area,
        goal,
        milestone,
        revision,
        task,
        proposal,
        comment,
        check_run,
        entry.evidence,
        entry.recorded_by,
        at
    )
    .fetch_one(tx.conn())
    .await?;
    Ok((row, id))
}

/// Records a decision on the entry `entry_id`; `superseded_by` is the row id of the replacing entry of a supersession.
pub async fn insert_decision(
    tx: &mut WriteTx,
    entry_id: i64,
    action: KnowledgeAction,
    superseded_by: Option<i64>,
    decided_by: &str,
    reason: Option<&str>,
    now: Timestamp,
) -> Result<(), StoreError> {
    let action = action.as_str();
    let at = now.as_millis();
    sqlx::query!(
        "INSERT INTO knowledge_decisions (entry_id, action, superseded_by_id, decided_by, reason, created_at)
         VALUES (?, ?, ?, ?, ?, ?)",
        entry_id,
        action,
        superseded_by,
        decided_by,
        reason,
        at
    )
    .execute(tx.conn())
    .await?;
    Ok(())
}

/// One entry by its number, with its decisions.
pub async fn entry(
    conn: &mut SqliteConnection,
    number: KnowledgeId,
) -> Result<Option<EntryRow>, StoreError> {
    Ok(read(conn, Some(number)).await?.pop())
}

/// Every entry, newest first, with its decisions.
pub async fn entries(conn: &mut SqliteConnection) -> Result<Vec<EntryRow>, StoreError> {
    read(conn, None).await
}

async fn read(
    conn: &mut SqliteConnection,
    only: Option<KnowledgeId>,
) -> Result<Vec<EntryRow>, StoreError> {
    let only = only.map(KnowledgeId::to_db);
    let rows = sqlx::query!(
        r#"SELECT e.id AS "id!: i64", e.number AS "number!: i64", e.kind, e.title, e.body, e.scope,
             a.name AS "area?: String", g.number AS "goal?: i64", m.number AS "milestone?: i64",
             r.number AS "revision!: i64", t.number AS "task?: i64", p.number AS "proposal?: i64",
             c.number AS "comment?: i64", k.number AS "check_run?: i64",
             e.evidence, e.recorded_by, e.created_at
           FROM knowledge_entries e
           JOIN revisions r ON r.id = e.revision_id
           LEFT JOIN areas a ON a.id = e.area_id
           LEFT JOIN goals g ON g.id = e.goal_id
           LEFT JOIN milestones m ON m.id = e.milestone_id
           LEFT JOIN tasks t ON t.id = e.task_id
           LEFT JOIN proposals p ON p.id = e.proposal_id
           LEFT JOIN review_comments c ON c.id = e.comment_id
           LEFT JOIN check_runs k ON k.id = e.check_run_id
           WHERE ?1 IS NULL OR e.number = ?1
           ORDER BY e.number DESC"#,
        only
    )
    .fetch_all(&mut *conn)
    .await?;
    let decisions = sqlx::query!(
        r#"SELECT d.entry_id AS "entry_id!: i64", d.action, s.number AS "superseded_by?: i64",
             d.decided_by, d.reason, d.created_at
           FROM knowledge_decisions d
           JOIN knowledge_entries e ON e.id = d.entry_id
           LEFT JOIN knowledge_entries s ON s.id = d.superseded_by_id
           WHERE ?1 IS NULL OR e.number = ?1
           ORDER BY d.id"#,
        only
    )
    .fetch_all(&mut *conn)
    .await?;
    let replaced = sqlx::query!(
        r#"SELECT d.superseded_by_id AS "by!: i64", e.number AS "number!: i64"
           FROM knowledge_decisions d JOIN knowledge_entries e ON e.id = d.entry_id
           WHERE d.superseded_by_id IS NOT NULL
           ORDER BY e.number"#
    )
    .fetch_all(&mut *conn)
    .await?;
    let knowledge = |number: i64| {
        KnowledgeId::try_from_db(number).ok_or(StoreError::Corrupt("knowledge_entries.number"))
    };
    let mut entries = Vec::with_capacity(rows.len());
    for row in rows {
        let scope = match row.scope.as_str() {
            "project" => ScopeRef::Project,
            "area" => ScopeRef::Area(
                row.area
                    .as_deref()
                    .and_then(|name| AreaName::parse(name).ok())
                    .ok_or(StoreError::Corrupt("knowledge_entries.area_id"))?,
            ),
            "goal" => ScopeRef::Goal(
                row.goal
                    .and_then(GoalId::try_from_db)
                    .ok_or(StoreError::Corrupt("knowledge_entries.goal_id"))?,
            ),
            "milestone" => ScopeRef::Milestone(
                row.milestone
                    .and_then(MilestoneId::try_from_db)
                    .ok_or(StoreError::Corrupt("knowledge_entries.milestone_id"))?,
            ),
            _ => return Err(StoreError::Corrupt("knowledge_entries.scope")),
        };
        let mut own = Vec::new();
        for decision in decisions
            .iter()
            .filter(|decision| decision.entry_id == row.id)
        {
            own.push(DecisionRow {
                action: KnowledgeAction::parse(&decision.action)
                    .ok_or(StoreError::Corrupt("knowledge_decisions.action"))?,
                superseded_by: decision.superseded_by.map(knowledge).transpose()?,
                decided_by: decision.decided_by.clone(),
                reason: decision.reason.clone(),
                at: time(decision.created_at, "knowledge_decisions.created_at")?,
            });
        }
        let supersedes = replaced
            .iter()
            .filter(|older| older.by == row.id)
            .map(|older| knowledge(older.number))
            .collect::<Result<Vec<_>, _>>()?;
        entries.push(EntryRow {
            id: row.id,
            number: knowledge(row.number)?,
            kind: KnowledgeKind::parse(&row.kind)
                .ok_or(StoreError::Corrupt("knowledge_entries.kind"))?,
            title: row.title,
            body: row.body,
            scope,
            revision: RevisionId::try_from_db(row.revision)
                .ok_or(StoreError::Corrupt("revisions.number"))?,
            sources: Sources {
                task: row.task.and_then(TaskId::try_from_db),
                proposal: row.proposal.and_then(ProposalId::try_from_db),
                comment: row.comment.and_then(CommentId::try_from_db),
                check_run: row.check_run.and_then(CheckRunId::try_from_db),
            },
            evidence: row.evidence,
            recorded_by: row.recorded_by,
            recorded_at: time(row.created_at, "knowledge_entries.created_at")?,
            decisions: own,
            supersedes,
        });
    }
    Ok(entries)
}

/// A proposed rule that no person decided yet, which waits for one.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct WaitingRule {
    pub number: KnowledgeId,
    pub title: String,
    pub recorded_at: Timestamp,
}

/// The proposed rules without a decision, oldest first: an entry is unverified until its first decision.
pub async fn waiting_rules(conn: &mut SqliteConnection) -> Result<Vec<WaitingRule>, StoreError> {
    let rows = sqlx::query!(
        r#"SELECT e.number AS "number!: i64", e.title, e.created_at
           FROM knowledge_entries e
           WHERE e.kind = 'rule'
             AND NOT EXISTS (SELECT 1 FROM knowledge_decisions d WHERE d.entry_id = e.id)
           ORDER BY e.number"#
    )
    .fetch_all(&mut *conn)
    .await?;
    rows.into_iter()
        .map(|row| {
            Ok(WaitingRule {
                number: KnowledgeId::try_from_db(row.number)
                    .ok_or(StoreError::Corrupt("knowledge_entries.number"))?,
                title: row.title,
                recorded_at: time(row.created_at, "knowledge_entries.created_at")?,
            })
        })
        .collect()
}

/// The newest choice of the knowledge switch: whether it is on, by whom and when.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SwitchRow {
    pub enabled: bool,
    pub set_by: String,
    pub set_at: Timestamp,
}

/// The newest choice; `None` for a project that never chose, which has knowledge off.
pub async fn switch(conn: &mut SqliteConnection) -> Result<Option<SwitchRow>, StoreError> {
    let row = sqlx::query!(
        r#"SELECT enabled AS "enabled!: bool", set_by, created_at
           FROM knowledge_switches ORDER BY id DESC LIMIT 1"#
    )
    .fetch_optional(&mut *conn)
    .await?;
    row.map(|row| {
        Ok(SwitchRow {
            enabled: row.enabled,
            set_by: row.set_by,
            set_at: time(row.created_at, "knowledge_switches.created_at")?,
        })
    })
    .transpose()
}

/// Records a person's choice in the transaction of its event.
pub async fn record_switch(
    tx: &mut WriteTx,
    enabled: bool,
    by: &str,
    now: Timestamp,
) -> Result<(), StoreError> {
    let at = now.as_millis();
    sqlx::query!(
        "INSERT INTO knowledge_switches (enabled, set_by, created_at) VALUES (?, ?, ?)",
        enabled,
        by,
        at
    )
    .execute(tx.conn())
    .await?;
    Ok(())
}
