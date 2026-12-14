#![cfg(test)]

use fold_core::{AgentName, ProposalId};
use fold_store::agents;
use fold_store::reviews::{self, EndedProposalsPage, ProposalState, RetiredState};
use fold_store::{Store, StoreError};
use sqlx::Row;

use crate::common::{exec, open};

const BASE: &str = "
INSERT INTO agents (id, name, created_at) VALUES (1, 'backend', 0);
INSERT INTO workers (id, agent_id, name, created_at) VALUES (1, 1, 'backend', 0);
INSERT INTO revisions (id, number, hash, tree_hash, created_at) VALUES (1, 1, 'h1', 't1', 0);
INSERT INTO tasks (id, number, title, created_by, created_at, updated_at) VALUES (1, 1, 'one', 'backend', 0, 0);
INSERT INTO workspaces (id, number, task_id, worker_id, kind, path, base_revision_id, state, created_at) VALUES (1, 1, 1, 1, 'task', 'ws/t-1', 1, 'active', 0);
INSERT INTO changesets (id, number, workspace_id, task_id, base_revision_id, tree_hash, message, created_by, created_at) VALUES (1, 1, 1, 1, 1, 't2', 'm', 'backend', 0);
";

/// The ended proposals of [`seed`] in the order of the page: closed_at descending, then number descending, the undated last.
const ORDER: [u32; 8] = [8, 3, 7, 10, 2, 1, 6, 4];

fn id(number: u32) -> ProposalId {
    ProposalId::from_number(number).unwrap()
}

/// One proposal per task, each with one version. Ties: P-1, P-2 and P-10 ended at 100, P-3 and P-8 at 300. P-4 and P-6 ended before `closed_at` existed. P-5 and P-9 are open.
async fn seed(store: &Store) {
    exec(store, BASE).await.unwrap();
    let proposals: [(u32, &str, Option<i64>); 10] = [
        (1, "integrated", Some(100)),
        (2, "closed", Some(100)),
        (3, "integrated", Some(300)),
        (4, "closed", None),
        (5, "open", None),
        (6, "integrated", None),
        (7, "integrated", Some(200)),
        (8, "closed", Some(300)),
        (9, "open", None),
        (10, "integrated", Some(100)),
    ];
    for (number, state, closed_at) in proposals {
        let reason = if state == "closed" { "'no'" } else { "NULL" };
        let closed_at = closed_at.map_or("NULL".to_owned(), |at| at.to_string());
        exec(
            store,
            &format!(
                "INSERT INTO tasks (id, number, title, created_by, created_at, updated_at) VALUES ({number}, {number}, 't', 'backend', 0, 0) ON CONFLICT DO NOTHING;
                 INSERT INTO proposals (id, number, task_id, author_worker_id, title, state, close_reason, created_at, updated_at, closed_at)
                   VALUES ({number}, {number}, {number}, 1, 'p', '{state}', {reason}, 0, 0, {closed_at});
                 INSERT INTO proposal_versions (proposal_id, version, base_revision_id, tree_hash, head_changeset_id, created_by, created_at)
                   VALUES ({number}, 1, 1, 't2', 1, 'backend', 0);"
            ),
        )
        .await
        .unwrap();
    }
}

async fn page(store: &Store, limit: u32, cursor: Option<u32>) -> EndedProposalsPage {
    let mut conn = store.read().acquire().await.unwrap();
    reviews::list_ended_proposals_page(&mut conn, limit, cursor.map(id))
        .await
        .unwrap()
}

async fn numbers(store: &Store, limit: u32, cursor: Option<u32>) -> Vec<u32> {
    match page(store, limit, cursor).await {
        EndedProposalsPage::Page(rows) => rows.iter().map(|row| row.id.number()).collect(),
        other => panic!("not a page: {other:?}"),
    }
}

/// Reads pages of `size` from the first, each after the last row of the one before, until one is empty.
async fn walk(store: &Store, size: u32) -> Vec<u32> {
    let mut seen = Vec::new();
    let mut cursor = None;
    loop {
        let next = numbers(store, size, cursor).await;
        let Some(last) = next.last() else {
            return seen;
        };
        cursor = Some(*last);
        seen.extend(next);
    }
}

#[tokio::test]
async fn the_first_page_is_every_ended_proposal_newest_first_with_the_undated_last() {
    let (_dir, _paths, store) = open().await;
    seed(&store).await;
    // Ties of closed_at order by number, descending; P-5 and P-9 are open and never come.
    assert_eq!(numbers(&store, 50, None).await, ORDER);
    assert_eq!(numbers(&store, 3, None).await, [8, 3, 7]);
    // A limit that ends inside the undated rows.
    assert_eq!(numbers(&store, 7, None).await, [8, 3, 7, 10, 2, 1, 6]);
}

