use std::collections::BTreeMap;

use fold_core::container::awaits_flow_test;
use fold_core::messages::Target;
use fold_core::reviews::{ProposalStanding, Verdict, main_approval};
use fold_core::{HumanName, ProposalId, Role, TaskId, TaskStatus, Timestamp};
use fold_store::agents::{self, QuestionKind};
use fold_store::tasks::TaskRow;
use fold_store::tasks::claims;
use fold_store::{SqliteConnection, StoreError, messages, reviews, tasks};

use super::task_in_main_area;
use super::views::{held_by_of, main_agents, readers_in};
use crate::services::agents::ordered_starts;
use crate::services::reviews::{
    QueueStanding, WaitReason, awaiting_human_review_in, conflicted_reason,
};

/// `next` when any human acts.
pub const HUMANS: &str = "humans";
/// `next` when fold itself acts.
pub const FOLD: &str = "fold";

/// What a task that is not Done waits for. The first kind that applies names the task's wait, in the order of the variants.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub enum WaitKind {
    /// The task is on hold, or a task upstream of it is.
    Hold,
    /// A direct prerequisite is not Done.
    Dependency,
    /// A task worker's start for the task waits in fold's start queue, or fold owes the task's worker a resume.
    QueuePosition,
    /// The claim holder's worker waits for a human's answer to a tool call that its permission rules mark `ask`.
    PermissionQuestion,
    /// An open ask to a human about the task or its open proposal.
    Ask,
    /// An agent stopped the claim holder's worker to wait for its go.
    WorkerParked,
    /// The task's human review mark waits for a human approval of the open proposal.
    HumanMark,
    /// The open proposal of a task of the area Main waits for the main agent's approval.
    MainApproval,
    /// The open proposal waits for a reviewer, or for its author after a request for changes. A conflict, lane refresh or lane check failure waits for the agent that acts on its handoff: the review claim holder when it approved the version and fold gave it the handoff, or when it took the claim after the handoff, unless its session is lost or fold told the review lead because it could not take the handoff, else the review lead; for a task of the area Main the main agent; with requested changes the author.
    ReviewTurn,
    /// The approved proposal waits for its integration: its place in the automatic integration queue, or the reason the queue skips it.
    Integration,
    /// A feature parent has every child Done and no flow test that passed after its newest child completion: the main agent runs the flow test. `item` is the feature parent's task id.
    FlowTest,
}

impl WaitKind {
    pub fn as_str(self) -> &'static str {
        match self {
            WaitKind::Hold => "hold",
            WaitKind::Dependency => "dependency",
            WaitKind::QueuePosition => "queue_position",
            WaitKind::PermissionQuestion => "permission_question",
            WaitKind::Ask => "ask",
            WaitKind::WorkerParked => "worker_parked",
            WaitKind::HumanMark => "human_mark",
            WaitKind::MainApproval => "main_approval",
            WaitKind::ReviewTurn => "review_turn",
            WaitKind::Integration => "integration",
            WaitKind::FlowTest => "flow_test",
        }
    }
}

/// What a task waits for, since when and who acts next.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct WaitsFor {
    pub kind: WaitKind,
    /// The public id of what the task waits for: a task for `hold`, `dependency` and `queue_position`, a permission question, a message, a worker for `worker_parked`, or a proposal.
    pub item: String,
    pub since: Timestamp,
    /// Who acts next: a worker name, `human:<name>`, [`HUMANS`] or [`FOLD`].
    pub next: String,
    /// The place in the worker start queue or in the integration queue or its lane, 1 first; `None` for the other kinds and for a resume fold owes.
    pub position: Option<u32>,
}

fn wait(kind: WaitKind, item: impl ToString, since: Timestamp, next: impl ToString) -> WaitsFor {
    WaitsFor {
        kind,
        item: item.to_string(),
        since,
        next: next.to_string(),
        position: None,
    }
}

/// The approved open proposal of a task, whose wait the integration queue names.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ApprovedProposal {
    pub id: ProposalId,
    /// The newest approval, or the current version's creation when none is listed.
    pub since: Timestamp,
    /// The review claim holder, else the review lead, else the main agent, else [`HUMANS`].
    pub reviewer: String,
    /// The implementation claim holder, else the task's lead, else the main agent, else [`HUMANS`].
    pub author: String,
    /// The review lead, else the main agent, else [`HUMANS`]: who acts when fold's own step holds the integration.
    pub lead: String,
}

