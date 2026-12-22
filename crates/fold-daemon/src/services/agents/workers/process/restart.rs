use std::collections::BTreeSet;
use std::sync::Arc;
use std::sync::atomic::Ordering;

use fold_core::dag::Dag;
use fold_core::readiness::{Candidate, ready_order, unblock_count};
use fold_core::requests::RequestState;
use fold_core::roles::{
    CLAUDE_PERMISSION_MODE, CatchUpFacts, FLD_MISSING, MainCatchUp, Role, StartFacts,
    catch_up_turn, first_turn, main_catch_up_turn, needs_restart,
};
use fold_core::{AgentName, AreaName, ProposalId, RequestId, WorkerName, WorkerState};
use fold_store::agents::{self, WorkerProcessRow};
use fold_store::reviews::{self, ProposalRow, ProposalState};
use fold_store::tasks::LabelRow;
use fold_store::tasks::requests;
use fold_store::{StoreError, tasks};

use super::own_work::OwnWork;
use super::{Supervisor, knowledge_on, lock, resume, reviewer_batch, turn_area};
use crate::services::agents::AgentError;
use crate::services::agents::workers::code_of;
use crate::services::messages::unread_needing_turn;
use crate::services::projects::load_config;

/// The turn a worker that was working gets after a daemon restart resumed its session.
pub const RESTART_TURN: &str = "fold restarted while you were working. Check your claims and your workspace, then continue your work.";

/// What follows [`RESTART_TURN`] while messages wait unread: a notice that the earlier process took into its stdin may never have reached the model, and its messages stay unread until a turn of the model read them.
pub const UNREAD_AFTER_RESTART: &str =
    "Messages you have not read wait in your inbox: read them with get_inbox.";

/// The turn of a worker that could not reach fold, which a daemon start resumed. Its claims stayed with it, but their leases ran on.
pub const MCP_RETRY_TURN: &str = "fold resumed you after your fold MCP server failed to start or connect, so your last turn may have run without the fold tools. You kept your claims, but a lease can have expired while you waited: check your claims before you continue. Check your inbox and your workspace, then continue your work.";

/// The first turn of a worker that a start resumes after Claude Code ran it outside auto mode.
pub const MODE_RETRY_TURN: &str = "fold resumed you after Claude Code started your last turn outside auto mode, so fold stopped that turn before its first call. You kept your claims, but a lease can have expired while you waited: check your claims before you continue. Check your inbox and your workspace, then continue your work.";

/// The first turn of a worker that a start resumes after a failure that [`needs_restart`] names.
fn retry_turn(row: &WorkerProcessRow) -> String {
    if row.failed_reason.as_deref() == Some(CLAUDE_PERMISSION_MODE) {
        MODE_RETRY_TURN
    } else {
        MCP_RETRY_TURN
    }
    .to_owned()
}

/// What comes before the own work that a start of a row tells when the row's earlier process may have had its notices.
pub const OWN_WORK_AGAIN: &str = "fold tells you this work again because your earlier process ended before fold knew whether it read the notices of the work. You may know some of it already: check the current state of each item before you act on it.";

/// The first turn of each worker that the resume of a pause runs again in its own session. Its claims kept their leases through the pause.
pub const PAUSE_TURN: &str = "fold resumed you after a pause of every agent of the project. Your claims kept their leases. Check your inbox, your claims and your workspace, then continue your work.";

