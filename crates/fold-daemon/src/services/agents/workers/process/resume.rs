use std::collections::BTreeMap;
use std::fmt::Write as _;

use fold_core::events::types;
use fold_core::reviews::Verdict;
use fold_core::reviews::checks::{RunReason, RunState, Stage};
use fold_core::roles::{StartFacts, first_turn};
use fold_core::tasks::goal_control;
use fold_core::{
    AgentName, AreaName, Event, EventActor, FoldError, NewEvent, ProposalId, Role, TaskId,
    WorkerState, WorkspaceId, codes,
};
use fold_store::agents;
use fold_store::reviews::checks;
use fold_store::reviews::{self, CommentRow, ProposalState, ReviewRow};
use fold_store::tasks::goal_controls;
use fold_store::{StoreError, workspaces};
use serde_json::{Value, json};
use tokio::sync::watch;

use super::own_work::{ENDED, OwnWork, items_of};
use super::{Input, Supervisor, knowledge_on, lock, reviewer_batch, turn_area};
use crate::services::agents::claude::{ClaudeMessage, SystemMessage};
use crate::services::agents::workers::limits::{Turn, check_running};
use crate::services::agents::workers::{
    is_limit_refusal, is_paused_refusal, new_session, not_supervised, refuse_while_goal_holds,
    refuse_while_paused,
};
use crate::services::agents::{AgentError, Told};
use crate::services::events::EventBuffer;
use crate::services::messages::tell_lead_in_tx;
use crate::services::projects::load_config;

/// Why fold resumes a task worker: a review asked for changes, or its integration checks failed. A conflict at integration goes to the reviewer that approved the version, never to the author.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum Reason {
    Changes,
    Checks,
}

impl Reason {
    fn as_str(self) -> &'static str {
        match self {
            Reason::Changes => "changes",
            Reason::Checks => "checks",
        }
    }
}

/// One version of a proposal that needs its author again.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) struct ResumeItem {
    pub proposal: ProposalId,
    pub version: u32,
    pub reason: Reason,
}

/// What the first output of a launched process told about its session.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(in crate::services::agents::workers) enum SessionStart {
    /// The session runs its turn.
    Went,
    /// `--resume` found no conversation; the process has exited.
    Lost,
    /// The process ended before it told, such as a stop or a crash.
    Ended,
}

/// The receivers of one launched process, taken when it starts so a process that ends at once is still read.
#[derive(Debug, Clone)]
pub(in crate::services::agents::workers) struct StartWatch {
    pub(super) session: watch::Receiver<Option<bool>>,
    pub(super) exited: watch::Receiver<bool>,
}

impl StartWatch {
    /// Waits for the process's first word about its session. A lost session is reported only once the process has exited and its exit is recorded, so the row can start again.
    pub(in crate::services::agents::workers) async fn outcome(mut self) -> SessionStart {
        loop {
            let seen = *self.session.borrow_and_update();
            match seen {
                Some(true) => return SessionStart::Went,
                Some(false) => {
                    let _ = self.exited.wait_for(|done| *done).await;
                    return SessionStart::Lost;
                }
                None => {}
            }
            if *self.exited.borrow_and_update() {
                return match *self.session.borrow() {
                    Some(true) => SessionStart::Went,
                    Some(false) => SessionStart::Lost,
                    None => SessionStart::Ended,
                };
            }
            tokio::select! {
                _ = self.session.changed() => {}
                _ = self.exited.changed() => {}
            }
        }
    }
}

/// What a line says about the session of a process: Claude Code answers `--resume` of an unknown session with an error result of no turns and exits, while a session that goes on sends `system/init`, an assistant message or a result of its turn.
pub(super) fn session_signal(message: &ClaudeMessage, resumed: bool) -> Option<bool> {
    match message {
        ClaudeMessage::Result(result) => {
            Some(!(resumed && result.is_error && result.num_turns == 0))
        }
        ClaudeMessage::Assistant(_) | ClaudeMessage::System(SystemMessage::Init(_)) => Some(true),
        _ => None,
    }
}

/// The proposal versions an event sends back to their authors. A batch review appends one `review.submitted` per member before its `review.batch_submitted`; the batch event alone counts, so a task worker with several members is resumed once.
pub(super) fn resume_items(event: &Event) -> Vec<ResumeItem> {
    let kind = event.event_type;
    let version = |data: &Value| {
        data.get("version")
            .and_then(Value::as_u64)
            .and_then(|version| u32::try_from(version).ok())
    };
    let changes = Verdict::RequestChanges.as_str();
    if kind == types::REVIEW_SUBMITTED {
        let batched = event
            .data
            .get("batch")
            .is_some_and(|batch| !batch.is_null());
        let verdict = event.data.get("verdict").and_then(Value::as_str);
        if batched || verdict != Some(changes) {
            return Vec::new();
        }
        return event
            .proposal
            .zip(version(&event.data))
            .map(|(proposal, version)| ResumeItem {
                proposal,
                version,
                reason: Reason::Changes,
            })
            .into_iter()
            .collect();
    }
    if kind == types::REVIEW_BATCH_SUBMITTED {
        let Some(reviewed) = event.data.get("reviewed").and_then(Value::as_array) else {
            return Vec::new();
        };
        return reviewed
            .iter()
            .filter(|review| review.get("verdict").and_then(Value::as_str) == Some(changes))
            .filter_map(|review| {
                let proposal = review.get("proposal")?.as_str()?.parse().ok()?;
                Some(ResumeItem {
                    proposal,
                    version: version(review)?,
                    reason: Reason::Changes,
                })
            })
            .collect();
    }
    if kind == types::CHECKS_FINISHED {
        let data = &event.data;
        let failed_at_integration = data.get("stage").and_then(Value::as_str)
            == Some("integration")
            && data.get("state").and_then(Value::as_str) == Some("failed");
        // A lane member's failure after its lane moved goes to its reviewer, not its author.
        let lane_handoff = data.get("lane").and_then(Value::as_str).is_some();
        if !failed_at_integration || lane_handoff {
            return Vec::new();
        }
        return event
            .proposal
            .zip(version(data))
            .map(|(proposal, version)| ResumeItem {
                proposal,
                version,
                reason: Reason::Checks,
            })
            .into_iter()
            .collect();
    }
    Vec::new()
}

/// What the turn of a start tells of the worker's own owed work.
#[derive(Debug, Clone, Copy)]
enum Tells<'a> {
    /// The turn tells this work; the start adds the rest of the own work it marks served.
    Work(&'a OwnWork),
    /// The turn answers messages only, so a start that finds own work owed starts nothing.
    Answer,
}

/// How a start ended.
#[derive(Debug)]
pub(super) enum Resumed {
    /// The process was launched; see [`Supervisor::launch`] for the watch.
    Started(Option<StartWatch>),
    /// Own work was owed to the worker inside the start, so nothing started and the work stays owed.
    Owed,
}

impl Resumed {
    /// The watch of a launched process. Only a start with [`Tells::Answer`] gives [`Resumed::Owed`], so for the other starts `None` comes only from [`Supervisor::launch`].
    fn watch(self) -> Option<StartWatch> {
        match self {
            Self::Started(watch) => watch,
            Self::Owed => None,
        }
    }
}

/// One proposal version to hand back, with what the turn tells about it.
#[derive(Debug, Clone)]
pub(super) struct Found {
    item: ResumeItem,
    task: TaskId,
    workspace: Option<WorkspaceId>,
    section: Section,
}

impl Found {
    pub(super) fn item(&self) -> ResumeItem {
        self.item
    }
}

