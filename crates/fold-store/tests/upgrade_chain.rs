#![cfg(test)]

use fold_core::container::completes_by_children;
use fold_core::object::{ObjectKind, hash_object};
use fold_core::status::calculate;
use fold_core::{
    CheckRunId, MessageId, ProjectPaths, ProposalId, RevisionId, TaskId, TaskStatus, Timestamp,
    WorkspaceId,
};
use fold_store::agents;
use fold_store::messages;
use fold_store::projects;
use fold_store::reviews::{self, checks};
use fold_store::tasks::{self, plans};
use fold_store::testing::assert_append_only;
use fold_store::testing::image::{Image, image};
use fold_store::testing::upgrade::{self, Migrations, PROJECT_CHANGES, REGISTRY_CHANGES};
use fold_store::{Store, workspaces};
use sqlx::Connection;
use tempfile::TempDir;

/// The record families that a v0.12.0 project holds and an upgrade must keep; the fixture fills each.
const FAMILIES: &[&str] = &[
    "tasks",
    "dependencies",
    "checklist_items",
    "task_labels",
    "claims",
    "workspaces",
    "checkpoints",
    "revisions",
    "changesets",
    "proposals",
    "proposal_versions",
    "reviews",
    "review_comments",
    "check_runs",
    "check_results",
    "integrations",
    "integration_requests",
    "completions",
    "task_reopens",
    "task_reports",
    "flow_tests",
    "messages",
    "message_recipients",
    "message_questions",
    "message_answers",
    "message_ask_notices",
    "worker_processes",
    "worker_turns",
    "worker_previous_sessions",
    "task_plans",
    "task_plan_tasks",
    "task_plan_draft_tasks",
    "requests",
    "events",
    "counters",
];

/// [`migrations_digest`] of the project migrations fold v0.12.0 shipped, 0001 to 0110.
const V0_12_PROJECT_MIGRATIONS: &str =
    "c26fd43d4327e95532cf4cfcc54ead8bb20bf7e55d6776d0b5f019bc653a9910";

/// [`migrations_digest`] of the registry migrations fold v0.12.0 shipped, 0001 to 0007.
const V0_12_REGISTRY_MIGRATIONS: &str =
    "82fcf19dd7c215c8a3607f2843bc22ac60c8650dacbb68c23f6ff6655c63f8e2";

/// Each task's column and blocked flag as v0.12.0 calculated them.
const BOARD: &[(u32, TaskStatus, bool)] = &[
    (1, TaskStatus::Done, false),
    (2, TaskStatus::InProgress, false),
    (3, TaskStatus::Review, false),
    (4, TaskStatus::InProgress, false),
    (5, TaskStatus::Backlog, false),
    (6, TaskStatus::Todo, false),
    (7, TaskStatus::InProgress, false),
    (8, TaskStatus::Done, false),
    (9, TaskStatus::Done, false),
    (10, TaskStatus::Backlog, false),
    (11, TaskStatus::Done, false),
    (12, TaskStatus::Todo, false),
    (13, TaskStatus::Todo, false),
    (14, TaskStatus::Todo, false),
    (15, TaskStatus::InProgress, true),
    (16, TaskStatus::Todo, false),
    (17, TaskStatus::Done, false),
];

async fn image_of(store: &Store) -> Image {
    let mut conn = store.read().acquire().await.unwrap();
    image(&mut conn).await
}

async fn assert_sound(store: &Store) {
    let mut conn = store.read().acquire().await.unwrap();
    let (broken, integrity) = upgrade::soundness(&mut conn).await;
    assert!(broken.is_empty(), "foreign keys: {broken:?}");
    assert_eq!(integrity, "ok");
}

fn applied(image: &Image) -> Vec<i64> {
    let mut versions: Vec<i64> = image.tables["_sqlx_migrations"]
        .rows
        .iter()
        .map(|row| row[0].parse().unwrap())
        .collect();
    versions.sort_unstable();
    versions
}

