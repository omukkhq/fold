use fold_core::{AgentName, CheckRunId, ProposalId, Role, TaskId, WorkerState};
use fold_store::agents::{self, WorkerProcessRow};
use fold_store::reviews::checks;
use fold_store::tasks::reports;
use fold_store::{SqliteConnection, StoreError, WriteTx};

use super::resume::{Reason, ResumeItem};
use super::{Input, Supervisor, lock};
use crate::services::agents::workers::code_of;
use crate::services::agents::{AgentError, Told};

/// The states of a worker whose own work its next start marks served.
pub(super) const ENDED: [WorkerState; 2] = [WorkerState::Stopped, WorkerState::Failed];

/// The states of a worker whose process runs or is about to run.
const RUNNING: [WorkerState; 3] = [
    WorkerState::Starting,
    WorkerState::Working,
    WorkerState::Idle,
];

/// The own work that fold owes a worker since its row's `started_at`: for a task worker requested changes, failed integration checks, send-backs and failed proposal checks, for a reviewer new versions of the proposals whose review claim it holds. Each owed query compares with the row's `started_at`, so the next start marks all of it served, whether its turn tells it or not.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub(super) struct OwnWork {
    pub items: Vec<ResumeItem>,
    pub send_backs: Vec<TaskId>,
    pub gate_runs: Vec<CheckRunId>,
    pub reviews: Vec<(ProposalId, u32)>,
}

impl OwnWork {
    /// The own work owed to the worker of `row`, read only while its row is in one of `states`: [`ENDED`] for a worker that a resume serves, or the row's own state for a start of a row whose process ended without the row. Read on the writer inside a start, it holds every change that committed before the start, so the start can tell it or leave it owed.
    pub(super) async fn read(
        conn: &mut SqliteConnection,
        row: &WorkerProcessRow,
        states: &[WorkerState],
    ) -> Result<Self, StoreError> {
        let agent = &row.agent;
        let mut work = Self::default();
        match row.role {
            Role::TaskWorker => {
                for owed in agents::pending_resumes(&mut *conn, states).await? {
                    if owed.agent == *agent {
                        work.items.extend(items_of(&owed));
                    }
                }
                work.send_backs = reports::owed_send_backs(&mut *conn, states)
                    .await?
                    .into_iter()
                    .filter(|owed| owed.agent == *agent)
                    .map(|owed| owed.task)
                    .collect();
                work.gate_runs = checks::owed_gate_runs(&mut *conn, states)
                    .await?
                    .into_iter()
                    .filter(|owed| owed.agent == *agent)
                    .map(|owed| owed.run)
                    .collect();
            }
            Role::Reviewer => {
                work.reviews = agents::reviews_owed_to_reviewers(&mut *conn, states, None)
                    .await?
                    .into_iter()
                    .filter(|owed| owed.agent == *agent)
                    .map(|owed| (owed.proposal, owed.version))
                    .collect();
            }
            Role::AreaLead | Role::ReviewLead | Role::Main => {}
        }
        Ok(work)
    }

    /// The tasks of the send-backs and failed proposal checks of `self`, which a start binds because its turn tells them. The tasks of requested changes and failed integration checks are bound already.
    pub(super) async fn tasks(&self, tx: &mut WriteTx) -> Result<Vec<TaskId>, StoreError> {
        let mut tasks = self.send_backs.clone();
        for run in &self.gate_runs {
            if let Some(row) = checks::get_run(tx.conn(), *run).await?
                && let Some(task) = row.task
            {
                tasks.push(task);
            }
        }
        Ok(tasks)
    }

    pub(super) fn is_empty(&self) -> bool {
        self.items.is_empty()
            && self.send_backs.is_empty()
            && self.gate_runs.is_empty()
            && self.reviews.is_empty()
    }

    /// What a turn that tells `self` tells in full, which the assignment summary of the same turn leaves out.
    pub(super) fn told(&self) -> Told {
        Told {
            proposals: self.items.iter().map(|item| item.proposal).collect(),
            runs: self.gate_runs.iter().copied().collect(),
        }
    }

    /// `self` with the work of `other` that it does not name yet.
    pub(super) fn join(mut self, other: Self) -> Self {
        let other = other.without(&self);
        self.items.extend(other.items);
        self.send_backs.extend(other.send_backs);
        self.gate_runs.extend(other.gate_runs);
        self.reviews.extend(other.reviews);
        self
    }

    /// The work of `self` that `told` does not name.
    pub(super) fn without(mut self, told: &Self) -> Self {
        self.items.retain(|item| !told.items.contains(item));
        self.send_backs
            .retain(|task| !told.send_backs.contains(task));
        self.gate_runs.retain(|run| !told.gate_runs.contains(run));
        self.reviews.retain(|review| !told.reviews.contains(review));
        self
    }
}

/// The resume items of one pending resume: its requested changes and its failed integration checks. A conflict goes to the reviewer that approved the version, never to the author.
pub(super) fn items_of(owed: &agents::PendingResume) -> Vec<ResumeItem> {
    [
        (Reason::Changes, owed.changes),
        (Reason::Checks, owed.checks),
    ]
    .into_iter()
    .filter(|(_, due)| *due)
    .map(|(reason, _)| ResumeItem {
        proposal: owed.proposal,
        version: owed.version,
        reason,
    })
    .collect()
}

impl Supervisor {
    /// Whether fold owes the ended worker of `row` a resume for its own work; see [`OwnWork`].
    pub(super) async fn owes_own_resume(&self, row: &WorkerProcessRow) -> Result<bool, AgentError> {
        let mut conn = self
            .inner
            .store
            .read()
            .acquire()
            .await
            .map_err(StoreError::from)?;
        Ok(!OwnWork::read(&mut conn, row, &ENDED).await?.is_empty())
    }

