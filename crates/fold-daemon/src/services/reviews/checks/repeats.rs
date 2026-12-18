use std::collections::BTreeSet;
use std::time::Duration;

use fold_core::events::types;
use fold_core::object::ObjectHash;
use fold_core::policy::{
    self, CHECK_FAILURE_BOUND, RepeatFinding, RunOutcome, Starter, failure_signature,
};
use fold_core::reviews::checks::{Purpose, RunReason, Stage};
use fold_core::{
    Actor, AddressedAs, AgentActor, CheckRunId, EventActor, FoldError, MessageBody, NewEvent,
    Recipient, RevisionId, Target, TaskId, Timestamp, WorkerName,
};
use fold_store::reviews::checks::{self, CheckRunRow};
use fold_store::{SqliteConnection, StoreError, WriteTx, agents};
use serde_json::json;

use super::{FLAKY_DAYS_DEFAULT, Verdict};
use crate::services::agents::workers::starter_in;
use crate::services::events::EventBuffer;
use crate::services::messages::send_from_fold_in_tx;
use crate::services::reviews::ReviewError;
use crate::services::workspaces::{stall_receivers_in, told_recipients};

/// The chain of identical failures of the task workspace of `task` on `base` with `tree` that reaches [`CHECK_FAILURE_BOUND`], by the rule of [`policy::repeated`]. The checks that failed flakily in the window of `list_flaky_checks` (its default days before `now`) never make one; they are read only once a chain is found, so a run without one reads no more than its own tree's runs.
pub(super) async fn repeated_failure(
    conn: &mut SqliteConnection,
    task: TaskId,
    base: RevisionId,
    tree: ObjectHash,
    now: Timestamp,
) -> Result<Option<RepeatFinding>, StoreError> {
    let outcomes: Vec<(CheckRunId, RunOutcome)> =
        checks::ended_tree_runs(&mut *conn, task, base, tree)
            .await?
            .into_iter()
            .map(|run| {
                let signature =
                    failure_signature(run.results.iter().map(|(name, required, outcome)| {
                        (Some(name.as_str()), *required, *outcome)
                    }));
                (run.run, RunOutcome::of(run.state, run.reason, signature))
            })
            .collect();
    if policy::repeated(&outcomes, &BTreeSet::new(), CHECK_FAILURE_BOUND).is_none() {
        return Ok(None);
    }
    let window = Duration::from_secs(u64::from(FLAKY_DAYS_DEFAULT) * 86_400);
    let since = now.checked_sub(window).unwrap_or(Timestamp::EPOCH);
    let flaky: BTreeSet<String> = checks::flaky_checks(&mut *conn, since)
        .await?
        .into_iter()
        .map(|flaky| flaky.check)
        .collect();
    Ok(policy::repeated(&outcomes, &flaky, CHECK_FAILURE_BOUND))
}

/// Refuses `actor`'s run of `tree`, by `run_checks`, `create_proposal` or `update_proposal`, on `base` in the task workspace of `task` with `checks_repeated_failure` while the newest runs of those files failed the same way [`CHECK_FAILURE_BOUND`] times, with the runs and the checks in the details.
pub(super) async fn refuse_repeated_failure(
    conn: &mut SqliteConnection,
    actor: &Actor,
    (task, base, tree): (TaskId, RevisionId, ObjectHash),
    now: Timestamp,
) -> Result<(), ReviewError> {
    let Some(finding) = repeated_failure(&mut *conn, task, base, tree, now).await? else {
        return Ok(());
    };
    let starter = starter_in(&mut *conn, actor).await?;
    policy::can_run_checks_again(&starter, Some(&finding)).map_err(|denied| {
        FoldError::from(denied).with_details([
            ("task", json!(task.to_string())),
            ("runs", json!(run_names(&finding.runs))),
            ("checks", json!(finding.checks)),
        ])
    })?;
    Ok(())
}

