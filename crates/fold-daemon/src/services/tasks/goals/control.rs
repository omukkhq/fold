use std::collections::{BTreeMap, BTreeSet};

use fold_core::events::types;
use fold_core::tasks::goal_control::{
    Control, ControlAction, ControlFacts, Hold, check_action, check_reason, impact_digest,
};
use fold_core::tasks::goals::check_request_key;
use fold_core::{
    Actor, EventActor, FoldError, GoalId, NewEvent, Role, TaskId, Timestamp, codes, policy,
};
use fold_store::agents::{DropReason, NewQueuedStart};
use fold_store::tasks::goal_controls::{self as store, ControlRow, NewControl};
use fold_store::tasks::{claims, evidence, goals};
use fold_store::{SqliteConnection, StoreError, WriteTx, agents};
use serde::{Deserialize, Serialize};
use serde_json::json;
use utoipa::ToSchema;

use super::{TaskError, TaskService, conflict, tell_main_text};
use crate::services::agents::{starter_in, starter_of};
use crate::services::events::EventBuffer;

/// The control a goal is under: `runs`, `paused` or `cancelled`.
#[derive(Serialize, ToSchema)]
#[schema(as = GoalControlState)]
#[serde(rename_all = "snake_case")]
#[expect(dead_code, reason = "only the OpenAPI schema of GoalControlState")]
pub(crate) enum ControlSchema {
    Runs,
    Paused,
    Cancelled,
}

/// The person's latest pause, resume or cancellation of a goal; every field but `control` is null for a goal no person controlled.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
pub struct GoalControlView {
    pub goal: String,
    #[schema(value_type = ControlSchema)]
    pub control: String,
    /// `pause`, `resume` or `cancel`.
    #[schema(required = true)]
    pub action: Option<String>,
    /// The person who took the action.
    #[schema(required = true)]
    pub by: Option<String>,
    #[schema(required = true)]
    pub reason: Option<String>,
    /// UTC milliseconds of the action.
    #[schema(required = true)]
    pub at: Option<i64>,
    /// The active approved version the person saw.
    #[schema(required = true)]
    pub version: Option<u32>,
}