/// The wait of each kind that applies to a task, read in one snapshot. [`WaitCandidates::first`] picks the task's wait, except for `integration`, which the caller reads from the integration queue for `approved`.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct WaitCandidates {
    pub hold: Option<WaitsFor>,
    pub dependency: Option<WaitsFor>,
    pub queue_position: Option<WaitsFor>,
    pub permission_question: Option<WaitsFor>,
    pub ask: Option<WaitsFor>,
    pub worker_parked: Option<WaitsFor>,
    pub human_mark: Option<WaitsFor>,
    pub main_approval: Option<WaitsFor>,
    pub review_turn: Option<WaitsFor>,
    pub flow_test: Option<WaitsFor>,
    pub approved: Option<ApprovedProposal>,
}

impl WaitCandidates {
    /// The first wait in [`WaitKind`] order, before `integration`.
    pub fn first(&self) -> Option<&WaitsFor> {
        [
            &self.hold,
            &self.dependency,
            &self.queue_position,
            &self.permission_question,
            &self.ask,
            &self.worker_parked,
            &self.human_mark,
            &self.main_approval,
            &self.review_turn,
            &self.flow_test,
        ]
        .into_iter()
        .find_map(Option::as_ref)
    }
}

/// `human:<name>` for a named human, else [`HUMANS`].
fn human(name: Option<&HumanName>) -> String {
    name.map_or_else(
        || HUMANS.to_owned(),
        |name| Target::Human(name.clone()).to_string(),
    )
}

/// The `integration` wait of `approved` from its standing in the automatic integration queue: fold acts on a queued proposal and on one that waits for its lane, its next version's run or its prerequisites; the reason names who acts on the others, such as the review lead, else the main agent, for a version that fold's own failed integration run holds.
pub fn integration_wait(approved: &ApprovedProposal, standing: Option<&QueueStanding>) -> WaitsFor {
    let (next, position) = match standing {
        Some(QueueStanding::Queued { place, .. }) => (FOLD.to_owned(), Some(place.position)),
        Some(QueueStanding::Waits(reason)) => match reason {
            WaitReason::AutomaticOff
            | WaitReason::Conflict
            | WaitReason::LaneRefresh { .. }
            | WaitReason::Batch { .. }
            | WaitReason::NotApproved => (approved.reviewer.clone(), None),
            WaitReason::ChecksFailed => (approved.author.clone(), None),
            WaitReason::FoldFailedChecks => (approved.lead.clone(), None),
            WaitReason::ConfigInvalid | WaitReason::MainChecksInvalid => (HUMANS.to_owned(), None),
            WaitReason::HumanReview { reviewer } => (human(reviewer.as_ref()), None),
            WaitReason::Lane { position, .. } => (FOLD.to_owned(), Some(*position)),
            WaitReason::NextVersionRun | WaitReason::Prerequisites { .. } => {
                (FOLD.to_owned(), None)
            }
        },
        None => (FOLD.to_owned(), None),
    };
    WaitsFor {
        position,
        ..wait(WaitKind::Integration, approved.id, approved.since, next)
    }
}

