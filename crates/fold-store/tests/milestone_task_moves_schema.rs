#![cfg(test)]

use fold_core::{MilestoneId, TaskId};
use fold_store::tasks::moves::{self, RecordKind};
use fold_store::tasks::{candidates, goal_controls};
use fold_store::testing::{assert_append_only, execute};
use fold_store::{Store, StoreError};

use crate::common::{before_migration, open};

const HEX: &str = "aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa";

/// G-11 (goal 1) has milestones MS-21 `cache` and MS-22 `sync`, G-12 (goal 2) has MS-31 `web`; a person approved version 1 of each. T-1 and T-2 are on the receipt of `cache` v1 in MS-21, and T-3 no milestone owns.
const GOALS: &str = "
    INSERT INTO tasks (id, number, title, created_by, created_at, updated_at) VALUES
        (1, 1, 'one', 'main', 0, 0), (2, 2, 'two', 'main', 0, 0), (3, 3, 'three', 'main', 0, 0);
    INSERT INTO goals (id, number, owner, created_at) VALUES (1, 11, 'human:ana', 0), (2, 12, 'human:ana', 0);
    INSERT INTO milestones (number, goal_id, key, created_at) VALUES (21, 1, 'cache', 0), (22, 1, 'sync', 0), (31, 2, 'web', 0);
    INSERT INTO goal_criteria VALUES (1, 1, 'C1', 1, 1, 'human', 'Works', ''), (2, 1, 'C1', 1, 1, 'human', 'Works', '');
    INSERT INTO milestone_versions VALUES (1, 1, 'cache', 1, 'Save'), (1, 1, 'sync', 2, 'Sync'), (2, 1, 'web', 1, 'Show');
    INSERT INTO goal_versions (goal_id, version, outcome, rationale, created_by, created_at, request_key)
        VALUES (1, 1, 'Offline', '', 'human:ana', 0, 'g1'), (2, 1, 'Web', '', 'human:ana', 0, 'g2');
    INSERT INTO goal_submissions VALUES (1, 1, 'main', 1), (2, 1, 'main', 1);
    INSERT INTO goal_decisions VALUES (1, 1, 'approve', 'human:ana', 2, NULL), (2, 1, 'approve', 'human:ana', 2, NULL);
    INSERT INTO plan_candidates (name, version, summary, author, created_at, goal_id, goal_version,
        milestone_key, expected_plan_revision, command, review_all, request_key)
        VALUES ('cache', 1, 's', 'human:ana', 3, 1, 1, 'cache', 0, '[{\"key\":\"one\"},{\"key\":\"two\"}]', 0, 'c1');
    INSERT INTO plan_candidate_tasks VALUES ('cache', 1, 1, 'one', 1), ('cache', 1, 2, 'two', 2);
    INSERT INTO plan_decisions (name, version, action, actor, created_at, milestone_number, expected_plan_revision)
        VALUES ('cache', 1, 'approve_and_publish', 'human:ana', 4, 21, 0);
";

fn cancel(goal: i64, key: &str) -> String {
    format!(
        "INSERT INTO goal_controls (goal_id, action, version, actor, reason, request_key, preview_digest, created_at)
         VALUES ({goal}, 'cancel', 1, 'human:ana', 'stop', '{key}', '{HEX}', 5);"
    )
}