#[derive(Debug, Clone)]
enum Section {
    Changes {
        reviews: Vec<ReviewRow>,
        comments: Vec<CommentRow>,
    },
    /// What failed in the latest failed integration run of the version.
    Checks(Option<String>),
}

/// Who asks [`Supervisor::resume_as`] for a start.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(in crate::services::agents::workers) enum Asker {
    /// A person's own command.
    Person,
    /// An agent's own command, such as a lead's `resume_worker`.
    Agent,
    /// fold, for work it owes the worker.
    Fold,
}

impl Asker {
    /// The asker of `actor`'s own command.
    pub(in crate::services::agents::workers) fn of(actor: &fold_core::Actor) -> Self {
        if actor.is_human() {
            Self::Person
        } else {
            Self::Agent
        }
    }
}

/// What runs a start of [`Supervisor::resume_in`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Via {
    /// fold, for work it owes the worker.
    Fold,
    /// A person's or an agent's command.
    Command,
    /// The waiting start of this queue row id.
    Queued(i64),
}

impl Supervisor {
    /// Starts a stopped or failed worker again in the same agent and session with `--resume`, binds it to `bind` as well, and sends it `turn`, which tells `told` of the worker's own owed work. The start marks all of that work served, so the own work that `turn` does not tell, read inside the start, follows it in the same turn (see [`OwnWork`]). The worker counts against the limits again, and the resumes fold owes other workers of its role that became owed before its own, or all of them for a worker that fold owes nothing, take the free places first. A running worker is refused with `worker_exists`, and any start while the project's agents are paused with `project_paused`. A last process that fold let go of is waited for first.
    pub(super) async fn resume(
        &self,
        agent: &AgentName,
        turn: String,
        bind: &[TaskId],
        told: &OwnWork,
    ) -> Result<Option<StartWatch>, AgentError> {
        let queue = Turn::Owed {
            agent: Some(agent),
            tool: "resume_worker",
        };
        self.resume_in(agent, turn, bind, queue, Tells::Work(told), Via::Fold)
            .await
            .map(Resumed::watch)
    }

    /// [`Supervisor::resume`] for a caller whose turn tells none of the worker's own work: `tool` is the call a refusal names, and `asker` who asks: a person's own resume obeys only the limits, and a person's or an agent's command also starts a worker that a goal's pause or cancellation stopped.
    pub(in crate::services::agents::workers) async fn resume_as(
        &self,
        agent: &AgentName,
        turn: String,
        tool: &'static str,
        asker: Asker,
    ) -> Result<Option<StartWatch>, AgentError> {
        let queue = if asker == Asker::Person {
            Turn::Limits
        } else {
            Turn::Owed {
                agent: Some(agent),
                tool,
            }
        };
        self.resume_in(
            agent,
            turn,
            &[],
            queue,
            Tells::Work(&OwnWork::default()),
            if asker == Asker::Fold {
                Via::Fold
            } else {
                Via::Command
            },
        )
        .await
        .map(Resumed::watch)
    }

    /// Runs the waiting start `queued` that resumes the stopped worker `agent` in its own session with `turn`, as [`Supervisor::resume`] does: the owed resumes go first, and the start ends `started` in the resume's transaction. A worker whose session is gone starts again in a new one.
    pub(in crate::services::agents::workers) async fn resume_queued_start(
        &self,
        agent: &AgentName,
        turn: String,
        queued: i64,
    ) -> Result<(), AgentError> {
        let queue = Turn::Owed {
            agent: Some(agent),
            tool: "restart_worker",
        };
        let watch = self
            .resume_in(
                agent,
                turn,
                &[],
                queue,
                Tells::Work(&OwnWork::default()),
                Via::Queued(queued),
            )
            .await?
            .watch();
        if let Some(watch) = watch {
            tokio::spawn(self.clone().restart_lost(agent.clone(), watch, None));
        }
        Ok(())
    }

    /// Starts a stopped or failed worker for a turn that answers its messages. `beyond_limits` starts it with no worker limit, for the answer turn of a task worker that [`fold_core::roles::message_start`] lets start beyond the limits; it binds nothing, and the worker counts as running while it answers. When the start, inside its transaction, finds own work owed to the worker, it starts nothing and gives [`Resumed::Owed`], so the owed resume serves that work and the messages.
    pub(super) async fn resume_to_answer(
        &self,
        agent: &AgentName,
        turn: String,
        beyond_limits: bool,
    ) -> Result<Resumed, AgentError> {
        let queue = if beyond_limits {
            Turn::BeyondLimits
        } else {
            Turn::Owed {
                agent: Some(agent),
                tool: "resume_worker",
            }
        };
        self.resume_in(agent, turn, &[], queue, Tells::Answer, Via::Fold)
            .await
    }

    /// The steps of [`Supervisor::resume`], [`Supervisor::resume_as`], [`Supervisor::resume_queued_start`] and [`Supervisor::resume_to_answer`]: `queue` is the gate of the limits, and `via` what runs the start: a waiting start that the resume ends `started` in its transaction, a person's or an agent's command, or fold for work it owes the worker. Only a command starts a worker that a goal's cancellation stopped, and only its queued start or a command one that a goal's pause stopped (see [`goal_control::stopped_by_goal`]); fold's own starts leave such a worker's work owed for that start. The own work is read on the writer, before the start moves `started_at`, so work that commits after an earlier read is never marked served untold. After the launch, the work that committed between the start and the moment the process's stdin took notices is told too.
    async fn resume_in(
        &self,
        agent: &AgentName,
        turn: String,
        bind: &[TaskId],
        queue: Turn<'_>,
        tells: Tells<'_>,
        via: Via,
    ) -> Result<Resumed, AgentError> {
        let queued = match via {
            Via::Queued(queued) => Some(queued),
            Via::Fold | Via::Command => None,
        };
        let beyond_limits = matches!(queue, Turn::BeyondLimits);
        self.until_let_go_exited(agent, "resume_worker").await?;
        let config = load_config(&self.inner.paths).await?;
        let mut conn = self
            .inner
            .store
            .read()
            .acquire()
            .await
            .map_err(StoreError::from)?;
        let main = agents::find_worker_process(&mut conn, agent)
            .await?
            .is_some_and(|row| row.role == Role::Main);
        drop(conn);
        if main && let Some(refusal) = self.main_refusal(&config) {
            return Err(refusal);
        }
        let limits = config.workers.limits();
        let clock = &*self.inner.clock;
        let mut buffer = EventBuffer::new();
        let started = self
            .inner
            .store
            .write(async |tx| {
                let row = agents::find_worker_process(tx.conn(), agent)
                    .await?
                    .ok_or_else(|| not_supervised(agent))?;
                if row.state.is_running() {
                    return Err(FoldError::new(
                        codes::WORKER_EXISTS,
                        format!("worker {agent} is already running"),
                    )
                    .with_details([("agent", json!(agent.as_str()))])
                    .with_hint("call list_workers")
                    .into());
                }
                refuse_while_paused(tx).await?;
                refuse_while_goal_holds(tx.conn(), &fold_core::Actor::System, &row).await?;
                if via == Via::Fold
                    && let Some(stop) = goal_controls::goal_stop(tx.conn(), row.id).await?
                {
                    return Err(goal_control::stopped_by_goal(stop.goal, stop.action).into());
                }
                if row.role == Role::Main
                    && !matches!(queue, Turn::Limits)
                    && agents::worker_held(tx.conn(), row.id).await?
                {
                    return Err(FoldError::new(codes::WORKER_BUSY, "a human stopped main")
                        .with_hint("a human must start main again from Agents")
                        .into());
                }
                let owed = OwnWork::read(tx.conn(), &row, &ENDED).await?;
                let rest = match tells {
                    Tells::Answer if !owed.is_empty() => return Ok(None),
                    Tells::Answer => OwnWork::default(),
                    Tells::Work(told) => owed.without(told),
                };
                check_running(
                    tx.conn(),
                    limits,
                    row.role,
                    row.area_id.zip(row.area.as_ref()),
                    queue,
                )
                .await?;
                let now = crate::services::start_ordered_now(tx, clock).await?;
                if let Some(queued) = queued {
                    crate::services::agents::workers::queue::mark_started(tx, queued, row.id, now)
                        .await?;
                }
                agents::restart_worker_process(tx, row.id, now).await?;
                for task in bind {
                    agents::bind_task(tx, row.id, *task).await?;
                }
                // The turn tells the rest, so its tasks hold the worker as the caller's own do.
                for task in rest.tasks(tx).await? {
                    agents::bind_task(tx, row.id, task).await?;
                }
                let mut data = json!({
                    "agent": agent.as_str(),
                    "role": row.role.as_str(),
                    "area": row.area.as_ref().map(AreaName::as_str),
                    "resumed": true,
                });
                if queued.is_some() {
                    data["queued"] = json!(true);
                }
                let event = NewEvent::new(types::WORKER_STARTED, EventActor::fold())?.data(data)?;
                buffer.append(tx, &event, now).await?;
                let row = agents::find_worker_process(tx.conn(), agent)
                    .await?
                    .ok_or(StoreError::Corrupt("worker_processes"))?;
                Ok::<_, AgentError>(Some((row, rest)))
            })
            .await?;
        let Some((row, rest)) = started else {
            return Ok(Resumed::Owed);
        };
        self.inner.bus.publish(buffer);
        #[cfg(feature = "failpoints")]
        fail::fail_point!("worker_resume_committed");
        // The process that answered beyond the limits can end after this start, so its hold must not pass to this one.
        if !beyond_limits {
            self.inner.push.release_owed_work(agent);
        }
        self.keep_resumed_own_work(agent, rest.clone());
        // The row already runs, so a read that fails leaves the rest untold rather than the process unlaunched.
        let turn = match self.own_work_turn(agent, &rest).await {
            Ok(Some(more)) => format!("{turn}\n\n{more}"),
            Ok(None) => turn,
            Err(error) => {
                tracing::warn!(%agent, code = crate::services::agents::code_of(&error), "could not read the own work a start marks served");
                turn
            }
        };
        let watch = self.launch(&row, true, Some(turn)).await?;
        self.tell_owed_since_start(agent).await;
        Ok(Resumed::Started(watch))
    }

