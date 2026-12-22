use fold_core::config::Runtime;
use fold_core::roles::RUNTIME_HANDOFF_REQUEST;
use fold_core::{AgentName, WorkerState};
use fold_store::StoreError;
use fold_store::agents::moves::{self, RuntimeMove};
use fold_store::agents::{self, WorkerProcessRow};

use super::Supervisor;
use super::account::{MoveTo, moved};
use crate::services::agents::AgentError;
use crate::services::agents::workers::code_of;
use crate::services::projects::load_config;

/// Whether the move of `row` to `runtime` waits for a hand-off note: a lead or the supervised main that changes runtime cannot continue its session there, so its new session starts from the note. A change of model on the same runtime resumes the session.
pub(super) fn waits_for_note(row: &WorkerProcessRow, runtime: Runtime) -> bool {
    row.role.is_long_lived() && runtime != row.planned_runtime
}

impl Supervisor {
    /// Records a person's move of the running `row` to `runtime` and `model` for its next safe boundary, the row being the one the person confirmed: a worker moves once its turn ends and nothing waits in it, and a lead or the supervised main that changes runtime once the turn after fold asked it for its hand-off note ends. An idle lead or supervised main is asked at once.
    pub(in crate::services::agents::workers) async fn request_move(
        &self,
        row: &WorkerProcessRow,
        runtime: Runtime,
        model: Option<&str>,
    ) -> Result<(), AgentError> {
        let now = self.inner.clock.now();
        let recorded = self
            .inner
            .store
            .write(async |tx| {
                let Some(current) = agents::find_worker_process(tx.conn(), &row.agent).await?
                else {
                    return Ok::<_, AgentError>(false);
                };
                if current.id != row.id
                    || current.session_id != row.session_id
                    || !matches!(current.state, WorkerState::Idle | WorkerState::Working)
                    || agents::pause_state(tx.conn()).await?.is_paused()
                {
                    return Ok(false);
                }
                moves::request(tx, current.id, &current.session_id, runtime, model, now).await?;
                Ok(true)
            })
            .await?;
        if !recorded {
            return Err(moved());
        }
        if !waits_for_note(row, runtime) {
            // A turn that ended while the move was recorded leaves no later boundary to wait for.
            self.switch_soon(&row.agent);
        } else if row.state == WorkerState::Idle
            && let Some(pending) = self.pending_move(row).await?
        {
            self.advance_move(row, &pending).await?;
        }
        Ok(())
    }

    /// The move that waits for `row`'s next safe boundary in its current session. A move confirmed for an earlier session is forgotten.
    pub(super) async fn pending_move(
        &self,
        row: &WorkerProcessRow,
    ) -> Result<Option<RuntimeMove>, AgentError> {
        let mut conn = self
            .inner
            .store
            .read()
            .acquire()
            .await
            .map_err(StoreError::from)?;
        let found = moves::find(&mut *conn, row.id).await?;
        drop(conn);
        let Some(found) = found.filter(RuntimeMove::is_pending) else {
            return Ok(None);
        };
        if found.session_id == row.session_id {
            return Ok(Some(found));
        }
        self.forget_move(row, &found).await?;
        Ok(None)
    }

    /// Forgets `found`, the move of `row`, unless another write replaced it meanwhile.
    async fn forget_move(
        &self,
        row: &WorkerProcessRow,
        found: &RuntimeMove,
    ) -> Result<(), AgentError> {
        self.inner
            .store
            .write(async |tx| {
                if moves::find(tx.conn(), row.id).await?.as_ref() == Some(found) {
                    moves::forget(tx, row.id).await?;
                }
                Ok::<_, AgentError>(())
            })
            .await
    }

    /// Takes the pending move of a lead or the supervised main one step: once its session has a hand-off note, or the turn after fold asked for one has ended, the worker starts in a new session on the new runtime (see [`Supervisor::refresh`]); before the ask, fold asks. Returns whether the new session starts.
    pub(super) async fn advance_move(
        &self,
        row: &WorkerProcessRow,
        pending: &RuntimeMove,
    ) -> Result<bool, AgentError> {
        let noted = agents::session_handoff(self.inner.store.read(), &row.session_id)
            .await?
            .is_some();
        if noted || pending.asked_turns.is_some_and(|asked| row.turns > asked) {
            self.refresh_soon(&row.agent);
            return Ok(true);
        }
        if pending.asked_turns.is_none() && self.ask_for_move_note(row).await? {
            self.send_turn(&row.agent, RUNTIME_HANDOFF_REQUEST);
        }
        Ok(false)
    }

