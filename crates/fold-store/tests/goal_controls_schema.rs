#![cfg(test)]

use fold_store::testing::{assert_append_only, execute};
use fold_store::{Store, StoreError};

use crate::common::open;

const HEX: &str = "aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa";

/// Goal 1 (G-11) has version 1, which a person approved, and version 2, which waits for a decision; milestone 21 `cache` is in both.
const GOAL: &str = "
    INSERT INTO goals (id, number, owner, created_at) VALUES (1, 11, 'human:ana', 0);
    INSERT INTO milestones (number, goal_id, key, created_at) VALUES (21, 1, 'cache', 0);
    INSERT INTO goal_criteria VALUES (1, 1, 'C1', 1, 1, 'flow', 'Retains edits', '');
    INSERT INTO milestone_versions VALUES (1, 1, 'cache', 1, 'Save');
    INSERT INTO goal_versions (goal_id, version, outcome, rationale, created_by, created_at, request_key)
        VALUES (1, 1, 'Offline', '', 'human:ana', 0, 'draft-1');
    INSERT INTO goal_submissions VALUES (1, 1, 'main', 1);
    INSERT INTO goal_decisions VALUES (1, 1, 'approve', 'human:ana', 2, NULL);
    INSERT INTO goal_criteria VALUES (1, 2, 'C1', 1, 1, 'flow', 'Retains edits', '');
    INSERT INTO milestone_versions VALUES (1, 2, 'cache', 1, 'Save');
    INSERT INTO goal_versions (goal_id, version, outcome, rationale, created_by, created_at, request_key)
        VALUES (1, 2, 'Offline', '', 'human:ana', 3, 'draft-2');
";

fn control(action: &str, version: u32, key: &str) -> String {
    let digest = if action == "cancel" {
        format!("'{HEX}'")
    } else {
        "NULL".to_owned()
    };
    format!(
        "INSERT INTO goal_controls (goal_id, action, version, actor, reason, request_key, preview_digest, created_at)
         VALUES (1, '{action}', {version}, 'human:ana', 'because', '{key}', {digest}, 5);"
    )
}

async fn attempt(store: &Store, sql: &str) -> Result<(), String> {
    store
        .write(async |tx| {
            sqlx::raw_sql(sqlx::AssertSqlSafe(sql))
                .execute(tx.conn())
                .await?;
            Ok::<_, StoreError>(())
        })
        .await
        .map_err(|error| error.to_string())
}

async fn refused(store: &Store, sql: &str, reason: &str) {
    let error = attempt(store, sql).await.unwrap_err();
    assert!(error.contains(reason), "expected {reason}: {error}");
}

async fn store_with_goal() -> (tempfile::TempDir, Store) {
    let (dir, _paths, store) = open().await;
    execute(&store, GOAL).await;
    (dir, store)
}

#[tokio::test]
async fn a_goal_pauses_once_resumes_once_and_takes_nothing_after_a_cancellation() {
    let (_dir, store) = store_with_goal().await;
    refused(&store, &control("resume", 1, "r-0"), "goal_controls_order").await;
    attempt(&store, &control("pause", 1, "p-1")).await.unwrap();
    refused(&store, &control("pause", 1, "p-2"), "goal_controls_order").await;
    attempt(&store, &control("resume", 1, "r-1")).await.unwrap();
    attempt(&store, &control("pause", 1, "p-3")).await.unwrap();
    attempt(&store, &control("cancel", 1, "c-1")).await.unwrap();
    for (action, key) in [("pause", "p-4"), ("resume", "r-2"), ("cancel", "c-2")] {
        refused(&store, &control(action, 1, key), "goal_controls_order").await;
    }
    assert_append_only(&store, "goal_controls").await;
}

