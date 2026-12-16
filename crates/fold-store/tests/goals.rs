#![cfg(test)]

use std::borrow::Cow;

use fold_core::tasks::goals::{CriterionDraft, GoalDecision, GoalDraft, MilestoneDraft, ProofKind};
use fold_core::{GoalId, IdKind, MilestoneId, ProjectPaths, Timestamp};
use fold_store::tasks::goals::{self, GoalCommand, GoalReview, GoalVersion, NewVersion};
use fold_store::{Store, StoreError, counters, tasks};
use sqlx::Connection;
use sqlx::migrate::Migrator;
use sqlx::sqlite::{SqliteConnectOptions, SqliteConnection};

use crate::common::{count, exec, open};

const OWNER: &str = "human:ana";

fn outline(outcome: &str) -> GoalDraft {
    GoalDraft {
        outcome: outcome.to_owned(),
        rationale: String::new(),
        constraints: Vec::new(),
        exclusions: Vec::new(),
        criteria: Vec::new(),
        milestones: Vec::new(),
    }
}

fn full() -> GoalDraft {
    GoalDraft {
        outcome: "Save one issue offline".into(),
        rationale: "A device can lose its connection".into(),
        constraints: vec!["Use local storage".into(), "Keep the API".into()],
        exclusions: vec!["Server queue".into(), "Conflict resolution".into()],
        criteria: vec![
            CriterionDraft {
                key: "status".into(),
                required: false,
                proof: ProofKind::Human,
                expect: "Pending items look different".into(),
                target: String::new(),
            },
            CriterionDraft {
                key: "C1".into(),
                required: true,
                proof: ProofKind::Check,
                expect: "Pending edits survive a restart".into(),
                target: "storage".into(),
            },
            CriterionDraft {
                key: "c1".into(),
                required: true,
                proof: ProofKind::Flow,
                expect: "Reconnect twice without duplication".into(),
                target: "issue list".into(),
            },
        ],
        milestones: vec![
            MilestoneDraft {
                key: "ship".into(),
                outcome: "Send on reconnect".into(),
                criteria: vec!["status".into(), "c1".into(), "C1".into()],
                needs: vec!["restore".into(), "cache".into()],
            },
            MilestoneDraft {
                key: "restore".into(),
                outcome: "Recover edits".into(),
                criteria: vec!["C1".into()],
                needs: vec!["cache".into()],
            },
            MilestoneDraft {
                key: "cache".into(),
                outcome: "Queue changes locally".into(),
                criteria: Vec::new(),
                needs: Vec::new(),
            },
        ],
    }
}

async fn write(
    store: &Store,
    goal: Option<GoalId>,
    version: u32,
    actor: &str,
    request_key: &str,
    draft: &GoalDraft,
) -> Result<GoalVersion, StoreError> {
    store
        .write(async |tx| {
            goals::insert(
                tx,
                NewVersion {
                    goal,
                    version,
                    actor,
                    now: Timestamp::from_millis(100).unwrap(),
                    request_key,
                    draft: draft.validate().unwrap(),
                },
            )
            .await
        })
        .await
}

