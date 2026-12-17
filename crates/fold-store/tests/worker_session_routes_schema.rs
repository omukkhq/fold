#![cfg(test)]

use fold_core::accounts::AccountName;
use fold_core::turn_waits::{LimitKind, TurnWait};
use fold_core::{AgentName, ProjectPaths, TaskId, Timestamp, WorkerState};
use fold_store::agents::routes::{self, Route};
use fold_store::agents::{self, SessionEnd};
use fold_store::{Store, StoreError};
use sqlx::Connection;

use crate::common::{before_migration, count, exec, open};

const ROWS: &str = "
INSERT INTO agents (id, name, created_at) VALUES (1, 'builder', 0), (2, 'review-lead', 0);
INSERT INTO labels (id, name, color, created_at) VALUES (11, 'ui', 'sage', 0);
INSERT INTO areas (id, name, label_id, created_by, created_at) VALUES (11, 'web', 11, 'main', 0);
INSERT INTO tasks (id, number, title, created_by, created_at, updated_at) VALUES (7, 7, 'one', 'fold', 0, 0);
INSERT INTO worker_processes (id, agent_id, role, area_id, session_id, state, started_by, started_at, requested_model)
VALUES (1, 1, 'task_worker', 11, 's1', 'starting', 'main', 10, 'sonnet'),
       (2, 2, 'review_lead', NULL, 's2', 'starting', 'main', 10, NULL);
INSERT INTO worker_tasks (worker_process_id, task_id) VALUES (1, 7);
";

const KEY: &str = "0123456789abcdef0123456789abcdef";

fn at(millis: i64) -> Timestamp {
    Timestamp::from_millis(millis).unwrap()
}

async fn seeded() -> (tempfile::TempDir, Store) {
    let (dir, _, store) = open().await;
    store
        .write(async |tx| {
            sqlx::raw_sql(ROWS).execute(tx.conn()).await?;
            Ok::<_, StoreError>(())
        })
        .await
        .unwrap();
    (dir, store)
}

fn launch(session: &str) -> Route {
    Route {
        account: AccountName::default_account(),
        account_added_at: None,
        native: false,
        native_key: None,
        model: Some("sonnet".into()),
        advisor: Some("opus".into()),
        session_id: session.into(),
        started_at: at(10),
        pid: None,
    }
}

fn named(session: &str, key: Option<&str>) -> Route {
    Route {
        account: AccountName::parse("work").unwrap(),
        account_added_at: Some(at(5)),
        native: key.is_some(),
        native_key: key.map(str::to_owned),
        ..launch(session)
    }
}

async fn record(store: &Store, worker: i64, route: &Route) -> Result<(), StoreError> {
    store
        .write(async |tx| routes::record(tx, worker, route).await)
        .await
}

#[tokio::test]
async fn latest_follows_launch_order_and_worker_listings_include_their_old_sessions_only() {
    let (_dir, store) = seeded().await;
    record(&store, 1, &launch("s1")).await.unwrap();
    record(&store, 2, &launch("s2")).await.unwrap();
    let token = Route {
        pid: Some(41),
        started_at: at(9),
        ..named("s1", None)
    };
    store
        .write(async |tx| {
            agents::restart_worker_process(tx, 1, at(9)).await?;
            agents::set_worker_pid(tx, 1, Some(41)).await?;
            routes::record(tx, 1, &token).await
        })
        .await
        .unwrap();
    assert_eq!(routes::latest(store.read(), 2, "s1").await.unwrap(), None);
    assert_eq!(routes::latest(store.read(), 1, "s2").await.unwrap(), None);
    let native = Route {
        started_at: at(29),
        ..named("s3", Some(KEY))
    };
    store
        .write(async |tx| {
            agents::restart_worker_process(tx, 1, at(29)).await?;
            routes::change_session(tx, 1, "s3", at(30)).await?;
            routes::record(tx, 1, &native).await
        })
        .await
        .unwrap();
    let all = routes::all(store.read()).await.unwrap();
    assert_eq!(all["s1"], token);
    assert_eq!(all["s2"], launch("s2"));
    assert_eq!(all["s3"], native);
    assert_eq!(
        routes::latest(store.read(), 1, "s1").await.unwrap(),
        Some(token)
    );
    let mut conn = store.read().acquire().await.unwrap();
    let worker = agents::find_worker_process(&mut conn, &AgentName::parse("builder").unwrap())
        .await
        .unwrap()
        .unwrap();
    let listed = routes::for_workers(&mut *conn, &[worker]).await.unwrap();
    assert_eq!(listed.len(), 2);
    assert_eq!(listed["s1"], all["s1"]);
    assert_eq!(listed["s3"], native);
    assert!(
        routes::for_workers(&mut *conn, &[])
            .await
            .unwrap()
            .is_empty()
    );
}

