use std::borrow::Cow;
use std::collections::BTreeMap;

use fold_core::container::{
    FlowTestState, StaleFlowOrigin, awaits_flow_test, completes_by_children, flow_test_state,
    stale_flow_origin,
};
use fold_core::object::ObjectHash;
use fold_core::{
    AgentName, HumanName, ProjectPaths, RevisionId, TaskDescription, TaskId, TaskKind, TaskStatus,
    TaskTitle, Timestamp,
};
use fold_store::agents;
use fold_store::tasks::completions::{self, CompletionKind};
use fold_store::tasks::flow_tests::{self, FlowTestRow, Recorder};
use fold_store::tasks::{self, LoadedFacts, NewTask};
use fold_store::testing::{TestProject, assert_append_only, execute};
use fold_store::{Store, StoreError};
use sqlx::Connection;
use sqlx::migrate::Migrator;
use sqlx::sqlite::{SqliteConnectOptions, SqliteConnection};

use crate::common::exec;

const COPY: &str = "abcdefghijklmnopqrstuvwxyz0123456789ABCDEFG";
const HUMAN: &str = "abcdefghijklmnopqrstuvwxyz0123456789ABCDEFH";
const OTHER: &str = "abcdefghijklmnopqrstuvwxyz0123456789ABCDEFI";

#[cfg(test)]
fn id(number: u32) -> TaskId {
    TaskId::from_number(number).unwrap()
}

#[cfg(test)]
fn at(millis: i64) -> Timestamp {
    Timestamp::from_millis(millis).unwrap()
}

#[cfg(test)]
fn ana() -> HumanName {
    HumanName::parse("ana").unwrap()
}

/// A project with the feature parent T-1, whose checklist links T-2 and T-3, the plain task T-4 and the agent `main`, whose row id it returns.
#[cfg(test)]
async fn setup() -> (TestProject, i64) {
    let project = TestProject::plain().await;
    let now = project.now();
    let title = TaskTitle::parse("task").unwrap();
    let description = TaskDescription::new("body");
    let agent = project
        .store()
        .write(async |tx| {
            for number in 1..=4 {
                tasks::insert(
                    tx,
                    &NewTask {
                        number: id(number),
                        title: &title,
                        description: &description,
                        created_by: "human:ana",
                        kind: TaskKind::Proposal,
                        now,
                    },
                )
                .await?;
            }
            tasks::set_feature(tx, id(1), true, now).await?;
            agents::insert_agent(tx, &AgentName::parse("main").unwrap(), now).await
        })
        .await
        .unwrap();
    for sql in [
        "INSERT INTO revisions (id, number, hash, tree_hash, created_at) VALUES (10, 0, 'h0', hex(zeroblob(32)), 0)",
        "INSERT INTO refs (name, revision_id) VALUES ('main', 10)",
        "INSERT INTO checklists (task_id, name, position, created_at) SELECT id, 'parts', 0, 0 FROM tasks WHERE number = 1",
        "INSERT INTO checklist_items (number, checklist_id, linked_task_id, position, created_at)
         SELECT 1, c.id, (SELECT id FROM tasks WHERE number = 2), 0, 0 FROM checklists c",
        "INSERT INTO checklist_items (number, checklist_id, linked_task_id, position, created_at)
         SELECT 2, c.id, (SELECT id FROM tasks WHERE number = 3), 1, 0 FROM checklists c",
    ] {
        exec(project.store(), sql).await.unwrap();
    }
    (project, agent)
}

#[cfg(test)]
async fn record(
    store: &Store,
    task: u32,
    origin: &str,
    passed: bool,
    evidence: &str,
    by: Recorder<'_>,
    millis: i64,
) -> Result<(), StoreError> {
    let now = at(millis);
    store
        .write(async |tx| {
            match by {
                Recorder::Human(name) => {
                    flow_tests::start_human(tx, id(task), name, origin, now)
                        .await?
                        .unwrap();
                }
                Recorder::Agent(agent) => {
                    let capture = flow_tests::reserve_copy(tx, agent, &BTreeMap::new(), now)
                        .await?
                        .unwrap();
                    flow_tests::register_copy(tx, &capture, origin).await?;
                }
            }
            flow_tests::insert(tx, id(task), origin, passed, evidence, by, now).await
        })
        .await
}