    /// Hands each proposal version back to the task worker that wrote it. A stale item (the proposal moved on, was closed or integrated) and an author that is not a supervised task worker are left alone: an interactive author and a running task worker get the push notice on their own.
    pub(super) async fn resume_authors(self, items: Vec<ResumeItem>) {
        let mut by_author: BTreeMap<AgentName, Vec<ResumeItem>> = BTreeMap::new();
        for item in items {
            match reviews::get_proposal(self.inner.store.read(), item.proposal).await {
                // A failed integration run that sent nothing back, such as a first setup failure, leaves the flag clear and owes its author nothing.
                Ok(Some(row))
                    if row.state == ProposalState::Open
                        && row.current_version == item.version
                        && (item.reason != Reason::Checks || row.checks_failed) =>
                {
                    by_author.entry(row.author.agent()).or_default().push(item);
                }
                Ok(_) => {}
                Err(error) => {
                    tracing::warn!(proposal = %item.proposal, code = error.log_code(), "could not read a proposal to resume its author");
                }
            }
        }
        for (agent, items) in by_author {
            if let Err(error) = self.resume_author(&agent, &items).await {
                tracing::warn!(%agent, code = crate::services::agents::code_of(&error), "could not resume the author of a proposal");
            }
        }
    }

    /// Resumes the authors of every requested change and failed integration check run that no start of theirs has served yet, such as one the worker limits refused.
    pub(super) async fn resume_pending(self) {
        let pending = match agents::pending_resumes(
            self.inner.store.read(),
            &[WorkerState::Stopped, WorkerState::Failed],
        )
        .await
        {
            Ok(pending) => pending,
            Err(error) => {
                tracing::warn!(
                    code = error.log_code(),
                    "could not read the pending resumes"
                );
                return;
            }
        };
        let items: Vec<ResumeItem> = pending.iter().flat_map(items_of).collect();
        if !items.is_empty() {
            self.resume_authors(items).await;
        }
    }

    /// Resumes each reviewer that has ended while it holds the review claim of a proposal whose newest version waits for it (see [`agents::reviews_owed_to_reviewers`]), in its own session with a turn that names the versions: a new version never waits for the claim's lease to run out, and the review lead never takes it over. `proposal` is the proposal whose new version an event announced; without it every owed review is served. A resume that a pause or the worker limits refuse leaves the review owed, and the resume of the pause or the next stopped worker serves it. A reviewer whose session is gone starts in a new one with the same turn.
    pub(super) async fn resume_owed_reviewers(self, proposal: Option<ProposalId>) {
        let owed = match agents::reviews_owed_to_reviewers(
            self.inner.store.read(),
            &ENDED,
            proposal,
        )
        .await
        {
            Ok(owed) => owed,
            Err(error) => {
                tracing::warn!(
                    code = error.log_code(),
                    "could not read the reviews owed to ended reviewers"
                );
                return;
            }
        };
        let mut by_reviewer: BTreeMap<AgentName, Vec<(ProposalId, u32)>> = BTreeMap::new();
        for review in owed {
            by_reviewer
                .entry(review.agent)
                .or_default()
                .push((review.proposal, review.version));
        }
        for (agent, versions) in by_reviewer {
            if let Err(error) = self.resume_reviewer(&agent, &versions, None).await {
                tracing::warn!(%agent, code = crate::services::agents::code_of(&error), "could not resume a reviewer for a new version");
            }
        }
    }

    /// Resumes the omp reviewer `agent`, which fold stopped after its verdict, for the review owed to it now, with `held`, the turns that reached its process while fold finished it (see [`Supervisor::spawn_stop`]), after the review's turn. A process of the reviewer that a start ran first, such as the owed review of the stop's own event, takes `held` as its next turn. Otherwise `held` is dropped, when no review is owed or the start is refused: the review stays owed, and a message its notices were about is served as any message to a stopped reviewer is.
    pub(super) async fn resume_owed_review_with(&self, agent: &AgentName, held: &str) {
        let owed = match agents::reviews_owed_to_reviewers(self.inner.store.read(), &ENDED, None)
            .await
        {
            Ok(owed) => owed,
            Err(error) => {
                tracing::warn!(%agent, code = error.log_code(), "could not read the reviews owed to a stopped reviewer");
                return;
            }
        };
        let versions: Vec<(ProposalId, u32)> = owed
            .into_iter()
            .filter(|review| review.agent == *agent)
            .map(|review| (review.proposal, review.version))
            .collect();
        if versions.is_empty() {
            if let Some(run) = lock(&self.inner.running).get(agent) {
                let _ = run.input.send(Input::Turn(held.to_owned()));
            }
            return;
        }
        if let Err(error) = self.resume_reviewer(agent, &versions, Some(held)).await {
            tracing::warn!(%agent, code = crate::services::agents::code_of(&error), "could not resume a reviewer for a new version");
        }
    }

