use std::path::Path;

use fold_core::policy::UserWords;
use fold_core::tasks::reopen::ReopenReason;
use fold_core::{AgentName, HumanName, ProjectPaths, TaskDescription, TaskId, TaskKind, TaskTitle};
use fold_store::agents;
use fold_store::tasks::completions::{self, CompletionKind};
use fold_store::tasks::reopens::{self, Reopener};
use fold_store::tasks::{self, NewTask};
use fold_store::testing::{TestProject, assert_append_only};
use fold_store::{Store, StoreError};
use sqlx::sqlite::{SqliteConnectOptions, SqliteConnection};
use sqlx::{Connection, Row};

#[cfg(test)]
fn id(number: u32) -> TaskId {
    TaskId::from_number(number).unwrap()
}

#[cfg(test)]
fn ana() -> HumanName {
    HumanName::parse("ana").unwrap()
}

/// A project with T-1 and T-3 of kind `human`, T-2 of kind `proposal` and the agent `main`, whose row id it returns.
#[cfg(test)]
async fn setup() -> (TestProject, i64) {
    let project = TestProject::new().await;
    let now = project.now();
    let title = TaskTitle::parse("task").unwrap();
    let description = TaskDescription::new("body");
    let agent = project
        .store()
        .write(async |tx| {
            for (number, kind) in [
                (1, TaskKind::Human),
                (2, TaskKind::Proposal),
                (3, TaskKind::Human),
            ] {
                tasks::insert(
                    tx,
                    &NewTask {
                        number: id(number),
                        title: &title,
                        description: &description,
                        created_by: "human:ana",
                        kind,
                        now,
                    },
                )
                .await?;
            }
            agents::insert_agent(tx, &AgentName::parse("main").unwrap(), now).await
        })
        .await
        .unwrap();
    (project, agent)
}

#[cfg(test)]
async fn complete(
    project: &TestProject,
    task: u32,
    kind: CompletionKind,
) -> Result<(), StoreError> {
    let now = project.now();
    project
        .store()
        .write(async |tx| completions::insert(tx, id(task), kind, None, now).await)
        .await
}

#[cfg(test)]
async fn reopen(project: &TestProject, task: u32, by: Reopener<'_>) -> Result<(), StoreError> {
    reopen_with(project, task, by, None).await
}

#[cfg(test)]
async fn reopen_with(
    project: &TestProject,
    task: u32,
    by: Reopener<'_>,
    reason: Option<&ReopenReason>,
) -> Result<(), StoreError> {
    let now = project.now();
    project
        .store()
        .write(async |tx| reopens::insert(tx, id(task), by, reason, now).await)
        .await
}

#[cfg(test)]
fn reason() -> ReopenReason {
    ReopenReason {
        defect: "the page drops a row".to_owned(),
        how_found: "a user report".to_owned(),
        evidence: "test rows::keeps_all fails".to_owned(),
    }
}