#[cfg(test)]
async fn complete(store: &Store, task: u32, millis: i64) {
    store
        .write(async |tx| {
            completions::insert(tx, id(task), CompletionKind::Children, None, at(millis)).await
        })
        .await
        .unwrap();
}

#[cfg(test)]
async fn facts(store: &Store, task: u32) -> LoadedFacts {
    let mut conn = store.read().acquire().await.unwrap();
    tasks::load_facts(&mut conn, &[id(task)])
        .await
        .unwrap()
        .remove(0)
}

#[cfg(test)]
async fn list(store: &Store, task: u32) -> Vec<FlowTestRow> {
    let mut tx = store.read().begin().await.unwrap();
    let loaded = tasks::load_facts(&mut tx, &[id(task)])
        .await
        .unwrap()
        .pop()
        .unwrap();
    let state = flow_test_state(&loaded.container);
    flow_tests::list(&mut tx, id(task), state).await.unwrap()
}

#[tokio::test]
async fn update_and_delete_on_flow_tests_fail() {
    let (project, agent) = setup().await;
    record(
        project.store(),
        1,
        COPY,
        false,
        "the sign-in step fails",
        Recorder::Agent(agent),
        5,
    )
    .await
    .unwrap();
    for table in ["flow_tests", "flow_test_origins", "flow_test_captures"] {
        assert_append_only(project.store(), table).await;
    }
}

#[tokio::test]
async fn a_flow_test_needs_a_feature_parent_evidence_and_one_recorder() {
    let (project, agent) = setup().await;
    let store = project.store();
    let plain = record(store, 4, HUMAN, true, "works", Recorder::Human(&ana()), 5)
        .await
        .unwrap_err();
    assert!(
        plain.to_string().contains("flow_tests_feature_task"),
        "{plain}"
    );
    let unknown = record(store, 9, HUMAN, true, "works", Recorder::Human(&ana()), 5)
        .await
        .unwrap_err();
    assert!(matches!(unknown, StoreError::Invalid(_)), "{unknown}");
    let blank = record(store, 1, COPY, true, " \n ", Recorder::Agent(agent), 5)
        .await
        .unwrap_err();
    assert_eq!(
        blank.constraint().as_deref(),
        Some("flow_tests_evidence_present"),
        "{blank}"
    );
    for (recorders, constraint) in [
        (format!("{agent}, 'ana'"), "flow_tests_exactly_one_actor"),
        ("NULL, NULL".to_owned(), "flow_tests_exactly_one_actor"),
        ("NULL, ''".to_owned(), "flow_tests_human_present"),
    ] {
        let error = exec(
            store,
            &format!(
                "INSERT INTO flow_tests (task_id, passed, evidence, recorded_by_agent_id, recorded_by_human, created_at)
                 SELECT id, 1, 'works', {recorders}, 1 FROM tasks WHERE number = 1"
            ),
        )
        .await
        .unwrap_err();
        assert_eq!(error.constraint().as_deref(), Some(constraint), "{error}");
    }
    let unbound = exec(
        store,
        "INSERT INTO flow_tests (task_id, passed, evidence, recorded_by_human, created_at)
                              SELECT id, 1, 'works', 'ana', 1 FROM tasks WHERE number = 1",
    )
    .await
    .unwrap_err();
    assert!(
        unbound.to_string().contains("flow_tests_origin_bound"),
        "{unbound}"
    );
    let flag = exec(store, "UPDATE tasks SET feature = 2 WHERE number = 4")
        .await
        .unwrap_err();
    assert_eq!(
        flag.constraint().as_deref(),
        Some("tasks_feature_flag"),
        "{flag}"
    );
    assert!(list(store, 1).await.is_empty());
}

