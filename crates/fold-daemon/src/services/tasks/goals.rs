use fold_core::events::types;
use fold_core::tasks::goals::{GoalDraft, check_request_key};
use fold_core::{Actor, FoldError, GoalId, MilestoneId, NewEvent, codes, policy};
use fold_store::tasks::goals::{self, GoalPage, GoalVersion, NewVersion};
use fold_store::{SqliteConnection, StoreError};
use serde_json::json;

use super::{TaskError, TaskService};
use crate::services::agents::starter_of;
use crate::services::events::EventBuffer;

impl TaskService {
    /// A draft is a snapshot, not an approval or a plan. The same author's retry returns the
    /// original snapshot even after another author has drafted a successor.
    pub async fn draft_goal(
        &self,
        actor: &Actor,
        goal: Option<GoalId>,
        expected_goal_version: u32,
        request_key: &str,
        draft: &GoalDraft,
    ) -> Result<GoalVersion, TaskError> {
        check_request_key(request_key)?;
        if goal.is_none() != (expected_goal_version == 0) {
            return Err(FoldError::new(codes::INVALID_REQUEST, "the goal and base version do not match")
                .with_hint("use version 0 without a goal for a new draft, or give the goal and its current version")
                .into());
        }
        let checked = draft.validate()?;
        let author = actor.event_actor();
        let now = self.clock.now();
        let mut events = EventBuffer::new();
        let saved = self.store.write(async |tx| {
            let starter = starter_of(tx, actor).await?;
            policy::can_draft_goal(&starter).map_err(FoldError::from)?;
            if let Some((id, version)) = goals::receipt(tx.conn(), author.as_str(), request_key).await? {
                if goal.is_none_or(|goal| goal == id) && expected_goal_version.checked_add(1) == Some(version) {
                    let saved = load(tx.conn(), id, Some(version)).await?;
                    if &saved.draft == draft {
                        return Ok(saved);
                    }
                }
                return Err(TaskError::from(FoldError::new(
                    codes::GOAL_REQUEST_CONFLICT,
                    format!("this request key already identifies {id} version {version}"),
                )
                .with_details([("goal", json!(id)), ("version", json!(version))])
                .with_hint("inspect the recorded version and use a new request key for a different draft")));
            }
            if let Some(id) = goal {
                let current = goals::latest_version(tx.conn(), id).await?.ok_or_else(|| missing(id))?;
                if current != expected_goal_version {
                    return Err(FoldError::new(codes::GOAL_VERSION_STALE, format!("{id} is at version {current}"))
                        .with_details([("goal", json!(id)), ("current_version", json!(current))])
                        .with_hint("read the latest goal, compare the changes and draft from that version")
                        .into());
                }
            }
            let version = expected_goal_version.checked_add(1).ok_or_else(|| {
                FoldError::new(codes::INVALID_REQUEST, "goal version limit reached")
                    .with_hint("start a new goal for the next outcome")
            })?;
            let saved = goals::insert(tx, NewVersion {
                goal, version, actor: author.as_str(), now, request_key, draft: checked,
            }).await?;
            let event = NewEvent::new(types::GOAL_DRAFTED, author)?
                .data(json!({"goal": saved.summary.goal, "version": version}))?;
            events.append(tx, &event, now).await?;
            Ok(saved)
        }).await?;
        self.bus.publish(events);
        Ok(saved)
    }

    pub async fn goal(&self, goal: GoalId, version: Option<u32>) -> Result<GoalVersion, TaskError> {
        if version == Some(0) {
            return Err(
                FoldError::new(codes::INVALID_REQUEST, "goal versions start at 1")
                    .with_hint("omit the version to read the latest draft")
                    .into(),
            );
        }
        let mut conn = self
            .store
            .read()
            .acquire()
            .await
            .map_err(StoreError::from)?;
        load(&mut conn, goal, version).await
    }

    pub async fn goals(
        &self,
        after: Option<GoalId>,
        limit: Option<u32>,
    ) -> Result<GoalPage, TaskError> {
        let limit = crate::services::page_limit(limit, 100)?.unwrap_or(25);
        let mut conn = self
            .store
            .read()
            .acquire()
            .await
            .map_err(StoreError::from)?;
        Ok(goals::list(&mut conn, after, limit).await?)
    }

    /// Return the last version that included the milestone, with its criteria and prerequisites.
    pub async fn milestone(&self, id: MilestoneId) -> Result<GoalVersion, TaskError> {
        let mut conn = self
            .store
            .read()
            .acquire()
            .await
            .map_err(StoreError::from)?;
        let (goal, version) = goals::milestone_goal(&mut conn, id).await?.ok_or_else(|| {
            FoldError::new(codes::NOT_FOUND, format!("milestone {id} not found"))
                .with_hint("open the goal and choose a milestone from its outline")
        })?;
        load(&mut conn, goal, Some(version)).await
    }
}

async fn load(
    conn: &mut SqliteConnection,
    goal: GoalId,
    version: Option<u32>,
) -> Result<GoalVersion, TaskError> {
    goals::get(conn, goal, version)
        .await?
        .ok_or_else(|| missing(goal).into())
}

fn missing(goal: GoalId) -> FoldError {
    FoldError::new(codes::NOT_FOUND, format!("no matching draft of {goal}"))
        .with_hint("list the goals in this project and choose an existing goal and version")
}
