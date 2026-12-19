use crate::common::{count, exec, open};
use fold_store::Store;
use fold_store::testing::assert_append_only;
use tempfile::TempDir;

/// Agent `frontend` with main worker id 1, and message `m-1` from it that starts its own thread.
#[cfg(test)]
struct Seeded {
    _dir: TempDir,
    store: Store,
}

#[cfg(test)]
impl Seeded {
    fn store(&self) -> &Store {
        &self.store
    }
}

#[cfg(test)]
async fn seeded() -> Seeded {
    let (dir, _paths, store) = open().await;
    let project = Seeded { _dir: dir, store };
    for sql in [
        "INSERT INTO agents (id, name, created_at) VALUES (1, 'frontend', 0)",
        "INSERT INTO workers (id, agent_id, name, created_at) VALUES (1, 1, 'frontend', 0)",
        "INSERT INTO messages (id, number, thread_id, sender_kind, sender_worker_id, body, created_at)
         VALUES (1, 1, 1, 'worker', 1, 'hello', 0)",
    ] {
        exec(project.store(), sql).await.unwrap();
    }
    project
}

#[cfg(test)]
async fn message(store: &Store, number: u32, sender: &str) -> Result<(), String> {
    let (kind, worker, human) = match sender {
        "worker" => ("worker", "1", "NULL"),
        "worker-without-id" => ("worker", "NULL", "NULL"),
        "worker-with-human" => ("worker", "1", "'tanim'"),
        "human" => ("human", "NULL", "'tanim'"),
        "human-without-name" => ("human", "NULL", "NULL"),
        "human-with-worker" => ("human", "1", "'tanim'"),
        "fold" => ("fold", "NULL", "NULL"),
        "fold-with-worker" => ("fold", "1", "NULL"),
        "fold-with-human" => ("fold", "NULL", "'tanim'"),
        _ => ("nobody", "NULL", "NULL"),
    };
    exec(
        store,
        &format!(
            "INSERT INTO messages (number, thread_id, reply_to, sender_kind, sender_worker_id, sender_human, body, created_at)
             VALUES ({number}, 1, 1, '{kind}', {worker}, {human}, 'text', 0)"
        ),
    )
    .await
    .map_err(|error| error.constraint().unwrap_or_else(|| error.to_string()))
}

#[tokio::test]
async fn a_thread_root_names_itself_as_its_thread() {
    let project = seeded().await;
    assert_eq!(
        count(
            project.store(),
            "SELECT COUNT(*) FROM messages WHERE number = 1 AND thread_id = 1 AND reply_to IS NULL"
        )
        .await,
        1
    );
    let error = exec(
        project.store(),
        "INSERT INTO messages (number, thread_id, sender_kind, body, created_at) VALUES (2, 9, 'fold', 'x', 0)",
    )
    .await
    .unwrap_err();
    assert!(error.to_string().contains("FOREIGN KEY"), "{error}");
}

#[tokio::test]
async fn main_receipts_bind_sender_and_worker_and_only_a_direct_reply_settles_a_send() {
    let project = seeded().await;
    let store = project.store();
    for sql in [
        "INSERT INTO messages (id,number,thread_id,sender_kind,sender_human,body,created_at)
         VALUES (2,2,2,'human','ana','question',0),(3,3,3,'human','ana','another question',0)",
        "INSERT INTO message_recipients (message_id,worker_id,addressed_as,acked_at)
         VALUES (2,1,'agent',1),(3,1,'agent',1)",
    ] {
        exec(store, sql).await.unwrap();
    }
    let receipt = "INSERT INTO main_conversations (human,submission_id,message_number) VALUES ('ana','first',2)";
    assert!(exec(store, receipt).await.is_err(), "not the main agent");
    exec(
        store,
        "INSERT INTO agent_tags (agent_id,tag,created_at) VALUES (1,'main',0)",
    )
    .await
    .unwrap();
    assert!(exec(store, "INSERT INTO main_conversations (human,submission_id,message_number) VALUES ('bob','first',2)").await.is_err());
    exec(store, receipt).await.unwrap();
    assert!(exec(store, "INSERT INTO main_conversations (human,submission_id,message_number) VALUES ('ana','first',3)").await.is_err());
    assert_append_only(store, "main_conversations").await;
    for sql in [
        "INSERT INTO messages (id,number,thread_id,reply_to,sender_kind,sender_worker_id,body,created_at)
         VALUES (4,4,2,2,'worker',1,'reply for Bob',2)",
        "INSERT INTO message_recipients (message_id,human,addressed_as) VALUES (4,'bob','human')",
    ] {
        exec(store, sql).await.unwrap();
    }
    assert_eq!(
        fold_store::messages::pending_main_count(store.read())
            .await
            .unwrap(),
        1
    );
    exec(
        store,
        "INSERT INTO message_recipients (message_id,human,addressed_as) VALUES (4,'ana','human')",
    )
    .await
    .unwrap();
    assert_eq!(
        fold_store::messages::pending_main_count(store.read())
            .await
            .unwrap(),
        0
    );
}

