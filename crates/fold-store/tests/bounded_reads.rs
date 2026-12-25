#![cfg(test)]

use std::collections::HashMap;

use fold_core::events::EventActor;
use fold_core::reviews::HumanReviewMark;
use fold_core::{HumanName, ProposalId};
use fold_store::Store;
use fold_store::agents::{self, RECENTLY_STOPPED_WORKERS};
use fold_store::reviews::{
    human_approval_kept, human_approvals_kept, review_facts, review_facts_of,
};
use sqlx::Row;

use crate::common::{exec, open};

/// Agents 1 to 12: 1 has no worker process; 2 works, 3 is idle, 4 failed; 5 to 12 are stopped reviewers. Process ids equal agent ids.
/// The stop times: 5 at 100, 6 at 200, 7 at 300, 8 and 9 and 10 at 400 (a tie), 11 at 50, 12 at 400 (a tie, and the highest id).
const WORKERS: &str = "
INSERT INTO agents (id, name, created_at) VALUES
 (1, 'main-1', 0), (2, 'w-working', 0), (3, 'w-idle', 0), (4, 'w-failed', 0), (5, 'w-5', 0), (6, 'w-6', 0),
 (7, 'w-7', 0), (8, 'w-8', 0), (9, 'w-9', 0), (10, 'w-10', 0), (11, 'w-11', 0), (12, 'w-12', 0);
INSERT INTO worker_processes (id, agent_id, role, area_id, session_id, state, started_by, started_at, stopped_at, idle_since) VALUES
 (2, 2, 'reviewer', NULL, 's2', 'working', 'main', 2, NULL, NULL),
 (3, 3, 'reviewer', NULL, 's3', 'idle', 'main', 3, NULL, 9),
 (4, 4, 'reviewer', NULL, 's4', 'failed', 'main', 4, 1, NULL),
 (5, 5, 'reviewer', NULL, 's5', 'stopped', 'main', 5, 100, NULL),
 (6, 6, 'reviewer', NULL, 's6', 'stopped', 'main', 6, 200, NULL),
 (7, 7, 'reviewer', NULL, 's7', 'stopped', 'main', 7, 300, NULL),
 (8, 8, 'reviewer', NULL, 's8', 'stopped', 'main', 8, 400, NULL),
 (9, 9, 'reviewer', NULL, 's9', 'stopped', 'main', 9, 400, NULL),
 (10, 10, 'reviewer', NULL, 's10', 'stopped', 'main', 10, 400, NULL),
 (11, 11, 'reviewer', NULL, 's11', 'stopped', 'main', 11, 50, NULL),
 (12, 12, 'reviewer', NULL, 's12', 'stopped', 'main', 12, 400, NULL);
";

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

#[tokio::test]
async fn the_current_read_gives_the_unstopped_and_the_five_newest_stopped_in_start_order() {
    let (_dir, _paths, store) = open().await;
    exec(&store, WORKERS).await.unwrap();
    let mut conn = store.read().acquire().await.unwrap();

    let current = agents::list_current_worker_processes(&mut conn)
        .await
        .unwrap();
    let ids: Vec<i64> = current.iter().map(|row| row.id).collect();
    // Unstopped: 2, 3, 4. Stopped, newest first with the higher id first on a tie: 12, 10, 9, 8, 7.
    assert_eq!(RECENTLY_STOPPED_WORKERS, 5);
    assert_eq!(ids, vec![2, 3, 4, 7, 8, 9, 10, 12]);

    // Each row is the row of the full read, bindings included.
    let all = agents::list_worker_processes(&mut conn).await.unwrap();
    assert_eq!(all.len(), 11);
    let expected: Vec<_> = all
        .iter()
        .filter(|row| ids.contains(&row.id))
        .cloned()
        .collect();
    assert_eq!(current, expected);

    // The agents are those of the rows, and the agent without a process.
    let agents_now = agents::list_current_agents(&mut conn).await.unwrap();
    let names: Vec<&str> = agents_now.iter().map(|row| row.name.as_str()).collect();
    assert_eq!(
        names,
        vec![
            "main-1",
            "w-working",
            "w-idle",
            "w-failed",
            "w-7",
            "w-8",
            "w-9",
            "w-10",
            "w-12"
        ]
    );
    let all_agents = agents::list_agents(&mut *conn).await.unwrap();
    assert_eq!(all_agents.len(), 12);
    let of_rows: Vec<i64> = current.iter().map(|row| row.agent_id).collect();
    let expected: Vec<i64> = all_agents
        .iter()
        .map(|row| row.id)
        .filter(|id| *id == 1 || of_rows.contains(id))
        .collect();
    assert_eq!(
        agents_now.iter().map(|row| row.id).collect::<Vec<_>>(),
        expected
    );
}

