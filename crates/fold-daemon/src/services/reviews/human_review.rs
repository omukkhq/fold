use fold_core::events::types;
use fold_core::policy::{self, MarkChange, PolicyDenied, UserWords};
use fold_core::reviews::{
    HumanReviewMark, changes_requested, counted_approval, deciding_approval,
    human_approval_standing, human_review_reason, main_approval,
};
use fold_core::status::ProposalFact;
use fold_core::{
    Actor, EventFilter, FoldError, HumanName, NewEvent, ProposalId, TaskId, TaskStatus, Timestamp,
    codes,
};
use fold_store::tasks::TaskRow;
use fold_store::{SqliteConnection, WriteTx};
use fold_store::{Store, StoreError, events, projects, reviews, tasks};
use serde_json::json;
use std::time::Duration;

use super::{ReviewError, ReviewService};
use crate::services::agents::starter_of;
use crate::services::events::EventBuffer;
use crate::services::messages::tell_review_decider_in_tx;
use crate::services::tasks::{task_in_main_area, task_not_found};

/// The most tasks one clear of the human review mark names, so the call stays one short transaction.
const MAX_CLEAR_TASKS: usize = 100;

/// An open proposal that is with the reviewer on a marked task whose current version an agent that decides reviews approved and no human the mark accepts approved.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AwaitingHumanReview {
    pub task: TaskId,
    pub proposal: ProposalId,
    /// The human the mark names; `None` when any human may approve.
    pub reviewer: Option<HumanName>,
    /// When the proposal started waiting: the later of the current version's creation and the last change of the mark.
    pub since: Timestamp,
}

impl ReviewService {
    /// Turns on the human review mark of an open task, or changes it when a human asks. A reviewer must be a human of the host registry. An agent repeating the mark changes nothing and appends no event. The mark never changes the task's status; it takes the task out of a review plan, since a marked proposal is reviewed alone.
    pub async fn require_human_review(
        &self,
        actor: &Actor,
        task: TaskId,
        reviewer: Option<HumanName>,
        reason: &str,
    ) -> Result<HumanReviewMark, ReviewError> {
        let reason = human_review_reason(reason)?;
        if let Some(name) = &reviewer {
            self.require_known(name).await?;
        }
        let now = self.clock.now();
        let mut buffer = EventBuffer::new();
        let mark = self
            .store
            .write(async |tx| {
                let row = open_task(tasks::fetch(tx.conn(), task).await?, task)?;
                let current = row.human_review;
                let change = policy::can_set_human_review(
                    actor,
                    current.as_ref(),
                    reviewer.as_ref(),
                    &reason,
                )
                .map_err(|denied| refusal(denied, task))?;
                if let (MarkChange::Unchanged, Some(current)) = (change, current) {
                    return Ok(current);
                }
                let mark = HumanReviewMark {
                    reviewer: reviewer.clone(),
                    reason: reason.clone(),
                    set_by: actor.event_actor(),
                };
                tasks::set_human_review(tx, task, &mark, now).await?;
                let event = NewEvent::new(types::TASK_HUMAN_REVIEW_SET, actor.event_actor())?
                    .task(task)
                    .data(json!({
                        "reviewer": mark.reviewer.as_ref().map(HumanName::as_str),
                        "reason": mark.reason,
                        "set_by": mark.set_by.as_str(),
                    }))?;
                buffer.append(tx, &event, now).await?;
                super::settle_plans(tx, &mut buffer, now).await?;
                Ok::<_, ReviewError>(mark)
            })
            .await?;
        self.bus.publish(buffer);
        Ok(mark)
    }

