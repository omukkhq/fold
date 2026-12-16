#![cfg(test)]

use std::borrow::Cow;

use fold_core::{GoalId, MessageId, MilestoneId, ProjectPaths, TaskId, Timestamp};
use fold_store::tasks::candidates::{self, MilestoneScope, PlanCandidate, PlanDecision};
use fold_store::tasks::plans;
use fold_store::testing::{assert_append_only, execute};
use fold_store::{Store, StoreError};
use sqlx::Connection;
use sqlx::migrate::Migrator;
use sqlx::sqlite::{SqliteConnectOptions, SqliteConnection};

use crate::common::{count, exec, open};

fn plan(name: &str, version: u32) -> PlanCandidate {
    PlanCandidate {
        name: name.into(),
        version,
        summary: format!("Store and reload v{version}"),
        author: "main".into(),
        created_at: Timestamp::from_millis(10).unwrap(),
        source_draft: None,
        scope: None,
        command: r#"[{"key":"save","title":"Save the issue"}]"#.into(),
        review_all: true,
        request_key: format!("stage-{name}-{version}"),
        thread: None,
        supplied_thread: false,
        decision: None,
        latest_version: version,
    }
}

fn task(number: u32) -> TaskId {
    TaskId::from_number(number).unwrap()
}

fn approve(number: u32) -> PlanDecision {
    PlanDecision {
        action: "approve_and_publish".into(),
        actor: "human:ana".into(),
        at: Timestamp::from_millis(20).unwrap(),
        reason: None,
        tasks: vec![("save".into(), task(number))],
    }
}

fn changes() -> PlanDecision {
    PlanDecision {
        action: "request_changes".into(),
        actor: "human:ana".into(),
        at: Timestamp::from_millis(20).unwrap(),
        reason: Some("Show recovery after failure".into()),
        tasks: Vec::new(),
    }
}

async fn stage(store: &Store, candidate: &PlanCandidate) -> Result<(), StoreError> {
    store
        .write(async |tx| candidates::insert(tx, candidate).await)
        .await
}

async fn decide(
    store: &Store,
    candidate: &PlanCandidate,
    decision: &PlanDecision,
) -> Result<(), StoreError> {
    store
        .write(async |tx| candidates::decide(tx, candidate, decision).await)
        .await
}

#[tokio::test]
async fn previews_undo_both_success_and_failure_without_rolling_back_the_outer_write() {
    let (_dir, _paths, store) = open().await;
    let before = plan("before", 1);
    let probe = plan("probe", 1);
    let after = plan("after", 1);
    store
        .write(async |tx| {
            candidates::insert(tx, &before).await?;
            let visible = tx
                .preview(async |tx| {
                    candidates::insert(tx, &probe).await?;
                    candidates::list(tx.conn(), false, None, 10).await
                })
                .await?;
            assert_eq!(visible, [before.clone(), probe.clone()]);
            let rejected = tx
                .preview(async |tx| {
                    candidates::insert(tx, &probe).await?;
                    candidates::insert(tx, &before).await
                })
                .await
                .unwrap_err();
            assert!(rejected.to_string().contains("plan_candidates_successor"));
            candidates::insert(tx, &after).await
        })
        .await
        .unwrap();
    let mut conn = store.read().acquire().await.unwrap();
    assert_eq!(
        candidates::list(&mut conn, false, None, 10).await.unwrap(),
        [after, before]
    );
}