#[tokio::test]
async fn reopening_keeps_exact_versions_owner_actor_receipts_and_milestone_history() {
    let (_dir, paths, store) = open().await;
    let original = full();
    let first = write(&store, None, 1, OWNER, "save", &original)
        .await
        .unwrap();
    let goal = first.summary.goal;
    let ship = first.milestone_ids["ship"];
    let omitted = first.milestone_ids["restore"];
    let mut revision = outline("Send pending edits");
    revision.milestones.push(MilestoneDraft {
        key: "ship".into(),
        outcome: "Send edits in order".into(),
        criteria: vec![],
        needs: vec![],
    });
    let second = write(&store, Some(goal), 2, "main", "save", &revision)
        .await
        .unwrap();
    assert_eq!(second.milestone_ids, [("ship".to_owned(), ship)].into());
    assert_eq!(second.summary.owner, OWNER);
    assert_eq!(second.summary.created_by, "main");
    store.close().await.unwrap();

    let store = Store::open_project(&paths).await.unwrap();
    let mut conn = store.read().acquire().await.unwrap();
    let historical = goals::get(&mut conn, goal, Some(1)).await.unwrap().unwrap();
    assert_eq!(historical.draft, original);
    assert_eq!(historical, first);
    assert_eq!(
        goals::get(&mut conn, goal, None).await.unwrap(),
        Some(second)
    );
    assert_eq!(goals::get(&mut conn, goal, Some(3)).await.unwrap(), None);
    assert_eq!(
        goals::latest_version(&mut conn, goal).await.unwrap(),
        Some(2)
    );
    assert_eq!(
        goals::receipt(&mut conn, OWNER, "save").await.unwrap(),
        Some((goal, 1, GoalCommand::Draft))
    );
    assert_eq!(
        goals::receipt(&mut conn, "main", "save").await.unwrap(),
        Some((goal, 2, GoalCommand::Draft))
    );
    assert_eq!(
        goals::receipt(&mut conn, "human:lee", "save")
            .await
            .unwrap(),
        None
    );
    assert_eq!(
        goals::milestone_goal(&mut conn, omitted).await.unwrap(),
        Some((goal, 1))
    );
    assert_eq!(
        goals::milestone_goal(&mut conn, ship).await.unwrap(),
        Some((goal, 2))
    );

    let mut restored = original;
    restored.milestones.reverse();
    restored.criteria[0].required = true;
    let third = write(&store, Some(goal), 3, OWNER, "restore", &restored)
        .await
        .unwrap();
    assert_eq!(third.milestone_ids, first.milestone_ids);
    assert_eq!(
        goals::milestone_goal(&mut conn, omitted).await.unwrap(),
        Some((goal, 3))
    );
    assert_eq!(
        goals::get(&mut conn, goal, None).await.unwrap(),
        Some(third)
    );
    assert_eq!(
        goals::get(&mut conn, goal, Some(1)).await.unwrap(),
        Some(first)
    );
}

#[tokio::test]
async fn duplicate_receipts_roll_back_the_draft_and_both_public_counters() {
    let (_dir, _paths, store) = open().await;
    let draft = full();
    let first = write(&store, None, 1, OWNER, "key", &draft).await.unwrap();
    assert_eq!(first.summary.goal.number(), 1);
    assert_eq!(first.milestone_ids["ship"].number(), 1);
    let duplicate = write(&store, None, 1, OWNER, "key", &draft)
        .await
        .unwrap_err();
    assert!(duplicate.unique_violation(), "{duplicate}");
    assert_eq!(count(&store, "SELECT COUNT(*) FROM goals").await, 1);
    assert_eq!(count(&store, "SELECT COUNT(*) FROM milestones").await, 3);
    let mut conn = store.read().acquire().await.unwrap();
    let unused = GoalId::from_number(2).unwrap();
    assert_eq!(
        goals::latest_version(&mut conn, unused).await.unwrap(),
        None
    );
    assert_eq!(goals::get(&mut conn, unused, None).await.unwrap(), None);
    let next = MilestoneId::from_number(4).unwrap();
    assert_eq!(goals::milestone_goal(&mut conn, next).await.unwrap(), None);
    let second = write(&store, None, 1, OWNER, "next", &draft).await.unwrap();
    assert_eq!(second.summary.goal, unused);
    assert_eq!(second.milestone_ids["ship"], next);
    assert_eq!(
        goals::milestone_goal(&mut conn, next).await.unwrap(),
        Some((unused, 1))
    );
    assert_eq!(
        goals::receipt(&mut conn, OWNER, "key").await.unwrap(),
        Some((first.summary.goal, 1, GoalCommand::Draft))
    );
}

