#![cfg(test)]

use fold_core::events::types;
use fold_core::{
    EventActor, NewEvent, ProposalId, Role, TaskId, TaskStatus, Timestamp, WorkerState,
};
use fold_store::Store;
use fold_store::agents::{self, NewWorkerProcess};

use crate::common::{count, exec, open};

const ROWS: &str = "
INSERT INTO agents (id, name, created_at) VALUES (1, 'web-lead', 0), (2, 'author', 0);
INSERT INTO workers (id, agent_id, name, created_at) VALUES (2, 2, 'author', 0);
INSERT INTO labels (id, name, color, created_at) VALUES (11, 'ui', 'sage', 0), (12, 'server', 'sage', 0);
INSERT INTO areas (id, name, label_id, created_by, created_at) VALUES (11, 'web', 11, 'main', 0);
INSERT INTO tasks (id, number, title, created_by, created_at, updated_at, status) VALUES (1, 1, 'one', 'fold', 0, 0, 'todo'), (2, 2, 'two', 'fold', 0, 0, 'done'), (3, 3, 'three', 'fold', 0, 0, 'in_progress'), (4, 4, 'four', 'fold', 0, 0, 'backlog'), (5, 5, 'five', 'fold', 0, 0, 'review');
UPDATE tasks SET archived_at = 1 WHERE number = 4;
INSERT INTO task_labels (task_id, label_id) VALUES (1, 11), (2, 11), (3, 11), (4, 11), (5, 12);
INSERT INTO revisions (id, number, hash, tree_hash, created_at) VALUES (1, 1, 'h1', 't1', 0);
INSERT INTO proposals (id, number, task_id, author_worker_id, title, created_at, updated_at) VALUES (1, 1, 3, 2, 'draw', 0, 0), (2, 2, 5, 2, 'serve', 0, 0);
";

async fn seeded() -> (tempfile::TempDir, Store, i64) {
    let (dir, _paths, store) = open().await;
    for statement in ROWS.lines().filter(|line| !line.is_empty()) {
        exec(&store, statement).await.unwrap();
    }
    let id = store
        .write(async |tx| {
            agents::insert_worker_process(
                tx,
                &NewWorkerProcess {
                    agent_id: 1,
                    role: Role::AreaLead,
                    area_id: Some(11),
                    model: None,
                    session_id: "s-1",
                    started_by: "human:ana",
                    now: at(10),
                },
            )
            .await
        })
        .await
        .unwrap();
    (dir, store, id)
}

fn at(millis: i64) -> Timestamp {
    Timestamp::from_millis(millis).unwrap()
}

#[tokio::test]
async fn notes_are_kept_per_session_and_never_change() {
    let (_dir, store, _id) = seeded().await;
    assert_eq!(agents::latest_handoff(store.read(), 1).await.unwrap(), None);
    for (session, body, time) in [
        ("s-1", "first", 20),
        ("s-1", "second", 30),
        ("s-2", "third", 40),
    ] {
        store
            .write(async |tx| agents::insert_handoff(tx, 1, session, body, at(time)).await)
            .await
            .unwrap();
    }
    let latest = agents::latest_handoff(store.read(), 1)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(
        (latest.session_id.as_str(), latest.body.as_str()),
        ("s-2", "third")
    );
    assert_eq!(latest.created_at, at(40));
    let of_first = agents::session_handoff(store.read(), "s-1")
        .await
        .unwrap()
        .unwrap();
    assert_eq!(of_first.body, "second");
    assert_eq!(
        agents::session_handoff(store.read(), "s-9").await.unwrap(),
        None
    );
    let update = exec(&store, "UPDATE handoffs SET body = 'x'")
        .await
        .unwrap_err();
    assert!(update.to_string().contains("append-only"), "{update}");
    let delete = exec(&store, "DELETE FROM handoffs").await.unwrap_err();
    assert!(delete.to_string().contains("append-only"), "{delete}");
    let empty = exec(
        &store,
        "INSERT INTO handoffs (agent_id, session_id, body, created_at) VALUES (1, 's-1', '', 0)",
    )
    .await
    .unwrap_err();
    assert!(
        empty.to_string().contains("handoffs_body_present"),
        "{empty}"
    );
    assert_eq!(count(&store, "SELECT COUNT(*) FROM handoffs").await, 3);
}