    async fn resume_reviewer(
        &self,
        agent: &AgentName,
        versions: &[(ProposalId, u32)],
        held: Option<&str>,
    ) -> Result<(), AgentError> {
        if !self.start_ticket().await {
            return Ok(());
        }
        // The row and the claims are read under the lock, so a second event finds the reviewer running, and a version whose claim a new reviewer took over since the owed reviews were read is left to that reviewer.
        let resuming = self.inner.resuming.lock().await;
        let mut conn = self
            .inner
            .store
            .read()
            .acquire()
            .await
            .map_err(StoreError::from)?;
        let Some(worker) = agents::find_worker_process(&mut conn, agent).await? else {
            return Ok(());
        };
        if worker.state.is_running()
            && let Some(held) = held
            && let Some(run) = lock(&self.inner.running).get(agent)
        {
            let _ = run.input.send(Input::Turn(held.to_owned()));
        }
        if worker.role != Role::Reviewer
            || worker.state.is_running()
            || self.held_by_park(&worker).await?
        {
            return Ok(());
        }
        let mut current = Vec::with_capacity(versions.len());
        for (proposal, version) in versions {
            let holds = reviews::unreleased_review_claim(&mut *conn, *proposal)
                .await?
                .is_some_and(|claim| claim.worker.agent() == *agent);
            let open = reviews::get_proposal(&mut *conn, *proposal)
                .await?
                .is_some_and(|row| {
                    row.state == ProposalState::Open && row.current_version == *version
                });
            if holds && open {
                current.push((*proposal, *version));
            }
        }
        drop(conn);
        if current.is_empty() {
            return Ok(());
        }
        let versions = current.as_slice();
        let turn = match held {
            Some(held) => format!("{}\n\n{held}", reviewer_turn(versions)),
            None => reviewer_turn(versions),
        };
        let told = OwnWork {
            reviews: versions.to_vec(),
            ..OwnWork::default()
        };
        let watch = match self.resume(agent, turn.clone(), &[], &told).await {
            Ok(watch) => watch,
            // The row is left as it was, so the review stays owed and a later resume serves it.
            Err(error) if is_paused_refusal(&error) => return Ok(()),
            Err(AgentError::Fold(error)) if error.code() == codes::WORKER_LIMIT_REACHED => {
                return Ok(());
            }
            Err(AgentError::Fold(error)) if error.code() == codes::WORKER_EXISTS => {
                if let Some(run) = lock(&self.inner.running).get(agent) {
                    let _ = run.input.send(Input::Turn(turn));
                }
                return Ok(());
            }
            Err(error) => return Err(error),
        };
        drop(resuming);
        let outcome = match watch {
            Some(watch) => watch.outcome().await,
            None => SessionStart::Ended,
        };
        match outcome {
            SessionStart::Went => self.record_reviewer_resumed(agent, versions).await,
            SessionStart::Lost => {
                let resumed = self.reviewer_resumed_events(agent, versions, false).await?;
                self.clone()
                    .start_lost_with(agent.clone(), Some(turn), resumed)
                    .await;
                Ok(())
            }
            SessionStart::Ended => Ok(()),
        }
    }

    /// Resumes the stopped reviewer that holds the review claim of `proposal` when fold dropped its pending fix of `version` for a refusal, with the notice as its turn; the message from fold alone starts no worker. The holder got the notice, and need not be the reviewer that sent the fix; without a holder nobody is resumed. A running reviewer has the message already, and a reviewer that another agent parked waits for that agent's go, whose turn names the message. A drop for a new version needs none of this: the new version resumes the claim holder through its owed review.
    pub(super) async fn resume_for_dropped_fix(
        self,
        proposal: ProposalId,
        version: u32,
        reason: String,
    ) {
        if let Err(error) = self.resume_fix_reviewer(proposal, version, &reason).await {
            tracing::warn!(%proposal, code = crate::services::agents::code_of(&error), "could not resume a reviewer for its dropped review fix");
        }
    }

    async fn resume_fix_reviewer(
        &self,
        proposal: ProposalId,
        version: u32,
        reason: &str,
    ) -> Result<(), AgentError> {
        if !self.start_ticket().await {
            return Ok(());
        }
        // The claim is read under the lock, as for an owed review, so the resume serves the reviewer that holds it now.
        let resuming = self.inner.resuming.lock().await;
        let mut conn = self
            .inner
            .store
            .read()
            .acquire()
            .await
            .map_err(StoreError::from)?;
        let Some(holder) = reviews::unreleased_review_claim(&mut *conn, proposal).await? else {
            return Ok(());
        };
        let agent = holder.worker.agent();
        let Some(worker) = agents::find_worker_process(&mut conn, &agent).await? else {
            return Ok(());
        };
        drop(conn);
        if worker.role != Role::Reviewer
            || worker.state.is_running()
            || self.held_by_park(&worker).await?
        {
            return Ok(());
        }
        let turn = format!(
            "{} Call get_inbox.",
            crate::services::reviews::dropped_notice(proposal, version, reason)
        );
        match self
            .resume_as(&agent, turn.clone(), "submit_review_fix", Asker::Fold)
            .await
        {
            Ok(_) => {}
            Err(error) if is_paused_refusal(&error) => {}
            Err(AgentError::Fold(error)) if error.code() == codes::WORKER_LIMIT_REACHED => {}
            Err(AgentError::Fold(error)) if error.code() == codes::WORKER_EXISTS => {
                if let Some(run) = lock(&self.inner.running).get(&agent) {
                    let _ = run.input.send(Input::Turn(turn));
                }
            }
            Err(error) => return Err(error),
        }
        drop(resuming);
        Ok(())
    }

    /// `worker.resumed` of reason `new_version` for each version, once the resumed reviewer's session runs.
    async fn record_reviewer_resumed(
        &self,
        agent: &AgentName,
        versions: &[(ProposalId, u32)],
    ) -> Result<(), AgentError> {
        let resumed = self.reviewer_resumed_events(agent, versions, true).await?;
        let now = self.inner.clock.now();
        let mut buffer = EventBuffer::new();
        self.inner
            .store
            .write(async |tx| {
                for event in &resumed {
                    buffer.append(tx, event, now).await?;
                }
                Ok::<_, AgentError>(())
            })
            .await?;
        self.inner.bus.publish(buffer);
        Ok(())
    }

    /// One `worker.resumed` of reason `new_version` for each version; `resumed` is false for a reviewer whose session was gone, so it started in a new one.
    async fn reviewer_resumed_events(
        &self,
        agent: &AgentName,
        versions: &[(ProposalId, u32)],
        resumed: bool,
    ) -> Result<Vec<NewEvent>, AgentError> {
        let mut events = Vec::with_capacity(versions.len());
        for (proposal, version) in versions {
            let row = reviews::get_proposal(self.inner.store.read(), *proposal)
                .await?
                .ok_or(StoreError::Corrupt("proposals.number"))?;
            events.push(
                NewEvent::new(types::WORKER_RESUMED, EventActor::fold())?
                    .task(row.task)
                    .proposal(*proposal)
                    .data(json!({
                        "agent": agent.as_str(),
                        "proposal": proposal.to_string(),
                        "version": version,
                        "reason": "new_version",
                        "resumed": resumed,
                    }))?,
            );
        }
        Ok(events)
    }

    /// Tells each running task worker about the requested changes and failed integration checks recorded since its process started, from the stored reviews and integrations. The watcher calls it after it fell behind the bus, when the events that would have reached the task worker as notices may be lost.
    pub(super) async fn notify_running_authors(&self) {
        for (agent, found) in self.owed_to_running().await {
            if !self.tells_owed_work(&agent) {
                continue;
            }
            if let Some(run) = lock(&self.inner.running).get(&agent) {
                let _ = run.input.send(Input::Turn(notice_turn(&found)));
            }
        }
    }

