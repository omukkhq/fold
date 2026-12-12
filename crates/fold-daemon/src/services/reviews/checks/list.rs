use fold_core::reviews::checks::{Purpose, RunTitleParts, Stage, run_title};
use fold_core::{
    ChangesetId, CheckRunId, EventActor, ProposalId, ReviewBatchId, TaskId, Timestamp,
};
use fold_store::reviews::batches::{self, MemberRelease};
use fold_store::reviews::checks::{
    self, CheckRunRow, ListedRun, QueuedIntegration, QueuedSubject, QueuedWait, RUN_PAGE_MAX,
    RunFilter,
};
use fold_store::{SqliteConnection, StoreError, reviews, tasks};

use super::super::{QueueItem, QueuePlace, QueueStanding, ReviewError, ReviewService};
use crate::services::page_limit;

/// The queue whose count a queued row's position is.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum QueueKind {
    /// A stored request of a caller's integrate that waits for the integration mutex, in the order the requests were made.
    Manual,
    /// The automatic integration queue of [`ReviewService::integration_queue`].
    Automatic,
    /// A submit of the main agent's direct change, which takes the next integration turn.
    Direct,
}

/// What a queued integration will integrate.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum QueuedRunSubject {
    Proposal {
        proposal: ProposalId,
        version: u32,
        task: TaskId,
        task_title: String,
    },
    Batch(ReviewBatchId),
    Changeset(ChangesetId),
}

/// An integration that waits for its turn and has no run yet.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct QueuedRun {
    pub queue: QueueKind,
    pub subject: QueuedRunSubject,
    /// By the title rule of the runs: the batch's member titles, the changeset message's first line, the proposal title or the task title.
    pub title: Option<String>,
    /// The event actor label of the caller that asked for the integration: `fold` for a turn of the automatic integration, and the author of the changeset for a direct change, as the queued mark of a submit keeps no actor.
    pub started_by: String,
    /// When a manual request was stored; `None` for the other queues, which keep no time.
    pub requested_at: Option<Timestamp>,
    /// The place in its `queue`, from 1.
    pub position: u32,
    pub wait: QueuedWait,
    /// The item one place ahead in the automatic queue.
    pub ahead: Option<QueueItem>,
    /// When its automatic turn starts by the average of the recent integration runs.
    pub estimated_start: Option<Timestamp>,
}

/// One page of the project's check runs.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CheckRunList {
    /// Newest first by run number.
    pub runs: Vec<ListedRun>,
    /// On the first page only: the direct change first, then the manual requests, then the automatic queue, each in its own order.
    pub queued: Vec<QueuedRun>,
    /// The `before` of the next page; `None` on the last page.
    pub next_before: Option<CheckRunId>,
}

impl ReviewService {
    /// A page of the project's check runs, newest first, narrowed by `filter`, with the runs numbered below `before`; `limit` 0 is refused with `invalid_request`, a limit over 200 gives 200, and none gives 50. The first page also lists the integrations that wait with no run yet and that `filter` admits, one row per proposal, batch or changeset: the stored manual requests, the turns of the automatic integration queue, and a queued submit of a direct change. A subject in both a manual request and the automatic queue takes its position and wait from the automatic queue. A read: it writes nothing.
    pub async fn list_check_runs(
        &self,
        filter: &RunFilter<'_>,
        before: Option<CheckRunId>,
        limit: Option<u32>,
    ) -> Result<CheckRunList, ReviewError> {
        let limit = page_limit(limit, RUN_PAGE_MAX)?;
        let page = checks::list_runs(self.store.read(), filter, before, limit).await?;
        let next_before = page
            .runs
            .last()
            .filter(|_| page.has_more)
            .map(|last| last.run.id);
        let queued = if before.is_none() {
            self.queued_runs(filter, page.queued).await?
        } else {
            Vec::new()
        };
        Ok(CheckRunList {
            runs: page.runs,
            queued,
            next_before,
        })
    }

