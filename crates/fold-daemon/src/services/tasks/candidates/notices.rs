use std::collections::BTreeSet;

use fold_core::{AddressedAs, HumanName, MessageBody, Recipient, Sender, Target, WorkerName};
use fold_store::tasks::candidates::{PlanCandidate, PlanDecision};
use fold_store::{StoreError, WriteTx, messages};

use super::{EventBuffer, FoldError, TaskError, invalid};
use crate::services::messages::plan_notice_in_tx;

pub(super) async fn stage(
    tx: &mut WriteTx,
    buffer: &mut EventBuffer,
    plan: &mut PlanCandidate,
    humans: &BTreeSet<HumanName>,
    supervised: bool,
) -> Result<(), TaskError> {
    if plan.thread.is_none() && (!supervised || humans.is_empty()) {
        return Ok(());
    }
    let author = WorkerName::parse(&plan.author).map_err(FoldError::from)?;
    if let Some(thread) = plan.thread {
        let discussion = messages::get(tx.conn(), thread).await?.filter(|m| {
            m.thread == thread
                && (matches!(&m.sender, Sender::Worker(from) if from == &author)
                    && m.recipients
                        .iter()
                        .any(|r| matches!(r.target, Target::Human(_)))
                    || matches!(m.sender, Sender::Human(_))
                        && m.recipients
                            .iter()
                            .any(|r| matches!(&r.target,Target::Worker(to) if to == &author)))
        });
        if discussion.is_none() {
            return Err(invalid("give the root message id of a discussion between main and a person in this project").into());
        }
    }
    if !supervised || humans.is_empty() {
        return Ok(());
    }
    let body = MessageBody::parse(format!(
        "Plan {} v{} awaits review. Open Plan reviews to inspect the exact tasks and decide. A message does not approve the plan.",
        plan.name, plan.version
    ))?;
    let recipients = humans
        .iter()
        .map(|name| Recipient {
            target: Target::Human(name.clone()),
            addressed_as: AddressedAs::Humans,
        })
        .collect();
    let thread = plan_notice_in_tx(
        tx,
        buffer,
        Some(&author),
        recipients,
        plan.thread,
        &body,
        plan.created_at,
    )
    .await
    .map_err(FoldError::from)?;
    plan.thread = Some(thread);
    Ok(())
}

pub(super) async fn decided(
    tx: &mut WriteTx,
    buffer: &mut EventBuffer,
    plan: &PlanCandidate,
    decision: &PlanDecision,
) -> Result<(), TaskError> {
    let author = WorkerName::parse(&plan.author)
        .map_err(|_| StoreError::Corrupt("plan_candidates.author"))?;
    let recipients = vec![Recipient {
        target: Target::Worker(author),
        addressed_as: AddressedAs::Agent,
    }];
    let outcome = if decision.action == "request_changes" {
        "returned for changes"
    } else {
        "approved and published"
    };
    let body = MessageBody::parse(format!(
        "Plan {} v{} was {outcome} by {}. Call get_plan_candidate for the decision and task mapping before continuing.",
        plan.name, plan.version, decision.actor
    ))?;
    plan_notice_in_tx(
        tx,
        buffer,
        None,
        recipients,
        plan.thread,
        &body,
        decision.at,
    )
    .await
    .map_err(FoldError::from)?;
    Ok(())
}