#[tokio::test]
async fn messages_refuse_update_and_delete() {
    let project = seeded().await;
    assert_append_only(project.store(), "messages").await;
    for sql in [
        "UPDATE messages SET body = 'edited' WHERE number = 1",
        "DELETE FROM messages WHERE number = 1",
    ] {
        let error = exec(project.store(), sql).await.unwrap_err();
        assert!(
            error.to_string().contains("messages is append-only"),
            "{error}"
        );
    }
    assert_eq!(
        count(
            project.store(),
            "SELECT COUNT(*) FROM messages WHERE body = 'hello'"
        )
        .await,
        1
    );
}

#[tokio::test]
async fn no_reply_defaults_to_0_takes_only_0_or_1_and_never_changes() {
    let project = seeded().await;
    assert_eq!(
        count(
            project.store(),
            "SELECT COUNT(*) FROM messages WHERE number = 1 AND no_reply = 0"
        )
        .await,
        1
    );
    exec(
        project.store(),
        "INSERT INTO messages (number, thread_id, sender_kind, sender_worker_id, body, created_at, no_reply)
         VALUES (2, 1, 'worker', 1, 'noted', 0, 1)",
    )
    .await
    .unwrap();
    let error = exec(
        project.store(),
        "INSERT INTO messages (number, thread_id, sender_kind, sender_worker_id, body, created_at, no_reply)
         VALUES (3, 1, 'worker', 1, 'x', 0, 2)",
    )
    .await
    .unwrap_err();
    assert!(
        error.to_string().contains("messages_no_reply_values"),
        "{error}"
    );
    for sql in [
        "UPDATE messages SET no_reply = 0 WHERE number = 2",
        "DELETE FROM messages WHERE number = 2",
    ] {
        let error = exec(project.store(), sql).await.unwrap_err();
        assert!(
            error.to_string().contains("messages is append-only"),
            "{error}"
        );
    }
    assert_eq!(
        count(
            project.store(),
            "SELECT COUNT(*) FROM messages WHERE number = 2 AND no_reply = 1"
        )
        .await,
        1
    );
}

#[tokio::test]
async fn the_sender_check_keeps_exactly_the_column_its_kind_needs() {
    let project = seeded().await;
    let store = project.store();
    let mut number = 2;
    for accepted in ["worker", "human", "fold"] {
        assert_eq!(message(store, number, accepted).await, Ok(()), "{accepted}");
        number += 1;
    }
    for refused in [
        "worker-without-id",
        "worker-with-human",
        "human-without-name",
        "human-with-worker",
        "fold-with-worker",
        "fold-with-human",
    ] {
        assert_eq!(
            message(store, number, refused).await,
            Err("messages_sender_matches_kind".to_owned()),
            "{refused}"
        );
    }
    assert_eq!(
        message(store, number, "nobody").await,
        Err("messages_sender_kind_values".to_owned())
    );
}

#[tokio::test]
async fn a_recipient_row_has_exactly_one_target() {
    let project = seeded().await;
    let store = project.store();
    for (target, expected) in [
        ("1, 'tanim'", Err("message_recipients_exactly_one_target")),
        ("NULL, NULL", Err("message_recipients_exactly_one_target")),
        ("1, NULL", Ok(())),
        ("NULL, 'tanim'", Ok(())),
    ] {
        let result = exec(
            store,
            &format!(
                "INSERT INTO message_recipients (message_id, worker_id, human, addressed_as) VALUES (1, {target}, 'agent')"
            ),
        )
        .await
        .map_err(|error| error.constraint().unwrap_or_default());
        assert_eq!(result, expected.map_err(str::to_owned), "{target}");
    }
}

