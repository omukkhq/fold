#![cfg(test)]

use std::collections::BTreeSet;

use fold_core::tasks::delegation::{DelegatedOp, Delegation, Limits};
use fold_core::tasks::goals::{CriterionDraft, GoalDraft, MilestoneDraft, ProofKind};
use fold_core::{GoalId, Timestamp};
use fold_store::tasks::goals::{self, Grant, NewVersion, Revocation};
use fold_store::testing::{assert_append_only, execute};
use fold_store::{Store, StoreError};

use crate::common::open;

const HEX: &str = "aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa";
const OTHER_HEX: &str = "bbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbb";

/// Goal 1 with version 1 not yet written, so a test can seal terms with it.
const GOAL: &str =
    "INSERT INTO goals (id, number, owner, created_at) VALUES (1, 11, 'human:ana', 0);
    INSERT INTO milestones (number, goal_id, key, created_at) VALUES (21, 1, 'cache', 0);";

fn terms_row(version: u32, expires_at: &str) -> String {
    format!(
        "INSERT INTO goal_delegations VALUES (1, {version}, '{HEX}', 1, 1, 1, 0, 0, 1, 0, 5, 3, 2, {expires_at}, NULL);"
    )
}

fn version_row(version: u32) -> String {
    format!(
        "INSERT INTO goal_criteria VALUES (1, {version}, 'C1', 1, 1, 'flow', 'Retains edits', '');
         INSERT INTO milestone_versions VALUES (1, {version}, 'cache', 1, 'Save');
         INSERT INTO goal_versions (goal_id, version, outcome, rationale, created_by, created_at, request_key)
             VALUES (1, {version}, 'Offline', '', 'human:ana', 0, 'draft-{version}');"
    )
}

fn approve(version: u32) -> String {
    format!(
        "INSERT INTO goal_submissions VALUES (1, {version}, 'main', 1);
         INSERT INTO goal_decisions VALUES (1, {version}, 'approve', 'human:ana', 2, NULL);"
    )
}

fn grant_row(version: u32, digest: &str, at: i64) -> String {
    format!(
        "INSERT INTO goal_delegation_grants (goal_id, version, digest, granted_by, created_at)
         VALUES (1, {version}, '{digest}', 'human:ana', {at});"
    )
}

/// Runs `sql` in one write and commits it when every statement and the deferred checks pass.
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
async fn terms_and_their_sets_are_sealed_with_the_version() {
    let (_dir, store) = store_with_goal().await;
    let sets = [
        ("goal_delegation_areas", "'backend'", "'docs'"),
        ("goal_delegation_kinds", "'proposal'", "'human'"),
        ("goal_delegation_models", "'opus'", "'sonnet'"),
        ("goal_delegation_review_areas", "'backend'", "'docs'"),
    ];
    let mut before = terms_row(1, "NULL");
    for (table, value, _) in sets {
        before.push_str(&format!("INSERT INTO {table} VALUES (1, 1, {value});"));
    }
    before.push_str(&version_row(1));
    attempt(&store, &before).await.unwrap();
    refused(&store, &terms_row(1, "NULL"), "goal_delegations_sealed").await;
    for (table, _, later) in sets {
        refused(
            &store,
            &format!("INSERT INTO {table} VALUES (1, 1, {later});"),
            &format!("{table}_sealed"),
        )
        .await;
    }
    for table in [
        "goal_delegations",
        "goal_delegation_areas",
        "goal_delegation_kinds",
        "goal_delegation_models",
        "goal_delegation_review_areas",
    ] {
        assert_append_only(&store, table).await;
    }
}

fn second_terms_row(version: u32, spend: &str) -> String {
    format!(
        "INSERT INTO goal_delegations VALUES (1, {version}, '{HEX}', 2, 1, 1, 0, 0, 1, 0, 5, 3, 2, NULL, {spend});"
    )
}