/// The wait candidates of the task `row`, read on `conn`. A Done or archived task waits for nothing.
pub(crate) async fn read_candidates(
    conn: &mut SqliteConnection,
    row: &TaskRow,
) -> Result<WaitCandidates, StoreError> {
    let mut found = WaitCandidates::default();
    if row.status == TaskStatus::Done || row.archived_at.is_some() {
        return Ok(found);
    }
    let id = row.id;
    let rows = tasks::list_conn(conn, false).await?;
    let edges = tasks::edges_conn(conn).await?;
    let by_id: BTreeMap<TaskId, &TaskRow> = rows.iter().map(|row| (row.id, row)).collect();

    let held_by = held_by_of(&rows, &edges).remove(&id).unwrap_or_default();
    found.hold = match &row.hold {
        Some(hold) => Some(wait(WaitKind::Hold, id, hold.set_at, HUMANS)),
        None => held_by.iter().find_map(|upstream| {
            let hold = by_id.get(upstream)?.hold.as_ref()?;
            Some(wait(WaitKind::Hold, upstream, hold.set_at, HUMANS))
        }),
    };

    let mut unfinished: Vec<_> = edges
        .iter()
        .filter(|edge| edge.task == id)
        .filter(|edge| {
            by_id
                .get(&edge.needs)
                .is_some_and(|need| need.status != TaskStatus::Done)
        })
        .collect();
    unfinished.sort_by_key(|edge| edge.needs);
    if let Some(edge) = unfinished.first() {
        let next = first_reader(conn, edge.needs).await?;
        found.dependency = Some(wait(
            WaitKind::Dependency,
            edge.needs,
            edge.created_at,
            next,
        ));
    }

    found.queue_position = queue_wait(conn, id).await?;

    let claim = claims::unreleased_for_task(&mut *conn, id).await?;
    if let Some(claim) = &claim {
        let agent = claim.worker.agent();
        found.permission_question = agents::open_questions(&mut *conn)
            .await?
            .into_iter()
            .filter(|question| question.agent == agent && question.kind == QuestionKind::Tool)
            .find_map(|question| {
                let number = question.number?;
                Some(wait(
                    WaitKind::PermissionQuestion,
                    number,
                    question.created_at,
                    HUMANS,
                ))
            });
        found.worker_parked = agents::list_worker_processes_of_agents(conn, &[agent])
            .await?
            .into_iter()
            .find_map(|process| {
                let park = process.park?;
                Some(wait(
                    WaitKind::WorkerParked,
                    &claim.worker,
                    park.at,
                    park.by,
                ))
            });
    }

    if let Some(loaded) = tasks::load_facts(&mut *conn, &[id]).await?.pop()
        && awaits_flow_test(&loaded.container)
    {
        let next = main_agents(conn)
            .await?
            .into_iter()
            .next()
            .map_or_else(|| HUMANS.to_owned(), |agent| agent.to_string());
        let since = loaded
            .container
            .newest_child_completion
            .unwrap_or(row.updated_at);
        found.flow_test = Some(wait(WaitKind::FlowTest, id, since, next));
    }

    let open = proposal_waits(conn, id, &mut found).await?;
    found.ask = messages::awaiting_human(conn)
        .await?
        .into_iter()
        .find(|message| message.task == Some(id) || (open.is_some() && message.proposal == open))
        .map(|message| {
            let mut humans =
                message
                    .recipients
                    .iter()
                    .filter_map(|recipient| match &recipient.target {
                        Target::Human(name) => Some(name),
                        Target::Worker(_) => None,
                    });
            let next = match (humans.next(), humans.next()) {
                (Some(only), None) => human(Some(only)),
                _ => HUMANS.to_owned(),
            };
            wait(WaitKind::Ask, message.id, message.created_at, next)
        });

    Ok(found)
}

/// The first reader of feedback on `task`: its claim holder, else its lead, else the main agent, else [`HUMANS`].
async fn first_reader(conn: &mut SqliteConnection, task: TaskId) -> Result<String, StoreError> {
    Ok(readers_in(conn, task)
        .await?
        .into_iter()
        .next()
        .map_or_else(|| HUMANS.to_owned(), |reader| reader.name.to_string()))
}

/// The task worker start for `task` that waits in the start queue, with its place, else the resume fold owes the task's worker. fold owes the author no resume for a conflict, so a conflict of the task's proposal shows as its `review_turn`.
async fn queue_wait(
    conn: &mut SqliteConnection,
    task: TaskId,
) -> Result<Option<WaitsFor>, StoreError> {
    let queued = ordered_starts(conn)
        .await?
        .into_iter()
        .enumerate()
        .find(|(_, start)| start.role == Role::TaskWorker && start.tasks.contains(&task));
    if let Some((at, start)) = queued {
        return Ok(Some(WaitsFor {
            position: Some(u32::try_from(at).unwrap_or(u32::MAX).saturating_add(1)),
            ..wait(WaitKind::QueuePosition, task, start.queued_at, FOLD)
        }));
    }
    Ok(agents::owed_starts(&mut *conn)
        .await?
        .into_iter()
        .find(|owed| owed.role == Role::TaskWorker && owed.resume.task == Some(task))
        .map(|owed| wait(WaitKind::QueuePosition, task, owed.resume.since, FOLD)))
}

