#![cfg(test)]

use std::collections::BTreeMap;
use std::sync::Arc;
use std::time::Duration;

use fold_core::{ManualClock, ProjectPaths, Timestamp};
use fold_daemon::jobs;
use fold_daemon::projects::ProjectHandle;
use fold_daemon::services::reviews::checks::recover_check_runs;
use fold_store::projects::ProjectRow;
use fold_store::testing::image::{Allowed, Image, image};
use fold_store::testing::upgrade::{self, PROJECT_CHANGES};
use sqlx::Connection;
use tempfile::TempDir;

const WAIT: Duration = Duration::from_secs(10);

/// What the first start after the stop changes in the rows the stopped daemon left: the check run it cut short ends, which tells the run's worker in a message and renews that worker's claims, and the sessions it left open end.
const START: &[Allowed] = &[
    Allowed::Column {
        table: "check_runs",
        column: "state",
        reason: "the start ends a run the stop cut short",
    },
    Allowed::Column {
        table: "check_runs",
        column: "reason",
        reason: "the start ends a run the stop cut short",
    },
    Allowed::Column {
        table: "check_runs",
        column: "finished_at",
        reason: "the start ends a run the stop cut short",
    },
    Allowed::Column {
        table: "claims",
        column: "renewed_at",
        reason: "ending the run renews the claims of its worker",
    },
    Allowed::Column {
        table: "claims",
        column: "stale_at",
        reason: "ending the run renews the claims of its worker",
    },
    Allowed::Column {
        table: "counters",
        column: "next",
        reason: "the message to the run's worker takes a number",
    },
    Allowed::Column {
        table: "sessions",
        column: "ended_at",
        reason: "the start ends every session the stopped daemon left open",
    },
];

/// Opens the project at `paths` as the daemon does, with the steps of its start that change the database: the workspaces are reconciled with their folders, the check runs a stop cut short end, and the sessions it left open end. The workers are not resumed, so no Claude Code process starts. Returns the image of the database after the background tasks stop.
async fn open_as_the_daemon(paths: &ProjectPaths) -> Image {
    let row = ProjectRow {
        slug: "shop".to_owned(),
        name: "shop".to_owned(),
        root: paths.root().to_string_lossy().into_owned(),
    };
    let clock = Arc::new(ManualClock::new());
    clock.set(Timestamp::from_millis(1_765_900_000_000).unwrap());
    let handle = ProjectHandle::open(&row, clock).await.unwrap();
    jobs::reconcile_workspaces(&handle).await;
    recover_check_runs(&handle.store, &handle.bus, &*handle.clock)
        .await
        .unwrap();
    handle.agents().close_orphan_sessions().await.unwrap();
    handle.bus.close();
    handle.stop_tasks(WAIT).await;
    let mut conn = handle.store.read().acquire().await.unwrap();
    let opened = image(&mut conn).await;
    drop(conn);
    handle.store.close().await.unwrap();
    opened
}

/// The rows of `table` in `after` whose values in the columns of `before` are not a row of `before`, by column name.
fn changed_rows(before: &Image, after: &Image, table: &str) -> Vec<BTreeMap<String, String>> {
    let (old, new) = (&before.tables[table], &after.tables[table]);
    let named = |columns: &[String], row: &[String]| -> BTreeMap<String, String> {
        columns.iter().cloned().zip(row.iter().cloned()).collect()
    };
    let kept: Vec<BTreeMap<String, String>> = old
        .rows
        .iter()
        .map(|row| named(&old.columns, row))
        .collect();
    new.rows
        .iter()
        .map(|row| named(&new.columns, row))
        .filter(|row| {
            !kept.iter().any(|kept| {
                kept.iter()
                    .all(|(column, value)| row.get(column) == Some(value))
            })
        })
        .collect()
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn the_daemon_opens_a_v0_12_project_twice_and_the_second_open_adds_nothing() {
    let dir = TempDir::new().unwrap();
    let paths = ProjectPaths::new(dir.path().join("shop"));
    let mut conn = upgrade::v0_12_project(&paths.db()).await;
    let seeded = image(&mut conn).await;
    conn.close().await.unwrap();
    for folder in ["t-2", "t-3", "t-4", "t-15", "main", "review-p-2"] {
        std::fs::create_dir_all(paths.ws_dir().join(folder)).unwrap();
    }

    let first = open_as_the_daemon(&paths).await;
    seeded.assert_kept_in(&first, &[PROJECT_CHANGES, START].concat());
    // The start changed only the run it cut short, the claims of that run's worker and the sessions it left open; every other row of those tables is as it was.
    let changed = |table: &str| changed_rows(&seeded, &first, table);
    let ended: Vec<Vec<String>> = changed("check_runs")
        .iter()
        .map(|row| {
            ["number", "state", "reason"]
                .map(|column| row[column].clone())
                .to_vec()
        })
        .collect();
    assert_eq!(ended, [["4", "'stopped'", "'daemon_stopped'"]]);
    let renewed: Vec<String> = changed("claims")
        .into_iter()
        .map(|row| row["worker_id"].clone())
        .collect();
    assert!(
        !renewed.is_empty() && renewed.iter().all(|worker| *worker == "6"),
        "{renewed:?}"
    );
    let sessions = &first.tables["sessions"];
    let ended_at = sessions
        .columns
        .iter()
        .position(|found| found == "ended_at")
        .unwrap();
    assert!(!sessions.rows.is_empty());
    assert!(sessions.rows.iter().all(|row| row[ended_at] != "NULL"));
    let second = open_as_the_daemon(&paths).await;
    first.assert_kept_in(&second, &[]);
    second.assert_kept_in(&first, &[]);
    assert_eq!(second, first);
}