impl Supervisor {
    /// Queues, after a daemon start, every worker that was working or idle when the daemon stopped, and every worker that could not reach fold, in the project's [`ResumeGroups`](super::ResumeGroups), which run them again a group at a time across every project, owed work and leads first; [`ResumeGroups::run_due`](super::ResumeGroups::run_due) runs each group: `--resume` of its session, with a turn that tells a working one to go on and a turn that tells the other one that its fold connection failed. A lead hears in the same turn of the work that waits for it, and an idle lead with nothing waiting stays without a process until work comes (see [`Supervisor::wake_dormant`]). A worker that was idle with its newest turn stopped at a spend limit or a full context stays without a process whatever waits for it, since its turn would stop again, until a person continues or restarts it. A worker whose fld binary was gone resumes only once the fld path names a file again. A start reads the rows once, so a worker that fails the same way again stays failed until the next start. A worker whose session is gone starts again in a new one, a lead with its latest hand-off note. A worker with an open question waits without a process until a human answers it, and then resumes with the answer as its first turn. A worker left `starting` ends `failed` and one left `stopping` ends `stopped`. A row that cannot be served is logged and the next row is served. Requested changes, failed integration checks, send-backs, reviews of new versions that the worker limits held back, the conflicts of approved versions whose reviewer has not taken them, the messages of stopped workers and the work of the supervised main are then served, each in the groups before the rows and within the worker limits when its group comes; the start returns once each of these sweeps has queued its first resume or ended, and the turns that wait for the network, a usage limit or a working login are run again when due. A start in a paused project does none of this: the resume of the pause runs the workers again, those that could not reach fold among them.
    pub async fn resume_after_restart(&self) -> Result<(), AgentError> {
        if self.is_paused().await? {
            self.inner.unreachable_owed.store(true, Ordering::SeqCst);
            return Ok(());
        }
        let mut conn = self
            .inner
            .store
            .read()
            .acquire()
            .await
            .map_err(StoreError::from)?;
        let rows = agents::list_worker_processes(&mut conn).await?;
        drop(conn);
        let fld = self.fld_present().await;
        let kept: BTreeSet<AgentName> = rows
            .iter()
            .filter(|row| !held_by_stop(row))
            .filter(|row| {
                matches!(row.state, WorkerState::Working | WorkerState::Idle)
                    || (row.state == WorkerState::Failed && reaches_fold_again(row, fld))
            })
            .map(|row| row.agent.clone())
            .collect();
        let kept = Arc::new(kept);
        for row in rows {
            if held_by_stop(&row) {
                self.keep_stopped(&row);
                continue;
            }
            if kept.contains(&row.agent) {
                self.queue_resume(&row, &kept, fld);
                continue;
            }
            if let Err(error) = self.restart_row(&row, fld, &kept).await {
                tracing::warn!(agent = %row.agent, code = code_of(&error), "could not serve a worker after the daemon start");
            }
        }
        self.start_sweeps(vec![
            Box::pin(self.clone().resume_pending()),
            Box::pin(self.clone().resume_owed_send_backs()),
            Box::pin(self.clone().resume_owed_gate_runs()),
            Box::pin(self.clone().resume_owed_reviewers(None)),
            Box::pin(self.clone().give_owed_conflicts()),
            Box::pin(self.clone().resume_owed_messages()),
            Box::pin(self.clone().resume_owed_ask_notices()),
            Box::pin(self.clone().catch_up_main()),
        ])
        .await;
        self.owed_turns_changed();
        Ok(())
    }

    /// What a daemon start does with one row; see [`Supervisor::resume_after_restart`]. `fld` tells whether the fld binary of the workers' MCP configuration is there, and `kept` names the workers the start runs again.
    pub(super) async fn restart_row(
        &self,
        row: &WorkerProcessRow,
        fld: bool,
        kept: &BTreeSet<AgentName>,
    ) -> Result<(), AgentError> {
        match row.state {
            // A lead that was idle runs again only for the work that waits for it; until then it stays without a process. A turn that waits for the network, a usage limit or a working login is owed work.
            // An idle row whose newest turn stopped at a spend limit or a full context stays without a process, since a turn would stop again; a person's continue or restart runs it.
            WorkerState::Idle if row.stop.is_some() => self.keep_stopped(row),
            WorkerState::Idle
                if matches!(row.role, Role::AreaLead | Role::ReviewLead) && row.wait.is_none() =>
            {
                match self.lead_owed_turn(row, kept).await {
                    Some(turn) => {
                        self.relaunch(row, Some(turn), None, &OwnWork::default())
                            .await?;
                    }
                    None => self.keep_dormant(&row.agent),
                }
            }
            WorkerState::Working | WorkerState::Idle => {
                let turn = if row.state == WorkerState::Working {
                    Some(self.restart_turn(row).await)
                } else {
                    self.recover_wait(row).await?
                };
                let turn = self.with_catch_up(row, turn, kept).await;
                self.relaunch(row, turn, None, &OwnWork::default()).await?;
            }
            WorkerState::Starting => self.fail(row.id, &row.agent, "daemon_restart").await?,
            WorkerState::Stopping => self.stopped_without_process(row, false).await?,
            WorkerState::Failed if reaches_fold_again(row, fld) => {
                let turn = self.with_catch_up(row, Some(retry_turn(row)), kept).await;
                self.relaunch(row, turn, None, &OwnWork::default()).await?;
            }
            WorkerState::Stopped | WorkerState::Failed => {}
        }
        Ok(())
    }

