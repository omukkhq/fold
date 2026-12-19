use std::collections::{BTreeMap, BTreeSet};

use fold_core::tasks::goal_control::{Control, ControlAction, Hold, held_tasks, released_tasks};
use fold_core::{AgentName, GoalId, ProposalId, TaskId, Timestamp, WorkspaceId};
use sqlx::SqliteConnection;

use crate::columns::{count, optional_time, time};
use crate::{StoreError, WriteTx};

/// One pause, resume or cancellation of a goal.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ControlRow {
    /// The row id, which a goal stop of a worker names; it never leaves the daemon.
    pub id: i64,
    pub goal: GoalId,
    pub action: ControlAction,
    /// The active approved version the person saw.
    pub version: u32,
    pub actor: String,
    pub reason: String,
    pub request_key: String,
    pub preview_digest: Option<String>,
    pub at: Timestamp,
}

pub struct NewControl<'a> {
    pub goal: GoalId,
    pub action: ControlAction,
    pub version: u32,
    pub actor: &'a str,
    pub reason: &'a str,
    pub request_key: &'a str,
    pub preview_digest: Option<&'a str>,
    pub now: Timestamp,
}

struct RawControl {
    id: i64,
    goal: i64,
    action: String,
    version: i64,
    actor: String,
    reason: String,
    request_key: String,
    preview_digest: Option<String>,
    created_at: i64,
}

impl RawControl {
    fn into_row(self) -> Result<ControlRow, StoreError> {
        Ok(ControlRow {
            id: self.id,
            goal: goal_id(self.goal)?,
            action: ControlAction::parse(&self.action)
                .ok_or(StoreError::Corrupt("goal_controls.action"))?,
            version: count(self.version, "goal_controls.version")?,
            actor: self.actor,
            reason: self.reason,
            request_key: self.request_key,
            preview_digest: self.preview_digest,
            at: time(self.created_at, "goal_controls.created_at")?,
        })
    }
}

fn goal_id(number: i64) -> Result<GoalId, StoreError> {
    GoalId::try_from_db(number).ok_or(StoreError::Corrupt("goals.number"))
}

fn task_id(number: i64) -> Result<TaskId, StoreError> {
    TaskId::try_from_db(number).ok_or(StoreError::Corrupt("tasks.number"))
}

pub async fn insert(tx: &mut WriteTx, new: &NewControl<'_>) -> Result<ControlRow, StoreError> {
    let number = new.goal.to_db();
    let action = new.action.as_str();
    let version = i64::from(new.version);
    let now = new.now.as_millis();
    let id = sqlx::query_scalar!(
        r#"INSERT INTO goal_controls (goal_id, action, version, actor, reason, request_key, preview_digest, created_at)
           SELECT id, ?, ?, ?, ?, ?, ?, ? FROM goals WHERE number = ? RETURNING id AS "id!: i64""#,
        action,
        version,
        new.actor,
        new.reason,
        new.request_key,
        new.preview_digest,
        now,
        number
    )
    .fetch_optional(tx.conn())
    .await?
    .ok_or(StoreError::Invalid("the goal does not exist"))?;
    Ok(ControlRow {
        id,
        goal: new.goal,
        action: new.action,
        version: new.version,
        actor: new.actor.to_owned(),
        reason: new.reason.to_owned(),
        request_key: new.request_key.to_owned(),
        preview_digest: new.preview_digest.map(str::to_owned),
        at: new.now,
    })
}

/// The control that `actor` wrote with `request_key`, if any.
pub async fn receipt(
    conn: &mut SqliteConnection,
    actor: &str,
    request_key: &str,
) -> Result<Option<ControlRow>, StoreError> {
    sqlx::query_as!(
        RawControl,
        r#"SELECT c.id AS "id!: i64", g.number AS goal, c.action, c.version, c.actor, c.reason, c.request_key, c.preview_digest, c.created_at
           FROM goal_controls c JOIN goals g ON g.id = c.goal_id
           WHERE c.actor = ? AND c.request_key = ?"#,
        actor,
        request_key
    )
    .fetch_optional(conn)
    .await?
    .map(RawControl::into_row)
    .transpose()
}