#[tokio::test]
async fn a_second_row_for_the_same_message_and_target_is_refused() {
    let project = seeded().await;
    let store = project.store();
    exec(
        store,
        "INSERT INTO message_recipients (message_id, worker_id, addressed_as) VALUES (1, 1, 'agent')",
    )
    .await
    .unwrap();
    exec(
        store,
        "INSERT INTO message_recipients (message_id, human, addressed_as) VALUES (1, 'tanim', 'human')",
    )
    .await
    .unwrap();
    for (sql, constraint) in [
        (
            "INSERT INTO message_recipients (message_id, worker_id, addressed_as) VALUES (1, 1, 'all')",
            "message_recipients.message_id, message_recipients.worker_id",
        ),
        (
            "INSERT INTO message_recipients (message_id, human, addressed_as) VALUES (1, 'tanim', 'humans')",
            "message_recipients.message_id, message_recipients.human",
        ),
    ] {
        let error = exec(store, sql).await.unwrap_err();
        assert!(error.unique_violation(), "{error}");
        assert_eq!(error.constraint().as_deref(), Some(constraint));
    }
    let error = exec(
        store,
        "INSERT INTO message_recipients (message_id, human, addressed_as) VALUES (1, 'ana', 'everyone')",
    )
    .await
    .unwrap_err();
    assert_eq!(
        error.constraint().as_deref(),
        Some("message_recipients_addressed_as_values")
    );
}

#[tokio::test]
async fn an_event_message_must_name_a_stored_message() {
    let project = seeded().await;
    let store = project.store();
    exec(
        store,
        "INSERT INTO events (type, actor, message_id, created_at) VALUES ('message.sent', 'frontend', 1, 0)",
    )
    .await
    .unwrap();
    let error = exec(
        store,
        "INSERT INTO events (type, actor, message_id, created_at) VALUES ('message.sent', 'frontend', 9, 0)",
    )
    .await
    .unwrap_err();
    assert!(error.to_string().contains("FOREIGN KEY"), "{error}");
    assert_eq!(
        count(
            store,
            "SELECT COUNT(*) FROM sqlite_master WHERE type = 'index' AND name = 'events_message'"
        )
        .await,
        1
    );
}

#[cfg(test)]
async fn close(store: &Store, message: i64) -> Result<(), String> {
    exec(
        store,
        &format!(
            "INSERT INTO message_ask_closures (message_id, reason, closed_by, created_at)
             VALUES ({message}, 'dismissed', 'human:ana', 0)"
        ),
    )
    .await
    .map_err(|error| error.to_string())
}

#[tokio::test]
async fn only_an_open_ask_that_no_worker_waits_on_takes_one_closure_that_never_changes() {
    let project = seeded().await;
    let store = project.store();
    for sql in [
        "INSERT INTO message_recipients (message_id, human, addressed_as) VALUES (1, 'ana', 'human')",
        "INSERT INTO messages (id, number, thread_id, sender_kind, sender_worker_id, body, created_at, asks_human)
         VALUES (2, 2, 2, 'worker', 1, 'which one?', 0, 1)",
        "INSERT INTO message_recipients (message_id, human, addressed_as) VALUES (2, 'ana', 'humans')",
        "INSERT INTO messages (id, number, thread_id, sender_kind, sender_worker_id, body, created_at, asks_human)
         VALUES (3, 3, 3, 'worker', 1, 'answered?', 0, 1)",
        "INSERT INTO message_recipients (message_id, human, addressed_as) VALUES (3, 'ana', 'human')",
        "INSERT INTO messages (id, number, thread_id, reply_to, sender_kind, sender_human, body, created_at)
         VALUES (4, 4, 3, 3, 'human', 'ana', 'yes', 0)",
        "INSERT INTO messages (id, number, thread_id, sender_kind, sender_worker_id, body, created_at)
         VALUES (5, 5, 5, 'worker', 1, 'Red or blue?', 0)",
        "INSERT INTO message_recipients (message_id, human, addressed_as) VALUES (5, 'ana', 'humans')",
        "INSERT INTO agents (id, name, created_at) VALUES (2, 'web-lead', 0)",
        "INSERT INTO worker_processes (id, agent_id, role, session_id, state, started_by, started_at)
         VALUES (1, 2, 'review_lead', 's-1', 'working', 'human:ana', 0)",
        "INSERT INTO worker_permission_questions (id, kind, worker_process_id, session_id, request_id, tool, input, created_at)
         VALUES (1, 'ask', 1, 's-1', 'r-1', 'AskUserQuestion', '{}', 0)",
        "INSERT INTO worker_question_messages (question_id, position, message_id) VALUES (1, 1, 5)",
    ] {
        exec(store, sql).await.unwrap();
    }
    let open = "SELECT COUNT(*) FROM open_human_questions";
    assert_eq!(count(store, open).await, 2, "m-2 and the worker's m-5");
    let not_open = close(store, 1).await.unwrap_err();
    assert!(
        not_open.contains("message_ask_closures_open_only"),
        "a report to a human is no ask: {not_open}"
    );
    let answered = close(store, 3).await.unwrap_err();
    assert!(
        answered.contains("message_ask_closures_open_only"),
        "a human's reply already closed m-3: {answered}"
    );
    let worker = close(store, 5).await.unwrap_err();
    assert!(
        worker.contains("message_ask_closures_not_worker_question"),
        "{worker}"
    );
    close(store, 2).await.unwrap();
    assert_eq!(count(store, open).await, 1, "only the worker's m-5 waits");
    let again = close(store, 2).await.unwrap_err();
    assert!(again.contains("message_ask_closures_open_only"), "{again}");
    let bad_flag = exec(
        store,
        "INSERT INTO messages (id, number, thread_id, sender_kind, sender_worker_id, body, created_at, asks_human)
         VALUES (6, 6, 6, 'worker', 1, 'x', 0, 2)",
    )
    .await
    .unwrap_err();
    assert_eq!(
        bad_flag.constraint().as_deref(),
        Some("messages_asks_human_flag")
    );
    assert_append_only(store, "message_ask_closures").await;
}