#[tokio::test]
async fn the_newest_flow_test_and_child_completion_decide_the_feature_parent() {
    let (project, agent) = setup().await;
    let store = project.store();
    let plain = facts(store, 4).await.container;
    assert!(!plain.feature);
    assert_eq!(plain.newest_child_completion, None);
    assert_eq!(plain.newest_flow_test, None);

    let parent = facts(store, 1).await.container;
    assert!(parent.feature);
    assert_eq!(parent.newest_child_completion, None);
    assert_eq!(parent.newest_flow_test, None);

    complete(store, 3, 300).await;
    complete(store, 2, 200).await;
    exec(
        store,
        "UPDATE tasks SET status = 'done' WHERE number IN (2, 3)",
    )
    .await
    .unwrap();
    let waiting = facts(store, 1).await.container;
    assert_eq!(waiting.newest_child_completion, Some(at(300)));
    assert!(awaits_flow_test(&waiting) && !completes_by_children(&waiting));

    record(
        store,
        1,
        COPY,
        true,
        "a pass of the same millisecond",
        Recorder::Agent(agent),
        300,
    )
    .await
    .unwrap();
    let tie = facts(store, 1).await.container;
    let tested = tie.newest_flow_test.unwrap().origin.unwrap();
    assert_eq!(tested.revision, RevisionId::GENESIS);
    assert_eq!(tested.completion, waiting.child_boundary());
    assert!(completes_by_children(&tie) && !awaits_flow_test(&tie));

    record(
        store,
        1,
        HUMAN,
        true,
        "the whole flow works",
        Recorder::Human(&ana()),
        400,
    )
    .await
    .unwrap();
    assert!(completes_by_children(&facts(store, 1).await.container));

    record(
        store,
        1,
        OTHER,
        false,
        "the export step fails",
        Recorder::Agent(agent),
        400,
    )
    .await
    .unwrap();
    let failed = facts(store, 1).await.container;
    assert_eq!(flow_test_state(&failed), Some(FlowTestState::Failed));
    assert!(awaits_flow_test(&failed));
    let latest = failed.newest_flow_test.unwrap().origin.unwrap();
    assert!(latest.order > tested.order);
    let mut conn = store.read().acquire().await.unwrap();
    assert_eq!(
        flow_tests::current(&mut conn, id(1), COPY).await.unwrap(),
        None
    );
    assert_eq!(
        flow_tests::current(&mut conn, id(1), HUMAN).await.unwrap(),
        None
    );
    assert_eq!(
        flow_tests::current(&mut conn, id(1), OTHER).await.unwrap(),
        Some((latest, false))
    );
    let rows = list(store, 1).await;
    assert_eq!(rows[0].origin.as_deref(), Some(OTHER));
    assert!(rows[0].current && rows[1..].iter().all(|row| !row.current));
    assert!(
        rows.iter()
            .all(|row| row.revision == Some(RevisionId::GENESIS))
    );
    let summary: Vec<_> = rows
        .iter()
        .map(|row| {
            (
                row.passed,
                row.evidence.as_str(),
                row.agent.as_deref(),
                row.human.as_deref(),
                row.created_at,
            )
        })
        .collect();
    assert_eq!(
        summary,
        [
            (false, "the export step fails", Some("main"), None, at(400)),
            (true, "the whole flow works", None, Some("ana"), at(400)),
            (
                true,
                "a pass of the same millisecond",
                Some("main"),
                None,
                at(300)
            ),
        ]
    );
    assert!(list(store, 4).await.is_empty());
}