/// In the write that ends `run`: when the run failed on its checks and ends, with the runs before it, a chain of identical failures that reaches the bound, appends `checks.repeated_failure` with run ids and check names only, and tells the worker that asked for the run and then the agents [`stall_receivers_in`] names. [`refuse_repeated_failure`] refuses to start a run while such a chain stands, so a run that ends one is the first of its chain: mostly the second, or a later one when a check of the chain stopped counting as flaky during the run. A reviewer's fix or an integration run is no worker's retry of its own files.
pub(super) async fn tell_repeated_failure(
    tx: &mut WriteTx,
    buffer: &mut EventBuffer,
    run: &CheckRunRow,
    verdict: Verdict,
    now: Timestamp,
) -> Result<(), ReviewError> {
    let (Some(task), Some(worker)) = (run.task, run.worker.as_ref()) else {
        return Ok(());
    };
    if run.stage != Stage::Proposal
        || run.purpose == Purpose::ReviewFix
        || verdict.reason != Some(RunReason::CheckFailed)
    {
        return Ok(());
    }
    let Some(finding) = repeated_failure(tx.conn(), task, run.base, run.tree, now).await? else {
        return Ok(());
    };
    if finding.runs.last() != Some(&run.id) {
        return Ok(());
    }
    let mut event = NewEvent::new(types::CHECKS_REPEATED_FAILURE, EventActor::fold())?
        .task(task)
        .revision(run.base);
    if let Some(workspace) = run.workspace {
        event = event.workspace(workspace);
    }
    if let Some(proposal) = run.proposal {
        event = event.proposal(proposal);
    }
    let event = event.data(json!({
        "runs": run_names(&finding.runs),
        "checks": finding.checks,
        "count": finding.count,
    }))?;
    buffer.append(tx, &event, now).await?;
    let starter = worker_starter(tx.conn(), worker).await?;
    let next = policy::can_run_checks_again(&starter, Some(&finding))
        .err()
        .map(|denied| denied.hint());
    let runs = run_names(&finding.runs).join(", ");
    let checks = finding.checks.join(", ");
    let mut text = format!(
        "The checks of {task} failed the same way {} times in a row on the same files and base ({runs}): {checks}. fold refuses another run of these files by run_checks, create_proposal or update_proposal until the tracked files change or the workspace syncs onto a new base.",
        finding.count
    );
    if let Some(next) = next {
        text.push_str(&format!(" Next: {next}."));
    }
    let to_worker = Recipient {
        target: Target::Worker(worker.clone()),
        addressed_as: AddressedAs::Worker,
    };
    let links = (task, run.proposal);
    send_from_fold_in_tx(
        tx,
        buffer,
        vec![to_worker],
        links,
        &MessageBody::parse(text)?,
        now,
    )
    .await?;
    let agent = worker.agent();
    let receivers = stall_receivers_in(tx.conn(), &agent).await?;
    if receivers.is_empty() {
        return Ok(());
    }
    let text = format!(
        "The checks of {task} by @{agent} failed the same way {} times in a row on the same files and base ({runs}): {checks}. fold refuses another run of them until the files or the base change. Read the logs with get_check_run and help @{agent} find the cause.",
        finding.count
    );
    send_from_fold_in_tx(
        tx,
        buffer,
        told_recipients(&receivers),
        links,
        &MessageBody::parse(text)?,
        now,
    )
    .await?;
    Ok(())
}

/// The standing of the worker `worker` from its agent's tags and its worker process, as a command of that worker reads its own.
async fn worker_starter(
    conn: &mut SqliteConnection,
    worker: &WorkerName,
) -> Result<Starter, StoreError> {
    let agent = worker.agent();
    let tags = match agents::find_agent(&mut *conn, &agent).await? {
        Some(row) => agents::tags(&mut *conn, row.id).await?,
        None => Vec::new(),
    };
    let actor = Actor::Agent(AgentActor {
        agent,
        worker: worker.clone(),
        tags,
    });
    starter_in(conn, &actor).await
}

fn run_names(runs: &[CheckRunId]) -> Vec<String> {
    runs.iter().map(ToString::to_string).collect()
}