#[tokio::test]
async fn boundaries_are_sealed_with_the_version_and_need_the_second_encoding() {
    let (_dir, store) = store_with_goal().await;
    let sets = [
        ("goal_delegation_providers", "'openai-codex'", "'together'"),
        ("goal_delegation_payers", "'work'", "'home'"),
        ("goal_delegation_resources", "'hosted queue'", "'bucket'"),
    ];
    for (table, value, _) in sets {
        refused(
            &store,
            &format!(
                "{}INSERT INTO {table} VALUES (1, 1, {value});{}",
                terms_row(1, "NULL"),
                version_row(1)
            ),
            &format!("{table}_sealed"),
        )
        .await;
    }
    refused(
        &store,
        &format!(
            "{}{}",
            terms_row(1, "NULL").replace(", NULL);", ", 5);"),
            version_row(1)
        ),
        "goal_delegations_spend_encoding",
    )
    .await;
    refused(
        &store,
        &format!("{}{}", second_terms_row(1, "0"), version_row(1)),
        "goal_delegations_spend_range",
    )
    .await;
    refused(
        &store,
        &format!(
            "{}INSERT INTO goal_delegation_providers VALUES (1, 1, 'Open AI');{}",
            second_terms_row(1, "NULL"),
            version_row(1)
        ),
        "goal_delegation_providers_name",
    )
    .await;
    let mut before = second_terms_row(1, "1000000");
    for (table, value, _) in sets {
        before.push_str(&format!("INSERT INTO {table} VALUES (1, 1, {value});"));
    }
    before.push_str(&version_row(1));
    attempt(&store, &before).await.unwrap();
    for (table, _, later) in sets {
        refused(
            &store,
            &format!("INSERT INTO {table} VALUES (1, 1, {later});"),
            &format!("{table}_sealed"),
        )
        .await;
        assert_append_only(&store, table).await;
    }
}

#[tokio::test]
async fn terms_need_a_version_an_operation_and_valid_values() {
    let (_dir, store) = store_with_goal().await;
    refused(&store, &terms_row(1, "NULL"), "FOREIGN KEY").await;
    refused(
        &store,
        &format!(
            "INSERT INTO goal_delegations VALUES (1, 1, '{HEX}', 1, 0, 0, 0, 0, 0, 0, 5, 3, 2, NULL, NULL);{}",
            version_row(1)
        ),
        "goal_delegations_some_operation",
    )
    .await;
    refused(
        &store,
        &format!(
            "{}{}",
            terms_row(1, "NULL").replace(HEX, &HEX.to_uppercase()),
            version_row(1)
        ),
        "goal_delegations_digest_hex",
    )
    .await;
    refused(
        &store,
        &format!(
            "{}INSERT INTO goal_delegation_areas VALUES (1, 1, 'Back End');{}",
            terms_row(1, "NULL"),
            version_row(1)
        ),
        "goal_delegation_areas_name",
    )
    .await;
    refused(
        &store,
        &format!(
            "{}INSERT INTO goal_delegation_kinds VALUES (1, 1, 'design');{}",
            terms_row(1, "NULL"),
            version_row(1)
        ),
        "goal_delegation_kinds_values",
    )
    .await;
    refused(
        &store,
        &format!(
            "{}INSERT INTO goal_delegation_models VALUES (1, 1, ' ');{}",
            terms_row(1, "NULL"),
            version_row(1)
        ),
        "goal_delegation_models_present",
    )
    .await;
    refused(
        &store,
        &format!(
            "INSERT INTO goal_delegations VALUES (1, 1, '{HEX}', 1, 1, 0, 0, 0, 0, 0, 101, 3, 2, NULL, NULL);{}",
            version_row(1)
        ),
        "goal_delegations_task_limit",
    )
    .await;
    attempt(
        &store,
        &format!("{}{}", terms_row(1, "NULL"), version_row(1)),
    )
    .await
    .unwrap();
}