/// The latest control of `goal`, which decides its [`Control`].
pub async fn latest(
    conn: &mut SqliteConnection,
    goal: GoalId,
) -> Result<Option<ControlRow>, StoreError> {
    let number = goal.to_db();
    sqlx::query_as!(
        RawControl,
        r#"SELECT c.id AS "id!: i64", g.number AS goal, c.action, c.version, c.actor, c.reason, c.request_key, c.preview_digest, c.created_at
           FROM goal_controls c JOIN goals g ON g.id = c.goal_id
           WHERE g.number = ? ORDER BY c.id DESC LIMIT 1"#,
        number
    )
    .fetch_optional(conn)
    .await?
    .map(RawControl::into_row)
    .transpose()
}

/// The goals whose latest control is a pause or a cancellation.
pub async fn held_goals(
    conn: &mut SqliteConnection,
) -> Result<BTreeMap<GoalId, Control>, StoreError> {
    let rows = sqlx::query!(
        r#"SELECT g.number, c.action FROM goal_controls c JOIN goals g ON g.id = c.goal_id
           WHERE c.id = (SELECT MAX(x.id) FROM goal_controls x WHERE x.goal_id = c.goal_id)
             AND c.action IN ('pause', 'cancel')"#
    )
    .fetch_all(conn)
    .await?;
    let mut held = BTreeMap::new();
    for row in rows {
        let action =
            ControlAction::parse(&row.action).ok_or(StoreError::Corrupt("goal_controls.action"))?;
        held.insert(goal_id(row.number)?, Control::after(Some(action)));
    }
    Ok(held)
}

/// A goal whose latest control is a pause or a cancellation, with the outcome of the version that control names.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct HeldGoal {
    pub control: ControlRow,
    pub outcome: String,
}

/// Every goal whose latest control is a pause or a cancellation, in goal number order, in one read.
pub async fn latest_holds(conn: &mut SqliteConnection) -> Result<Vec<HeldGoal>, StoreError> {
    sqlx::query!(
        r#"SELECT c.id AS "id!: i64", g.number AS goal, c.action, c.version, c.actor, c.reason, c.request_key, c.preview_digest, c.created_at,
                  v.outcome AS "outcome!: String"
           FROM goal_controls c JOIN goals g ON g.id = c.goal_id
           JOIN goal_versions v ON v.goal_id = c.goal_id AND v.version = c.version
           WHERE c.id = (SELECT MAX(x.id) FROM goal_controls x WHERE x.goal_id = c.goal_id)
             AND c.action IN ('pause', 'cancel')
           ORDER BY g.number"#
    )
    .fetch_all(conn)
    .await?
    .into_iter()
    .map(|row| {
        Ok(HeldGoal {
            control: RawControl {
                id: row.id,
                goal: row.goal,
                action: row.action,
                version: row.version,
                actor: row.actor,
                reason: row.reason,
                request_key: row.request_key,
                preview_digest: row.preview_digest,
                created_at: row.created_at,
            }
            .into_row()?,
            outcome: row.outcome,
        })
    })
    .collect()
}

/// The cancelled goals of `holds` that still have open proposals or unreleased implementation claims for a person to dispose of, with a fixed number of reads whatever the number of goals: the tasks of each goal as [`goal_tasks`] reads them, then one read of the open work of them all.
pub async fn cancelled_with_open_work(
    conn: &mut SqliteConnection,
    holds: &[HeldGoal],
) -> Result<BTreeSet<GoalId>, StoreError> {
    let cancelled: BTreeMap<GoalId, Control> = holds
        .iter()
        .filter(|held| held.control.action == ControlAction::Cancel)
        .map(|held| (held.control.goal, Control::Cancelled))
        .collect();
    if cancelled.is_empty() {
        return Ok(BTreeSet::new());
    }
    let (owned, children) = ownership(&mut *conn).await?;
    let mut owner = BTreeMap::<TaskId, Vec<GoalId>>::new();
    for goal in cancelled.keys() {
        let mut controls = cancelled.clone();
        controls.insert(*goal, Control::Paused);
        for (task, hold) in held_tasks(&owned, &children, &controls) {
            if hold.goal == *goal {
                owner.entry(task).or_default().push(*goal);
            }
        }
    }
    let tasks: Vec<TaskId> = owner.keys().copied().collect();
    if tasks.is_empty() {
        return Ok(BTreeSet::new());
    }
    let numbers = json_numbers(&tasks)?;
    let open = sqlx::query_scalar!(
        r#"SELECT t.number AS "task!: i64" FROM tasks t
           WHERE t.number IN (SELECT value FROM json_each(?1))
             AND (EXISTS (SELECT 1 FROM proposals p WHERE p.task_id = t.id AND p.state = 'open')
                  OR EXISTS (SELECT 1 FROM claims c WHERE c.task_id = t.id AND c.kind = 'implementation' AND c.released_at IS NULL))"#,
        numbers
    )
    .fetch_all(conn)
    .await?;
    let mut goals = BTreeSet::new();
    for task in open {
        if let Some(owners) = owner.get(&task_id(task)?) {
            goals.extend(owners.iter().copied());
        }
    }
    Ok(goals)
}