/// An adoption of `task` into MS-31 by a person, named `name`, sealed by its decision.
fn adopt_into_web(name: &str, task: u32, table: &str) -> String {
    let record = if table == "milestone_adoptions" {
        format!(
            "INSERT INTO milestone_adoptions (name, version, position, task_number) VALUES ('{name}', 1, 1, {task});"
        )
    } else {
        format!(
            "INSERT INTO milestone_task_moves (task_number, kind, name, version, position) VALUES ({task}, 'adoption', '{name}', 1, 1);"
        )
    };
    format!(
        "INSERT INTO plan_operations (name, version, position, op, task_number) VALUES ('{name}', 1, 1, 'adopt', {task});
         INSERT INTO plan_candidates (name, version, summary, author, created_at, goal_id, goal_version, milestone_key,
             expected_plan_revision, command, review_all, request_key, kind, reason)
             VALUES ('{name}', 1, 's', 'human:ana', 6, 2, 1, 'web',
                     (SELECT COALESCE(MAX(expected_plan_revision) + 1, 0) FROM plan_decisions WHERE milestone_number = 31),
                     '[]', 0, '{name}', 'adoption', 'adopt');
         {record}
         INSERT INTO plan_decisions (name, version, action, actor, created_at, milestone_number, expected_plan_revision)
             VALUES ('{name}', 1, 'approve_and_publish', 'human:ana', 7, 31,
                     (SELECT expected_plan_revision FROM plan_candidates WHERE name = '{name}' AND version = 1));"
    )
}

