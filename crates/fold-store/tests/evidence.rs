#![cfg(test)]

use std::borrow::Cow;

use fold_core::{
    CheckRunId, GoalId, MilestoneId, ProjectPaths, RequestId, RevisionId, TaskId, Timestamp,
};
use fold_store::tasks::evidence::{self, EvidenceRow, OutcomeRow, SourceRow};
use fold_store::{Store, StoreError};
use sqlx::Connection;
use sqlx::migrate::Migrator;
use sqlx::sqlite::{SqliteConnectOptions, SqliteConnection};

use crate::common::{exec, open};

// Deliberately different internal and public ids and identical timestamps.
const SEED: &str = r#"
INSERT INTO agents (id, name, created_at) VALUES (1, 'coordinator', 0), (2, 'main', 0);
INSERT INTO agent_tags (agent_id, tag, created_at) VALUES (1, 'main', 0);
INSERT INTO revisions (id, number, hash, tree_hash, created_at) VALUES (8, 1, 'h1', 'base', 0);
INSERT INTO refs VALUES ('main', 8);
INSERT INTO requests (id, number, body, requester, created_at, updated_at) VALUES (9, 17, 'Lost edits', 'human:ana', 0, 0);
INSERT INTO goals VALUES (1, 21, 'human:ana', 0);
INSERT INTO milestones VALUES (1, 7, 1, 'save', 0), (2, 8, 1, 'sync', 0);
INSERT INTO goal_criteria VALUES (1, 1, 'user', 1, 1, 'human', 'Visible', ''),
    (1, 1, 'disk', 2, 0, 'check', 'Stored', ''), (1, 1, 'flow', 3, 0, 'flow', 'Reloads', '');
INSERT INTO milestone_versions VALUES (1, 1, 'save', 1, 'Persist'), (1, 1, 'sync', 2, 'Reload');
INSERT INTO milestone_criteria VALUES (1, 1, 'save', 1, 'disk'), (1, 1, 'sync', 1, 'flow');
INSERT INTO goal_versions (goal_id, version, outcome, rationale, created_by, created_at, request_key)
    VALUES (1, 1, 'Offline', '', 'human:ana', 0, 'draft');
INSERT INTO goal_submissions VALUES (1, 1, 'coordinator', 0);
INSERT INTO goal_decisions VALUES (1, 1, 'approve', 'human:ana', 0, NULL);
INSERT INTO goal_review_receipts VALUES ('human:ana', 'approve', 1, 1, 'approve', 0);
INSERT INTO tasks (id, number, title, created_by, created_at, updated_at, kind, status, feature) VALUES
    (1, 41, 'Write', 'coordinator', 0, 0, 'proposal', 'todo', 0),
    (2, 42, 'Read', 'coordinator', 0, 0, 'proposal', 'todo', 0),
    (3, 31, 'Inspect', 'coordinator', 0, 0, 'human', 'done', 0),
    (4, 43, 'Reload', 'coordinator', 0, 0, 'proposal', 'todo', 1);
INSERT INTO completions (id, task_id, kind, created_at) VALUES (11, 3, 'human', 0);
INSERT INTO plan_candidates (name,version,summary,author,created_at,goal_id,goal_version,milestone_key,expected_plan_revision,command,review_all,request_key)
    VALUES ('write',1,'Save','coordinator',0,1,1,'save',0,'[{"key":"write"},{"key":"inspect"}]',0,'write'),
           ('read',1,'Load','coordinator',0,1,1,'sync',0,'[{"key":"read"},{"key":"flow"}]',0,'read');
INSERT INTO plan_candidate_tasks VALUES ('write',1,1,'write',41), ('write',1,2,'inspect',31), ('read',1,1,'read',42), ('read',1,2,'flow',43);
INSERT INTO plan_decisions (name, version, action, actor, created_at, reason, milestone_number, expected_plan_revision) VALUES ('write',1,'approve_and_publish','human:ana',0,NULL,7,0), ('read',1,'approve_and_publish','human:ana',0,NULL,8,0);
"#;

fn goal() -> GoalId {
    GoalId::from_number(21).unwrap()
}

fn task(n: u32) -> TaskId {
    TaskId::from_number(n).unwrap()
}

fn rev(n: u32) -> RevisionId {
    RevisionId::from_number(n).unwrap()
}