/// Agents 13 to 16 failed with bound tasks. 13 (stopped at 450) has a Done task and 14 (at 10) a task another agent's worker claims: their work moved on. 15 has a task nobody claims and 16 one its own worker still claims: they stay failed.
const FAILED_WITH_WORK: &str = "
INSERT INTO labels (id, name, color, created_at) VALUES (61, 'moved-ui', 'sage', 0);
INSERT INTO areas (id, name, label_id, created_by, created_at) VALUES (61, 'moved-web', 61, 'main', 0);
INSERT INTO agents (id, name, created_at) VALUES (13, 'w-13', 0), (14, 'w-14', 0), (15, 'w-15', 0), (16, 'w-16', 0), (17, 'w-other', 0);
INSERT INTO workers (id, agent_id, name, created_at) VALUES (16, 16, 'w-16', 0), (17, 17, 'w-other', 0);
INSERT INTO worker_processes (id, agent_id, role, area_id, session_id, state, started_by, started_at, stopped_at, idle_since) VALUES
 (13, 13, 'task_worker', 61, 's13', 'failed', 'main', 13, 450, NULL),
 (14, 14, 'task_worker', 61, 's14', 'failed', 'main', 14, 10, NULL),
 (15, 15, 'task_worker', 61, 's15', 'failed', 'main', 15, 500, NULL),
 (16, 16, 'task_worker', 61, 's16', 'failed', 'main', 16, 500, NULL);
INSERT INTO tasks (id, number, title, created_by, created_at, updated_at) VALUES
 (1, 1, 'one', 'main', 0, 0), (2, 2, 'two', 'main', 0, 0), (3, 3, 'three', 'main', 0, 0), (4, 4, 'four', 'main', 0, 0);
UPDATE tasks SET status = 'done' WHERE id = 1;
INSERT INTO worker_tasks (worker_process_id, task_id) VALUES (13, 1), (14, 2), (15, 3), (16, 4);
INSERT INTO claims (kind, task_id, worker_id, acquired_at, renewed_at) VALUES
 ('implementation', 2, 17, 0, 0), ('implementation', 4, 16, 0, 0);
";

#[tokio::test]
async fn a_failed_worker_whose_work_moved_on_counts_as_ended() {
    let (_dir, _paths, store) = open().await;
    exec(&store, WORKERS).await.unwrap();
    exec(&store, FAILED_WITH_WORK).await.unwrap();
    let mut conn = store.read().acquire().await.unwrap();

    let current = agents::list_current_worker_processes(&mut conn)
        .await
        .unwrap();
    let shown: Vec<(i64, bool)> = current
        .iter()
        .map(|row| (row.id, row.work_moved_on))
        .collect();
    // Failed and kept: 4 (no bound work), 15 and 16. Ended, newest first: 13 (450), 12, 10, 9, 8; 14 stopped too long ago.
    assert_eq!(
        shown,
        vec![
            (2, false),
            (3, false),
            (4, false),
            (8, false),
            (9, false),
            (10, false),
            (12, false),
            (13, true),
            (15, false),
            (16, false)
        ]
    );
    let all = agents::list_worker_processes(&mut conn).await.unwrap();
    let moved: Vec<i64> = all
        .iter()
        .filter(|row| row.work_moved_on)
        .map(|row| row.id)
        .collect();
    assert_eq!(moved, vec![13, 14]);

    let names: Vec<String> = agents::list_current_agents(&mut conn)
        .await
        .unwrap()
        .iter()
        .map(|row| row.name.to_string())
        .collect();
    assert!(names.contains(&"w-13".to_owned()), "{names:?}");
    assert!(!names.contains(&"w-14".to_owned()), "{names:?}");
    assert!(names.contains(&"w-15".to_owned()), "{names:?}");
    // The agent without a process stays.
    assert!(names.contains(&"w-other".to_owned()), "{names:?}");
}