#[tokio::test]
async fn reservations_survive_restart_without_issuing_proof_for_missing_copies() {
    let (mut project, agent) = setup().await;
    let legacy = BTreeMap::from([(RevisionId::GENESIS, 7)]);
    project
        .store()
        .write(async |tx| flow_tests::remember_copies(tx, &legacy).await)
        .await
        .unwrap();
    let abandoned = project
        .store()
        .write(async |tx| flow_tests::reserve_copy(tx, agent, &BTreeMap::new(), at(1)).await)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(abandoned.number, 8);
    assert_eq!(abandoned.revision, RevisionId::GENESIS);
    assert_eq!(abandoned.tree, ObjectHash::from_bytes([0; 32]));
    project.reopen().await;
    let store = project.store();
    let capture = store
        .write(async |tx| flow_tests::reserve_copy(tx, agent, &legacy, at(1)).await)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(capture.number, 9);
    let mut conn = store.read().acquire().await.unwrap();
    let by = Recorder::Agent(agent);
    assert_eq!(
        flow_tests::resolve(&mut conn, id(1), by, Some("r0-9"), COPY)
            .await
            .unwrap(),
        None
    );
    store
        .write(async |tx| flow_tests::register_copy(tx, &capture, COPY).await)
        .await
        .unwrap();
    for copy in [
        None,
        Some("r0-7"),
        Some("r0-8"),
        Some("r0-09"),
        Some("../r0-9"),
    ] {
        assert_eq!(
            flow_tests::resolve(&mut conn, id(1), by, copy, COPY)
                .await
                .unwrap(),
            None
        );
    }
    for actor in [Recorder::Agent(agent + 1), Recorder::Human(&ana())] {
        assert_eq!(
            flow_tests::resolve(&mut conn, id(1), actor, Some("r0-9"), COPY)
                .await
                .unwrap(),
            None
        );
    }
    let origin = flow_tests::resolve(&mut conn, id(1), by, Some("r0-9"), COPY)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(origin.fact.revision, capture.revision);
    assert_eq!(origin.fact.completion, None);
    assert_eq!(origin.report, None);
    let duplicate = store
        .write(async |tx| flow_tests::register_copy(tx, &capture, OTHER).await)
        .await
        .unwrap_err();
    assert!(duplicate.unique_violation());
}

#[tokio::test]
async fn a_human_start_binds_the_person_and_task_and_accepts_one_report() {
    let (project, agent) = setup().await;
    let store = project.store();
    let name = ana();
    let by = Recorder::Human(&name);
    let now = project.now();
    let tested = store
        .write(async |tx| {
            tasks::set_feature(tx, id(4), true, now).await?;
            flow_tests::start_human(tx, id(1), &name, HUMAN, now).await
        })
        .await
        .unwrap();
    assert_eq!(tested, Some(RevisionId::GENESIS));
    let mut conn = store.read().acquire().await.unwrap();
    let history = tasks::history(&mut conn, id(1)).await.unwrap();
    assert!(history.flow_test && history.any());
    let other = HumanName::parse("bob").unwrap();
    for (task, actor) in [
        (id(4), by),
        (id(1), Recorder::Human(&other)),
        (id(1), Recorder::Agent(agent)),
    ] {
        assert_eq!(
            flow_tests::resolve(&mut conn, task, actor, None, HUMAN)
                .await
                .unwrap(),
            None
        );
        let error = store
            .write(async |tx| flow_tests::insert(tx, task, HUMAN, true, "works", actor, now).await)
            .await
            .unwrap_err();
        assert!(
            error.to_string().contains("flow_tests_origin_bound"),
            "{error}"
        );
    }
    assert_eq!(
        flow_tests::resolve(&mut conn, id(1), by, Some("r0-1"), HUMAN)
            .await
            .unwrap(),
        None
    );
    store
        .write(async |tx| flow_tests::insert(tx, id(1), HUMAN, false, "save failed", by, now).await)
        .await
        .unwrap();
    let duplicate = store
        .write(async |tx| flow_tests::insert(tx, id(1), HUMAN, true, "works", by, now).await)
        .await
        .unwrap_err();
    assert!(duplicate.unique_violation());
    let resolved = flow_tests::resolve(&mut conn, id(1), by, None, HUMAN)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(resolved.report, Some((false, "save failed".to_owned())));
}

