use std::collections::BTreeMap;

use fold_core::tasks::overlap::{
    ConflictEvent, ExpectedPath, Landing, LiveAssignment, PathHistory,
};
use fold_core::{ProposalId, TaskId, WorkspaceId};
use sqlx::{SqliteConnection, SqlitePool};

use crate::columns::{count, time};
use crate::error::StoreError;
use crate::store::WriteTx;

/// Replaces the task's expected paths with `paths`, in order; an empty slice removes them. The task must exist.
pub async fn set_expected_paths(
    tx: &mut WriteTx,
    task: TaskId,
    paths: &[ExpectedPath],
) -> Result<(), StoreError> {
    let number = task.to_db();
    let id = sqlx::query_scalar!(
        r#"SELECT id AS "id!: i64" FROM tasks WHERE number = ?"#,
        number
    )
    .fetch_optional(tx.conn())
    .await?
    .ok_or(StoreError::Invalid("the task does not exist"))?;
    sqlx::query!("DELETE FROM task_expected_paths WHERE task_id = ?", id)
        .execute(tx.conn())
        .await?;
    for (index, path) in paths.iter().enumerate() {
        let position =
            i64::try_from(index + 1).map_err(|_| StoreError::Invalid("too many paths"))?;
        let text = path.as_str();
        sqlx::query!(
            "INSERT INTO task_expected_paths (task_id, position, path) VALUES (?, ?, ?)",
            id,
            position,
            text
        )
        .execute(tx.conn())
        .await?;
    }
    Ok(())
}

/// The task's expected paths in their order; none for a task without them or that does not exist.
pub async fn expected_paths(
    conn: &mut SqliteConnection,
    task: TaskId,
) -> Result<Vec<String>, StoreError> {
    let number = task.to_db();
    Ok(sqlx::query_scalar!(
        "SELECT e.path FROM task_expected_paths e JOIN tasks t ON t.id = e.task_id
         WHERE t.number = ? ORDER BY e.position",
        number
    )
    .fetch_all(conn)
    .await?)
}

/// What the overlap estimates read, in one read transaction so the live work and the history agree.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct OverlapFacts {
    /// Every task with an unreleased implementation claim, in task order.
    pub live: Vec<LiveAssignment>,
    pub history: PathHistory,
}

/// Reads the [`OverlapFacts`] of the project: the live assignments with their expected paths, the changed files of their open proposal's newest version and the conflicts of their live workspace; and of every proposal the files its versions changed, its conflicted integrations with the files their reports name, its integration with the start of the claim it was made under, and its versions that only resolved a conflict. Paths and ids only; no content.
pub async fn overlap_facts(pool: &SqlitePool) -> Result<OverlapFacts, StoreError> {
    let mut tx = pool.begin().await?;
    let live = live_assignments(&mut tx).await?;
    let history = path_history(&mut tx).await?;
    tx.commit().await?;
    Ok(OverlapFacts { live, history })
}

/// The `path` of each file of a stored conflict report, the only part the overlap reads, so a report of an older shape still reads.
fn report_paths(report: &str) -> Result<Vec<String>, StoreError> {
    let report: serde_json::Value =
        serde_json::from_str(report).map_err(|_| StoreError::Corrupt("integrations.report"))?;
    Ok(report["files"]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(|file| file["path"].as_str().map(str::to_owned))
        .collect())
}

fn task_id(number: i64) -> Result<TaskId, StoreError> {
    TaskId::try_from_db(number).ok_or(StoreError::Corrupt("tasks.number"))
}

fn proposal_id(number: i64) -> Result<ProposalId, StoreError> {
    ProposalId::try_from_db(number).ok_or(StoreError::Corrupt("proposals.number"))
}