#[tokio::test]
async fn a_stale_launch_or_a_different_pid_cannot_claim_a_session() {
    let (_dir, store) = seeded().await;
    let mut route = launch("s1");
    route.pid = Some(41);
    assert!(record(&store, 1, &route).await.is_err());
    store
        .write(async |tx| agents::set_worker_pid(tx, 1, Some(42)).await)
        .await
        .unwrap();
    assert!(record(&store, 1, &route).await.is_err());
    assert!(record(&store, 1, &launch("s1")).await.is_err());
    route.pid = Some(42);
    route.started_at = at(9);
    assert!(record(&store, 1, &route).await.is_err());
    route.started_at = at(10);
    route.session_id = "s2".into();
    assert!(record(&store, 1, &route).await.is_err());
    assert!(
        store
            .write(async |tx| routes::change_session(tx, 1, "s3", at(20)).await)
            .await
            .is_err()
    );
    route.session_id = "s1".into();
    record(&store, 1, &route).await.unwrap();
    store
        .write(async |tx| agents::set_worker_state(tx, 1, WorkerState::Working, at(20)).await)
        .await
        .unwrap();
    assert!(record(&store, 1, &route).await.is_err());
    assert_eq!(
        count(&store, "SELECT count(*) FROM worker_session_routes").await,
        1
    );
    assert_eq!(
        count(&store, "SELECT count(*) FROM worker_previous_sessions").await,
        0
    );
}

#[tokio::test]
async fn a_reused_account_name_cannot_move_a_transcript_to_a_new_native_home() {
    let (_dir, store) = seeded().await;
    let native = named("s1", Some(KEY));
    record(&store, 1, &native).await.unwrap();
    let replacement = named("s1", Some("aa112233445566778899001122334455"));
    for route in [replacement, named("s1", None), launch("s1")] {
        let error = record(&store, 1, &route).await.unwrap_err();
        assert!(error.to_string().contains("session boundary"), "{error}");
    }
    let replaced = exec(
        &store,
        "INSERT OR REPLACE INTO worker_session_routes (id, worker_process_id, session_id, started_at, account, account_added_at, native_key)
         SELECT id, worker_process_id, session_id, started_at, account, 6, native_key FROM worker_session_routes",
    )
    .await
    .unwrap_err();
    assert!(replaced.to_string().contains("append-only"), "{replaced}");
    assert_eq!(
        routes::latest(store.read(), 1, "s1").await.unwrap(),
        Some(native)
    );
    record(&store, 2, &launch("s2")).await.unwrap();
    assert!(record(&store, 2, &named("s2", Some(KEY))).await.is_err());
}

#[tokio::test]
async fn only_named_bindings_have_stamps_and_only_native_bindings_have_opaque_ids() {
    let (_dir, store) = seeded().await;
    for route in [
        Route {
            account_added_at: Some(at(1)),
            ..launch("s1")
        },
        Route {
            account_added_at: None,
            ..named("s1", None)
        },
        Route {
            native: true,
            native_key: Some(KEY.into()),
            ..launch("s1")
        },
        Route {
            native: true,
            ..named("s1", None)
        },
        Route {
            native: false,
            ..named("s1", Some(KEY))
        },
        named("s1", Some("/private/host/profile")),
        named("s1", Some("0011223344556677889900112233445g")),
        Route {
            model: Some("model content".into()),
            ..launch("s1")
        },
        Route {
            advisor: Some("--option".into()),
            ..launch("s1")
        },
    ] {
        assert!(record(&store, 1, &route).await.is_err());
    }
    assert!(routes::all(store.read()).await.unwrap().is_empty());
}