fn run(n: u32) -> CheckRunId {
    CheckRunId::from_number(n).unwrap()
}

fn link(number: u32) -> EvidenceRow {
    EvidenceRow {
        version: 1,
        key: "user".into(),
        number,
        actor: "human:ana".into(),
        created_at: Timestamp::from_millis(0).unwrap(),
        passed: true,
        revision: rev(1),
        check: None,
        task: None,
        origin: None,
        note: "Edits still visible after restart".into(),
        scope: "original".into(),
        request_key: format!("proof-{number}"),
        regression: None,
        invalidates: None,
    }
}

async fn batch(store: &Store, sql: &str) -> Result<(), StoreError> {
    store
        .write(async |tx| {
            sqlx::raw_sql(sqlx::AssertSqlSafe(sql))
                .execute(tx.conn())
                .await?;
            Ok(())
        })
        .await
}

async fn seeded() -> (tempfile::TempDir, Store) {
    let (dir, _paths, store) = open().await;
    batch(&store, SEED).await.unwrap();
    (dir, store)
}

async fn insert(store: &Store, row: &EvidenceRow) -> Result<(), StoreError> {
    store
        .write(async |tx| evidence::insert(tx, goal(), row).await)
        .await
}

#[tokio::test]
async fn upgrade_keeps_publications_and_completions_without_inventing_proof() {
    let dir = tempfile::tempdir().unwrap();
    let paths = ProjectPaths::new(dir.path().join("project"));
    std::fs::create_dir_all(paths.db().parent().unwrap()).unwrap();
    let options = SqliteConnectOptions::new()
        .filename(paths.db())
        .create_if_missing(true)
        .foreign_keys(true);
    let mut before: Migrator = sqlx::migrate!("./migrations/project");
    let added = before
        .migrations
        .iter()
        .position(|m| m.description == "goal evidence")
        .unwrap();
    before.migrations = Cow::Owned(before.migrations[..added].to_vec());
    let mut conn = SqliteConnection::connect_with(&options).await.unwrap();
    before.run(&mut conn).await.unwrap();
    let mut tx = conn.begin().await.unwrap();
    sqlx::raw_sql(SEED).execute(&mut *tx).await.unwrap();
    tx.commit().await.unwrap();
    conn.close().await.unwrap();

    let store = Store::open_project(&paths).await.unwrap();
    let mut conn = store.read().acquire().await.unwrap();
    assert_eq!(evidence::head(&mut conn).await.unwrap(), rev(1));
    assert_eq!(evidence::outcome(&mut conn, goal(), 1).await.unwrap(), None);
    assert!(
        evidence::history(&mut conn, goal(), 1)
            .await
            .unwrap()
            .is_empty()
    );
    let rows = evidence::work(&mut conn, goal(), 1).await.unwrap();
    assert_eq!(
        rows.iter()
            .map(|r| (
                r.task.number(),
                r.milestone.number(),
                r.complete,
                r.completion,
                r.plan_revision
            ))
            .collect::<Vec<_>>(),
        [
            (31, 7, true, Some(11), 1),
            (41, 7, false, None, 1),
            (42, 8, false, None, 1),
            (43, 8, false, None, 1)
        ]
    );
    assert!(
        evidence::work(&mut conn, goal(), 2)
            .await
            .unwrap()
            .is_empty()
    );
    batch(&store, "INSERT INTO task_reopens (task_id,completion_id,reopened_by_human,created_at) VALUES (3,11,'ana',0);
        DELETE FROM tasks WHERE number = 41;
        INSERT INTO goal_criteria VALUES (1,2,'user',1,1,'human','Retains edits','');
        INSERT INTO milestone_versions VALUES (1,2,'save',1,'Save');
        INSERT INTO goal_versions (goal_id,version,outcome,rationale,created_by,created_at,request_key) VALUES (1,2,'Persist','','human:ana',0,'new');").await.unwrap();
    let rows = evidence::work(&mut conn, goal(), 1).await.unwrap();
    assert_eq!(rows.len(), 4);
    assert!(rows.iter().all(|r| !r.complete && r.completion.is_none()));
    let tasks = [task(41), task(31), task(31)];
    assert_eq!(
        evidence::affected(&mut conn, &tasks).await.unwrap(),
        [(goal(), 1)]
    );
    batch(
        &store,
        "INSERT INTO completions (task_id,kind,created_at) VALUES (3,'human',0);
        UPDATE tasks SET archived_at = 0 WHERE id = 3;
        INSERT INTO goal_submissions VALUES (1,2,'coordinator',0);
        INSERT INTO goal_decisions VALUES (1,2,'approve','human:ana',0,NULL);",
    )
    .await
    .unwrap();
    let rows = evidence::work(&mut conn, goal(), 1).await.unwrap();
    assert!(!rows[0].complete);
    assert_eq!(rows[0].completion, Some(12));
    assert!(
        evidence::affected(&mut conn, &tasks)
            .await
            .unwrap()
            .is_empty()
    );
    let error = insert(&store, &link(1)).await.unwrap_err();
    assert!(
        error.to_string().contains("criterion_evidence_active"),
        "{error}"
    );
    insert(
        &store,
        &EvidenceRow {
            version: 2,
            ..link(1)
        },
    )
    .await
    .unwrap();
    drop(conn);
    drop(store);
    let store = Store::open_project(&paths).await.unwrap();
    let mut conn = store.read().acquire().await.unwrap();
    assert_eq!(
        evidence::history(&mut conn, goal(), 2).await.unwrap(),
        [EvidenceRow {
            version: 2,
            ..link(1)
        }]
    );
    assert!(
        evidence::history(&mut conn, goal(), 1)
            .await
            .unwrap()
            .is_empty()
    );
}

#[tokio::test]
async fn corrections_regressions_and_invalidations_never_rewrite_the_achievement() {
    let (_dir, store) = seeded().await;
    let first = link(1);
    let now = first.created_at;
    let milestone = MilestoneId::from_number(7).unwrap();
    let proof = [(first.key.clone(), first.number)];
    insert(&store, &first).await.unwrap();
    for wrong in [vec![], vec![("disk".into(), 1)], vec![("user".into(), 2)]] {
        assert!(
            store
                .write(async |tx| evidence::achieve(tx, goal(), 1, rev(1), &wrong, now).await)
                .await
                .is_err()
        );
    }
    store
        .write(async |tx| {
            assert!(evidence::verified(tx, goal(), 1, milestone, "scope-a", now).await?);
            assert!(!evidence::verified(tx, goal(), 1, milestone, "scope-a", now).await?);
            assert!(evidence::verified(tx, goal(), 1, milestone, "scope-b", now).await?);
            evidence::achieve(tx, goal(), 1, rev(1), &proof, now).await
        })
        .await
        .unwrap();
    let regression = EvidenceRow {
        passed: false,
        note: "Lost edits".into(),
        regression: RequestId::from_number(17),
        ..link(2)
    };
    insert(&store, &regression).await.unwrap();
    let corrected = link(3);
    insert(&store, &corrected).await.unwrap();
    let invalid = EvidenceRow {
        passed: false,
        invalidates: Some(3),
        note: "Wrong account".into(),
        ..link(4)
    };
    insert(&store, &invalid).await.unwrap();
    let after_invalidation = EvidenceRow {
        number: 5,
        request_key: "after-invalidation".into(),
        ..regression.clone()
    };
    insert(&store, &after_invalidation).await.unwrap();
    let error = insert(
        &store,
        &EvidenceRow {
            number: 6,
            request_key: "duplicate-regression".into(),
            ..regression.clone()
        },
    )
    .await
    .unwrap_err();
    assert!(
        error.to_string().contains("criterion_evidence_regression"),
        "{error}"
    );
    let mut conn = store.read().acquire().await.unwrap();
    assert_eq!(
        evidence::receipt(&mut conn, "human:ana", "proof-1")
            .await
            .unwrap(),
        Some((goal(), first.clone()))
    );
    assert_eq!(
        evidence::receipt(&mut conn, "human:bob", "proof-1")
            .await
            .unwrap(),
        None
    );
    assert_eq!(
        evidence::history(&mut conn, goal(), 1).await.unwrap(),
        [first, regression, corrected, invalid, after_invalidation]
    );
    assert_eq!(
        evidence::outcome(&mut conn, goal(), 1).await.unwrap(),
        Some(OutcomeRow {
            revision: rev(1),
            created_at: now
        })
    );
    assert_eq!(
        evidence::achievement_proof(&mut conn, goal(), 1)
            .await
            .unwrap(),
        proof
    );
    let error = exec(
        &store,
        "INSERT INTO goal_outcome_proof VALUES(1,1,'user',3)",
    )
    .await
    .unwrap_err();
    assert!(
        error.to_string().contains("goal_outcome_proof_sealed"),
        "{error}"
    );
    let error = batch(&store, r#"INSERT INTO tasks (number,title,created_by,created_at,updated_at) VALUES (44,'Late','coordinator',0,0);
        INSERT INTO plan_candidates (name,version,summary,author,created_at,goal_id,goal_version,milestone_key,expected_plan_revision,command,review_all,request_key)
            VALUES ('late',1,'Late','coordinator',0,1,1,'save',1,'[{"key":"late"}]',0,'late');
        INSERT INTO plan_candidate_tasks VALUES ('late',1,1,'late',44);
        INSERT INTO plan_decisions (name, version, action, actor, created_at, reason, milestone_number, expected_plan_revision) VALUES ('late',1,'approve_and_publish','human:ana',0,NULL,7,1);"#).await.unwrap_err();
    assert!(
        error.to_string().contains("plan_decisions_unachieved"),
        "{error}"
    );
}

#[tokio::test]
async fn transitive_prerequisites_are_counted_once_per_owner_and_reopen_the_scope() {
    let (_dir, store) = seeded().await;
    batch(&store, "INSERT INTO tasks (id, number, title, created_by, created_at, updated_at, kind, status)
        VALUES (5, 50, 'Import', 'human:ana', 0, 0, 'human', 'done'),
               (6, 60, 'Approve', 'human:ana', 0, 0, 'human', 'done');
        INSERT INTO completions(task_id, kind, created_at) VALUES (5, 'human', 0), (6, 'human', 0);
        INSERT INTO dependencies VALUES (1,3,'direct','coordinator',0), (3,5,'direct','coordinator',0),
             (1,5,'direct','coordinator',0), (2,5,'direct','coordinator',0), (5,6,'direct','coordinator',0);").await.unwrap();
    let mut conn = store.read().acquire().await.unwrap();
    let rows = evidence::work(&mut conn, goal(), 1).await.unwrap();
    assert_eq!(
        rows.iter()
            .filter(|r| r.owned)
            .map(|r| r.task.number())
            .collect::<Vec<_>>(),
        [31, 41, 42, 43]
    );
    assert_eq!(
        rows.iter()
            .filter(|r| !r.owned)
            .map(|r| (
                r.task.number(),
                r.milestone.number(),
                r.plan_revision,
                r.complete
            ))
            .collect::<Vec<_>>(),
        [
            (50, 7, 0, true),
            (50, 8, 0, true),
            (60, 7, 0, true),
            (60, 8, 0, true)
        ]
    );
    exec(&store, "INSERT INTO task_reopens (task_id,completion_id,reopened_by_human,created_at) VALUES (6,13,'ana',0)").await.unwrap();
    assert_eq!(
        evidence::affected(&mut conn, &[task(60)]).await.unwrap(),
        [(goal(), 1)]
    );
    let rows = evidence::work(&mut conn, goal(), 1).await.unwrap();
    assert_eq!(
        rows.iter()
            .filter(|r| !r.owned && !r.complete && r.completion.is_none())
            .map(|r| r.task.number())
            .collect::<Vec<_>>(),
        [60, 60]
    );
}

#[tokio::test]
async fn notice_receipts_are_scoped_to_the_criterion_and_changed_work() {
    let (_dir, store) = seeded().await;
    let now = Timestamp::from_millis(0).unwrap();
    for (key, scope, expected) in [
        ("user", "one", true),
        ("disk", "one", true),
        ("user", "one", false),
        ("user", "two", true),
    ] {
        let inserted = store
            .write(async |tx| evidence::notify(tx, goal(), 1, key, scope, now).await)
            .await
            .unwrap();
        assert_eq!(inserted, expected);
    }
    let error = store
        .write(async |tx| evidence::notify(tx, goal(), 1, "other", "one", now).await)
        .await
        .unwrap_err();
    assert!(error.to_string().contains("FOREIGN KEY"), "{error}");
}

#[tokio::test]
async fn receipts_proof_types_and_human_authority_are_not_interchangeable() {
    let (_dir, store) = seeded().await;
    for (row, cause) in [
        (
            EvidenceRow {
                actor: "coordinator".into(),
                ..link(1)
            },
            "authority",
        ),
        (
            EvidenceRow {
                key: "disk".into(),
                ..link(1)
            },
            "kind",
        ),
        (
            EvidenceRow {
                note: " ".into(),
                ..link(1)
            },
            "note",
        ),
        (
            EvidenceRow {
                note: "a".repeat(1001),
                ..link(1)
            },
            "note",
        ),
        (
            EvidenceRow {
                request_key: "draft".into(),
                ..link(1)
            },
            "unused_key",
        ),
        (
            EvidenceRow {
                request_key: "approve".into(),
                ..link(1)
            },
            "unused_key",
        ),
        (
            EvidenceRow {
                regression: RequestId::from_number(17),
                passed: false,
                ..link(1)
            },
            "regression",
        ),
        (link(2), "successor"),
    ] {
        let error = insert(&store, &row).await.unwrap_err();
        assert!(
            error
                .to_string()
                .contains(&format!("criterion_evidence_{cause}")),
            "{error}"
        );
    }
    insert(&store, &link(1)).await.unwrap();
    let error = insert(
        &store,
        &EvidenceRow {
            request_key: "proof-1".into(),
            ..link(2)
        },
    )
    .await
    .unwrap_err();
    assert!(error.unique_violation());
    for sql in [
        "INSERT INTO goal_review_receipts VALUES ('human:ana','proof-1',1,1,'approve',0)",
        "INSERT INTO goal_versions (goal_id,version,outcome,rationale,created_by,created_at,request_key) VALUES (1,2,'new','','human:ana',0,'proof-1')",
    ] {
        let error = exec(&store, sql).await.unwrap_err();
        assert!(error.to_string().contains("not_evidence"), "{error}");
    }
    let invalid = EvidenceRow {
        passed: false,
        invalidates: Some(1),
        ..link(2)
    };
    for actor in ["coordinator", "main"] {
        let error = insert(
            &store,
            &EvidenceRow {
                actor: actor.into(),
                ..invalid.clone()
            },
        )
        .await
        .unwrap_err();
        assert!(error.to_string().contains("authority"), "{error}");
    }
    insert(&store, &invalid).await.unwrap();
    let error = insert(
        &store,
        &EvidenceRow {
            passed: false,
            invalidates: Some(1),
            ..link(3)
        },
    )
    .await
    .unwrap_err();
    assert!(
        error.to_string().contains("criterion_evidence_source"),
        "{error}"
    );
    for number in [1, 2] {
        let proof = [("user".into(), number)];
        let error = store
            .write(async |tx| {
                evidence::achieve(tx, goal(), 1, rev(1), &proof, invalid.created_at).await
            })
            .await
            .unwrap_err();
        assert!(
            error.to_string().contains("goal_outcomes_proven"),
            "{error}"
        );
    }
}

const PROPOSALS: &str = "
INSERT INTO workers (id,agent_id,name,created_at) VALUES (1,2,'main',0);
INSERT INTO workspaces (id,number,task_id,worker_id,kind,path,base_revision_id,state,created_at)
    VALUES (1,1,1,1,'task','ws/t-41',8,'active',0), (2,2,2,1,'task','ws/t-42',8,'active',0);
INSERT INTO changesets (id,number,workspace_id,task_id,base_revision_id,tree_hash,message,created_by,created_at)
    VALUES (1,1,1,1,8,'first','write','main',0), (2,2,2,2,8,'second','read','main',0);
INSERT INTO proposals (id,number,task_id,author_worker_id,title,created_at,updated_at)
    VALUES (1,1,1,1,'Write',0,0), (2,2,2,1,'Read',0,0);
INSERT INTO proposal_versions (id,proposal_id,version,base_revision_id,tree_hash,head_changeset_id,created_by,created_at)
    VALUES (1,1,1,8,'first',1,'main',0), (2,2,1,8,'second',2,'main',0), (3,1,2,8,'first',1,'main',0);";

const PUBLISH: &str = "
INSERT INTO integrations (id,number,kind,proposal_id,version_id,result,revision_id,review_batch_id,actor,created_at)
    VALUES (31,1,'proposal',1,3,'succeeded',9,(SELECT id FROM review_batches),'coordinator',0),
           (32,2,'proposal',2,2,'succeeded',10,(SELECT id FROM review_batches),'coordinator',0);
INSERT INTO revisions (id,number,hash,tree_hash,parent_id,integration_id,created_at)
    VALUES (9,2,'h2','merged',8,31,0), (10,3,'h3','both',9,32,0);
UPDATE refs SET revision_id = 10;
INSERT INTO completions (task_id,kind,integration_id,created_at) VALUES (1,'integration',31,0), (2,'integration',32,0);
UPDATE tasks SET status = 'done' WHERE id IN (1,2);";

#[tokio::test]
async fn only_a_real_integration_check_for_the_published_version_base_and_tree_qualifies() {
    let (_dir, store) = seeded().await;
    batch(&store, PROPOSALS).await.unwrap();
    let mut conn = store.read().acquire().await.unwrap();
    for (number, version, tree, result) in [
        (1, 1, "merged", "passed"),
        (2, 3, "first", "passed"),
        (3, 3, "merged", "failed"),
        (4, 3, "merged", "passed"),
    ] {
        batch(&store, &format!("INSERT INTO check_runs (id,number,stage,purpose,task_id,proposal_id,version_id,base_revision_id,tree_hash,actor,created_at)
            VALUES ({number},{number},'integration','integrate',1,1,{version},8,'{tree}','main',0);
            INSERT INTO check_results (run_id,position,kind,name,required,outcome,duration_ms,log,log_bytes,truncated)
            VALUES ({number},0,'check','save',1,'{result}',0,X'',0,0),
                   ({number},1,'check','web-only',1,'skipped',0,X'',0,0);
            UPDATE check_runs SET state='{result}',finished_at=0 WHERE id={number};")).await.unwrap();
    }
    assert_eq!(
        evidence::check_source(&mut conn, run(4), task(41))
            .await
            .unwrap(),
        None
    );
    batch(&store, PUBLISH).await.unwrap();
    batch(&store, "INSERT INTO check_runs (id,number,stage,purpose,task_id,proposal_id,version_id,base_revision_id,tree_hash,actor,created_at,state,finished_at)
        VALUES (5,5,'integration','integrate',1,1,3,8,'merged','main',0,'passed',0);
        INSERT INTO check_runs (id,number,stage,purpose,task_id,workspace_id,worker_id,base_revision_id,tree_hash,actor,created_at)
        VALUES (6,6,'proposal','check',1,1,1,8,'merged','main',0);
        INSERT INTO check_runs (id,number,stage,purpose,task_id,proposal_id,version_id,base_revision_id,tree_hash,actor,created_at)
        VALUES (7,7,'integration','integrate',1,1,3,9,'merged','main',0);
        INSERT INTO check_results (run_id,position,kind,name,required,outcome,duration_ms,log,log_bytes,truncated)
        VALUES (6,0,'check','save',1,'passed',0,X'',0,0), (7,0,'check','save',1,'passed',0,X'',0,0);
        UPDATE check_runs SET state='passed',finished_at=0 WHERE id IN (6,7);").await.unwrap();
    for (number, target) in [
        (1, 41),
        (2, 41),
        (3, 41),
        (4, 42),
        (5, 41),
        (6, 41),
        (7, 41),
    ] {
        assert_eq!(
            evidence::check_source(&mut conn, run(number), task(target))
                .await
                .unwrap(),
            None
        );
    }
    assert_eq!(
        evidence::check_source(&mut conn, run(4), task(41))
            .await
            .unwrap(),
        Some(SourceRow {
            task: task(41),
            revision: rev(2),
            passed: true,
            order: 4,
            boundary: None
        })
    );
    let row = EvidenceRow {
        key: "disk".into(),
        actor: "coordinator".into(),
        check: Some(run(4)),
        task: Some(task(41)),
        revision: rev(2),
        ..link(1)
    };
    for bad in [
        EvidenceRow {
            revision: rev(3),
            ..row.clone()
        },
        EvidenceRow {
            check: Some(run(1)),
            ..row.clone()
        },
    ] {
        let error = insert(&store, &bad).await.unwrap_err();
        assert!(
            error.to_string().contains("criterion_evidence_check"),
            "{error}"
        );
    }
    let error = insert(
        &store,
        &EvidenceRow {
            actor: "main".into(),
            ..row.clone()
        },
    )
    .await
    .unwrap_err();
    assert!(error.to_string().contains("authority"), "{error}");
    insert(&store, &row).await.unwrap();
    exec(&store, "DELETE FROM agent_tags").await.unwrap();
    assert_eq!(
        evidence::source_order(&mut conn, &row).await.unwrap(),
        Some(4)
    );
    assert_eq!(
        evidence::history(&mut conn, goal(), 1).await.unwrap(),
        [row]
    );
}

#[tokio::test]
async fn batch_proof_names_the_final_tree_but_only_for_its_checked_in_scope_members() {
    let (_dir, store) = seeded().await;
    batch(&store, PROPOSALS).await.unwrap();
    batch(&store, "INSERT INTO review_batches (id,number,holder_worker_id,created_at) VALUES (1,1,1,0);
        INSERT INTO review_batch_members (batch_id,proposal_id,version_id,position) VALUES (1,1,3,1), (1,2,2,2);
        UPDATE review_batches SET state='submitted',submitted_at=0;
        INSERT INTO check_runs (id,number,stage,purpose,task_id,proposal_id,version_id,base_revision_id,tree_hash,actor,created_at,review_batch_id)
        VALUES (4,15,'integration','integrate',2,2,2,8,'both','main',0,1);
        INSERT INTO check_run_members VALUES (4,3), (4,2);
        INSERT INTO check_results (run_id,position,kind,name,required,outcome,duration_ms,log,log_bytes,truncated)
        VALUES (4,0,'check','disk',1,'passed',0,X'',0,0);
        UPDATE check_runs SET state='passed',finished_at=0;").await.unwrap();
    batch(&store, PUBLISH).await.unwrap();
    let mut conn = store.read().acquire().await.unwrap();
    assert_eq!(
        evidence::check_source(&mut conn, run(15), task(41))
            .await
            .unwrap(),
        None
    );
    exec(&store, "INSERT INTO review_batch_integrations (batch_id,outcome,check_run_id,created_at) VALUES (1,'together',4,0)").await.unwrap();
    for member in [41, 42] {
        assert_eq!(
            evidence::check_source(&mut conn, run(15), task(member))
                .await
                .unwrap(),
            Some(SourceRow {
                task: task(member),
                revision: rev(3),
                passed: true,
                order: 15,
                boundary: None
            })
        );
    }
    let work = evidence::work(&mut conn, goal(), 1).await.unwrap();
    assert_eq!(work[1].revision, Some(rev(2)));
    assert_eq!(work[2].revision, Some(rev(3)));
    let row = EvidenceRow {
        key: "disk".into(),
        check: Some(run(15)),
        task: Some(task(41)),
        revision: rev(3),
        ..link(1)
    };
    let error = insert(
        &store,
        &EvidenceRow {
            task: Some(task(42)),
            ..row.clone()
        },
    )
    .await
    .unwrap_err();
    assert!(
        error.to_string().contains("criterion_evidence_owned"),
        "{error}"
    );
    insert(&store, &row).await.unwrap();
    assert!(
        evidence::newer_than_regression(&mut conn, goal(), 1, "disk", 15)
            .await
            .unwrap()
    );
    insert(
        &store,
        &EvidenceRow {
            key: "disk".into(),
            passed: false,
            revision: rev(3),
            regression: RequestId::from_number(17),
            ..link(2)
        },
    )
    .await
    .unwrap();
    assert!(
        !evidence::newer_than_regression(&mut conn, goal(), 1, "disk", 15)
            .await
            .unwrap()
    );
    assert!(
        evidence::newer_than_regression(&mut conn, goal(), 1, "disk", 16)
            .await
            .unwrap()
    );
}

#[tokio::test]
async fn flow_history_keeps_the_exact_test_after_a_newer_verdict() {
    let (_dir, store) = seeded().await;
    let mut conn = store.read().acquire().await.unwrap();
    let origin = "abcdefghijklmnopqrstuvwxyz0123456789ABCDEFG";
    batch(&store, "INSERT INTO checklists (id,task_id,name,position,created_at) VALUES (1,4,'Verify',1,0);
        INSERT INTO checklist_items (number,checklist_id,linked_task_id,position,created_at) VALUES (1,1,3,1,0);
        INSERT INTO dependencies VALUES (4,3,'checklist','coordinator',0);
        INSERT INTO flow_test_captures (id,revision_id,completion_id,captured_at,task_id,human) VALUES (13,8,11,0,4,'ana');
        INSERT INTO flow_test_origins (origin,capture_id) VALUES ('abcdefghijklmnopqrstuvwxyz0123456789ABCDEFG',13);
        INSERT INTO flow_tests (task_id,passed,evidence,recorded_by_human,created_at,origin)
            VALUES (4,0,'Missing edit','ana',0,'abcdefghijklmnopqrstuvwxyz0123456789ABCDEFG');").await.unwrap();
    // A non-code prerequisite of the other owned task completed after this
    // capture but at the same millisecond. It is not a child of the feature.
    batch(
        &store,
        "INSERT INTO tasks (id,number,title,created_by,created_at,updated_at,kind,status)
            VALUES (5,50,'Prepare','human:ana',0,0,'human','done');
        INSERT INTO completions(task_id,kind,created_at) VALUES (5,'human',0);
        INSERT INTO dependencies VALUES (2,5,'direct','coordinator',0);",
    )
    .await
    .unwrap();
    let rows = evidence::work(&mut conn, goal(), 1).await.unwrap();
    assert_eq!(
        rows.iter().find(|r| r.task == task(50)).unwrap().completion,
        Some(12)
    );
    let row = EvidenceRow {
        key: "flow".into(),
        origin: Some(origin.into()),
        task: Some(task(43)),
        passed: false,
        ..link(1)
    };
    assert_eq!(
        evidence::flow_source(&mut conn, task(43), origin)
            .await
            .unwrap(),
        Some(SourceRow {
            task: task(43),
            passed: false,
            revision: rev(1),
            order: 13,
            boundary: Some(11)
        })
    );
    let error = insert(
        &store,
        &EvidenceRow {
            passed: true,
            ..row.clone()
        },
    )
    .await
    .unwrap_err();
    assert!(
        error.to_string().contains("criterion_evidence_flow"),
        "{error}"
    );
    insert(&store, &row).await.unwrap();
    batch(&store, "INSERT INTO flow_test_captures (id,revision_id,completion_id,captured_at,task_id,human) VALUES (14,8,12,0,4,'ana');
        INSERT INTO flow_test_origins (origin,capture_id) VALUES ('abcdefghijklmnopqrstuvwxyz0123456789ABCDEFH',14);
        INSERT INTO flow_tests (task_id,passed,evidence,recorded_by_human,created_at,origin)
            VALUES (4,1,'Now visible','ana',0,'abcdefghijklmnopqrstuvwxyz0123456789ABCDEFH');").await.unwrap();
    assert_eq!(
        evidence::flow_source(&mut conn, task(43), origin)
            .await
            .unwrap(),
        None
    );
    assert_eq!(
        evidence::source_order(&mut conn, &row).await.unwrap(),
        Some(13)
    );
    assert_eq!(
        evidence::history(&mut conn, goal(), 1).await.unwrap(),
        [row]
    );
    let pass = EvidenceRow {
        key: "flow".into(),
        task: Some(task(43)),
        origin: Some("abcdefghijklmnopqrstuvwxyz0123456789ABCDEFH".into()),
        ..link(2)
    };
    insert(&store, &pass).await.unwrap();
    // In-flight copy 15 has not even registered an origin when the regression arrives.
    exec(&store, "INSERT INTO flow_test_captures (id,revision_id,completion_id,captured_at,copy_number,agent_id)
        VALUES (15,8,12,0,1,1)").await.unwrap();
    insert(
        &store,
        &EvidenceRow {
            key: "flow".into(),
            passed: false,
            regression: RequestId::from_number(17),
            ..link(3)
        },
    )
    .await
    .unwrap();
    exec(&store, "INSERT INTO flow_test_captures (id,revision_id,completion_id,captured_at,copy_number,agent_id)
        VALUES (16,8,12,0,2,1)").await.unwrap();
    for order in [14, 15, 16] {
        assert_eq!(
            evidence::newer_than_regression(&mut conn, goal(), 1, "flow", order)
                .await
                .unwrap(),
            order == 16
        );
    }
    assert!(
        evidence::newer_than_regression(&mut conn, goal(), 1, "disk", 14)
            .await
            .unwrap()
    );
}