async fn live_assignments(conn: &mut SqliteConnection) -> Result<Vec<LiveAssignment>, StoreError> {
    let rows = sqlx::query!(
        r#"SELECT t.number AS "task!: i64", c.acquired_at AS "since!: i64",
                  (SELECT p.number FROM proposals p WHERE p.task_id = t.id AND p.state = 'open') AS "proposal?: i64",
                  (SELECT w.number FROM workspaces w
                   WHERE w.task_id = t.id AND w.kind = 'task' AND w.state IN ('active', 'missing')
                   ORDER BY w.number DESC LIMIT 1) AS "workspace?: i64",
                  (SELECT m.number - b.number FROM workspaces w
                   JOIN revisions b ON b.id = w.base_revision_id
                   JOIN refs ON refs.name = 'main'
                   JOIN revisions m ON m.id = refs.revision_id
                   WHERE w.task_id = t.id AND w.kind = 'task' AND w.state IN ('active', 'missing')
                   ORDER BY w.number DESC LIMIT 1) AS "behind?: i64"
           FROM claims c JOIN tasks t ON t.id = c.task_id
           WHERE c.kind = 'implementation' AND c.released_at IS NULL
           ORDER BY t.number"#
    )
    .fetch_all(&mut *conn)
    .await?;
    let mut live = Vec::with_capacity(rows.len());
    for row in rows {
        live.push(LiveAssignment {
            task: task_id(row.task)?,
            since: time(row.since, "claims.acquired_at")?,
            proposal: row.proposal.map(proposal_id).transpose()?,
            workspace: row
                .workspace
                .map(|number| {
                    WorkspaceId::try_from_db(number).ok_or(StoreError::Corrupt("workspaces.number"))
                })
                .transpose()?,
            behind: row
                .behind
                .map(|behind| count(behind.max(0), "revisions.number"))
                .transpose()?,
            expected: Vec::new(),
            recorded: Vec::new(),
        });
    }
    let expected = sqlx::query!(
        r#"SELECT t.number AS "task!: i64", e.path
           FROM task_expected_paths e JOIN tasks t ON t.id = e.task_id
           JOIN claims c ON c.task_id = t.id AND c.kind = 'implementation' AND c.released_at IS NULL
           ORDER BY t.number, e.position"#
    )
    .fetch_all(&mut *conn)
    .await?;
    let recorded = sqlx::query!(
        r#"SELECT t.number AS "task!: i64", f.path AS "path!: String"
           FROM proposals p
           JOIN tasks t ON t.id = p.task_id
           JOIN claims c ON c.task_id = t.id AND c.kind = 'implementation' AND c.released_at IS NULL
           JOIN proposal_versions v ON v.proposal_id = p.id
             AND v.version = (SELECT MAX(version) FROM proposal_versions WHERE proposal_id = p.id)
           JOIN proposal_intent_files f ON f.version_id = v.id
           WHERE p.state = 'open'
           UNION
           SELECT t.number AS "task!: i64", CAST(k.path AS TEXT) AS path
           FROM workspace_conflicts k
           JOIN workspaces w ON w.id = k.workspace_id
           JOIN tasks t ON t.id = w.task_id
           JOIN claims c ON c.task_id = t.id AND c.kind = 'implementation' AND c.released_at IS NULL
           WHERE w.kind = 'task' AND w.state IN ('active', 'missing')
           ORDER BY 1, 2"#
    )
    .fetch_all(&mut *conn)
    .await?;
    let mut index: BTreeMap<TaskId, usize> = BTreeMap::new();
    for (position, assignment) in live.iter().enumerate() {
        index.insert(assignment.task, position);
    }
    for row in expected {
        if let Some(position) = index.get(&task_id(row.task)?) {
            live[*position].expected.push(row.path);
        }
    }
    for row in recorded {
        if let Some(position) = index.get(&task_id(row.task)?) {
            live[*position].recorded.push(row.path);
        }
    }
    Ok(live)
}

async fn path_history(conn: &mut SqliteConnection) -> Result<PathHistory, StoreError> {
    let mut history = PathHistory::default();
    let touches = sqlx::query!(
        r#"SELECT DISTINCT p.number AS "proposal!: i64", f.path
           FROM proposal_intent_files f
           JOIN proposal_versions v ON v.id = f.version_id
           JOIN proposals p ON p.id = v.proposal_id"#
    )
    .fetch_all(&mut *conn)
    .await?;
    for row in touches {
        history
            .touches
            .entry(proposal_id(row.proposal)?)
            .or_default()
            .insert(row.path);
    }
    let conflicts = sqlx::query!(
        r#"SELECT p.number AS "proposal!: i64", i.created_at, i.report
           FROM integrations i JOIN proposals p ON p.id = i.proposal_id
           WHERE i.kind = 'proposal' AND i.result = 'conflicted'
           ORDER BY i.id"#
    )
    .fetch_all(&mut *conn)
    .await?;
    for row in conflicts {
        let paths = report_paths(&row.report)?;
        // A lane refresh is recorded as a conflict without a file; no merge conflicted.
        if paths.is_empty() {
            continue;
        }
        history.conflicts.push(ConflictEvent {
            proposal: proposal_id(row.proposal)?,
            at: time(row.created_at, "integrations.created_at")?,
            paths,
        });
    }
    let landings = sqlx::query!(
        r#"SELECT p.number AS "proposal!: i64", MIN(i.created_at) AS "integrated!: i64",
                  COALESCE((SELECT MAX(c.acquired_at) FROM claims c
                            WHERE c.task_id = p.task_id AND c.kind = 'implementation'
                              AND c.acquired_at <= p.created_at), p.created_at) AS "started!: i64"
           FROM integrations i JOIN proposals p ON p.id = i.proposal_id
           WHERE i.kind = 'proposal' AND i.result = 'succeeded'
           GROUP BY p.id
           ORDER BY p.number"#
    )
    .fetch_all(&mut *conn)
    .await?;
    for row in landings {
        history.landings.push(Landing {
            proposal: proposal_id(row.proposal)?,
            started: time(row.started, "claims.acquired_at")?,
            integrated: time(row.integrated, "integrations.created_at")?,
        });
    }
    let conflict_only = sqlx::query!(
        r#"SELECT p.number AS "proposal!: i64", COUNT(*) AS "versions!: i64"
           FROM proposal_versions v JOIN proposals p ON p.id = v.proposal_id
           WHERE v.conflict_only = 1
           GROUP BY p.id"#
    )
    .fetch_all(&mut *conn)
    .await?;
    for row in conflict_only {
        history.conflict_only_versions.insert(
            proposal_id(row.proposal)?,
            count(row.versions, "proposal_versions.conflict_only")?,
        );
    }
    Ok(history)
}