/// The BLAKE3 digest of each applied migration's version and checksum, one line each in version order.
fn migrations_digest(image: &Image) -> String {
    let table = &image.tables["_sqlx_migrations"];
    let at = |name: &str| {
        table
            .columns
            .iter()
            .position(|found| found == name)
            .unwrap()
    };
    let (version, checksum) = (at("version"), at("checksum"));
    let mut rows: Vec<(i64, &str)> = table
        .rows
        .iter()
        .map(|row| (row[version].parse().unwrap(), row[checksum].as_str()))
        .collect();
    rows.sort_unstable();
    let text: String = rows
        .iter()
        .map(|(version, checksum)| format!("{version} {checksum}\n"))
        .collect();
    hash_object(ObjectKind::Blob, text.as_bytes()).to_string()
}

fn task(n: u32) -> TaskId {
    TaskId::from_number(n).unwrap()
}

#[tokio::test]
async fn a_v0_12_project_upgrades_to_this_schema_and_a_second_open_changes_nothing() {
    let dir = TempDir::new().unwrap();
    let paths = ProjectPaths::new(dir.path().join("project"));
    let mut conn = upgrade::v0_12_project(&paths.db()).await;
    let seeded = image(&mut conn).await;
    conn.close().await.unwrap();
    for family in FAMILIES {
        assert!(seeded.rows(family) > 0, "the fixture holds no {family}");
    }
    assert_eq!(
        applied(&seeded).last(),
        Some(&(upgrade::V0_12_PROJECT_NEXT - 1))
    );
    // The fixture's schema comes from this build's migrations 0001 to 0110, so they must be the files v0.12.0 shipped: a changed one would make the fixture follow it while a real v0.12.0 database fails its checksum.
    assert_eq!(migrations_digest(&seeded), V0_12_PROJECT_MIGRATIONS);

    let store = Store::open_project(&paths).await.unwrap();
    let first = image_of(&store).await;
    seeded.assert_kept_in(&first, PROJECT_CHANGES);
    assert_eq!(applied(&first), Migrations::Project.versions());
    assert_sound(&store).await;
    store.close().await.unwrap();

    let store = Store::open_project(&paths).await.unwrap();
    let second = image_of(&store).await;
    first.assert_kept_in(&second, &[]);
    second.assert_kept_in(&first, &[]);
    assert_eq!(first, second);

    // Every append-only table of the old schema still refuses a change to a row it held.
    let append_only = seeded.append_only_tables();
    for table in [
        "completions",
        "task_reopens",
        "worker_turns",
        "reviews",
        "messages",
        "events",
    ] {
        assert!(append_only.iter().any(|found| found == table), "{table}");
    }
    for table in &append_only {
        assert_append_only(&store, table).await;
    }
    store.close().await.unwrap();
}

