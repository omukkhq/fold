use fold_core::tasks::{PlanRef, PlannedChecklistItem, PlannedReview, PlannedTask};
use fold_core::{
    AgentName, HumanName, LabelName, TaskDescription, TaskId, TaskKind, TaskTitle, Timestamp,
};
use fold_store::agents;
use fold_store::tasks::plans::{self, NewPlanAuthor, PlanAuthor, PlanState, Publication};
use fold_store::tasks::{self, NewTask};
use fold_store::testing::{TestProject, assert_append_only};
use fold_store::{Store, StoreError};
use sqlx::Connection;
use sqlx::migrate::Migrator;
use sqlx::sqlite::{SqliteConnectOptions, SqliteConnection};
use std::borrow::Cow;
use std::collections::BTreeMap;

use crate::common::{count, exec};

#[cfg(test)]
fn id(number: u32) -> TaskId {
    TaskId::from_number(number).unwrap()
}

#[cfg(test)]
fn planned(key: &str) -> PlannedTask {
    PlannedTask {
        key: key.to_owned(),
        title: TaskTitle::parse(&format!("Build {key}")).unwrap(),
        description: TaskDescription::new("Acceptance: check it"),
        labels: Vec::new(),
        kind: TaskKind::Proposal,
        needs: Vec::new(),
        parent: None,
        human_review: None,
        hold: None,
        checklist: Vec::new(),
        main_approves: false,
        feature: false,
        expected_paths: Vec::new(),
    }
}

/// A task with every field set, naming `other` of the same draft and T-1.
#[cfg(test)]
fn full(key: &str, other: &str) -> PlannedTask {
    PlannedTask {
        labels: vec![
            LabelName::parse("core").unwrap(),
            LabelName::parse("later").unwrap(),
        ],
        kind: TaskKind::Human,
        needs: vec![PlanRef::parse(other), PlanRef::parse("T-1")],
        parent: Some(PlanRef::parse("T-1")),
        human_review: Some(PlannedReview {
            reviewer: Some(HumanName::parse("ana").unwrap()),
            reason: "Check the UI".to_owned(),
        }),
        hold: Some("Wait for the vendor".to_owned()),
        checklist: vec![
            PlannedChecklistItem {
                text: "Write tests".to_owned(),
                checklist: None,
            },
            PlannedChecklistItem {
                text: "Ship".to_owned(),
                checklist: Some("QA".to_owned()),
            },
        ],
        feature: true,
        expected_paths: Vec::new(),
        ..planned(key)
    }
}

/// The fields of a planned task, which has no `PartialEq` of its own.
#[cfg(test)]
fn shape(task: &PlannedTask) -> String {
    format!("{task:?}")
}

/// A project with T-1 and the agent `main`, whose row id it returns.
#[cfg(test)]
async fn setup() -> (TestProject, i64) {
    let project = TestProject::new().await;
    let now = project.now();
    let title = TaskTitle::parse("existing").unwrap();
    let description = TaskDescription::new("body");
    let agent = project
        .store()
        .write(async |tx| {
            tasks::insert(
                tx,
                &NewTask {
                    number: id(1),
                    title: &title,
                    description: &description,
                    created_by: "human:ana",
                    kind: TaskKind::Proposal,
                    now,
                },
            )
            .await?;
            agents::insert_agent(tx, &AgentName::parse("main").unwrap(), now).await
        })
        .await
        .unwrap();
    (project, agent)
}

#[cfg(test)]
async fn draft(store: &Store, name: &str, agent: i64) -> Result<i64, StoreError> {
    store
        .write(async |tx| {
            let now = Timestamp::from_millis(5).unwrap();
            plans::insert_draft(
                tx,
                name,
                NewPlanAuthor::Agent(agent),
                Some("first cut"),
                now,
            )
            .await
        })
        .await
}

#[cfg(test)]
async fn add(store: &Store, plan: i64, part: &[PlannedTask]) -> Result<(), StoreError> {
    store
        .write(async |tx| {
            let now = Timestamp::from_millis(6).unwrap();
            plans::add_draft_tasks(tx, plan, part, &BTreeMap::new(), now).await
        })
        .await
}