#[tokio::test]
async fn only_a_person_controls_the_active_version_with_a_reason_and_a_key_once() {
    let (_dir, store) = store_with_goal().await;
    refused(
        &store,
        &control("pause", 2, "p-1"),
        "goal_controls_active_version",
    )
    .await;
    refused(
        &store,
        &control("pause", 1, "p-1").replace("'human:ana'", "'main'"),
        "goal_controls_human",
    )
    .await;
    refused(
        &store,
        &control("pause", 1, "p-1").replace("'because'", "'  '"),
        "goal_controls_reason_present",
    )
    .await;
    refused(
        &store,
        &control("pause", 1, "p-1").replace("NULL", &format!("'{HEX}'")),
        "goal_controls_digest_of_cancel",
    )
    .await;
    refused(
        &store,
        &control("cancel", 1, "c-1").replace(HEX, &HEX.to_uppercase()),
        "goal_controls_digest_of_cancel",
    )
    .await;
    attempt(&store, &control("pause", 1, "same")).await.unwrap();
    attempt(&store, &control("resume", 1, "other"))
        .await
        .unwrap();
    refused(&store, &control("pause", 1, "same"), "UNIQUE").await;
}

#[tokio::test]
async fn a_cancelled_goal_publishes_no_milestone_plan() {
    let (_dir, store) = store_with_goal().await;
    let candidate = "
        INSERT INTO tasks (id, number, title, created_by, created_at, updated_at) VALUES (1, 1, 'one', 'main', 0, 0);
        INSERT INTO plan_candidates (name, version, summary, author, created_at, goal_id, goal_version, milestone_key,
            expected_plan_revision, command, review_all, request_key)
            VALUES ('cache', 1, 's', 'main', 0, 1, 1, 'cache', 0, '[{\"key\":\"one\"}]', 0, 'cache');
        INSERT INTO plan_candidate_tasks (name, version, position, key, task_number) VALUES ('cache', 1, 1, 'one', 1);";
    let decision = "INSERT INTO plan_decisions (name, version, action, actor, created_at, milestone_number, expected_plan_revision)
        VALUES ('cache', 1, 'approve_and_publish', 'human:ana', 6, 21, 0);";
    attempt(&store, &control("cancel", 1, "c-1")).await.unwrap();
    refused(
        &store,
        &format!("{candidate}{decision}"),
        "plan_decisions_goal_cancelled",
    )
    .await;
}

#[tokio::test]
async fn a_pause_holds_the_goal_tasks_and_a_cancellation_releases_them_with_their_history() {
    use fold_core::{GoalId, TaskId};
    use fold_store::tasks::goal_controls;
    let (_dir, store) = store_with_goal().await;
    execute(
        &store,
        "INSERT INTO tasks (id, number, title, created_by, created_at, updated_at) VALUES (1, 1, 'one', 'main', 0, 0);
         INSERT INTO plan_candidates (name, version, summary, author, created_at, goal_id, goal_version, milestone_key,
             expected_plan_revision, command, review_all, request_key)
             VALUES ('cache', 1, 's', 'main', 0, 1, 1, 'cache', 0, '[{\"key\":\"one\"}]', 0, 'cache');
         INSERT INTO plan_candidate_tasks (name, version, position, key, task_number) VALUES ('cache', 1, 1, 'one', 1);
         INSERT INTO plan_decisions (name, version, action, actor, created_at, milestone_number, expected_plan_revision)
             VALUES ('cache', 1, 'approve_and_publish', 'human:ana', 4, 21, 0);",
    )
    .await;
    let goal = GoalId::try_from_db(11).unwrap();
    let task = TaskId::try_from_db(1).unwrap();
    let read = async || {
        let mut conn = store.read().acquire().await.unwrap();
        (
            goal_controls::held(&mut conn).await.unwrap(),
            goal_controls::released(&mut conn).await.unwrap(),
            goal_controls::goal_tasks(&mut conn, goal).await.unwrap(),
        )
    };
    let (held, released, tasks) = read().await;
    assert!(held.is_empty() && released.is_empty());
    assert_eq!(tasks, [task]);
    attempt(&store, &control("pause", 1, "p-1")).await.unwrap();
    let (held, released, _) = read().await;
    assert_eq!(held.keys().copied().collect::<Vec<_>>(), [task]);
    assert!(released.is_empty());
    attempt(&store, &control("cancel", 1, "c-1")).await.unwrap();
    let (held, released, tasks) = read().await;
    assert!(held.is_empty(), "a cancellation holds nothing");
    assert_eq!(released.into_iter().collect::<Vec<_>>(), [task]);
    assert_eq!(tasks, [task], "the goal keeps its tasks as history");
}