#[tokio::test]
async fn an_upgraded_v0_12_project_reads_the_same_board_history_and_costs() {
    let dir = TempDir::new().unwrap();
    let paths = ProjectPaths::new(dir.path().join("project"));
    upgrade::v0_12_project(&paths.db())
        .await
        .close()
        .await
        .unwrap();
    let store = Store::open_project(&paths).await.unwrap();

    let listed = tasks::list(store.read(), true).await.unwrap();
    let board: Vec<(u32, TaskStatus, bool)> = listed
        .iter()
        .map(|row| (row.id.number(), row.status, row.blocked))
        .collect();
    assert_eq!(board, BOARD);
    assert!(listed[11].archived_at.is_some());
    assert!(listed[12].human_review.is_some() && listed[12].hold.is_some());
    let snapshot = tasks::board_snapshot(store.read()).await.unwrap();
    assert_eq!(snapshot.tasks.len(), BOARD.len() - 1);

    // The stored columns are the ones this build calculates from the same facts, so no recompute moves a card.
    let mut conn = store.read().acquire().await.unwrap();
    let open: Vec<TaskId> = BOARD
        .iter()
        .filter(|(number, ..)| *number != 12)
        .map(|(number, ..)| task(*number))
        .collect();
    for loaded in tasks::load_facts(&mut conn, &open).await.unwrap() {
        let calculated = calculate(&loaded.facts);
        assert_eq!(
            (calculated.status, calculated.blocked()),
            (loaded.status, loaded.blocked),
            "{}",
            loaded.task
        );
        assert!(
            !completes_by_children(&loaded.container) || loaded.facts.completed,
            "{} would complete again",
            loaded.task
        );
    }

    // The answered ask keeps its answers, and only the unanswered one waits for a person.
    let thread = messages::thread(&mut conn, MessageId::from_number(3).unwrap())
        .await
        .unwrap();
    assert_eq!(thread.len(), 2);
    assert_eq!(thread[1].body, "argon2, and keep the salt.");
    let waiting: Vec<i64> =
        sqlx::query_scalar("SELECT number FROM open_human_questions ORDER BY number")
            .fetch_all(&mut *conn)
            .await
            .unwrap();
    assert_eq!(waiting, [5]);
    let answers: i64 = sqlx::query_scalar("SELECT count(*) FROM message_answers")
        .fetch_one(&mut *conn)
        .await
        .unwrap();
    assert_eq!(answers, 2);

    // Claims, verdicts and completions read as they were.
    let held: Vec<(String, Option<i64>, Option<i64>)> = sqlx::query_as(
        "SELECT c.kind, t.number, p.number FROM claims c
         LEFT JOIN tasks t ON t.id = c.task_id LEFT JOIN proposals p ON p.id = c.proposal_id
         WHERE c.released_at IS NULL ORDER BY c.id",
    )
    .fetch_all(&mut *conn)
    .await
    .unwrap();
    let implementation = |n: i64| ("implementation".to_owned(), Some(n), None);
    assert_eq!(
        held,
        [
            implementation(2),
            implementation(3),
            implementation(4),
            implementation(7),
            implementation(15),
            ("review".to_owned(), None, Some(2)),
        ]
    );
    let verdicts: Vec<(i64, Option<String>)> = sqlx::query_as(
        "SELECT p.number, v.verdict FROM proposal_verdicts v JOIN proposals p ON p.id = v.proposal_id ORDER BY p.number",
    )
    .fetch_all(&mut *conn)
    .await
    .unwrap();
    assert_eq!(
        verdicts,
        [
            (1, Some("approve".to_owned())),
            (2, None),
            (3, Some("request_changes".to_owned())),
            (4, Some("approve".to_owned())),
            (5, Some("approve".to_owned())),
            (6, None),
        ]
    );

    // The code history reads back: revisions, changesets, checkpoints, check runs and the stored conflict.
    let revisions = workspaces::list_recent(store.read(), 10, None)
        .await
        .unwrap();
    let numbers: Vec<u32> = revisions.iter().map(|row| row.number.number()).collect();
    assert_eq!(numbers, [5, 4, 3, 2, 1]);
    let workspace = |n: u32| WorkspaceId::from_number(n).unwrap();
    let changesets = workspaces::list_changesets(&mut *conn, workspace(1))
        .await
        .unwrap();
    assert_eq!(changesets.len(), 2);
    assert_eq!(changesets[1].stats.files_modified, 1);
    let checkpoints = workspaces::list_checkpoints(&mut *conn, workspace(2), true)
        .await
        .unwrap();
    assert_eq!(checkpoints.len(), 2);
    for (run, state) in [(1, "passed"), (3, "failed"), (4, "running"), (5, "stopped")] {
        let row = checks::get_run(&mut *conn, CheckRunId::from_number(run).unwrap())
            .await
            .unwrap()
            .unwrap();
        assert_eq!(row.state.as_str(), state, "cr-{run}");
    }
    let conflict = reviews::conflict_report(&mut *conn, ProposalId::from_number(3).unwrap(), 1)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(conflict.files[0].path, "server/login.rs");
    assert_eq!(conflict.main_revision, RevisionId::from_number(4).unwrap());

    // Requests, the failed flow test, the resolved report and the event history read as they were.
    let requests = tasks::requests::list(&mut conn, &tasks::requests::RequestFilter::default())
        .await
        .unwrap();
    assert_eq!(requests.len(), 2);
    let tests = tasks::flow_tests::list(&mut conn, task(16), None)
        .await
        .unwrap();
    assert_eq!(
        tests.iter().map(|row| row.passed).collect::<Vec<_>>(),
        [false]
    );
    let reports = tasks::reports::for_task(&mut *conn, task(17), 10)
        .await
        .unwrap();
    assert_eq!(reports.len(), 1);
    drop(conn);
    let events = fold_store::events::after(store.read(), 0, 100)
        .await
        .unwrap();
    assert_eq!(events.len(), 9);

    // Every turn's cost still counts, once; the interrupted turn keeps its cost but is no turn of its own.
    let groups = agents::cost_groups(store.read(), None, None, None)
        .await
        .unwrap();
    let cost: u64 = groups.iter().map(|group| group.cost_micro_usd).sum();
    let turns: u64 = groups.iter().map(|group| group.turns).sum();
    assert_eq!((cost, turns), (2_740_000, 7));

    // The published plan keeps the user's approval; the draft keeps waiting for one.
    let listed = plans::list_plans(store.read()).await.unwrap();
    let login = listed.iter().find(|plan| plan.name == "login").unwrap();
    assert_eq!(
        login.approval.as_ref().map(|(words, _)| words.as_str()),
        Some("The user said: yes, publish it.")
    );
    assert_eq!(login.state, plans::PlanState::Published);
    let docs = listed.iter().find(|plan| plan.name == "docs").unwrap();
    assert_eq!(
        (docs.state, docs.approval.is_none()),
        (plans::PlanState::Drafting, true)
    );
    store.close().await.unwrap();
}