#[cfg(test)]
async fn read_draft(store: &Store, plan: i64) -> Vec<PlannedTask> {
    let mut conn = store.read().acquire().await.unwrap();
    plans::draft_tasks(&mut conn, plan).await.unwrap()
}

#[cfg(test)]
async fn publish(store: &Store, plan: i64, created: &[(&str, u32)]) -> Result<(), StoreError> {
    let created: Vec<(String, TaskId)> = created
        .iter()
        .map(|&(key, number)| (key.to_owned(), id(number)))
        .collect();
    store
        .write(async |tx| {
            let publication = Publication {
                summary: "Drafts end to end",
                approval: "Yes, publish it",
                approved_at: Timestamp::from_millis(7).unwrap(),
                now: Timestamp::from_millis(8).unwrap(),
            };
            plans::publish(tx, plan, &publication, &created).await
        })
        .await
}

#[tokio::test]
async fn a_draft_keeps_every_field_of_its_parts_in_order() {
    let (project, agent) = setup().await;
    let store = project.store();
    let plan = draft(store, "drafts", agent).await.unwrap();
    // The first part names a key that only the second part adds.
    let first = [full("a", "c"), planned("b")];
    let mut c = planned("c");
    c.needs = vec![PlanRef::parse("a"), PlanRef::parse("a")];
    c.parent = Some(PlanRef::parse("b"));
    c.main_approves = true;
    let second = [c];
    add(store, plan, &first).await.unwrap();
    add(store, plan, &second).await.unwrap();

    let read = read_draft(store, plan).await;
    let expected: Vec<String> = first.iter().chain(&second).map(shape).collect();
    assert_eq!(read.iter().map(shape).collect::<Vec<_>>(), expected);

    let row = plans::find_plan(store.read(), "drafts")
        .await
        .unwrap()
        .unwrap();
    assert_eq!(row.id, plan);
    assert_eq!(row.state, PlanState::Drafting);
    assert_eq!(
        row.author,
        PlanAuthor::Agent(AgentName::parse("main").unwrap())
    );
    assert_eq!(row.summary.as_deref(), Some("first cut"));
    assert_eq!(row.approval, None);
    assert_eq!(row.published_at, None);
    assert_eq!(row.updated_at, Timestamp::from_millis(6).unwrap());
    assert!(
        plans::find_plan(store.read(), "other")
            .await
            .unwrap()
            .is_none()
    );
    assert!(read_draft(store, plan + 1).await.is_empty());
}

#[tokio::test]
async fn a_draft_keeps_the_feature_mark_of_the_task_that_has_it() {
    let (project, agent) = setup().await;
    let store = project.store();
    let plan = draft(store, "marks", agent).await.unwrap();
    let mut marked = planned("yes");
    marked.feature = true;
    add(store, plan, &[marked, planned("no")]).await.unwrap();
    let read = read_draft(store, plan).await;
    let marks: Vec<(&str, bool)> = read
        .iter()
        .map(|task| (task.key.as_str(), task.feature))
        .collect();
    assert_eq!(marks, [("yes", true), ("no", false)]);

    // A row stored without the column reads as a plain task.
    exec(
        store,
        &format!(
            "INSERT INTO task_plan_draft_tasks (plan_id, key, position, title, description, kind, created_at) VALUES ({plan}, 'old', 3, 't', '', 'proposal', 0)"
        ),
    )
    .await
    .unwrap();
    let read = read_draft(store, plan).await;
    assert_eq!(read.len(), 3);
    assert!(!read[2].feature);
}

#[tokio::test]
async fn a_draft_keeps_the_model_of_each_task_that_names_one() {
    let (project, agent) = setup().await;
    let store = project.store();
    let plan = draft(store, "models", agent).await.unwrap();
    let models = BTreeMap::from([("fast".to_owned(), "haiku".to_owned())]);
    store
        .write(async |tx| {
            let now = Timestamp::from_millis(6).unwrap();
            plans::add_draft_tasks(tx, plan, &[planned("fast"), planned("plain")], &models, now)
                .await
        })
        .await
        .unwrap();
    let mut conn = store.read().acquire().await.unwrap();
    assert_eq!(plans::draft_models(&mut conn, plan).await.unwrap(), models);
    assert!(
        plans::draft_models(&mut conn, plan + 1)
            .await
            .unwrap()
            .is_empty()
    );
    drop(conn);

    let empty = exec(
        store,
        &format!(
            "INSERT INTO task_plan_draft_tasks (plan_id, key, position, title, description, kind, model, created_at) VALUES ({plan}, 'blank', 3, 't', '', 'proposal', '', 0)"
        ),
    )
    .await;
    assert!(empty.is_err());
}