impl GoalControlView {
    fn of(goal: GoalId, latest: Option<&ControlRow>) -> Self {
        Self {
            goal: goal.to_string(),
            control: Control::after(latest.map(|row| row.action))
                .as_str()
                .to_owned(),
            action: latest.map(|row| row.action.as_str().to_owned()),
            by: latest.map(|row| row.actor.clone()),
            reason: latest.map(|row| row.reason.clone()),
            at: latest.map(|row| row.at.as_millis()),
            version: latest.map(|row| row.version),
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
pub struct ClaimImpactView {
    pub task: String,
    /// The agent whose worker holds the claim.
    pub holder: String,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
pub struct WorkspaceImpactView {
    pub workspace: String,
    pub task: String,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
pub struct QueuedImpactView {
    /// `task_worker` or `reviewer`.
    pub role: String,
    #[schema(required = true)]
    pub area: Option<String>,
    pub tasks: Vec<String>,
    /// The actor label of whoever queued the start.
    pub queued_by: String,
}

/// What a pause leaves in place and what a cancellation leaves for a person to dispose of. A cancellation names `digest`, so the person cancels only the impact they read; it drops the queued starts and releases the tasks to normal tasks, and fold deletes, releases or closes nothing else here.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
pub struct GoalImpactView {
    pub goal: String,
    /// The active approved version; null for a goal without one.
    #[schema(required = true)]
    pub version: Option<u32>,
    pub control: GoalControlView,
    /// The goal's tasks: those on its milestone receipts and their children.
    pub tasks: Vec<String>,
    /// Open proposals of those tasks; a person approves, integrates or closes each through the review commands.
    pub proposals: Vec<String>,
    pub claims: Vec<ClaimImpactView>,
    /// Worker starts waiting in the queue for those tasks.
    pub queued_starts: Vec<QueuedImpactView>,
    /// Live task workspaces; their files stay as they are.
    pub workspaces: Vec<WorkspaceImpactView>,
    /// Task workers of those tasks that have not ended; a pause or cancellation stops them and keeps their claims, files and sessions.
    pub workers: Vec<String>,
    /// Tasks of other work that need a task of this goal, which a pause holds back too.
    pub needed_by: Vec<String>,
    /// Names this impact; null for a goal that cannot be cancelled now.
    #[schema(required = true)]
    pub digest: Option<String>,
}

/// A control command's result: the goal's control after it and the impact read after the commit.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
pub struct GoalControlOutcome {
    pub control: GoalControlView,
    pub impact: GoalImpactView,
}

struct Impact {
    view: GoalImpactView,
}

async fn read_impact(
    conn: &mut SqliteConnection,
    goal: GoalId,
    version: Option<u32>,
    latest: Option<&ControlRow>,
) -> Result<Impact, TaskError> {
    let tasks = store::goal_tasks(&mut *conn, goal).await?;
    let found = store::impact(&mut *conn, &tasks).await?;
    let own: BTreeSet<TaskId> = tasks.iter().copied().collect();
    let queued: Vec<QueuedImpactView> = agents::waiting_starts(&mut *conn)
        .await?
        .into_iter()
        .filter(|row| row.tasks.iter().any(|task| own.contains(task)))
        .map(|row| QueuedImpactView {
            role: row.role.as_str().to_owned(),
            area: row.area.map(|area| area.to_string()),
            tasks: row.tasks.iter().map(ToString::to_string).collect(),
            queued_by: row.queued_by,
        })
        .collect();
    let needed_by: BTreeSet<TaskId> = fold_store::tasks::edges_conn(&mut *conn)
        .await?
        .into_iter()
        .filter(|edge| own.contains(&edge.needs) && !own.contains(&edge.task))
        .map(|edge| edge.task)
        .collect();
    let tasks: Vec<String> = tasks.iter().map(ToString::to_string).collect();
    let proposals: Vec<String> = found.proposals.iter().map(ToString::to_string).collect();
    let claims: Vec<ClaimImpactView> = found
        .claims
        .iter()
        .map(|(task, holder)| ClaimImpactView {
            task: task.to_string(),
            holder: holder.to_string(),
        })
        .collect();
    let workspaces: Vec<WorkspaceImpactView> = found
        .workspaces
        .iter()
        .map(|(workspace, task)| WorkspaceImpactView {
            workspace: workspace.to_string(),
            task: task.to_string(),
        })
        .collect();
    let workers: Vec<String> = found.workers.iter().map(ToString::to_string).collect();
    let needed_by: Vec<String> = needed_by.iter().map(ToString::to_string).collect();
    // The digest names each list in this fixed order.
    let parts = vec![
        ("tasks", tasks.clone()),
        ("proposals", proposals.clone()),
        (
            "claims",
            claims
                .iter()
                .map(|claim| format!("{}@{}", claim.task, claim.holder))
                .collect(),
        ),
        (
            "queued_starts",
            queued
                .iter()
                .map(|start| format!("{}:{}", start.role, start.tasks.join(",")))
                .collect(),
        ),
        (
            "workspaces",
            workspaces
                .iter()
                .map(|space| space.workspace.clone())
                .collect(),
        ),
        ("workers", workers.clone()),
        ("needed_by", needed_by.clone()),
    ];
    let cancellable =
        version.is_some() && latest.is_none_or(|row| row.action != ControlAction::Cancel);
    let digest = match version {
        Some(version) if cancellable => Some(impact_digest(goal, version, &parts)),
        _ => None,
    };
    Ok(Impact {
        view: GoalImpactView {
            goal: goal.to_string(),
            version,
            control: GoalControlView::of(goal, latest),
            tasks,
            proposals,
            claims,
            queued_starts: queued,
            workspaces,
            workers,
            needed_by,
            digest,
        },
    })
}

/// The control facts of `goal`: its latest control, its active version and whether that version is achieved.
async fn facts(
    conn: &mut SqliteConnection,
    goal: GoalId,
) -> Result<(Option<ControlRow>, ControlFacts), TaskError> {
    if goals::latest_version(&mut *conn, goal).await?.is_none() {
        return Err(
            FoldError::new(codes::NOT_FOUND, format!("{goal} not found"))
                .with_hint("list the goals in this project and choose an existing goal")
                .into(),
        );
    }
    let latest = store::latest(&mut *conn, goal).await?;
    let active_version = goals::active_version(&mut *conn, goal).await?;
    let achieved = match active_version {
        Some(version) => evidence::outcome(&mut *conn, goal, version)
            .await?
            .is_some(),
        None => false,
    };
    Ok((
        latest.clone(),
        ControlFacts {
            control: Control::after(latest.map(|row| row.action)),
            active_version,
            achieved,
        },
    ))
}

/// What a person asks of a goal's control.
pub struct ControlCommand<'a> {
    pub action: ControlAction,
    pub request_key: &'a str,
    pub reason: &'a str,
    /// Required with a cancellation: the `digest` of the impact the person read.
    pub preview_digest: Option<&'a str>,
}

impl TaskService {
    /// The goal's control and what a cancellation would leave for a person; side-effect free.
    pub async fn goal_impact(&self, goal: GoalId) -> Result<GoalImpactView, TaskError> {
        let mut tx = self.store.read().begin().await.map_err(StoreError::from)?;
        let (latest, facts) = facts(&mut tx, goal).await?;
        let impact = read_impact(&mut tx, goal, facts.active_version, latest.as_ref()).await?;
        tx.commit().await.map_err(StoreError::from)?;
        Ok(impact.view)
    }

    /// Pauses, resumes or cancels `goal` as a person. A pause holds new starts, restarts and claims of the goal's work, stages main's delegated plans of it for a person, and stops the goal's task workers with their claims, files and sessions kept, so their places go to other work; a resume queues those workers to run again in their own sessions; a cancellation stops them, drops the goal's queued starts, releases its tasks to normal tasks and refuses every further plan, amendment and evidence link of the goal, and needs the `digest` of the impact the person read. None of them changes a task, proposal, claim or workspace record, and other goals run on. The record, its event, the queue changes and the main agent's notice go in one transaction; a retry with the same request key returns the recorded control.
    pub async fn control_goal(
        &self,
        actor: &Actor,
        goal: GoalId,
        command: ControlCommand<'_>,
    ) -> Result<GoalControlOutcome, TaskError> {
        check_request_key(command.request_key)?;
        let reason = command.reason.trim();
        check_reason(reason)?;
        match (command.action, command.preview_digest) {
            (ControlAction::Cancel, None) => {
                return Err(FoldError::new(
                    codes::INVALID_REQUEST,
                    "a cancellation needs the digest of the impact you read",
                )
                .with_details([("field", json!("preview_digest"))])
                .with_hint("read the cancel preview of the goal and pass its digest")
                .into());
            }
            (ControlAction::Pause | ControlAction::Resume, Some(_)) => {
                return Err(FoldError::new(
                    codes::INVALID_REQUEST,
                    "only a cancellation takes a preview digest",
                )
                .with_details([("field", json!("preview_digest"))])
                .with_hint("leave preview_digest out")
                .into());
            }
            _ => {}
        }
        let author = actor.event_actor();
        let mut events = EventBuffer::new();
        self.store
            .write(async |tx| {
                let now = self.clock.now();
                let starter = starter_of(tx, actor).await?;
                policy::can_control_goal(&starter).map_err(FoldError::from)?;
                if let Some(row) =
                    store::receipt(tx.conn(), author.as_str(), command.request_key).await?
                {
                    if row.goal == goal
                        && row.action == command.action
                        && row.reason == reason
                        && row.preview_digest.as_deref() == command.preview_digest
                    {
                        return Ok(());
                    }
                    return Err(conflict(row.goal, row.version)
                        .with_hint("this request key already names another goal control; use a new key for a different command")
                        .into());
                }
                super::super::evidence::require_unused_key(
                    tx.conn(),
                    author.as_str(),
                    command.request_key,
                )
                .await?;
                if let Some((id, version, _)) =
                    goals::receipt(tx.conn(), author.as_str(), command.request_key).await?
                {
                    return Err(conflict(id, version).into());
                }
                let (latest, facts) = facts(tx.conn(), goal).await?;
                let version = check_action(goal, command.action, facts)?;
                if let Some(digest) = command.preview_digest {
                    let impact =
                        read_impact(tx.conn(), goal, Some(version), latest.as_ref()).await?;
                    if impact.view.digest.as_deref() != Some(digest) {
                        return Err(FoldError::new(
                            codes::GOAL_VERSION_STALE,
                            format!("the impact of cancelling {goal} changed since it was read"),
                        )
                        .with_details([
                            ("goal", json!(goal)),
                            ("reason", json!("impact_changed")),
                        ])
                        .with_hint("read the cancel preview again and confirm the new impact")
                        .into());
                    }
                }
                let inserted = store::insert(
                    tx,
                    &NewControl {
                        goal,
                        action: command.action,
                        version,
                        actor: author.as_str(),
                        reason,
                        request_key: command.request_key,
                        preview_digest: command.preview_digest,
                        now,
                    },
                )
                .await?;
                let kind = match command.action {
                    ControlAction::Pause => types::GOAL_PAUSED,
                    ControlAction::Resume => types::GOAL_RESUMED,
                    ControlAction::Cancel => types::GOAL_CANCELLED,
                };
                let mut data = json!({"goal": goal, "version": version});
                let paused_at = match (command.action, &latest) {
                    (ControlAction::Resume, Some(paused)) => Some(paused.at),
                    _ => None,
                };
                if let Some(paused_at) = paused_at {
                    data["paused_at"] = json!(paused_at.as_millis());
                    renew_goal_claims(tx, &mut events, goal, now).await?;
                }
                let event = NewEvent::new(kind, author.clone())?.data(data)?;
                events.append(tx, &event, now).await?;
                if paused_at.is_some() {
                    queue_paused_workers(tx, &mut events, &author, goal, now).await?;
                }
                if command.action == ControlAction::Cancel {
                    store::move_stops_to_cancel(tx, goal, inserted.id).await?;
                    drop_goal_starts(tx, &mut events, goal, now).await?;
                }
                tell_main_text(tx, &mut events, main_text(goal, command.action), now).await?;
                Ok::<_, TaskError>(())
            })
            .await?;
        self.bus.publish(events);
        let mut tx = self.store.read().begin().await.map_err(StoreError::from)?;
        let (latest, facts) = facts(&mut tx, goal).await?;
        let impact = read_impact(&mut tx, goal, facts.active_version, latest.as_ref()).await?;
        tx.commit().await.map_err(StoreError::from)?;
        Ok(GoalControlOutcome {
            control: impact.view.control.clone(),
            impact: impact.view,
        })
    }
}

/// A paused goal's claims kept their leases through the pause, so the resume gives each a full lease from now, as the resume of a project pause does.
async fn renew_goal_claims(
    tx: &mut WriteTx,
    events: &mut EventBuffer,
    goal: GoalId,
    now: Timestamp,
) -> Result<(), TaskError> {
    let tasks = store::goal_tasks(tx.conn(), goal).await?;
    let holders = store::claim_holders(tx.conn(), &tasks).await?;
    let renewal = claims::renew(tx, &holders, now).await?;
    crate::services::tasks::append_renewed::<TaskError>(tx, events, &renewal, now).await
}

/// Puts each task worker that a pause of `goal` stopped, as its row records ([`store::stopped_by_pause`]), back in the start queue as a priority start of `by`, the person who resumed the goal, that resumes the worker's own session, in the order the workers last started, so they run again as places free and before the starts that came during the pause. The record, not the time of the stop, names the workers: a worker that stopped itself during the pause is not one of them, and one whose stop still ends its process is. A worker that a waiting start names already keeps that start.
async fn queue_paused_workers(
    tx: &mut WriteTx,
    events: &mut EventBuffer,
    by: &EventActor,
    goal: GoalId,
    now: Timestamp,
) -> Result<(), TaskError> {
    let tasks: BTreeSet<TaskId> = store::goal_tasks(tx.conn(), goal)
        .await?
        .into_iter()
        .collect();
    let marked = store::stopped_by_pause(tx.conn(), goal).await?;
    let waiting = agents::waiting_starts(tx.conn()).await?;
    let mut stopped: Vec<_> = agents::list_worker_processes(tx.conn())
        .await?
        .into_iter()
        .filter(|row| {
            marked.contains(&row.id)
                && !waiting
                    .iter()
                    .any(|start| start.name.as_deref() == Some(row.agent.as_str()))
        })
        .collect();
    stopped.sort_by_key(|row| (row.started_at, row.id));
    for row in stopped {
        let mut own: Vec<TaskId> = row
            .tasks
            .iter()
            .copied()
            .filter(|task| tasks.contains(task))
            .collect();
        if own.is_empty() {
            own.clone_from(&row.tasks);
        }
        agents::insert_queued_start(
            tx,
            &NewQueuedStart {
                role: Role::TaskWorker,
                area_id: row.area_id,
                name: Some(row.agent.as_str()),
                tasks: &own,
                proposals: &[],
                review_plan: None,
                model: None,
                instructions: None,
                priority: true,
                resumes_session: true,
                queued_by: by.as_str(),
                now,
            },
        )
        .await?;
        let event = NewEvent::new(types::WORKER_START_QUEUED, by.clone())?.data(json!({
            "role": Role::TaskWorker.as_str(),
            "area": row.area.as_ref().map(ToString::to_string),
            "name": row.agent.as_str(),
            "tasks": own.iter().map(ToString::to_string).collect::<Vec<_>>(),
            "proposals": [],
            "plan": null,
            "restart": true,
            "resumes_session": true,
            "priority": true,
            "goal": goal,
        }))?;
        events.append(tx, &event, now).await?;
    }
    Ok(())
}

/// Ends each waiting start of the tasks of the cancelled `goal`, as the cancel preview listed them, so the cancellation starts no work of the tasks it releases.
async fn drop_goal_starts(
    tx: &mut WriteTx,
    events: &mut EventBuffer,
    goal: GoalId,
    now: Timestamp,
) -> Result<(), TaskError> {
    let tasks: BTreeSet<TaskId> = store::goal_tasks(tx.conn(), goal)
        .await?
        .into_iter()
        .collect();
    for row in agents::waiting_starts(tx.conn()).await? {
        if row.tasks.iter().any(|task| tasks.contains(task)) {
            crate::services::agents::workers::drop_queued_start_in_tx(
                tx,
                events,
                &row,
                DropReason::Cancelled,
                Some(codes::GOAL_CANCELLED),
                now,
            )
            .await?;
        }
    }
    Ok(())
}

fn main_text(goal: GoalId, action: ControlAction) -> String {
    match action {
        ControlAction::Pause => format!(
            "A human paused #{goal}. fold starts, restarts and claims none of its work until a person resumes it, and a plan of it that the delegation covers waits for a person's decision in Plan reviews. Its task workers stopped with their claims and files kept, and their places went to other work. Plan and start the work of other goals. Read the reason with get_goal_progress."
        ),
        ControlAction::Resume => format!(
            "A human resumed #{goal}. The task workers its pause stopped wait in the start queue and run again in their own sessions as places free, and its queued starts are served. Read get_goal_progress for the next step."
        ),
        ControlAction::Cancel => format!(
            "A human cancelled #{goal}. Its task workers stopped, its queued starts dropped, and no plan, amendment or evidence of it is published; its history stays. Its remaining tasks are normal tasks again: ask a person whether to finish, archive or adopt them into another goal. get_goal_progress lists them and the open proposals."
        ),
    }
}

/// The tasks that a paused goal holds now.
pub(crate) async fn held_tasks(
    conn: &mut SqliteConnection,
) -> Result<BTreeMap<TaskId, Hold>, StoreError> {
    store::held(conn).await
}

/// The refusal of a new start, restart or claim of `tasks` when a paused goal holds one of them, with the step for `actor`; `None` when no goal holds them.
pub(crate) async fn hold_refusal(
    conn: &mut SqliteConnection,
    actor: &Actor,
    tasks: &[TaskId],
) -> Result<Option<FoldError>, StoreError> {
    if tasks.is_empty() {
        return Ok(None);
    }
    let held = store::held(&mut *conn).await?;
    let Some((task, hold)) = tasks
        .iter()
        .find_map(|task| held.get(task).map(|hold| (*task, *hold)))
    else {
        return Ok(None);
    };
    let starter = starter_in(&mut *conn, actor).await?;
    Ok(Some(
        fold_core::tasks::goal_control::held(hold.goal, hold.control, Some(task))
            .with_hint(policy::goal_hold_step(&starter, hold.goal, hold.control)),
    ))
}

/// Whether a person cancelled `goal`.
pub(crate) async fn cancelled(
    conn: &mut SqliteConnection,
    goal: GoalId,
) -> Result<bool, StoreError> {
    Ok(store::latest(conn, goal)
        .await?
        .is_some_and(|row| row.action == ControlAction::Cancel))
}

/// Refuses a write derived from `goal` once a person cancelled it: every new version, decision, plan, amendment or evidence link, before anything is staged or written. A pause refuses none of them: main's delegated changes go to a person instead (see [`fold_core::policy::plan_route`]).
pub(crate) async fn refuse_goal_write(
    conn: &mut SqliteConnection,
    starter: &policy::Starter,
    goal: GoalId,
) -> Result<(), TaskError> {
    if cancelled(conn, goal).await? {
        return Err(
            fold_core::tasks::goal_control::held(goal, Control::Cancelled, None)
                .with_hint(policy::goal_hold_step(starter, goal, Control::Cancelled))
                .into(),
        );
    }
    Ok(())
}

/// Where a goal stands in its life (see `GoalState` in fold-core):
/// - `draft`, `awaiting_approval`: the version is not approved yet; `superseded`: a newer approval replaced it.
/// - `active`: work runs, or main owes the next plan.
/// - `waiting`: no work runs and a milestone plan waits for a person's decision.
/// - `paused`: a person paused the goal; new starts of its work wait for the resume.
/// - `verifying`: every milestone's work is complete and its proof is outstanding.
/// - `achieved`; `follow_up`: failing proof came after the achievement, which stays, and a linked request or successor carries the fix.
/// - `cancelled`: a person cancelled the goal; its history stays.
#[derive(Serialize, ToSchema)]
#[schema(as = GoalLifecycleState)]
#[serde(rename_all = "snake_case")]
#[expect(dead_code, reason = "only the OpenAPI schema of GoalLifecycleState")]
pub(crate) enum StateSchema {
    Draft,
    AwaitingApproval,
    Superseded,
    Active,
    Waiting,
    Paused,
    Verifying,
    Achieved,
    FollowUp,
    Cancelled,
}

/// Who acts next: a `person`, `main`, the `workers` and leads of the goal's tasks, or `nobody`.
#[derive(Serialize, ToSchema)]
#[schema(as = GoalNextActor)]
#[serde(rename_all = "snake_case")]
#[expect(dead_code, reason = "only the OpenAPI schema of GoalNextActor")]
pub(crate) enum NextActorSchema {
    Person,
    Main,
    Workers,
    Nobody,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
pub struct GoalLifecycleView {
    #[schema(value_type = StateSchema)]
    pub state: String,
    /// UTC milliseconds since the goal is in `state`, from the stored record that put it there; null when no record gives the time.
    #[schema(required = true)]
    pub since: Option<i64>,
    #[schema(value_type = NextActorSchema)]
    pub next_actor: String,
    pub control: GoalControlView,
}

/// What the progress of one goal version knows that places it in its life.
pub(crate) struct ProgressFacts {
    pub stages: Vec<fold_core::tasks::evidence::Stage>,
    /// A required criterion that only a person proves is ready and unproven.
    pub person_verifies: bool,
    pub achieved_at: Option<Timestamp>,
    /// The first failing proof recorded after the achievement.
    pub follow_up_at: Option<Timestamp>,
}

pub(crate) async fn lifecycle_view(
    conn: &mut SqliteConnection,
    subject: &goals::GoalVersion,
    progress: ProgressFacts,
) -> Result<GoalLifecycleView, TaskError> {
    use fold_core::tasks::evidence::Stage;
    use fold_core::tasks::goal_control::{LifecycleFacts, lifecycle};
    use fold_core::tasks::goals::GoalDecision;
    let summary = &subject.summary;
    let goal = summary.goal;
    let review = &summary.review;
    let latest = store::latest(&mut *conn, goal).await?;
    let active = review.active_version == Some(summary.version);
    let approved = review.decision == Some(GoalDecision::Approve);
    let working = progress.stages.contains(&Stage::Working);
    let needs_plan = progress.stages.contains(&Stage::NeedsPlan);
    let cancelled = latest
        .as_ref()
        .is_some_and(|row| row.action == ControlAction::Cancel);
    let tasks = if active && (!working && !needs_plan || cancelled) {
        store::goal_tasks(&mut *conn, goal).await?
    } else {
        Vec::new()
    };
    let settled_at = if active && !working && !needs_plan {
        store::last_completion(&mut *conn, &tasks).await?
    } else {
        None
    };
    let open_work = if cancelled {
        let found = store::impact(&mut *conn, &tasks).await?;
        !found.proposals.is_empty() || !found.claims.is_empty()
    } else {
        false
    };
    let plan_waits_since = if active && !working {
        store::plan_waits_since(&mut *conn, goal).await?
    } else {
        None
    };
    let placed = lifecycle(&LifecycleFacts {
        control: latest.as_ref().map(|row| (row.action, row.at)),
        active,
        superseded: approved && !active,
        created_at: summary.created_at,
        submitted_at: review.submitted_at,
        returned: review.decision == Some(GoalDecision::Return),
        approved_at: if approved { review.decided_at } else { None },
        achieved_at: progress.achieved_at,
        follow_up_at: progress.follow_up_at,
        settled_at,
        person_verifies: progress.person_verifies,
        working,
        needs_plan,
        plan_waits_since,
        open_work,
    });
    Ok(GoalLifecycleView {
        state: placed.state.as_str().to_owned(),
        since: placed.since.map(Timestamp::as_millis),
        next_actor: placed.next.as_str().to_owned(),
        control: GoalControlView::of(goal, latest.as_ref()),
    })
}