    /// [`RESTART_TURN`], followed by [`UNREAD_AFTER_RESTART`] when messages that need a turn of the worker wait unread. A read that fails leaves the pointer out: the inbox still holds the messages.
    async fn restart_turn(&self, row: &WorkerProcessRow) -> String {
        let unread = async {
            let mut conn = self
                .inner
                .store
                .read()
                .acquire()
                .await
                .map_err(StoreError::from)?;
            unread_needing_turn(&mut conn, row.agent_id).await
        };
        match unread.await {
            Ok(0) => RESTART_TURN.to_owned(),
            Ok(_) => format!("{RESTART_TURN} {UNREAD_AFTER_RESTART}"),
            Err(error) => {
                tracing::warn!(agent = %row.agent, code = error.log_code(), "could not read a restarted worker's unread messages");
                RESTART_TURN.to_owned()
            }
        }
    }

    /// Runs a worker whose row kept its state without a process again in its own session with `--resume`, after a daemon start or a pause; a task worker that a paused goal holds is stopped for the pause instead ([`Supervisor::stop_for_goal`]), and the resume of the goal queues it again; a worker whose session is gone starts again in a new one, which also gets `lost` after its own note. A worker with an open question waits without a process until a human answers it. `told` is the own work that `turn` tells; see [`Supervisor::relaunch_told`].
    pub(super) async fn relaunch(
        &self,
        row: &WorkerProcessRow,
        turn: Option<String>,
        lost: Option<String>,
        told: &OwnWork,
    ) -> Result<(), AgentError> {
        let hold = {
            let mut conn = self
                .inner
                .store
                .read()
                .acquire()
                .await
                .map_err(StoreError::from)?;
            super::goal_pause::goal_hold(&mut conn, row).await?
        };
        // A paused goal's worker gives up its place, also one that waits for an answer, as the pause's own stop does; the resume of the goal queues it again.
        if let Some((goal, control)) = hold {
            self.stop_for_goal(&row.agent, goal, control).await?;
            return Ok(());
        }
        if self.waits_for_answer(row).await? {
            return Ok(());
        }
        if row.role == Role::Main {
            let config = load_config(&self.inner.paths).await?;
            if self.main_refusal(&config).is_some() {
                return self.end_unallowed_main(row).await;
            }
        }
        self.relaunch_told(row, turn, lost, told).await
    }