#[tokio::test]
async fn the_feature_migration_reads_draft_rows_stored_before_it_as_plain_tasks() {
    let dir = tempfile::tempdir().unwrap();
    let options = SqliteConnectOptions::new()
        .filename(dir.path().join("fold.db"))
        .create_if_missing(true)
        .foreign_keys(true);
    let mut conn = SqliteConnection::connect_with(&options).await.unwrap();
    let mut before: Migrator = sqlx::migrate!("./migrations/project");
    let added = before
        .migrations
        .iter()
        .position(|migration| migration.description == "task plan draft feature")
        .unwrap();
    before.migrations = Cow::Owned(before.migrations[..added].to_vec());
    before.run(&mut conn).await.unwrap();
    sqlx::raw_sql(
        "INSERT INTO task_plans (id, name, author_human, created_at, updated_at) VALUES (1, 'old', 'ana', 0, 0);
         INSERT INTO task_plan_draft_tasks (plan_id, key, position, title, description, kind, main_approves, created_at) VALUES (1, 'a', 1, 't', '', 'proposal', 1, 0);",
    )
    .execute(&mut conn)
    .await
    .unwrap();

    let after: Migrator = sqlx::migrate!("./migrations/project");
    after.run(&mut conn).await.unwrap();

    let read = plans::draft_tasks(&mut conn, 1).await.unwrap();
    let marks: Vec<(&str, bool, bool)> = read
        .iter()
        .map(|task| (task.key.as_str(), task.main_approves, task.feature))
        .collect();
    assert_eq!(marks, [("a", true, false)]);
}

#[tokio::test]
async fn draft_tasks_never_reach_the_task_graph_or_the_ready_lists() {
    let (project, agent) = setup().await;
    let store = project.store();
    let before = tasks::board_snapshot(store.read()).await.unwrap();
    let ready_before = tasks::ready_snapshot(store.read()).await.unwrap();
    let counters = "SELECT COALESCE(SUM(next), 0) FROM counters";
    let counters_before = count(store, counters).await;
    let plan = draft(store, "hidden", agent).await.unwrap();
    let mut b = planned("b");
    b.needs = vec![PlanRef::parse("a"), PlanRef::parse("T-1")];
    add(store, plan, &[planned("a"), b]).await.unwrap();

    let board = tasks::board_snapshot(store.read()).await.unwrap();
    assert_eq!(board, before);
    assert_eq!(
        board.tasks.iter().map(|task| task.id).collect::<Vec<_>>(),
        vec![id(1)]
    );
    assert_eq!(
        tasks::ready_snapshot(store.read()).await.unwrap(),
        ready_before
    );
    assert!(tasks::edges(store.read()).await.unwrap().is_empty());
    assert_eq!(tasks::list(store.read(), true).await.unwrap().len(), 1);
    assert_eq!(count(store, "SELECT COUNT(*) FROM tasks").await, 1);
    // No id number was taken for a draft task.
    assert_eq!(count(store, counters).await, counters_before);
    assert_eq!(read_draft(store, plan).await.len(), 2);
}