#[tokio::test]
async fn a_v0_12_registry_upgrades_to_this_schema_and_a_second_open_changes_nothing() {
    let dir = TempDir::new().unwrap();
    let path = dir.path().join("fold").join("registry.db");
    let mut conn = upgrade::v0_12_registry(&path).await;
    let seeded = image(&mut conn).await;
    conn.close().await.unwrap();
    for table in [
        "projects",
        "humans",
        "web_tokens",
        "sign_in_links",
        "web_sessions",
    ] {
        assert!(seeded.rows(table) > 0, "the fixture holds no {table}");
    }
    assert_eq!(migrations_digest(&seeded), V0_12_REGISTRY_MIGRATIONS);

    let store = Store::open_registry(&path).await.unwrap();
    let first = image_of(&store).await;
    seeded.assert_kept_in(&first, REGISTRY_CHANGES);
    assert_eq!(applied(&first), Migrations::Registry.versions());
    assert_sound(&store).await;
    let registrations = projects::list_registrations(store.read()).await.unwrap();
    let removed: Vec<(&str, bool)> = registrations
        .iter()
        .map(|found| (found.row.slug.as_str(), found.removed_at.is_some()))
        .collect();
    assert_eq!(removed, [("old-site", true), ("shop", false)]);
    assert_eq!(
        registrations[1].last_used_at,
        Timestamp::from_millis(1_765_800_000_000 + 300 * 60_000).unwrap()
    );
    store.close().await.unwrap();

    let store = Store::open_registry(&path).await.unwrap();
    assert_eq!(image_of(&store).await, first);
    store.close().await.unwrap();
}

/// The comparison is not vacuous on the fixture: a migration that drops a row, rewrites a value or renames a column of what v0.12.0 wrote is named, even with every allowed change.
#[tokio::test]
async fn an_upgrade_that_loses_or_rewrites_a_v0_12_row_is_named() {
    let dir = TempDir::new().unwrap();
    let paths = ProjectPaths::new(dir.path().join("project"));
    let mut conn = upgrade::v0_12_project(&paths.db()).await;
    let seeded = image(&mut conn).await;
    conn.close().await.unwrap();
    Store::open_project(&paths)
        .await
        .unwrap()
        .close()
        .await
        .unwrap();

    let mut conn = sqlx::SqliteConnection::connect(&format!("sqlite:{}", paths.db().display()))
        .await
        .unwrap();
    sqlx::raw_sql(
        "DELETE FROM task_labels WHERE task_id = 15;
         UPDATE requests SET body = 'rewritten' WHERE number = 1;
         ALTER TABLE areas RENAME COLUMN instructions TO notes;",
    )
    .execute(&mut conn)
    .await
    .unwrap();
    let faulty = image(&mut conn).await;
    conn.close().await.unwrap();
    let problems = seeded.lost_in(&faulty, PROJECT_CHANGES);
    assert_eq!(problems.len(), 3, "{problems:#?}");
    assert!(problems[0].starts_with("column areas.instructions is gone"));
    assert!(problems[1].starts_with("requests: 1 of 2 rows are lost or changed"));
    assert!(problems[2].starts_with("task_labels: 1 of 6 rows are lost or changed"));
}