    /// The requested changes and failed integration checks recorded since each working or idle task worker's process started, by task worker: the work its notices would have told it of.
    pub(super) async fn owed_to_running(&self) -> BTreeMap<AgentName, Vec<Found>> {
        let mut owed = BTreeMap::new();
        let pending = match agents::pending_resumes(
            self.inner.store.read(),
            &[WorkerState::Working, WorkerState::Idle],
        )
        .await
        {
            Ok(pending) => pending,
            Err(error) => {
                tracing::warn!(
                    code = error.log_code(),
                    "could not read the changes owed to running task workers"
                );
                return owed;
            }
        };
        let mut by_author: BTreeMap<AgentName, Vec<ResumeItem>> = BTreeMap::new();
        for owed in &pending {
            by_author
                .entry(owed.agent.clone())
                .or_default()
                .extend(items_of(owed));
        }
        for (agent, items) in by_author {
            let mut found = Vec::with_capacity(items.len());
            for item in items {
                match self.load(item).await {
                    Ok(one) => found.push(one),
                    Err(error) => {
                        tracing::warn!(%agent, code = crate::services::agents::code_of(&error), "could not read the work owed by a running task worker");
                    }
                }
            }
            if !found.is_empty() {
                owed.insert(agent, found);
            }
        }
        owed
    }

    /// The requested changes and failed integration checks that a task worker, caught by a pause before its process read its first turn, still owes on the open proposals of its bound tasks. Only a new version clears them, so the proposals' state says what the unread turn held, whatever the row's `started_at`.
    pub(super) async fn owed_to_unstarted(
        &self,
        row: &agents::WorkerProcessRow,
    ) -> Result<Vec<Found>, AgentError> {
        let mut found = Vec::new();
        if row.role != Role::TaskWorker {
            return Ok(found);
        }
        let read = self.inner.store.read();
        for task in &row.tasks {
            let Some(id) = reviews::open_for_task(read, *task).await? else {
                continue;
            };
            let Some(proposal) = reviews::get_proposal(read, id).await? else {
                continue;
            };
            if proposal.author.agent() != row.agent {
                continue;
            }
            for (reason, due) in [
                (Reason::Changes, proposal.changes_requested),
                (Reason::Checks, proposal.checks_failed),
            ] {
                if due {
                    found.push(
                        self.load(ResumeItem {
                            proposal: id,
                            version: proposal.current_version,
                            reason,
                        })
                        .await?,
                    );
                }
            }
        }
        Ok(found)
    }

    async fn resume_author(
        &self,
        agent: &AgentName,
        items: &[ResumeItem],
    ) -> Result<(), AgentError> {
        if !self.start_ticket().await {
            return Ok(());
        }
        // The row is read under the lock, so a second event finds the task worker running and leaves it to its stdin notices.
        let resuming = self.inner.resuming.lock().await;
        let mut conn = self
            .inner
            .store
            .read()
            .acquire()
            .await
            .map_err(StoreError::from)?;
        let worker = agents::find_worker_process(&mut conn, agent).await?;
        drop(conn);
        let Some(worker) = worker else {
            return Ok(());
        };
        if worker.role != Role::TaskWorker
            || worker.state.is_running()
            || self.held_by_park(&worker).await?
        {
            return Ok(());
        }
        let mut found = Vec::with_capacity(items.len());
        for item in items {
            found.push(self.load(*item).await?);
        }
        let tasks: Vec<TaskId> = found.iter().map(|found| found.task).collect();
        let turn = resume_turn(&found);
        let told = OwnWork {
            items: items.to_vec(),
            ..OwnWork::default()
        };
        let watch = match self.resume(agent, turn.clone(), &tasks, &told).await {
            Ok(watch) => watch,
            // The task worker's row is left as it was, so the work stays owed and the resume of the pause or the next free place serves it.
            Err(error) if is_paused_refusal(&error) || is_limit_refusal(&error) => return Ok(()),
            // A start outside this path, such as `resume_worker`, came first; the task worker takes this turn as its next one, unless it answers beyond the limits.
            Err(AgentError::Fold(error)) if error.code() == codes::WORKER_EXISTS => {
                if self.tells_owed_work(agent)
                    && let Some(run) = lock(&self.inner.running).get(agent)
                {
                    let _ = run.input.send(Input::Turn(turn));
                }
                return Ok(());
            }
            Err(error) => return Err(error),
        };
        drop(resuming);
        let outcome = match watch {
            Some(watch) => watch.outcome().await,
            None => SessionStart::Ended,
        };
        match outcome {
            SessionStart::Went => self.record_resumed(agent, &found).await,
            SessionStart::Lost => {
                let instructions = fresh_instructions(&found_turn_parts(&found));
                let resumed = found
                    .iter()
                    .map(|found| resumed_event(agent, found, false))
                    .collect::<Result<Vec<_>, _>>()?;
                match self
                    .start_fresh(agent, &resumed, FreshTurn::Written(&instructions))
                    .await
                {
                    Err(error) if is_limit_refusal(&error) => {
                        self.tell_lead_of_refused_start(agent).await;
                        Ok(())
                    }
                    started => started,
                }
            }
            SessionStart::Ended => Ok(()),
        }
    }

    /// A worker that a daemon start or a later start resumed with `--resume`: when its session is gone, it starts again in a new one with its role's first turn, which for a lead holds its latest hand-off note. `instructions` are the starter's, for a start that resumed a stopped lead.
    pub(in crate::services::agents::workers) async fn restart_lost(
        self,
        agent: AgentName,
        watch: StartWatch,
        instructions: Option<String>,
    ) {
        if watch.outcome().await != SessionStart::Lost {
            return;
        }
        self.start_lost(agent, instructions).await;
    }

    /// Starts a worker whose session is gone in a new session; one that a pause refuses waits for the resume of the pause.
    pub(in crate::services::agents::workers) async fn start_lost(
        self,
        agent: AgentName,
        instructions: Option<String>,
    ) {
        self.start_lost_with(agent, instructions, Vec::new()).await;
    }

    /// [`Supervisor::start_lost`] that records `resumed`, the `worker.resumed` events of the work the new session takes, instead of one of reason `session_lost`. A start that a pause refuses records `session_lost` when the resume of the pause serves it.
    async fn start_lost_with(
        self,
        agent: AgentName,
        instructions: Option<String>,
        resumed: Vec<NewEvent>,
    ) {
        let fresh = self
            .start_fresh(&agent, &resumed, FreshTurn::Lost(instructions.as_deref()))
            .await;
        match fresh {
            Ok(()) => {}
            Err(error) if is_paused_refusal(&error) => {
                lock(&self.inner.held_lost).insert(agent, instructions);
            }
            Err(error) if is_limit_refusal(&error) => {
                tracing::warn!(%agent, code = crate::services::agents::code_of(&error), "could not start a worker whose session is gone");
                self.tell_lead_of_refused_start(&agent).await;
            }
            Err(error) => {
                tracing::warn!(%agent, code = crate::services::agents::code_of(&error), "could not start a worker whose session is gone");
            }
        }
    }

    /// A worker whose session is gone and whose new session the worker limits refuse leaves its work to nobody: the start before moved its start time, so no resume is owed any more. Its lead, the one a message to it goes on to, hears from fold what waits: a reviewer's versions without a verdict, a task worker's tasks. A lead is outside the limits, so it never gets here.
    async fn tell_lead_of_refused_start(&self, agent: &AgentName) {
        if let Err(error) = self.try_tell_lead_of_refused_start(agent).await {
            tracing::warn!(%agent, code = crate::services::agents::code_of(&error), "could not tell the lead of a worker that cannot start");
        }
    }