#[tokio::test]
async fn capture_precedes_placement_and_a_newer_human_verdict_on_the_same_clock() {
    let (project, agent) = setup().await;
    let store = project.store();
    let now = at(5);
    complete(store, 2, 5).await;
    complete(store, 3, 5).await;
    exec(
        store,
        "UPDATE tasks SET status = 'done' WHERE number IN (2, 3)",
    )
    .await
    .unwrap();
    let copy = store
        .write(async |tx| flow_tests::reserve_copy(tx, agent, &BTreeMap::new(), now).await)
        .await
        .unwrap()
        .unwrap();
    record(store, 1, HUMAN, false, "broken", Recorder::Human(&ana()), 5)
        .await
        .unwrap();
    store
        .write(async |tx| flow_tests::register_copy(tx, &copy, COPY).await)
        .await
        .unwrap();
    let mut conn = store.read().acquire().await.unwrap();
    let older = flow_tests::resolve(&mut conn, id(1), Recorder::Agent(agent), Some("r0-1"), COPY)
        .await
        .unwrap()
        .unwrap();
    let parent = facts(store, 1).await.container;
    assert_eq!(older.fact.completion, parent.child_boundary());
    assert_eq!(
        stale_flow_origin(&parent, older.fact),
        Some(StaleFlowOrigin::NewerTest)
    );
    assert_eq!(flow_test_state(&parent), Some(FlowTestState::Failed));
}

#[tokio::test]
async fn an_unreversed_completion_is_required_and_a_replacement_needs_a_new_test_and_notice() {
    let (project, agent) = setup().await;
    let store = project.store();
    execute(
        store,
        "
        INSERT INTO tasks (id, number, title, created_by, created_at, updated_at, kind)
        VALUES (5, 5, 'human', 'ana', 0, 0, 'human'), (6, 6, 'checked', 'ana', 0, 0, 'no_proposal');
        INSERT INTO checklist_items (number, checklist_id, linked_task_id, position, created_at)
        SELECT number, (SELECT id FROM checklists), id, number, 0 FROM tasks WHERE number IN (5, 6);
        INSERT INTO completions (task_id, kind, created_at) VALUES (6, 'check', 7), (5, 'human', 7);
        UPDATE tasks SET status = 'done' WHERE number IN (2, 3, 5, 6);
    ",
    )
    .await;
    complete(store, 2, 7).await;
    let old = store
        .write(async |tx| flow_tests::reserve_copy(tx, agent, &BTreeMap::new(), at(7)).await)
        .await
        .unwrap()
        .unwrap();
    complete(store, 3, 7).await;
    store
        .write(async |tx| flow_tests::register_copy(tx, &old, COPY).await)
        .await
        .unwrap();
    let mut conn = store.read().acquire().await.unwrap();
    let capture = flow_tests::resolve(&mut conn, id(1), Recorder::Agent(agent), Some("r0-1"), COPY)
        .await
        .unwrap()
        .unwrap();
    let parent = facts(store, 1).await.container;
    assert_eq!(
        stale_flow_origin(&parent, capture.fact),
        Some(StaleFlowOrigin::ChildrenChanged)
    );
    let boundary = parent.child_boundary();
    assert!(
        !flow_tests::notice_sent(&mut conn, id(1), boundary)
            .await
            .unwrap()
    );
    store
        .write(async |tx| flow_tests::mark_notice_sent(tx, id(1), boundary).await)
        .await
        .unwrap();
    assert!(
        flow_tests::notice_sent(&mut conn, id(1), boundary)
            .await
            .unwrap()
    );
    assert_append_only(store, "flow_test_notices").await;
    record(store, 1, HUMAN, true, "passed", Recorder::Human(&ana()), 7)
        .await
        .unwrap();
    assert!(completes_by_children(&facts(store, 1).await.container));

    // Even before the status cache catches up, the reversed completion cannot certify the child.
    exec(
        store,
        "INSERT INTO task_reopens (task_id, completion_id, reopened_by_human, created_at)
                 SELECT 5, id, 'ana', 7 FROM completions WHERE task_id = 5",
    )
    .await
    .unwrap();
    assert!(!completes_by_children(&facts(store, 1).await.container));
    exec(store, "UPDATE tasks SET status = 'todo' WHERE number = 5")
        .await
        .unwrap();
    assert_eq!(flow_test_state(&facts(store, 1).await.container), None);
    execute(
        store,
        "
        INSERT INTO completions (task_id, kind, created_at) VALUES (5, 'human', 7);
        UPDATE tasks SET status = 'done' WHERE number = 5;
    ",
    )
    .await;
    let retest = facts(store, 1).await.container;
    assert!(awaits_flow_test(&retest) && !completes_by_children(&retest));
    assert_eq!(flow_test_state(&retest), Some(FlowTestState::Ready));
    assert!(
        !flow_tests::notice_sent(&mut conn, id(1), retest.child_boundary())
            .await
            .unwrap()
    );
    assert_eq!(
        flow_tests::current(&mut conn, id(1), HUMAN).await.unwrap(),
        None
    );
    assert!(!list(store, 1).await[0].current);
    record(store, 1, OTHER, true, "retested", Recorder::Agent(agent), 7)
        .await
        .unwrap();
    assert!(completes_by_children(&facts(store, 1).await.container));
}