#[tokio::test]
async fn a_page_row_is_the_row_the_full_read_gives() {
    let (_dir, _paths, store) = open().await;
    seed(&store).await;
    let EndedProposalsPage::Page(rows) = page(&store, 50, None).await else {
        panic!("not a page");
    };
    let all = reviews::list_proposals(store.read(), None, None)
        .await
        .unwrap();
    let expected: Vec<_> = ORDER
        .iter()
        .map(|number| all.iter().find(|row| row.id.number() == *number).unwrap())
        .cloned()
        .collect();
    assert_eq!(rows, expected);
    assert!(
        rows.iter()
            .all(|row| row.state != ProposalState::Open && row.current_version == 1)
    );
}

#[tokio::test]
async fn pages_joined_with_the_cursor_give_every_ended_proposal_once_in_order() {
    let (_dir, _paths, store) = open().await;
    seed(&store).await;
    for size in [1, 2, 3, 4, 5, 7, 8, 9, 50] {
        assert_eq!(walk(&store, size).await, ORDER, "pages of {size}");
    }
}

#[tokio::test]
async fn a_cursor_page_starts_strictly_after_the_cursor() {
    let (_dir, _paths, store) = open().await;
    seed(&store).await;
    // Inside a tie of closed_at: after P-10 come P-2 and P-1, not P-3.
    assert_eq!(numbers(&store, 50, Some(10)).await, [2, 1, 6, 4]);
    // The last dated row continues into the undated rows.
    assert_eq!(numbers(&store, 50, Some(1)).await, [6, 4]);
    assert_eq!(numbers(&store, 1, Some(1)).await, [6]);
    // An undated cursor gives only the undated rows below it.
    assert_eq!(numbers(&store, 50, Some(6)).await, [4]);
    assert_eq!(numbers(&store, 50, Some(4)).await, Vec::<u32>::new());
    // The newest row has every other row after it.
    assert_eq!(numbers(&store, 50, Some(8)).await, ORDER[1..]);
}

#[tokio::test]
async fn a_proposal_that_ends_after_the_first_page_does_not_come_again() {
    let (_dir, _paths, store) = open().await;
    seed(&store).await;
    let first = numbers(&store, 3, None).await;
    assert_eq!(first, [8, 3, 7]);
    // P-5 and P-9 end now, newer than every row of page 1; P-4 stays undated.
    exec(
        &store,
        "UPDATE proposals SET state = 'integrated', closed_at = 400 WHERE number = 5;
         UPDATE proposals SET state = 'closed', close_reason = 'no', closed_at = 100 WHERE number = 9;",
    )
    .await
    .unwrap();
    let mut joined = first;
    let mut cursor = Some(7);
    loop {
        let next = numbers(&store, 3, cursor).await;
        let Some(last) = next.last() else { break };
        cursor = Some(*last);
        joined.extend(next);
    }
    // P-5 is not repeated and P-9, which ended at a time inside the pages still to come, appears once in its place; no row twice.
    assert!(!joined.contains(&5));
    assert_eq!(joined, [8, 3, 7, 10, 9, 2, 1, 6, 4]);
    let mut sorted = joined.clone();
    sorted.sort_unstable();
    sorted.dedup();
    assert_eq!(sorted.len(), joined.len());
    // A new first page shows the proposal that ended.
    assert_eq!(numbers(&store, 2, None).await, [5, 8]);
}

#[tokio::test]
async fn a_cursor_on_an_open_or_missing_proposal_is_reported() {
    let (_dir, _paths, store) = open().await;
    seed(&store).await;
    assert_eq!(
        page(&store, 5, Some(5)).await,
        EndedProposalsPage::CursorOpen
    );
    assert_eq!(
        page(&store, 5, Some(77)).await,
        EndedProposalsPage::CursorMissing
    );
    // The cursor is checked before the limit.
    assert_eq!(
        page(&store, 0, Some(9)).await,
        EndedProposalsPage::CursorOpen
    );
    assert_eq!(
        page(&store, 0, Some(77)).await,
        EndedProposalsPage::CursorMissing
    );
}

#[tokio::test]
async fn limit_zero_and_an_empty_project_give_an_empty_page() {
    let (_dir, _paths, store) = open().await;
    assert_eq!(numbers(&store, 10, None).await, Vec::<u32>::new());
    assert_eq!(numbers(&store, 0, None).await, Vec::<u32>::new());
    assert_eq!(
        page(&store, 10, Some(1)).await,
        EndedProposalsPage::CursorMissing
    );
    seed(&store).await;
    assert_eq!(numbers(&store, 0, None).await, Vec::<u32>::new());
    assert_eq!(numbers(&store, 0, Some(3)).await, Vec::<u32>::new());
}