#[tokio::test]
async fn message_lines_name_a_version_of_the_message_proposal() {
    let project = seeded().await;
    let store = project.store();
    for sql in [
        "INSERT INTO tasks (id, number, title, created_by, created_at, updated_at) VALUES (1, 1, 'one', 'frontend', 0, 0)",
        "INSERT INTO revisions (id, number, hash, tree_hash, created_at) VALUES (1, 1, 'h1', 't1', 0)",
        "INSERT INTO workspaces (id, number, task_id, worker_id, kind, path, base_revision_id, state, created_at) VALUES (1, 1, 1, 1, 'task', 'ws/t-1', 1, 'active', 0)",
        "INSERT INTO changesets (id, number, workspace_id, task_id, base_revision_id, tree_hash, message, created_by, created_at) VALUES (1, 1, 1, 1, 1, 't2', 'm', 'frontend', 0)",
        "INSERT INTO proposals (id, number, task_id, author_worker_id, title, created_at, updated_at) VALUES (1, 1, 1, 1, 'p', 0, 0)",
        "INSERT INTO proposals (id, number, task_id, author_worker_id, title, state, close_reason, created_at, updated_at) VALUES (2, 2, 1, 1, 'q', 'closed', 'gone', 0, 0)",
        "INSERT INTO proposal_versions (id, proposal_id, version, base_revision_id, tree_hash, head_changeset_id, created_by, created_at) VALUES (1, 1, 1, 1, 't2', 1, 'frontend', 0), (2, 2, 1, 1, 't2', 1, 'frontend', 0)",
        "INSERT INTO messages (id, number, thread_id, sender_kind, sender_human, proposal_id, body, created_at) VALUES (2, 2, 2, 'human', 'tanim', 1, 'why', 0)",
    ] {
        exec(store, sql).await.unwrap();
    }
    let lines = |message: u32, version: u32, start: u32, end: u32| {
        format!(
            "INSERT INTO message_line_refs (message_id, version_id, path, side, start_line, end_line, excerpt, excerpt_cut)
             VALUES ({message}, {version}, 'a.rs', 'new', {start}, {end}, 'x', 0)"
        )
    };
    let other = exec(store, &lines(2, 2, 1, 1)).await.unwrap_err();
    assert!(
        other
            .to_string()
            .contains("message_line_refs_same_proposal"),
        "{other}"
    );
    let no_proposal = exec(store, &lines(1, 1, 1, 1)).await.unwrap_err();
    assert!(
        no_proposal
            .to_string()
            .contains("message_line_refs_same_proposal"),
        "{no_proposal}"
    );
    let backwards = exec(store, &lines(2, 1, 3, 2)).await.unwrap_err();
    assert_eq!(
        backwards.constraint().as_deref(),
        Some("message_line_refs_range_order")
    );
    exec(store, &lines(2, 1, 2, 3)).await.unwrap();
    assert_append_only(store, "message_line_refs").await;
}