    /// Turns the marks of `tasks` off in one transaction: every mark clears, or none does. A human clears any mark; the main agent clears only with the user's `words` for this clear, read from its real supervised role, so a task worker or reviewer that carries the `main` tag is refused (`policy::can_clear_human_review`). Each cleared mark appends `task.human_review_cleared`, which keeps the reviewer and reason the mark had and, when given, the user's words. When a human clears the mark of a task of Main with an open proposal, fold tells the main agent in the same transaction that it may approve the proposal now; without one, `create_proposal` tells it. A task named twice is cleared once, and a task without a mark changes nothing and returns `None`. A Done or archived task refuses the whole call with `task_closed`.
    pub async fn clear_human_review(
        &self,
        actor: &Actor,
        tasks: &[TaskId],
        words: Option<&UserWords>,
    ) -> Result<Vec<(TaskId, Option<HumanReviewMark>)>, ReviewError> {
        let mut wanted = Vec::with_capacity(tasks.len());
        for task in tasks {
            if !wanted.contains(task) {
                wanted.push(*task);
            }
        }
        if wanted.is_empty() || wanted.len() > MAX_CLEAR_TASKS {
            return Err(FoldError::new(
                codes::INVALID_REQUEST,
                format!("name 1 to {MAX_CLEAR_TASKS} tasks to clear"),
            )
            .with_details([("field", json!("tasks"))])
            .with_hint("pass the tasks whose mark the user told you to clear, such as [\"T-12\"]")
            .into());
        }
        let now = self.clock.now();
        let mut buffer = EventBuffer::new();
        let cleared = self
            .store
            .write(async |tx| {
                let starter = starter_of(tx, actor).await?;
                policy::can_clear_human_review(&starter, words)
                    .map_err(|denied| refusal_of_many(denied, &wanted))?;
                let mut cleared = Vec::with_capacity(wanted.len());
                for &task in &wanted {
                    let row = open_task(tasks::fetch(tx.conn(), task).await?, task)?;
                    let Some(previous) = row.human_review else {
                        cleared.push((task, None));
                        continue;
                    };
                    tasks::clear_human_review(tx, task, now).await?;
                    let mut data = json!({
                        "reviewer": previous.reviewer.as_ref().map(HumanName::as_str),
                        "reason": previous.reason,
                    });
                    if let Some(words) = words {
                        data["user_words"] = json!(words.as_str());
                    }
                    let by = actor.event_actor();
                    let event = NewEvent::new(types::TASK_HUMAN_REVIEW_CLEARED, by.clone())?
                        .task(task)
                        .data(data)?;
                    buffer.append(tx, &event, now).await?;
                    if let Some(human) = by.human_name()
                        && task_in_main_area(tx.conn(), task).await?
                        && let Some(open) = reviews::open_for_task(tx.conn(), task).await?
                    {
                        tell_main_mark_cleared(tx, &mut buffer, task, open, human, now).await?;
                    }
                    cleared.push((task, Some(previous)));
                }
                Ok::<_, ReviewError>(cleared)
            })
            .await?;
        self.bus.publish(buffer);
        Ok(cleared)
    }

    /// The proposals that wait for a human, in proposal number order.
    pub async fn awaiting_human_review(&self) -> Result<Vec<AwaitingHumanReview>, ReviewError> {
        Ok(awaiting_human_review(&self.store).await?)
    }

    async fn require_known(&self, name: &HumanName) -> Result<(), ReviewError> {
        let known = match &self.registry {
            Some(registry) => projects::find_human(registry.read(), name).await?.is_some(),
            None => false,
        };
        if known {
            return Ok(());
        }
        Err(
            FoldError::new(codes::UNKNOWN_HUMAN, format!("{name} is not a known human"))
                .with_details([("reviewer", json!(name.as_str()))])
                .with_hint(
                    "a human is known once they have used the CLI or the web interface; leave the reviewer out to let any human approve",
                )
                .into(),
        )
    }
}

/// The open proposals on marked tasks that are with the reviewer and whose current version waits for the human: an agent that decides reviews approved it, or the task is in Main, which no review agent reviews, and no standing approval by a human the mark accepts exists on the version, nor, once such an agent approved it, one kept from an earlier version on a conflict-only one. A human sees a marked proposal once such an agent has approved it; the automatic integration counts the human's approval whenever it was given. Read in one transaction of `read`'s read pool. It decides the `human_review` attention kind, so clients derive nothing.
pub async fn awaiting_human_review(read: &Store) -> Result<Vec<AwaitingHumanReview>, StoreError> {
    let mut tx = read.read().begin().await?;
    let waiting = awaiting_human_review_in(&mut tx).await?;
    tx.commit().await?;
    Ok(waiting)
}