    /// The start of [`Supervisor::relaunch`] and of the delivery of an answer: the row's own work since its `started_at` is read on the writer, in the row's own state, before the start moves `started_at`, and the work that `told` does not name follows `turn`, so nothing that committed before the start is marked served untold. The earlier process of the row lived for part of that time and fold keeps no record of which notices it read, so that work comes with [`OWN_WORK_AGAIN`]. A row that another start changed meanwhile is left to that start. After the launch, the work that committed before the process's stdin took notices is told too.
    pub(super) async fn relaunch_told(
        &self,
        row: &WorkerProcessRow,
        turn: Option<String>,
        lost: Option<String>,
        told: &OwnWork,
    ) -> Result<(), AgentError> {
        let clock = &*self.inner.clock;
        let started = self
            .inner
            .store
            .write(async |tx| {
                let Some(current) = agents::find_worker_process(tx.conn(), &row.agent).await?
                else {
                    return Ok::<_, AgentError>(None);
                };
                if current.id != row.id
                    || current.state != row.state
                    || super::goal_pause::goal_holds(tx.conn(), &current).await?
                {
                    return Ok(None);
                }
                let rest = OwnWork::read(tx.conn(), &current, std::slice::from_ref(&current.state))
                    .await?
                    .without(told);
                let now = crate::services::start_ordered_now(tx, clock).await?;
                agents::restart_worker_process(tx, current.id, now).await?;
                // The turn tells the rest, so its tasks hold the worker as the caller's own do.
                for task in rest.tasks(tx).await? {
                    agents::bind_task(tx, current.id, task).await?;
                }
                let current = agents::find_worker_process(tx.conn(), &row.agent)
                    .await?
                    .ok_or(StoreError::Corrupt("worker_processes"))?;
                Ok(Some((current, rest)))
            })
            .await?;
        let Some((current, rest)) = started else {
            return Ok(());
        };
        let agent = &current.agent;
        self.keep_resumed_own_work(agent, rest.clone());
        // The row already runs, so a read that fails leaves the rest untold rather than the process unlaunched.
        let more = match self.own_work_turn(agent, &rest).await {
            Ok(more) => more.map(|text| format!("{OWN_WORK_AGAIN}\n\n{text}")),
            Err(error) => {
                tracing::warn!(%agent, code = code_of(&error), "could not read the own work a start marks served");
                None
            }
        };
        let turn = match (turn, more) {
            (Some(turn), Some(more)) => Some(format!("{turn}\n\n{more}")),
            (turn, more) => turn.or(more),
        };
        let idle_main = current.role == Role::Main && turn.is_none();
        if let Some(watch) = self.launch(&current, true, turn).await? {
            tokio::spawn(self.clone().restart_lost(agent.clone(), watch, lost));
            if idle_main {
                tokio::spawn(self.clone().offer_main_message());
            }
        }
        self.tell_owed_since_start(agent).await;
        Ok(())
    }

    /// Leaves the idle `row`, whose newest turn stopped, without a process: Needs you shows its stop, a person's continue or restart runs it, and a lead among such rows holds the notices of its wakes for that step (see [`Supervisor::wake_dormant_for`]).
    fn keep_stopped(&self, row: &WorkerProcessRow) {
        if matches!(row.role, Role::AreaLead | Role::ReviewLead) {
            self.keep_dormant(&row.agent);
        }
    }

    pub(in crate::services::agents::workers) async fn is_paused(&self) -> Result<bool, StoreError> {
        Ok(agents::pause_state(self.inner.store.read())
            .await?
            .is_paused())
    }