    async fn queued_runs(
        &self,
        filter: &RunFilter<'_>,
        manual: Vec<QueuedIntegration>,
    ) -> Result<Vec<QueuedRun>, ReviewError> {
        let any = filter.state.is_none()
            && filter.base.is_none()
            && filter.stage.is_none_or(|stage| stage == Stage::Integration);
        if !any {
            return Ok(Vec::new());
        }
        let running = checks::running_runs(self.store.read())
            .await?
            .into_iter()
            .find(|run| run.stage == Stage::Integration);
        let mut queued = Vec::new();
        if let Some(direct) = self.queued_direct(filter, running.as_ref()).await? {
            queued.push(direct);
        }
        let mut manual: Vec<Option<QueuedIntegration>> = manual.into_iter().map(Some).collect();
        let automatic = if filter.changeset.is_none()
            && filter
                .purpose
                .is_none_or(|purpose| purpose == Purpose::Integrate)
        {
            self.automatic_turns_queued(filter, running.as_ref(), &mut manual)
                .await?
        } else {
            Vec::new()
        };
        queued.extend(manual.into_iter().flatten().map(manual_row));
        queued.extend(automatic);
        Ok(queued)
    }

    /// The queued submit of the direct change, when `filter` admits it.
    async fn queued_direct(
        &self,
        filter: &RunFilter<'_>,
        running: Option<&CheckRunRow>,
    ) -> Result<Option<QueuedRun>, ReviewError> {
        let admits = filter.task.is_none()
            && filter.proposal.is_none()
            && filter.batch.is_none()
            && filter
                .purpose
                .is_none_or(|purpose| purpose == Purpose::IntegrateDirect);
        if !admits {
            return Ok(None);
        }
        let Some(change) = self.workspaces.queued_direct_change().await? else {
            return Ok(None);
        };
        if filter.changeset.is_some_and(|wanted| wanted != change.id)
            || filter
                .actor
                .is_some_and(|wanted| wanted != change.created_by)
        {
            return Ok(None);
        }
        Ok(Some(QueuedRun {
            queue: QueueKind::Direct,
            subject: QueuedRunSubject::Changeset(change.id),
            title: run_title(&RunTitleParts {
                changeset_message: Some(&change.message),
                ..RunTitleParts::default()
            }),
            started_by: change.created_by,
            requested_at: None,
            position: 1,
            wait: running.map_or(QueuedWait::Next, |run| QueuedWait::BehindRun(run.id)),
            ahead: None,
            estimated_start: None,
        }))
    }

    /// The turns of the automatic integration queue that wait for their place and that `filter` admits, in queue order. A turn whose subject has a manual request in `manual` takes that request out of it and keeps its caller, time and title.
    async fn automatic_turns_queued(
        &self,
        filter: &RunFilter<'_>,
        running: Option<&CheckRunRow>,
        manual: &mut [Option<QueuedIntegration>],
    ) -> Result<Vec<QueuedRun>, ReviewError> {
        let queue = self.integration_queue().await?;
        let integrating = running.and_then(QueueItem::of_run);
        let fold = EventActor::fold();
        let mut read = self.store.read().begin().await.map_err(StoreError::from)?;
        let mut rows = Vec::new();
        for (item, place) in turns(&queue.proposals) {
            let wait = place_wait(&place, running.map(|run| run.id), integrating);
            let request = manual
                .iter_mut()
                .find(|request| {
                    request
                        .as_ref()
                        .is_some_and(|request| item_of(&request.subject) == item)
                })
                .and_then(Option::take);
            let (subject, title, started_by, requested_at) = match request {
                Some(request) => (
                    queued_subject(request.subject),
                    request.title,
                    request.actor,
                    Some(request.requested_at),
                ),
                None => {
                    if !admits_item(filter, item) {
                        continue;
                    }
                    let (subject, title) = item_subject(&mut read, item).await?;
                    let task_admitted = match (&subject, filter.task) {
                        (QueuedRunSubject::Proposal { task, .. }, Some(wanted)) => *task == wanted,
                        _ => true,
                    };
                    if !task_admitted
                        || !admits_automatic_actor(&mut read, filter, fold.as_str(), item).await?
                    {
                        continue;
                    }
                    (subject, title, fold.as_str().to_owned(), None)
                }
            };
            rows.push(QueuedRun {
                queue: QueueKind::Automatic,
                subject,
                title,
                started_by,
                requested_at,
                position: place.position,
                wait,
                ahead: place.ahead,
                estimated_start: place.estimated_start,
            });
        }
        read.commit().await.map_err(StoreError::from)?;
        Ok(rows)
    }
}