#[tokio::test]
async fn a_restart_moves_an_agent_from_the_stopped_to_the_unstopped() {
    let (_dir, _paths, store) = open().await;
    exec(&store, WORKERS).await.unwrap();
    // Agent 12 runs again, and agent 11 stops last: the five newest stopped are 11, 10, 9, 8 and 7.
    exec(
        &store,
        "UPDATE worker_processes SET state = 'starting', stopped_at = NULL WHERE id = 12;
         UPDATE worker_processes SET stopped_at = 500 WHERE id = 11;",
    )
    .await
    .unwrap();
    let mut conn = store.read().acquire().await.unwrap();
    let ids: Vec<i64> = agents::list_current_worker_processes(&mut conn)
        .await
        .unwrap()
        .iter()
        .map(|row| row.id)
        .collect();
    assert_eq!(ids, vec![2, 3, 4, 7, 8, 9, 10, 11, 12]);
}

#[tokio::test]
async fn an_empty_project_and_one_with_few_stopped_workers_read_whole() {
    let (_dir, _paths, store) = open().await;
    let mut conn = store.read().acquire().await.unwrap();
    assert!(
        agents::list_current_worker_processes(&mut conn)
            .await
            .unwrap()
            .is_empty()
    );
    assert!(
        agents::list_current_agents(&mut conn)
            .await
            .unwrap()
            .is_empty()
    );
    drop(conn);
    exec(
        &store,
        "INSERT INTO agents (id, name, created_at) VALUES (1, 'main-1', 0), (2, 'w-2', 0);
         INSERT INTO worker_processes (id, agent_id, role, area_id, session_id, state, started_by, started_at, stopped_at, idle_since)
           VALUES (2, 2, 'reviewer', NULL, 's2', 'stopped', 'main', 2, 7, NULL);",
    )
    .await
    .unwrap();
    let mut conn = store.read().acquire().await.unwrap();
    assert_eq!(
        agents::list_current_worker_processes(&mut conn)
            .await
            .unwrap()
            .len(),
        1
    );
    assert_eq!(
        agents::list_current_agents(&mut conn).await.unwrap().len(),
        2
    );
}

#[tokio::test]
async fn the_current_reads_use_indexes_and_never_scan_the_worker_processes() {
    let (_dir, _paths, store) = open().await;
    exec(&store, WORKERS).await.unwrap();
    let processes = plan(
        &store,
        "SELECT w.id FROM worker_processes w WHERE w.id IN (
             SELECT id FROM worker_processes WHERE state IN ('starting', 'working', 'idle', 'stopping', 'failed')
             UNION
             SELECT id FROM (SELECT id FROM worker_processes WHERE state = 'stopped' ORDER BY stopped_at DESC, id DESC LIMIT 5)
         ) ORDER BY w.id",
    )
    .await;
    let agents = plan(
        &store,
        "SELECT g.id FROM agents g
         WHERE NOT EXISTS (SELECT 1 FROM worker_processes w WHERE w.agent_id = g.id)
            OR g.id IN (
                SELECT agent_id FROM worker_processes WHERE state IN ('starting', 'working', 'idle', 'stopping', 'failed')
                UNION
                SELECT agent_id FROM (SELECT agent_id FROM worker_processes WHERE state = 'stopped' ORDER BY stopped_at DESC, id DESC LIMIT 5)
            )
         ORDER BY g.id",
    )
    .await;
    println!("processes: {processes}\nagents: {agents}");
    for plan in [&processes, &agents] {
        assert!(plan.contains("worker_processes_state"), "{plan}");
        assert!(plan.contains("worker_processes_state_stopped_at"), "{plan}");
        assert!(!plan.contains("USE TEMP B-TREE FOR ORDER BY"), "{plan}");
    }
    assert!(!processes.contains("SCAN w"), "{processes}");
}