#[tokio::test]
async fn pages_follow_goal_number_not_text_time_or_revision_order() {
    let (_dir, _paths, store) = open().await;
    let mut expected = Vec::new();
    for number in 1..=12 {
        let key = format!("goal-{number}");
        let row = write(&store, None, 1, OWNER, &key, &outline(&key))
            .await
            .unwrap();
        expected.push(row.summary);
    }
    let revision = write(
        &store,
        Some(expected[1].goal),
        2,
        "main",
        "revise",
        &outline("updated"),
    )
    .await
    .unwrap();
    expected[1] = revision.summary;
    let mut conn = store.read().acquire().await.unwrap();
    let first = goals::list(&mut conn, None, 6).await.unwrap();
    assert_eq!(first.goals, expected[..6]);
    assert_eq!(first.next, Some(expected[5].goal));
    let second = goals::list(&mut conn, first.next, 6).await.unwrap();
    assert_eq!(second.goals, expected[6..]);
    assert_eq!(second.next, None);
    let tail = goals::list(&mut conn, Some(expected[11].goal), 1)
        .await
        .unwrap();
    assert!(tail.goals.is_empty());
    assert_eq!(tail.next, None);
}

#[tokio::test]
async fn a_sealed_version_refuses_late_children_and_skipped_or_repeated_versions() {
    let (_dir, _paths, store) = open().await;
    let mut draft = full();
    draft.milestones[0].needs.pop();
    let first = write(&store, None, 1, OWNER, "first", &draft)
        .await
        .unwrap();
    let goal = first.summary.goal;
    exec(
        &store,
        "INSERT INTO milestones (number, goal_id, key, created_at) VALUES (4, 1, 'later', 1)",
    )
    .await
    .unwrap();
    for (table, values) in [
        ("goal_boundaries", "1, 1, 'constraint', 3, 'late'"),
        ("goal_criteria", "1, 1, 'new', 4, 1, 'check', 'late', ''"),
        ("milestone_versions", "1, 1, 'later', 4, 'late'"),
        ("milestone_criteria", "1, 1, 'cache', 1, 'C1'"),
        ("milestone_needs", "1, 1, 'ship', 2, 'cache'"),
    ] {
        let error = exec(&store, &format!("INSERT INTO {table} VALUES ({values})"))
            .await
            .unwrap_err();
        assert!(
            error.to_string().contains(&format!("{table}_sealed")),
            "{error}"
        );
    }
    for version in [1, 3] {
        let error = write(&store, Some(goal), version, OWNER, "next", &outline("late"))
            .await
            .unwrap_err();
        assert!(
            error.to_string().contains("goal_versions_successor"),
            "{error}"
        );
    }
    let mut conn = store.read().acquire().await.unwrap();
    assert_eq!(
        goals::get(&mut conn, goal, None).await.unwrap(),
        Some(first)
    );
}

#[tokio::test]
async fn the_schema_refuses_invalid_or_incomplete_version_records() {
    let (_dir, _paths, store) = open().await;
    exec(
        &store,
        "INSERT INTO goals (id, number, owner, created_at) VALUES (9, 1, 'main', 0)",
    )
    .await
    .unwrap();
    for (sql, cause) in [
        (
            "INSERT INTO goal_versions VALUES (9, 1, 'result', '', 'bounded', 'main', 0, 'draft')",
            "goal_versions_planning_values",
        ),
        (
            "INSERT INTO goal_versions VALUES (9, 1, 'result', '', 'plan_by_plan', 'human:ana', 0, 'draft')",
            "goal_versions_first_owner",
        ),
        (
            "INSERT INTO goal_versions VALUES (9, 1, ' ', '', 'plan_by_plan', 'main', 0, 'draft')",
            "goal_versions_outcome_present",
        ),
        (
            "INSERT INTO goal_versions VALUES (9, 1, 'result', '', 'plan_by_plan', 'main', 0, 'a' || char(10))",
            "goal_versions_request_key_valid",
        ),
        (
            "INSERT INTO milestones (number, goal_id, key, created_at) VALUES (1, 9, '-bad', 0)",
            "milestones_key_valid",
        ),
        (
            "INSERT INTO goal_criteria VALUES (9, 1, 'c', 1, 2, 'flow', 'works', '')",
            "goal_criteria_required_flag",
        ),
        (
            "INSERT INTO goal_criteria VALUES (9, 1, 'c', 1, 0, 'guess', 'works', '')",
            "goal_criteria_proof_values",
        ),
        (
            "INSERT INTO goal_criteria VALUES (9, 1, 'c', 1, 1, 'check', ' ', '')",
            "goal_criteria_expect_present",
        ),
        (
            "INSERT INTO goal_boundaries VALUES (9, 1, 'constraint', 1, 'orphan')",
            "FOREIGN KEY",
        ),
    ] {
        let error = exec(&store, sql).await.unwrap_err();
        assert!(error.to_string().contains(cause), "{error}");
    }
    assert_eq!(
        count(&store, "SELECT COUNT(*) FROM goal_boundaries").await,
        0
    );
}