    /// Ends a pause that began at `paused_at`: each worker that was working, idle or starting runs again in its own session with [`PAUSE_TURN`], except an idle one whose newest turn stopped at a spend limit or a full context, which stays without a process for a person's continue or restart, followed by the first turn a starting worker never read, the answer to a question a human answered during the pause, the own work that came since its process started, read inside its start (see [`Supervisor::relaunch_told`]), and the work that waits for a lead; a worker left `stopping` ends `stopped`. When the daemon started during the pause, each worker that could not reach fold runs again with [`MCP_RETRY_TURN`], as that start would have resumed it. The resumes, send-backs, reviews of new versions, conflicts whose reviewer has not taken them and fresh starts of lost sessions that the pause held back are then served. A row that cannot be served is logged and the next row is served.
    pub(in crate::services::agents::workers) async fn resume_after_pause(
        &self,
        paused_at: fold_core::Timestamp,
    ) -> Result<(), AgentError> {
        let mut conn = self
            .inner
            .store
            .read()
            .acquire()
            .await
            .map_err(StoreError::from)?;
        let rows = agents::list_worker_processes(&mut conn).await?;
        drop(conn);
        let unreachable = self.inner.unreachable_owed.swap(false, Ordering::SeqCst);
        let fld = unreachable && self.fld_present().await;
        let kept: BTreeSet<AgentName> = rows
            .iter()
            .filter(|row| !held_by_stop(row))
            .filter(|row| {
                matches!(
                    row.state,
                    WorkerState::Working | WorkerState::Idle | WorkerState::Starting
                ) || (row.state == WorkerState::Failed
                    && unreachable
                    && reaches_fold_again(row, fld))
            })
            .map(|row| row.agent.clone())
            .collect();
        for row in rows {
            if self.is_running(&row.agent) {
                continue;
            }
            let served = match row.state {
                WorkerState::Idle if row.stop.is_some() => {
                    self.keep_stopped(&row);
                    Ok(())
                }
                WorkerState::Working | WorkerState::Idle | WorkerState::Starting => {
                    match self.unpaused_turn(&row, paused_at, &kept).await {
                        Ok((parts, first, told)) => {
                            self.relaunch(&row, Some(parts.join("\n\n")), first, &told)
                                .await
                        }
                        Err(error) => Err(error),
                    }
                }
                WorkerState::Stopping => self.stopped_without_process(&row, false).await,
                WorkerState::Failed if unreachable && reaches_fold_again(&row, fld) => {
                    let turn = self
                        .with_catch_up(&row, Some(retry_turn(&row)), &kept)
                        .await;
                    self.relaunch(&row, turn, None, &OwnWork::default()).await
                }
                WorkerState::Stopped | WorkerState::Failed => Ok(()),
            };
            if let Err(error) = served {
                tracing::warn!(agent = %row.agent, code = code_of(&error), "could not resume a worker after a pause");
            }
        }
        let lost: Vec<(AgentName, Option<String>)> = lock(&self.inner.held_lost).drain().collect();
        for (agent, instructions) in lost {
            tokio::spawn(self.clone().start_lost(agent, instructions));
        }
        tokio::spawn(self.clone().resume_pending());
        tokio::spawn(self.clone().resume_owed_send_backs());
        tokio::spawn(self.clone().resume_owed_gate_runs());
        tokio::spawn(self.clone().resume_owed_reviewers(None));
        tokio::spawn(self.clone().give_owed_conflicts());
        tokio::spawn(self.clone().resume_owed_messages());
        tokio::spawn(self.clone().resume_owed_ask_notices());
        tokio::spawn(self.clone().catch_up_main());
        self.owed_turns_changed();
        Ok(())
    }

    /// The parts of the turn that ends a pause for `row`: [`PAUSE_TURN`], then the first turn of a `starting` worker, whose process never read it, the answer to its question that a human gave during the pause, which the worker's repeat of the call then takes, the work a `starting` worker owes, and the work that waits for a lead, where `kept` names the workers the resume runs again. A `starting` worker owes what its bound proposals and reports still ask for, because the turn that told of it went unread; the own work since the row's start follows in the start itself, less the work these parts tell, which comes back as the last item. The first turn also comes back on its own, for a worker whose session turns out to be gone.
    async fn unpaused_turn(
        &self,
        row: &WorkerProcessRow,
        paused_at: fold_core::Timestamp,
        kept: &BTreeSet<AgentName>,
    ) -> Result<(Vec<String>, Option<String>, OwnWork), AgentError> {
        let mut parts = vec![PAUSE_TURN.to_owned()];
        let first = if row.state == WorkerState::Starting {
            Some(self.rebuilt_first_turn(row).await?)
        } else {
            None
        };
        if let Some(first) = &first {
            parts.push(first.clone());
        }
        if let Some(question) = self.answered_during_pause(row, paused_at).await?
            && let Some(answer) = self.answer_turn(&question).await?
        {
            self.replay(&question);
            parts.push(answer);
        }
        let mut told = OwnWork::default();
        if row.state == WorkerState::Starting {
            let owed = self.owed_to_unstarted(row).await?;
            if !owed.is_empty() {
                told.items = owed.iter().map(resume::Found::item).collect();
                parts.push(resume::notice_turn(&owed));
            }
            if let Some((text, tasks)) = self.send_backs_of_unstarted(row).await? {
                told.send_backs = tasks;
                parts.push(text);
            }
        }
        parts.extend(self.catch_up(row, kept).await);
        Ok((parts, first, told))
    }

