#![cfg(test)]

use fold_core::merge::{ConflictReport, ReportFile, ReportKind, ReportTrees};
use fold_core::object::ObjectHash;
use fold_core::tasks::overlap::{ExpectedPath, expected_paths};
use fold_core::{ProposalId, RevisionId, TaskId, Timestamp, WorkspaceId};
use fold_store::tasks::{self, overlap_facts, set_expected_paths};
use fold_store::{Store, StoreError};

use crate::common::{count, exec, open};

/// Tasks T-1, T-2 and T-3; T-1 and T-2 with an implementation claim of `backend` taken at 100 and 200. T-1 has the open proposal P-1, whose v2 (conflict only) changes web/a.ts, and the live workspace ws-1 with a conflict at web/c.ts. P-2 of T-3 changed web/a.ts and web/b.ts, conflicted twice on web/a.ts and integrated at 1000 under a claim taken at 400.
const SEED: &str = "
INSERT INTO agents (id, name, created_at) VALUES (1, 'backend', 0);
INSERT INTO workers (id, agent_id, name, created_at) VALUES (1, 1, 'backend', 0);
INSERT INTO tasks (id, number, title, created_by, created_at, updated_at) VALUES (1, 1, 'one', 'backend', 0, 0), (2, 2, 'two', 'backend', 0, 0), (3, 3, 'three', 'backend', 0, 0);
INSERT INTO revisions (id, number, hash, tree_hash, created_at) VALUES (1, 1, 'h1', 't1', 0);
INSERT INTO revisions (id, number, hash, tree_hash, parent_id, created_at) VALUES (2, 2, 'h2', 't2', 1, 0), (3, 3, 'h3', 't3', 2, 0);
INSERT INTO refs (name, revision_id) VALUES ('main', 3);
INSERT INTO workspaces (id, number, task_id, worker_id, kind, path, base_revision_id, state, created_at) VALUES (1, 1, 1, 1, 'task', 'ws/t-1', 1, 'active', 0), (2, 2, 3, 1, 'task', 'ws/t-3', 1, 'archived', 0);
INSERT INTO workspace_conflicts (workspace_id, path, kind) VALUES (1, CAST('web/c.ts' AS BLOB), 'both_modified_text');
INSERT INTO changesets (id, number, workspace_id, task_id, base_revision_id, tree_hash, message, created_by, created_at) VALUES (1, 1, 1, 1, 1, 't2', 'm', 'backend', 0), (2, 2, 2, 3, 1, 't3', 'm', 'backend', 0);
INSERT INTO proposals (id, number, task_id, author_worker_id, title, created_at, updated_at) VALUES (1, 1, 1, 1, 'p', 300, 300);
INSERT INTO proposals (id, number, task_id, author_worker_id, title, state, created_at, updated_at) VALUES (2, 2, 3, 1, 'q', 'integrated', 500, 500);
INSERT INTO proposal_versions (id, proposal_id, version, base_revision_id, tree_hash, head_changeset_id, created_by, created_at, intent_summary, conflict_only) VALUES
    (1, 1, 1, 1, 't2', 1, 'backend', 300, 's', 0),
    (2, 1, 2, 1, 't2', 1, 'backend', 350, 's', 1),
    (3, 2, 1, 1, 't3', 2, 'backend', 500, 's', 0);
INSERT INTO proposal_intent_parts (id, version_id, position, name, does) VALUES (1, 1, 1, 'a', 'b'), (2, 2, 1, 'a', 'b'), (3, 3, 1, 'a', 'b');
INSERT INTO proposal_intent_files (part_id, version_id, position, path) VALUES
    (1, 1, 1, 'web/old.ts'),
    (2, 2, 1, 'web/a.ts'),
    (3, 3, 1, 'web/a.ts'),
    (3, 3, 2, 'web/b.ts');
INSERT INTO claims (kind, task_id, worker_id, acquired_at, renewed_at) VALUES ('implementation', 1, 1, 100, 100), ('implementation', 2, 1, 200, 200);
INSERT INTO claims (kind, task_id, worker_id, acquired_at, renewed_at, released_at) VALUES ('implementation', 3, 1, 400, 400, 1000);
";

fn task(number: u32) -> TaskId {
    TaskId::from_number(number).unwrap()
}

fn proposal(number: u32) -> ProposalId {
    ProposalId::from_number(number).unwrap()
}

fn report(number: u32, paths: &[&str]) -> String {
    let hash = ObjectHash::from_bytes([7; 32]);
    let report = ConflictReport {
        proposal: proposal(number),
        version: 1,
        base_revision: RevisionId::from_number(1).unwrap(),
        main_revision: RevisionId::from_number(1).unwrap(),
        trees: ReportTrees {
            base: hash,
            main: hash,
            version: hash,
        },
        files: paths
            .iter()
            .map(|path| ReportFile {
                path: (*path).to_owned(),
                kind: ReportKind::Text,
                base: None,
                main: None,
                version: None,
                hunks: Vec::new(),
            })
            .collect(),
    };
    serde_json::to_string(&report).unwrap().replace('\'', "''")
}