/// Proposals 1 to 6 with their tasks 1 to 6, the author `backend` and the reviewers `review` (a review lead), `other` and the humans `ana` and `bo`.
/// P-1: v1 with three reviews, then v2 and v3 conflict-only. P-2: v1 with two reviews, v2 conflict-only with a request for changes.
/// P-3: v1 with two reviews, v2 conflict-only. P-4: v1 approved by `ana`, v2 with an approval kept from v1 that a request for another review cancels.
/// P-5: v1 only. P-6: v1 approved by `ana`, v2 conflict-only and v3 not.
fn proposals_sql() -> String {
    let mut sql = String::from(
        "INSERT INTO agents (id, name, created_at) VALUES (1, 'backend', 0), (2, 'review', 0), (3, 'other', 0);
         INSERT INTO workers (id, agent_id, name, created_at) VALUES (1, 1, 'backend', 0), (2, 2, 'review', 0), (3, 3, 'other', 0);
         INSERT INTO worker_processes (id, agent_id, role, area_id, session_id, state, started_by, started_at, stopped_at, idle_since)
           VALUES (2, 2, 'review_lead', NULL, 's2', 'idle', 'main', 2, NULL, 9);
         INSERT INTO revisions (id, number, hash, tree_hash, created_at) VALUES (1, 1, 'h1', 't1', 0);
         INSERT INTO tasks (id, number, title, created_by, created_at, updated_at) VALUES
           (1, 1, 'one', 'backend', 0, 0), (2, 2, 'two', 'backend', 0, 0), (3, 3, 'three', 'backend', 0, 0),
           (4, 4, 'four', 'backend', 0, 0), (5, 5, 'five', 'backend', 0, 0), (6, 6, 'six', 'backend', 0, 0);
         INSERT INTO workspaces (id, number, task_id, worker_id, kind, path, base_revision_id, state, created_at) VALUES (1, 1, 1, 1, 'task', 'ws/t-1', 1, 'active', 0);
         INSERT INTO changesets (id, number, workspace_id, task_id, base_revision_id, tree_hash, message, created_by, created_at) VALUES (1, 1, 1, 1, 1, 't2', 'm', 'backend', 0);
         INSERT INTO proposals (id, number, task_id, author_worker_id, title, created_at, updated_at) VALUES
           (1, 1, 1, 1, 'p1', 0, 0), (2, 2, 2, 1, 'p2', 0, 0), (3, 3, 3, 1, 'p3', 0, 0),
           (4, 4, 4, 1, 'p4', 0, 0), (5, 5, 5, 1, 'p5', 0, 0), (6, 6, 6, 1, 'p6', 0, 0);",
    );
    // (version id, proposal, version, conflict_only)
    let versions = [
        (1, 1, 1, 0),
        (2, 1, 2, 1),
        (3, 1, 3, 1),
        (4, 2, 1, 0),
        (5, 2, 2, 1),
        (6, 3, 1, 0),
        (7, 3, 2, 1),
        (8, 4, 1, 0),
        (9, 4, 2, 0),
        (10, 5, 1, 0),
        (11, 6, 1, 0),
        (12, 6, 2, 1),
        (13, 6, 3, 0),
    ];
    for (id, proposal, version, conflict_only) in versions {
        sql.push_str(&format!(
            "INSERT INTO proposal_versions (id, proposal_id, version, base_revision_id, tree_hash, head_changeset_id, created_by, created_at, conflict_only) VALUES ({id}, {proposal}, {version}, 1, 't2', 1, 'backend', {id}, {conflict_only});"
        ));
    }
    // (review id, version id, worker, human, verdict, created_at)
    let reviews = [
        (1, 1, "2", "NULL", "approve", 1),
        (2, 1, "NULL", "'ana'", "approve", 2),
        (3, 1, "3", "NULL", "comment", 2),
        (4, 4, "NULL", "'bo'", "approve", 1),
        (5, 4, "2", "NULL", "request_changes", 2),
        (6, 5, "NULL", "'ana'", "request_changes", 3),
        (7, 6, "NULL", "'ana'", "approve", 1),
        (8, 6, "3", "NULL", "approve", 1),
        (9, 8, "NULL", "'ana'", "approve", 1),
        (10, 8, "2", "NULL", "approve", 2),
        (12, 10, "NULL", "'ana'", "approve", 1),
        (13, 11, "NULL", "'ana'", "approve", 1),
    ];
    for (id, version, worker, human, verdict, at) in reviews {
        sql.push_str(&format!(
            "INSERT INTO reviews (id, version_id, reviewer_worker_id, reviewer_human, verdict, body, created_at) VALUES ({id}, {version}, {worker}, {human}, '{verdict}', 'b', {at});"
        ));
    }
    sql.push_str(
        "INSERT INTO reviews (id, version_id, reviewer_worker_id, reviewer_human, verdict, body, created_at, kept_from_review_id) VALUES (11, 9, 2, NULL, 'approve', 'b', 3, 10);
         INSERT INTO review_again_requests (id, version_id, requested_by_human, created_at) VALUES (1, 9, 'ana', 4);",
    );
    sql
}