/// Each task that a milestone owns by its latest ownership record (a receipt, an adoption or a move), with that record's goal, and each `(parent, child)` link of the project's parent tasks. An older record of a task that moved owns nothing here.
async fn ownership(
    conn: &mut SqliteConnection,
) -> Result<(Vec<(TaskId, GoalId)>, Vec<(TaskId, TaskId)>), StoreError> {
    let owned = sqlx::query!(
        r#"SELECT l.task_number AS "task_number!: i64", g.number AS "goal!: i64"
           FROM milestone_task_latest l JOIN goals g ON g.id = l.goal_id"#
    )
    .fetch_all(&mut *conn)
    .await?
    .into_iter()
    .map(|row| Ok((task_id(row.task_number)?, goal_id(row.goal)?)))
    .collect::<Result<Vec<_>, StoreError>>()?;
    let children = sqlx::query!(
        r#"SELECT t.number AS "parent!: i64", n.number AS "child!: i64"
           FROM dependencies d JOIN tasks t ON t.id = d.task_id JOIN tasks n ON n.id = d.needs_task_id
           WHERE d.origin = 'checklist'"#
    )
    .fetch_all(&mut *conn)
    .await?
    .into_iter()
    .map(|row| Ok((task_id(row.parent)?, task_id(row.child)?)))
    .collect::<Result<Vec<_>, StoreError>>()?;
    Ok((owned, children))
}

/// The tasks whose new starts a paused goal holds ([`held_tasks`]); empty, after one read, while no goal is paused or cancelled.
pub async fn held(conn: &mut SqliteConnection) -> Result<BTreeMap<TaskId, Hold>, StoreError> {
    let controls = held_goals(&mut *conn).await?;
    if controls.is_empty() {
        return Ok(BTreeMap::new());
    }
    let (owned, children) = ownership(&mut *conn).await?;
    Ok(held_tasks(&owned, &children, &controls))
}

/// The tasks that a cancellation released to normal tasks ([`released_tasks`]): their ownership records stay as the cancelled goal's history, and a task here can be adopted into another goal. Empty, after one read, while no goal is paused or cancelled.
pub async fn released(conn: &mut SqliteConnection) -> Result<BTreeSet<TaskId>, StoreError> {
    let controls = held_goals(&mut *conn).await?;
    if controls.is_empty() {
        return Ok(BTreeSet::new());
    }
    let (owned, children) = ownership(&mut *conn).await?;
    Ok(released_tasks(&owned, &children, &controls))
}

/// The tasks of `goal`: those a pause of it would hold, whatever its control is now, as [`held`] reads them: another cancelled goal's records own nothing, so a task they released under a task of `goal` is the goal's. For a cancelled `goal` they are its history: the tasks it owned before the cancellation released them.
pub async fn goal_tasks(
    conn: &mut SqliteConnection,
    goal: GoalId,
) -> Result<Vec<TaskId>, StoreError> {
    let mut controls: BTreeMap<GoalId, Control> = held_goals(&mut *conn)
        .await?
        .into_iter()
        .filter(|(_, control)| *control == Control::Cancelled)
        .collect();
    controls.insert(goal, Control::Paused);
    let (owned, children) = ownership(conn).await?;
    Ok(held_tasks(&owned, &children, &controls)
        .into_iter()
        .filter(|(_, hold)| hold.goal == goal)
        .map(|(task, _)| task)
        .collect())
}