#[tokio::test]
async fn the_page_reads_walk_the_ended_proposals_index() {
    let (_dir, _paths, store) = open().await;
    seed(&store).await;
    let joins = "FROM proposals p JOIN tasks t ON t.id = p.task_id JOIN workers w ON w.id = p.author_worker_id";
    let first = plan(
        &store,
        &format!(
            "SELECT p.number {joins} WHERE p.state IN ('integrated', 'closed') AND p.closed_at IS NOT NULL
             ORDER BY p.closed_at DESC, p.number DESC LIMIT 50"
        ),
    )
    .await;
    let dated = plan(
        &store,
        &format!(
            "SELECT p.number {joins} WHERE p.state IN ('integrated', 'closed') AND (p.closed_at, p.number) < (200, 7)
             ORDER BY p.closed_at DESC, p.number DESC LIMIT 3"
        ),
    )
    .await;
    let undated = plan(
        &store,
        &format!(
            "SELECT p.number {joins} WHERE p.state IN ('integrated', 'closed') AND p.closed_at IS NULL AND p.number < 6
             ORDER BY p.number DESC LIMIT 3"
        ),
    )
    .await;
    println!("first: {first}\ndated: {dated}\nundated: {undated}");
    for plan in [&first, &dated, &undated] {
        assert!(plan.contains("proposals_ended_closed_at"), "{plan}");
        assert!(!plan.contains("SCAN p"), "{plan}");
        assert!(!plan.contains("USE TEMP B-TREE FOR ORDER BY"), "{plan}");
    }
}

/// The integrated proposals of [`seed`] in the order of the page, and the closed ones.
const INTEGRATED: [u32; 5] = [3, 7, 10, 1, 6];
const CLOSED: [u32; 3] = [8, 2, 4];

const STATES: [(RetiredState, &[u32]); 2] = [
    (RetiredState::Integrated, &INTEGRATED),
    (RetiredState::Closed, &CLOSED),
];

async fn page_in(
    store: &Store,
    state: Option<RetiredState>,
    limit: u32,
    cursor: Option<u32>,
) -> EndedProposalsPage {
    let mut conn = store.read().acquire().await.unwrap();
    reviews::list_ended_proposals_page_in(&mut conn, state, limit, cursor.map(id))
        .await
        .unwrap()
}

async fn numbers_in(
    store: &Store,
    state: RetiredState,
    limit: u32,
    cursor: Option<u32>,
) -> Vec<u32> {
    match page_in(store, Some(state), limit, cursor).await {
        EndedProposalsPage::Page(rows) => {
            assert!(
                rows.iter().all(|row| row.state.as_str() == state.as_str()),
                "a row of the other state"
            );
            rows.iter().map(|row| row.id.number()).collect()
        }
        other => panic!("not a page: {other:?}"),
    }
}

#[tokio::test]
async fn no_filter_gives_the_unfiltered_page() {
    let (_dir, _paths, store) = open().await;
    seed(&store).await;
    for (limit, cursor) in [(50, None), (3, None), (50, Some(10)), (2, Some(6))] {
        assert_eq!(
            page_in(&store, None, limit, cursor).await,
            page(&store, limit, cursor).await
        );
    }
}

#[tokio::test]
async fn a_filtered_page_holds_only_its_state_in_the_order_of_the_page() {
    let (_dir, _paths, store) = open().await;
    seed(&store).await;
    for (state, expected) in STATES {
        assert_eq!(numbers_in(&store, state, 50, None).await, expected);
        assert_eq!(numbers_in(&store, state, 2, None).await, expected[..2]);
        assert_eq!(
            numbers_in(&store, state, 3, None).await,
            expected[..3.min(expected.len())]
        );
    }
}

#[tokio::test]
async fn filtered_pages_joined_give_every_proposal_of_the_state_once_in_order() {
    let (_dir, _paths, store) = open().await;
    seed(&store).await;
    for (state, expected) in STATES {
        for size in [1, 2, 3, 4, 5, 8, 50] {
            let mut seen = Vec::new();
            let mut cursor = None;
            loop {
                let next = numbers_in(&store, state, size, cursor).await;
                let Some(last) = next.last() else { break };
                cursor = Some(*last);
                seen.extend(next);
            }
            assert_eq!(seen, expected, "{state:?} in pages of {size}");
        }
    }
}

