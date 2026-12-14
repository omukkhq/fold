use fold_core::object::ObjectHash;
use fold_core::reviews::checks::{Purpose, RunState, Stage};
use fold_core::{
    CheckRunId, ProposalId, ReviewBatchId, RevisionId, TaskId, Timestamp, WorkspaceId,
};
use fold_store::Store;
use fold_store::reviews::checks::{self, CheckRunRow, NewCheckRun};
use fold_store::reviews::{self, IntegrationRecord, ProposalSummary};

use crate::common::{exec, open};

const COMMIT: &str = "0123456789abcdef0123456789abcdef01234567";

#[cfg(test)]
fn tree(byte: u8) -> ObjectHash {
    ObjectHash::from_bytes([byte; 32])
}

#[cfg(test)]
async fn seeded(statements: &[String]) -> (tempfile::TempDir, Store) {
    let (dir, _paths, store) = open().await;
    for statement in statements {
        exec(&store, statement).await.unwrap();
    }
    (dir, store)
}

/// Tasks `T-1` and `T-2` with task workspaces `ws-1` and `ws-2`, `P-1` v1 on tree 7 and `P-2` v1 on tree 8, both on `r1`, and the submitted batch `rb-1`.
#[cfg(test)]
fn run_seed() -> Vec<String> {
    let stats = r#"{"files_added":1,"files_modified":0,"files_deleted":0}"#;
    vec![
        "INSERT INTO agents (id, name, created_at) VALUES (1, 'backend', 0)".to_owned(),
        "INSERT INTO workers (id, agent_id, name, created_at) VALUES (1, 1, 'backend', 0)".to_owned(),
        "INSERT INTO tasks (id, number, title, created_by, created_at, updated_at) VALUES (1, 1, 'one', 'backend', 0, 0), (2, 2, 'two', 'backend', 0, 0)".to_owned(),
        "INSERT INTO revisions (id, number, hash, tree_hash, created_at) VALUES (1, 1, 'h1', 't1', 0)".to_owned(),
        "INSERT INTO workspaces (id, number, task_id, worker_id, kind, path, base_revision_id, state, created_at) VALUES (1, 1, 1, 1, 'task', 'ws/t-1', 1, 'active', 0), (2, 2, 2, 1, 'task', 'ws/t-2', 1, 'active', 0)".to_owned(),
        format!("INSERT INTO changesets (id, number, workspace_id, task_id, base_revision_id, tree_hash, message, stats, created_by, created_at) VALUES (1, 1, 1, 1, 1, 't2', 'm', '{stats}', 'backend', 0), (2, 2, 2, 2, 1, 't3', 'm', '{stats}', 'backend', 0)"),
        "INSERT INTO proposals (id, number, task_id, author_worker_id, title, created_at, updated_at) VALUES (1, 1, 1, 1, 'p', 0, 0), (2, 2, 2, 1, 'q', 0, 0)".to_owned(),
        format!("INSERT INTO proposal_versions (id, proposal_id, version, base_revision_id, tree_hash, head_changeset_id, created_by, created_at) VALUES (1, 1, 1, 1, '{}', 1, 'backend', 0), (2, 2, 1, 1, '{}', 2, 'backend', 0)", tree(7), tree(8)),
        "INSERT INTO review_batches (id, number, holder_worker_id, state, created_at, submitted_at) VALUES (1, 1, 1, 'submitted', 0, 5)".to_owned(),
    ]
}

#[cfg(test)]
fn run(number: u32, task: u32, tree_byte: u8) -> NewCheckRun<'static> {
    NewCheckRun {
        id: CheckRunId::from_number(number).unwrap(),
        stage: Stage::Proposal,
        purpose: Purpose::Check,
        task: TaskId::from_number(task),
        workspace: WorkspaceId::from_number(task),
        worker_id: Some(1),
        proposal: None,
        version: None,
        base: RevisionId::from_number(1).unwrap(),
        tree: tree(tree_byte),
        actor: "backend",
        title: None,
        evidence: None,
        intent: None,
        batch: None,
        changeset: None,
    }
}