#[tokio::test]
async fn upgrade_does_not_convert_drafts_or_old_approval_text_into_decisions() {
    let dir = tempfile::tempdir().unwrap();
    let paths = ProjectPaths::new(dir.path().join("project"));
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
        .position(|m| m.description == "plan candidates")
        .unwrap();
    before.migrations = Cow::Owned(before.migrations[..added].to_vec());
    before.run(&mut conn).await.unwrap();
    sqlx::raw_sql(
        "INSERT INTO tasks (number, title, created_by, created_at, updated_at) VALUES (31, 'Old', 'main', 1, 1);
         INSERT INTO task_plans (id, name, author_human, created_at, updated_at) VALUES (1, 'draft', 'ana', 1, 1);
         INSERT INTO task_plan_draft_tasks (plan_id, key, position, title, description, kind, created_at)
             VALUES (1, 'later', 1, 'Later', '', 'proposal', 1);
         INSERT INTO task_plans (id, name, author_human, summary, approval, approved_at, state, created_at, updated_at, published_at)
             VALUES (2, 'old', 'ana', 'Old plan', 'yes', 1, 'published', 1, 1, 1);
         INSERT INTO task_plan_tasks (plan_id, task_number, key, created_at) VALUES (2, 31, 'original', 1);",
    ).execute(&mut conn).await.unwrap();
    let originals = plans::list_plans(&mut conn).await.unwrap();
    conn.close().await.unwrap();

    let store = Store::open_project(&paths).await.unwrap();
    let mut conn = store.read().acquire().await.unwrap();
    assert!(
        candidates::list(&mut conn, false, None, 10)
            .await
            .unwrap()
            .is_empty()
    );
    assert!(!candidates::pending_draft(&mut conn, "draft").await.unwrap());
    assert!(candidates::owners(&mut conn).await.unwrap().is_empty());
    assert_eq!(plans::list_plans(&mut *conn).await.unwrap(), originals);
    assert_eq!(
        plans::plan_tasks(&mut *conn, 2).await.unwrap(),
        [("original".into(), task(31))]
    );
    assert_eq!(
        count(
            &store,
            "SELECT COUNT(*) FROM task_plan_draft_tasks WHERE key = 'later'"
        )
        .await,
        1
    );
}

#[tokio::test]
async fn latest_pages_and_exact_receipts_survive_superseding_returning_and_dropping_drafts() {
    let (_dir, _paths, store) = open().await;
    execute(&store,
        "INSERT INTO task_plans (id, name, author_human, created_at, updated_at)
             VALUES (1, 'first draft', 'ana', 1, 1), (2, 'replacement', 'ana', 1, 1);
         INSERT INTO messages (id, number, thread_id, sender_kind, body, created_at) VALUES (1, 17, 17, 'fold', 'Review', 0);"
    ).await;
    let mut conn = store.read().acquire().await.unwrap();
    let mut first = plan("cache", 1);
    first.source_draft = Some("first draft".into());
    first.thread = MessageId::from_number(17);
    first.supplied_thread = true;
    stage(&store, &first).await.unwrap();
    assert!(
        candidates::pending_draft(&mut conn, "first draft")
            .await
            .unwrap()
    );
    let mut second = plan("cache", 2);
    second.source_draft = Some("replacement".into());
    second.thread = first.thread;
    second.command = r#"[{"key":"save","title":"Save without network"}]"#.into();
    stage(&store, &second).await.unwrap();
    assert!(
        !candidates::pending_draft(&mut conn, "first draft")
            .await
            .unwrap()
    );
    assert!(
        candidates::pending_draft(&mut conn, "replacement")
            .await
            .unwrap()
    );
    assert!(
        decide(&store, &first, &changes())
            .await
            .unwrap_err()
            .to_string()
            .contains("plan_decisions_latest")
    );
    decide(&store, &second, &changes()).await.unwrap();
    assert!(
        !candidates::pending_draft(&mut conn, "replacement")
            .await
            .unwrap()
    );
    store
        .write(async |tx| {
            plans::discard_draft(tx, 1).await?;
            plans::discard_draft(tx, 2).await
        })
        .await
        .unwrap();
    let mut third = plan("cache", 3);
    third.source_draft = Some("replacement".into());
    assert!(
        stage(&store, &third)
            .await
            .unwrap_err()
            .to_string()
            .contains("plan_candidates_source_draft")
    );

    let mut other = plan("alpha", 1);
    other.request_key.clone_from(&first.request_key);
    assert!(stage(&store, &other).await.unwrap_err().unique_violation());
    other.author = "another".into();
    stage(&store, &other).await.unwrap();
    let last = plan("sync", 1);
    stage(&store, &last).await.unwrap();
    first.latest_version = 2;
    second.decision = Some(changes());
    assert_eq!(
        candidates::get(&mut conn, "cache", Some(1)).await.unwrap(),
        Some(first.clone())
    );
    assert_eq!(
        candidates::get(&mut conn, "cache", None).await.unwrap(),
        Some(second.clone())
    );
    assert_eq!(
        candidates::receipt(&mut conn, "main", &other.request_key)
            .await
            .unwrap(),
        Some(first)
    );
    assert_eq!(
        candidates::receipt(&mut conn, "another", &other.request_key)
            .await
            .unwrap(),
        Some(other.clone())
    );
    assert_eq!(
        candidates::list(&mut conn, false, None, 2).await.unwrap(),
        [other.clone(), second]
    );
    assert_eq!(
        candidates::list(&mut conn, false, Some("cache"), 2)
            .await
            .unwrap(),
        std::slice::from_ref(&last)
    );
    assert_eq!(
        candidates::list(&mut conn, true, None, 5).await.unwrap(),
        [other, last]
    );
}

