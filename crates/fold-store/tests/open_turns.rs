#![cfg(test)]

use fold_store::reviews::open_turns;

use crate::common::{exec, open};

/// Five tasks, each with one open proposal: `P-1` clean, `P-2` only conflicting with main, `P-3` only failing its integration checks, `P-4` both, `P-5` closed. Every row last changed at 40 + its number.
const ROWS: &str = "
INSERT INTO agents (id, name, created_at) VALUES (1, 'author', 0);
INSERT INTO workers (id, agent_id, name, created_at) VALUES (1, 1, 'author', 0);
INSERT INTO tasks (id, number, title, created_by, created_at, updated_at) VALUES (1, 1, 'one', 'fold', 0, 0), (2, 2, 'two', 'fold', 0, 0), (3, 3, 'three', 'fold', 0, 0), (4, 4, 'four', 'fold', 0, 0), (5, 5, 'five', 'fold', 0, 0);
INSERT INTO revisions (id, number, hash, tree_hash, created_at) VALUES (1, 1, 'h1', 't1', 0);
INSERT INTO workspaces (id, number, task_id, worker_id, kind, path, base_revision_id, state, created_at) VALUES (1, 1, 1, 1, 'task', 'ws/t-1', 1, 'active', 0), (2, 2, 2, 1, 'task', 'ws/t-2', 1, 'active', 0), (3, 3, 3, 1, 'task', 'ws/t-3', 1, 'active', 0), (4, 4, 4, 1, 'task', 'ws/t-4', 1, 'active', 0), (5, 5, 5, 1, 'task', 'ws/t-5', 1, 'active', 0);
INSERT INTO changesets (id, number, workspace_id, task_id, base_revision_id, tree_hash, message, created_by, created_at) VALUES (1, 1, 1, 1, 1, 't2', 'm', 'author', 0), (2, 2, 2, 2, 1, 't2', 'm', 'author', 0), (3, 3, 3, 3, 1, 't2', 'm', 'author', 0), (4, 4, 4, 4, 1, 't2', 'm', 'author', 0), (5, 5, 5, 5, 1, 't2', 'm', 'author', 0);
INSERT INTO proposals (id, number, task_id, author_worker_id, title, state, close_reason, conflicted, checks_failed, created_at, updated_at) VALUES
  (1, 1, 1, 1, 'p', 'open', NULL, 0, 0, 0, 41),
  (2, 2, 2, 1, 'p', 'open', NULL, 1, 0, 0, 42),
  (3, 3, 3, 1, 'p', 'open', NULL, 0, 1, 0, 43),
  (4, 4, 4, 1, 'p', 'open', NULL, 1, 1, 0, 44),
  (5, 5, 5, 1, 'p', 'closed', 'withdrawn', 0, 1, 0, 45);
INSERT INTO proposal_versions (id, proposal_id, version, base_revision_id, tree_hash, head_changeset_id, created_by, created_at) VALUES (1, 1, 1, 1, 't2', 1, 'author', 5), (2, 2, 1, 1, 't2', 2, 'author', 5), (3, 3, 1, 1, 't2', 3, 'author', 5), (4, 4, 1, 1, 't2', 4, 'author', 5), (5, 5, 1, 1, 't2', 5, 'author', 5);
";

/// The task number and `flagged_at` of every open proposal.
async fn flags(store: &fold_store::Store) -> Vec<(u32, Option<i64>)> {
    let mut conn = store.read().acquire().await.unwrap();
    open_turns(&mut conn)
        .await
        .unwrap()
        .into_iter()
        .map(|turn| (turn.task.number(), turn.flagged_at.map(|at| at.as_millis())))
        .collect()
}

#[tokio::test]
async fn only_failed_integration_checks_flag_an_open_proposal_for_its_author() {
    let (_dir, _paths, store) = open().await;
    for statement in ROWS.split(";\n").filter(|part| !part.trim().is_empty()) {
        exec(&store, statement).await.unwrap();
    }
    assert_eq!(
        flags(&store).await,
        [(1, None), (2, None), (3, Some(43)), (4, Some(44))],
        "a conflict alone gives the author no turn, failed integration checks do, and a closed proposal is not listed"
    );
}