#[test]
fn the_debug_form_of_message_lines_leaves_out_the_excerpt() {
    let lines = fold_store::messages::MessageLines {
        version: 2,
        path: "web/src/board.ts".to_owned(),
        side: fold_core::reviews::Side::New,
        start_line: 4,
        end_line: 5,
        excerpt: "const secret = 1;".to_owned(),
        excerpt_cut: false,
    };
    let debug = format!("{lines:?}");
    assert!(!debug.contains("secret"), "{debug}");
    assert!(debug.contains("web/src/board.ts"), "{debug}");
    assert!(debug.contains("excerpt_len: 17"), "{debug}");
}

#[tokio::test]
async fn a_row_that_waits_unread_before_the_forward_columns_never_starts_a_worker() {
    let dir = tempfile::tempdir().unwrap();
    let before = dir.path().join("before");
    std::fs::create_dir(&before).unwrap();
    let source = std::path::Path::new(concat!(env!("CARGO_MANIFEST_DIR"), "/migrations/project"));
    for entry in std::fs::read_dir(source).unwrap() {
        let name = entry.unwrap().file_name().into_string().unwrap();
        let version: u32 = name.split('_').next().unwrap().parse().unwrap();
        if name.ends_with(".sql") && version < 55 {
            std::fs::copy(source.join(&name), before.join(&name)).unwrap();
        }
    }
    let paths = fold_core::ProjectPaths::new(dir.path().join("project"));
    std::fs::create_dir_all(paths.db().parent().unwrap()).unwrap();
    let options = sqlx::sqlite::SqliteConnectOptions::new()
        .filename(paths.db())
        .create_if_missing(true)
        .foreign_keys(true);
    let mut conn = <sqlx::SqliteConnection as sqlx::Connection>::connect_with(&options)
        .await
        .unwrap();
    sqlx::migrate::Migrator::new(before.as_path())
        .await
        .unwrap()
        .run(&mut conn)
        .await
        .unwrap();
    for sql in [
        "INSERT INTO agents (id, name, created_at) VALUES (1, 'web-worker', 0)",
        "INSERT INTO workers (id, agent_id, name, created_at) VALUES (1, 1, 'web-worker', 0)",
        "INSERT INTO worker_processes (agent_id, role, session_id, state, started_by, started_at, stopped_at)
         VALUES (1, 'reviewer', '00000000-0000-4000-9000-000000000001', 'stopped', 'main', 0, 1)",
        "INSERT INTO messages (id, number, thread_id, sender_kind, sender_human, body, created_at)
         VALUES (1, 1, 1, 'human', 'tanim', 'old', 0), (2, 2, 2, 'human', 'tanim', 'read', 0)",
        "INSERT INTO message_recipients (message_id, worker_id, addressed_as, delivered_at) VALUES (1, 1, 'agent', NULL), (2, 1, 'agent', 5)",
    ] {
        sqlx::query(sqlx::AssertSqlSafe(sql))
            .execute(&mut conn)
            .await
            .unwrap();
    }
    <sqlx::SqliteConnection as sqlx::Connection>::close(conn)
        .await
        .unwrap();

    let store = Store::open_project(&paths).await.unwrap();
    assert!(
        fold_store::messages::owed_to_stopped(store.read(), None)
            .await
            .unwrap()
            .is_empty(),
        "the unread row of m-1 is settled"
    );
    assert_eq!(
        count(
            &store,
            "SELECT COUNT(*) FROM message_recipients WHERE forwarded_at IS NOT NULL AND forwarded_to IS NULL"
        )
        .await,
        1
    );
    for sql in [
        "INSERT INTO messages (id, number, thread_id, sender_kind, sender_human, body, created_at) VALUES (3, 3, 3, 'human', 'tanim', 'new', 9)",
        "INSERT INTO message_recipients (message_id, worker_id, addressed_as) VALUES (3, 1, 'agent')",
    ] {
        exec(&store, sql).await.unwrap();
    }
    let owed = fold_store::messages::owed_to_stopped(store.read(), None)
        .await
        .unwrap();
    assert_eq!(
        owed.iter()
            .map(|owed| owed.message.to_string())
            .collect::<Vec<_>>(),
        ["m-3"]
    );
}