fn proposal(number: u32) -> ProposalId {
    ProposalId::from_number(number).unwrap()
}

fn mark(reviewer: Option<&str>) -> HumanReviewMark {
    HumanReviewMark {
        reviewer: reviewer.map(|name| HumanName::parse(name).unwrap()),
        reason: "touches auth".to_owned(),
        set_by: EventActor::parse("planner").unwrap(),
    }
}

#[tokio::test]
async fn the_batch_review_facts_equal_the_reads_of_each_version() {
    let (_dir, _paths, store) = open().await;
    exec(&store, &proposals_sql()).await.unwrap();
    let mut conn = store.read().acquire().await.unwrap();

    // Every version, one that does not exist, a proposal that does not exist, and a repeated target.
    let mut targets: Vec<(ProposalId, u32)> = vec![
        (proposal(1), 1),
        (proposal(1), 2),
        (proposal(1), 3),
        (proposal(2), 1),
        (proposal(2), 2),
        (proposal(3), 1),
        (proposal(3), 2),
        (proposal(4), 1),
        (proposal(4), 2),
        (proposal(5), 1),
        (proposal(6), 1),
        (proposal(6), 2),
        (proposal(6), 3),
        (proposal(5), 7),
        (proposal(90), 1),
    ];
    targets.push((proposal(1), 1));
    let batch = review_facts_of(&mut *conn, &targets).await.unwrap();
    let mut counted = 0;
    for target in &targets {
        let single = review_facts(&mut *conn, target.0, target.1).await.unwrap();
        counted += single.len();
        assert_eq!(batch[target], single, "{target:?}");
    }
    // The reviews of P-1 v1 count from 1 in (created_at, id) order, and the kept approval of the cancelled version is left out.
    assert_eq!(batch[&(proposal(1), 1)].len(), 3);
    assert_eq!(
        batch[&(proposal(1), 1)]
            .iter()
            .map(|fact| fact.seq)
            .collect::<Vec<_>>(),
        vec![1, 2, 3]
    );
    assert_eq!(batch[&(proposal(4), 2)].len(), 0);
    assert!(counted > 10);
    assert!(review_facts_of(&mut *conn, &[]).await.unwrap().is_empty());
}