fn transfer(task: u32, from: u32, to: u32, key: &str) -> String {
    format!(
        "INSERT INTO milestone_task_moves (task_number, kind, milestone_number, goal_version, from_milestone_number,
             plan_revision, actor, reason, request_key, created_at)
         VALUES ({task}, 'transfer', {to}, 1, {from}, 0, 'human:ana', 'belongs there', '{key}', 8);"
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

async fn owners(store: &Store) -> Vec<(TaskId, MilestoneId)> {
    let mut conn = store.read().acquire().await.unwrap();
    let mut owners = candidates::owners(&mut conn).await.unwrap();
    owners.sort_unstable();
    owners
}

fn t(n: u32) -> TaskId {
    TaskId::from_number(n).unwrap()
}

fn ms(n: u32) -> MilestoneId {
    MilestoneId::from_number(n).unwrap()
}

async fn store_with_goals() -> (tempfile::TempDir, Store) {
    let (dir, _paths, store) = open().await;
    execute(&store, GOALS).await;
    (dir, store)
}

#[tokio::test]
async fn a_cancelled_goal_releases_its_task_and_an_adoption_into_another_goal_owns_it_again() {
    let (_dir, store) = store_with_goals().await;
    assert_eq!(owners(&store).await, [(t(1), ms(21)), (t(2), ms(21))]);
    refused(
        &store,
        &adopt_into_web("early", 1, "milestone_task_moves"),
        "milestone_task_moves_owner",
    )
    .await;
    refused(
        &store,
        &adopt_into_web("early", 1, "milestone_adoptions"),
        "milestone_adoptions_one_owner",
    )
    .await;

    execute(&store, &cancel(1, "c-1")).await;
    assert_eq!(owners(&store).await, []);
    // The first owner of a task stays its only adoption record, so a released task joins another goal by a move.
    refused(
        &store,
        &adopt_into_web("take", 1, "milestone_adoptions"),
        "milestone_adoptions_one_owner",
    )
    .await;
    execute(&store, &adopt_into_web("take", 1, "milestone_task_moves")).await;
    assert_eq!(owners(&store).await, [(t(1), ms(31))]);

    let mut conn = store.read().acquire().await.unwrap();
    let ownership = moves::ownership(&mut conn, t(1)).await.unwrap();
    assert!(ownership.current);
    let kinds: Vec<_> = ownership
        .records
        .iter()
        .map(|record| (record.kind, record.milestone))
        .collect();
    assert_eq!(
        kinds,
        [
            (RecordKind::Receipt, ms(21)),
            (RecordKind::Adoption, ms(31))
        ]
    );
    let released = moves::ownership(&mut conn, t(2)).await.unwrap();
    assert!(
        !released.current,
        "the cancelled goal's record stays as history"
    );
    assert_eq!(released.records.len(), 1);
    drop(conn);

    // The adoption names the moved task among the tasks of its decision.
    let read = {
        let mut conn = store.read().acquire().await.unwrap();
        candidates::get(&mut conn, "take", None)
            .await
            .unwrap()
            .unwrap()
    };
    assert_eq!(read.decision.unwrap().tasks, [("T-1".to_owned(), t(1))]);
    assert_append_only(&store, "milestone_task_moves").await;
}

#[tokio::test]
async fn a_transfer_moves_only_the_current_owner_into_an_active_version() {
    let (_dir, store) = store_with_goals().await;
    refused(
        &store,
        &transfer(2, 22, 31, "wrong-from"),
        "milestone_task_moves_owner",
    )
    .await;
    refused(
        &store,
        &transfer(3, 21, 31, "unowned"),
        "milestone_task_moves_owner",
    )
    .await;
    refused(
        &store,
        &transfer(2, 21, 21, "same"),
        "milestone_task_moves_shape",
    )
    .await;
    refused(
        &store,
        &transfer(2, 21, 31, "person").replace("'human:ana'", "'main'"),
        "milestone_task_moves_grounds",
    )
    .await;
    refused(
        &store,
        &transfer(2, 21, 31, "old").replace(
            "VALUES (2, 'transfer', 31, 1,",
            "VALUES (2, 'transfer', 31, 2,",
        ),
        "milestone_task_moves_target",
    )
    .await;

    execute(&store, &transfer(2, 21, 22, "to-sync")).await;
    execute(&store, &transfer(2, 22, 31, "to-web")).await;
    assert_eq!(owners(&store).await, [(t(1), ms(21)), (t(2), ms(31))]);
    refused(
        &store,
        &transfer(2, 22, 21, "stale"),
        "milestone_task_moves_owner",
    )
    .await;
    refused(&store, &transfer(2, 31, 22, "to-sync"), "UNIQUE").await;

    // Cancelling the newest owner's goal releases the task; the older owner, whose goal still runs, never owns it again.
    execute(&store, &cancel(2, "c-2")).await;
    assert_eq!(owners(&store).await, [(t(1), ms(21))]);
    refused(
        &store,
        &transfer(2, 31, 21, "after"),
        "milestone_task_moves_owner",
    )
    .await;
    refused(
        &store,
        &transfer(1, 21, 31, "into-cancelled"),
        "milestone_task_moves_target",
    )
    .await;

    let mut conn = store.read().acquire().await.unwrap();
    let ownership = moves::ownership(&mut conn, t(2)).await.unwrap();
    assert!(!ownership.current);
    let history: Vec<_> = ownership
        .records
        .iter()
        .map(|record| {
            (
                record.kind,
                record.milestone,
                record.transfer.as_ref().map(|facts| facts.from),
            )
        })
        .collect();
    assert_eq!(
        history,
        [
            (RecordKind::Receipt, ms(21), None),
            (RecordKind::Transfer, ms(22), Some(ms(21))),
            (RecordKind::Transfer, ms(31), Some(ms(22))),
        ]
    );
    let receipt = moves::transfer_receipt(&mut conn, "human:ana", "to-web")
        .await
        .unwrap()
        .unwrap();
    assert_eq!(
        (receipt.task, receipt.from, receipt.to),
        (t(2), ms(22), ms(31))
    );
}

/// A pause holds the tasks its goal owns now: a moved task follows its new goal's pause and leaves its old goal's.
/// A move by `actor` with the user's words or the digest of a delegation, as `grounds` names the columns.
fn grounded(actor: &str, grounds: &str, values: &str, at: i64) -> String {
    format!(
        "INSERT INTO milestone_task_moves (task_number, kind, milestone_number, goal_version, from_milestone_number,
             plan_revision, actor, reason, request_key, created_at{grounds})
         VALUES (2, 'transfer', 31, 1, 21, 0, '{actor}', 'belongs there', 'move-{at}', {at}{values});"
    )
}

/// Runs `sql` in a write that never commits, so each case starts from the same rows.
async fn accepted(store: &Store, sql: &str) {
    let error = store
        .write(async |tx| {
            sqlx::raw_sql(sqlx::AssertSqlSafe(sql))
                .execute(tx.conn())
                .await?;
            Err::<(), _>(StoreError::Invalid("rolled back"))
        })
        .await
        .unwrap_err()
        .to_string();
    assert!(error.contains("rolled back"), "{error}");
}