#[tokio::test]
async fn a_grant_names_the_exact_terms_of_the_active_version() {
    let (_dir, store) = store_with_goal().await;
    execute(
        &store,
        &format!("{}{}", terms_row(1, "100"), version_row(1)),
    )
    .await;
    refused(
        &store,
        &grant_row(1, HEX, 3),
        "goal_delegation_grants_active",
    )
    .await;
    execute(&store, &approve(1)).await;
    refused(
        &store,
        &grant_row(1, OTHER_HEX, 3),
        "goal_delegation_grants_digest",
    )
    .await;
    refused(
        &store,
        &grant_row(1, HEX, 100),
        "goal_delegation_grants_active",
    )
    .await;
    refused(
        &store,
        &grant_row(1, HEX, 3).replace("'human:ana'", "'main'"),
        "goal_delegation_grants_human",
    )
    .await;
    attempt(&store, &grant_row(1, HEX, 99)).await.unwrap();
    assert!(
        attempt(&store, &grant_row(1, HEX, 99))
            .await
            .unwrap_err()
            .contains("UNIQUE")
    );
    assert_append_only(&store, "goal_delegation_grants").await;
}

#[tokio::test]
async fn a_newer_approval_ends_grants_and_withdrawals_of_the_old_version() {
    let (_dir, store) = store_with_goal().await;
    execute(
        &store,
        &format!("{}{}{}", terms_row(1, "NULL"), version_row(1), approve(1)),
    )
    .await;
    let revoke = "INSERT INTO goal_delegation_revocations VALUES (1, 1, 'human:ana', 'stop', 5);";
    refused(&store, revoke, "FOREIGN KEY").await;
    execute(&store, &grant_row(1, HEX, 3)).await;
    refused(
        &store,
        &revoke.replace("'stop'", "' '"),
        "goal_delegation_revocations_reason",
    )
    .await;
    refused(
        &store,
        &revoke.replace("'human:ana'", "'main'"),
        "goal_delegation_revocations_human",
    )
    .await;
    execute(
        &store,
        &format!("{}{}{}", terms_row(2, "NULL"), version_row(2), approve(2)),
    )
    .await;
    refused(&store, revoke, "goal_delegation_revocations_active").await;
    refused(
        &store,
        &grant_row(1, HEX, 6),
        "goal_delegation_grants_active",
    )
    .await;
    attempt(&store, &grant_row(2, HEX, 6)).await.unwrap();
    attempt(&store, &revoke.replace("(1, 1,", "(1, 2,"))
        .await
        .unwrap();
    assert_append_only(&store, "goal_delegation_revocations").await;
}

fn bounded() -> GoalDraft {
    GoalDraft {
        outcome: "Save one issue offline".into(),
        rationale: String::new(),
        constraints: Vec::new(),
        exclusions: Vec::new(),
        criteria: vec![CriterionDraft {
            key: "C1".into(),
            required: true,
            proof: ProofKind::Flow,
            expect: "Retains edits".into(),
            target: String::new(),
        }],
        milestones: vec![MilestoneDraft {
            key: "cache".into(),
            outcome: "Queue changes".into(),
            criteria: vec!["C1".into()],
            needs: Vec::new(),
        }],
        delegation: Some(Delegation {
            operations: [DelegatedOp::Publish, DelegatedOp::Retry]
                .into_iter()
                .collect(),
            areas: ["backend".to_owned(), "frontend".to_owned()]
                .into_iter()
                .collect(),
            kinds: ["proposal".to_owned(), "human".to_owned()]
                .into_iter()
                .collect(),
            models: ["opus".to_owned()].into_iter().collect(),
            human_review_areas: ["frontend".to_owned()].into_iter().collect(),
            allow_main_approves: true,
            limits: Limits {
                max_tasks_per_revision: 7,
                max_revisions: 4,
                max_retries: 0,
            },
            expires_at: Some(Timestamp::from_millis(5_000).unwrap()),
            providers: ["openai-codex".to_owned()].into_iter().collect(),
            payers: ["work".to_owned()].into_iter().collect(),
            max_spend_micro_usd: Some(25_000_000),
            external_resources: ["hosted queue".to_owned()].into_iter().collect(),
        }),
    }
}