#[tokio::test]
async fn a_key_is_unique_in_its_draft_and_a_name_across_every_plan() {
    let (project, agent) = setup().await;
    let store = project.store();
    let plan = draft(store, "keys", agent).await.unwrap();
    add(store, plan, &[planned("a")]).await.unwrap();
    let error = add(store, plan, &[planned("b"), planned("a")])
        .await
        .unwrap_err();
    assert!(error.unique_violation());
    assert_eq!(
        error.constraint().as_deref(),
        Some("task_plan_draft_tasks.plan_id, task_plan_draft_tasks.key")
    );
    // The refused part left nothing behind.
    assert_eq!(read_draft(store, plan).await.len(), 1);
    // Another draft may use the same key.
    let other = draft(store, "other", agent).await.unwrap();
    add(store, other, &[planned("a")]).await.unwrap();

    let error = draft(store, "keys", agent).await.unwrap_err();
    assert_eq!(error.constraint().as_deref(), Some("task_plans.name"));
    publish(store, plan, &[("a", 1)]).await.unwrap();
    let error = draft(store, "keys", agent).await.unwrap_err();
    assert_eq!(error.constraint().as_deref(), Some("task_plans.name"));
}

#[tokio::test]
async fn a_published_plan_keeps_its_record_and_links_the_tasks_it_created() {
    let (project, agent) = setup().await;
    let store = project.store();
    let plan = draft(store, "ship", agent).await.unwrap();
    add(store, plan, &[planned("a")]).await.unwrap();
    publish(store, plan, &[("a", 1)]).await.unwrap();

    let row = plans::find_plan(store.read(), "ship")
        .await
        .unwrap()
        .unwrap();
    assert_eq!(row.state, PlanState::Published);
    assert_eq!(row.summary.as_deref(), Some("Drafts end to end"));
    assert_eq!(
        row.approval,
        Some((
            "Yes, publish it".to_owned(),
            Timestamp::from_millis(7).unwrap()
        ))
    );
    assert_eq!(row.published_at, Some(Timestamp::from_millis(8).unwrap()));
    assert!(read_draft(store, plan).await.is_empty());
    assert_eq!(
        plans::plan_tasks(store.read(), plan).await.unwrap(),
        vec![("a".to_owned(), id(1))]
    );
    assert_eq!(
        plans::plan_of_task(store.read(), id(1)).await.unwrap(),
        Some(row.clone())
    );
    assert_eq!(
        plans::plan_of_task(store.read(), id(2)).await.unwrap(),
        None
    );
    assert_eq!(plans::list_plans(store.read()).await.unwrap(), vec![row]);

    for refused in [
        add(store, plan, &[planned("b")]).await,
        publish(store, plan, &[]).await,
        store
            .write(async |tx| plans::discard_draft(tx, plan).await)
            .await,
    ] {
        assert!(
            matches!(refused, Err(StoreError::Invalid(_))),
            "{refused:?}"
        );
    }
    let missing = store
        .write(async |tx| plans::discard_draft(tx, plan + 9).await)
        .await;
    assert!(matches!(missing, Err(StoreError::Invalid(_))));
    assert_append_only(store, "task_plan_tasks").await;
}

#[tokio::test]
async fn a_deleted_task_drops_out_of_its_plan_and_its_link_stays() {
    let (project, agent) = setup().await;
    let store = project.store();
    let now = project.now();
    let title = TaskTitle::parse("second").unwrap();
    let description = TaskDescription::new("body");
    store
        .write(async |tx| {
            tasks::insert(
                tx,
                &NewTask {
                    number: id(2),
                    title: &title,
                    description: &description,
                    created_by: "main",
                    kind: TaskKind::Proposal,
                    now,
                },
            )
            .await
        })
        .await
        .unwrap();
    let plan = draft(store, "two", agent).await.unwrap();
    add(store, plan, &[planned("a"), planned("b")])
        .await
        .unwrap();
    publish(store, plan, &[("a", 1), ("b", 2)]).await.unwrap();

    store
        .write(async |tx| tasks::delete(tx, id(2)).await)
        .await
        .unwrap();
    assert_eq!(
        plans::plan_tasks(store.read(), plan).await.unwrap(),
        vec![("a".to_owned(), id(1))]
    );
    assert_eq!(
        count(store, "SELECT COUNT(*) FROM task_plan_tasks").await,
        2
    );
}

