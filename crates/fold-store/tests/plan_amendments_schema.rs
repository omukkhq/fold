#![cfg(test)]

use fold_core::tasks::PlanRef;
use fold_core::tasks::amendments::{CandidateKind, Exposure, Failure, Operation, RetrySubject};
use fold_core::{GoalId, MilestoneId, TaskId, Timestamp};
use fold_store::tasks::candidates::{self, MilestoneScope, PlanCandidate, PlanDecision};
use fold_store::testing::{assert_append_only, execute};
use fold_store::{Store, StoreError};
use sqlx::Connection;

use crate::common::{before_migration, count, open};

const HEX: &str = "aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa";

/// Goal G-11 version 1 is approved, with milestones M-21 `cache` (criterion C1) and M-22 `sync`, and a person granted terms that permit publish, split, add_prerequisite and retry but not order: at most 2 tasks a revision, 3 delegated revisions and 1 retry of each failure, until time 1000. Tasks T-1 to T-12 exist.
const BASE: &str = "
    WITH RECURSIVE n (value) AS (SELECT 1 UNION ALL SELECT value + 1 FROM n WHERE value < 12)
    INSERT INTO tasks (id, number, title, created_by, created_at, updated_at)
        SELECT value, value, 'task', 'main', 0, 0 FROM n;
    INSERT INTO goals (id, number, owner, created_at) VALUES (1, 11, 'human:ana', 0);
    INSERT INTO milestones (number, goal_id, key, created_at) VALUES (21, 1, 'cache', 0), (22, 1, 'sync', 0);
    INSERT INTO goal_criteria VALUES (1, 1, 'C1', 1, 1, 'flow', 'Retains edits', ''), (1, 1, 'C2', 2, 0, 'human', 'Looks right', '');
    INSERT INTO milestone_versions VALUES (1, 1, 'cache', 1, 'Save'), (1, 1, 'sync', 2, 'Reconnect');
    INSERT INTO milestone_criteria VALUES (1, 1, 'cache', 1, 'C1');
    INSERT INTO goal_delegations VALUES (1, 1, 'aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa', 1, 1, 1, 0, 1, 1, 0, 2, 3, 1, 1000, NULL);
    INSERT INTO goal_versions (goal_id, version, outcome, rationale, created_by, created_at, request_key)
        VALUES (1, 1, 'Offline', '', 'human:ana', 0, 'draft');
    INSERT INTO goal_submissions VALUES (1, 1, 'main', 1);
    INSERT INTO goal_decisions VALUES (1, 1, 'approve', 'human:ana', 2, NULL);
    INSERT INTO goal_delegation_grants (goal_id, version, digest, granted_by, created_at)
        VALUES (1, 1, 'aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa', 'human:ana', 3);";