    async fn try_tell_lead_of_refused_start(&self, agent: &AgentName) -> Result<(), AgentError> {
        let read = self.inner.store.read();
        let mut conn = read.acquire().await.map_err(StoreError::from)?;
        let Some(row) = agents::find_worker_process(&mut conn, agent).await? else {
            return Ok(());
        };
        drop(conn);
        let (task, proposal, text) = match row.role {
            Role::Reviewer => {
                let mut waiting = Vec::new();
                for proposal in agents::unreviewed_claims_of_ended_reviewer(read, agent).await? {
                    if let Some(found) = reviews::get_proposal(read, proposal).await? {
                        waiting.push(found);
                    }
                }
                let Some(first) = waiting.first() else {
                    return Ok(());
                };
                let listed = waiting
                    .iter()
                    .map(|row| format!("{} v{}", row.id, row.current_version))
                    .collect::<Vec<_>>()
                    .join(", ");
                (
                    Some(first.task),
                    Some(first.id),
                    format!(
                        "@{agent} lost its session and the reviewer limit refuses it a new one now, so {listed} waits for a review. Give it to a reviewer with start_worker when a place is free; the start takes over the claim."
                    ),
                )
            }
            Role::TaskWorker => {
                let Some(first) = row.tasks.first() else {
                    return Ok(());
                };
                let listed = row
                    .tasks
                    .iter()
                    .map(ToString::to_string)
                    .collect::<Vec<_>>()
                    .join(", ");
                (
                    Some(*first),
                    None,
                    format!(
                        "@{agent} lost its session and the worker limits refuse it a new one now, so its work on {listed} waits. Start a task worker for it with start_worker when a place is free; the start takes over the claims."
                    ),
                )
            }
            Role::AreaLead | Role::ReviewLead | Role::Main => return Ok(()),
        };
        let now = self.inner.clock.now();
        let mut buffer = EventBuffer::new();
        self.inner
            .store
            .write(async |tx| {
                tell_lead_in_tx(tx, &mut buffer, &row, task, proposal, text, now)
                    .await
                    .map_err(AgentError::from)
            })
            .await?;
        self.inner.bus.publish(buffer);
        Ok(())
    }

    /// What the worker of `row`, whose session is gone, is told in its new session: that it is gone, then what [`Supervisor::fresh_instructions`] tells a new session of its role without what the rest of the turn tells (`told`), with the starter's instructions.
    async fn lost_instructions(
        &self,
        row: &agents::WorkerProcessRow,
        instructions: Option<&str>,
        told: &Told,
    ) -> Result<String, AgentError> {
        let reason = match row.role {
            Role::TaskWorker => RESTART_LOST,
            Role::Reviewer | Role::AreaLead | Role::ReviewLead | Role::Main => SESSION_LOST,
        };
        self.fresh_instructions(row, &row.session_id, reason, instructions, told)
            .await
    }

    pub(super) async fn load(&self, item: ResumeItem) -> Result<Found, AgentError> {
        let read = self.inner.store.read();
        let row = reviews::get_proposal(read, item.proposal)
            .await?
            .ok_or(StoreError::Corrupt("proposals.number"))?;
        let workspace = workspaces::live_task_workspace(read, row.task)
            .await?
            .map(|workspace| workspace.id);
        let section = match item.reason {
            Reason::Changes => Section::Changes {
                reviews: reviews::list_reviews(read, item.proposal)
                    .await?
                    .into_iter()
                    .filter(|review| {
                        review.version == item.version && review.verdict == Verdict::RequestChanges
                    })
                    .collect(),
                comments: reviews::list_comments(read, item.proposal, Some(item.version)).await?,
            },
            Reason::Checks => {
                let runs =
                    checks::runs_of_version(read, row.task, item.proposal, item.version).await?;
                let failed = runs
                    .into_iter()
                    .find(|run| run.stage == Stage::Integration && run.state == RunState::Failed);
                let text = match failed {
                    Some(run) => {
                        let names: Vec<String> = checks::list_results(read, run.id, false)
                            .await?
                            .into_iter()
                            .filter(|result| result.required && result.outcome.is_failure())
                            .map(|result| result.check.unwrap_or_else(|| "setup".to_owned()))
                            .collect();
                        let what = if names.is_empty() {
                            run.reason.map_or("failed", RunReason::as_str).to_owned()
                        } else {
                            format!("{} failed", names.join(", "))
                        };
                        Some(format!(
                            "The integration checks ({}) ran on its merge with main {}: {what}. Call get_check_run with {} for the logs.",
                            run.id, run.base, run.id
                        ))
                    }
                    None => None,
                };
                Section::Checks(text)
            }
        };
        Ok(Found {
            item,
            task: row.task,
            workspace,
            section,
        })
    }

    /// `worker.resumed` for each proposal version, once the resumed session runs.
    async fn record_resumed(&self, agent: &AgentName, found: &[Found]) -> Result<(), AgentError> {
        let now = self.inner.clock.now();
        let mut buffer = EventBuffer::new();
        self.inner
            .store
            .write(async |tx| {
                for found in found {
                    buffer
                        .append(tx, &resumed_event(agent, found, true)?, now)
                        .await?;
                }
                Ok::<_, AgentError>(())
            })
            .await?;
        self.inner.bus.publish(buffer);
        Ok(())
    }