    /// Keeps `told`, the own work that a `--resume` start of `agent` added to its turn, for the start of a new session if that session is gone (see [`Supervisor::take_resumed_own_work`]). Each such start replaces what the one before kept, and a session that runs its turn drops it.
    pub(super) fn keep_resumed_own_work(&self, agent: &AgentName, told: OwnWork) {
        let mut kept = lock(&self.inner.resumed_own_work);
        if told.is_empty() {
            kept.remove(agent);
        } else {
            kept.insert(agent.clone(), told);
        }
    }

    /// The own work that the latest `--resume` start of `agent` added to a turn its session never read, because the session was gone.
    pub(super) fn take_resumed_own_work(&self, agent: &AgentName) -> OwnWork {
        lock(&self.inner.resumed_own_work)
            .remove(agent)
            .unwrap_or_default()
    }

    /// The turn text that tells `work`, one part for each kind, or `None` when there is nothing to tell.
    pub(super) async fn own_work_turn(
        &self,
        agent: &AgentName,
        work: &OwnWork,
    ) -> Result<Option<String>, AgentError> {
        let mut parts = Vec::new();
        if !work.items.is_empty() {
            let mut found = Vec::with_capacity(work.items.len());
            for item in &work.items {
                found.push(self.load(*item).await?);
            }
            parts.push(super::resume::resume_turn(&found));
        }
        if let Some(text) = self.sent_back_turn(agent, &work.send_backs).await? {
            parts.push(text);
        }
        for run in &work.gate_runs {
            if let Some(text) = self.gate_run_turn(*run).await? {
                parts.push(text);
            }
        }
        if !work.reviews.is_empty() {
            parts.push(super::resume::reviewer_turn(&work.reviews));
        }
        Ok((!parts.is_empty()).then(|| parts.join("\n\n")))
    }

    /// Tells the process of `agent`, which a start just launched, of the requested changes and failed integration checks that committed after its start and before its stdin took notices, whose push notices found no target. A worker whose owed work fold holds is not told: the work stays owed, and the resume after its stop tells it.
    pub(super) async fn tell_owed_since_start(&self, agent: &AgentName) {
        if !self.tells_owed_work(agent) {
            return;
        }
        let pending = match agents::pending_resumes(self.inner.store.read(), &RUNNING).await {
            Ok(pending) => pending,
            Err(error) => {
                tracing::warn!(%agent, code = error.log_code(), "could not read the work owed since a start");
                return;
            }
        };
        let items: Vec<ResumeItem> = pending
            .iter()
            .filter(|owed| owed.agent == *agent)
            .flat_map(items_of)
            .collect();
        if items.is_empty() {
            return;
        }
        let mut found = Vec::with_capacity(items.len());
        for item in items {
            match self.load(item).await {
                Ok(one) => found.push(one),
                Err(error) => {
                    tracing::warn!(%agent, code = code_of(&error), "could not read the work owed since a start");
                }
            }
        }
        if found.is_empty() {
            return;
        }
        if let Some(run) = lock(&self.inner.running).get(agent) {
            let _ = run
                .input
                .send(Input::Turn(super::resume::notice_turn(&found)));
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn item(proposal: u32, reason: Reason) -> ResumeItem {
        ResumeItem {
            proposal: ProposalId::from_number(proposal).unwrap(),
            version: 1,
            reason,
        }
    }

    #[test]
    fn the_rest_leaves_out_only_the_work_the_turn_told() {
        let task = |number| TaskId::from_number(number).unwrap();
        let run = |number| CheckRunId::from_number(number).unwrap();
        let proposal = |number| ProposalId::from_number(number).unwrap();
        let owed = OwnWork {
            items: vec![
                item(1, Reason::Changes),
                item(1, Reason::Checks),
                item(2, Reason::Changes),
            ],
            send_backs: vec![task(3), task(4)],
            gate_runs: vec![run(5), run(6)],
            reviews: vec![(proposal(7), 1), (proposal(8), 2)],
        };
        let told = OwnWork {
            items: vec![item(1, Reason::Changes)],
            send_backs: vec![task(3)],
            gate_runs: vec![run(5)],
            reviews: vec![(proposal(7), 1)],
        };
        let rest = owed.without(&told);
        assert_eq!(
            rest,
            OwnWork {
                items: vec![item(1, Reason::Checks), item(2, Reason::Changes)],
                send_backs: vec![task(4)],
                gate_runs: vec![run(6)],
                reviews: vec![(proposal(8), 2)],
            }
        );
        assert!(!rest.is_empty());
        assert!(rest.clone().without(&rest).is_empty());
        assert!(OwnWork::default().is_empty());
    }

    #[test]
    fn a_join_adds_only_the_work_not_named_yet() {
        let task = |number| TaskId::from_number(number).unwrap();
        let first = OwnWork {
            items: vec![item(1, Reason::Changes)],
            send_backs: vec![task(3)],
            ..OwnWork::default()
        };
        let second = OwnWork {
            items: vec![item(1, Reason::Changes), item(2, Reason::Checks)],
            send_backs: vec![task(3), task(4)],
            gate_runs: vec![CheckRunId::from_number(5).unwrap()],
            reviews: vec![(ProposalId::from_number(6).unwrap(), 2)],
        };
        assert_eq!(
            first.join(second),
            OwnWork {
                items: vec![item(1, Reason::Changes), item(2, Reason::Checks)],
                send_backs: vec![task(3), task(4)],
                gate_runs: vec![CheckRunId::from_number(5).unwrap()],
                reviews: vec![(ProposalId::from_number(6).unwrap(), 2)],
            }
        );
    }
}