/// The work of a set of tasks that a cancellation leaves for a person to dispose of, and that a pause leaves in place.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Impact {
    /// Open proposals of the tasks.
    pub proposals: Vec<ProposalId>,
    /// Unreleased implementation claims, as the task and its holder.
    pub claims: Vec<(TaskId, AgentName)>,
    /// Live task workspaces, as the workspace and its task.
    pub workspaces: Vec<(WorkspaceId, TaskId)>,
    /// Task workers of the tasks that have not ended, with their state.
    pub workers: Vec<AgentName>,
}

fn json_numbers(tasks: &[TaskId]) -> Result<String, StoreError> {
    serde_json::to_string(&tasks.iter().map(|task| task.to_db()).collect::<Vec<_>>())
        .map_err(|_| StoreError::Invalid("task numbers"))
}

pub async fn impact(conn: &mut SqliteConnection, tasks: &[TaskId]) -> Result<Impact, StoreError> {
    if tasks.is_empty() {
        return Ok(Impact::default());
    }
    let numbers = json_numbers(tasks)?;
    let proposals = sqlx::query_scalar!(
        r#"SELECT p.number AS "number!: i64" FROM proposals p JOIN tasks t ON t.id = p.task_id
           WHERE p.state = 'open' AND t.number IN (SELECT value FROM json_each(?))
           ORDER BY p.number"#,
        numbers
    )
    .fetch_all(&mut *conn)
    .await?
    .into_iter()
    .map(|number| ProposalId::try_from_db(number).ok_or(StoreError::Corrupt("proposals.number")))
    .collect::<Result<_, _>>()?;
    let claims = sqlx::query!(
        r#"SELECT t.number AS "task!: i64", a.name AS agent
           FROM claims c JOIN tasks t ON t.id = c.task_id
           JOIN workers w ON w.id = c.worker_id JOIN agents a ON a.id = w.agent_id
           WHERE c.kind = 'implementation' AND c.released_at IS NULL
             AND t.number IN (SELECT value FROM json_each(?))
           ORDER BY t.number"#,
        numbers
    )
    .fetch_all(&mut *conn)
    .await?
    .into_iter()
    .map(|row| {
        Ok((
            task_id(row.task)?,
            AgentName::parse(&row.agent).map_err(|_| StoreError::Corrupt("agents.name"))?,
        ))
    })
    .collect::<Result<_, StoreError>>()?;
    let workspaces = sqlx::query!(
        r#"SELECT s.number AS "workspace!: i64", t.number AS "task!: i64"
           FROM workspaces s JOIN tasks t ON t.id = s.task_id
           WHERE s.kind = 'task' AND s.state IN ('active', 'missing')
             AND t.number IN (SELECT value FROM json_each(?))
           ORDER BY s.number"#,
        numbers
    )
    .fetch_all(&mut *conn)
    .await?
    .into_iter()
    .map(|row| {
        Ok((
            WorkspaceId::try_from_db(row.workspace)
                .ok_or(StoreError::Corrupt("workspaces.number"))?,
            task_id(row.task)?,
        ))
    })
    .collect::<Result<_, StoreError>>()?;
    let workers = sqlx::query_scalar!(
        r#"SELECT DISTINCT a.name AS "name!: String"
           FROM worker_processes w JOIN agents a ON a.id = w.agent_id
           JOIN worker_tasks b ON b.worker_process_id = w.id JOIN tasks t ON t.id = b.task_id
           WHERE w.role = 'task_worker' AND w.state NOT IN ('stopped', 'failed')
             AND t.number IN (SELECT value FROM json_each(?))
           ORDER BY a.name"#,
        numbers
    )
    .fetch_all(&mut *conn)
    .await?
    .into_iter()
    .map(|name| AgentName::parse(&name).map_err(|_| StoreError::Corrupt("agents.name")))
    .collect::<Result<_, _>>()?;
    Ok(Impact {
        proposals,
        claims,
        workspaces,
        workers,
    })
}

