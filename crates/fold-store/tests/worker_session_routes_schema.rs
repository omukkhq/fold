#![cfg(test)]

use fold_core::accounts::AccountName;
use fold_core::config::Runtime;

const ASTRA: &str = "openai-codex/gpt-6.3-astra";
use fold_core::turn_waits::{LimitKind, TurnWait};
use fold_core::{AgentName, ProjectPaths, TaskId, Timestamp, WorkerState};
use fold_store::agents::routes::{self, Route};
use fold_store::agents::{self, SessionEnd};
use fold_store::{Store, StoreError};
use sqlx::Connection;

use crate::common::{before_migration, count, exec, open};

const ROWS: &str = "
INSERT INTO agents (id, name, created_at) VALUES (1, 'builder', 0), (2, 'review-lead', 0), (3, 'reviewer-1', 0);
INSERT INTO labels (id, name, color, created_at) VALUES (11, 'ui', 'sage', 0);
INSERT INTO areas (id, name, label_id, created_by, created_at) VALUES (11, 'web', 11, 'main', 0);
INSERT INTO tasks (id, number, title, created_by, created_at, updated_at) VALUES (7, 7, 'one', 'fold', 0, 0);
INSERT INTO worker_processes (id, agent_id, role, area_id, session_id, state, started_by, started_at, requested_model)
VALUES (1, 1, 'task_worker', 11, 's1', 'starting', 'main', 10, 'sonnet'),
       (2, 2, 'review_lead', NULL, 's2', 'starting', 'main', 10, NULL),
       (3, 3, 'reviewer', NULL, 'review', 'starting', 'main', 10, NULL);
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

async fn selection(store: &Store, name: &str) -> (Runtime, Option<String>) {
    let mut conn = store.read().acquire().await.unwrap();
    let row = agents::find_worker_process(&mut conn, &AgentName::parse(name).unwrap())
        .await
        .unwrap()
        .unwrap();
    (row.planned_runtime, row.planned_model)
}