/// A candidate row of goal 1 version 1 on milestone `cache`, written by main.
fn candidate(name: &str, version: u32, kind: &str, keys: &[&str], revision: u32) -> String {
    let command: Vec<String> = keys.iter().map(|k| format!(r#"{{"key":"{k}"}}"#)).collect();
    let reason = if kind == "plan" { "NULL" } else { "'fits'" };
    format!(
        "INSERT INTO plan_candidates (name, version, summary, author, created_at, goal_id, goal_version, milestone_key,
             expected_plan_revision, command, review_all, request_key, kind, reason)
         VALUES ('{name}', {version}, 's', 'main', 10, 1, 1, 'cache', {revision}, '[{}]', 0, '{name}-{version}', '{kind}', {reason});",
        command.join(",")
    )
}

fn op(name: &str, position: u32, op: &str, columns: &str) -> String {
    format!(
        "INSERT INTO plan_operations (name, version, position, op, task_number, needs_number, new_key, criterion_key, evidence_number, flow_task_number)
         VALUES ('{name}', 1, {position}, '{op}', {columns});"
    )
}

fn split(name: &str, position: u32, task: u32, key: &str) -> String {
    op(
        name,
        position,
        "split",
        &format!("{task}, NULL, '{key}', NULL, NULL, NULL"),
    )
}

fn prerequisite(name: &str, position: u32, task: u32, needs: u32) -> String {
    op(
        name,
        position,
        "add_prerequisite",
        &format!("{task}, {needs}, NULL, NULL, NULL, NULL"),
    )
}

fn retry(name: &str, criterion: &str, key: &str) -> String {
    op(
        name,
        1,
        "retry",
        &format!("NULL, NULL, '{key}', '{criterion}', 1, NULL"),
    )
}

fn mapping(name: &str, version: u32, rows: &[(&str, u32)]) -> String {
    rows.iter()
        .enumerate()
        .map(|(index, (key, task))| {
            format!(
                "INSERT INTO plan_candidate_tasks VALUES ('{name}', {version}, {}, '{key}', {task});",
                index + 1
            )
        })
        .collect()
}

/// The adoption records of an adoption, at the positions of its operations.
fn adopted(name: &str, version: u32, tasks: &[u32]) -> String {
    tasks
        .iter()
        .enumerate()
        .map(|(index, task)| {
            format!(
                "INSERT INTO milestone_adoptions VALUES ('{name}', {version}, {}, {task});",
                index + 1
            )
        })
        .collect()
}

fn delegated(name: &str, revision: u32, at: i64) -> String {
    format!(
        "INSERT INTO plan_decisions (name, version, action, actor, created_at, reason, milestone_number, expected_plan_revision, delegation_digest)
         VALUES ('{name}', 1, 'delegated', 'main', {at}, 'within the terms', 21, {revision}, '{HEX}');"
    )
}

fn approved(name: &str, version: u32, revision: u32) -> String {
    format!(
        "INSERT INTO plan_decisions (name, version, action, actor, created_at, milestone_number, expected_plan_revision)
         VALUES ('{name}', {version}, 'approve_and_publish', 'human:ana', 20, 21, {revision});"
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

/// Runs `sql` in a write that never commits, so a later step of the test starts from the same rows.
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

async fn refused(store: &Store, sql: &str, reason: &str) {
    let error = attempt(store, sql).await.unwrap_err();
    assert!(error.contains(reason), "expected {reason}: {error}");
}

async fn base() -> (tempfile::TempDir, Store) {
    let (dir, _paths, store) = open().await;
    execute(&store, BASE).await;
    (dir, store)
}

#[tokio::test]
async fn each_kind_has_its_shape() {
    let (_dir, store) = base().await;
    refused(
        &store,
        &candidate("p", 1, "plan", &[], 0),
        "plan_candidates_kind_shape",
    )
    .await;
    refused(
        &store,
        &format!(
            "{}{}",
            split("a", 1, 1, "x"),
            candidate("a", 1, "amendment", &["x"], 0)
        )
        .replace("'fits'", "NULL"),
        "plan_candidates_kind_shape",
    )
    .await;
    refused(
        &store,
        &format!(
            "{}INSERT INTO plan_candidates (name, version, summary, author, created_at, command, review_all, request_key, kind, reason)
             VALUES ('a', 1, 's', 'main', 0, '[]', 0, 'a', 'amendment', 'fits');",
            prerequisite("a", 1, 1, 2)
        ),
        "plan_candidates_kind_shape",
    )
    .await;
    refused(
        &store,
        &format!(
            "{}{}",
            op("d", 1, "adopt", "4, NULL, NULL, NULL, NULL, NULL"),
            candidate("d", 1, "adoption", &["x"], 0)
        ),
        "plan_candidates_adoption_creates_nothing",
    )
    .await;
    refused(
        &store,
        &format!(
            "{}{}",
            prerequisite("p", 1, 1, 2),
            candidate("p", 1, "rewrite", &[], 0)
        ),
        "plan_candidates_kind_values",
    )
    .await;
    refused(
        &store,
        &candidate("p", 1, "plan", &["x"], 0)
            .replace("NULL);", &format!("'{}');", "r".repeat(2001))),
        "plan_candidates_reason_valid",
    )
    .await;
    attempt(&store, &candidate("p", 1, "plan", &["x"], 0))
        .await
        .unwrap();
}

#[tokio::test]
async fn operations_come_first_and_fit_the_kind() {
    let (_dir, store) = base().await;
    refused(
        &store,
        &format!(
            "{}{}",
            split("p", 1, 1, "x"),
            candidate("p", 1, "plan", &["x"], 0)
        ),
        "plan_candidates_operations",
    )
    .await;
    refused(
        &store,
        &candidate("a", 1, "amendment", &[], 0),
        "plan_candidates_operations",
    )
    .await;
    refused(
        &store,
        &format!(
            "{}{}",
            prerequisite("a", 2, 1, 2),
            candidate("a", 1, "amendment", &[], 0)
        ),
        "plan_candidates_operations",
    )
    .await;
    refused(
        &store,
        &format!(
            "{}{}",
            prerequisite("d", 1, 1, 2),
            candidate("d", 1, "adoption", &[], 0)
        ),
        "plan_candidates_operations",
    )
    .await;
    refused(
        &store,
        &format!(
            "{}{}",
            op("a", 1, "adopt", "4, NULL, NULL, NULL, NULL, NULL"),
            candidate("a", 1, "amendment", &[], 0)
        ),
        "plan_candidates_operations",
    )
    .await;
    refused(
        &store,
        &format!(
            "{}{}",
            split("a", 1, 1, "y"),
            candidate("a", 1, "amendment", &["x"], 0)
        ),
        "plan_candidates_operations",
    )
    .await;
    refused(
        &store,
        &format!(
            "{}{}",
            split("a", 1, 1, "x"),
            candidate("a", 1, "amendment", &["x", "loose"], 0)
        ),
        "plan_candidates_operations",
    )
    .await;
    refused(
        &store,
        &format!(
            "{}{}{}",
            split("a", 1, 1, "x"),
            retry("a", "C1", "x").replace("1, 'retry'", "2, 'retry'"),
            candidate("a", 1, "amendment", &["x"], 0)
        ),
        "plan_candidates_operations",
    )
    .await;
    attempt(
        &store,
        &format!(
            "{}{}{}",
            split("a", 1, 1, "x"),
            split("a", 2, 1, "y"),
            candidate("a", 1, "amendment", &["x", "y"], 0)
        ),
    )
    .await
    .unwrap();
    refused(&store, &split("a", 3, 1, "z"), "plan_operations_sealed").await;
    refused(&store, &prerequisite("orphan", 1, 1, 2), "FOREIGN KEY").await;
    assert_append_only(&store, "plan_operations").await;
}

#[tokio::test]
async fn each_operation_row_has_its_shape() {
    let (_dir, store) = base().await;
    for columns in [
        ("split", "1, 2, 'x', NULL, NULL, NULL"),
        ("order", "1, NULL, NULL, NULL, NULL, NULL"),
        ("add_prerequisite", "1, 2, 'x', NULL, NULL, NULL"),
        ("add_prerequisite", "1, NULL, NULL, NULL, NULL, NULL"),
        ("retry", "1, NULL, 'x', 'C1', 1, NULL"),
        ("retry", "NULL, NULL, 'x', 'C1', NULL, NULL"),
        ("retry", "NULL, NULL, 'x', 'C1', 1, 3"),
        ("adopt", "1, NULL, 'x', NULL, NULL, NULL"),
    ] {
        refused(
            &store,
            &op("a", 1, columns.0, columns.1),
            "plan_operations_shape",
        )
        .await;
    }
    refused(
        &store,
        &op("a", 1, "order", "1, 1, NULL, NULL, NULL, NULL"),
        "plan_operations_no_self_edge",
    )
    .await;
    let error = attempt(
        &store,
        &op("a", 1, "rewrite", "1, 2, NULL, NULL, NULL, NULL"),
    )
    .await
    .unwrap_err();
    assert!(
        error.contains("plan_operations_op_values") || error.contains("plan_operations_shape"),
        "{error}"
    );
    attempt(
        &store,
        &format!(
            "{}{}{}{}{}",
            op("a", 1, "order", "1, 2, NULL, NULL, NULL, NULL"),
            op("a", 2, "add_prerequisite", "1, NULL, 'x', NULL, NULL, NULL"),
            op("a", 3, "retry", "NULL, NULL, 'y', 'C1', 1, NULL"),
            op("a", 4, "retry", "NULL, NULL, 'z', NULL, NULL, 3"),
            candidate("a", 1, "amendment", &["x", "y", "z"], 0)
        ),
    )
    .await
    .unwrap();
}

#[tokio::test]
async fn served_criteria_belong_to_the_goal_version() {
    let (_dir, store) = base().await;
    let served = "INSERT INTO plan_candidate_criteria VALUES ('p', 1, 'C9');";
    refused(
        &store,
        &format!("{served}{}", candidate("p", 1, "plan", &["x"], 0)),
        "plan_candidates_criteria",
    )
    .await;
    refused(
        &store,
        "INSERT INTO plan_candidate_criteria VALUES ('s', 1, 'C1');
         INSERT INTO plan_candidates (name, version, summary, author, created_at, command, review_all, request_key)
         VALUES ('s', 1, 's', 'main', 0, '[{\"key\":\"x\"}]', 0, 's');",
        "plan_candidates_criteria",
    )
    .await;
    attempt(
        &store,
        &format!(
            "INSERT INTO plan_candidate_criteria VALUES ('p', 1, 'C1'), ('p', 1, 'C2');{}",
            candidate("p", 1, "plan", &["x"], 0)
        ),
    )
    .await
    .unwrap();
    refused(
        &store,
        "INSERT INTO plan_candidate_criteria VALUES ('p', 1, 'C3');",
        "plan_candidate_criteria_sealed",
    )
    .await;
    assert_append_only(&store, "plan_candidate_criteria").await;
}

#[tokio::test]
async fn main_publishes_the_first_plan_of_a_milestone_under_the_granted_terms() {
    let (_dir, store) = base().await;
    execute(&store, &candidate("p", 1, "plan", &["x", "y"], 0)).await;
    let publish = |extra: &str| format!("{}{extra}", mapping("p", 1, &[("x", 1), ("y", 2)]));
    refused(
        &store,
        &publish(&delegated("p", 0, 10).replace(HEX, &"b".repeat(64))),
        "plan_decisions_delegated",
    )
    .await;
    refused(
        &store,
        &publish(&delegated("p", 0, 1000)),
        "plan_decisions_delegated",
    )
    .await;
    refused(
        &store,
        &publish(&delegated("p", 0, 10).replace("'main', 10", "'other', 10")),
        "plan_decisions_scope",
    )
    .await;
    refused(
        &store,
        &publish(&format!(
            "INSERT INTO plan_decisions (name, version, action, actor, created_at, milestone_number, expected_plan_revision, delegation_digest)
             VALUES ('p', 1, 'approve_and_publish', 'human:ana', 20, 21, 0, '{HEX}');"
        )),
        "plan_decisions_delegation_digest",
    )
    .await;
    refused(
        &store,
        &publish(&delegated("p", 0, 10).replace(&format!("'{HEX}'"), "NULL")),
        "plan_decisions_delegated",
    )
    .await;
    attempt(&store, &publish(&delegated("p", 0, 10)))
        .await
        .unwrap();
    // A later full plan needs a person, whatever the terms say.
    execute(&store, &candidate("q", 1, "plan", &["z"], 1)).await;
    refused(
        &store,
        &format!("{}{}", mapping("q", 1, &[("z", 3)]), delegated("q", 1, 11)),
        "plan_decisions_delegated",
    )
    .await;
    attempt(
        &store,
        &format!("{}{}", mapping("q", 1, &[("z", 3)]), approved("q", 1, 1)),
    )
    .await
    .unwrap();
}

#[tokio::test]
async fn the_terms_bound_operations_tasks_and_revisions() {
    let (_dir, store) = base().await;
    let amendment = |name: &str, ops: &str, keys: &[&str], revision: u32| {
        format!("{ops}{}", candidate(name, 1, "amendment", keys, revision))
    };
    execute(
        &store,
        &amendment(
            "ordered",
            &op("ordered", 1, "order", "1, 2, NULL, NULL, NULL, NULL"),
            &[],
            0,
        ),
    )
    .await;
    refused(
        &store,
        &delegated("ordered", 0, 10),
        "plan_decisions_delegated",
    )
    .await;
    execute(
        &store,
        &amendment(
            "wide",
            &format!(
                "{}{}{}",
                split("wide", 1, 1, "a"),
                split("wide", 2, 1, "b"),
                split("wide", 3, 1, "c")
            ),
            &["a", "b", "c"],
            0,
        ),
    )
    .await;
    refused(
        &store,
        &format!(
            "{}{}",
            mapping("wide", 1, &[("a", 1), ("b", 2), ("c", 3)]),
            delegated("wide", 0, 10)
        ),
        "plan_decisions_delegated",
    )
    .await;
    for (revision, name) in ["r0", "r1", "r2"].into_iter().enumerate() {
        let revision = u32::try_from(revision).unwrap();
        execute(
            &store,
            &amendment(name, &prerequisite(name, 1, 4, 5), &[], revision),
        )
        .await;
        attempt(&store, &delegated(name, revision, 10))
            .await
            .unwrap();
    }
    execute(
        &store,
        &amendment("r3", &prerequisite("r3", 1, 4, 6), &[], 3),
    )
    .await;
    refused(&store, &delegated("r3", 3, 10), "plan_decisions_delegated").await;
    attempt(&store, &approved("r3", 1, 3)).await.unwrap();
    // An adoption needs no operation flag and neither uses nor counts toward the revision limit.
    execute(
        &store,
        &format!(
            "{}{}",
            op("adopt", 1, "adopt", "7, NULL, NULL, NULL, NULL, NULL"),
            candidate("adopt", 1, "adoption", &[], 4)
        ),
    )
    .await;
    attempt(
        &store,
        &format!("{}{}", adopted("adopt", 1, &[7]), delegated("adopt", 4, 10)),
    )
    .await
    .unwrap();
    let mut conn = store.read().acquire().await.unwrap();
    let (revisions, retries) =
        candidates::delegation_usage(&mut conn, GoalId::from_number(11).unwrap(), 1)
            .await
            .unwrap();
    assert_eq!((revisions, retries), (3, vec![]));
}

#[tokio::test]
async fn a_withdrawn_or_superseded_delegation_publishes_nothing() {
    let (_dir, store) = base().await;
    execute(
        &store,
        &format!(
            "{}{}",
            prerequisite("a", 1, 4, 5),
            candidate("a", 1, "amendment", &[], 0)
        ),
    )
    .await;
    execute(
        &store,
        "INSERT INTO goal_delegation_revocations VALUES (1, 1, 'human:ana', 'stop', 5);",
    )
    .await;
    refused(&store, &delegated("a", 0, 10), "plan_decisions_delegated").await;

    let (_dir, store) = base().await;
    execute(
        &store,
        &format!(
            "{}{}",
            prerequisite("a", 1, 4, 5),
            candidate("a", 1, "amendment", &[], 0)
        ),
    )
    .await;
    execute(
        &store,
        "INSERT INTO goal_criteria VALUES (1, 2, 'C1', 1, 1, 'flow', 'Retains edits', '');
         INSERT INTO milestone_versions VALUES (1, 2, 'cache', 1, 'Save');
         INSERT INTO goal_versions (goal_id, version, outcome, rationale, created_by, created_at, request_key)
             VALUES (1, 2, 'Offline', '', 'human:ana', 0, 'draft-2');
         INSERT INTO goal_submissions VALUES (1, 2, 'main', 1);
         INSERT INTO goal_decisions VALUES (1, 2, 'approve', 'human:ana', 4, NULL);",
    )
    .await;
    refused(&store, &delegated("a", 0, 10), "plan_decisions_delegated").await;
}

#[tokio::test]
async fn delegated_retries_stop_at_the_limit_of_each_failure() {
    let (_dir, store) = base().await;
    let retry_of = |name: &str, criterion: &str, key: &str, revision: u32| {
        format!(
            "{}{}",
            retry(name, criterion, key),
            candidate(name, 1, "amendment", &[key], revision)
        )
    };
    execute(&store, &retry_of("one", "C1", "fix", 0)).await;
    attempt(
        &store,
        &format!(
            "{}{}",
            mapping("one", 1, &[("fix", 7)]),
            delegated("one", 0, 10)
        ),
    )
    .await
    .unwrap();
    execute(&store, &retry_of("two", "C1", "fix", 1)).await;
    refused(
        &store,
        &format!(
            "{}{}",
            mapping("two", 1, &[("fix", 8)]),
            delegated("two", 1, 10)
        ),
        "plan_decisions_retry_limit",
    )
    .await;
    // A person may approve the retry the delegation refuses; that approval uses no delegated retry.
    attempt(
        &store,
        &format!(
            "{}{}",
            mapping("two", 1, &[("fix", 8)]),
            approved("two", 1, 1)
        ),
    )
    .await
    .unwrap();
    execute(
        &store,
        &format!(
            "{}{}",
            op("flow", 1, "retry", "NULL, NULL, 'fix', NULL, NULL, 3"),
            candidate("flow", 1, "amendment", &["fix"], 2)
        ),
    )
    .await;
    attempt(
        &store,
        &format!(
            "{}{}",
            mapping("flow", 1, &[("fix", 9)]),
            delegated("flow", 2, 10)
        ),
    )
    .await
    .unwrap();
    let mut conn = store.read().acquire().await.unwrap();
    let (revisions, retries) =
        candidates::delegation_usage(&mut conn, GoalId::from_number(11).unwrap(), 1)
            .await
            .unwrap();
    assert_eq!(revisions, 2);
    assert_eq!(
        retries,
        vec![
            (RetrySubject::Flow(TaskId::from_number(3).unwrap()), 1),
            (RetrySubject::Criterion("C1".into()), 1),
        ]
    );
}

#[tokio::test]
async fn an_adoption_maps_each_adopted_task_and_main_publishes_it_on_grounds() {
    let (_dir, store) = base().await;
    execute(
        &store,
        &format!(
            "{}{}{}",
            op("adopt", 1, "adopt", "4, NULL, NULL, NULL, NULL, NULL"),
            op("adopt", 2, "adopt", "5, NULL, NULL, NULL, NULL, NULL"),
            candidate("adopt", 1, "adoption", &[], 0)
        ),
    )
    .await;
    // Main publishes an adoption under the standing grant or with the user's words, but not after the grant expired.
    accepted(
        &store,
        &format!(
            "{}{}",
            adopted("adopt", 1, &[4, 5]),
            delegated("adopt", 0, 10)
        ),
    )
    .await;
    refused(
        &store,
        &format!(
            "{}{}",
            adopted("adopt", 1, &[4, 5]),
            delegated("adopt", 0, 2000)
        ),
        "plan_decisions_delegated",
    )
    .await;
    accepted(
        &store,
        &format!(
            "{}INSERT INTO plan_decisions (name, version, action, actor, created_at, reason, milestone_number, expected_plan_revision)
             VALUES ('adopt', 1, 'terminal_consent', 'main', 10, 'yes', 21, 0);",
            adopted("adopt", 1, &[4, 5])
        ),
    )
    .await;
    refused(
        &store,
        &format!(
            "{}{}",
            adopted("adopt", 1, &[5, 4]),
            approved("adopt", 1, 0)
        ),
        "plan_decisions_mapping",
    )
    .await;
    refused(
        &store,
        &format!("{}{}", adopted("adopt", 1, &[4]), approved("adopt", 1, 0)),
        "plan_decisions_mapping",
    )
    .await;
    // An adoption is no publication: receipt rows instead of adoption records do not seal it.
    refused(
        &store,
        &format!(
            "{}{}",
            mapping("adopt", 1, &[("T-4", 4), ("T-5", 5)]),
            approved("adopt", 1, 0)
        ),
        "plan_decisions_mapping",
    )
    .await;
    attempt(
        &store,
        &format!(
            "{}{}",
            adopted("adopt", 1, &[4, 5]),
            approved("adopt", 1, 0)
        ),
    )
    .await
    .unwrap();
    let mut conn = store.read().acquire().await.unwrap();
    let mut owners = candidates::owners(&mut conn).await.unwrap();
    owners.sort_unstable();
    let cache = MilestoneId::from_number(21).unwrap();
    assert_eq!(
        owners,
        [
            (TaskId::from_number(4).unwrap(), cache),
            (TaskId::from_number(5).unwrap(), cache)
        ]
    );
    let read = candidates::get(&mut conn, "adopt", None)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(
        read.decision.unwrap().tasks,
        [
            ("T-4".to_owned(), TaskId::from_number(4).unwrap()),
            ("T-5".to_owned(), TaskId::from_number(5).unwrap())
        ]
    );
    drop(conn);
    assert_append_only(&store, "milestone_adoptions").await;
    refused(
        &store,
        &adopted("adopt", 1, &[6]),
        "milestone_adoptions_sealed",
    )
    .await;
}

/// A task on the receipt of a stand-alone plan joins a milestone by an adoption record and keeps its receipt; a task joins at most one milestone, by its receipt or its adoption, and only an adoption has adoption records.
#[tokio::test]
async fn a_task_joins_one_milestone_and_keeps_the_receipt_of_its_stand_alone_plan() {
    let (_dir, store) = base().await;
    execute(
        &store,
        &format!(
            "INSERT INTO plan_candidates (name, version, summary, author, created_at, command, review_all, request_key)
                 VALUES ('loose', 1, 's', 'main', 9, '[{{\"key\":\"two\"}}]', 0, 'l1');
             {}
             INSERT INTO plan_decisions (name, version, action, actor, created_at) VALUES ('loose', 1, 'approve_and_publish', 'human:ana', 10);
             {}{}{}{}{}{}{}{}",
            mapping("loose", 1, &[("two", 2)]),
            candidate("cache", 1, "plan", &["one"], 0),
            mapping("cache", 1, &[("one", 1)]),
            approved("cache", 1, 0),
            op("adopt", 1, "adopt", "2, NULL, NULL, NULL, NULL, NULL"),
            op("adopt", 2, "adopt", "3, NULL, NULL, NULL, NULL, NULL"),
            candidate("adopt", 1, "adoption", &[], 1),
            adopted("adopt", 1, &[2, 3]),
            approved("adopt", 1, 1),
        ),
    )
    .await;
    let mut conn = store.read().acquire().await.unwrap();
    let mut owners = candidates::owners(&mut conn).await.unwrap();
    owners.sort_unstable();
    let cache = MilestoneId::from_number(21).unwrap();
    assert_eq!(
        owners,
        [
            (TaskId::from_number(1).unwrap(), cache),
            (TaskId::from_number(2).unwrap(), cache),
            (TaskId::from_number(3).unwrap(), cache)
        ]
    );
    assert!(
        candidates::owned_by_active_goal(&mut conn, TaskId::from_number(2).unwrap())
            .await
            .unwrap()
    );
    let loose = candidates::get(&mut conn, "loose", None)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(
        loose.decision.unwrap().tasks,
        [("two".to_owned(), TaskId::from_number(2).unwrap())]
    );
    drop(conn);

    let staged = |name: &str, task: u32| {
        format!(
            "{}{}",
            op(
                name,
                1,
                "adopt",
                &format!("{task}, NULL, NULL, NULL, NULL, NULL")
            ),
            candidate(name, 1, "adoption", &[], 2)
        )
    };
    execute(&store, &staged("again", 2)).await;
    refused(&store, &adopted("again", 1, &[2]), "UNIQUE").await;
    execute(&store, &staged("planned", 1)).await;
    refused(
        &store,
        &adopted("planned", 1, &[1]),
        "milestone_adoptions_one_owner",
    )
    .await;
    execute(&store, &candidate("more", 1, "plan", &["three"], 2)).await;
    refused(
        &store,
        &adopted("more", 1, &[4]),
        "milestone_adoptions_kind",
    )
    .await;
    refused(
        &store,
        &mapping("more", 1, &[("three", 3)]),
        "plan_candidate_tasks_one_owner",
    )
    .await;
}

#[tokio::test]
async fn the_rebuilt_decision_rules_still_hold() {
    let (_dir, store) = base().await;
    execute(&store, &candidate("p", 1, "plan", &["x"], 0)).await;
    execute(&store, &candidate("p", 2, "plan", &["x"], 0)).await;
    refused(
        &store,
        &format!("{}{}", mapping("p", 1, &[("x", 1)]), approved("p", 1, 0)),
        "plan_decisions_latest",
    )
    .await;
    refused(
        &store,
        &format!(
            "{}{}",
            mapping("p", 2, &[("x", 1)]),
            approved("p", 2, 0).replace("21, 0);", "22, 0);")
        ),
        "plan_decisions_scope",
    )
    .await;
    refused(
        &store,
        &format!("{}{}", mapping("p", 2, &[("y", 1)]), approved("p", 2, 0)),
        "plan_decisions_mapping",
    )
    .await;
    refused(
        &store,
        &format!("{}{}", candidate("p", 4, "plan", &["x"], 0), "SELECT 1;"),
        "plan_candidates_successor",
    )
    .await;
    attempt(
        &store,
        &format!("{}{}", mapping("p", 2, &[("x", 1)]), approved("p", 2, 0)),
    )
    .await
    .unwrap();
    execute(&store, &candidate("q", 1, "plan", &["x"], 2)).await;
    refused(
        &store,
        &format!("{}{}", mapping("q", 1, &[("x", 2)]), approved("q", 1, 2)),
        "plan_decisions_successor",
    )
    .await;
    for table in ["plan_candidates", "plan_decisions"] {
        assert_append_only(&store, table).await;
    }
}

fn amendment_candidate() -> PlanCandidate {
    let t = |n| TaskId::from_number(n).unwrap();
    PlanCandidate {
        name: "amend".into(),
        version: 1,
        summary: "Split and correct".into(),
        author: "main".into(),
        created_at: Timestamp::from_millis(10).unwrap(),
        source_draft: None,
        scope: Some(MilestoneScope {
            goal: GoalId::from_number(11).unwrap(),
            goal_version: 1,
            milestone: MilestoneId::from_number(21).unwrap(),
            expected_plan_revision: 0,
        }),
        command: r#"[{"key":"a"},{"key":"b"},{"key":"first"},{"key":"fix"},{"key":"flow"}]"#.into(),
        review_all: false,
        request_key: "amend".into(),
        thread: None,
        supplied_thread: false,
        kind: CandidateKind::Amendment,
        reason: Some("C1 failed".into()),
        criteria: vec!["C1".into(), "C2".into()],
        exposure: Exposure::default(),
        operations: vec![
            Operation::Split {
                task: t(1),
                into: vec!["a".into(), "b".into()],
            },
            Operation::Order {
                task: t(2),
                after: t(3),
            },
            Operation::AddPrerequisite {
                task: t(2),
                needs: PlanRef::Key("first".into()),
            },
            Operation::AddPrerequisite {
                task: t(3),
                needs: PlanRef::Existing(t(4)),
            },
            Operation::Retry {
                failure: Failure::Criterion {
                    key: "C1".into(),
                    evidence: 2,
                },
                task: "fix".into(),
            },
            Operation::Retry {
                failure: Failure::Flow { feature: t(1) },
                task: "flow".into(),
            },
            Operation::Split {
                task: t(5),
                into: vec![],
            },
        ],
        decision: None,
        latest_version: 1,
    }
}

#[tokio::test]
async fn the_store_writes_and_reads_every_operation() {
    let (_dir, store) = base().await;
    let mut written = amendment_candidate();
    let error = store
        .write(async |tx| candidates::insert(tx, &written).await)
        .await
        .unwrap_err();
    assert!(
        error
            .to_string()
            .contains("a split names at least one child")
    );
    written.operations.pop();
    store
        .write(async |tx| candidates::insert(tx, &written).await)
        .await
        .unwrap();
    assert_eq!(
        count(
            &store,
            "SELECT COUNT(*) FROM plan_operations WHERE op = 'split'"
        )
        .await,
        2
    );
    let mut conn = store.read().acquire().await.unwrap();
    assert_eq!(
        candidates::get(&mut conn, "amend", None).await.unwrap(),
        Some(written.clone())
    );
    drop(conn);
    let decision = PlanDecision {
        action: "delegated".into(),
        actor: "main".into(),
        at: Timestamp::from_millis(11).unwrap(),
        reason: Some("within the terms".into()),
        tasks: ["a", "b", "first", "fix", "flow"]
            .into_iter()
            .zip(6..)
            .map(|(key, number)| (key.to_owned(), TaskId::from_number(number).unwrap()))
            .collect(),
        delegation_digest: Some(HEX.into()),
    };
    // The terms permit no order operation, so the database refuses this delegated decision.
    let error = store
        .write(async |tx| candidates::decide(tx, &written, &decision).await)
        .await
        .unwrap_err();
    assert!(
        error.to_string().contains("plan_decisions_delegated"),
        "{error}"
    );
    let human = PlanDecision {
        action: "approve_and_publish".into(),
        actor: "human:ana".into(),
        reason: None,
        delegation_digest: None,
        ..decision.clone()
    };
    store
        .write(async |tx| candidates::decide(tx, &written, &human).await)
        .await
        .unwrap();
    let mut conn = store.read().acquire().await.unwrap();
    written.decision = Some(human);
    assert_eq!(
        candidates::get(&mut conn, "amend", None).await.unwrap(),
        Some(written)
    );
}

#[tokio::test]
async fn a_delegated_decision_reads_back_with_its_digest_and_mapping() {
    let (_dir, store) = base().await;
    let written = PlanCandidate {
        name: "grow".into(),
        command: r#"[{"key":"a"}]"#.into(),
        request_key: "grow".into(),
        criteria: vec!["C1".into()],
        operations: vec![Operation::Split {
            task: TaskId::from_number(1).unwrap(),
            into: vec!["a".into()],
        }],
        ..amendment_candidate()
    };
    let decision = PlanDecision {
        action: "delegated".into(),
        actor: "main".into(),
        at: Timestamp::from_millis(11).unwrap(),
        reason: Some("a split within the terms".into()),
        tasks: vec![("a".into(), TaskId::from_number(6).unwrap())],
        delegation_digest: Some(HEX.into()),
    };
    store
        .write(async |tx| {
            candidates::insert(tx, &written).await?;
            candidates::decide(tx, &written, &decision).await
        })
        .await
        .unwrap();
    let mut conn = store.read().acquire().await.unwrap();
    let read = candidates::get(&mut conn, "grow", None)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(read.decision, Some(decision));
    assert_eq!(
        candidates::owners(&mut conn).await.unwrap(),
        [(
            TaskId::from_number(6).unwrap(),
            MilestoneId::from_number(21).unwrap()
        )]
    );
}

/// The copy keeps every historical row, also those a rule written later would refuse: a candidate whose draft has since been published, a superseded version, terminal consent and a plan of a goal achieved after it was published.
#[tokio::test]
async fn the_rebuild_keeps_every_historical_row_and_rule() {
    let dir = tempfile::tempdir().unwrap();
    let paths = fold_core::ProjectPaths::new(dir.path().join("project"));
    let mut conn = before_migration(&paths, "plan amendments").await;
    sqlx::raw_sql(
        "BEGIN;
         INSERT INTO revisions (id, number, hash, tree_hash, created_at) VALUES (1, 1, 'h1', 't1', 0);
         WITH RECURSIVE n (value) AS (SELECT 1 UNION ALL SELECT value + 1 FROM n WHERE value < 4)
         INSERT INTO tasks (id, number, title, created_by, created_at, updated_at)
             SELECT value, value, 'task', 'main', 0, 0 FROM n;
         INSERT INTO goals (id, number, owner, created_at) VALUES (1, 11, 'human:ana', 0);
         INSERT INTO milestones (number, goal_id, key, created_at) VALUES (21, 1, 'cache', 0), (22, 1, 'sync', 0);
         INSERT INTO goal_criteria VALUES (1, 1, 'C1', 1, 1, 'human', 'Works', '');
         INSERT INTO milestone_versions VALUES (1, 1, 'cache', 1, 'Save'), (1, 1, 'sync', 2, 'Sync');
         INSERT INTO goal_versions (goal_id, version, outcome, rationale, created_by, created_at, request_key)
             VALUES (1, 1, 'Offline', '', 'human:ana', 0, 'draft');
         INSERT INTO goal_submissions VALUES (1, 1, 'main', 1);
         INSERT INTO goal_decisions VALUES (1, 1, 'approve', 'human:ana', 2, NULL);
         INSERT INTO task_plans (id, name, author_human, state, created_at, updated_at) VALUES (1, 'draft', 'ana', 'drafting', 0, 0);
         INSERT INTO plan_candidates (name, version, summary, author, created_at, source_draft, goal_id, goal_version,
             milestone_key, expected_plan_revision, command, review_all, request_key)
             VALUES ('cache', 1, 's', 'human:ana', 3, 'draft', 1, 1, 'cache', 0, '[{\"key\":\"one\"}]', 0, 'c1');
         INSERT INTO plan_decisions (name, version, action, actor, created_at, reason)
             VALUES ('cache', 1, 'request_changes', 'human:ana', 5, 'smaller');
         INSERT INTO plan_candidates (name, version, summary, author, created_at, source_draft, goal_id, goal_version,
             milestone_key, expected_plan_revision, command, review_all, request_key)
             VALUES ('cache', 2, 's', 'human:ana', 4, 'draft', 1, 1, 'cache', 0, '[{\"key\":\"one\"}]', 1, 'c2');
         INSERT INTO plan_candidate_tasks VALUES ('cache', 2, 1, 'one', 1);
         INSERT INTO plan_decisions (name, version, action, actor, created_at, milestone_number, expected_plan_revision)
             VALUES ('cache', 2, 'approve_and_publish', 'human:ana', 6, 21, 0);
         UPDATE task_plans SET state = 'published', summary = 's', approval = 'ok', approved_at = 6, published_at = 6 WHERE id = 1;
         INSERT INTO plan_candidates (name, version, summary, author, created_at, goal_id, goal_version,
             milestone_key, expected_plan_revision, command, review_all, request_key)
             VALUES ('sync', 1, 's', 'main', 7, 1, 1, 'sync', 0, '[{\"key\":\"two\"}]', 0, 's1');
         INSERT INTO plan_candidate_tasks VALUES ('sync', 1, 1, 'two', 2);
         INSERT INTO plan_decisions (name, version, action, actor, created_at, reason, milestone_number, expected_plan_revision)
             VALUES ('sync', 1, 'terminal_consent', 'main', 8, 'yes', 22, 0);
         INSERT INTO plan_candidates (name, version, summary, author, created_at, command, review_all, request_key)
             VALUES ('loose', 1, 's', 'main', 9, '[{\"key\":\"three\"}]', 0, 'l1');
         INSERT INTO plan_candidate_tasks VALUES ('loose', 1, 1, 'three', 3);
         INSERT INTO plan_decisions (name, version, action, actor, created_at) VALUES ('loose', 1, 'approve_and_publish', 'human:ana', 10);
         INSERT INTO criterion_evidence (goal_id, version, criterion_key, number, actor, created_at, passed, revision_number, note, scope, request_key)
             VALUES (1, 1, 'C1', 1, 'human:ana', 11, 1, 1, 'verified', 'scope', 'proof');
         INSERT INTO goal_outcome_proof VALUES (1, 1, 'C1', 1);
         INSERT INTO goal_outcomes VALUES (1, 1, 1, 12);
         COMMIT;",
    )
    .execute(&mut conn)
    .await
    .unwrap();
    let before = objects(&mut conn).await;
    conn.close().await.unwrap();

    let store = Store::open_project(&paths).await.unwrap();
    let mut conn = store.read().acquire().await.unwrap();
    let after = objects(&mut conn).await;
    let added = [
        "table milestone_adoptions",
        "table plan_candidate_criteria",
        "table plan_operations",
        "trigger milestone_adoptions_kind",
        "trigger milestone_adoptions_one_owner",
        "trigger milestone_adoptions_sealed",
        "trigger plan_candidate_tasks_one_owner",
        "trigger plan_candidate_criteria_sealed",
        "trigger plan_candidates_criteria",
        "trigger plan_candidates_operations",
        "trigger plan_decisions_delegated",
        "trigger plan_decisions_goal_cancelled",
        "trigger plan_decisions_retry_limit",
        "trigger plan_operations_sealed",
        // The later migration of what a revision brings in.
        "table plan_candidate_exposure",
        "table plan_candidate_spend",
        "trigger plan_candidate_exposure_sealed",
        "trigger plan_candidate_spend_sealed",
        "trigger plan_decisions_delegated_boundaries",
        // The later migration of a task's later owners, whose current owner view and evidence rule read the goal from the ownership records.
        "table milestone_task_moves",
        "trigger milestone_task_moves_adoption",
        "view milestone_task_latest",
        "view milestone_task_records",
    ];
    let mut expected: Vec<String> = before
        .iter()
        .filter(|name| *name != "trigger criterion_evidence_owned")
        .cloned()
        .chain(added.iter().map(|name| (*name).to_owned()))
        .collect();
    expected.sort();
    assert_eq!(after, expected);
    let violations: Vec<(String,)> =
        sqlx::query_as("SELECT \"table\" FROM pragma_foreign_key_check")
            .fetch_all(&mut *conn)
            .await
            .unwrap();
    assert!(violations.is_empty(), "{violations:?}");
    let cache = candidates::get(&mut conn, "cache", Some(2))
        .await
        .unwrap()
        .unwrap();
    assert_eq!(cache.kind, CandidateKind::Plan);
    assert_eq!(cache.source_draft.as_deref(), Some("draft"));
    assert_eq!(
        cache.decision.unwrap().tasks,
        [("one".to_owned(), TaskId::from_number(1).unwrap())]
    );
    let older = candidates::get(&mut conn, "cache", Some(1))
        .await
        .unwrap()
        .unwrap();
    assert_eq!(older.decision.unwrap().reason.as_deref(), Some("smaller"));
    let sync = candidates::get(&mut conn, "sync", None)
        .await
        .unwrap()
        .unwrap();
    let consent = sync.decision.unwrap();
    assert_eq!(
        (consent.action.as_str(), consent.delegation_digest),
        ("terminal_consent", None)
    );
    let mut owners = candidates::owners(&mut conn).await.unwrap();
    owners.sort_unstable();
    assert_eq!(
        owners,
        [
            (
                TaskId::from_number(1).unwrap(),
                MilestoneId::from_number(21).unwrap()
            ),
            (
                TaskId::from_number(2).unwrap(),
                MilestoneId::from_number(22).unwrap()
            )
        ]
    );
    assert!(
        !candidates::owned_by_active_goal(&mut conn, TaskId::from_number(1).unwrap())
            .await
            .unwrap(),
        "the work of an achieved goal is not the work of an active goal"
    );
    drop(conn);
    // The goal is achieved, so the recreated rule refuses another milestone plan.
    execute(
        &store,
        "INSERT INTO plan_candidates (name, version, summary, author, created_at, goal_id, goal_version,
             milestone_key, expected_plan_revision, command, review_all, request_key)
             VALUES ('cache', 3, 's', 'human:ana', 13, 1, 1, 'cache', 1, '[{\"key\":\"four\"}]', 0, 'c3');",
    )
    .await;
    refused(
        &store,
        "INSERT INTO plan_candidate_tasks VALUES ('cache', 3, 1, 'four', 4);
         INSERT INTO plan_decisions (name, version, action, actor, created_at, milestone_number, expected_plan_revision)
             VALUES ('cache', 3, 'approve_and_publish', 'human:ana', 14, 21, 1);",
        "plan_decisions_unachieved",
    )
    .await;
}

#[tokio::test]
async fn only_a_milestone_receipt_of_an_unachieved_approved_goal_makes_active_goal_work() {
    let (_dir, store) = base().await;
    execute(
        &store,
        &format!(
            "{}{}{}
             INSERT INTO plan_candidates (name, version, summary, author, created_at, command, review_all, request_key)
                 VALUES ('loose', 1, 's', 'main', 9, '[{{\"key\":\"two\"}}]', 0, 'l1');
             INSERT INTO plan_candidate_tasks VALUES ('loose', 1, 1, 'two', 2);
             INSERT INTO plan_decisions (name, version, action, actor, created_at) VALUES ('loose', 1, 'approve_and_publish', 'human:ana', 10);
             {}",
            candidate("cache", 1, "plan", &["one"], 0),
            mapping("cache", 1, &[("one", 1)]),
            approved("cache", 1, 0),
            candidate("staged", 1, "plan", &["three"], 1),
        ),
    )
    .await;
    let mut conn = store.read().acquire().await.unwrap();
    for (task, owned) in [(1, true), (2, false), (3, false), (4, false)] {
        assert_eq!(
            candidates::owned_by_active_goal(&mut conn, TaskId::from_number(task).unwrap())
                .await
                .unwrap(),
            owned,
            "T-{task}"
        );
    }
}

/// Every table, index and trigger that is on, or names, the two rebuilt tables.
async fn objects(conn: &mut sqlx::SqliteConnection) -> Vec<String> {
    sqlx::query_scalar::<_, String>(
        "SELECT type || ' ' || name FROM sqlite_master
         WHERE name NOT LIKE 'sqlite_autoindex%' AND (tbl_name IN ('plan_candidates', 'plan_decisions')
            OR sql LIKE '%plan_candidates%' OR sql LIKE '%plan_decisions%')
         ORDER BY 1",
    )
    .fetch_all(conn)
    .await
    .unwrap()
}

/// The base terms name no provider, payer or external resource and, written in the first encoding, no spending ceiling: a delegated publication that brings in any of them is refused, while a person may still publish it.
#[tokio::test]
async fn a_delegated_publication_never_crosses_a_boundary_the_terms_leave_out() {
    let (_dir, store) = base().await;
    let publish = |name: &str, exposure: &str| {
        format!(
            "{exposure}{}{}{}",
            candidate(name, 1, "plan", &["x"], 0),
            mapping(name, 1, &[("x", 1)]),
            delegated(name, 0, 10),
        )
    };
    for (name, exposure) in [
        (
            "provider",
            "INSERT INTO plan_candidate_exposure VALUES ('provider', 1, 'provider', 'together');",
        ),
        (
            "payer",
            "INSERT INTO plan_candidate_exposure VALUES ('payer', 1, 'payer', 'work');",
        ),
        (
            "resource",
            "INSERT INTO plan_candidate_exposure VALUES ('resource', 1, 'external_resource', 'bucket');",
        ),
        (
            "spend",
            "INSERT INTO plan_candidate_spend VALUES ('spend', 1, 1);",
        ),
    ] {
        refused(
            &store,
            &publish(name, exposure),
            "plan_decisions_delegated_boundaries",
        )
        .await;
    }
    attempt(
        &store,
        &format!(
            "INSERT INTO plan_candidate_exposure VALUES ('provider', 1, 'provider', 'together');{}{}{}",
            candidate("provider", 1, "plan", &["x"], 0),
            mapping("provider", 1, &[("x", 1)]),
            approved("provider", 1, 0),
        ),
    )
    .await
    .unwrap();
    refused(
        &store,
        "INSERT INTO plan_candidate_exposure VALUES ('provider', 1, 'payer', 'work');",
        "plan_candidate_exposure_sealed",
    )
    .await;
    assert_append_only(&store, "plan_candidate_exposure").await;
    let mut conn = store.read().acquire().await.unwrap();
    let read = candidates::get(&mut conn, "provider", None)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(
        read.exposure.providers,
        ["together".to_owned()].into_iter().collect()
    );
}