    /// The worker's session is gone: the same row, so the same author, reviewer or lead, starts again with a new session, its binding and the text of `turn`, which names the work that `resumed`, its `worker.resumed` events, records. Without them it records one `worker.resumed` of reason `session_lost`. A row that did not end `failed` was stopped on purpose and stays stopped. The new session never read the turn of the lost one, so its first turn also tells the own work that the lost start added to that turn, and the own work that came since the lost start, read inside this start, which marks it served (see [`OwnWork`]).
    async fn start_fresh(
        &self,
        agent: &AgentName,
        resumed: &[NewEvent],
        turn: FreshTurn<'_>,
    ) -> Result<(), AgentError> {
        let config = load_config(&self.inner.paths).await?;
        let limits = config.workers.limits();
        let session = new_session()?;
        let clock = &*self.inner.clock;
        let mut buffer = EventBuffer::new();
        let row = self
            .inner
            .store
            .write(async |tx| {
                let now = crate::services::start_ordered_now(tx, clock).await?;
                let row = agents::find_worker_process(tx.conn(), agent)
                    .await?
                    .ok_or_else(|| not_supervised(agent))?;
                if row.state != WorkerState::Failed {
                    return Ok(None);
                }
                refuse_while_paused(tx).await?;
                refuse_while_goal_holds(tx.conn(), &fold_core::Actor::System, &row).await?;
                // The resume this session continues was served already, so only the limits apply.
                check_running(
                    tx.conn(),
                    limits,
                    row.role,
                    row.area_id.zip(row.area.as_ref()),
                    Turn::Limits,
                )
                .await?;
                let since = OwnWork::read(tx.conn(), &row, &ENDED).await?;
                agents::record_previous_session(tx, row.id, agents::SessionEnd::Lost, now)
                    .await?;
                agents::refresh_session(tx, row.id, &session, now).await?;
                for task in since.tasks(tx).await? {
                    agents::bind_task(tx, row.id, task).await?;
                }
                let event =
                    NewEvent::new(types::WORKER_STARTED, EventActor::fold())?.data(json!({
                        "agent": agent.as_str(),
                        "role": row.role.as_str(),
                        "area": row.area.as_ref().map(AreaName::as_str),
                        "resumed": false,
                    }))?;
                buffer.append(tx, &event, now).await?;
                for event in resumed {
                    buffer.append(tx, event, now).await?;
                }
                if resumed.is_empty() {
                    let event = NewEvent::new(types::WORKER_RESUMED, EventActor::fold())?.data(
                        json!({"agent": agent.as_str(), "reason": "session_lost", "resumed": false}),
                    )?;
                    buffer.append(tx, &event, now).await?;
                }
                let row = agents::find_worker_process(tx.conn(), agent).await?;
                Ok::<_, AgentError>(row.map(|row| (row, since)))
            })
            .await?;
        self.inner.bus.publish(buffer);
        let Some((row, since)) = row else {
            return Ok(());
        };
        let own = self.take_resumed_own_work(agent).join(since);
        // The row already runs, so a read that fails leaves the own work untold rather than the process unlaunched.
        let more = match self.own_work_turn(agent, &own).await {
            Ok(more) => more,
            Err(error) => {
                tracing::warn!(%agent, code = crate::services::agents::code_of(&error), "could not read the own work of a lost session");
                None
            }
        };
        let instructions = match turn {
            FreshTurn::Written(text) => text.to_owned(),
            FreshTurn::Lost(starter) => {
                let told = match &more {
                    Some(_) => own.told(),
                    None => Told::default(),
                };
                self.lost_instructions(&row, starter, &told).await?
            }
        };
        let instructions = match more {
            Some(more) => format!("{instructions}\n\n{more}"),
            None => instructions,
        };
        let (label, coordinator) = turn_area(&self.inner.store, &row).await?;
        let turn = first_turn(&StartFacts {
            role: row.role,
            name: agent,
            area: row.area.as_ref().zip(label.as_ref()),
            tasks: &row.tasks,
            proposals: &row.proposals,
            batch: reviewer_batch(&self.inner.store, &row).await?,
            coordinator: coordinator.as_ref(),
            knowledge: knowledge_on(&self.inner.store).await?,
            instructions: Some(&instructions),
        });
        self.launch(&row, false, Some(turn)).await?;
        self.tell_owed_since_start(agent).await;
        Ok(())
    }
}