#[tokio::test]
async fn the_batch_kept_approvals_equal_the_reads_of_each_proposal() {
    let (_dir, _paths, store) = open().await;
    exec(&store, &proposals_sql()).await.unwrap();
    let mut conn = store.read().acquire().await.unwrap();

    let anyone = mark(None);
    let only_bo = mark(Some("bo"));
    let only_ana = mark(Some("ana"));
    let marks: Vec<(ProposalId, &HumanReviewMark)> = vec![
        (proposal(1), &anyone),
        (proposal(2), &only_bo),
        (proposal(3), &anyone),
        (proposal(4), &only_ana),
        (proposal(5), &anyone),
        (proposal(6), &only_ana),
        (proposal(90), &anyone),
    ];
    let batch = human_approvals_kept(&mut conn, &marks).await.unwrap();
    assert_eq!(batch.len(), marks.len());
    for (proposal, mark) in &marks {
        let single = human_approval_kept(&mut conn, *proposal, Some(mark))
            .await
            .unwrap();
        assert_eq!(batch[proposal], single, "{proposal}");
    }
    // P-1 keeps the human approval through two conflict-only versions; P-5 and P-6 have nothing to keep, and P-2's mark names a human who did not approve it.
    assert!(batch[&proposal(1)]);
    assert!(!batch[&proposal(2)]);
    assert!(!batch[&proposal(5)]);
    assert!(!batch[&proposal(6)]);
    assert!(!batch[&proposal(90)]);

    // A proposal without the human review mark is not asked, and its per-proposal read is false.
    assert!(
        !human_approval_kept(&mut conn, proposal(1), None)
            .await
            .unwrap()
    );
    let none = human_approvals_kept(&mut conn, &[]).await.unwrap();
    assert!(none.is_empty());

    // Only a proposal named twice gives one answer.
    let twice = human_approvals_kept(&mut conn, &[(proposal(1), &anyone), (proposal(1), &anyone)])
        .await
        .unwrap();
    assert_eq!(twice, HashMap::from([(proposal(1), true)]));
}

#[tokio::test]
async fn a_list_of_forty_thousand_proposals_is_one_read_each() {
    let (_dir, _paths, store) = open().await;
    exec(&store, &proposals_sql()).await.unwrap();
    let mut conn = store.read().acquire().await.unwrap();
    let anyone = mark(None);

    let numbers = 1..=40_000_u32;
    let targets: Vec<(ProposalId, u32)> = numbers.clone().map(|n| (proposal(n), 1)).collect();
    let facts = review_facts_of(&mut *conn, &targets).await.unwrap();
    assert_eq!(facts.len(), 40_000);
    assert_eq!(facts[&(proposal(1), 1)].len(), 3);
    assert!(facts[&(proposal(39_999), 1)].is_empty());

    let marks: Vec<(ProposalId, &HumanReviewMark)> =
        numbers.map(|n| (proposal(n), &anyone)).collect();
    let kept = human_approvals_kept(&mut conn, &marks).await.unwrap();
    assert_eq!(kept.len(), 40_000);
    assert!(kept[&proposal(1)]);
    assert!(!kept[&proposal(39_999)]);
}

#[tokio::test]
async fn the_batch_review_reads_use_the_proposal_and_version_indexes() {
    let (_dir, _paths, store) = open().await;
    exec(&store, &proposals_sql()).await.unwrap();
    let facts = plan(
        &store,
        r#"SELECT p.number, v.version, r.verdict
           FROM json_each('[{"p":1,"v":1}]') j
           JOIN proposals p ON p.number = json_extract(j.value, '$.p')
           JOIN proposal_versions v ON v.proposal_id = p.id AND v.version = json_extract(j.value, '$.v')
           JOIN reviews r ON r.version_id = v.id
           LEFT JOIN workers w ON w.id = r.reviewer_worker_id
           ORDER BY p.number, v.version, r.created_at, r.id"#,
    )
    .await;
    let flags = plan(
        &store,
        "SELECT p.number, v.version, v.conflict_only FROM proposals p JOIN proposal_versions v ON v.proposal_id = p.id
         WHERE p.number IN (SELECT value FROM json_each('[1,2]')) ORDER BY p.number, v.version",
    )
    .await;
    println!("facts: {facts}\nflags: {flags}");
    for plan in [&facts, &flags] {
        assert!(!plan.contains("SCAN p"), "{plan}");
        assert!(!plan.contains("SCAN v"), "{plan}");
        assert!(!plan.contains("SCAN r"), "{plan}");
    }
}