#[tokio::test]
async fn every_integrated_child_must_be_in_the_tested_revision_even_when_a_later_child_did_not_change_main()
 {
    let (project, agent) = setup().await;
    let store = project.store();
    execute(
        store,
        "
        INSERT INTO integrations (id, number, kind, result, revision_id, actor, created_at)
        VALUES (1, 1, 'record', 'succeeded', 11, 'human:ana', 1),
               (2, 2, 'record', 'succeeded', 12, 'human:ana', 1),
               (3, 3, 'record', 'succeeded', 13, 'human:ana', 1);
        INSERT INTO revisions (id, number, hash, tree_hash, parent_id, integration_id, created_at)
        VALUES (11, 1, 'h1', printf('%064x', 1), 10, 1, 1),
               (12, 2, 'h2', printf('%064x', 2), 11, 2, 1),
               (13, 3, 'h3', printf('%064x', 3), 12, 3, 1);
        INSERT INTO checklist_items (number, checklist_id, linked_task_id, position, created_at)
        SELECT 3, id, (SELECT id FROM tasks WHERE number = 4), 2, 0 FROM checklists;
        INSERT INTO completions (task_id, kind, integration_id, created_at)
        SELECT id, 'integration', number - 1, 1 FROM tasks WHERE number IN (2, 3);
        UPDATE tasks SET status = 'done' WHERE number IN (2, 3, 4);
        UPDATE refs SET revision_id = 11 WHERE name = 'main';
    ",
    )
    .await;
    complete(store, 4, 1).await;
    let copy = store
        .write(async |tx| flow_tests::reserve_copy(tx, agent, &BTreeMap::new(), at(1)).await)
        .await
        .unwrap()
        .unwrap();
    let mut tree = [0; 32];
    tree[31] = 1;
    assert_eq!(copy.tree, ObjectHash::from_bytes(tree));
    exec(
        store,
        "UPDATE refs SET revision_id = 12 WHERE name = 'main'",
    )
    .await
    .unwrap();
    store
        .write(async |tx| flow_tests::register_copy(tx, &copy, COPY).await)
        .await
        .unwrap();
    let mut conn = store.read().acquire().await.unwrap();
    let tested = flow_tests::resolve(&mut conn, id(1), Recorder::Agent(agent), Some("r1-1"), COPY)
        .await
        .unwrap()
        .unwrap()
        .fact;
    let parent = facts(store, 1).await.container;
    assert_eq!(tested.completion, parent.child_boundary());
    assert_eq!(tested.revision.number(), 1);
    assert_eq!(
        stale_flow_origin(&parent, tested),
        Some(StaleFlowOrigin::ChildrenChanged)
    );
    record(store, 1, HUMAN, true, "works", Recorder::Human(&ana()), 1)
        .await
        .unwrap();
    exec(
        store,
        "UPDATE refs SET revision_id = 13 WHERE name = 'main'",
    )
    .await
    .unwrap();
    let parent = facts(store, 1).await.container;
    assert!(completes_by_children(&parent));
    let tested = parent.newest_flow_test.unwrap().origin.unwrap();
    assert_eq!(tested.revision.number(), 2);
    assert_eq!(
        flow_tests::current(&mut conn, id(1), HUMAN).await.unwrap(),
        Some((tested, true))
    );
}