/// The places of the automatic queue that wait, one per item in position order: a batch's members share its place, and the item whose integration checks run now has its run.
fn turns(proposals: &[(ProposalId, QueueStanding)]) -> Vec<(QueueItem, QueuePlace)> {
    let mut turns: Vec<(QueueItem, QueuePlace)> = Vec::new();
    for (proposal, standing) in proposals {
        let QueueStanding::Queued { place, batch } = standing else {
            continue;
        };
        let item = batch.map_or(QueueItem::Proposal(*proposal), QueueItem::Batch);
        if place.integrating_now || turns.iter().any(|(seen, _)| *seen == item) {
            continue;
        }
        turns.push((item, place.clone()));
    }
    turns.sort_by_key(|(_, place)| place.position);
    turns
}

/// Why a place of the automatic queue waits: behind the integration run that goes when nothing else is ahead of it but that run's item, first in line when no run goes, else behind the items ahead.
fn place_wait(
    place: &QueuePlace,
    running: Option<CheckRunId>,
    integrating: Option<QueueItem>,
) -> QueuedWait {
    match running {
        Some(run)
            if place.position == 1 || (place.ahead.is_some() && place.ahead == integrating) =>
        {
            QueuedWait::BehindRun(run)
        }
        _ if place.position == 1 => QueuedWait::Next,
        _ => QueuedWait::BehindQueue,
    }
}

fn item_of(subject: &QueuedSubject) -> QueueItem {
    match subject {
        QueuedSubject::Proposal { proposal, .. } => QueueItem::Proposal(*proposal),
        QueuedSubject::Batch(batch) => QueueItem::Batch(*batch),
    }
}

fn queued_subject(subject: QueuedSubject) -> QueuedRunSubject {
    match subject {
        QueuedSubject::Proposal {
            proposal,
            version,
            task,
            task_title,
        } => QueuedRunSubject::Proposal {
            proposal,
            version,
            task,
            task_title,
        },
        QueuedSubject::Batch(batch) => QueuedRunSubject::Batch(batch),
    }
}

fn manual_row(request: QueuedIntegration) -> QueuedRun {
    QueuedRun {
        queue: QueueKind::Manual,
        subject: queued_subject(request.subject),
        title: request.title,
        started_by: request.actor,
        requested_at: Some(request.requested_at),
        position: request.position,
        wait: request.wait,
        ahead: None,
        estimated_start: None,
    }
}

/// The subject filters of the store's queued requests, for a turn of the automatic queue: a task or proposal filter admits only proposals, and a batch filter only its batch. The caller checks the task of a proposal once it read the proposal's row.
fn admits_item(filter: &RunFilter<'_>, item: QueueItem) -> bool {
    match item {
        QueueItem::Proposal(proposal) => {
            filter.batch.is_none() && filter.proposal.is_none_or(|wanted| wanted == proposal)
        }
        QueueItem::Batch(batch) => {
            filter.task.is_none()
                && filter.proposal.is_none()
                && filter.batch.is_none_or(|wanted| wanted == batch)
        }
    }
}

/// Whether an actor filter admits a turn that fold takes: it names fold, and no manual request of a caller waits for the same subject, which would be the row's caller.
async fn admits_automatic_actor(
    read: &mut SqliteConnection,
    filter: &RunFilter<'_>,
    fold: &str,
    item: QueueItem,
) -> Result<bool, StoreError> {
    let Some(actor) = filter.actor else {
        return Ok(true);
    };
    if actor != fold {
        return Ok(false);
    }
    let requested = match item {
        QueueItem::Proposal(proposal) => match reviews::get_proposal(&mut *read, proposal).await? {
            Some(row) => {
                checks::integration_queued(&mut *read, proposal, row.current_version).await?
            }
            None => false,
        },
        QueueItem::Batch(batch) => batches::batch_request_waiting(&mut *read, batch).await?,
    };
    Ok(!requested)
}