/// The newest completion of any of `tasks`.
pub async fn last_completion(
    conn: &mut SqliteConnection,
    tasks: &[TaskId],
) -> Result<Option<Timestamp>, StoreError> {
    if tasks.is_empty() {
        return Ok(None);
    }
    let numbers = json_numbers(tasks)?;
    let at = sqlx::query_scalar!(
        r#"SELECT MAX(c.created_at) AS "at?: i64" FROM completions c JOIN tasks t ON t.id = c.task_id
           WHERE t.number IN (SELECT value FROM json_each(?))"#,
        numbers
    )
    .fetch_one(conn)
    .await?;
    optional_time(at, "completions.created_at")
}

/// When the oldest milestone plan of `goal` that waits for a person's decision was staged: the newest version of a candidate with no decision.
pub async fn plan_waits_since(
    conn: &mut SqliteConnection,
    goal: GoalId,
) -> Result<Option<Timestamp>, StoreError> {
    let number = goal.to_db();
    let at = sqlx::query_scalar!(
        r#"SELECT MIN(c.created_at) AS "at?: i64" FROM plan_candidates c JOIN goals g ON g.id = c.goal_id
           WHERE g.number = ?
             AND c.version = (SELECT MAX(version) FROM plan_candidates x WHERE x.name = c.name)
             AND NOT EXISTS (SELECT 1 FROM plan_decisions d WHERE d.name = c.name AND d.version = c.version)"#,
        number
    )
    .fetch_one(conn)
    .await?;
    optional_time(at, "plan_candidates.created_at")
}

/// The worker row ids that hold an unreleased claim, of either kind, on one of `tasks`.
pub async fn claim_holders(
    conn: &mut SqliteConnection,
    tasks: &[TaskId],
) -> Result<Vec<i64>, StoreError> {
    if tasks.is_empty() {
        return Ok(Vec::new());
    }
    let numbers = json_numbers(tasks)?;
    Ok(sqlx::query_scalar!(
        r#"SELECT DISTINCT c.worker_id AS "worker!: i64" FROM claims c JOIN tasks t ON t.id = c.task_id
           WHERE c.released_at IS NULL AND t.number IN (SELECT value FROM json_each(?))
           ORDER BY c.worker_id"#,
        numbers
    )
    .fetch_all(conn)
    .await?)
}

/// The pause or cancellation of a goal that stopped a task worker, as the worker's row keeps it.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct GoalStop {
    pub goal: GoalId,
    /// `Pause` or `Cancel`.
    pub action: ControlAction,
}

/// Records on the stopping or ended task worker row `worker` that the goal control `control` stopped it.
pub async fn mark_goal_stop(tx: &mut WriteTx, worker: i64, control: i64) -> Result<(), StoreError> {
    sqlx::query!(
        "UPDATE worker_processes SET goal_stop_id = ?2 WHERE id = ?1",
        worker,
        control
    )
    .execute(tx.conn())
    .await?;
    Ok(())
}

/// A goal stop recorded on a worker row, with the worker's tasks.
struct StopRow {
    agent: String,
    stop: GoalStop,
    tasks: Vec<TaskId>,
}

/// The goal stops recorded on worker rows, of `worker` alone when given, whether or not they still hold.
async fn stop_rows(
    conn: &mut SqliteConnection,
    worker: Option<i64>,
) -> Result<Vec<StopRow>, StoreError> {
    let rows = sqlx::query!(
        r#"SELECT a.name AS "agent!: String", g.number AS "goal!: i64",
                  c.action AS "action!: String",
                  (SELECT json_group_array(t.number) FROM worker_tasks b JOIN tasks t ON t.id = b.task_id
                   WHERE b.worker_process_id = w.id) AS "tasks!: String"
           FROM worker_processes w JOIN agents a ON a.id = w.agent_id
           JOIN goal_controls c ON c.id = w.goal_stop_id JOIN goals g ON g.id = c.goal_id
           WHERE ?1 IS NULL OR w.id = ?1
           ORDER BY w.id"#,
        worker
    )
    .fetch_all(conn)
    .await?;
    rows.into_iter()
        .map(|row| {
            let numbers: Vec<i64> = serde_json::from_str(&row.tasks)
                .map_err(|_| StoreError::Corrupt("worker_tasks.task_id"))?;
            Ok(StopRow {
                agent: row.agent,
                stop: GoalStop {
                    goal: goal_id(row.goal)?,
                    action: ControlAction::parse(&row.action)
                        .ok_or(StoreError::Corrupt("goal_controls.action"))?,
                },
                tasks: numbers.into_iter().map(task_id).collect::<Result<_, _>>()?,
            })
        })
        .collect()
}