#[tokio::test]
async fn upgrade_keeps_old_verdicts_visible_and_done_history_intact_without_certifying_open_work() {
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
        .position(|migration| migration.description == "flow test origins")
        .unwrap();
    before.migrations = Cow::Owned(before.migrations[..added].to_vec());
    before.run(&mut conn).await.unwrap();
    sqlx::raw_sql("
        INSERT INTO revisions (id, number, hash, tree_hash, created_at) VALUES (8, 1, 'h1', hex(zeroblob(32)), 0);
        INSERT INTO refs (name, revision_id) VALUES ('main', 8);
        INSERT INTO tasks (id, number, title, created_by, created_at, updated_at, status, feature)
        VALUES (1, 1, 'finished', 'ana', 0, 0, 'done', 1),
               (2, 2, 'open pass', 'ana', 0, 0, 'todo', 1),
               (3, 3, 'open failure', 'ana', 0, 0, 'todo', 1),
               (4, 4, 'child', 'ana', 0, 0, 'done', 0);
        INSERT INTO checklists (task_id, name, position, created_at)
        SELECT id, 'parts', 0, 0 FROM tasks WHERE feature = 1;
        INSERT INTO checklist_items (number, checklist_id, linked_task_id, position, created_at)
        SELECT id, id, 4, 0, 0 FROM checklists;
        INSERT INTO completions (task_id, kind, created_at) VALUES (4, 'children', 1), (1, 'children', 3);
        INSERT INTO flow_tests (task_id, passed, evidence, recorded_by_human, created_at)
        VALUES (1, 1, 'finished', 'ana', 2), (2, 1, 'passed at r1', 'ana', 2), (3, 0, 'failed at r1', 'ana', 2);
    ").execute(&mut conn).await.unwrap();
    conn.close().await.unwrap();

    let migrated = Store::open_project(&paths).await.unwrap();
    migrated.close().await.unwrap();
    let store = Store::open_project(&paths).await.unwrap();
    let finished = facts(&store, 1).await;
    assert_eq!(finished.status, TaskStatus::Done);
    assert!(finished.facts.completed && !awaits_flow_test(&finished.container));
    assert!(finished.completed_by_children);
    for (task, passed, evidence) in [
        (1, true, "finished"),
        (2, true, "passed at r1"),
        (3, false, "failed at r1"),
    ] {
        let rows = list(&store, task).await;
        assert_eq!(
            rows,
            [FlowTestRow {
                passed,
                evidence: evidence.to_owned(),
                human: Some("ana".to_owned()),
                agent: None,
                created_at: at(2),
                revision: None,
                origin: None,
                current: false,
            }]
        );
        if task != 1 {
            let open = facts(&store, task).await;
            assert_eq!(open.status, TaskStatus::Todo);
            assert!(awaits_flow_test(&open.container) && !completes_by_children(&open.container));
            assert_eq!(flow_test_state(&open.container), Some(FlowTestState::Ready));
        }
    }

    record(
        &store,
        2,
        HUMAN,
        true,
        "retested",
        Recorder::Human(&ana()),
        2,
    )
    .await
    .unwrap();
    assert!(completes_by_children(&facts(&store, 2).await.container));
    let rows = list(&store, 2).await;
    assert_eq!(rows[0].revision, RevisionId::from_number(1));
    assert_eq!(rows[0].origin.as_deref(), Some(HUMAN));
    assert!(rows[0].current && !rows[1].current);
    assert_eq!(rows[1].evidence, "passed at r1");
    assert_eq!(rows[1].revision, None);
    assert!(
        sqlx::query("PRAGMA foreign_key_check")
            .fetch_optional(store.read())
            .await
            .unwrap()
            .is_none()
    );
}

#[tokio::test]
async fn the_feature_mark_is_set_and_cleared_on_an_existing_task_only() {
    let (project, _) = setup().await;
    let store = project.store();
    let now = project.now();
    store
        .write(async |tx| tasks::set_feature(tx, id(1), false, now).await)
        .await
        .unwrap();
    assert!(!facts(store, 1).await.container.feature);
    let unknown = store
        .write(async |tx| tasks::set_feature(tx, id(9), true, now).await)
        .await
        .unwrap_err();
    assert!(matches!(unknown, StoreError::Invalid(_)), "{unknown}");
}

#[tokio::test]
async fn the_batched_board_facts_give_the_state_of_load_facts_for_each_feature_parent() {
    let (project, agent) = setup().await;
    let store = project.store();
    let now = project.now();
    let title = TaskTitle::parse("task").unwrap();
    let description = TaskDescription::new("body");
    store
        .write(async |tx| {
            for number in [5, 6] {
                tasks::insert(
                    tx,
                    &NewTask {
                        number: id(number),
                        title: &title,
                        description: &description,
                        created_by: "human:ana",
                        kind: TaskKind::Proposal,
                        now,
                    },
                )
                .await?;
            }
            tasks::set_feature(tx, id(5), true, now).await
        })
        .await
        .unwrap();
    for sql in [
        "INSERT INTO checklists (task_id, name, position, created_at) SELECT id, 'parts', 0, 0 FROM tasks WHERE number IN (5, 6)",
        "INSERT INTO checklist_items (number, checklist_id, linked_task_id, position, created_at)
         SELECT 3, c.id, (SELECT id FROM tasks WHERE number = 4), 0, 0 FROM checklists c JOIN tasks t ON t.id = c.task_id WHERE t.number = 5",
        "INSERT INTO checklist_items (number, checklist_id, linked_task_id, position, created_at)
         SELECT 4, c.id, (SELECT id FROM tasks WHERE number = 4), 0, 0 FROM checklists c JOIN tasks t ON t.id = c.task_id WHERE t.number = 6",
        "UPDATE tasks SET status = 'done' WHERE number IN (2, 3, 4)",
    ] {
        exec(store, sql).await.unwrap();
    }
    complete(store, 2, 100).await;
    complete(store, 3, 200).await;
    complete(store, 4, 100).await;
    record(
        store,
        1,
        COPY,
        false,
        "the export step fails",
        Recorder::Agent(agent),
        300,
    )
    .await
    .unwrap();

    let batch = {
        let mut conn = store.read().acquire().await.unwrap();
        tasks::feature_facts(&mut conn).await.unwrap()
    };
    let numbers: Vec<TaskId> = batch.iter().map(|loaded| loaded.task).collect();
    assert_eq!(numbers, [id(1), id(5)], "the plain parent T-6 is left out");
    for loaded in &batch {
        let single = facts(store, loaded.task.number()).await;
        assert_eq!(*loaded, single);
    }
    let states: Vec<_> = batch
        .iter()
        .map(|loaded| flow_test_state(&loaded.container))
        .collect();
    assert_eq!(
        states,
        [Some(FlowTestState::Failed), Some(FlowTestState::Ready)]
    );
    assert_eq!(flow_test_state(&facts(store, 6).await.container), None);
}

#[tokio::test]
async fn the_batched_board_facts_are_empty_without_a_feature_parent() {
    let (project, _) = setup().await;
    let store = project.store();
    let now = project.now();
    store
        .write(async |tx| tasks::set_feature(tx, id(1), false, now).await)
        .await
        .unwrap();
    let mut conn = store.read().acquire().await.unwrap();
    assert!(tasks::feature_facts(&mut conn).await.unwrap().is_empty());
}