#[cfg(test)]
async fn completed(store: &Store, task: u32) -> bool {
    let mut conn = store.read().acquire().await.unwrap();
    tasks::load_facts(&mut conn, &[id(task)]).await.unwrap()[0]
        .facts
        .completed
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

#[tokio::test]
async fn a_reopen_opens_a_done_human_task_and_a_new_completion_closes_it() {
    let (project, agent) = setup().await;
    let store = project.store();
    assert!(!completed(store, 1).await);
    complete(&project, 1, CompletionKind::Human).await.unwrap();
    assert!(completed(store, 1).await);
    let board = tasks::board_snapshot(store.read()).await.unwrap();
    assert_eq!(board.completions.get(&id(1)), Some(&project.now()));

    reopen(&project, 1, Reopener::Human(&ana())).await.unwrap();
    assert!(!completed(store, 1).await);
    let board = tasks::board_snapshot(store.read()).await.unwrap();
    assert_eq!(board.completions.get(&id(1)), None);

    complete(&project, 1, CompletionKind::Human).await.unwrap();
    assert!(completed(store, 1).await);
    let words = UserWords::parse("T-1 is not done yet, open it again").unwrap();
    reopen(
        &project,
        1,
        Reopener::Agent {
            id: agent,
            words: &words,
        },
    )
    .await
    .unwrap();
    assert!(!completed(store, 1).await);

    let rows: Vec<(Option<i64>, Option<String>, Option<String>)> = sqlx::query(
        "SELECT reopened_by_agent_id, reopened_by_human, user_words FROM task_reopens ORDER BY id",
    )
    .fetch_all(store.read())
    .await
    .unwrap()
    .iter()
    .map(|row| (row.get(0), row.get(1), row.get(2)))
    .collect();
    assert_eq!(
        rows,
        [
            (None, Some("ana".to_owned()), None),
            (Some(agent), None, Some(words.as_str().to_owned())),
        ]
    );
    let pairs: i64 = sqlx::query_scalar(
        "SELECT COUNT(*) FROM task_reopens r JOIN completions c ON c.id = r.completion_id
         WHERE c.task_id = r.task_id",
    )
    .fetch_one(store.read())
    .await
    .unwrap();
    assert_eq!(pairs, 2);
    assert!(!completed(store, 3).await, "another task stays open");
}

#[tokio::test]
async fn a_done_task_completes_only_once_before_a_reopen() {
    let (project, _) = setup().await;
    complete(&project, 1, CompletionKind::Human).await.unwrap();
    let twice = complete(&project, 1, CompletionKind::Human)
        .await
        .unwrap_err();
    assert!(
        twice.to_string().contains("completions_task_open"),
        "{twice}"
    );
    complete(&project, 2, CompletionKind::Children)
        .await
        .unwrap();
    let twice = complete(&project, 2, CompletionKind::Children)
        .await
        .unwrap_err();
    assert!(
        twice.to_string().contains("completions_task_open"),
        "{twice}"
    );
}

#[tokio::test]
async fn the_triggers_refuse_a_reopen_out_of_order() {
    let (project, agent) = setup().await;
    let store = project.store();

    let unknown = reopen(&project, 9, Reopener::Human(&ana()))
        .await
        .unwrap_err();
    assert!(matches!(unknown, StoreError::Invalid(_)), "{unknown}");
    let open = reopen(&project, 1, Reopener::Human(&ana()))
        .await
        .unwrap_err();
    assert!(matches!(open, StoreError::Invalid(_)), "{open}");

    complete(&project, 2, CompletionKind::Children)
        .await
        .unwrap();
    let proposal = reopen(&project, 2, Reopener::Human(&ana()))
        .await
        .unwrap_err();
    assert!(
        proposal.to_string().contains("task_reopens_code_reason"),
        "{proposal}"
    );

    complete(&project, 1, CompletionKind::Human).await.unwrap();
    reopen(&project, 1, Reopener::Human(&ana())).await.unwrap();
    complete(&project, 1, CompletionKind::Human).await.unwrap();
    complete(&project, 3, CompletionKind::Human).await.unwrap();
    let first = "(SELECT MIN(id) FROM completions WHERE task_id = 1)";
    let newest = "(SELECT MAX(id) FROM completions WHERE task_id = 1)";
    let other = "(SELECT id FROM completions WHERE task_id = 3)";
    for (completion, refusal) in [
        (first, "task_reopens_newest_completion"),
        (other, "task_reopens_newest_completion"),
    ] {
        let error = exec(
            store,
            &format!(
                "INSERT INTO task_reopens (task_id, completion_id, reopened_by_human, created_at)
                 VALUES (1, {completion}, 'ana', 1)"
            ),
        )
        .await
        .unwrap_err();
        assert!(error.to_string().contains(refusal), "{error}");
    }
    for (columns, values, constraint) in [
        (
            "reopened_by_agent_id",
            agent.to_string(),
            "task_reopens_agent_quotes_the_user",
        ),
        (
            "reopened_by_agent_id, reopened_by_human, user_words",
            format!("{agent}, 'ana', 'yes'"),
            "task_reopens_exactly_one_actor",
        ),
        (
            "user_words",
            "'yes'".to_owned(),
            "task_reopens_exactly_one_actor",
        ),
        (
            "reopened_by_human",
            "''".to_owned(),
            "task_reopens_human_present",
        ),
        (
            "reopened_by_agent_id, user_words",
            format!("{agent}, '  '"),
            "task_reopens_user_words_present",
        ),
    ] {
        let error = exec(
            store,
            &format!(
                "INSERT INTO task_reopens (task_id, completion_id, {columns}, created_at)
                 VALUES (1, {newest}, {values}, 1)"
            ),
        )
        .await
        .unwrap_err();
        assert_eq!(error.constraint().as_deref(), Some(constraint), "{error}");
    }
    reopen(&project, 1, Reopener::Human(&ana())).await.unwrap();
    let again = exec(
        store,
        &format!(
            "INSERT INTO task_reopens (task_id, completion_id, reopened_by_human, created_at)
             VALUES (1, {newest}, 'ana', 1)"
        ),
    )
    .await
    .unwrap_err();
    assert!(again.unique_violation(), "{again}");
    let count: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM task_reopens")
        .fetch_one(store.read())
        .await
        .unwrap();
    assert_eq!(count, 2);
}

#[tokio::test]
async fn a_reopen_of_a_code_task_stores_its_reason() {
    let (project, agent) = setup().await;
    let store = project.store();
    complete(&project, 2, CompletionKind::Children)
        .await
        .unwrap();
    reopen_with(&project, 2, Reopener::Human(&ana()), Some(&reason()))
        .await
        .unwrap();
    assert!(!completed(store, 2).await);

    complete(&project, 2, CompletionKind::Children)
        .await
        .unwrap();
    let words = UserWords::parse("T-2 still drops rows, open it again").unwrap();
    let by = Reopener::Agent {
        id: agent,
        words: &words,
    };
    reopen_with(&project, 2, by, Some(&reason())).await.unwrap();

    let rows: Vec<[Option<String>; 4]> = sqlx::query(
        "SELECT reopened_by_human, defect, how_found, evidence FROM task_reopens WHERE task_id = 2 ORDER BY id",
    )
    .fetch_all(store.read())
    .await
    .unwrap()
    .iter()
    .map(|row| [row.get(0), row.get(1), row.get(2), row.get(3)])
    .collect();
    let stored = |human: Option<&str>| {
        [
            human.map(str::to_owned),
            Some("the page drops a row".to_owned()),
            Some("a user report".to_owned()),
            Some("test rows::keeps_all fails".to_owned()),
        ]
    };
    assert_eq!(rows, [stored(Some("ana")), stored(None)]);

    complete(&project, 1, CompletionKind::Human).await.unwrap();
    reopen_with(&project, 1, Reopener::Human(&ana()), Some(&reason()))
        .await
        .unwrap();
}

#[tokio::test]
async fn a_reopen_of_a_code_task_without_its_whole_reason_is_refused() {
    let (project, _) = setup().await;
    let store = project.store();
    complete(&project, 2, CompletionKind::Children)
        .await
        .unwrap();
    let missing = reopen(&project, 2, Reopener::Human(&ana()))
        .await
        .unwrap_err();
    assert!(
        missing.to_string().contains("task_reopens_code_reason"),
        "{missing}"
    );
    complete(&project, 1, CompletionKind::Human).await.unwrap();
    let newest = "(SELECT MAX(id) FROM completions WHERE task_id = 1)";
    for (columns, values, refusal) in [
        ("defect", "'a'", "task_reopens_reason_whole"),
        ("defect, how_found", "'a', 'b'", "task_reopens_reason_whole"),
        (
            "how_found, evidence",
            "'b', 'c'",
            "task_reopens_reason_whole",
        ),
        ("evidence", "'c'", "task_reopens_reason_whole"),
    ] {
        let error = exec(
            store,
            &format!(
                "INSERT INTO task_reopens (task_id, completion_id, reopened_by_human, {columns}, created_at)
                 VALUES (1, {newest}, 'ana', {values}, 1)"
            ),
        )
        .await
        .unwrap_err();
        assert!(error.to_string().contains(refusal), "{columns}: {error}");
    }
    for (columns, constraint) in [
        ("'  ', 'b', 'c'", "task_reopens_defect_present"),
        ("'a', '', 'c'", "task_reopens_how_found_present"),
        ("'a', 'b', '   '", "task_reopens_evidence_present"),
    ] {
        let error = exec(
            store,
            &format!(
                "INSERT INTO task_reopens (task_id, completion_id, reopened_by_human, defect, how_found, evidence, created_at)
                 VALUES (1, {newest}, 'ana', {columns}, 1)"
            ),
        )
        .await
        .unwrap_err();
        assert_eq!(error.constraint().as_deref(), Some(constraint), "{error}");
    }
    let count: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM task_reopens")
        .fetch_one(store.read())
        .await
        .unwrap();
    assert_eq!(count, 0);
    assert!(completed(store, 2).await);
}

#[tokio::test]
async fn update_and_delete_on_task_reopens_and_completions_fail() {
    let (project, _) = setup().await;
    complete(&project, 1, CompletionKind::Human).await.unwrap();
    reopen(&project, 1, Reopener::Human(&ana())).await.unwrap();
    complete(&project, 2, CompletionKind::Children)
        .await
        .unwrap();
    reopen_with(&project, 2, Reopener::Human(&ana()), Some(&reason()))
        .await
        .unwrap();
    assert_append_only(project.store(), "task_reopens").await;
    assert_append_only(project.store(), "completions").await;
    for column in ["defect", "how_found", "evidence"] {
        let update = exec(
            project.store(),
            &format!("UPDATE task_reopens SET {column} = 'changed' WHERE task_id = 2"),
        )
        .await
        .unwrap_err();
        assert!(update.to_string().contains("append-only"), "{update}");
    }
}

/// The version of the migration that adds `task_reopens`, read from its file name.
#[cfg(test)]
fn reopens_version(source: &Path) -> u32 {
    std::fs::read_dir(source)
        .unwrap()
        .map(|entry| entry.unwrap().file_name().into_string().unwrap())
        .find(|name| name.ends_with("_task_reopens.sql"))
        .and_then(|name| {
            name.split('_')
                .next()
                .map(|version| version.parse().unwrap())
        })
        .unwrap()
}

#[tokio::test]
async fn completions_made_before_reopens_survive_the_rebuild() {
    let dir = tempfile::tempdir().unwrap();
    let before = dir.path().join("before");
    std::fs::create_dir(&before).unwrap();
    let source = Path::new(concat!(env!("CARGO_MANIFEST_DIR"), "/migrations/project"));
    let reopens = reopens_version(source);
    for entry in std::fs::read_dir(source).unwrap() {
        let name = entry.unwrap().file_name().into_string().unwrap();
        let version: u32 = name.split('_').next().unwrap().parse().unwrap();
        if name.ends_with(".sql") && version < reopens {
            std::fs::copy(source.join(&name), before.join(&name)).unwrap();
        }
    }
    let paths = ProjectPaths::new(dir.path().join("project"));
    std::fs::create_dir_all(paths.db().parent().unwrap()).unwrap();
    let options = SqliteConnectOptions::new()
        .filename(paths.db())
        .create_if_missing(true)
        .foreign_keys(true);
    let mut conn = SqliteConnection::connect_with(&options).await.unwrap();
    sqlx::migrate::Migrator::new(before.as_path())
        .await
        .unwrap()
        .run(&mut conn)
        .await
        .unwrap();
    for sql in [
        "INSERT INTO tasks (id, number, title, created_by, created_at, updated_at, kind) VALUES (1, 1, 'a', 'x', 0, 0, 'human'), (2, 2, 'b', 'x', 0, 0, 'no_proposal'), (3, 3, 'c', 'x', 0, 0, 'proposal')",
        "INSERT INTO completions (task_id, kind, integration_id, created_at) VALUES (2, 'check', NULL, 9), (1, 'human', NULL, 5), (3, 'children', NULL, 7)",
    ] {
        sqlx::query(sql).execute(&mut conn).await.unwrap();
    }
    conn.close().await.unwrap();

    let store = Store::open_project(&paths).await.unwrap();
    let rows: Vec<(i64, i64, String, i64)> =
        sqlx::query("SELECT id, task_id, kind, created_at FROM completions ORDER BY id")
            .fetch_all(store.read())
            .await
            .unwrap()
            .iter()
            .map(|row| (row.get(0), row.get(1), row.get(2), row.get(3)))
            .collect();
    assert_eq!(
        rows,
        [
            (1, 1, "human".to_owned(), 5),
            (2, 3, "children".to_owned(), 7),
            (3, 2, "check".to_owned(), 9),
        ]
    );
    let broken = sqlx::query("PRAGMA foreign_key_check")
        .fetch_all(store.read())
        .await
        .unwrap();
    assert!(broken.is_empty());
    for task in 1..=3 {
        assert!(completed(&store, task).await, "T-{task}");
    }
    assert_append_only(&store, "completions").await;
    let wrong = exec(
        &store,
        "INSERT INTO tasks (id, number, title, created_by, created_at, updated_at, kind) VALUES (4, 4, 'd', 'x', 0, 0, 'proposal')",
    )
    .await
    .and(exec(&store, "INSERT INTO completions (task_id, kind, created_at) VALUES (4, 'human', 1)").await)
    .unwrap_err();
    assert!(
        wrong.to_string().contains("completions_human_kind"),
        "{wrong}"
    );
    let reopened = exec(
        &store,
        "INSERT INTO task_reopens (task_id, completion_id, reopened_by_human, created_at) VALUES (1, 1, 'ana', 10)",
    )
    .await;
    assert!(reopened.is_ok(), "{reopened:?}");
    assert!(!completed(&store, 1).await);
}

#[tokio::test]
async fn the_reopens_of_a_task_list_newest_first_with_their_reasons() {
    let (project, agent) = setup().await;
    let store = project.store();
    assert!(
        reopens::list_for_task(store.read(), id(1))
            .await
            .unwrap()
            .is_empty(),
        "no reopen gives an empty list"
    );
    assert!(
        reopens::list_for_task(store.read(), id(9))
            .await
            .unwrap()
            .is_empty(),
        "an unknown task gives an empty list"
    );

    complete(&project, 1, CompletionKind::Human).await.unwrap();
    reopen(&project, 1, Reopener::Human(&ana())).await.unwrap();
    let first_time = project.now();
    let [human] = &reopens::list_for_task(store.read(), id(1)).await.unwrap()[..] else {
        panic!("one reopen expected");
    };
    assert_eq!(human.by, reopens::ReopenActor::Human(ana()));
    assert_eq!(human.by.label(), "human:ana");
    assert_eq!(human.created_at, first_time);
    assert_eq!(
        (&human.defect, &human.how_found, &human.evidence),
        (&None, &None, &None)
    );

    project
        .clock()
        .advance(std::time::Duration::from_secs(60))
        .unwrap();
    complete(&project, 1, CompletionKind::Human).await.unwrap();
    let words = UserWords::parse("T-1 is not done yet, open it again").unwrap();
    let by = Reopener::Agent {
        id: agent,
        words: &words,
    };
    reopen(&project, 1, by).await.unwrap();
    let listed = reopens::list_for_task(store.read(), id(1)).await.unwrap();
    assert_eq!(
        listed.iter().map(|r| r.by.label()).collect::<Vec<_>>(),
        ["main", "human:ana"]
    );
    assert!(listed[0].created_at > listed[1].created_at);
    assert_ne!(listed[0].completion_id, listed[1].completion_id);
}

#[tokio::test]
async fn a_reopen_of_a_code_task_lists_its_reason_and_other_tasks_stay_apart() {
    let (project, _) = setup().await;
    let store = project.store();
    complete(&project, 2, CompletionKind::Children)
        .await
        .unwrap();
    reopen_with(&project, 2, Reopener::Human(&ana()), Some(&reason()))
        .await
        .unwrap();
    complete(&project, 3, CompletionKind::Human).await.unwrap();
    reopen(&project, 3, Reopener::Human(&ana())).await.unwrap();

    let listed = reopens::list_for_task(store.read(), id(2)).await.unwrap();
    assert_eq!(listed.len(), 1);
    let reason = reason();
    assert_eq!(listed[0].defect.as_deref(), Some(reason.defect.as_str()));
    assert_eq!(
        listed[0].how_found.as_deref(),
        Some(reason.how_found.as_str())
    );
    assert_eq!(
        listed[0].evidence.as_deref(),
        Some(reason.evidence.as_str())
    );
    let other = reopens::list_for_task(store.read(), id(3)).await.unwrap();
    assert_eq!(other.len(), 1);
    assert_eq!(other[0].defect, None);
}

#[tokio::test]
async fn reopens_made_at_the_same_time_list_the_later_row_first() {
    let (project, agent) = setup().await;
    let store = project.store();
    complete(&project, 1, CompletionKind::Human).await.unwrap();
    reopen(&project, 1, Reopener::Human(&ana())).await.unwrap();
    complete(&project, 1, CompletionKind::Human).await.unwrap();
    let words = UserWords::parse("T-1 is not done yet, open it again").unwrap();
    let by = Reopener::Agent {
        id: agent,
        words: &words,
    };
    reopen(&project, 1, by).await.unwrap();
    let listed = reopens::list_for_task(store.read(), id(1)).await.unwrap();
    assert_eq!(listed[0].created_at, listed[1].created_at);
    assert_eq!(
        listed.iter().map(|r| r.by.label()).collect::<Vec<_>>(),
        ["main", "human:ana"]
    );
}