#[cfg(test)]
fn integration(number: u32, task: u32, batch: Option<ReviewBatchId>) -> NewCheckRun<'static> {
    NewCheckRun {
        stage: Stage::Integration,
        purpose: Purpose::Integrate,
        workspace: None,
        worker_id: None,
        proposal: ProposalId::from_number(task),
        version: Some(1),
        actor: "fold",
        batch,
        ..run(number, task, 9)
    }
}

#[cfg(test)]
async fn add(store: &Store, new: &NewCheckRun<'_>, members: &[i64], ended: bool) {
    let at = Timestamp::from_millis(i64::from(new.id.number())).unwrap();
    store
        .write(async |tx| {
            checks::insert_run(tx, new, at).await?;
            if !members.is_empty() {
                checks::insert_run_members(tx, new.id, members).await?;
            }
            if ended {
                checks::finish_run(tx, new.id, RunState::Passed, None, at).await?;
            }
            Ok::<_, fold_store::StoreError>(())
        })
        .await
        .unwrap();
}

#[cfg(test)]
async fn stored(store: &Store, numbers: &[u32]) -> Vec<CheckRunRow> {
    let mut rows = Vec::new();
    for &number in numbers {
        let id = CheckRunId::from_number(number).unwrap();
        rows.push(checks::get_run(store.read(), id).await.unwrap().unwrap());
    }
    rows
}

/// The runs of a version are the ended proposal-stage runs of its own task on its base and tree, its own integration runs and the batch runs that list it as a member, newest first. A run of another task on the same base and tree, a run on another tree and a running run stay out, and a task number that does not exist reaches only the members list.
#[tokio::test]
async fn the_runs_of_a_version_come_from_its_task_its_integrations_and_its_batches() {
    let (_dir, store) = seeded(&run_seed()).await;
    add(&store, &run(1, 1, 7), &[], true).await;
    add(&store, &run(2, 1, 6), &[], true).await;
    add(&store, &integration(3, 1, None), &[], true).await;
    let batch = ReviewBatchId::from_number(1);
    add(&store, &integration(4, 2, batch), &[1, 2], true).await;
    add(&store, &run(5, 2, 7), &[], true).await;
    add(&store, &run(6, 1, 7), &[], false).await;

    let p1 = ProposalId::from_number(1).unwrap();
    let p2 = ProposalId::from_number(2).unwrap();
    let of = async |task: u32, proposal: ProposalId| {
        checks::runs_of_version(
            store.read(),
            TaskId::from_number(task).unwrap(),
            proposal,
            1,
        )
        .await
        .unwrap()
    };
    assert_eq!(of(1, p1).await, stored(&store, &[4, 3, 1]).await);
    assert_eq!(of(2, p2).await, stored(&store, &[4]).await);
    assert_eq!(
        of(9, p1).await,
        stored(&store, &[4]).await,
        "an unknown task reaches only the batch run"
    );
}