#[tokio::test]
async fn the_store_writes_reads_grants_and_withdraws_a_delegation() {
    let (_dir, paths, store) = open().await;
    let draft = bounded();
    let saved = store
        .write(async |tx| {
            goals::insert(
                tx,
                NewVersion {
                    goal: None,
                    version: 1,
                    actor: "human:ana",
                    now: Timestamp::from_millis(100).unwrap(),
                    request_key: "bounded",
                    draft: draft.validate().unwrap(),
                },
            )
            .await
        })
        .await
        .unwrap();
    let goal = saved.summary.goal;
    let mut plain = draft.clone();
    plain.delegation = None;
    plain.outcome = "Plan by plan".into();
    let other = store
        .write(async |tx| {
            goals::insert(
                tx,
                NewVersion {
                    goal: None,
                    version: 1,
                    actor: "human:ana",
                    now: Timestamp::from_millis(100).unwrap(),
                    request_key: "plain",
                    draft: plain.validate().unwrap(),
                },
            )
            .await
        })
        .await
        .unwrap();
    store.close().await.unwrap();

    let store = Store::open_project(&paths).await.unwrap();
    let mut conn = store.read().acquire().await.unwrap();
    let read = goals::get(&mut conn, goal, Some(1)).await.unwrap().unwrap();
    assert_eq!(read.draft, draft);
    let terms = draft.delegation.clone().unwrap();
    let digest = terms.digest(goal, 1);
    let record = goals::delegation(&mut conn, goal, 1)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(record.terms, terms);
    assert_eq!(record.digest, digest);
    assert_eq!((record.grant, record.revocation), (None, None));
    let plain_goal = other.summary.goal;
    assert_eq!(
        goals::get(&mut conn, plain_goal, Some(1))
            .await
            .unwrap()
            .unwrap()
            .draft
            .delegation,
        None
    );
    assert_eq!(
        goals::delegation(&mut conn, plain_goal, 1).await.unwrap(),
        None
    );
    assert_eq!(
        goals::delegation(&mut conn, GoalId::from_number(99).unwrap(), 1)
            .await
            .unwrap(),
        None
    );
    drop(conn);

    let at = |millis| Timestamp::from_millis(millis).unwrap();
    store
        .write(async |tx| {
            let mut summary = goals::get(tx.conn(), goal, Some(1)).await?.unwrap().summary;
            goals::submit(tx, &mut summary, "main", at(200)).await?;
            goals::decide(
                tx,
                &mut summary,
                "human:ana",
                at(300),
                fold_core::tasks::goals::GoalDecision::Approve,
                None,
            )
            .await?;
            goals::grant(tx, goal, 1, &digest, "human:ana", at(300)).await
        })
        .await
        .unwrap();
    store
        .write(async |tx| goals::revoke(tx, goal, 1, "human:bea", "too wide", at(400)).await)
        .await
        .unwrap();
    let mut conn = store.read().acquire().await.unwrap();
    let record = goals::delegation(&mut conn, goal, 1)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(
        record.grant,
        Some(Grant {
            digest,
            granted_by: "human:ana".into(),
            at: at(300),
        })
    );
    assert_eq!(
        record.revocation,
        Some(Revocation {
            revoked_by: "human:bea".into(),
            reason: "too wide".into(),
            at: at(400),
        })
    );
    let kinds: BTreeSet<String> = record.terms.kinds;
    assert_eq!(kinds.len(), 2);
}