    /// `turn` with the work that waits for a lead joined to it. A lead whose process starts again in its own session may have missed the notices of that work, because fold stores none and one sent while the lead had no process is lost. Joining it to the turn the start sends anyway gives the lead one turn, never two, and a lead with nothing waiting and no turn stays idle.
    pub(super) async fn with_catch_up(
        &self,
        row: &WorkerProcessRow,
        turn: Option<String>,
        kept: &BTreeSet<AgentName>,
    ) -> Option<String> {
        let parts: Vec<String> = turn
            .into_iter()
            .chain(self.catch_up(row, kept).await)
            .collect();
        (!parts.is_empty()).then(|| parts.join("\n\n"))
    }

    /// The work that waits for a lead, see [`catch_up_turn`]. A claim hides its task or proposal while its worker runs or is among `kept`, the workers the same start runs again; a review claim also hides its proposal while fold owes its reviewer that has ended a resume for the newest version (see [`agents::reviews_owed_to_reviewers`]). A read that fails is logged and names nothing, so the lead still runs.
    pub(super) async fn catch_up(
        &self,
        row: &WorkerProcessRow,
        kept: &BTreeSet<AgentName>,
    ) -> Option<String> {
        match self.waiting_for(row, kept).await {
            Ok(text) => text,
            Err(error) => {
                tracing::warn!(agent = %row.agent, code = code_of(&error), "could not read the work that waits for a lead");
                None
            }
        }
    }

    async fn waiting_for(
        &self,
        row: &WorkerProcessRow,
        kept: &BTreeSet<AgentName>,
    ) -> Result<Option<String>, AgentError> {
        let holds = |worker: &WorkerName| {
            let agent = worker.agent();
            kept.contains(&agent) || self.is_running(&agent)
        };
        let read = self.inner.store.read();
        let (tasks, proposals, plans) = match row.role {
            Role::AreaLead => {
                let Some(area) = &row.area else {
                    return Ok(None);
                };
                let Some(area) = agents::find_area(read, area).await? else {
                    return Ok(None);
                };
                (
                    ready_in_area(read, &area.label, &holds).await?,
                    Vec::new(),
                    Vec::new(),
                )
            }
            Role::Main => return self.main_waiting(Some(row.agent_id), kept).await,
            Role::ReviewLead => {
                let open = reviews::list_proposals(read, Some(ProposalState::Open), None).await?;
                let owed: BTreeSet<ProposalId> =
                    agents::reviews_owed_to_reviewers(read, &super::own_work::ENDED, None)
                        .await?
                        .into_iter()
                        .map(|review| review.proposal)
                        .collect();
                let planned = reviews::plans::list_plans(read, true).await?;
                let mut proposals = Vec::new();
                for proposal in open {
                    // A proposal in a plan waits for the plan's start, which the plan's line names.
                    if reviews::plans::live_plan_of_proposal(read, proposal.id)
                        .await?
                        .is_some()
                    {
                        continue;
                    }
                    let waits = waits_for_review(&proposal)
                        && proposal
                            .review_claim
                            .as_ref()
                            .is_none_or(|holder| !holds(holder) && !owed.contains(&proposal.id));
                    // A human or the main agent decides a proposal of a task of Main, never the review lead.
                    if waits
                        && !tasks::labels_for(read, proposal.task)
                            .await?
                            .iter()
                            .any(|label| label.name.is_main())
                    {
                        proposals.push(proposal.id);
                    }
                }
                let plans = planned.into_iter().map(|plan| plan.id).collect();
                (Vec::new(), proposals, plans)
            }
            Role::TaskWorker | Role::Reviewer => return Ok(None),
        };
        Ok(catch_up_turn(&CatchUpFacts {
            role: row.role,
            area: row.area.as_ref(),
            tasks: &tasks,
            proposals: &proposals,
            plans: &plans,
        }))
    }