/// What the first turn of a new session from [`Supervisor::start_fresh`] says before the own work it tells.
enum FreshTurn<'a> {
    /// A text its caller wrote.
    Written(&'a str),
    /// [`Supervisor::lost_instructions`] with the starter's instructions, built once the start knows the own work its turn tells.
    Lost(Option<&'a str>),
}

fn resumed_event(
    agent: &AgentName,
    found: &Found,
    resumed: bool,
) -> Result<NewEvent, fold_core::EventError> {
    let ResumeItem {
        proposal,
        version,
        reason,
    } = found.item;
    NewEvent::new(types::WORKER_RESUMED, EventActor::fold())?
        .task(found.task)
        .proposal(proposal)
        .data(json!({
            "agent": agent.as_str(),
            "proposal": proposal.to_string(),
            "version": version,
            "reason": reason.as_str(),
            "resumed": resumed,
        }))
}

fn found_turn_parts(found: &[Found]) -> String {
    found
        .iter()
        .map(section_text)
        .collect::<Vec<_>>()
        .join("\n\n")
}

/// The turn a resumed task worker gets: each proposal version it must change, then how it ends.
pub(super) fn resume_turn(found: &[Found]) -> String {
    format!(
        "fold resumed you because work you proposed needs you again.\n\n{}\n\n{STOP_LINE}",
        found_turn_parts(found)
    )
}

/// The turn a reviewer that fold resumed gets: each version to review, and that it still holds the claims.
pub(super) fn reviewer_turn(versions: &[(ProposalId, u32)]) -> String {
    let listed = versions
        .iter()
        .map(|(proposal, version)| format!("{proposal} v{version}"))
        .collect::<Vec<_>>()
        .join(", ");
    format!(
        "fold resumed you because a proposal you review has a new version: {listed}. You still hold the review claim. Read get_proposal first, and tell the review lead with send_message if a claim is gone. Check out the version with create_review_checkout and review it with submit_review; fold stops you again once each of your proposals has a verdict."
    )
}

/// The turn a running task worker gets for work it proposed that needs it again.
pub(super) fn notice_turn(found: &[Found]) -> String {
    format!(
        "Work you proposed needs you again.\n\n{}\n\n{STOP_LINE}",
        found_turn_parts(found)
    )
}

/// A new session has no memory of the work, so it is told which proposals it wrote and where.
fn fresh_instructions(parts: &str) -> String {
    format!(
        "Your earlier session is gone, so fold started you in a new one. You are the author of the proposal versions below. Keep working in the task workspace each one names and send each new version with update_proposal; do not open a new proposal.\n\n{parts}\n\n{STOP_LINE}"
    )
}

const STOP_LINE: &str = "fold stops you once each of these proposals has its new version.";

/// What a task worker whose session a daemon start could not resume is told first.
const RESTART_LOST: &str =
    "fold restarted and your earlier session is gone, so fold started you in a new one.";

/// What a reviewer or a lead whose session could not be resumed is told first.
const SESSION_LOST: &str = "Your earlier session is gone, so fold started you in a new one.";

fn section_text(found: &Found) -> String {
    let ResumeItem {
        proposal, version, ..
    } = found.item;
    let task = found.task;
    let place = match found.workspace {
        Some(workspace) => format!("Your task workspace is {workspace}; change files only there."),
        None => format!(
            "{task} has no active task workspace; call get_workspace before you change files."
        ),
    };
    match &found.section {
        Section::Changes { reviews, comments } => {
            let mut text = format!("{proposal} v{version} for {task}: changes requested. {place}");
            for review in reviews {
                let body = review.body.trim();
                if !body.is_empty() {
                    let _ = write!(text, "\nReview by {}: {body}", review.reviewer.as_str());
                }
            }
            for comment in comments {
                let location = match (&comment.path, comment.start_line, comment.end_line) {
                    (Some(path), Some(start), Some(end)) if start == end => {
                        format!("{path}:{start}")
                    }
                    (Some(path), Some(start), Some(end)) => format!("{path}:{start}-{end}"),
                    _ => "whole version".to_owned(),
                };
                let _ = write!(
                    text,
                    "\n- {location} ({}): {}",
                    comment.author.as_str(),
                    comment.body.trim()
                );
            }
            let next = version.saturating_add(1);
            let _ = write!(
                text,
                "\nMake the changes, record them, then call update_proposal for {proposal} to send v{next}. get_review_comments shows the comments again."
            );
            text
        }
        Section::Checks(message) => {
            let next = version.saturating_add(1);
            let detail = message.clone().unwrap_or_else(|| {
                "Call get_proposal to read its check runs, and get_check_run for the logs."
                    .to_owned()
            });
            format!(
                "{proposal} v{version} for {task}: its integration checks failed, so fold did not integrate it. {place}\n{detail}\nFix the work, run_checks if the project has proposal checks, then call update_proposal for {proposal} to send v{next}."
            )
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use fold_core::Timestamp;
    use fold_core::reviews::Side;

    fn event(kind: fold_core::events::EventType, proposal: Option<u32>, data: Value) -> Event {
        Event {
            seq: 1,
            event_type: kind,
            actor: EventActor::fold(),
            task: None,
            proposal: proposal.and_then(ProposalId::from_number),
            workspace: None,
            revision: None,
            data,
            created_at: Timestamp::from_millis(0).unwrap(),
        }
    }

    fn proposal(number: u32) -> ProposalId {
        ProposalId::from_number(number).unwrap()
    }

    #[test]
    fn requested_changes_resume_a_conflict_does_not_and_a_batch_counts_once() {
        let single = event(
            types::REVIEW_SUBMITTED,
            Some(3),
            json!({"verdict": "request_changes", "version": 2, "comments": 1}),
        );
        assert_eq!(
            resume_items(&single),
            [ResumeItem {
                proposal: proposal(3),
                version: 2,
                reason: Reason::Changes
            }]
        );
        let member = event(
            types::REVIEW_SUBMITTED,
            Some(3),
            json!({"verdict": "request_changes", "version": 2, "batch": "rb-1"}),
        );
        assert!(resume_items(&member).is_empty());
        let approve = event(
            types::REVIEW_SUBMITTED,
            Some(3),
            json!({"verdict": "approve", "version": 2}),
        );
        assert!(resume_items(&approve).is_empty());
        let batch = event(
            types::REVIEW_BATCH_SUBMITTED,
            None,
            json!({"batch": "rb-1", "reviewed": [
                {"proposal": "P-3", "version": 1, "verdict": "request_changes", "comments": 0},
                {"proposal": "P-4", "version": 2, "verdict": "approve", "comments": 0},
                {"proposal": "P-5", "version": 1, "verdict": "request_changes", "comments": 2},
                {"proposal": "bad", "version": 1, "verdict": "request_changes"}
            ], "left_out": []}),
        );
        assert_eq!(
            resume_items(&batch)
                .iter()
                .map(|item| (item.proposal, item.version))
                .collect::<Vec<_>>(),
            [(proposal(3), 1), (proposal(5), 1)]
        );
        assert!(resume_items(&event(types::REVIEW_BATCH_SUBMITTED, None, json!({}))).is_empty());
        let conflict = event(
            types::INTEGRATION_CONFLICTED,
            Some(7),
            json!({"version": 1, "files": 2}),
        );
        assert!(resume_items(&conflict).is_empty());
        assert!(resume_items(&event(types::PROPOSAL_OPENED, Some(7), json!({}))).is_empty());
    }

    #[test]
    fn only_a_resume_answered_by_an_empty_error_result_lost_its_session() {
        let lost = ClaudeMessage::parse(
            r#"{"type":"result","subtype":"error_during_execution","is_error":true,"num_turns":0,"session_id":"s"}"#,
        )
        .unwrap();
        assert_eq!(session_signal(&lost, true), Some(false));
        assert_eq!(session_signal(&lost, false), Some(true));
        let interrupted = ClaudeMessage::parse(
            r#"{"type":"result","subtype":"error_during_execution","is_error":true,"num_turns":1,"session_id":"s"}"#,
        )
        .unwrap();
        assert_eq!(session_signal(&interrupted, true), Some(true));
        let assistant = ClaudeMessage::parse(
            r#"{"type":"assistant","message":{"role":"assistant","content":[]},"session_id":"s"}"#,
        )
        .unwrap();
        assert_eq!(session_signal(&assistant, true), Some(true));
        let other =
            ClaudeMessage::parse(r#"{"type":"system","subtype":"hook_started","session_id":"s"}"#)
                .unwrap();
        assert_eq!(session_signal(&other, true), None);
    }

    #[test]
    fn a_turn_names_the_workspace_the_comments_and_the_next_step() {
        let at = Timestamp::from_millis(0).unwrap();
        let task = TaskId::from_number(1).unwrap();
        let reviewer = EventActor::parse("review").unwrap();
        let changes = Found {
            item: ResumeItem {
                proposal: proposal(3),
                version: 1,
                reason: Reason::Changes,
            },
            task,
            workspace: WorkspaceId::from_number(2),
            section: Section::Changes {
                reviews: vec![ReviewRow {
                    version: 1,
                    verdict: Verdict::RequestChanges,
                    reviewer: reviewer.clone(),
                    body: "Split the page.".to_owned(),
                    comments: 2,
                    created_at: at,
                    kept_from: None,
                    scope: None,
                }],
                comments: vec![
                    CommentRow {
                        id: fold_core::CommentId::from_number(1).unwrap(),
                        version: 1,
                        verdict: Verdict::RequestChanges,
                        author: reviewer.clone(),
                        path: Some("page.html".to_owned()),
                        side: Some(Side::New),
                        start_line: Some(1),
                        end_line: Some(2),
                        reply_to: None,
                        body: "Use a heading.".to_owned(),
                        created_at: at,
                        batch_comment: None,
                    },
                    CommentRow {
                        id: fold_core::CommentId::from_number(2).unwrap(),
                        version: 1,
                        verdict: Verdict::RequestChanges,
                        author: reviewer,
                        path: None,
                        side: None,
                        start_line: None,
                        end_line: None,
                        reply_to: None,
                        body: "Add a test.".to_owned(),
                        created_at: at,
                        batch_comment: None,
                    },
                ],
            },
        };
        let turn = resume_turn(std::slice::from_ref(&changes));
        assert!(turn.contains("P-3 v1 for T-1: changes requested"), "{turn}");
        assert!(turn.contains("Your task workspace is ws-2"), "{turn}");
        assert!(turn.contains("Review by review: Split the page."), "{turn}");
        assert!(
            turn.contains("- page.html:1-2 (review): Use a heading."),
            "{turn}"
        );
        assert!(
            turn.contains("- whole version (review): Add a test."),
            "{turn}"
        );
        assert!(
            turn.contains("update_proposal for P-3 to send v2"),
            "{turn}"
        );
        assert!(turn.ends_with(STOP_LINE), "{turn}");

        let fresh = fresh_instructions(&found_turn_parts(&[changes]));
        assert!(fresh.starts_with("Your earlier session is gone"), "{fresh}");
        assert!(fresh.contains("P-3 v1 for T-1"), "{fresh}");
        let checks = Found {
            item: ResumeItem {
                proposal: proposal(5),
                version: 1,
                reason: Reason::Checks,
            },
            task,
            workspace: None,
            section: Section::Checks(Some("The integration checks (cr-2) ran.".to_owned())),
        };
        let text = section_text(&checks);
        assert!(
            text.contains("P-5 v1 for T-1: its integration checks failed"),
            "{text}"
        );
        assert!(
            text.contains("The integration checks (cr-2) ran."),
            "{text}"
        );
        assert!(
            text.contains("update_proposal for P-5 to send v2"),
            "{text}"
        );
        let unknown = Found {
            section: Section::Checks(None),
            ..checks
        };
        assert!(section_text(&unknown).contains("get_check_run"));
    }

    #[test]
    fn failed_integration_checks_resume_and_other_check_ends_do_not() {
        let failed = event(
            types::CHECKS_FINISHED,
            Some(6),
            json!({"stage": "integration", "state": "failed", "version": 3}),
        );
        let items = resume_items(&failed);
        assert_eq!(items.len(), 1);
        assert_eq!(items[0].reason, Reason::Checks);
        assert_eq!((items[0].proposal, items[0].version), (proposal(6), 3));
        assert_eq!(Reason::Checks.as_str(), "checks");
        for data in [
            json!({"stage": "integration", "state": "passed", "version": 3}),
            json!({"stage": "proposal", "state": "failed", "version": null}),
            json!({"stage": "integration", "state": "failed", "version": 3, "lane": "m"}),
        ] {
            assert!(resume_items(&event(types::CHECKS_FINISHED, Some(6), data)).is_empty());
        }
    }
}