#[tokio::test]
async fn a_human_acknowledges_only_their_own_rows_of_one_thread() {
    use fold_core::{HumanName, MessageId, Timestamp};
    use fold_store::{StoreError, messages};
    let project = seeded().await;
    for sql in [
        "INSERT INTO messages (id, number, thread_id, reply_to, sender_kind, sender_worker_id, body, created_at)
         VALUES (2, 2, 1, 1, 'worker', 1, 'more', 0), (3, 3, 3, NULL, 'worker', 1, 'other', 0)",
        "INSERT INTO message_recipients (message_id, worker_id, human, addressed_as) VALUES
         (1, NULL, 'tanim', 'human'), (1, NULL, 'ana', 'human'), (1, 1, NULL, 'worker'),
         (2, NULL, 'tanim', 'human'), (3, NULL, 'tanim', 'human')",
    ] {
        exec(project.store(), sql).await.unwrap();
    }
    let tanim = HumanName::parse("tanim").unwrap();
    let id = |number| MessageId::from_number(number).unwrap();
    let read = async |before: Option<MessageId>, at: i64| {
        project
            .store()
            .write(async |tx| {
                messages::acknowledge_human(
                    tx,
                    &tanim,
                    id(1),
                    before,
                    Timestamp::from_millis(at).unwrap(),
                )
                .await
            })
            .await
    };
    let first: Result<Vec<MessageId>, StoreError> = read(Some(id(2)), 10).await;
    assert_eq!(first.unwrap(), vec![id(1)]);
    assert_eq!(read(None, 20).await.unwrap(), vec![id(2)]);
    assert_eq!(read(None, 30).await.unwrap(), Vec::<MessageId>::new());
    assert_eq!(
        count(
            project.store(),
            "SELECT acked_at FROM message_recipients WHERE message_id = 1 AND human = 'tanim'"
        )
        .await,
        10
    );
    assert_eq!(
        count(
            project.store(),
            "SELECT acked_at FROM message_recipients WHERE message_id = 2 AND human = 'tanim'"
        )
        .await,
        20
    );
    assert_eq!(
        count(
            project.store(),
            "SELECT COUNT(*) FROM message_recipients
             WHERE acked_at IS NOT NULL AND (human IS NOT 'tanim' OR message_id = 3)"
        )
        .await,
        0,
        "another human's row, a worker's row and another thread stay unread"
    );
}