#[tokio::test]
async fn a_session_is_asked_once_and_a_refresh_starts_a_new_one() {
    let (_dir, store, id) = seeded().await;
    assert_eq!(agents::handoff_asked(store.read(), id).await.unwrap(), None);
    let first = store
        .write(async |tx| agents::set_handoff_asked(tx, id, 4, at(20)).await)
        .await
        .unwrap();
    let again = store
        .write(async |tx| agents::set_handoff_asked(tx, id, 6, at(30)).await)
        .await
        .unwrap();
    assert!(first && !again);
    assert_eq!(
        agents::handoff_asked(store.read(), id).await.unwrap(),
        Some(4)
    );
    exec(&store, "UPDATE worker_processes SET context_tokens = 700000, pid = 9, state = 'idle', idle_since = 25")
        .await
        .unwrap();
    store
        .write(async |tx| agents::refresh_session(tx, id, "s-2", at(50)).await)
        .await
        .unwrap();
    let mut conn = store.read().acquire().await.unwrap();
    let row =
        agents::find_worker_process(&mut conn, &fold_core::AgentName::parse("web-lead").unwrap())
            .await
            .unwrap()
            .unwrap();
    drop(conn);
    assert_eq!(row.session_id, "s-2");
    assert_eq!(row.state, WorkerState::Starting);
    assert_eq!(row.started_at, at(50));
    assert_eq!(
        (row.context_tokens, row.pid, row.idle_since),
        (0, None, None)
    );
    assert_eq!(agents::handoff_asked(store.read(), id).await.unwrap(), None);
    let session = exec(
        &store,
        "UPDATE worker_processes SET session_id = 's-3', state = 'idle'",
    )
    .await
    .unwrap_err();
    assert!(
        session.to_string().contains("worker_processes_fixed"),
        "{session}"
    );
    let role = exec(
        &store,
        "UPDATE worker_processes SET role = 'review_lead', area_id = NULL",
    )
    .await
    .unwrap_err();
    assert!(
        role.to_string().contains("worker_processes_fixed"),
        "{role}"
    );
}

#[tokio::test]
async fn the_summary_reads_the_open_tasks_and_proposals_of_a_label() {
    let (_dir, store, _id) = seeded().await;
    let mut conn = store.read().acquire().await.unwrap();
    let (tasks, total) = agents::open_area_tasks(&mut conn, Some(11), 20)
        .await
        .unwrap();
    assert_eq!(total, 2, "done and archived tasks are not open");
    let ids: Vec<(TaskId, TaskStatus)> = tasks.iter().map(|task| (task.id, task.status)).collect();
    assert_eq!(
        ids,
        [
            (TaskId::from_number(1).unwrap(), TaskStatus::Todo),
            (TaskId::from_number(3).unwrap(), TaskStatus::InProgress)
        ]
    );
    assert_eq!(tasks[0].title, "one");
    let (first, all) = agents::open_area_tasks(&mut conn, None, 1).await.unwrap();
    assert_eq!((first.len(), all), (1, 3));
    let (proposals, total) = agents::open_area_proposals(&mut conn, Some(11), 20)
        .await
        .unwrap();
    assert_eq!(total, 1);
    assert_eq!(proposals[0].id, ProposalId::from_number(1).unwrap());
    assert_eq!(proposals[0].task, TaskId::from_number(3).unwrap());
    assert_eq!(proposals[0].title, "draw");
    let (every, total) = agents::open_area_proposals(&mut conn, None, 20)
        .await
        .unwrap();
    assert_eq!((every.len(), total), (2, 2));
}

#[tokio::test]
async fn each_left_session_is_kept_in_order_with_its_reason() {
    let (_dir, store, id) = seeded().await;
    assert!(
        agents::previous_sessions(store.read())
            .await
            .unwrap()
            .is_empty()
    );
    for (reason, session, time) in [
        (agents::SessionEnd::Handoff, "s-2", 20),
        (agents::SessionEnd::Requested, "s-3", 30),
    ] {
        store
            .write(async |tx| {
                agents::record_previous_session(tx, id, reason, at(time)).await?;
                agents::refresh_session(tx, id, session, at(time)).await
            })
            .await
            .unwrap();
    }
    let lead = fold_core::AgentName::parse("web-lead").unwrap();
    let sessions = agents::previous_sessions(store.read()).await.unwrap();
    let kept: Vec<(&str, agents::SessionEnd, Timestamp)> = sessions[&lead]
        .iter()
        .map(|row| (row.session_id.as_str(), row.reason, row.ended_at))
        .collect();
    assert_eq!(
        kept,
        [
            ("s-1", agents::SessionEnd::Handoff, at(20)),
            ("s-2", agents::SessionEnd::Requested, at(30))
        ]
    );
    fold_store::testing::assert_append_only(&store, "worker_previous_sessions").await;
}