#[tokio::test]
async fn links_are_unique_acyclic_and_resolve_only_in_their_own_version() {
    let (_dir, _paths, store) = open().await;
    let first = write(&store, None, 1, OWNER, "start", &full())
        .await
        .unwrap();
    let goal = first.summary.goal;
    // The store accepts only a validated outline. Exercise the constraints directly on an
    // unsealed v2 with two milestones and one criterion; cache and c1 exist only in v1.
    for (table, values, cause) in [
        ("milestone_needs", "'ship', 2, 'cache'", "FOREIGN KEY"),
        ("milestone_criteria", "'ship', 2, 'c1'", "FOREIGN KEY"),
        ("milestone_criteria", "'ship', 2, 'status'", "UNIQUE"),
        (
            "milestone_needs",
            "'restore', 1, 'ship'",
            "milestone_needs_acyclic",
        ),
        (
            "milestone_needs",
            "'restore', 1, 'restore'",
            "milestone_needs_no_self_edge",
        ),
    ] {
        let sql = format!(
            "INSERT INTO milestone_versions VALUES (1, 2, 'ship', 1, 'Ship'), (1, 2, 'restore', 2, 'Recover');
             INSERT INTO goal_criteria VALUES (1, 2, 'status', 1, 1, 'human', 'Visible', '');
             INSERT INTO milestone_needs VALUES (1, 2, 'ship', 1, 'restore');
             INSERT INTO milestone_criteria VALUES (1, 2, 'ship', 1, 'status');
             INSERT INTO {table} VALUES (1, 2, {values});"
        );
        let error = store
            .write(async |tx| {
                sqlx::raw_sql(sqlx::AssertSqlSafe(sql.as_str()))
                    .execute(tx.conn())
                    .await?;
                Ok::<_, StoreError>(())
            })
            .await
            .unwrap_err();
        assert!(error.to_string().contains(cause), "{error}");
    }
    let mut conn = store.read().acquire().await.unwrap();
    assert_eq!(
        goals::get(&mut conn, goal, None).await.unwrap(),
        Some(first)
    );
    assert_eq!(
        goals::receipt(&mut conn, OWNER, "update").await.unwrap(),
        None
    );
}

async fn before_migration(paths: &ProjectPaths, description: &str) -> SqliteConnection {
    std::fs::create_dir_all(paths.db().parent().unwrap()).unwrap();
    let options = SqliteConnectOptions::new()
        .filename(paths.db())
        .create_if_missing(true)
        .foreign_keys(true);
    let mut conn = SqliteConnection::connect_with(&options).await.unwrap();
    let mut before: Migrator = sqlx::migrate!("./migrations/project");
    let added = before
        .migrations
        .iter()
        .position(|migration| migration.description == description)
        .unwrap();
    before.migrations = Cow::Owned(before.migrations[..added].to_vec());
    before.run(&mut conn).await.unwrap();
    conn
}