/// The waits of the task's open proposal: `human_mark`, `main_approval` and `review_turn`, or `approved` for the integration queue. Returns the open proposal.
async fn proposal_waits(
    conn: &mut SqliteConnection,
    task: TaskId,
    found: &mut WaitCandidates,
) -> Result<Option<ProposalId>, StoreError> {
    let Some(summary) = reviews::proposal_summaries(conn, Some(task)).await?.pop() else {
        return Ok(None);
    };
    if summary.integrated {
        return Ok(None);
    }
    let proposal = summary.id;
    let version_at = reviews::list_versions(&mut *conn, proposal)
        .await?
        .into_iter()
        .find(|version| version.version == summary.version)
        .map(|version| version.created_at)
        .ok_or(StoreError::Corrupt("proposal_versions.version"))?;
    found.human_mark = awaiting_human_review_in(conn)
        .await?
        .into_iter()
        .find(|waiting| waiting.task == task)
        .map(|waiting| {
            wait(
                WaitKind::HumanMark,
                proposal,
                waiting.since,
                human(waiting.reviewer.as_ref()),
            )
        });
    let main = main_agents(conn).await?.into_iter().next();
    let lead = match agents::review_lead(&mut *conn).await? {
        Some(lead) => lead.to_string(),
        None => main
            .as_ref()
            .map_or_else(|| HUMANS.to_owned(), ToString::to_string),
    };
    let reviewer = summary.review_claim.clone().unwrap_or_else(|| lead.clone());
    let author = first_reader(conn, task).await?;
    let entries = reviews::review_entries(conn, proposal).await?;
    let current = summary.version;
    let latest_at = entries
        .iter()
        .find(|entry| entry.version == current)
        .map(|entry| entry.at);
    let approved_at = entries
        .iter()
        .find(|entry| entry.version == current && entry.verdict == Verdict::Approve)
        .map(|entry| entry.at);
    let in_main = task_in_main_area(conn, task).await?;
    let approved = match ProposalStanding::of(false, summary.conflicted, summary.verdict) {
        ProposalStanding::ChangesRequested => {
            let since = latest_at.unwrap_or(version_at);
            found.review_turn = Some(wait(WaitKind::ReviewTurn, proposal, since, &author));
            false
        }
        ProposalStanding::Conflict => {
            let next = if summary.verdict == Some(Verdict::RequestChanges) {
                author.clone()
            } else if in_main {
                main.as_ref()
                    .map_or_else(|| HUMANS.to_owned(), ToString::to_string)
            } else {
                conflicted_reason(conn, proposal, current)
                    .await?
                    .and_then(|reason| reason.fixer().map(ToString::to_string))
                    .unwrap_or_else(|| lead.clone())
            };
            found.review_turn = Some(wait(WaitKind::ReviewTurn, proposal, version_at, next));
            false
        }
        ProposalStanding::Open if in_main => {
            let facts = reviews::review_facts(&mut *conn, proposal, current).await?;
            let approved = main_approval(&facts);
            if !approved {
                let next = main.map_or_else(|| HUMANS.to_owned(), |agent| agent.to_string());
                found.main_approval =
                    Some(wait(WaitKind::MainApproval, proposal, version_at, next));
            }
            approved
        }
        ProposalStanding::Open => {
            found.review_turn = Some(wait(WaitKind::ReviewTurn, proposal, version_at, &reviewer));
            false
        }
        ProposalStanding::Approved => true,
        ProposalStanding::Integrated => false,
    };
    if approved {
        found.approved = Some(ApprovedProposal {
            id: proposal,
            since: approved_at.unwrap_or(version_at),
            reviewer,
            author,
            lead,
        });
    }
    Ok(Some(proposal))
}

#[cfg(test)]
mod tests {
    use fold_core::ReviewBatchId;

    use super::*;
    use crate::services::reviews::QueuePlace;

    fn at(millis: i64) -> Timestamp {
        Timestamp::from_millis(millis).unwrap()
    }

    fn some(kind: WaitKind) -> Option<WaitsFor> {
        Some(wait(kind, kind.as_str(), at(1), FOLD))
    }

    #[test]
    fn the_first_kind_in_order_wins() {
        let mut candidates = WaitCandidates {
            hold: some(WaitKind::Hold),
            dependency: some(WaitKind::Dependency),
            queue_position: some(WaitKind::QueuePosition),
            permission_question: some(WaitKind::PermissionQuestion),
            ask: some(WaitKind::Ask),
            worker_parked: some(WaitKind::WorkerParked),
            human_mark: some(WaitKind::HumanMark),
            main_approval: some(WaitKind::MainApproval),
            review_turn: some(WaitKind::ReviewTurn),
            flow_test: some(WaitKind::FlowTest),
            approved: None,
        };
        let order = [
            WaitKind::Hold,
            WaitKind::Dependency,
            WaitKind::QueuePosition,
            WaitKind::PermissionQuestion,
            WaitKind::Ask,
            WaitKind::WorkerParked,
            WaitKind::HumanMark,
            WaitKind::MainApproval,
            WaitKind::ReviewTurn,
            WaitKind::FlowTest,
        ];
        for kind in order {
            assert_eq!(candidates.first().map(|wait| wait.kind), Some(kind));
            let slot = match kind {
                WaitKind::Hold => &mut candidates.hold,
                WaitKind::Dependency => &mut candidates.dependency,
                WaitKind::QueuePosition => &mut candidates.queue_position,
                WaitKind::PermissionQuestion => &mut candidates.permission_question,
                WaitKind::Ask => &mut candidates.ask,
                WaitKind::WorkerParked => &mut candidates.worker_parked,
                WaitKind::HumanMark => &mut candidates.human_mark,
                WaitKind::MainApproval => &mut candidates.main_approval,
                WaitKind::ReviewTurn => &mut candidates.review_turn,
                WaitKind::FlowTest => &mut candidates.flow_test,
                WaitKind::Integration => unreachable!(),
            };
            *slot = None;
        }
        assert_eq!(candidates.first(), None);
    }