    /// The work that waits for the supervised main, see [`main_catch_up_turn`]: the ready tasks of main whose claim no running worker or one among `kept` holds, the open requests that nobody drafts, and with `unread`, the row id of its agent, how many messages to it are unread. A start for the messages it owes leaves `unread` out, because its turn names them, and so does its first start, before which nothing could reach it.
    pub(super) async fn main_waiting(
        &self,
        unread: Option<i64>,
        kept: &BTreeSet<AgentName>,
    ) -> Result<Option<String>, AgentError> {
        let holds = |worker: &WorkerName| {
            let agent = worker.agent();
            kept.contains(&agent) || self.is_running(&agent)
        };
        let read = self.inner.store.read();
        let Some(area) = agents::find_area(read, &AreaName::main()).await? else {
            return Ok(None);
        };
        let tasks = ready_in_area(read, &area.label, &holds).await?;
        let filter = requests::RequestFilter {
            state: Some(RequestState::Open),
            ..requests::RequestFilter::default()
        };
        let mut conn = read.acquire().await.map_err(StoreError::from)?;
        let mut waiting: Vec<RequestId> = requests::list(&mut conn, &filter)
            .await?
            .into_iter()
            .filter(|request| request.drafter.is_none())
            .map(|request| request.id)
            .collect();
        waiting.reverse();
        let unread = match unread {
            Some(agent_id) => unread_needing_turn(&mut conn, agent_id).await?,
            None => 0,
        };
        Ok(main_catch_up_turn(&MainCatchUp {
            tasks: &tasks,
            requests: &waiting,
            unread,
        }))
    }

    /// The first turn of a start, from the row's role, area and bound tasks and proposals. fold never stores a starter's instructions, so this turn goes without them.
    async fn rebuilt_first_turn(&self, row: &WorkerProcessRow) -> Result<String, AgentError> {
        let (label, coordinator) = turn_area(&self.inner.store, row).await?;
        Ok(first_turn(&StartFacts {
            role: row.role,
            name: &row.agent,
            area: row.area.as_ref().zip(label.as_ref()),
            tasks: &row.tasks,
            proposals: &row.proposals,
            batch: reviewer_batch(&self.inner.store, row).await?,
            coordinator: coordinator.as_ref(),
            knowledge: knowledge_on(&self.inner.store).await?,
            instructions: None,
        }))
    }
}

/// The ready tasks of the area of `label` in the ready order, with the Todo tasks whose claim a worker holds that `holds` says no longer runs.
async fn ready_in_area(
    read: &fold_store::SqlitePool,
    label: &fold_core::LabelName,
    holds: &impl Fn(&WorkerName) -> bool,
) -> Result<Vec<fold_core::TaskId>, StoreError> {
    let in_area = |labels: &[LabelRow]| labels.iter().any(|row| row.name == *label);
    let snapshot = tasks::ready_snapshot(read).await?;
    let held = tasks::held_todo(read).await?;
    let dag = Dag::from_edges(snapshot.edges);
    let candidates: Vec<Candidate> = snapshot
        .candidates
        .iter()
        .filter(|task| in_area(&task.labels))
        .map(|task| (task.id, task.created_at))
        .chain(
            held.iter()
                .filter(|task| in_area(&task.labels) && !holds(&task.holder))
                .map(|task| (task.id, task.created_at)),
        )
        .map(|(task, created_at)| Candidate {
            task,
            unblock_count: unblock_count(task, &dag, &snapshot.statuses),
            created_at,
        })
        .collect();
    Ok(ready_order(&candidates))
}

/// An open proposal whose current version needs a reviewer: it has no verdict, or it conflicts with main and no review asked its author for changes, so a reviewer fixes the conflict. Failed integration checks wait for the author.
fn waits_for_review(proposal: &ProposalRow) -> bool {
    !proposal.checks_failed
        && (proposal.latest_verdict.is_none()
            || (proposal.conflicted && !proposal.changes_requested))
}

/// A failed worker that a start resumes: one that [`needs_restart`] names, but one whose fld binary was gone only once it is there again (`fld`).
/// Whether `row` is idle with its newest turn stopped at a spend limit or a full context: a daemon start and the resume of a pause leave it without a process, since its turn would stop again.
fn held_by_stop(row: &WorkerProcessRow) -> bool {
    row.state == WorkerState::Idle && row.stop.is_some()
}

fn reaches_fold_again(row: &WorkerProcessRow, fld: bool) -> bool {
    row.failed_reason
        .as_deref()
        .is_some_and(|reason| needs_restart(reason) && (reason != FLD_MISSING || fld))
}