/// A second goal, G-12 (id 2), with version 1 approved and milestone 22 `sync`; its plan owns T-5, a checklist child of G-11's T-1, which has the child T-6.
const SECOND: &str = "
    INSERT INTO goals (id, number, owner, created_at) VALUES (2, 12, 'human:ana', 0);
    INSERT INTO milestones (number, goal_id, key, created_at) VALUES (22, 2, 'sync', 0);
    INSERT INTO goal_criteria VALUES (2, 1, 'C1', 1, 1, 'flow', 'Syncs', '');
    INSERT INTO milestone_versions VALUES (2, 1, 'sync', 1, 'Sync');
    INSERT INTO goal_versions (goal_id, version, outcome, rationale, created_by, created_at, request_key)
        VALUES (2, 1, 'Sync', '', 'human:ana', 0, 'draft-12');
    INSERT INTO goal_submissions VALUES (2, 1, 'main', 1);
    INSERT INTO goal_decisions VALUES (2, 1, 'approve', 'human:ana', 2, NULL);
    INSERT INTO tasks (id, number, title, created_by, created_at, updated_at) VALUES (1, 1, 'one', 'main', 0, 0);
    INSERT INTO tasks (id, number, title, created_by, created_at, updated_at) VALUES (5, 5, 'five', 'main', 0, 0);
    INSERT INTO tasks (id, number, title, created_by, created_at, updated_at) VALUES (6, 6, 'six', 'main', 0, 0);
    INSERT INTO dependencies VALUES (1, 5, 'checklist', 'main', 0), (5, 6, 'checklist', 'main', 0);
    INSERT INTO plan_candidates (name, version, summary, author, created_at, goal_id, goal_version, milestone_key,
        expected_plan_revision, command, review_all, request_key)
        VALUES ('cache', 1, 's', 'main', 0, 1, 1, 'cache', 0, '[{\"key\":\"one\"}]', 0, 'cache'),
               ('sync', 1, 's', 'main', 0, 2, 1, 'sync', 0, '[{\"key\":\"five\"}]', 0, 'sync');
    INSERT INTO plan_candidate_tasks (name, version, position, key, task_number)
        VALUES ('cache', 1, 1, 'one', 1), ('sync', 1, 1, 'five', 5);
    INSERT INTO plan_decisions (name, version, action, actor, created_at, milestone_number, expected_plan_revision)
        VALUES ('cache', 1, 'approve_and_publish', 'human:ana', 4, 21, 0),
               ('sync', 1, 'approve_and_publish', 'human:ana', 4, 22, 0);
";

#[tokio::test]
async fn a_goal_owns_the_tasks_a_cancellation_released_under_its_own_as_its_pause_holds_them() {
    use fold_core::{GoalId, TaskId};
    use fold_store::tasks::goal_controls;
    let (_dir, store) = store_with_goal().await;
    execute(&store, SECOND).await;
    let (first, second) = (
        GoalId::try_from_db(11).unwrap(),
        GoalId::try_from_db(12).unwrap(),
    );
    let t = |number| TaskId::try_from_db(number).unwrap();
    let read = async || {
        let mut conn = store.read().acquire().await.unwrap();
        (
            goal_controls::held(&mut conn).await.unwrap(),
            goal_controls::goal_tasks(&mut conn, first).await.unwrap(),
            goal_controls::goal_tasks(&mut conn, second).await.unwrap(),
        )
    };
    let (_, own, other) = read().await;
    assert_eq!(own, [t(1)]);
    assert_eq!(other, [t(5), t(6)]);
    attempt(
        &store,
        "INSERT INTO goal_controls (goal_id, action, version, actor, reason, request_key, preview_digest, created_at)
         VALUES (2, 'cancel', 1, 'human:ana', 'because', 'c-12', 'aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa', 5);",
    )
    .await
    .unwrap();
    attempt(&store, &control("pause", 1, "p-1")).await.unwrap();
    let (held, own, other) = read().await;
    let paused: Vec<TaskId> = held
        .iter()
        .filter(|(_, hold)| hold.goal == first)
        .map(|(task, _)| *task)
        .collect();
    assert_eq!(paused, [t(1), t(5), t(6)]);
    assert_eq!(own, paused, "the goal's tasks are the ones its pause holds");
    assert_eq!(other, [t(5), t(6)], "the cancelled goal keeps its history");
}