/// Tasks `T-1` to `T-4`. `P-1` is integrated by `i-1` into `r2`, which has a Git commit; `P-2` has only the conflicted `i-2`; `P-3` has no integration; `T-4` has no proposal. The record integration `i-3` also points at `r2`.
#[cfg(test)]
fn summary_seed() -> Vec<String> {
    let stats = r#"{"files_added":1,"files_modified":2,"files_deleted":0}"#;
    vec![
        "INSERT INTO agents (id, name, created_at) VALUES (1, 'backend', 0)".to_owned(),
        "INSERT INTO workers (id, agent_id, name, created_at) VALUES (1, 1, 'backend', 0)".to_owned(),
        "INSERT INTO tasks (id, number, title, created_by, created_at, updated_at) VALUES (1, 1, 'one', 'backend', 0, 0), (2, 2, 'two', 'backend', 0, 0), (3, 3, 'three', 'backend', 0, 0), (4, 4, 'four', 'backend', 0, 0)".to_owned(),
        "INSERT INTO revisions (id, number, hash, tree_hash, created_at) VALUES (1, 1, 'h1', 't1', 0)".to_owned(),
        "INSERT INTO revisions (id, number, hash, tree_hash, parent_id, created_at) VALUES (2, 2, 'h2', 't2', 1, 9)".to_owned(),
        format!("INSERT INTO revision_commits (revision_id, branch, \"commit\", created_at) VALUES (2, 'main', '{COMMIT}', 9)"),
        "INSERT INTO workspaces (id, number, task_id, worker_id, kind, path, base_revision_id, state, created_at) VALUES (1, 1, 1, 1, 'task', 'ws/t-1', 1, 'active', 0), (2, 2, 2, 1, 'task', 'ws/t-2', 1, 'active', 0), (3, 3, 3, 1, 'task', 'ws/t-3', 1, 'active', 0)".to_owned(),
        format!("INSERT INTO changesets (id, number, workspace_id, task_id, base_revision_id, tree_hash, message, stats, created_by, created_at) VALUES (1, 1, 1, 1, 1, 't2', 'm', '{stats}', 'backend', 0), (2, 2, 2, 2, 1, 't3', 'm', '{stats}', 'backend', 0), (3, 3, 3, 3, 1, 't4', 'm', '{stats}', 'backend', 0)"),
        "INSERT INTO proposals (id, number, task_id, author_worker_id, title, state, created_at, updated_at) VALUES (1, 1, 1, 1, 'p', 'integrated', 0, 0), (2, 2, 2, 1, 'q', 'open', 0, 0), (3, 3, 3, 1, 'r', 'open', 0, 0)".to_owned(),
        "INSERT INTO proposal_versions (id, proposal_id, version, base_revision_id, tree_hash, head_changeset_id, created_by, created_at) VALUES (1, 1, 1, 1, 't2', 1, 'backend', 0), (2, 2, 1, 1, 't3', 2, 'backend', 0), (3, 3, 1, 1, 't4', 3, 'backend', 0)".to_owned(),
        "INSERT INTO integrations (number, kind, proposal_id, version_id, result, revision_id, actor, created_at) VALUES (1, 'proposal', 1, 1, 'succeeded', 2, 'review', 9)".to_owned(),
        "INSERT INTO integrations (number, kind, proposal_id, version_id, result, actor, created_at) VALUES (2, 'proposal', 2, 2, 'conflicted', 'fold', 10)".to_owned(),
        "INSERT INTO integrations (number, kind, result, revision_id, actor, created_at) VALUES (3, 'record', 'succeeded', 2, 'human:dev', 11)".to_owned(),
    ]
}

#[cfg(test)]
fn summary(number: u32, title: &str, integration: Option<IntegrationRecord>) -> ProposalSummary {
    ProposalSummary {
        id: ProposalId::from_number(number).unwrap(),
        task: TaskId::from_number(number).unwrap(),
        title: title.to_owned(),
        review_claim: None,
        files: 3,
        integrated: integration.is_some(),
        conflicted: false,
        checks_failed: false,
        version: 1,
        changes_checks_file: false,
        verdict: None,
        integration,
    }
}

/// Only a succeeded integration of the proposal itself gives a summary its integration record; a conflicted one, none at all, and an integration of another kind on the same revision give none.
#[tokio::test]
async fn a_summary_carries_only_the_succeeded_integration_of_its_own_proposal() {
    let (_dir, store) = seeded(&summary_seed()).await;
    let record = IntegrationRecord {
        revision: RevisionId::from_number(2).unwrap(),
        actor: "review".to_owned(),
        at: Timestamp::from_millis(9).unwrap(),
        commit: Some(COMMIT.to_owned()),
    };
    let mut conn = store.read().acquire().await.unwrap();
    assert_eq!(
        reviews::proposal_summaries(&mut conn, None).await.unwrap(),
        [
            summary(1, "p", Some(record)),
            summary(2, "q", None),
            summary(3, "r", None),
        ]
    );
    assert_eq!(
        reviews::proposal_summaries(&mut conn, TaskId::from_number(2))
            .await
            .unwrap(),
        [summary(2, "q", None)]
    );
}