const TASKS: &str = "INSERT INTO tasks (number, title, created_by, created_at, updated_at) VALUES
    (42, 'Save', 'main', 20, 20), (17, 'Load', 'main', 20, 20), (8, 'Sync', 'main', 20, 20);";

#[tokio::test]
async fn decision_seals_the_complete_ordered_mapping_and_replays_original_public_ids() {
    let (_dir, paths, store) = open().await;
    let mut candidate = plan("cache", 1);
    candidate.command = r#"[{"key":"save"},{"key":"load"}]"#.into();
    stage(&store, &candidate).await.unwrap();
    let publish = async |decision: &PlanDecision| {
        store
            .write(async |tx| {
                sqlx::raw_sql(TASKS).execute(tx.conn()).await?;
                candidates::decide(tx, &candidate, decision).await
            })
            .await
    };
    let mut publication = approve(42);
    assert!(
        publish(&publication)
            .await
            .unwrap_err()
            .to_string()
            .contains("plan_decisions_mapping")
    );
    publication.tasks.push(("wrong-key".into(), task(17)));
    assert!(
        publish(&publication)
            .await
            .unwrap_err()
            .to_string()
            .contains("plan_decisions_mapping")
    );
    publication.tasks[1] = ("load".into(), task(42));
    assert!(publish(&publication).await.unwrap_err().unique_violation());
    publication.tasks[1] = ("load".into(), task(99));
    assert!(
        publish(&publication)
            .await
            .unwrap_err()
            .to_string()
            .contains("plan_candidate_tasks_existing")
    );
    assert_eq!(count(&store, "SELECT COUNT(*) FROM tasks").await, 0);
    assert_eq!(
        count(&store, "SELECT COUNT(*) FROM plan_candidate_tasks").await,
        0
    );
    assert_eq!(
        count(&store, "SELECT COUNT(*) FROM plan_decisions").await,
        0
    );

    publication.tasks[1] = ("load".into(), task(17));
    publish(&publication).await.unwrap();
    for table in ["plan_candidates", "plan_candidate_tasks", "plan_decisions"] {
        assert_append_only(&store, table).await;
    }
    let late = exec(
        &store,
        "INSERT INTO plan_candidate_tasks VALUES ('cache', 1, 3, 'sync', 8)",
    )
    .await
    .unwrap_err();
    assert!(late.to_string().contains("plan_candidate_tasks_sealed"));
    assert!(decide(&store, &candidate, &changes()).await.is_err());
    let orphan = exec(
        &store,
        "INSERT INTO plan_candidate_tasks VALUES ('other', 1, 1, 'sync', 8)",
    )
    .await
    .unwrap_err();
    assert!(orphan.to_string().contains("FOREIGN KEY"));
    exec(&store, "DELETE FROM tasks WHERE number = 42")
        .await
        .unwrap();
    store.close().await.unwrap();

    let store = Store::open_project(&paths).await.unwrap();
    let mut conn = store.read().acquire().await.unwrap();
    candidate.decision = Some(publication);
    assert_eq!(
        candidates::receipt(&mut conn, "main", "stage-cache-1")
            .await
            .unwrap(),
        Some(candidate)
    );
    assert!(candidates::owners(&mut conn).await.unwrap().is_empty());
}

#[tokio::test]
async fn decisions_refuse_unattributed_returns_and_out_of_scope_authorizations() {
    let (_dir, _paths, store) = open().await;
    execute(&store, TASKS).await;
    assert!(
        stage(&store, &plan("cache", 2))
            .await
            .unwrap_err()
            .to_string()
            .contains("plan_candidates_successor")
    );
    let candidate = plan("cache", 1);
    stage(&store, &candidate).await.unwrap();
    for (decision, constraint) in [
        (
            PlanDecision {
                reason: None,
                ..changes()
            },
            "plan_decisions_reason_present",
        ),
        (
            PlanDecision {
                actor: "main".into(),
                ..approve(42)
            },
            "plan_decisions_actor_kind",
        ),
        (
            PlanDecision {
                tasks: approve(42).tasks,
                ..changes()
            },
            "plan_decisions_mapping",
        ),
        (
            PlanDecision {
                action: "terminal_consent".into(),
                actor: "main".into(),
                reason: Some("yes".into()),
                ..approve(42)
            },
            "plan_decisions_actor_kind",
        ),
    ] {
        let error = decide(&store, &candidate, &decision).await.unwrap_err();
        assert!(error.to_string().contains(constraint), "{error}");
    }
    decide(&store, &candidate, &changes()).await.unwrap();
    assert!(
        decide(&store, &candidate, &changes())
            .await
            .unwrap_err()
            .unique_violation()
    );
    assert_eq!(
        count(&store, "SELECT COUNT(*) FROM plan_candidate_tasks").await,
        0
    );
}