fn launch(session: &str) -> Route {
    Route {
        runtime: Runtime::Claude,
        account: AccountName::default_account(),
        account_added_at: None,
        native: false,
        native_key: None,
        model: Some("sonnet".into()),
        advisor_disabled: false,
        effort: None,
        experiment_arm: None,
        prompt_fingerprint: None,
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

fn omp(session: &str) -> Route {
    Route {
        runtime: Runtime::Omp,
        model: Some(ASTRA.into()),
        ..named(session, Some(KEY))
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
async fn upgrade_keeps_the_claude_launch_and_wait_until_an_explicit_fresh_handoff() {
    let dir = tempfile::tempdir().unwrap();
    let paths = ProjectPaths::new(dir.path().join("project"));
    let mut conn = before_migration(&paths, "reviewer runtime").await;
    sqlx::raw_sql(ROWS).execute(&mut conn).await.unwrap();
    sqlx::raw_sql(
        "INSERT INTO worker_session_routes
             (id, worker_process_id, session_id, started_at, account, account_added_at, native_key, model, advisor)
         VALUES (14, 3, 'review', 10, 'work', 5, '0123456789abcdef0123456789abcdef', 'sonnet', 'opus'),
                (22, 3, 'review', 10, 'work', 5, '0123456789abcdef0123456789abcdef', 'haiku', 'opus');
         UPDATE worker_processes SET model = 'reported', wait_reason = 'login', wait_account = 'work',
             wait_since = 5, wait_tried_at = 9, wait_route_id = 14 WHERE id = 3;",
    )
    .execute(&mut conn)
    .await
    .unwrap();
    conn.close().await.unwrap();

    let store = Store::open_project(&paths).await.unwrap();
    for (name, model) in [
        ("builder", Some("sonnet")),
        ("review-lead", None),
        ("reviewer-1", Some("haiku")),
    ] {
        assert_eq!(
            selection(&store, name).await,
            (Runtime::Claude, model.map(str::to_owned))
        );
    }
    let waiting = named("review", Some(KEY));
    let latest = Route {
        model: Some("haiku".into()),
        ..waiting.clone()
    };
    assert_eq!(
        routes::latest(store.read(), 3, "review").await.unwrap(),
        Some(latest.clone())
    );
    assert!(record(&store, 3, &omp("review")).await.is_err());
    store
        .write(async |tx| routes::plan(tx, 3, Runtime::Omp, Some(ASTRA)).await)
        .await
        .unwrap();
    // Even the same account label and opaque native key cannot bridge providers.
    let error = record(&store, 3, &omp("review")).await.unwrap_err();
    assert!(error.to_string().contains("session boundary"), "{error}");
    store
        .write(async |tx| {
            routes::change_session(tx, 3, "fresh", at(20)).await?;
            routes::record(tx, 3, &omp("fresh")).await
        })
        .await
        .unwrap();
    assert_eq!(
        routes::waiting(store.read(), 3).await.unwrap(),
        Some(waiting)
    );
    let history = routes::all(store.read()).await.unwrap();
    assert_eq!(history["review"], latest);
    assert_eq!(history["fresh"], omp("fresh"));
}

#[tokio::test]
async fn assignment_pin_survives_restart_before_launch_and_native_session_rollover() {
    let (dir, store) = seeded().await;
    store
        .write(async |tx| routes::plan(tx, 3, Runtime::Omp, Some(ASTRA)).await)
        .await
        .unwrap();
    store.close().await.unwrap();
    let paths = ProjectPaths::new(dir.path().join("project"));
    let store = Store::open_project(&paths).await.unwrap();
    let pin = (Runtime::Omp, Some(ASTRA.into()));
    let reviewer = AgentName::parse("reviewer-1").unwrap();
    assert_eq!(selection(&store, reviewer.as_str()).await, pin);
    assert!(routes::is_omp(store.read(), &reviewer).await.unwrap());
    assert!(record(&store, 3, &launch("review")).await.is_err());
    let original = omp("review");
    record(&store, 3, &original).await.unwrap();
    store
        .write(async |tx| {
            agents::record_turn_wait(tx, 3, "login", &TurnWait::Login, &original.account, at(11))
                .await?;
            agents::restart_worker_process(tx, 3, at(12)).await
        })
        .await
        .unwrap();
    let mut replacement = Route {
        started_at: at(12),
        native_key: Some("aa112233445566778899001122334455".into()),
        ..omp("review")
    };
    let error = record(&store, 3, &replacement).await.unwrap_err();
    assert!(error.to_string().contains("session boundary"), "{error}");
    replacement.session_id = "fresh".into();
    store
        .write(async |tx| {
            routes::change_session(tx, 3, "fresh", at(13)).await?;
            routes::record(tx, 3, &replacement).await
        })
        .await
        .unwrap();
    assert_eq!(selection(&store, reviewer.as_str()).await, pin);
    assert_eq!(
        routes::waiting(store.read(), 3).await.unwrap(),
        Some(original)
    );
    assert_eq!(
        routes::latest(store.read(), 3, "fresh").await.unwrap(),
        Some(replacement)
    );

    store
        .write(async |tx| routes::plan(tx, 3, Runtime::Claude, None).await)
        .await
        .unwrap();
    assert!(routes::is_omp(store.read(), &reviewer).await.unwrap());
    store
        .write(async |tx| routes::change_session(tx, 3, "back", at(14)).await)
        .await
        .unwrap();
    assert!(!routes::is_omp(store.read(), &reviewer).await.unwrap());
}

#[tokio::test]
async fn only_an_explicit_native_astra_reviewer_or_task_worker_can_launch_omp() {
    let (_dir, store) = seeded().await;
    // Every role runs on omp, the supervised main too.
    store
        .write(async |tx| {
            sqlx::raw_sql(
                "INSERT INTO agents (id, name, created_at) VALUES (5, 'main', 0);
                 INSERT INTO worker_processes (id, agent_id, role, area_id, session_id, state, started_by, started_at)
                 VALUES (5, 5, 'main', NULL, 's5', 'starting', 'main', 10);",
            )
            .execute(tx.conn())
            .await?;
            Ok::<_, StoreError>(())
        })
        .await
        .unwrap();
    store
        .write(async |tx| routes::plan(tx, 5, Runtime::Omp, Some(ASTRA)).await)
        .await
        .unwrap();
    for (worker, runtime, model) in [
        (3, Runtime::Claude, Some(ASTRA)),
        (3, Runtime::Omp, None),
        (3, Runtime::Omp, Some("sonnet")),
    ] {
        assert!(
            store
                .write(async |tx| routes::plan(tx, worker, runtime, model).await)
                .await
                .is_err()
        );
    }
    assert_eq!(
        selection(&store, "reviewer-1").await,
        (Runtime::Claude, None)
    );
    assert!(record(&store, 3, &omp("review")).await.is_err());
    store
        .write(async |tx| routes::plan(tx, 3, Runtime::Omp, Some(ASTRA)).await)
        .await
        .unwrap();
    for route in [
        Route {
            native: false,
            native_key: None,
            ..omp("review")
        },
        Route {
            model: None,
            ..omp("review")
        },
        Route {
            model: Some("sonnet".into()),
            ..omp("review")
        },
    ] {
        assert!(record(&store, 3, &route).await.is_err());
    }
    assert!(routes::all(store.read()).await.unwrap().is_empty());
}

#[tokio::test]
async fn omps_own_login_keeps_its_session_key_and_claude_codes_own_login_has_none() {
    let (_dir, store) = seeded().await;
    let own = Route {
        account: AccountName::default_account(),
        account_added_at: None,
        ..omp("review")
    };
    store
        .write(async |tx| {
            routes::plan(tx, 3, Runtime::Omp, Some(ASTRA)).await?;
            routes::record(tx, 3, &own).await
        })
        .await
        .unwrap();
    assert_eq!(
        routes::latest(store.read(), 3, "review").await.unwrap(),
        Some(own)
    );
    let keyed = Route {
        native: true,
        native_key: Some(KEY.into()),
        ..launch("s1")
    };
    let error = record(&store, 1, &keyed).await.unwrap_err();
    assert!(error.to_string().contains("CHECK"), "{error}");
}

#[tokio::test]
async fn an_omp_reviewer_takes_a_model_of_any_provider_but_the_schema_still_needs_one() {
    let (_dir, store) = seeded().await;
    const OTHER: &str = "anthropic/claude-sonnet-5-5";
    for model in ["claude-sonnet-5-5", "sonnet", "Anthropic/claude-sonnet-5-5"] {
        assert!(
            store
                .write(async |tx| routes::plan(tx, 3, Runtime::Omp, Some(model)).await)
                .await
                .is_err(),
            "{model}"
        );
    }
    store
        .write(async |tx| routes::plan(tx, 3, Runtime::Omp, Some(OTHER)).await)
        .await
        .unwrap();
    assert_eq!(
        selection(&store, "reviewer-1").await,
        (Runtime::Omp, Some(OTHER.to_owned()))
    );
    let route = Route {
        model: Some(OTHER.into()),
        ..omp("review")
    };
    record(&store, 3, &route).await.unwrap();
    assert_eq!(
        routes::latest(store.read(), 3, "review").await.unwrap(),
        Some(route)
    );

    // A Claude Code worker keeps a custom gateway alias that a legacy role or a task names.
    let alias = Route {
        model: Some("corp-gateway-sonnet".into()),
        ..launch("s1")
    };
    store
        .write(async |tx| {
            routes::plan(tx, 1, Runtime::Claude, Some("corp-gateway-sonnet")).await?;
            routes::record(tx, 1, &alias).await
        })
        .await
        .unwrap();
    assert!(
        store
            .write(async |tx| routes::plan(tx, 1, Runtime::Claude, Some(OTHER)).await)
            .await
            .is_err()
    );

    // The schema keeps the runtime's own invariants even for a writer that skips the Rust check.
    store
        .write(async |tx| {
            sqlx::raw_sql(
                "INSERT INTO agents (id, name, created_at) VALUES (5, 'main', 0);
                 INSERT INTO worker_processes (id, agent_id, role, area_id, session_id, state, started_by, started_at)
                 VALUES (5, 5, 'main', NULL, 's5', 'starting', 'main', 10);",
            )
            .execute(tx.conn())
            .await?;
            Ok::<_, StoreError>(())
        })
        .await
        .unwrap();
    for statement in [
        "UPDATE worker_processes SET planned_model = NULL WHERE id = 3",
        "UPDATE worker_processes SET planned_runtime = 'omp' WHERE id = 5",
    ] {
        let error = store
            .write(async |tx| {
                sqlx::raw_sql(statement).execute(tx.conn()).await?;
                Ok::<_, StoreError>(())
            })
            .await
            .unwrap_err();
        assert!(error.to_string().contains("CHECK"), "{statement}: {error}");
    }
    // A task worker, an area lead, the review lead and the supervised main run on omp as a reviewer does.
    store
        .write(async |tx| {
            sqlx::raw_sql(
                "UPDATE worker_processes SET planned_runtime = 'omp', planned_model = 'x' WHERE id IN (1, 2, 5);
                 INSERT INTO agents (id, name, created_at) VALUES (4, 'web-lead', 0);
                 INSERT INTO worker_processes (id, agent_id, role, area_id, session_id, state, started_by, started_at, planned_runtime, planned_model)
                 VALUES (4, 4, 'area_lead', 11, 's4', 'starting', 'main', 10, 'omp', 'x');",
            )
            .execute(tx.conn())
            .await?;
            Ok::<_, StoreError>(())
        })
        .await
        .unwrap();
}

#[tokio::test]
async fn grouped_waits_use_the_refused_route_but_only_the_current_launch_for_network() {
    let (_dir, store) = seeded().await;
    let original = omp("review");
    let network = launch("s1");
    store
        .write(async |tx| {
            routes::plan(tx, 3, Runtime::Omp, Some(ASTRA)).await?;
            routes::record(tx, 3, &original).await?;
            agents::record_turn_wait(tx, 3, "login", &TurnWait::Login, &original.account, at(11))
                .await?;
            agents::restart_worker_process(tx, 3, at(12)).await?;
            routes::change_session(tx, 3, "replacement", at(12)).await?;
            routes::plan(tx, 3, Runtime::Claude, None).await?;
            let mut next = launch("replacement");
            next.started_at = at(12);
            routes::record(tx, 3, &next).await?;
            routes::record(tx, 1, &network).await?;
            agents::record_turn_wait(
                tx,
                1,
                "offline",
                &TurnWait::Network,
                &network.account,
                at(14),
            )
            .await?;
            routes::record(tx, 2, &launch("s2")).await
        })
        .await
        .unwrap();
    let mut conn = store.read().acquire().await.unwrap();
    let rows = agents::list_worker_processes(&mut conn).await.unwrap();
    let routes = routes::waiting_for_workers(&mut *conn, &rows)
        .await
        .unwrap();
    assert_eq!(routes.len(), 2);
    assert_eq!(routes[&3], original);
    assert_eq!(routes[&1], network);
}

#[tokio::test]
async fn a_stop_stays_on_the_launch_that_met_it_after_a_later_switch() {
    use fold_core::recovery::TurnStop;
    let (_dir, store) = seeded().await;
    let first = launch("s1");
    let switched = Route {
        started_at: at(30),
        ..named("s1", None)
    };
    let stopped = |now: i64| {
        let store = store.clone();
        async move {
            store
                .write(async |tx| {
                    agents::record_turn_error(
                        tx,
                        1,
                        "You've hit your monthly spend limit",
                        true,
                        Some(TurnStop::CostCap),
                        at(now),
                    )
                    .await
                })
                .await
                .unwrap();
        }
    };
    let route = || async {
        let mut conn = store.read().acquire().await.unwrap();
        let rows = agents::list_worker_processes(&mut conn).await.unwrap();
        routes::waiting_for_workers(&mut *conn, &rows)
            .await
            .unwrap()
            .remove(&1)
    };
    record(&store, 1, &first).await.unwrap();
    stopped(20).await;
    // The switch starts the process again on the other account.
    store
        .write(async |tx| {
            agents::restart_worker_process(tx, 1, at(30)).await?;
            routes::record(tx, 1, &switched).await
        })
        .await
        .unwrap();
    assert_eq!(
        route().await,
        Some(first),
        "the switch's launch came after the stop"
    );
    stopped(40).await;
    assert_eq!(route().await, Some(switched));
}

#[tokio::test]
async fn an_assignment_keeps_its_first_omp_destination_until_it_moves() {
    let (_dir, store) = seeded().await;
    let destination = || async { routes::destination(store.read(), 3).await.unwrap() };
    assert_eq!(destination().await, None);
    let pin = |api: &'static str, url: &'static str| {
        let store = store.clone();
        async move {
            store
                .write(async |tx| routes::pin_destination(tx, 3, api, url).await)
                .await
                .unwrap()
        }
    };
    // Only an omp assignment has a destination to keep.
    assert!(!pin("anthropic-messages", "https://api.anthropic.com").await);
    assert_eq!(destination().await, None);
    store
        .write(async |tx| routes::plan(tx, 3, Runtime::Omp, Some(ASTRA)).await)
        .await
        .unwrap();
    assert!(pin("openai-codex-responses", "https://chatgpt.com/backend-api").await);
    assert!(pin("openai-codex-responses", "https://chatgpt.com/backend-api").await);
    assert!(!pin("openai-codex-responses", "https://gateway.invalid").await);
    assert!(!pin("openai-responses", "https://chatgpt.com/backend-api").await);
    let kept = Some((
        "openai-codex-responses".to_owned(),
        "https://chatgpt.com/backend-api".to_owned(),
    ));
    assert_eq!(destination().await, kept);
    let unpaired = exec(
        &store,
        "UPDATE worker_processes SET planned_base_url = NULL WHERE id = 3",
    )
    .await;
    assert!(unpaired.is_err());
    // An explicit move to new settings starts over.
    store
        .write(async |tx| {
            routes::plan(tx, 3, Runtime::Omp, Some("anthropic/claude-opus-5-5")).await
        })
        .await
        .unwrap();
    assert_eq!(destination().await, None);
    assert!(pin("anthropic-messages", "https://api.anthropic.com").await);
    store
        .write(async |tx| routes::plan(tx, 3, Runtime::Claude, None).await)
        .await
        .unwrap();
    assert_eq!(destination().await, None);
}

#[tokio::test]
async fn only_the_session_an_omp_process_opened_counts_as_registered_through_a_move() {
    let (_dir, store) = seeded().await;
    let registered = || async {
        let mut conn = store.read().acquire().await.unwrap();
        agents::find_worker_process(&mut conn, &AgentName::parse("reviewer-1").unwrap())
            .await
            .unwrap()
            .unwrap()
            .omp_registered_session
    };
    let register = |session: &'static str| {
        let store = store.clone();
        async move {
            store
                .write(async |tx| routes::registered(tx, 3, session).await)
                .await
                .unwrap();
        }
    };
    // A Claude Code assignment and another session than the current one never count.
    register("review").await;
    assert_eq!(registered().await, None);
    store
        .write(async |tx| routes::plan(tx, 3, Runtime::Omp, Some(ASTRA)).await)
        .await
        .unwrap();
    register("other").await;
    assert_eq!(registered().await, None);
    register("review").await;
    assert_eq!(registered().await.as_deref(), Some("review"));
    // A move keeps the session, so it keeps the record; a new session leaves it stale.
    store
        .write(async |tx| {
            routes::plan(tx, 3, Runtime::Omp, Some("anthropic/claude-opus-5-5")).await
        })
        .await
        .unwrap();
    assert_eq!(registered().await.as_deref(), Some("review"));
    store
        .write(async |tx| routes::change_session(tx, 3, "fresh", at(20)).await)
        .await
        .unwrap();
    assert_eq!(registered().await.as_deref(), Some("review"));
    let mut conn = store.read().acquire().await.unwrap();
    let row = agents::find_worker_process(&mut conn, &AgentName::parse("reviewer-1").unwrap())
        .await
        .unwrap()
        .unwrap();
    assert_ne!(
        row.omp_registered_session.as_deref(),
        Some(row.session_id.as_str())
    );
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
    let mut conn = store.read().acquire().await.unwrap();
    let rows = agents::list_worker_processes(&mut conn).await.unwrap();
    assert!(
        routes::waiting_for_workers(&mut *conn, &rows)
            .await
            .unwrap()
            .is_empty()
    );
    drop(conn);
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

#[tokio::test]
async fn only_a_claude_code_launch_turns_the_advisor_off() {
    let (_dir, store) = seeded().await;
    let off = Route {
        advisor_disabled: true,
        ..launch("s1")
    };
    let omp_off = Route {
        advisor_disabled: true,
        ..omp("review")
    };
    assert!(matches!(
        record(&store, 3, &omp_off).await,
        Err(StoreError::Invalid(_))
    ));
    record(&store, 1, &off).await.unwrap();
    assert_eq!(
        routes::latest(store.read(), 1, "s1").await.unwrap(),
        Some(off)
    );
    // The database holds the rule too.
    assert!(
        exec(
            &store,
            "INSERT INTO worker_session_routes (worker_process_id, session_id, started_at, account, advisor, advisor_disabled)
             VALUES (2, 's2', 10, 'default', 'opus', 1)",
        )
        .await
        .is_err()
    );
    let effort = exec(
        &store,
        "INSERT INTO worker_session_routes (worker_process_id, session_id, started_at, account, effort)
         VALUES (2, 's2', 10, 'default', 'extreme')",
    )
    .await;
    assert!(effort.is_err(), "an effort is one of the runtimes' levels");
    exec(
        &store,
        "INSERT INTO worker_session_routes (worker_process_id, session_id, started_at, account, effort)
         VALUES (2, 's2', 10, 'default', 'medium')",
    )
    .await
    .unwrap();
}

#[tokio::test]
async fn a_launch_records_the_effort_it_passed_and_only_one_its_runtime_takes() {
    let (_dir, store) = seeded().await;
    let medium = Route {
        effort: Some(fold_core::effort::Effort::Medium),
        ..launch("s1")
    };
    record(&store, 1, &medium).await.unwrap();
    assert_eq!(
        routes::latest(store.read(), 1, "s1").await.unwrap(),
        Some(medium)
    );
    let minimal = Route {
        effort: Some(fold_core::effort::Effort::Minimal),
        ..launch("s2")
    };
    assert!(matches!(
        record(&store, 2, &minimal).await,
        Err(StoreError::Invalid("worker_session_routes.effort"))
    ));
    let omp_minimal = Route {
        effort: Some(fold_core::effort::Effort::Minimal),
        ..omp("review")
    };
    store
        .write(async |tx| routes::plan(tx, 3, Runtime::Omp, Some(ASTRA)).await)
        .await
        .unwrap();
    record(&store, 3, &omp_minimal).await.unwrap();
    assert_eq!(
        routes::latest(store.read(), 3, "review")
            .await
            .unwrap()
            .unwrap()
            .effort,
        Some(fold_core::effort::Effort::Minimal)
    );
}

/// Launches recorded before omp's own login, with every column of the table as it was then: a Claude Code launch, a named login with a key and a PID, and an omp launch; a turn and a wait name two of them.
const LAUNCHES: &str = "
UPDATE worker_processes SET pid = 42 WHERE id = 2;
UPDATE worker_processes SET planned_runtime = 'omp', planned_model = 'openai-codex/gpt-6.3-astra' WHERE id = 3;
INSERT INTO worker_session_routes
    (id, worker_process_id, session_id, started_at, pid, account, account_added_at, native_key, model, advisor, runtime)
VALUES (4, 1, 's1', 10, NULL, 'default', NULL, NULL, 'sonnet', 'opus', 'claude'),
       (9, 2, 's2', 10, 42, 'work', 5, '0123456789abcdef0123456789abcdef', NULL, NULL, 'claude'),
       (17, 3, 'review', 10, NULL, 'work', 5, '0123456789abcdef0123456789abcdef', 'openai-codex/gpt-6.3-astra', NULL, 'omp');
INSERT INTO worker_turns
    (worker_process_id, role, area_id, cost_micro_usd, input_tokens, output_tokens, cache_read_tokens, cache_write_tokens, failed, interrupted, created_at, launch_id)
VALUES (1, 'task_worker', 11, 30, 1, 2, 3, 4, 0, 0, 20, 4);
UPDATE worker_processes SET wait_reason = 'login', wait_account = 'work', wait_since = 4, wait_tried_at = 9, wait_route_id = 9 WHERE id = 2;
";

#[tokio::test]
async fn upgrade_to_omps_own_login_keeps_every_launch_with_its_id_and_its_references() {
    let upgraded = crate::common::upgraded(122, &format!("{ROWS}{LAUNCHES}")).await;
    let store = &upgraded.store;
    // The table was made again; its rows, ids, triggers and indexes are back, and nothing that refers to a row lost it.
    assert_eq!(
        upgraded.before.tables["worker_session_routes"].rows.len(),
        upgraded.after.rows("worker_session_routes")
    );
    for name in [
        "worker_session_routes_launch",
        "worker_session_routes_no_update",
        "worker_session_routes_no_delete",
    ] {
        assert!(upgraded.after.triggers.contains_key(name), "{name}");
    }
    for name in [
        "worker_session_routes_worker",
        "worker_session_routes_session",
    ] {
        assert!(upgraded.after.indexes.contains(name), "{name}");
    }
    assert_eq!(count(store, "SELECT launch_id FROM worker_turns").await, 4);
    assert_eq!(
        count(
            store,
            "SELECT wait_route_id FROM worker_processes WHERE id = 2"
        )
        .await,
        9
    );
    fold_store::testing::assert_append_only(store, "worker_session_routes").await;

    // The later columns read as a launch that set none of them.
    let all = routes::all(store.read()).await.unwrap();
    assert_eq!(all["s1"], launch("s1"));
    assert_eq!(
        all["s2"],
        Route {
            pid: Some(42),
            model: None,
            ..named("s2", Some(KEY))
        }
    );
    assert_eq!(all["review"], omp("review"));
    assert_eq!(
        routes::waiting(store.read(), 2).await.unwrap(),
        Some(all["s2"].clone())
    );

    // omp's own login launches on `default` with its key, which the old table refused.
    let own = Route {
        account: AccountName::default_account(),
        account_added_at: None,
        ..omp("fresh")
    };
    store
        .write(async |tx| {
            routes::change_session(tx, 3, "fresh", at(20)).await?;
            routes::record(tx, 3, &own).await
        })
        .await
        .unwrap();
    assert_eq!(routes::all(store.read()).await.unwrap()["fresh"], own);
}

#[tokio::test]
async fn an_omp_worker_from_before_registered_sessions_starts_fresh_until_it_registers() {
    let upgraded = crate::common::upgraded(123, &format!("{ROWS}{LAUNCHES}")).await;
    let store = &upgraded.store;
    let registered = async || {
        let mut conn = store.read().acquire().await.unwrap();
        agents::find_worker_process(&mut conn, &AgentName::parse("reviewer-1").unwrap())
            .await
            .unwrap()
            .unwrap()
            .omp_registered_session
    };
    assert_eq!(registered().await, None);
    store
        .write(async |tx| routes::registered(tx, 3, "review").await)
        .await
        .unwrap();
    assert_eq!(registered().await.as_deref(), Some("review"));
    assert!(
        exec(
            store,
            "UPDATE worker_processes SET omp_registered_session = '' WHERE id = 1"
        )
        .await
        .is_err()
    );
}

#[tokio::test]
async fn a_runtime_move_waits_for_its_session_and_keeps_the_runtime_it_left_until_settled() {
    use fold_store::agents::moves;
    let (_dir, store) = seeded().await;
    store
        .write(async |tx| moves::request(tx, 1, "s1", Runtime::Omp, Some(ASTRA), at(30)).await)
        .await
        .unwrap();
    let pending = moves::find(store.read(), 1).await.unwrap().unwrap();
    assert!(pending.is_pending() && pending.changes_runtime());
    assert_eq!(pending.session_id, "s1");
    assert_eq!(pending.from_runtime, Runtime::Claude);
    assert_eq!(pending.asked_turns, None);
    // The planned route moves only when fold applies the move.
    assert_eq!(selection(&store, "builder").await.0, Runtime::Claude);
    let asked = |session: &'static str, turns: u64| {
        let store = &store;
        async move {
            store
                .write(async |tx| moves::ask(tx, 1, session, turns).await)
                .await
                .unwrap()
        }
    };
    assert!(!asked("other", 2).await, "another session's ask");
    assert!(asked("s1", 2).await);
    assert!(!asked("s1", 3).await, "the first ask stays");
    assert_eq!(
        moves::find(store.read(), 1)
            .await
            .unwrap()
            .unwrap()
            .asked_turns,
        Some(2)
    );
    store
        .write(async |tx| moves::apply(tx, 1, Runtime::Omp, Some(ASTRA), at(40)).await)
        .await
        .unwrap();
    let applied = moves::find(store.read(), 1).await.unwrap().unwrap();
    assert_eq!(applied.applied_at, Some(at(40)));
    assert_eq!(applied.requested_at, at(30));
    assert_eq!(applied.from_runtime, Runtime::Claude);
    assert_eq!(
        selection(&store, "builder").await,
        (Runtime::Omp, Some(ASTRA.to_owned()))
    );
    // An applied move is no longer asked for.
    assert!(!asked("s1", 5).await);
    assert_eq!(moves::all(store.read()).await.unwrap().len(), 1);
    // A move fold applies without a request records the route it leaves as well.
    store
        .write(async |tx| moves::apply(tx, 3, Runtime::Claude, Some("opus"), at(50)).await)
        .await
        .unwrap();
    let direct = moves::find(store.read(), 3).await.unwrap().unwrap();
    assert!(!direct.changes_runtime());
    assert_eq!(direct.requested_at, at(50));
    store
        .write(async |tx| {
            moves::forget(tx, 1).await?;
            agents::record_previous_session(tx, 1, SessionEnd::RuntimeChanged, at(60)).await
        })
        .await
        .unwrap();
    assert_eq!(moves::find(store.read(), 1).await.unwrap(), None);
    let previous = agents::previous_sessions(store.read()).await.unwrap();
    assert_eq!(
        previous[&AgentName::parse("builder").unwrap()][0].reason,
        SessionEnd::RuntimeChanged
    );
}