#[tokio::test]
async fn an_agents_move_carries_the_users_words_or_a_standing_delegation_of_its_target() {
    let (_dir, _paths, store) = open().await;
    // G-12 version 1 carries terms until time 1000, and a person grants them.
    let goals = GOALS.replace(
        "    INSERT INTO goal_versions",
        &format!(
            "    INSERT INTO goal_delegations VALUES (2, 1, '{HEX}', 1, 1, 1, 0, 1, 1, 0, 2, 3, 1, 1000, NULL);\n    INSERT INTO goal_versions"
        ),
    );
    execute(&store, &goals).await;
    let words = (", approval", ", 'Move T-2 to the web work'");
    let digest = (", delegation_digest", format!(", '{HEX}'"));
    accepted(&store, &grounded("main", words.0, words.1, 8)).await;
    let both = (
        ", approval, delegation_digest",
        format!("{}{}", words.1, digest.1),
    );
    let ungrounded = [
        ("main", "", String::new()),
        ("human:ana", words.0, words.1.to_owned()),
        ("human:ana", digest.0, digest.1.clone()),
        ("main", both.0, both.1.clone()),
    ];
    for (actor, columns, values) in &ungrounded[..2] {
        refused(
            &store,
            &grounded(actor, columns, values, 8),
            "milestone_task_moves_grounds",
        )
        .await;
    }
    refused(
        &store,
        &grounded("main", digest.0, &digest.1, 8),
        "milestone_task_moves_delegated",
    )
    .await;
    execute(
        &store,
        &format!(
            "INSERT INTO goal_delegation_grants (goal_id, version, digest, granted_by, created_at)
             VALUES (2, 1, '{HEX}', 'human:ana', 3);"
        ),
    )
    .await;
    accepted(&store, &grounded("main", digest.0, &digest.1, 8)).await;
    // The digest is checked before the row's shape, so these refuse only once it names a standing grant.
    for (actor, columns, values) in &ungrounded[2..] {
        refused(
            &store,
            &grounded(actor, columns, values, 8),
            "milestone_task_moves_grounds",
        )
        .await;
    }
    refused(
        &store,
        &grounded("main", digest.0, &digest.1.replace('a', "b"), 8),
        "milestone_task_moves_delegated",
    )
    .await;
    refused(
        &store,
        &grounded("main", digest.0, &digest.1, 2000),
        "milestone_task_moves_delegated",
    )
    .await;
    execute(
        &store,
        "INSERT INTO goal_delegation_revocations (goal_id, version, revoked_by, reason, created_at)
         VALUES (2, 1, 'human:ana', 'stop', 5);",
    )
    .await;
    refused(
        &store,
        &grounded("main", digest.0, &digest.1, 8),
        "milestone_task_moves_delegated",
    )
    .await;
    accepted(&store, &grounded("main", words.0, words.1, 8)).await;
    let read = store
        .write(async |tx| {
            sqlx::raw_sql(sqlx::AssertSqlSafe(grounded("main", words.0, words.1, 9)))
                .execute(tx.conn())
                .await?;
            moves::transfer_receipt(tx.conn(), "main", "move-9").await
        })
        .await
        .unwrap()
        .unwrap();
    assert_eq!(
        read.grounds,
        moves::Grounds::UserWords("Move T-2 to the web work".to_owned())
    );
}

#[tokio::test]
async fn a_pause_holds_a_moved_task_only_in_its_new_goal() {
    let pause = |goal: i64, key: &str| {
        format!(
            "INSERT INTO goal_controls (goal_id, action, version, actor, reason, request_key, created_at)
             VALUES ({goal}, 'pause', 1, 'human:ana', 'wait', '{key}', 6);"
        )
    };
    let resume = |goal: i64, key: &str| pause(goal, key).replace("'pause'", "'resume'");
    let (_dir, store) = store_with_goals().await;
    execute(&store, &transfer(2, 21, 31, "to-web")).await;
    let held = async || {
        let mut conn = store.read().acquire().await.unwrap();
        goal_controls::held(&mut conn)
            .await
            .unwrap()
            .into_keys()
            .collect::<Vec<_>>()
    };
    execute(&store, &pause(2, "p-2")).await;
    assert_eq!(held().await, [t(2)]);
    execute(&store, &resume(2, "r-2")).await;
    execute(&store, &pause(1, "p-1")).await;
    assert_eq!(held().await, [t(1)]);
}