const GOAL: &str = "INSERT INTO goals (id, number, owner, created_at) VALUES (1, 11, 'human:ana', 0);
    INSERT INTO milestones (number, goal_id, key, created_at) VALUES (21, 1, 'cache', 0), (22, 1, 'sync', 0), (23, 1, 'omitted', 0);
    INSERT INTO goal_criteria VALUES (1, 1, 'C1', 1, 1, 'flow', 'Retains edits', '');
    INSERT INTO milestone_versions VALUES (1, 1, 'cache', 1, 'Save'), (1, 1, 'sync', 2, 'Reconnect');
    INSERT INTO milestone_needs VALUES (1, 1, 'sync', 1, 'cache');
    INSERT INTO goal_versions (goal_id, version, outcome, rationale, created_by, created_at, request_key)
        VALUES (1, 1, 'Offline', '', 'human:ana', 0, 'draft');
    INSERT INTO goal_submissions VALUES (1, 1, 'main', 1);";

fn scoped(
    name: &str,
    version: u32,
    goal_version: u32,
    expected_plan_revision: u32,
) -> PlanCandidate {
    PlanCandidate {
        scope: Some(MilestoneScope {
            goal: GoalId::from_number(11).unwrap(),
            goal_version,
            milestone: MilestoneId::from_number(21).unwrap(),
            expected_plan_revision,
        }),
        ..plan(name, version)
    }
}