    fn approved() -> ApprovedProposal {
        ApprovedProposal {
            id: ProposalId::from_number(3).unwrap(),
            since: at(50),
            reviewer: "reviewer-4".to_owned(),
            author: "web-worker-1".to_owned(),
            lead: "review-lead".to_owned(),
        }
    }

    fn next_of(standing: Option<QueueStanding>) -> (String, Option<u32>) {
        let wait = integration_wait(&approved(), standing.as_ref());
        assert_eq!(wait.kind, WaitKind::Integration);
        assert_eq!(wait.item, "P-3");
        assert_eq!(wait.since, at(50));
        (wait.next, wait.position)
    }

    fn waits(reason: WaitReason) -> Option<QueueStanding> {
        Some(QueueStanding::Waits(reason))
    }

    #[test]
    fn a_queued_proposal_waits_for_fold_at_its_place() {
        let place = QueuePlace {
            position: 2,
            integrating_now: false,
            ahead: None,
            estimated_start: None,
        };
        let queued = Some(QueueStanding::Queued { place, batch: None });
        assert_eq!(next_of(queued), (FOLD.to_owned(), Some(2)));
        assert_eq!(next_of(None), (FOLD.to_owned(), None));
    }

    #[test]
    fn each_skip_reason_names_who_acts() {
        let reviewer = ("reviewer-4".to_owned(), None);
        let lead = ("review-lead".to_owned(), None);
        let author = ("web-worker-1".to_owned(), None);
        let fold = (FOLD.to_owned(), None);
        let humans = (HUMANS.to_owned(), None);
        let batch = ReviewBatchId::from_number(1).unwrap();
        assert_eq!(next_of(waits(WaitReason::AutomaticOff)), reviewer);
        assert_eq!(next_of(waits(WaitReason::Conflict)), reviewer);
        let refresh = WaitReason::LaneRefresh {
            lane: "db".to_owned(),
        };
        assert_eq!(next_of(waits(refresh)), reviewer);
        assert_eq!(next_of(waits(WaitReason::Batch { batch })), reviewer);
        assert_eq!(next_of(waits(WaitReason::NotApproved)), reviewer);
        assert_eq!(next_of(waits(WaitReason::ChecksFailed)), author);
        assert_eq!(next_of(waits(WaitReason::ConfigInvalid)), humans);
        assert_eq!(next_of(waits(WaitReason::MainChecksInvalid)), humans);
        let anyone = WaitReason::HumanReview { reviewer: None };
        assert_eq!(next_of(waits(anyone)), humans);
        let named = WaitReason::HumanReview {
            reviewer: Some(HumanName::parse("tanim").unwrap()),
        };
        assert_eq!(next_of(waits(named)), ("human:tanim".to_owned(), None));
        let lane = WaitReason::Lane {
            lane: "db".to_owned(),
            position: 3,
        };
        assert_eq!(next_of(waits(lane)), (FOLD.to_owned(), Some(3)));
        assert_eq!(next_of(waits(WaitReason::FoldFailedChecks)), lead);
        assert_eq!(next_of(waits(WaitReason::NextVersionRun)), fold);
        let prerequisites = WaitReason::Prerequisites { unfinished: vec![] };
        assert_eq!(next_of(waits(prerequisites)), fold);
    }

    #[test]
    fn each_kind_has_its_wire_name() {
        let names: Vec<&str> = [
            WaitKind::Hold,
            WaitKind::Dependency,
            WaitKind::QueuePosition,
            WaitKind::PermissionQuestion,
            WaitKind::Ask,
            WaitKind::WorkerParked,
            WaitKind::HumanMark,
            WaitKind::MainApproval,
            WaitKind::ReviewTurn,
            WaitKind::Integration,
            WaitKind::FlowTest,
        ]
        .into_iter()
        .map(WaitKind::as_str)
        .collect();
        assert_eq!(
            names,
            [
                "hold",
                "dependency",
                "queue_position",
                "permission_question",
                "ask",
                "worker_parked",
                "human_mark",
                "main_approval",
                "review_turn",
                "integration",
                "flow_test"
            ]
        );
    }
}
