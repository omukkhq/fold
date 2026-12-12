use fold_core::container::{
    FlowTestFact, FlowTestState, awaits_flow_test, completes_by_children, flow_test_state,
};
use fold_core::{AgentName, HumanName, TaskDescription, TaskId, TaskKind, TaskTitle, Timestamp};
use fold_store::agents;
use fold_store::tasks::completions::{self, CompletionKind};
use fold_store::tasks::flow_tests::{self, FlowTestRow, Recorder};
use fold_store::tasks::{self, LoadedFacts, NewTask};
use fold_store::testing::{TestProject, assert_append_only};
use fold_store::{Store, StoreError};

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
    let project = TestProject::new().await;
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
async fn exec(store: &Store, sql: &str) -> Result<(), StoreError> {
    store
        .write(async |tx| {
            sqlx::query(sqlx::AssertSqlSafe(sql))
                .execute(tx.conn())
                .await?;
            Ok::<_, StoreError>(())
        })
        .await
}

#[cfg(test)]
async fn record(
    store: &Store,
    task: u32,
    passed: bool,
    evidence: &str,
    by: Recorder<'_>,
    millis: i64,
) -> Result<(), StoreError> {
    store
        .write(async |tx| flow_tests::insert(tx, id(task), passed, evidence, by, at(millis)).await)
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
    let mut conn = store.read().acquire().await.unwrap();
    flow_tests::list(&mut conn, id(task)).await.unwrap()
}

#[tokio::test]
async fn update_and_delete_on_flow_tests_fail() {
    let (project, agent) = setup().await;
    record(
        project.store(),
        1,
        false,
        "the sign-in step fails",
        Recorder::Agent(agent),
        5,
    )
    .await
    .unwrap();
    assert_append_only(project.store(), "flow_tests").await;
}

#[tokio::test]
async fn a_flow_test_needs_a_feature_parent_evidence_and_one_recorder() {
    let (project, agent) = setup().await;
    let store = project.store();
    let plain = record(store, 4, true, "works", Recorder::Human(&ana()), 5)
        .await
        .unwrap_err();
    assert!(
        plain.to_string().contains("flow_tests_feature_task"),
        "{plain}"
    );
    let unknown = record(store, 9, true, "works", Recorder::Human(&ana()), 5)
        .await
        .unwrap_err();
    assert!(matches!(unknown, StoreError::Invalid(_)), "{unknown}");
    let blank = record(store, 1, true, " \n ", Recorder::Agent(agent), 5)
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
        true,
        "a pass of the same millisecond",
        Recorder::Agent(agent),
        300,
    )
    .await
    .unwrap();
    let tie = facts(store, 1).await.container;
    assert_eq!(
        tie.newest_flow_test,
        Some(FlowTestFact {
            passed: true,
            at: at(300)
        })
    );
    assert!(awaits_flow_test(&tie) && !completes_by_children(&tie));

    record(
        store,
        1,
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
        false,
        "the export step fails",
        Recorder::Agent(agent),
        400,
    )
    .await
    .unwrap();
    let failed = facts(store, 1).await.container;
    assert_eq!(
        failed.newest_flow_test,
        Some(FlowTestFact {
            passed: false,
            at: at(400)
        }),
        "the newest row decides when two tests share a time"
    );
    assert!(awaits_flow_test(&failed));

    let rows = list(store, 1).await;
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