#[tokio::test]
async fn upgrade_keeps_a_complete_goal_unsubmitted_and_its_original_receipt_sealed() {
    let dir = tempfile::tempdir().unwrap();
    let paths = ProjectPaths::new(dir.path().join("project"));
    let mut conn = before_migration(&paths, "goal decisions").await;
    sqlx::raw_sql(
        "BEGIN;
         INSERT INTO goals VALUES (9, 13, 'human:ana', 10);
         INSERT INTO milestones VALUES (7, 17, 9, 'save', 10);
         INSERT INTO goal_criteria VALUES (9, 1, 'issue', 1, 1, 'flow', 'visible', '');
         INSERT INTO milestone_versions VALUES (9, 1, 'save', 1, 'Save locally');
         INSERT INTO goal_versions VALUES (9, 1, 'Works offline', '', 'plan_by_plan', 'human:ana', 10, 'first');
         COMMIT;",
    )
    .execute(&mut conn)
    .await
    .unwrap();
    conn.close().await.unwrap();

    let store = Store::open_project(&paths).await.unwrap();
    let mut conn = store.read().acquire().await.unwrap();
    let goal = GoalId::from_number(13).unwrap();
    let mut saved = goals::get(&mut conn, goal, None).await.unwrap().unwrap();
    assert_eq!(saved.summary.review, GoalReview::default());
    assert_eq!(saved.draft.outcome, "Works offline");
    assert_eq!(saved.milestone_ids["save"].number(), 17);
    assert_eq!(goals::active_version(&mut conn, goal).await.unwrap(), None);
    assert_eq!(
        goals::receipt(&mut conn, OWNER, "first").await.unwrap(),
        Some((goal, 1, GoalCommand::Draft))
    );
    let error = exec(&store, "UPDATE goal_versions SET outcome = 'changed'")
        .await
        .unwrap_err();
    assert!(error.to_string().contains("goal_versions is append-only"));

    let now = Timestamp::from_millis(20).unwrap();
    store
        .write(async |tx| {
            goals::submit(tx, &mut saved.summary, "main", now).await?;
            goals::record_receipt(tx, &saved.summary, "main", "submit", now).await?;
            goals::decide(
                tx,
                &mut saved.summary,
                OWNER,
                now,
                GoalDecision::Approve,
                None,
            )
            .await?;
            goals::record_receipt(tx, &saved.summary, OWNER, "decide", now).await
        })
        .await
        .unwrap();
    assert_eq!(
        goals::active_version(&mut conn, goal).await.unwrap(),
        Some(1)
    );
    assert_eq!(
        goals::get(&mut conn, goal, None).await.unwrap(),
        Some(saved)
    );
    assert_eq!(
        goals::receipt(&mut conn, OWNER, "decide").await.unwrap(),
        Some((goal, 1, GoalCommand::Decide(GoalDecision::Approve)))
    );
}