/// The open proposals whose current version waits for `human`'s review, in proposal number order: those of `waiting` whose mark names `human` or no one, as Needs you shows them to that human.
pub fn waiting_for(waiting: &[AwaitingHumanReview], human: &HumanName) -> Vec<ProposalId> {
    waiting
        .iter()
        .filter(|waiting| waiting.reviewer.as_ref().is_none_or(|named| named == human))
        .map(|waiting| waiting.proposal)
        .collect()
}

/// [`awaiting_human_review`] on `tx`, so a caller reads it inside a read transaction of its own.
pub async fn awaiting_human_review_in(
    tx: &mut SqliteConnection,
) -> Result<Vec<AwaitingHumanReview>, StoreError> {
    let marked = tasks::marked_open_proposals(&mut *tx).await?;
    let mut waiting = Vec::new();
    for row in marked {
        let facts = reviews::review_facts(&mut *tx, row.proposal, row.version).await?;
        let with_reviewer = ProposalFact::open(changes_requested(&facts), row.conflicted)
            == ProposalFact::WithReviewer;
        if !with_reviewer {
            continue;
        }
        let author = reviews::get_proposal(&mut *tx, row.proposal)
            .await?
            .ok_or(StoreError::Corrupt("proposals.number"))?
            .author
            .agent();
        let agent_approved = deciding_approval(&facts, &author);
        let agent_first = agent_approved || task_in_main_area(&mut *tx, row.task).await?;
        let for_human = agent_first && !human_approval_standing(Some(&row.mark), &facts, None);
        // On a task of Main no agent approves, so a human must approve the version even when the human review gate keeps an earlier approval.
        if !for_human
            || (agent_approved
                && reviews::human_approval_kept(&mut *tx, row.proposal, Some(&row.mark)).await?)
        {
            continue;
        }
        waiting.push(AwaitingHumanReview {
            task: row.task,
            proposal: row.proposal,
            reviewer: row.mark.reviewer,
            since: row
                .marked_at
                .map_or(row.version_at, |marked| marked.max(row.version_at)),
        });
    }
    Ok(waiting)
}

/// How long the current version of an unmarked proposal of a task of Main waits without a counted approval before [`awaiting_main_approval`] lists it. The main agent approves its own proposal right after it opens when the user said so, and a shorter wait would send the humans a notice for almost every proposal of Main.
pub const MAIN_APPROVAL_GRACE: Duration = Duration::from_secs(10 * 60);

/// The open proposals of tasks of Main without the human review mark that are with the reviewer and that no approval the integration counts stands on, once their current version has waited [`MAIN_APPROVAL_GRACE`] at `now`: the main agent approves them, or a human does. Each has no named reviewer and waits since its current version. Read in one transaction of `read`'s read pool, in proposal number order.
pub async fn awaiting_main_approval(
    read: &Store,
    now: Timestamp,
) -> Result<Vec<AwaitingHumanReview>, StoreError> {
    Ok(unapproved_main_proposals(read)
        .await?
        .into_iter()
        .filter(|(_, due)| *due <= now)
        .map(|(waiting, _)| waiting)
        .collect())
}

/// The earliest time after `after` at which [`awaiting_main_approval`] lists a proposal it does not list at `after`, as the proposals stand now: the end of the grace of the newest version of an unapproved proposal of Main. `None` when no proposal's grace ends after `after`.
pub async fn next_main_approval_due(
    read: &Store,
    after: Timestamp,
) -> Result<Option<Timestamp>, StoreError> {
    Ok(unapproved_main_proposals(read)
        .await?
        .into_iter()
        .map(|(_, due)| due)
        .filter(|due| *due > after)
        .min())
}