#[tokio::test]
async fn a_filtered_page_after_a_cursor_of_either_state_starts_strictly_after_it() {
    let (_dir, _paths, store) = open().await;
    seed(&store).await;
    let integrated = RetiredState::Integrated;
    let closed = RetiredState::Closed;
    // Cursor of the same state, inside a tie of closed_at and at the undated rows.
    assert_eq!(numbers_in(&store, integrated, 50, Some(10)).await, [1, 6]);
    assert_eq!(
        numbers_in(&store, integrated, 50, Some(6)).await,
        Vec::<u32>::new()
    );
    assert_eq!(numbers_in(&store, closed, 50, Some(2)).await, [4]);
    // A closed cursor places an integrated page by its (closed_at, number): P-8 is (300, 8).
    assert_eq!(
        numbers_in(&store, integrated, 50, Some(8)).await,
        INTEGRATED
    );
    // P-2 is (100, 2): P-10 of the same closed_at sorts before it, P-1 after.
    assert_eq!(numbers_in(&store, integrated, 50, Some(2)).await, [1, 6]);
    // The undated closed P-4 has no integrated row after it.
    assert_eq!(
        numbers_in(&store, integrated, 50, Some(4)).await,
        Vec::<u32>::new()
    );
    // An integrated cursor places a closed page: P-3 is (300, 3), so P-8 (300, 8) is before it.
    assert_eq!(numbers_in(&store, closed, 50, Some(3)).await, [2, 4]);
    assert_eq!(numbers_in(&store, closed, 50, Some(7)).await, [2, 4]);
    // The undated integrated P-6 leaves the undated closed rows below it.
    assert_eq!(numbers_in(&store, closed, 50, Some(6)).await, [4]);
    assert_eq!(numbers_in(&store, closed, 50, Some(1)).await, [4]);
    assert_eq!(numbers_in(&store, closed, 1, Some(10)).await, [2]);
}

#[tokio::test]
async fn a_filtered_cursor_on_an_open_or_missing_proposal_is_reported_before_the_limit() {
    let (_dir, _paths, store) = open().await;
    seed(&store).await;
    for (state, _) in STATES {
        for limit in [0, 5] {
            assert_eq!(
                page_in(&store, Some(state), limit, Some(5)).await,
                EndedProposalsPage::CursorOpen
            );
            assert_eq!(
                page_in(&store, Some(state), limit, Some(77)).await,
                EndedProposalsPage::CursorMissing
            );
        }
    }
}

#[tokio::test]
async fn a_filtered_page_of_limit_zero_or_an_empty_project_is_empty() {
    let (_dir, _paths, store) = open().await;
    for (state, _) in STATES {
        assert_eq!(numbers_in(&store, state, 10, None).await, Vec::<u32>::new());
        assert_eq!(
            page_in(&store, Some(state), 10, Some(1)).await,
            EndedProposalsPage::CursorMissing
        );
    }
    seed(&store).await;
    for (state, _) in STATES {
        assert_eq!(numbers_in(&store, state, 0, None).await, Vec::<u32>::new());
        assert_eq!(
            numbers_in(&store, state, 0, Some(3)).await,
            Vec::<u32>::new()
        );
    }
}

#[tokio::test]
async fn the_filtered_page_reads_walk_the_state_index() {
    let (_dir, _paths, store) = open().await;
    seed(&store).await;
    let joins = "FROM proposals p JOIN tasks t ON t.id = p.task_id JOIN workers w ON w.id = p.author_worker_id";
    for state in ["integrated", "closed"] {
        let first = plan(
            &store,
            &format!(
                "SELECT p.number {joins} WHERE p.state = '{state}' AND p.closed_at IS NOT NULL
                 ORDER BY p.closed_at DESC, p.number DESC LIMIT 50"
            ),
        )
        .await;
        let dated = plan(
            &store,
            &format!(
                "SELECT p.number {joins} WHERE p.state = '{state}' AND (p.closed_at, p.number) < (200, 7)
                 ORDER BY p.closed_at DESC, p.number DESC LIMIT 3"
            ),
        )
        .await;
        let undated = plan(
            &store,
            &format!(
                "SELECT p.number {joins} WHERE p.state = '{state}' AND p.closed_at IS NULL AND p.number < 6
                 ORDER BY p.number DESC LIMIT 3"
            ),
        )
        .await;
        println!("{state} first: {first}\n{state} dated: {dated}\n{state} undated: {undated}");
        for plan in [&first, &dated, &undated] {
            assert!(
                plan.contains(&format!("proposals_{state}_closed_at")),
                "{plan}"
            );
            assert!(!plan.contains("proposals_ended_closed_at"), "{plan}");
            assert!(!plan.contains("SCAN p"), "{plan}");
            assert!(!plan.contains("USE TEMP B-TREE FOR ORDER BY"), "{plan}");
        }
    }
}