/// A project that adopted and published tasks before this migration keeps every owner: the receipt and the adoption stay the first owners, and nothing moves.
#[tokio::test]
async fn an_upgraded_project_keeps_its_owners() {
    let dir = tempfile::tempdir().unwrap();
    let paths = fold_core::ProjectPaths::new(dir.path().join("project"));
    let mut conn = before_migration(&paths, "milestone task moves").await;
    sqlx::raw_sql(sqlx::AssertSqlSafe(format!(
        "BEGIN; {GOALS} {} COMMIT;",
        adopt_into_web("take", 3, "milestone_adoptions")
    )))
    .execute(&mut conn)
    .await
    .unwrap();
    drop(conn);
    let store = Store::open_project(&paths).await.unwrap();
    assert_eq!(
        owners(&store).await,
        [(t(1), ms(21)), (t(2), ms(21)), (t(3), ms(31))]
    );
    let mut conn = store.read().acquire().await.unwrap();
    let adopted = moves::ownership(&mut conn, t(3)).await.unwrap();
    assert_eq!(adopted.records.len(), 1);
    assert_eq!(adopted.records[0].kind, RecordKind::Adoption);
    let violations: Vec<(String,)> =
        sqlx::query_as("SELECT \"table\" FROM pragma_foreign_key_check")
            .fetch_all(&mut *conn)
            .await
            .unwrap();
    assert!(violations.is_empty(), "{violations:?}");
}

/// A project from before main could move a task keeps its moves, their owners and the turns charged to them once the table of moves is made again.
#[tokio::test]
async fn an_upgraded_project_keeps_its_moves_and_the_turns_they_own() {
    let dir = tempfile::tempdir().unwrap();
    let paths = fold_core::ProjectPaths::new(dir.path().join("project"));
    let mut conn = before_migration(&paths, "main adoptions and transfers").await;
    sqlx::raw_sql(sqlx::AssertSqlSafe(format!(
        "BEGIN; {GOALS} {}
         INSERT INTO agents (id, name, created_at) VALUES (1, 'builder', 0);
         INSERT INTO workers (id, agent_id, name, created_at) VALUES (1, 1, 'builder', 0);
         INSERT INTO worker_processes (id, agent_id, role, session_id, state, started_by, started_at)
             VALUES (1, 1, 'review_lead', 's-1', 'starting', 'main', 0);
         INSERT INTO worker_turns (worker_process_id, role, task_id, phase, owner_move_id, cost_micro_usd, input_tokens,
                                   output_tokens, cache_read_tokens, cache_write_tokens, failed, interrupted, created_at)
             VALUES (1, 'review_lead', 2, 'build', 1, 10, 0, 0, 0, 0, 0, 0, 9);
         COMMIT;",
        transfer(2, 21, 31, "keep")
    )))
    .execute(&mut conn)
    .await
    .unwrap();
    drop(conn);
    let store = Store::open_project(&paths).await.unwrap();
    assert_eq!(owners(&store).await, [(t(1), ms(21)), (t(2), ms(31))]);
    let mut conn = store.read().acquire().await.unwrap();
    let kept = moves::transfer_receipt(&mut conn, "human:ana", "keep")
        .await
        .unwrap()
        .unwrap();
    assert_eq!(kept.grounds, moves::Grounds::Person);
    let charged: Vec<(Option<i64>,)> = sqlx::query_as("SELECT owner_move_id FROM worker_turns")
        .fetch_all(&mut *conn)
        .await
        .unwrap();
    assert_eq!(charged, [(Some(1),)]);
    let violations: Vec<(String,)> =
        sqlx::query_as("SELECT \"table\" FROM pragma_foreign_key_check")
            .fetch_all(&mut *conn)
            .await
            .unwrap();
    assert!(violations.is_empty(), "{violations:?}");
}