    /// Records the ask for the hand-off note of `row`'s pending move; returns whether this call asked.
    pub(super) async fn ask_for_move_note(
        &self,
        row: &WorkerProcessRow,
    ) -> Result<bool, AgentError> {
        Ok(self
            .inner
            .store
            .write(async |tx| moves::ask(tx, row.id, &row.session_id, row.turns).await)
            .await?)
    }

    /// Applies the pending move of a worker at the boundary after its turn: the process ends and the worker goes on in a new session of the new runtime (see [`Supervisor::switch_account`]). A worker that is not idle yet, or still holds a turn, a question or a permission, keeps the move for its next boundary. A move whose session ended, or whose role settings a person changed since, is forgotten, so the Agents screen offers the move again. Returns whether the worker has a pending move that this call took care of; a lead's or the supervised main's change of runtime waits for its note (see [`Supervisor::advance_move`]).
    pub(super) async fn apply_pending_move(&self, agent: &AgentName) -> Result<bool, AgentError> {
        let mut conn = self
            .inner
            .store
            .read()
            .acquire()
            .await
            .map_err(StoreError::from)?;
        let found = agents::find_worker_process(&mut conn, agent).await?;
        drop(conn);
        let Some(row) = found else {
            return Ok(false);
        };
        let Some(pending) = self.pending_move(&row).await? else {
            return Ok(false);
        };
        if waits_for_note(&row, pending.runtime) {
            return Ok(true);
        }
        let config = load_config(&self.inner.paths).await?;
        let settings = config.role(row.role);
        if settings.runtime != pending.runtime || settings.model != pending.model {
            self.forget_move(&row, &pending).await?;
            return Ok(false);
        }
        let target = MoveTo {
            session: pending.session_id.clone(),
            runtime: pending.runtime,
            model: pending.model.clone(),
        };
        // A boundary that is not safe yet keeps the move for the next one.
        if let Err(error) = self.switch_account(agent, None, Some(&target)).await {
            tracing::debug!(%agent, code = code_of(&error), "a worker's move waits for its next boundary");
        }
        Ok(true)
    }

    /// Applies the pending move of the starting `row` before its process starts: a new process is a safe boundary, so the start runs on the new runtime, in a new session when the runtime changes (see `Supervisor::account_rollover`). Returns the row with its new route, `None` when no move of its session waits or the row changed meanwhile.
    pub(super) async fn move_at_start(
        &self,
        row: &WorkerProcessRow,
    ) -> Result<Option<WorkerProcessRow>, AgentError> {
        if moves::find(self.inner.store.read(), row.id)
            .await?
            .is_none_or(|found| !found.is_pending() || found.session_id != row.session_id)
        {
            return Ok(None);
        }
        let now = self.inner.clock.now();
        self.inner
            .store
            .write(async |tx| {
                let Some(current) = agents::find_worker_process(tx.conn(), &row.agent).await?
                else {
                    return Ok::<_, AgentError>(None);
                };
                let Some(pending) = moves::find(tx.conn(), current.id)
                    .await?
                    .filter(|found| found.is_pending() && found.session_id == current.session_id)
                else {
                    return Ok(None);
                };
                if current.id != row.id
                    || current.session_id != row.session_id
                    || current.state != WorkerState::Starting
                {
                    return Ok(None);
                }
                moves::apply(
                    tx,
                    current.id,
                    pending.runtime,
                    pending.model.as_deref(),
                    now,
                )
                .await?;
                Ok(agents::find_worker_process(tx.conn(), &row.agent).await?)
            })
            .await
    }

    /// Forgets the applied move of `agent` once a turn on its new runtime has ended: the start on that runtime worked.
    pub(super) async fn settle_move(&self, agent: &AgentName) -> Result<(), AgentError> {
        let mut conn = self
            .inner
            .store
            .read()
            .acquire()
            .await
            .map_err(StoreError::from)?;
        let Some(row) = agents::find_worker_process(&mut conn, agent).await? else {
            return Ok(());
        };
        let found = moves::find(&mut *conn, row.id).await?;
        drop(conn);
        match found {
            Some(applied) if !applied.is_pending() && applied.runtime == row.planned_runtime => {
                self.forget_move(&row, &applied).await
            }
            _ => Ok(()),
        }
    }
}
