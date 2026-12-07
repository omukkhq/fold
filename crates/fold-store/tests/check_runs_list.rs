use fold_core::object::ObjectHash;
use fold_core::reviews::checks::{Outcome, Purpose, RunReason, RunState, Stage};
use fold_core::{
    ChangesetId, CheckRunId, ProposalId, ReviewBatchId, RevisionId, TaskId, Timestamp, WorkspaceId,
};
use fold_store::reviews::batches;
use fold_store::reviews::checks::{
    self, NewCheckResult, NewCheckRun, QueuedSubject, QueuedWait, RUN_PAGE_DEFAULT, RUN_PAGE_MAX,
    RunFilter, run_page_limit,
};
use fold_store::{Store, StoreError};

use crate::common::{exec, open};

/// Tasks `T-1` and `T-2` with task workspaces `ws-1` and `ws-2` and proposals `P-1` and `P-2` with v1, the main workspace `ws-3` with its changeset `C-2`, and the submitted batch `rb-1`.
const SEED: &str = r#"
INSERT INTO agents (id, name, created_at) VALUES (1, 'backend', 0);
INSERT INTO workers (id, agent_id, name, created_at) VALUES (1, 1, 'backend', 0);
INSERT INTO tasks (id, number, title, created_by, created_at, updated_at) VALUES (1, 1, 'one', 'backend', 0, 0), (2, 2, 'two', 'backend', 0, 0);
INSERT INTO revisions (id, number, hash, tree_hash, created_at) VALUES (1, 1, 'h1', 't1', 0);
INSERT INTO workspaces (id, number, task_id, worker_id, kind, path, base_revision_id, state, created_at) VALUES (1, 1, 1, 1, 'task', 'ws/t-1', 1, 'active', 0), (2, 2, 2, 1, 'task', 'ws/t-2', 1, 'active', 0), (3, 3, NULL, 1, 'main', 'ws/main', 1, 'active', 0);
INSERT INTO changesets (id, number, workspace_id, task_id, base_revision_id, tree_hash, message, stats, created_by, created_at) VALUES (1, 1, 1, 1, 1, 't2', 'm', '{"files_added":1,"files_modified":0,"files_deleted":0}', 'backend', 0), (2, 2, 3, NULL, 1, 't3', 'm', '{"files_added":1,"files_modified":0,"files_deleted":0}', 'backend', 0);
INSERT INTO proposals (id, number, task_id, author_worker_id, title, created_at, updated_at) VALUES (1, 1, 1, 1, 'p', 0, 0), (2, 2, 2, 1, 'q', 0, 0);
INSERT INTO proposal_versions (id, proposal_id, version, base_revision_id, tree_hash, head_changeset_id, created_by, created_at) VALUES (1, 1, 1, 1, 't2', 1, 'backend', 0), (2, 2, 1, 1, 't2', 1, 'backend', 0);
INSERT INTO review_batches (id, number, holder_worker_id, state, created_at, submitted_at) VALUES (1, 1, 1, 'submitted', 0, 5);
"#;

#[cfg(test)]
async fn seeded() -> (tempfile::TempDir, Store) {
    let (dir, _paths, store) = open().await;
    for statement in SEED.lines().filter(|line| !line.is_empty()) {
        exec(&store, statement).await.unwrap();
    }
    (dir, store)
}

#[cfg(test)]
fn at(millis: i64) -> Timestamp {
    Timestamp::from_millis(millis).unwrap()
}

#[cfg(test)]
fn run_id(number: u32) -> CheckRunId {
    CheckRunId::from_number(number).unwrap()
}

#[cfg(test)]
fn task(number: u32) -> Option<TaskId> {
    TaskId::from_number(number)
}

#[cfg(test)]
fn proposal(number: u32) -> Option<ProposalId> {
    ProposalId::from_number(number)
}