/// A delegation written before the boundaries existed keeps the first digest encoding, its digest and its grant, and reads back with no boundary.
#[tokio::test]
async fn an_older_delegation_keeps_its_encoding_digest_and_grant() {
    use fold_core::tasks::delegation::DigestEncoding;
    let dir = tempfile::tempdir().unwrap();
    let paths = fold_core::ProjectPaths::new(dir.path().join("project"));
    let mut conn = crate::common::before_migration(&paths, "goal boundaries and obligations").await;
    let mut terms = bounded().delegation.unwrap();
    terms.providers.clear();
    terms.payers.clear();
    terms.max_spend_micro_usd = None;
    terms.external_resources.clear();
    let goal = GoalId::from_number(11).unwrap();
    let digest = terms.digest_in(goal, 1, DigestEncoding::V1);
    sqlx::raw_sql(sqlx::AssertSqlSafe(format!(
        "BEGIN;
         {GOAL}
         INSERT INTO goal_delegations VALUES (1, 1, '{digest}', 1, 1, 0, 0, 0, 1, 1, 7, 4, 0, 5000);
         INSERT INTO goal_delegation_areas VALUES (1, 1, 'backend'), (1, 1, 'frontend');
         INSERT INTO goal_delegation_kinds VALUES (1, 1, 'proposal'), (1, 1, 'human');
         INSERT INTO goal_delegation_models VALUES (1, 1, 'opus');
         INSERT INTO goal_delegation_review_areas VALUES (1, 1, 'frontend');
         {}
         {}
         {}
         INSERT INTO goal_delegation_revocations VALUES (1, 1, 'human:bea', 'too wide', 4);
         COMMIT;",
        version_row(1),
        approve(1),
        grant_row(1, &digest, 3),
    )))
    .execute(&mut conn)
    .await
    .unwrap();
    // Every index and trigger that names the rebuilt table, its own included, comes back as it was.
    let naming = "SELECT type, name, tbl_name, sql FROM sqlite_master
                  WHERE name <> 'goal_delegations' AND (tbl_name = 'goal_delegations' OR sql LIKE '%goal_delegations %')
                  ORDER BY type, name";
    let before: Vec<(String, String, String, Option<String>)> =
        sqlx::query_as(naming).fetch_all(&mut conn).await.unwrap();
    assert!(before.len() >= 9, "{before:?}");
    sqlx::Connection::close(conn).await.unwrap();

    let store = Store::open_project(&paths).await.unwrap();
    let mut conn = store.read().acquire().await.unwrap();
    let record = goals::delegation(&mut conn, goal, 1)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(record.terms, terms);
    assert_eq!(record.digest, digest);
    assert_ne!(record.digest, terms.digest(goal, 1));
    assert_eq!(record.grant.unwrap().digest, digest);
    let encoding: i64 = sqlx::query_scalar("SELECT encoding FROM goal_delegations")
        .fetch_one(&mut *conn)
        .await
        .unwrap();
    assert_eq!(encoding, 1);
    assert_eq!(
        record.revocation.map(|r| r.revoked_by),
        Some("human:bea".to_owned())
    );
    let after: Vec<(String, String, String, Option<String>)> =
        sqlx::query_as(naming).fetch_all(&mut *conn).await.unwrap();
    // A later migration rewrites the delegated publication rule for adoptions, so it is left out of what this rebuild keeps.
    let rewritten = |name: &str| name == "plan_decisions_delegated";
    let kept: Vec<_> = after
        .into_iter()
        .filter(|(_, name, ..)| !rewritten(name) && before.iter().any(|(_, old, ..)| old == name))
        .collect();
    let before: Vec<_> = before
        .into_iter()
        .filter(|(_, name, ..)| !rewritten(name))
        .collect();
    assert_eq!(kept, before);
    let violations: Vec<(String,)> =
        sqlx::query_as("SELECT \"table\" FROM pragma_foreign_key_check")
            .fetch_all(&mut *conn)
            .await
            .unwrap();
    assert!(violations.is_empty(), "{violations:?}");
}

#[tokio::test]
async fn a_goal_version_from_before_delegation_reads_as_undelegated_and_takes_no_grant() {
    let rows = format!("{GOAL}{}{}", version_row(1), approve(1));
    let upgraded = crate::common::upgraded(125, &rows).await;
    let store = &upgraded.store;
    let goal = GoalId::from_number(11).unwrap();
    let mut conn = store.read().acquire().await.unwrap();
    let version = goals::get(&mut conn, goal, Some(1)).await.unwrap().unwrap();
    assert_eq!(version.delegation, None);
    assert_eq!(goals::delegation(&mut conn, goal, 1).await.unwrap(), None);
    drop(conn);
    // Terms are sealed with a version, so an approved version from before them never gains any, and so no grant.
    refused(store, &terms_row(1, "NULL"), "goal_delegations_sealed").await;
    refused(
        store,
        &grant_row(1, HEX, 3),
        "goal_delegation_grants_digest",
    )
    .await;
}