#[tokio::test]
async fn decisions_need_a_complete_latest_submission_and_cannot_rewrite_the_approval() {
    let (_dir, _paths, store) = open().await;
    let goal = write(&store, None, 1, OWNER, "v1", &outline("Offline"))
        .await
        .unwrap()
        .summary
        .goal;
    let error = exec(
        &store,
        "INSERT INTO goal_submissions VALUES (1, 1, 'main', 1)",
    )
    .await
    .unwrap_err();
    assert!(error.to_string().contains("goal_submissions_ready"));
    let draft = full();
    write(&store, Some(goal), 2, OWNER, "v2", &draft)
        .await
        .unwrap();
    let approve = "INSERT INTO goal_decisions VALUES (1, 2, 'approve', 'human:ana', 2, NULL)";
    assert!(
        exec(&store, approve)
            .await
            .unwrap_err()
            .to_string()
            .contains("FOREIGN KEY")
    );
    exec(
        &store,
        "INSERT INTO goal_submissions VALUES (1, 2, 'main', 1)",
    )
    .await
    .unwrap();
    for (sql, cause) in [
        (
            "INSERT INTO goal_decisions VALUES (1, 2, 'approve', 'main', 2, NULL)",
            "goal_decisions_human",
        ),
        (
            "INSERT INTO goal_decisions VALUES (1, 2, 'return', 'human:ana', 2, NULL)",
            "goal_decisions_reason",
        ),
        (
            "INSERT INTO goal_decisions VALUES (1, 2, 'return', 'human:ana', 2, ' ')",
            "goal_decisions_reason",
        ),
        (
            "INSERT INTO goal_review_receipts VALUES ('human:ana', 'v2', 1, 2, NULL, 2)",
            "goal_review_receipts_unused_key",
        ),
        (
            "INSERT INTO goal_review_receipts VALUES ('human:ana', 'answer', 1, 2, 'approve', 2)",
            "FOREIGN KEY",
        ),
    ] {
        let error = exec(&store, sql).await.unwrap_err();
        assert!(error.to_string().contains(cause), "{error}");
    }
    write(&store, Some(goal), 3, OWNER, "v3", &draft)
        .await
        .unwrap();
    assert!(
        exec(&store, approve)
            .await
            .unwrap_err()
            .to_string()
            .contains("goal_decisions_latest")
    );
    exec(
        &store,
        "INSERT INTO goal_submissions VALUES (1, 3, 'main', 3)",
    )
    .await
    .unwrap();
    exec(
        &store,
        "INSERT INTO goal_decisions VALUES (1, 3, 'approve', 'human:ana', 4, NULL)",
    )
    .await
    .unwrap();
    let duplicate = exec(
        &store,
        "INSERT INTO goal_decisions VALUES (1, 3, 'return', 'human:bob', 4, 'Change')",
    )
    .await
    .unwrap_err();
    assert!(duplicate.unique_violation());
    exec(
        &store,
        "INSERT INTO goal_review_receipts VALUES ('human:ana', 'approve', 1, 3, 'approve', 4)",
    )
    .await
    .unwrap();
    let error = write(&store, Some(goal), 4, OWNER, "approve", &draft)
        .await
        .unwrap_err();
    assert!(error.to_string().contains("goal_versions_unused_key"));
    let mut conn = store.read().acquire().await.unwrap();
    assert_eq!(
        goals::active_version(&mut conn, goal).await.unwrap(),
        Some(3)
    );
}

#[tokio::test]
async fn upgrading_and_drafting_leave_existing_tasks_edges_and_numbers_unchanged() {
    let dir = tempfile::tempdir().unwrap();
    let paths = ProjectPaths::new(dir.path().join("project"));
    let mut conn = before_migration(&paths, "goal drafts").await;
    sqlx::raw_sql(
        "INSERT INTO counters (kind, next) VALUES ('task', 43);
         INSERT INTO tasks (id, number, title, created_by, created_at, updated_at, status, blocked, feature) VALUES
             (1, 12, 'Existing feature', 'human:ana', 10, 11, 'todo', 1, 1),
             (2, 42, 'Existing prerequisite', 'main', 12, 12, 'backlog', 0, 0);
         INSERT INTO dependencies (task_id, needs_task_id, origin, created_by, created_at)
             VALUES (1, 2, 'direct', 'human:ana', 12);",
    )
    .execute(&mut conn)
    .await
    .unwrap();
    let tasks_before = tasks::list_conn(&mut conn, true).await.unwrap();
    let edges_before = tasks::edges_conn(&mut conn).await.unwrap();
    conn.close().await.unwrap();

    let store = Store::open_project(&paths).await.unwrap();
    let mut conn = store.read().acquire().await.unwrap();
    let page = goals::list(&mut conn, None, 1).await.unwrap();
    assert!(page.goals.is_empty());
    assert_eq!(page.next, None);
    let version = write(&store, None, 1, OWNER, "new", &full()).await.unwrap();
    assert_eq!(version.summary.goal.number(), 1);
    assert_eq!(
        tasks::list_conn(&mut conn, true).await.unwrap(),
        tasks_before
    );
    assert_eq!(tasks::edges_conn(&mut conn).await.unwrap(), edges_before);
    assert_eq!(
        count(&store, "SELECT feature FROM tasks WHERE number = 12").await,
        1
    );
    assert_eq!(
        store
            .write(async |tx| counters::allocate(tx, IdKind::Task).await)
            .await
            .unwrap(),
        43
    );
}