#[tokio::test]
async fn a_wait_follows_the_failed_launch_across_a_replacement_restart_and_session_change() {
    let (dir, store) = seeded().await;
    let token = named("s1", None);
    let default = launch("s1");
    let native = named("fresh", Some(KEY));
    store
        .write(async |tx| {
            routes::record(tx, 1, &default).await?;
            agents::restart_worker_process(tx, 1, at(10)).await?;
            routes::record(tx, 1, &token).await?;
            agents::record_turn_wait(tx, 1, "login", &TurnWait::Login, &token.account, at(10))
                .await?;
            agents::restart_worker_process(tx, 1, at(10)).await?;
            routes::record(tx, 1, &default).await?;
            Ok::<_, StoreError>(())
        })
        .await
        .unwrap();
    store.close().await.unwrap();
    let paths = ProjectPaths::new(dir.path().join("project"));
    let store = Store::open_project(&paths).await.unwrap();
    assert_eq!(routes::waiting(store.read(), 1).await.unwrap(), Some(token));
    assert_eq!(routes::waiting(store.read(), 2).await.unwrap(), None);

    let quota = TurnWait::UsageLimit {
        kind: LimitKind::Weekly,
        reset: None,
        resets_at: None,
    };
    store
        .write(async |tx| {
            agents::record_turn_wait(tx, 1, "quota", &quota, &default.account, at(10)).await?;
            agents::restart_worker_process(tx, 1, at(10)).await?;
            routes::change_session(tx, 1, "fresh", at(20)).await?;
            routes::record(tx, 1, &native).await
        })
        .await
        .unwrap();
    assert_eq!(
        routes::waiting(store.read(), 1).await.unwrap(),
        Some(default)
    );
    store
        .write(async |tx| {
            agents::record_turn_wait(tx, 1, "quota", &quota, &native.account, at(25)).await
        })
        .await
        .unwrap();
    assert_eq!(
        routes::waiting(store.read(), 1).await.unwrap(),
        Some(native.clone())
    );
    store
        .write(async |tx| {
            agents::record_turn_wait(
                tx,
                1,
                "offline",
                &TurnWait::Network,
                &native.account,
                at(30),
            )
            .await
        })
        .await
        .unwrap();
    assert_eq!(routes::waiting(store.read(), 1).await.unwrap(), None);
    store
        .write(async |tx| {
            agents::record_turn_wait(tx, 1, "login", &TurnWait::Login, &native.account, at(40))
                .await?;
            agents::clear_turn_wait(tx, 1).await
        })
        .await
        .unwrap();
    assert_eq!(routes::waiting(store.read(), 1).await.unwrap(), None);
}

#[tokio::test]
async fn an_upgrade_never_attributes_a_legacy_wait_to_a_replacement_launch() {
    let dir = tempfile::tempdir().unwrap();
    let paths = ProjectPaths::new(dir.path().join("project"));
    let mut conn = before_migration(&paths, "worker wait bindings").await;
    sqlx::raw_sql(ROWS).execute(&mut conn).await.unwrap();
    sqlx::raw_sql(
        "UPDATE worker_processes SET wait_reason = 'login', wait_account = 'work',
             wait_since = 5, wait_tried_at = 9 WHERE id = 1;
         INSERT INTO worker_session_routes (worker_process_id, session_id, started_at, account)
         VALUES (1, 's1', 10, 'default'), (2, 's2', 10, 'default');",
    )
    .execute(&mut conn)
    .await
    .unwrap();
    conn.close().await.unwrap();
    let store = Store::open_project(&paths).await.unwrap();
    assert_eq!(routes::waiting(store.read(), 1).await.unwrap(), None);
    assert_eq!(
        count(
            &store,
            "SELECT count(*) FROM worker_processes WHERE wait_account = 'work'"
        )
        .await,
        1
    );
    for change in [
        "UPDATE worker_processes SET wait_route_id = 1 WHERE id = 1",
        "UPDATE worker_processes SET wait_route_id = 2, wait_account = 'default' WHERE id = 1",
        "UPDATE worker_processes SET wait_route_id = 2 WHERE id = 2",
    ] {
        let error = exec(&store, change).await.unwrap_err();
        assert!(
            error.to_string().contains("worker_processes_wait_route"),
            "{error}"
        );
    }
}