#[tokio::test]
async fn a_set_keeps_its_questions_and_a_reply_that_answers_one_set_leaves_the_other_open() {
    let project = seeded().await;
    let store = project.store();
    for sql in [
        "INSERT INTO messages (id, number, thread_id, sender_kind, sender_worker_id, body, created_at)
         VALUES (2, 2, 2, 'worker', 1, 'two sets', 0), (3, 3, 2, 'worker', 1, 'one more', 0)",
        "INSERT INTO message_recipients (message_id, human, addressed_as) VALUES (2, 'ana', 'humans'), (3, 'ana', 'humans')",
        "INSERT INTO message_questions (message_id, position, text, header) VALUES (2, 1, 'Connected?', NULL), (2, 2, 'Keys?', 'Keys'), (3, 1, 'Suite?', NULL)",
        "INSERT INTO message_question_choices (message_id, question, position, label) VALUES (2, 1, 1, 'Yes'), (2, 1, 2, 'Not yet')",
    ] {
        exec(store, sql).await.unwrap();
    }
    let open = "SELECT COUNT(*) FROM open_human_questions";
    assert_eq!(count(store, open).await, 2, "each set is an ask of its own");

    let choices = exec(
        store,
        "INSERT INTO message_choices (message_id, position, label) VALUES (2, 1, 'Red')",
    )
    .await
    .unwrap_err();
    assert!(
        choices
            .to_string()
            .contains("message_choices_not_questions"),
        "{choices}"
    );
    let orphan = exec(
        store,
        "INSERT INTO message_question_choices (message_id, question, position, label) VALUES (2, 3, 1, 'x')",
    )
    .await
    .unwrap_err();
    assert!(orphan.to_string().contains("FOREIGN KEY"), "{orphan}");

    // The human's reply in the thread answers m-3 only, so the older m-2 keeps waiting.
    for sql in [
        "INSERT INTO messages (id, number, thread_id, reply_to, sender_kind, sender_human, body, created_at)
         VALUES (4, 4, 2, 3, 'human', 'ana', 'Run it', 0)",
        "INSERT INTO message_answers (reply_id, ask_id, question, answer) VALUES (4, 3, 1, 'Run it')",
    ] {
        exec(store, sql).await.unwrap();
    }
    let waiting: Vec<i64> = sqlx::query_scalar("SELECT number FROM open_human_questions")
        .fetch_all(store.read())
        .await
        .unwrap();
    assert_eq!(waiting, [2]);
    let twice = exec(
        store,
        "INSERT INTO message_answers (reply_id, ask_id, question, answer) VALUES (4, 2, 1, 'Yes')",
    )
    .await
    .unwrap_err();
    assert!(
        twice
            .to_string()
            .contains("message_answers_reply_in_thread"),
        "a reply answers one ask: {twice}"
    );
    let from_agent = exec(
        store,
        "INSERT INTO message_answers (reply_id, ask_id, question, answer) VALUES (3, 2, 1, 'Yes')",
    )
    .await
    .unwrap_err();
    assert!(
        from_agent
            .to_string()
            .contains("message_answers_reply_in_thread"),
        "{from_agent}"
    );

    // A free reply in the thread answers no set: both sets keep waiting for their answers.
    exec(
        store,
        "INSERT INTO messages (id, number, thread_id, reply_to, sender_kind, sender_human, body, created_at)
         VALUES (5, 5, 2, 2, 'human', 'ana', 'all done', 0)",
    )
    .await
    .unwrap();
    assert_eq!(count(store, open).await, 1, "m-2 still waits");
    let again = exec(
        store,
        "INSERT INTO message_answers (reply_id, ask_id, question, answer) VALUES (5, 3, 1, 'No')",
    )
    .await
    .unwrap_err();
    assert!(
        again.to_string().contains("message_answers_once") || again.to_string().contains("UNIQUE"),
        "{again}"
    );
    let beyond = exec(
        store,
        "INSERT INTO message_answers (reply_id, ask_id, question, answer) VALUES (5, 2, 3, 'x')",
    )
    .await
    .unwrap_err();
    assert!(
        beyond
            .to_string()
            .contains("message_answers_question_of_ask"),
        "m-2 has two questions: {beyond}"
    );

    // The main agent answers for the user; a worker of an agent without the `main` tag cannot.
    for sql in [
        "INSERT INTO agents (id, name, created_at) VALUES (2, 'lead', 0)",
        "INSERT INTO agent_tags (agent_id, tag, created_at) VALUES (2, 'main', 0)",
        "INSERT INTO workers (id, agent_id, name, created_at) VALUES (2, 2, 'lead', 0)",
        "INSERT INTO messages (id, number, thread_id, reply_to, sender_kind, sender_worker_id, body, created_at)
         VALUES (6, 6, 2, 2, 'worker', 2, 'for the user', 0)",
        "INSERT INTO message_answers (reply_id, ask_id, question, answer) VALUES (6, 2, 1, 'Yes'), (6, 2, 2, 'Mock')",
    ] {
        exec(store, sql).await.unwrap();
    }
    assert_eq!(count(store, open).await, 0);

    // An ask marked answered takes no answers.
    for sql in [
        "INSERT INTO messages (id, number, thread_id, sender_kind, sender_worker_id, body, created_at)
         VALUES (7, 7, 7, 'worker', 1, 'ask', 0)",
        "INSERT INTO message_recipients (message_id, human, addressed_as) VALUES (7, 'ana', 'humans')",
        "INSERT INTO message_questions (message_id, position, text) VALUES (7, 1, 'Ready?')",
        "INSERT INTO message_ask_closures (message_id, reason, closed_by, created_at) VALUES (7, 'dismissed', 'human:ana', 0)",
        "INSERT INTO messages (id, number, thread_id, reply_to, sender_kind, sender_human, body, created_at)
         VALUES (8, 8, 7, 7, 'human', 'ana', 'Yes', 0)",
    ] {
        exec(store, sql).await.unwrap();
    }
    let closed = exec(
        store,
        "INSERT INTO message_answers (reply_id, ask_id, question, answer) VALUES (8, 7, 1, 'Yes')",
    )
    .await
    .unwrap_err();
    assert!(
        closed.to_string().contains("message_answers_open_only"),
        "{closed}"
    );
    for table in [
        "message_questions",
        "message_question_choices",
        "message_answers",
    ] {
        assert_append_only(store, table).await;
    }
}