/// The stops of `rows` that still hold: a stop holds only while one of the worker's tasks is still a task of the stop's goal ([`goal_tasks`]), by its own newest ownership record or the one of a task above it. A task that moved to another goal, or that such a goal's cancellation released, frees its worker for the starts fold owes it; a cancellation keeps the history of the tasks it released, so its stop holds until a person moves or adopts the task.
async fn holding(
    conn: &mut SqliteConnection,
    rows: Vec<StopRow>,
) -> Result<Vec<StopRow>, StoreError> {
    let mut tasks_of: BTreeMap<GoalId, BTreeSet<TaskId>> = BTreeMap::new();
    let mut kept = Vec::with_capacity(rows.len());
    for row in rows {
        let goal = row.stop.goal;
        if let std::collections::btree_map::Entry::Vacant(slot) = tasks_of.entry(goal) {
            slot.insert(goal_tasks(&mut *conn, goal).await?.into_iter().collect());
        }
        if tasks_of
            .get(&goal)
            .is_some_and(|tasks| row.tasks.iter().any(|task| tasks.contains(task)))
        {
            kept.push(row);
        }
    }
    Ok(kept)
}

/// The goal stop of the worker row `worker`, if a goal's pause or cancellation stopped it, no start ran it since, and the stop still holds ([`holding`]).
pub async fn goal_stop(
    conn: &mut SqliteConnection,
    worker: i64,
) -> Result<Option<GoalStop>, StoreError> {
    let rows = stop_rows(&mut *conn, Some(worker)).await?;
    Ok(holding(conn, rows)
        .await?
        .into_iter()
        .next()
        .map(|row| row.stop))
}

/// The agents whose worker rows a goal's pause or cancellation stopped, no start ran since, and whose stop still holds ([`holding`]).
pub async fn goal_stopped_agents(
    conn: &mut SqliteConnection,
) -> Result<BTreeSet<AgentName>, StoreError> {
    let rows = stop_rows(&mut *conn, None).await?;
    holding(conn, rows)
        .await?
        .into_iter()
        .map(|row| AgentName::parse(&row.agent).map_err(|_| StoreError::Corrupt("agents.name")))
        .collect()
}

/// The worker row ids that a pause of `goal` stopped and no start ran since, also those whose task moved to another goal since: the resume queues each, and its start ends the mark, which would hold again if the task moved back.
pub async fn stopped_by_pause(
    conn: &mut SqliteConnection,
    goal: GoalId,
) -> Result<BTreeSet<i64>, StoreError> {
    let number = goal.to_db();
    Ok(sqlx::query_scalar!(
        r#"SELECT w.id AS "id!: i64" FROM worker_processes w
           JOIN goal_controls c ON c.id = w.goal_stop_id JOIN goals g ON g.id = c.goal_id
           WHERE g.number = ? AND c.action = 'pause'"#,
        number
    )
    .fetch_all(conn)
    .await?
    .into_iter()
    .collect())
}

/// Moves the goal stops of every worker that a control of `goal` stopped to the goal's cancellation `cancel`, so a worker its pause stopped is a worker its cancellation stopped.
pub async fn move_stops_to_cancel(
    tx: &mut WriteTx,
    goal: GoalId,
    cancel: i64,
) -> Result<(), StoreError> {
    let number = goal.to_db();
    sqlx::query!(
        "UPDATE worker_processes SET goal_stop_id = ?2
         WHERE goal_stop_id IN (SELECT c.id FROM goal_controls c JOIN goals g ON g.id = c.goal_id WHERE g.number = ?1)",
        number,
        cancel
    )
    .execute(tx.conn())
    .await?;
    Ok(())
}