async fn seeded() -> (tempfile::TempDir, Store) {
    let (dir, _, store) = open().await;
    exec(&store, SEED).await.unwrap();
    let conflicted = report(2, &["web/a.ts"]);
    let refresh = report(1, &[]);
    exec(
        &store,
        &format!(
            "INSERT INTO integrations (number, kind, proposal_id, version_id, result, report, actor, created_at) VALUES
                (1, 'proposal', 2, 3, 'conflicted', '{conflicted}', 'fold', 600),
                (2, 'proposal', 2, 3, 'conflicted', '{conflicted}', 'fold', 700),
                (4, 'proposal', 1, 1, 'conflicted', '{refresh}', 'fold', 650),
                (5, 'proposal', 1, 1, 'conflicted', '{{\"files\": [{{\"path\": \"web/old.ts\"}}]}}', 'fold', 660)"
        ),
    )
    .await
    .unwrap();
    exec(
        &store,
        "INSERT INTO integrations (number, kind, proposal_id, version_id, result, actor, created_at) VALUES (3, 'proposal', 2, 3, 'succeeded', 'fold', 1000)",
    )
    .await
    .unwrap();
    (dir, store)
}

fn paths(values: &[&str]) -> Vec<ExpectedPath> {
    expected_paths(&values.iter().map(|v| (*v).to_owned()).collect::<Vec<_>>()).unwrap()
}

async fn stored(store: &Store, number: u32) -> Vec<String> {
    let mut conn = store.read().acquire().await.unwrap();
    tasks::expected_paths(&mut conn, task(number))
        .await
        .unwrap()
}

#[tokio::test]
async fn a_task_keeps_its_expected_paths_in_order_until_they_are_replaced() {
    let (_dir, _, store) = open().await;
    exec(&store, SEED).await.unwrap();
    store
        .write(async |tx| set_expected_paths(tx, task(2), &paths(&["web", "crates/core"])).await)
        .await
        .unwrap();
    assert_eq!(stored(&store, 2).await, ["web", "crates/core"]);
    store
        .write(async |tx| set_expected_paths(tx, task(2), &paths(&["docs"])).await)
        .await
        .unwrap();
    assert_eq!(stored(&store, 2).await, ["docs"]);
    store
        .write(async |tx| set_expected_paths(tx, task(2), &[]).await)
        .await
        .unwrap();
    assert!(stored(&store, 2).await.is_empty());
    let missing = store
        .write(async |tx| set_expected_paths(tx, task(9), &paths(&["web"])).await)
        .await
        .unwrap_err();
    assert!(matches!(missing, StoreError::Invalid(_)), "{missing:?}");
}

#[tokio::test]
async fn the_table_refuses_a_path_that_is_not_relative_and_goes_with_its_task() {
    let (_dir, _, store) = open().await;
    exec(&store, SEED).await.unwrap();
    for bad in ["", "/etc", "web/", "a//b"] {
        let error = exec(
            &store,
            &format!(
                "INSERT INTO task_expected_paths (task_id, position, path) VALUES (2, 1, '{bad}')"
            ),
        )
        .await
        .unwrap_err();
        assert!(
            error.to_string().contains("task_expected_paths_path_valid"),
            "{bad:?}: {error}"
        );
    }
    let over = exec(
        &store,
        "INSERT INTO task_expected_paths (task_id, position, path) VALUES (2, 21, 'web')",
    )
    .await
    .unwrap_err();
    assert!(
        over.to_string()
            .contains("task_expected_paths_position_range")
    );
    exec(
        &store,
        "INSERT INTO task_expected_paths (task_id, position, path) VALUES (2, 1, 'web')",
    )
    .await
    .unwrap();
    let twice = exec(
        &store,
        "INSERT INTO task_expected_paths (task_id, position, path) VALUES (2, 2, 'web')",
    )
    .await;
    assert!(twice.is_err());
    exec(
        &store,
        "DELETE FROM claims WHERE task_id = 2; DELETE FROM tasks WHERE id = 2",
    )
    .await
    .unwrap();
    assert_eq!(
        count(&store, "SELECT COUNT(*) FROM task_expected_paths").await,
        0
    );
}