/// Each open proposal of a task of Main without the human review mark that is with the reviewer and that no counted approval stands on, with the time its grace ends. A grace end past the last timestamp is left out, as it never comes.
async fn unapproved_main_proposals(
    read: &Store,
) -> Result<Vec<(AwaitingHumanReview, Timestamp)>, StoreError> {
    let mut tx = read.read().begin().await?;
    let open = reviews::list_proposals(&mut *tx, Some(reviews::ProposalState::Open), None).await?;
    let mut waiting = Vec::new();
    for row in open {
        let with_reviewer =
            ProposalFact::open(row.changes_requested, row.conflicted || row.checks_failed)
                == ProposalFact::WithReviewer;
        if row.human_review.is_some()
            || !with_reviewer
            || !task_in_main_area(&mut tx, row.task).await?
        {
            continue;
        }
        let facts = reviews::review_facts(&mut *tx, row.id, row.current_version).await?;
        if main_approval(&facts) || counted_approval(&facts, &row.author.agent()) {
            continue;
        }
        let since = reviews::list_versions(&mut *tx, row.id)
            .await?
            .last()
            .map_or(row.created_at, |version| version.created_at);
        let Some(due) = since.checked_add(MAIN_APPROVAL_GRACE) else {
            continue;
        };
        waiting.push((
            AwaitingHumanReview {
                task: row.task,
                proposal: row.id,
                reviewer: None,
                since,
            },
            due,
        ));
    }
    tx.commit().await?;
    Ok(waiting)
}

/// Tells the main agent that `human` cleared the human review mark of the task of Main `task`, so the main agent approves `proposal` and fold integrates it. Nothing is sent when no agent holds the main tag. The caller publishes the buffer after the commit.
pub(super) async fn tell_main_mark_cleared(
    tx: &mut WriteTx,
    buffer: &mut EventBuffer,
    task: TaskId,
    proposal: ProposalId,
    human: &str,
    now: Timestamp,
) -> Result<(), ReviewError> {
    let text = cleared_text(human, task, proposal);
    tell_review_decider_in_tx(tx, buffer, task, proposal, text, true, now).await?;
    Ok(())
}

fn cleared_text(human: &str, task: TaskId, proposal: ProposalId) -> String {
    format!("{human} cleared the review mark of #{task}: approve #{proposal}")
}

/// The human who cleared the human review mark of `task` when no proposal of the task opened after that clear, so a proposal that opens now is told of it; `None` otherwise, and when the newest clear was not a human's. Read before the new proposal's own `proposal.opened`.
pub(super) async fn clear_since_last_proposal(
    conn: &mut SqliteConnection,
    task: TaskId,
) -> Result<Option<String>, StoreError> {
    let filter = EventFilter {
        types: vec![types::TASK_HUMAN_REVIEW_CLEARED, types::PROPOSAL_OPENED],
        task: Some(task),
        proposal: None,
    };
    let mut after = 0;
    let mut newest = None;
    loop {
        let page = events::read_after(&mut *conn, after, &filter, events::MAX_PAGE).await?;
        let full = page.len() == events::MAX_PAGE;
        let Some(last) = page.into_iter().last() else {
            break;
        };
        after = last.seq;
        newest = Some(last);
        if !full {
            break;
        }
    }
    Ok(newest
        .filter(|event| event.event_type == types::TASK_HUMAN_REVIEW_CLEARED)
        .and_then(|event| event.actor.human_name().map(str::to_owned)))
}

/// The task row of an open task: `task_not_found` when it does not exist and `task_closed` when it is Done or archived.
fn open_task(row: Option<TaskRow>, task: TaskId) -> Result<TaskRow, ReviewError> {
    let row = row.ok_or_else(|| task_not_found(task))?;
    let reason = if row.archived_at.is_some() {
        "archived"
    } else if row.status == TaskStatus::Done {
        "done"
    } else {
        return Ok(row);
    };
    Err(
        FoldError::new(codes::TASK_CLOSED, format!("{task} is {reason}"))
            .with_details([("reason", json!(reason)), ("task", json!(task))])
            .with_hint("a Done or archived task takes no human review mark")
            .into(),
    )
}

fn refusal(denied: PolicyDenied, task: TaskId) -> ReviewError {
    FoldError::from(denied)
        .with_details([("task", json!(task.to_string()))])
        .into()
}

/// [`refusal`] of a call that names `tasks`: one task is named as `task`, more as `tasks`.
fn refusal_of_many(denied: PolicyDenied, tasks: &[TaskId]) -> ReviewError {
    match tasks {
        [task] => refusal(denied, *task),
        _ => FoldError::from(denied)
            .with_details([("tasks", json!(tasks))])
            .into(),
    }
}