/// The subject and title of a turn of the automatic queue, read as the store reads them for its runs: the proposal's current version with its task, or the batch with its submitted members' titles in member order.
async fn item_subject(
    read: &mut SqliteConnection,
    item: QueueItem,
) -> Result<(QueuedRunSubject, Option<String>), StoreError> {
    match item {
        QueueItem::Proposal(proposal) => {
            let row = reviews::get_proposal(&mut *read, proposal)
                .await?
                .ok_or(StoreError::Corrupt("proposals.number"))?;
            let task_title = tasks::task_refs(read, &[row.task])
                .await?
                .pop()
                .ok_or(StoreError::Corrupt("proposals.task_id"))?
                .title;
            let title = run_title(&RunTitleParts {
                proposal_title: Some(&row.title),
                task_title: Some(task_title.as_str()),
                ..RunTitleParts::default()
            });
            Ok((
                QueuedRunSubject::Proposal {
                    proposal,
                    version: row.current_version,
                    task: row.task,
                    task_title: task_title.as_str().to_owned(),
                },
                title,
            ))
        }
        QueueItem::Batch(batch) => {
            let mut members = batches::members(&mut *read, batch).await?;
            members.retain(|member| member.release == Some(MemberRelease::Submitted));
            members.sort_by_key(|member| member.position);
            let mut titles = Vec::with_capacity(members.len());
            for member in members {
                if let Some(row) = reviews::get_proposal(&mut *read, member.proposal).await? {
                    titles.push(row.title);
                }
            }
            let title = run_title(&RunTitleParts {
                batch_titles: &titles,
                ..RunTitleParts::default()
            });
            Ok((QueuedRunSubject::Batch(batch), title))
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn p(number: u32) -> QueueItem {
        QueueItem::Proposal(ProposalId::from_number(number).unwrap())
    }

    fn run(number: u32) -> CheckRunId {
        CheckRunId::from_number(number).unwrap()
    }

    fn place(position: u32, ahead: Option<QueueItem>) -> QueuePlace {
        QueuePlace {
            position,
            integrating_now: false,
            ahead,
            estimated_start: None,
        }
    }

    #[test]
    fn a_place_waits_behind_the_run_only_when_the_run_is_next() {
        assert_eq!(place_wait(&place(1, None), None, None), QueuedWait::Next);
        assert_eq!(
            place_wait(&place(1, None), Some(run(4)), None),
            QueuedWait::BehindRun(run(4)),
            "a run outside the queue goes first"
        );
        assert_eq!(
            place_wait(&place(2, Some(p(1))), Some(run(4)), Some(p(1))),
            QueuedWait::BehindRun(run(4)),
            "the item ahead is the one that integrates now"
        );
        assert_eq!(
            place_wait(&place(3, Some(p(2))), Some(run(4)), Some(p(1))),
            QueuedWait::BehindQueue
        );
        assert_eq!(
            place_wait(&place(2, Some(p(1))), None, None),
            QueuedWait::BehindQueue
        );
    }

    #[test]
    fn turns_give_one_waiting_place_per_item() {
        let batch = ReviewBatchId::from_number(2).unwrap();
        let id = |number| ProposalId::from_number(number).unwrap();
        let running = QueuePlace {
            integrating_now: true,
            ..place(1, None)
        };
        let proposals = vec![
            (
                id(1),
                QueueStanding::Queued {
                    place: running,
                    batch: None,
                },
            ),
            (
                id(3),
                QueueStanding::Queued {
                    place: place(3, Some(QueueItem::Batch(batch))),
                    batch: None,
                },
            ),
            (
                id(4),
                QueueStanding::Queued {
                    place: place(2, Some(p(1))),
                    batch: Some(batch),
                },
            ),
            (
                id(5),
                QueueStanding::Queued {
                    place: place(2, Some(p(1))),
                    batch: Some(batch),
                },
            ),
            (
                id(6),
                QueueStanding::Waits(super::super::super::WaitReason::NotApproved),
            ),
        ];
        let items: Vec<(QueueItem, u32)> = turns(&proposals)
            .into_iter()
            .map(|(item, place)| (item, place.position))
            .collect();
        assert_eq!(items, [(QueueItem::Batch(batch), 2), (p(3), 3)]);
    }

    #[test]
    fn subject_filters_admit_proposals_and_batches_as_the_store_does() {
        let batch = ReviewBatchId::from_number(2).unwrap();
        let proposal = ProposalId::from_number(1).unwrap();
        let none = RunFilter::default();
        assert!(admits_item(&none, p(1)));
        assert!(admits_item(&none, QueueItem::Batch(batch)));
        let by_proposal = RunFilter {
            proposal: Some(proposal),
            ..RunFilter::default()
        };
        assert!(admits_item(&by_proposal, p(1)));
        assert!(!admits_item(&by_proposal, p(2)));
        assert!(!admits_item(&by_proposal, QueueItem::Batch(batch)));
        let by_batch = RunFilter {
            batch: Some(batch),
            ..RunFilter::default()
        };
        assert!(!admits_item(&by_batch, p(1)));
        assert!(admits_item(&by_batch, QueueItem::Batch(batch)));
        let by_task = RunFilter {
            task: Some(TaskId::from_number(1).unwrap()),
            ..RunFilter::default()
        };
        assert!(!admits_item(&by_task, QueueItem::Batch(batch)));
    }
}
