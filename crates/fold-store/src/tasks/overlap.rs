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

/// Reads the [`OverlapFacts`] of the project: the live assignments with their expected paths, the changed files of their open proposal's newest version and the conflicts of their live workspace; and of the newest `window` proposals the files their versions changed, their conflicted integrations with the files their reports name, their integration with the start of the claim it was made under, and their versions that only resolved a conflict. The window keeps the read bounded as the history grows. Paths and ids only; no content.
pub async fn overlap_facts(pool: &SqlitePool, window: usize) -> Result<OverlapFacts, StoreError> {
    let window = i64::try_from(window).unwrap_or(i64::MAX);
    let mut tx = pool.begin().await?;
    let live = live_assignments(&mut tx).await?;
    let history = path_history(&mut tx, window).await?;
    tx.commit().await?;
    Ok(OverlapFacts { live, history })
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
           ORDER BY 1, 2"#
    )
    .fetch_all(&mut *conn)
    .await?;
    let conflicted = sqlx::query!(
        r#"SELECT t.number AS "task!: i64", k.path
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
    // A conflict path is the tree's bytes; one that is no UTF-8 matches no expected path, so it is left out.
    for row in conflicted {
        if let (Some(position), Ok(path)) =
            (index.get(&task_id(row.task)?), String::from_utf8(row.path))
        {
            let paths = &mut live[*position].recorded;
            if !paths.contains(&path) {
                paths.push(path);
            }
        }
    }
    for assignment in &mut live {
        assignment.recorded.sort();
    }
    Ok(live)
}

/// The history of the newest `window` proposals. SQLite reads only the `path` of each file of a stored conflict report, so neither its hunks nor a report of another shape reach the daemon, and a report that is no JSON gives no paths.
async fn path_history(conn: &mut SqliteConnection, window: i64) -> Result<PathHistory, StoreError> {
    let mut history = PathHistory::default();
    let touches = sqlx::query!(
        r#"WITH recent AS (SELECT id, number FROM proposals ORDER BY number DESC LIMIT ?)
           SELECT DISTINCT r.number AS "proposal!: i64", f.path
           FROM recent r
           JOIN proposal_versions v ON v.proposal_id = r.id
           JOIN proposal_intent_files f ON f.version_id = v.id"#,
        window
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
        r#"WITH recent AS (SELECT id, number FROM proposals ORDER BY number DESC LIMIT ?)
           SELECT r.number AS "proposal!: i64", i.id AS "integration!: i64", i.created_at AS "at!: i64",
                  CASE WHEN f.type = 'object' THEN
                    CASE WHEN json_type(f.value, '$.path') = 'text' THEN json_extract(f.value, '$.path') END
                  END AS "path: String"
           FROM recent r
           JOIN integrations i ON i.proposal_id = r.id
           JOIN json_each(CASE WHEN json_valid(i.report) THEN i.report ELSE '{}' END, '$.files') f
           WHERE i.kind = 'proposal' AND i.result = 'conflicted'
           ORDER BY i.id, f.key"#,
        window
    )
    .fetch_all(&mut *conn)
    .await?;
    let mut last: Option<i64> = None;
    for row in conflicts {
        // A lane refresh is recorded as a conflict without a file; no merge conflicted, so it gives no row here.
        let Some(path) = row.path else { continue };
        if last != Some(row.integration) {
            last = Some(row.integration);
            history.conflicts.push(ConflictEvent {
                proposal: proposal_id(row.proposal)?,
                at: time(row.at, "integrations.created_at")?,
                paths: Vec::new(),
            });
        }
        if let Some(event) = history.conflicts.last_mut() {
            event.paths.push(path);
        }
    }
    let landings = sqlx::query!(
        r#"WITH recent AS (SELECT id, number FROM proposals ORDER BY number DESC LIMIT ?)
           SELECT r.number AS "proposal!: i64", MIN(i.created_at) AS "integrated!: i64",
                  COALESCE((SELECT MAX(c.acquired_at) FROM claims c
                            WHERE c.task_id = p.task_id AND c.kind = 'implementation'
                              AND c.acquired_at <= p.created_at), p.created_at) AS "started!: i64"
           FROM recent r
           JOIN proposals p ON p.id = r.id
           JOIN integrations i ON i.proposal_id = p.id
           WHERE i.kind = 'proposal' AND i.result = 'succeeded'
           GROUP BY p.id
           ORDER BY r.number"#,
        window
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
        r#"WITH recent AS (SELECT id, number FROM proposals ORDER BY number DESC LIMIT ?)
           SELECT r.number AS "proposal!: i64", COUNT(*) AS "versions!: i64"
           FROM recent r JOIN proposal_versions v ON v.proposal_id = r.id
           WHERE v.conflict_only = 1
           GROUP BY r.id"#,
        window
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