#[tokio::test]
async fn scope_requires_the_exact_approved_version_and_its_own_milestone() {
    let (_dir, _paths, store) = open().await;
    execute(&store, GOAL).await;
    let candidate = scoped("cache", 1, 1, 0);
    assert!(
        stage(&store, &candidate)
            .await
            .unwrap_err()
            .to_string()
            .contains("FOREIGN KEY")
    );
    execute(
        &store,
        "INSERT INTO goal_decisions VALUES (1, 1, 'return', 'human:ana', 2, 'Clarify')",
    )
    .await;
    assert!(
        stage(&store, &candidate)
            .await
            .unwrap_err()
            .to_string()
            .contains("FOREIGN KEY")
    );
    assert_eq!(
        count(&store, "SELECT COUNT(*) FROM plan_candidates").await,
        0
    );
    let partial = exec(&store, r#"INSERT INTO plan_candidates (name,version,summary,author,created_at,command,review_all,request_key,goal_id)
        VALUES ('bad',1,'s','main',1,'[{"key":"x"}]',0,'stage',1)"#).await.unwrap_err();
    assert_eq!(
        partial.constraint().as_deref(),
        Some("plan_candidates_complete_scope")
    );
}

#[tokio::test]
async fn finishing_a_prerequisite_requires_every_published_task_on_the_exact_goal_version() {
    let (_dir, _paths, store) = open().await;
    execute(&store, GOAL).await;
    execute(
        &store,
        "INSERT INTO goal_decisions VALUES (1, 1, 'approve', 'human:ana', 2, NULL)",
    )
    .await;
    execute(&store, TASKS).await;
    let mut conn = store.read().acquire().await.unwrap();
    let goal = GoalId::from_number(11).unwrap();
    let cache = MilestoneId::from_number(21).unwrap();
    let first = scoped("cache", 1, 1, 0);
    stage(&store, &first).await.unwrap();
    decide(&store, &first, &approve(42)).await.unwrap();
    execute(&store, "UPDATE tasks SET status = 'done' WHERE number = 42").await;
    assert_eq!(
        candidates::finished_milestones(&mut conn, goal, 1)
            .await
            .unwrap(),
        [cache]
    );
    assert!(
        candidates::finished_milestones(&mut conn, goal, 2)
            .await
            .unwrap()
            .is_empty()
    );

    let next = scoped("reload", 1, 1, 1);
    stage(&store, &next).await.unwrap();
    decide(&store, &next, &approve(17)).await.unwrap();
    assert!(
        candidates::finished_milestones(&mut conn, goal, 1)
            .await
            .unwrap()
            .is_empty()
    );
    execute(&store, "UPDATE tasks SET status = 'done' WHERE number = 17").await;
    assert_eq!(
        candidates::finished_milestones(&mut conn, goal, 1)
            .await
            .unwrap(),
        [cache]
    );
    execute(
        &store,
        "UPDATE tasks SET archived_at = 21 WHERE number = 42",
    )
    .await;
    assert!(
        candidates::finished_milestones(&mut conn, goal, 1)
            .await
            .unwrap()
            .is_empty()
    );
    execute(&store, "DELETE FROM tasks WHERE number = 42").await;
    assert!(
        candidates::finished_milestones(&mut conn, goal, 1)
            .await
            .unwrap()
            .is_empty()
    );
}

#[tokio::test]
async fn revisions_and_ownership_cross_goal_versions_but_only_active_edges_apply() {
    let (_dir, _paths, store) = open().await;
    execute(&store, GOAL).await;
    execute(
        &store,
        "INSERT INTO goal_decisions VALUES (1, 1, 'approve', 'human:ana', 2, NULL)",
    )
    .await;
    execute(&store, TASKS).await;
    let mut conn = store.read().acquire().await.unwrap();
    let cache = MilestoneId::from_number(21).unwrap();
    let sync = MilestoneId::from_number(22).unwrap();
    let mut omitted = scoped("unknown", 1, 1, 0);
    omitted.scope.as_mut().unwrap().milestone = MilestoneId::from_number(23).unwrap();
    assert!(
        stage(&store, &omitted)
            .await
            .unwrap_err()
            .to_string()
            .contains("FOREIGN KEY")
    );
    let mut first = scoped("cache", 1, 1, 0);
    let mut competing = scoped("competing", 1, 1, 0);
    stage(&store, &first).await.unwrap();
    stage(&store, &competing).await.unwrap();
    assert_eq!(candidates::revision(&mut conn, cache).await.unwrap(), 0);
    decide(&store, &first, &approve(42)).await.unwrap();
    assert_eq!(candidates::revision(&mut conn, cache).await.unwrap(), 1);
    assert!(
        decide(&store, &competing, &approve(17))
            .await
            .unwrap_err()
            .to_string()
            .contains("plan_decisions_successor")
    );
    execute(&store,
        "INSERT INTO goal_criteria VALUES (1, 2, 'C1', 1, 1, 'flow', 'Retains edits', '');
         INSERT INTO milestone_versions VALUES (1, 2, 'cache', 1, 'Save'), (1, 2, 'sync', 2, 'Reconnect');
         INSERT INTO goal_versions (goal_id, version, outcome, rationale, created_by, created_at, request_key)
             VALUES (1, 2, 'Save offline', '', 'main', 3, 'again');
         INSERT INTO goal_submissions VALUES (1, 2, 'main', 4);"
    ).await;
    assert_eq!(
        candidates::prerequisites(&mut conn).await.unwrap(),
        [(sync, cache)]
    );
    execute(
        &store,
        "INSERT INTO goal_decisions VALUES (1, 2, 'approve', 'human:ana', 5, NULL)",
    )
    .await;
    assert!(
        candidates::prerequisites(&mut conn)
            .await
            .unwrap()
            .is_empty()
    );
    decide(&store, &competing, &changes()).await.unwrap();
    assert_eq!(candidates::revision(&mut conn, cache).await.unwrap(), 1);
    let mut next = scoped("cache", 2, 2, 1);
    stage(&store, &next).await.unwrap();
    let consent = PlanDecision {
        action: "terminal_consent".into(),
        actor: "main".into(),
        reason: Some("Publish these".into()),
        ..approve(17)
    };
    decide(&store, &next, &consent).await.unwrap();
    assert_eq!(candidates::revision(&mut conn, cache).await.unwrap(), 2);
    assert_eq!(candidates::revision(&mut conn, sync).await.unwrap(), 0);
    first.latest_version = 2;
    first.decision = Some(approve(42));
    next.decision = Some(consent);
    competing.decision = Some(changes());
    assert_eq!(
        candidates::milestone_plans(&mut conn, cache).await.unwrap(),
        [first, next, competing]
    );
    let mut owners = candidates::owners(&mut conn).await.unwrap();
    owners.sort_unstable();
    assert_eq!(owners, [(task(17), cache), (task(42), cache)]);
}