#[cfg(test)]
fn base_run(number: u32) -> NewCheckRun<'static> {
    NewCheckRun {
        id: run_id(number),
        stage: Stage::Proposal,
        purpose: Purpose::Check,
        task: task(1),
        workspace: WorkspaceId::from_number(1),
        worker_id: Some(1),
        proposal: None,
        version: None,
        base: RevisionId::from_number(1).unwrap(),
        tree: ObjectHash::from_bytes([u8::try_from(number).unwrap(); 32]),
        actor: "backend",
        title: None,
        evidence: None,
        intent: None,
        batch: None,
        changeset: None,
    }
}

#[cfg(test)]
fn integration(number: u32, of: u32) -> NewCheckRun<'static> {
    NewCheckRun {
        stage: Stage::Integration,
        purpose: Purpose::Integrate,
        task: task(of),
        workspace: None,
        worker_id: None,
        proposal: proposal(of),
        version: Some(1),
        actor: "fold",
        ..base_run(number)
    }
}

#[cfg(test)]
async fn insert(store: &Store, new: &NewCheckRun<'_>) {
    store
        .write(async |tx| checks::insert_run(tx, new, at(1)).await)
        .await
        .unwrap();
}

#[cfg(test)]
async fn end(
    store: &Store,
    run: u32,
    state: RunState,
    results: &[(Option<&'static str>, Outcome)],
) {
    store
        .write(async |tx| {
            for (position, (check, outcome)) in results.iter().enumerate() {
                let result = NewCheckResult {
                    position: u32::try_from(position).unwrap(),
                    check: *check,
                    required: true,
                    outcome: *outcome,
                    exit_code: Some(i32::from(*outcome != Outcome::Passed)),
                    duration_ms: 1,
                    log: b"",
                    log_bytes: 0,
                };
                checks::insert_result(tx, run_id(run), &result).await?;
            }
            checks::finish_run(tx, run_id(run), state, Some(RunReason::CheckFailed), at(5)).await?;
            Ok::<_, StoreError>(())
        })
        .await
        .unwrap();
}

/// Six runs, oldest first: 1 a failed check of `T-1` (setup passed, `test` failed, `lint` timed out), 2 a passed check of `T-2`, 3 a failed integration of `P-1`, 4 a passed batch integration of `P-2`, 5 a passed direct change run of `C-2`, 6 a running review fix of `P-1`.
#[cfg(test)]
async fn with_runs() -> (tempfile::TempDir, Store) {
    let (dir, store) = seeded().await;
    insert(&store, &base_run(1)).await;
    end(
        &store,
        1,
        RunState::Failed,
        &[
            (None, Outcome::Passed),
            (Some("test"), Outcome::Failed),
            (Some("lint"), Outcome::TimedOut),
            (Some("fmt"), Outcome::Passed),
        ],
    )
    .await;
    insert(
        &store,
        &NewCheckRun {
            task: task(2),
            workspace: WorkspaceId::from_number(2),
            ..base_run(2)
        },
    )
    .await;
    end(
        &store,
        2,
        RunState::Passed,
        &[(Some("test"), Outcome::Passed)],
    )
    .await;
    insert(&store, &integration(3, 1)).await;
    end(
        &store,
        3,
        RunState::Failed,
        &[(Some("test"), Outcome::Failed)],
    )
    .await;
    insert(
        &store,
        &NewCheckRun {
            batch: ReviewBatchId::from_number(1),
            ..integration(4, 2)
        },
    )
    .await;
    end(
        &store,
        4,
        RunState::Passed,
        &[(Some("test"), Outcome::Passed)],
    )
    .await;
    insert(
        &store,
        &NewCheckRun {
            stage: Stage::Integration,
            purpose: Purpose::IntegrateDirect,
            task: None,
            workspace: None,
            worker_id: None,
            proposal: None,
            version: None,
            actor: "fold",
            changeset: ChangesetId::from_number(2),
            ..base_run(5)
        },
    )
    .await;
    end(&store, 5, RunState::Passed, &[]).await;
    insert(
        &store,
        &NewCheckRun {
            purpose: Purpose::ReviewFix,
            proposal: proposal(1),
            ..base_run(6)
        },
    )
    .await;
    (dir, store)
}

#[cfg(test)]
async fn numbers(store: &Store, filter: RunFilter) -> Vec<u32> {
    let page = checks::list_runs(store.read(), &filter, None, None)
        .await
        .unwrap();
    assert!(!page.has_more);
    page.runs
        .iter()
        .map(|listed| listed.run.id.number())
        .collect()
}

#[tokio::test]
async fn every_filter_narrows_the_page_and_they_combine() {
    let (_dir, store) = with_runs().await;
    assert_eq!(
        numbers(&store, RunFilter::default()).await,
        [6, 5, 4, 3, 2, 1]
    );
    let by = |filter: RunFilter| numbers(&store, filter);
    assert_eq!(
        by(RunFilter {
            state: Some(RunState::Failed),
            ..RunFilter::default()
        })
        .await,
        [3, 1]
    );
    assert_eq!(
        by(RunFilter {
            state: Some(RunState::Running),
            ..RunFilter::default()
        })
        .await,
        [6]
    );
    assert_eq!(
        by(RunFilter {
            stage: Some(Stage::Integration),
            ..RunFilter::default()
        })
        .await,
        [5, 4, 3]
    );
    assert_eq!(
        by(RunFilter {
            purpose: Some(Purpose::ReviewFix),
            ..RunFilter::default()
        })
        .await,
        [6]
    );
    assert_eq!(
        by(RunFilter {
            task: task(1),
            ..RunFilter::default()
        })
        .await,
        [6, 3, 1]
    );
    assert_eq!(
        by(RunFilter {
            proposal: proposal(2),
            ..RunFilter::default()
        })
        .await,
        [4]
    );
    assert_eq!(
        by(RunFilter {
            batch: ReviewBatchId::from_number(1),
            ..RunFilter::default()
        })
        .await,
        [4]
    );
    assert_eq!(
        by(RunFilter {
            task: task(1),
            state: Some(RunState::Failed),
            stage: Some(Stage::Integration),
            ..RunFilter::default()
        })
        .await,
        [3]
    );
    assert!(
        by(RunFilter {
            task: task(9),
            ..RunFilter::default()
        })
        .await
        .is_empty(),
        "a task with no runs or no row gives an empty page"
    );
}

#[tokio::test]
async fn a_changeset_filter_finds_the_run_of_a_direct_change() {
    let (_dir, store) = with_runs().await;
    let page = checks::list_runs(
        store.read(),
        &RunFilter {
            changeset: ChangesetId::from_number(2),
            ..RunFilter::default()
        },
        None,
        None,
    )
    .await
    .unwrap();
    assert_eq!(page.runs.len(), 1);
    let listed = &page.runs[0];
    assert_eq!(listed.run.id, run_id(5));
    assert_eq!(listed.run.purpose, Purpose::IntegrateDirect);
    assert_eq!(listed.run.task, None);
    assert_eq!(listed.run.changeset, ChangesetId::from_number(2));
    assert_eq!(listed.task_title, None);
    assert!(listed.failed_checks.is_empty());
}

#[tokio::test]
async fn a_row_names_its_task_title_and_its_failed_and_timed_out_checks_in_run_order() {
    let (_dir, store) = with_runs().await;
    let page = checks::list_runs(store.read(), &RunFilter::default(), None, None)
        .await
        .unwrap();
    let of = |number: u32| {
        page.runs
            .iter()
            .find(|listed| listed.run.id == run_id(number))
            .unwrap()
    };
    assert_eq!(of(1).failed_checks, ["test", "lint"]);
    assert_eq!(of(1).task_title.as_deref(), Some("one"));
    assert_eq!(of(2).failed_checks, Vec::<String>::new());
    assert_eq!(of(2).task_title.as_deref(), Some("two"));
    assert_eq!(of(3).failed_checks, ["test"]);
    assert_eq!(of(4).run.batch, ReviewBatchId::from_number(1));
    assert_eq!(of(4).run.proposal, proposal(2));
    assert_eq!(of(6).run.state, RunState::Running);
}

#[tokio::test]
async fn a_failed_setup_command_is_named_setup() {
    let (_dir, store) = seeded().await;
    insert(&store, &base_run(1)).await;
    end(&store, 1, RunState::Failed, &[(None, Outcome::Failed)]).await;
    let page = checks::list_runs(store.read(), &RunFilter::default(), None, None)
        .await
        .unwrap();
    assert_eq!(page.runs[0].failed_checks, ["setup"]);
}

#[tokio::test]
async fn paging_returns_every_run_exactly_once_across_a_page_boundary() {
    let (_dir, store) = with_runs().await;
    let mut seen = Vec::new();
    let mut before = None;
    let mut pages = 0;
    loop {
        let page = checks::list_runs(store.read(), &RunFilter::default(), before, Some(4))
            .await
            .unwrap();
        pages += 1;
        seen.extend(page.runs.iter().map(|listed| listed.run.id.number()));
        if !page.has_more {
            break;
        }
        assert_eq!(page.runs.len(), 4, "a page that has more is full");
        before = page.runs.last().map(|listed| listed.run.id);
    }
    assert_eq!(pages, 2);
    assert_eq!(seen, [6, 5, 4, 3, 2, 1]);

    let exact = checks::list_runs(store.read(), &RunFilter::default(), None, Some(6))
        .await
        .unwrap();
    assert!(!exact.has_more, "a full last page has nothing after it");
    let filtered = checks::list_runs(
        store.read(),
        &RunFilter {
            task: task(1),
            ..RunFilter::default()
        },
        Some(run_id(6)),
        Some(1),
    )
    .await
    .unwrap();
    let ids: Vec<_> = filtered
        .runs
        .iter()
        .map(|listed| listed.run.id.number())
        .collect();
    assert_eq!(ids, [3]);
    assert!(filtered.has_more, "run 1 is older and matches");
}

#[test]
fn the_page_size_defaults_to_fifty_and_is_clamped_to_two_hundred() {
    assert_eq!(run_page_limit(None), RUN_PAGE_DEFAULT);
    assert_eq!(RUN_PAGE_DEFAULT, 50);
    assert_eq!(run_page_limit(Some(0)), 1);
    assert_eq!(run_page_limit(Some(7)), 7);
    assert_eq!(run_page_limit(Some(10_000)), RUN_PAGE_MAX);
    assert_eq!(RUN_PAGE_MAX, 200);
}

#[tokio::test]
async fn a_page_never_holds_more_than_the_maximum() {
    let (_dir, store) = seeded().await;
    exec(
        &store,
        "WITH RECURSIVE n(i) AS (SELECT 1 UNION ALL SELECT i + 1 FROM n WHERE i < 250)
         INSERT INTO check_runs (number, stage, purpose, task_id, workspace_id, worker_id, base_revision_id, tree_hash, actor, created_at, state, finished_at)
         SELECT i, 'proposal', 'check', 1, 1, 1, 1, printf('%064d', i), 'backend', 0, 'passed', 1 FROM n",
    )
    .await
    .unwrap();
    let page = checks::list_runs(store.read(), &RunFilter::default(), None, Some(9999))
        .await
        .unwrap();
    assert_eq!(page.runs.len(), 200);
    assert!(page.has_more);
    assert_eq!(page.runs[0].run.id, run_id(250));
}

#[cfg(test)]
async fn request(store: &Store, proposal: u32) {
    let id = ProposalId::from_number(proposal).unwrap();
    store
        .write(async |tx| {
            checks::insert_integration_request(tx, id, 1, None, "human:ana", at(1)).await
        })
        .await
        .unwrap();
}

#[cfg(test)]
fn label(subject: &QueuedSubject) -> String {
    match subject {
        QueuedSubject::Proposal { proposal, .. } => proposal.to_string(),
        QueuedSubject::Batch(batch) => batch.to_string(),
    }
}

#[cfg(test)]
async fn request_at(store: &Store, proposal: u32, millis: i64) {
    let id = ProposalId::from_number(proposal).unwrap();
    store
        .write(async |tx| {
            checks::insert_integration_request(tx, id, 1, None, "human:ana", at(millis)).await
        })
        .await
        .unwrap();
}

#[cfg(test)]
async fn batch_request_at(store: &Store, millis: i64) {
    store
        .write(async |tx| {
            batches::insert_batch_request(
                tx,
                ReviewBatchId::from_number(1).unwrap(),
                "human:bo",
                at(millis),
            )
            .await
        })
        .await
        .unwrap();
}

#[cfg(test)]
async fn queued(
    store: &Store,
    filter: RunFilter,
    before: Option<CheckRunId>,
) -> Vec<(String, u32, QueuedWait)> {
    checks::list_runs(store.read(), &filter, before, None)
        .await
        .unwrap()
        .queued
        .iter()
        .map(|row| (label(&row.subject), row.position, row.wait))
        .collect()
}

#[tokio::test]
async fn waiting_integrations_with_no_run_come_with_the_first_page() {
    let (_dir, store) = seeded().await;
    request(&store, 1).await;
    request(&store, 2).await;
    let page = checks::list_runs(store.read(), &RunFilter::default(), None, None)
        .await
        .unwrap();
    assert!(page.runs.is_empty());
    assert_eq!(page.queued.len(), 2);
    assert_eq!(
        page.queued[0].subject,
        QueuedSubject::Proposal {
            proposal: proposal(1).unwrap(),
            version: 1,
            task: task(1).unwrap(),
            task_title: "one".to_string(),
        }
    );
    assert_eq!(page.queued[0].actor, "human:ana");
    assert_eq!(page.queued[0].requested_at, at(1));
    assert_eq!(
        queued(&store, RunFilter::default(), None).await,
        [
            ("P-1".to_string(), 1, QueuedWait::Next),
            ("P-2".to_string(), 2, QueuedWait::BehindQueue)
        ]
    );
    assert!(
        queued(&store, RunFilter::default(), Some(run_id(9)))
            .await
            .is_empty(),
        "only the first page lists the queue"
    );
}

#[tokio::test]
async fn a_queued_row_follows_the_filters_that_have_a_meaning_for_it() {
    let (_dir, store) = seeded().await;
    request(&store, 1).await;
    request(&store, 2).await;
    let only = |number: u32| {
        vec![(
            format!("P-{number}"),
            if number == 1 { 1 } else { 2 },
            if number == 1 {
                QueuedWait::Next
            } else {
                QueuedWait::BehindQueue
            },
        )]
    };
    assert_eq!(
        queued(
            &store,
            RunFilter {
                task: task(2),
                ..RunFilter::default()
            },
            None
        )
        .await,
        only(2)
    );
    assert_eq!(
        queued(
            &store,
            RunFilter {
                proposal: proposal(1),
                ..RunFilter::default()
            },
            None
        )
        .await,
        only(1)
    );
    assert_eq!(
        queued(
            &store,
            RunFilter {
                stage: Some(Stage::Integration),
                purpose: Some(Purpose::Integrate),
                ..RunFilter::default()
            },
            None
        )
        .await
        .len(),
        2
    );
    for excluded in [
        RunFilter {
            state: Some(RunState::Failed),
            ..RunFilter::default()
        },
        RunFilter {
            state: Some(RunState::Running),
            ..RunFilter::default()
        },
        RunFilter {
            stage: Some(Stage::Proposal),
            ..RunFilter::default()
        },
        RunFilter {
            purpose: Some(Purpose::IntegrateDirect),
            ..RunFilter::default()
        },
        RunFilter {
            changeset: ChangesetId::from_number(2),
            ..RunFilter::default()
        },
        RunFilter {
            batch: ReviewBatchId::from_number(1),
            ..RunFilter::default()
        },
    ] {
        assert!(
            queued(&store, excluded, None).await.is_empty(),
            "{excluded:?}"
        );
    }
}

#[tokio::test]
async fn a_request_with_a_running_run_is_a_run_and_the_others_wait_behind_it() {
    let (_dir, store) = seeded().await;
    request(&store, 1).await;
    request(&store, 2).await;
    insert(&store, &integration(1, 2)).await;
    let page = checks::list_runs(store.read(), &RunFilter::default(), None, None)
        .await
        .unwrap();
    assert_eq!(page.runs.len(), 1);
    assert_eq!(page.runs[0].run.state, RunState::Running);
    assert_eq!(
        queued(&store, RunFilter::default(), None).await,
        [("P-1".to_string(), 1, QueuedWait::BehindRun(run_id(1)))],
        "P-2 has its run, so only P-1 waits"
    );
}

#[tokio::test]
async fn a_queue_held_by_main_names_that_reason() {
    let (_dir, store) = seeded().await;
    request(&store, 1).await;
    exec(
        &store,
        "INSERT INTO refs (name, revision_id) VALUES ('main', 1)",
    )
    .await
    .unwrap();
    exec(
        &store,
        r#"INSERT INTO events (type, actor, revision_id, data, created_at) VALUES ('integration.held', 'fold', 1, '{"problem":"bad file"}', 3)"#,
    )
    .await
    .unwrap();
    assert_eq!(
        queued(&store, RunFilter::default(), None).await,
        [("P-1".to_string(), 1, QueuedWait::MainChecksInvalid)]
    );
}

#[tokio::test]
async fn a_batch_request_and_a_proposal_request_share_one_queue_in_the_order_they_were_made() {
    let (_dir, store) = seeded().await;
    request_at(&store, 1, 20).await;
    batch_request_at(&store, 10).await;
    request_at(&store, 2, 30).await;
    let all = queued(&store, RunFilter::default(), None).await;
    assert_eq!(
        all,
        [
            ("rb-1".to_string(), 1, QueuedWait::Next),
            ("P-1".to_string(), 2, QueuedWait::BehindQueue),
            ("P-2".to_string(), 3, QueuedWait::BehindQueue),
        ],
        "the batch request came first, so P-1 is not next"
    );
    let page = checks::list_runs(store.read(), &RunFilter::default(), None, None)
        .await
        .unwrap();
    assert_eq!(
        page.queued[0].subject,
        QueuedSubject::Batch(ReviewBatchId::from_number(1).unwrap())
    );
    assert_eq!(page.queued[0].actor, "human:bo");
    assert_eq!(page.queued[0].requested_at, at(10));
    let by_batch = RunFilter {
        batch: ReviewBatchId::from_number(1),
        ..RunFilter::default()
    };
    assert_eq!(
        queued(&store, by_batch, None).await,
        [("rb-1".to_string(), 1, QueuedWait::Next)],
        "the batch filter admits the request of its batch only"
    );
    assert_eq!(
        queued(
            &store,
            RunFilter {
                proposal: proposal(1),
                ..RunFilter::default()
            },
            None
        )
        .await,
        [("P-1".to_string(), 2, QueuedWait::BehindQueue)],
        "a proposal filter keeps the position over both kinds and drops the batch request"
    );
    assert_eq!(
        queued(
            &store,
            RunFilter {
                task: task(2),
                ..RunFilter::default()
            },
            None
        )
        .await
        .len(),
        1
    );
}

#[tokio::test]
async fn a_tie_in_time_puts_the_proposal_request_before_the_batch_request() {
    let (_dir, store) = seeded().await;
    batch_request_at(&store, 7).await;
    request_at(&store, 1, 7).await;
    assert_eq!(
        queued(&store, RunFilter::default(), None).await,
        [
            ("P-1".to_string(), 1, QueuedWait::Next),
            ("rb-1".to_string(), 2, QueuedWait::BehindQueue),
        ]
    );
}

#[tokio::test]
async fn a_running_batch_run_is_not_queued_and_the_other_requests_wait_behind_it() {
    let (_dir, store) = seeded().await;
    batch_request_at(&store, 10).await;
    request_at(&store, 1, 20).await;
    insert(
        &store,
        &NewCheckRun {
            batch: ReviewBatchId::from_number(1),
            ..integration(1, 2)
        },
    )
    .await;
    assert_eq!(
        queued(&store, RunFilter::default(), None).await,
        [("P-1".to_string(), 1, QueuedWait::BehindRun(run_id(1)))],
        "the batch request has its run"
    );
    assert!(
        queued(
            &store,
            RunFilter {
                batch: ReviewBatchId::from_number(1),
                ..RunFilter::default()
            },
            None
        )
        .await
        .is_empty()
    );
}