#[tokio::test]
async fn upgrade_keeps_history_and_a_change_of_home_keeps_the_wait_and_assignment() {
    let dir = tempfile::tempdir().unwrap();
    let paths = ProjectPaths::new(dir.path().join("project"));
    let mut conn = before_migration(&paths, "worker session routes").await;
    sqlx::raw_sql(ROWS).execute(&mut conn).await.unwrap();
    sqlx::raw_sql(
        "INSERT INTO worker_previous_sessions (id, worker_process_id, session_id, reason, ended_at)
         VALUES (7, 1, 'old', 'handoff', 1), (12, 1, 'gone', 'lost', 2), (23, 1, 'asked', 'requested', 3);
         UPDATE worker_processes SET context_tokens = 13, session_cost_micro_usd = 17, cost_micro_usd = 20,
            wait_reason = 'login', wait_account = 'work', wait_since = 4, wait_tried_at = 9, wait_tries = 2
         WHERE id = 1;",
    )
    .execute(&mut conn)
    .await
    .unwrap();
    conn.close().await.unwrap();

    let store = Store::open_project(&paths).await.unwrap();
    assert!(routes::all(store.read()).await.unwrap().is_empty());
    for session in ["s1", "gone"] {
        assert!(
            store
                .write(async |tx| routes::change_session(tx, 1, session, at(20)).await)
                .await
                .is_err()
        );
    }
    store
        .write(async |tx| routes::change_session(tx, 1, "fresh", at(20)).await)
        .await
        .unwrap();
    let agent = AgentName::parse("builder").unwrap();
    let previous = agents::previous_sessions(store.read()).await.unwrap();
    let history: Vec<_> = previous[&agent]
        .iter()
        .map(|row| (row.session_id.as_str(), row.reason, row.ended_at))
        .collect();
    assert_eq!(
        history,
        [
            ("old", SessionEnd::Handoff, at(1)),
            ("gone", SessionEnd::Lost, at(2)),
            ("asked", SessionEnd::Requested, at(3)),
            ("s1", SessionEnd::AccountChanged, at(20)),
        ]
    );
    assert_eq!(
        count(
            &store,
            "SELECT id FROM worker_previous_sessions WHERE session_id = 'asked'"
        )
        .await,
        23
    );
    fold_store::testing::assert_append_only(&store, "worker_previous_sessions").await;
    let mut conn = store.read().acquire().await.unwrap();
    let worker = agents::find_worker_process(&mut conn, &agent)
        .await
        .unwrap()
        .unwrap();
    drop(conn);
    assert_eq!(worker.session_id, "fresh");
    assert_eq!(worker.started_at, at(10));
    assert_eq!(worker.tasks, [TaskId::from_number(7).unwrap()]);
    assert_eq!(worker.requested_model.as_deref(), Some("sonnet"));
    assert_eq!((worker.cost_micro_usd, worker.context_tokens), (20, 0));
    let wait = worker.wait.unwrap();
    assert_eq!(wait.account.unwrap().as_str(), "work");
    assert_eq!((wait.since, wait.tried_at, wait.tries), (at(4), at(9), 2));
    assert_eq!(
        count(
            &store,
            "SELECT session_cost_micro_usd FROM worker_processes WHERE id = 1"
        )
        .await,
        0
    );
}