#[tokio::test]
async fn the_overlap_facts_read_live_work_and_the_stored_history() {
    let (_dir, store) = seeded().await;
    store
        .write(async |tx| {
            set_expected_paths(tx, task(1), &paths(&["web"])).await?;
            set_expected_paths(tx, task(3), &paths(&["docs"])).await
        })
        .await
        .unwrap();
    let facts = overlap_facts(store.read(), 500).await.unwrap();
    let live: Vec<TaskId> = facts.live.iter().map(|a| a.task).collect();
    assert_eq!(live, [task(1), task(2)], "T-3's claim is released");
    let first = &facts.live[0];
    assert_eq!(first.since, Timestamp::from_millis(100).unwrap());
    assert_eq!(first.proposal, Some(proposal(1)));
    assert_eq!(first.workspace, Some(WorkspaceId::from_number(1).unwrap()));
    assert_eq!(
        first.behind,
        Some(2),
        "main moved two revisions past ws-1's base"
    );
    assert_eq!(first.expected, ["web"]);
    assert_eq!(
        first.recorded,
        ["web/a.ts", "web/c.ts"],
        "the newest version's files and the live workspace's conflicts"
    );
    let second = &facts.live[1];
    assert_eq!(second.proposal, None);
    assert_eq!(second.behind, None, "T-2 has no live workspace");
    assert!(second.expected.is_empty() && second.recorded.is_empty());

    let history = &facts.history;
    assert_eq!(history.touches.len(), 2);
    assert_eq!(
        history.touches[&proposal(1)],
        ["web/a.ts".to_owned(), "web/old.ts".to_owned()].into()
    );
    let conflicts: Vec<(ProposalId, Vec<String>)> = history
        .conflicts
        .iter()
        .map(|event| (event.proposal, event.paths.clone()))
        .collect();
    assert_eq!(
        conflicts,
        [
            (proposal(2), vec!["web/a.ts".to_owned()]),
            (proposal(2), vec!["web/a.ts".to_owned()]),
            (proposal(1), vec!["web/old.ts".to_owned()]),
        ],
        "a lane refresh has no file and is no conflict; a report of another shape still gives its paths"
    );
    assert_eq!(history.landings.len(), 1);
    assert_eq!(
        history.landings[0].started,
        Timestamp::from_millis(400).unwrap()
    );
    assert_eq!(
        history.landings[0].integrated,
        Timestamp::from_millis(1000).unwrap()
    );
    assert_eq!(history.conflict_only_versions[&proposal(1)], 1);
}

#[tokio::test]
async fn a_conflict_path_that_is_no_utf8_is_left_out_and_hides_nothing() {
    let (_dir, store) = seeded().await;
    exec(
        &store,
        "INSERT INTO workspace_conflicts (workspace_id, path, kind) VALUES (1, X'776562FF2E7473', 'both_modified_text'), (1, CAST('web/a.ts' AS BLOB), 'add_add')",
    )
    .await
    .unwrap();
    let facts = overlap_facts(store.read(), 500).await.unwrap();
    assert_eq!(
        facts.live[0].recorded,
        ["web/a.ts", "web/c.ts"],
        "a path both changed and conflicted is named once"
    );
}

#[tokio::test]
async fn the_history_reads_only_the_newest_proposals() {
    let (_dir, store) = seeded().await;
    let newest = overlap_facts(store.read(), 1).await.unwrap().history;
    assert_eq!(
        newest.touches.keys().copied().collect::<Vec<_>>(),
        [proposal(2)],
        "P-1 is past a window of one"
    );
    assert!(
        newest
            .conflicts
            .iter()
            .all(|event| event.proposal == proposal(2))
    );
    assert_eq!(newest.conflicts.len(), 2);
    assert_eq!(newest.landings.len(), 1);
    assert!(newest.conflict_only_versions.is_empty());
    assert_eq!(
        overlap_facts(store.read(), 1).await.unwrap().live.len(),
        2,
        "live work has no window"
    );
}

#[tokio::test]
async fn a_report_that_is_no_json_gives_no_conflict_and_hides_nothing() {
    let (_dir, store) = seeded().await;
    exec(
        &store,
        "INSERT INTO integrations (number, kind, proposal_id, version_id, result, report, actor, created_at) VALUES
            (6, 'proposal', 1, 1, 'conflicted', 'not json', 'fold', 670),
            (7, 'proposal', 1, 1, 'conflicted', '{\"files\": {\"path\": \"x\"}}', 'fold', 680),
            (8, 'proposal', 1, 1, 'conflicted', '{\"files\": [\"web/x.ts\", {\"path\": 3}, {\"path\": \"web/y.ts\"}]}', 'fold', 690)",
    )
    .await
    .unwrap();
    let history = overlap_facts(store.read(), 500).await.unwrap().history;
    let paths: Vec<Vec<String>> = history
        .conflicts
        .iter()
        .map(|event| event.paths.clone())
        .collect();
    assert_eq!(
        paths,
        [
            vec!["web/a.ts".to_owned()],
            vec!["web/a.ts".to_owned()],
            vec!["web/old.ts".to_owned()],
            vec!["web/y.ts".to_owned()],
        ]
    );
}

#[tokio::test]
async fn tasks_from_before_expected_paths_expect_none_until_a_planner_gives_them() {
    let upgraded = crate::common::upgraded(133, SEED).await;
    let store = &upgraded.store;
    let mut conn = store.read().acquire().await.unwrap();
    for number in [1, 2, 3] {
        assert!(
            tasks::expected_paths(&mut conn, task(number))
                .await
                .unwrap()
                .is_empty()
        );
    }
    drop(conn);
    store
        .write(async |tx| set_expected_paths(tx, task(2), &paths(&["web"])).await)
        .await
        .unwrap();
    let mut conn = store.read().acquire().await.unwrap();
    assert_eq!(
        tasks::expected_paths(&mut conn, task(2)).await.unwrap(),
        ["web"]
    );
}