async fn plan(store: &Store, sql: &str) -> String {
    sqlx::query(sqlx::AssertSqlSafe(format!("EXPLAIN QUERY PLAN {sql}")))
        .fetch_all(store.read())
        .await
        .unwrap()
        .iter()
        .map(|row| row.get::<String, _>("detail"))
        .collect::<Vec<_>>()
        .join(" | ")
}

/// Worker processes 1 to 4 of agents `w-1` to `w-4`. Process 1 has sessions s1 and s2 (older first by id), process 2 has s3, process 3 has none, process 4 has s4.
const SESSIONS: &str = "
INSERT INTO agents (id, name, created_at) VALUES (1, 'w-1', 0), (2, 'w-2', 0), (3, 'w-3', 0), (4, 'w-4', 0);
INSERT INTO worker_processes (id, agent_id, role, area_id, session_id, state, started_by, started_at, stopped_at, idle_since) VALUES
 (1, 1, 'reviewer', NULL, 'c1', 'idle', 'main', 1, NULL, 9),
 (2, 2, 'reviewer', NULL, 'c2', 'idle', 'main', 2, NULL, 9),
 (3, 3, 'reviewer', NULL, 'c3', 'idle', 'main', 3, NULL, 9),
 (4, 4, 'reviewer', NULL, 'c4', 'idle', 'main', 4, NULL, 9);
INSERT INTO worker_previous_sessions (worker_process_id, session_id, reason, ended_at) VALUES
 (1, 's1', 'handoff', 10), (2, 's3', 'lost', 15), (1, 's2', 'requested', 20), (4, 's4', 'handoff', 30);
";

#[tokio::test]
async fn the_sessions_of_given_workers_equal_the_full_read_filtered_in_memory() {
    let (_dir, _paths, store) = open().await;
    exec(&store, SESSIONS).await.unwrap();
    let full = agents::previous_sessions(store.read()).await.unwrap();
    assert_eq!(full.len(), 3);
    let name = |worker: i64| AgentName::parse(&format!("w-{worker}")).unwrap();
    let cases: [&[i64]; 7] = [
        &[1],
        &[1, 2],
        &[2, 4],
        &[3],
        &[1, 2, 3, 4],
        &[1, 1, 2],
        &[1, 99],
    ];
    for ids in cases {
        let expected: std::collections::HashMap<_, _> = full
            .iter()
            .filter(|(agent, _)| ids.iter().any(|worker| name(*worker) == **agent))
            .map(|(agent, rows)| (agent.clone(), rows.clone()))
            .collect();
        let read = agents::previous_sessions_of(store.read(), ids)
            .await
            .unwrap();
        assert_eq!(read, expected, "{ids:?}");
    }
    // A worker with sessions keeps them in order; a worker with none gives no entry.
    let one = agents::previous_sessions_of(store.read(), &[1, 3])
        .await
        .unwrap();
    assert_eq!(one.len(), 1);
    let sessions: Vec<&str> = one[&name(1)]
        .iter()
        .map(|row| row.session_id.as_str())
        .collect();
    assert_eq!(sessions, ["s1", "s2"]);
}

#[tokio::test]
async fn an_empty_list_reads_nothing() {
    let (_dir, _paths, store) = open().await;
    exec(&store, SESSIONS).await.unwrap();
    // A closed pool would fail any statement, so the read cannot have run one.
    store.read().close().await;
    let none = agents::previous_sessions_of(store.read(), &[])
        .await
        .unwrap();
    assert!(none.is_empty());
    let error: StoreError = agents::previous_sessions_of(store.read(), &[1])
        .await
        .unwrap_err();
    assert!(matches!(error, StoreError::Database(_)), "{error:?}");
}

#[tokio::test]
async fn the_filtered_sessions_read_uses_the_worker_index() {
    let (_dir, _paths, store) = open().await;
    exec(&store, SESSIONS).await.unwrap();
    let plan = plan(
        &store,
        "SELECT g.name, s.session_id, s.reason, s.ended_at
         FROM worker_previous_sessions s
         JOIN worker_processes w ON w.id = s.worker_process_id
         JOIN agents g ON g.id = w.agent_id
         WHERE s.worker_process_id IN (SELECT value FROM json_each('[1,2]'))
         ORDER BY s.id",
    )
    .await;
    println!("sessions: {plan}");
    assert!(plan.contains("worker_previous_sessions_worker"), "{plan}");
    assert!(!plan.contains("SCAN s"), "{plan}");
}