#[tokio::test]
async fn the_interactive_main_keeps_notes_without_a_worker_process() {
    let (_dir, _paths, store) = open().await;
    exec(
        &store,
        "INSERT INTO agents (id, name, created_at) VALUES (3, 'main', 0)",
    )
    .await
    .unwrap();
    assert_eq!(agents::latest_handoff(store.read(), 3).await.unwrap(), None);
    for (session, body, time) in [("claude-1", "plan one", 20), ("claude-2", "plan two", 40)] {
        store
            .write(async |tx| agents::insert_handoff(tx, 3, session, body, at(time)).await)
            .await
            .unwrap();
    }
    assert_eq!(
        count(&store, "SELECT COUNT(*) FROM worker_processes").await,
        0
    );
    let latest = agents::latest_handoff(store.read(), 3)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(
        (
            latest.session_id.as_str(),
            latest.body.as_str(),
            latest.created_at
        ),
        ("claude-2", "plan two", at(40))
    );
    let older = agents::session_handoff(store.read(), "claude-1")
        .await
        .unwrap()
        .unwrap();
    assert_eq!(older.body, "plan one");
    let all = agents::latest_handoffs(store.read()).await.unwrap();
    assert_eq!(all.len(), 1);
    assert_eq!(all[0].0.as_str(), "main");
}

async fn append_events(store: &Store, events: &[(fold_core::EventType, &str, i64)]) {
    store
        .write(async |tx| {
            for (event_type, actor, time) in events {
                let event = NewEvent::new(*event_type, EventActor::parse(actor).unwrap()).unwrap();
                fold_store::events::append(tx, &event, at(*time)).await?;
            }
            Ok::<_, fold_store::StoreError>(())
        })
        .await
        .unwrap();
}

const KINDS: [fold_core::EventType; 3] = [
    types::TASK_CREATED,
    types::TASK_UPDATED,
    types::TASK_ARCHIVED,
];

async fn changes(store: &Store, after: Option<i64>, limit: usize) -> Vec<(String, String)> {
    let main = fold_core::AgentName::parse("main").unwrap();
    fold_store::events::handoff_changes_after(store.read(), &main, &KINDS, after.map(at), limit)
        .await
        .unwrap()
        .into_iter()
        .map(|event| {
            (
                event.event_type.as_str().to_owned(),
                event.actor.as_str().to_owned(),
            )
        })
        .collect()
}

#[tokio::test]
async fn the_changes_of_main_or_a_human_after_a_time_are_read_by_type_oldest_first() {
    let (_dir, _paths, store) = open().await;
    append_events(
        &store,
        &[
            (types::TASK_CREATED, "main", 10),
            (types::TASK_UPDATED, "human:ana", 20),
            (types::MESSAGE_SENT, "main", 25),
            (types::TASK_ARCHIVED, "backend", 30),
            (types::TASK_ARCHIVED, "mainframe", 30),
            (types::TASK_ARCHIVED, "fold", 30),
            (types::TASK_UPDATED, "main/ui", 40),
        ],
    )
    .await;
    let pair = |event_type: &str, actor: &str| (event_type.to_owned(), actor.to_owned());
    assert_eq!(
        changes(&store, None, 10).await,
        [
            pair("task.created", "main"),
            pair("task.updated", "human:ana"),
            pair("task.updated", "main/ui"),
        ]
    );
    assert_eq!(
        changes(&store, Some(10), 10).await,
        [
            pair("task.updated", "human:ana"),
            pair("task.updated", "main/ui")
        ],
        "a change at the given time is not after it"
    );
    assert_eq!(changes(&store, Some(40), 10).await, []);
    assert_eq!(
        changes(&store, None, 1).await,
        [pair("task.created", "main")]
    );
}

#[tokio::test]
async fn changes_of_other_agents_never_fill_the_page_before_a_change_of_main() {
    let (_dir, _paths, store) = open().await;
    let mut events: Vec<_> = (0..fold_store::events::MAX_PAGE + 5)
        .map(|_| (types::TASK_UPDATED, "backend", 20))
        .collect();
    events.push((types::TASK_CREATED, "human:ana", 30));
    append_events(&store, &events).await;
    assert_eq!(
        changes(&store, Some(10), fold_store::events::MAX_PAGE).await,
        [("task.created".to_owned(), "human:ana".to_owned())]
    );
}

#[tokio::test]
async fn a_later_commit_with_an_earlier_clock_never_hides_a_change_after_the_time() {
    let (_dir, _paths, store) = open().await;
    append_events(
        &store,
        &[
            (types::TASK_CREATED, "human:ana", 30),
            (types::TASK_UPDATED, "fold", 5),
            (types::TASK_UPDATED, "main", 8),
            (types::TASK_ARCHIVED, "main", 31),
        ],
    )
    .await;
    assert_eq!(
        changes(&store, Some(10), 10).await,
        [
            ("task.created".to_owned(), "human:ana".to_owned()),
            ("task.archived".to_owned(), "main".to_owned()),
        ]
    );
}