#[tokio::test]
async fn discarding_a_draft_deletes_its_tasks_and_frees_its_name() {
    let (project, agent) = setup().await;
    let store = project.store();
    let plan = draft(store, "scratch", agent).await.unwrap();
    add(store, plan, &[full("a", "b"), planned("b")])
        .await
        .unwrap();
    store
        .write(async |tx| plans::discard_draft(tx, plan).await)
        .await
        .unwrap();
    assert!(
        plans::find_plan(store.read(), "scratch")
            .await
            .unwrap()
            .is_none()
    );
    for table in [
        "task_plan_draft_tasks",
        "task_plan_draft_needs",
        "task_plan_draft_labels",
        "task_plan_draft_checklist_items",
    ] {
        assert_eq!(
            count(store, &format!("SELECT COUNT(*) FROM {table}")).await,
            0,
            "{table}"
        );
    }
    let again = store
        .write(async |tx| {
            let human = HumanName::parse("ana").unwrap();
            let now = Timestamp::from_millis(9).unwrap();
            plans::insert_draft(tx, "scratch", NewPlanAuthor::Human(&human), None, now).await
        })
        .await
        .unwrap();
    let row = plans::find_plan(store.read(), "scratch")
        .await
        .unwrap()
        .unwrap();
    assert_eq!(row.id, again);
    assert_eq!(
        row.author,
        PlanAuthor::Human(HumanName::parse("ana").unwrap())
    );
    assert_eq!(row.summary, None);
}

#[tokio::test]
async fn the_schema_refuses_plans_and_draft_tasks_that_break_its_rules() {
    let (project, agent) = setup().await;
    let store = project.store();
    let plan = draft(store, "rules", agent).await.unwrap();
    let refused = [
        // A state outside the two.
        format!("UPDATE task_plans SET state = 'discarded' WHERE id = {plan}"),
        // A published plan needs its approval and publication time.
        format!("UPDATE task_plans SET state = 'published', published_at = 1 WHERE id = {plan}"),
        // Exactly one author.
        format!("UPDATE task_plans SET author_human = 'ana' WHERE id = {plan}"),
        "INSERT INTO task_plans (name, author_agent_id, created_at, updated_at) VALUES ('x', 99, 0, 0)".to_owned(),
        // A draft task of no plan, or with an unknown kind.
        "INSERT INTO task_plan_draft_tasks (plan_id, key, position, title, description, kind, created_at) VALUES (99, 'k', 1, 't', '', 'proposal', 0)".to_owned(),
        format!("INSERT INTO task_plan_draft_tasks (plan_id, key, position, title, description, kind, created_at) VALUES ({plan}, 'k', 1, 't', '', 'chore', 0)"),
        // Two parents.
        format!("INSERT INTO task_plan_draft_tasks (plan_id, key, position, title, description, kind, parent_key, parent_task_number, created_at) VALUES ({plan}, 'k', 1, 't', '', 'proposal', 'a', 1, 0)"),
        // A link of no plan.
        "INSERT INTO task_plan_tasks (plan_id, task_number, key, created_at) VALUES (99, 1, 'a', 0)".to_owned(),
    ];
    for sql in refused {
        assert!(exec(store, &sql).await.is_err(), "{sql}");
    }
    // A feature mark is 0 or 1.
    let feature = |key: &str, position: u32, value: u32| {
        format!(
            "INSERT INTO task_plan_draft_tasks (plan_id, key, position, title, description, kind, feature, created_at) VALUES ({plan}, '{key}', {position}, 't', '', 'proposal', {value}, 0)"
        )
    };
    let error = exec(store, &feature("two", 2, 2)).await.unwrap_err();
    assert!(
        error
            .to_string()
            .contains("task_plan_draft_tasks_feature_flag"),
        "{error}"
    );
    exec(store, &feature("one", 2, 1)).await.unwrap();
    let need = format!(
        "INSERT INTO task_plan_draft_tasks (id, plan_id, key, position, title, description, kind, created_at) VALUES (50, {plan}, 'k', 1, 't', '', 'proposal', 0)"
    );
    exec(store, &need).await.unwrap();
    // A need names a key or a task, never both and never neither.
    for values in ["'a', 1", "NULL, NULL"] {
        let sql = format!(
            "INSERT INTO task_plan_draft_needs (draft_task_id, position, needs_key, needs_task_number) VALUES (50, 1, {values})"
        );
        assert!(exec(store, &sql).await.is_err(), "{sql}");
    }
}