#[tokio::test]
async fn a_no_reply_message_is_owed_to_a_stopped_agent_unless_it_holds_the_main_tag() {
    let (_dir, _paths, store) = open().await;
    for sql in [
        "INSERT INTO agents (id, name, created_at) VALUES (1, 'main', 0), (2, 'review-lead', 0), (3, 'backend', 0)",
        "INSERT INTO agent_tags (agent_id, tag, created_at) VALUES (1, 'main', 0)",
        "INSERT INTO workers (id, agent_id, name, created_at) VALUES (1, 1, 'main', 0), (2, 2, 'review-lead', 0), (3, 3, 'backend', 0)",
        "INSERT INTO worker_processes (agent_id, role, session_id, state, started_by, started_at, stopped_at) VALUES
         (1, 'main', '00000000-0000-4000-9000-000000000001', 'stopped', 'main', 0, 1),
         (2, 'review_lead', '00000000-0000-4000-9000-000000000002', 'stopped', 'main', 0, 1)",
        "INSERT INTO messages (id, number, thread_id, sender_kind, sender_worker_id, body, no_reply, created_at) VALUES
         (1, 1, 1, 'worker', 3, 'noted', 1, 2), (2, 2, 2, 'worker', 3, 'which checks?', 0, 3),
         (3, 3, 3, 'worker', 3, 'noted', 1, 4)",
        "INSERT INTO message_recipients (message_id, worker_id, addressed_as) VALUES (1, 1, 'agent'), (2, 1, 'agent'), (3, 2, 'agent')",
    ] {
        exec(&store, sql).await.unwrap();
    }
    let owed: Vec<(String, String)> = fold_store::messages::owed_to_stopped(store.read(), None)
        .await
        .unwrap()
        .iter()
        .map(|owed| (owed.agent.to_string(), owed.message.to_string()))
        .collect();
    assert_eq!(
        owed,
        [
            ("main".to_owned(), "m-2".to_owned()),
            ("review-lead".to_owned(), "m-3".to_owned()),
        ],
        "the no_reply m-1 waits in the main agent's digest, the plain m-2 is owed to the main agent and the no_reply m-3 to the review lead"
    );
}

/// Main with its worker, a person's message to main that main never answered, and one that main answered, sent before direct sends had a receipt.
#[cfg(test)]
const MAIN_THREADS: &str = "
INSERT INTO agents (id, name, created_at) VALUES (1, 'main', 0);
INSERT INTO agent_tags (agent_id, tag, created_at) VALUES (1, 'main', 0);
INSERT INTO workers (id, agent_id, name, created_at) VALUES (1, 1, 'main', 0);
INSERT INTO messages (id, number, thread_id, sender_kind, sender_human, body, created_at)
    VALUES (1, 1, 1, 'human', 'tanim', 'are you there?', 1), (2, 2, 2, 'human', 'tanim', 'plan it', 2);
INSERT INTO messages (id, number, thread_id, reply_to, sender_kind, sender_worker_id, body, created_at)
    VALUES (3, 3, 2, 2, 'worker', 1, 'planned', 3);
INSERT INTO message_recipients (message_id, worker_id, addressed_as) VALUES (1, 1, 'agent'), (2, 1, 'agent');
INSERT INTO message_recipients (message_id, human, addressed_as) VALUES (3, 'tanim', 'human');
";

#[tokio::test]
async fn messages_to_main_from_before_direct_sends_wait_for_no_reply() {
    use fold_core::{HumanName, MessageId};
    use fold_store::messages;

    let upgraded = crate::common::upgraded(116, MAIN_THREADS).await;
    let store = &upgraded.store;
    assert_eq!(messages::pending_main_count(store.read()).await.unwrap(), 0);
    let mut conn = store.read().acquire().await.unwrap();
    for number in [1, 2] {
        let thread = MessageId::from_number(number).unwrap();
        assert!(!messages::main_thread(&mut conn, thread).await.unwrap());
    }
    assert_eq!(
        messages::thread(&mut conn, MessageId::from_number(2).unwrap())
            .await
            .unwrap()
            .len(),
        2
    );
    drop(conn);

    // A send after the upgrade starts a conversation that waits for main.
    fold_store::testing::execute(
        store,
        "INSERT INTO messages (id, number, thread_id, sender_kind, sender_human, body, created_at)
             VALUES (4, 4, 4, 'human', 'tanim', 'and now?', 4);
         INSERT INTO message_recipients (message_id, worker_id, addressed_as) VALUES (4, 1, 'agent');",
    )
    .await;
    let human = HumanName::parse("tanim").unwrap();
    store
        .write(async |tx| {
            messages::record_main_receipt(tx, &human, "send-1", MessageId::from_number(4).unwrap())
                .await
        })
        .await
        .unwrap();
    assert_eq!(messages::pending_main_count(store.read()).await.unwrap(), 1);
}
