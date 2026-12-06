#![cfg(test)]

use std::path::{Path, PathBuf};

use axum::http::{Method, StatusCode};
use fold_core::codes;
use serde_json::{Value, json};

use crate::common::acceptance::Harness;

async fn socket(
    h: &Harness,
    method: Method,
    route: &str,
    body: Option<&Value>,
) -> (StatusCode, Value) {
    h.socket(method, &format!("/api/v1/projects/demo/{route}"), body)
        .await
}

async fn reset(h: &Harness) -> (StatusCode, Value) {
    socket(h, Method::POST, "reset", None).await
}

/// The number of tasks on the board, as the web app reads it.
async fn board_tasks(h: &Harness) -> u64 {
    let (status, board) = socket(h, Method::GET, "board", None).await;
    assert_eq!(status, StatusCode::OK, "{board}");
    board["columns"]
        .as_array()
        .unwrap()
        .iter()
        .map(|column| column["total"].as_u64().unwrap())
        .sum()
}

/// The rows of `table` in the database file `db`, opened read-only as a person would open a backup.
async fn rows(db: &Path, query: &'static str) -> i64 {
    let options = sqlx::sqlite::SqliteConnectOptions::new()
        .filename(db)
        .read_only(true);
    let pool = sqlx::SqlitePool::connect_with(options).await.unwrap();
    let count = sqlx::query_scalar(query).fetch_one(&pool).await.unwrap();
    pool.close().await;
    count
}

/// The setup that a reset keeps: a remote and an account in the config, an exclude pattern, a shared folder and a role prompt.
fn write_setup(root: &Path) {
    let config = root.join(".fold/config.toml");
    let mut text = std::fs::read_to_string(&config).unwrap_or_default();
    text.push_str("account = \"work\"\n\n[remotes.origin]\nurl = \"/srv/remote.git\"\nbranch = \"main\"\npush_on_integrate = false\n");
    std::fs::write(&config, text).unwrap();
    std::fs::create_dir_all(root.join(".fold/roles")).unwrap();
    std::fs::write(
        root.join(".fold/roles/main.md"),
        "the project's own prompt\n",
    )
    .unwrap();
}

fn read(root: &Path, path: &str) -> String {
    std::fs::read_to_string(root.join(path)).unwrap()
}

/// Acceptance 82, a project reset keeps the setup: a human resets a project that has a task, a workspace, an excluded folder, a shared folder, a remote, an account and a role prompt. The project starts again from the folder with an empty board under the same slug, the old database, objects and workspace sit in a dated backup inside `.fold/` with their rows, and the config, the exclude patterns, the shared paths and the role prompt are byte for byte the same, so the next record still leaves the excluded folder out. The reset is refused while an integration runs, while the folder holds a change main does not record, while the stash holds an entry, and over HTTP from a browser session; a second reset in the same second gets its own backup and leaves the first one where it is.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn acceptance_82_a_project_reset_keeps_the_setup_and_backs_up_the_old_data() {
    let h = Harness::start().await;
    let root = PathBuf::from(h.root());
    write_setup(&root);
    std::fs::create_dir_all(root.join("design")).unwrap();
    std::fs::write(root.join("design/mock.png"), "png").unwrap();
    std::fs::create_dir_all(root.join("local")).unwrap();
    std::fs::write(root.join("local/notes.md"), "mine\n").unwrap();
    let (status, body) = socket(
        &h,
        Method::POST,
        "exclude",
        Some(&json!({"patterns": ["local/", "design/"]})),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    let (status, body) = socket(
        &h,
        Method::POST,
        "share",
        Some(&json!({"paths": ["design/"]})),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    let task = h.create_task("frontend", "Work").await;
    let work = h.start_work("frontend", &task).await;
    work.write(&[("src.txt", "code\n")]);
    assert_eq!(board_tasks(&h).await, 1);
    let setup: Vec<(&str, String)> = [
        ".fold/config.toml",
        ".fold/exclude",
        ".fold/shared",
        ".fold/roles/main.md",
    ]
    .into_iter()
    .map(|path| (path, read(&root, path)))
    .collect();
    let old = h.handle.clone();
    let old_tree = fold_store::workspaces::head(old.store.read())
        .await
        .unwrap()
        .unwrap()
        .tree_hash;

    // 1. Refused while an integration holds its turn, with nothing moved.
    let turn = old.integration.try_lock().unwrap();
    let (status, body) = reset(&h).await;
    assert_eq!(status, StatusCode::CONFLICT, "{body}");
    assert_eq!(body["error"]["code"], codes::INTEGRATION_RUNNING, "{body}");
    drop(turn);

    // 2. Refused while the folder holds a change main does not record.
    std::fs::write(root.join("draft.md"), "unrecorded\n").unwrap();
    let (status, body) = reset(&h).await;
    assert_eq!(status, StatusCode::CONFLICT, "{body}");
    assert_eq!(body["error"]["code"], codes::UNRECORDED_CHANGES, "{body}");
    assert_eq!(
        body["error"]["details"]["reason"], "folder_changes",
        "{body}"
    );

    // 3. Refused while the stash holds an entry, which the new project would not list.
    let (status, body) = socket(&h, Method::POST, "stash", None).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert!(!root.join("draft.md").exists());
    let (status, body) = reset(&h).await;
    assert_eq!(status, StatusCode::CONFLICT, "{body}");
    assert_eq!(
        body["error"]["details"]["reason"], "stash_entries",
        "{body}"
    );
    let (status, listed) = socket(&h, Method::GET, "stash", None).await;
    assert_eq!(status, StatusCode::OK, "{listed}");
    let newest = listed["entries"][0]["number"].as_i64().unwrap();
    let (status, body) = socket(
        &h,
        Method::DELETE,
        &format!("stash?entries=1&newest={newest}"),
        None,
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert!(
        old.store.read().acquire().await.is_ok(),
        "the project stays open"
    );

    // 4. The reset: an empty board under the same slug, the setup unchanged, the old data in the backup.
    let (status, body) = reset(&h).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    let backup = body["backup"].as_str().unwrap().to_owned();
    let revision = body["revision"].as_str().unwrap().to_owned();
    assert!(
        backup.starts_with(".fold/backup-") && backup.ends_with('Z'),
        "{body}"
    );
    for entry in ["fold.db", "objects", "ws", "index"] {
        assert!(
            body["moved"].as_array().unwrap().contains(&json!(entry)),
            "{entry}: {body}"
        );
    }
    for entry in [
        "config.toml",
        "exclude",
        "shared",
        "shared-excludes",
        "roles",
    ] {
        assert!(
            body["kept"].as_array().unwrap().contains(&json!(entry)),
            "{entry}: {body}"
        );
    }
    assert_eq!(body["git_sync"], true, "{body}");
    assert!(*old.bus.closing().borrow(), "the old handle closed");
    assert_eq!(board_tasks(&h).await, 0);
    for (path, text) in &setup {
        assert_eq!(&read(&root, path), text, "{path}");
    }
    let (status, body) = socket(&h, Method::GET, "exclude", None).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert!(
        body["patterns"]
            .as_array()
            .unwrap()
            .contains(&json!("local/")),
        "{body}"
    );
    let (_, shared) = socket(&h, Method::GET, "shared", None).await;
    assert_eq!(shared["shared"], json!(["design/"]), "{shared}");
    let backup_dir = root.join(&backup);
    assert_eq!(
        rows(&backup_dir.join("fold.db"), "SELECT count(*) FROM tasks").await,
        1
    );
    assert_eq!(
        rows(
            &backup_dir.join("fold.db"),
            "SELECT count(*) FROM workspaces"
        )
        .await,
        1
    );
    let workspace_dir = std::fs::read_dir(backup_dir.join("ws"))
        .unwrap()
        .next()
        .unwrap()
        .unwrap()
        .path();
    assert_eq!(
        std::fs::read_to_string(workspace_dir.join("src.txt")).unwrap(),
        "code\n"
    );
    assert!(!root.join(".fold/ws").exists());
    assert!(!root.join(".fold/reset-journal").exists());
    // The new project's main holds the folder less the excluded paths.
    let new = match h.state.projects.slot("demo") {
        Some(fold_daemon::projects::Slot::Open(handle)) => handle,
        other => panic!("the new project is open: {other:?}"),
    };
    let head = fold_store::workspaces::head(new.store.read())
        .await
        .unwrap()
        .unwrap();
    assert_eq!(head.number.to_string(), revision);
    assert_eq!(
        head.tree_hash, old_tree,
        "the new main holds the old main's tree"
    );
    drop(new);

    // A run of the garbage collection in the new project leaves the backup alone.
    let (status, body) = socket(&h, Method::POST, "gc", Some(&json!({"dry_run": false}))).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(
        rows(&backup_dir.join("fold.db"), "SELECT count(*) FROM tasks").await,
        1
    );
    assert_eq!(
        std::fs::read_to_string(workspace_dir.join("src.txt")).unwrap(),
        "code\n"
    );
    assert!(
        std::fs::read_dir(backup_dir.join("objects"))
            .unwrap()
            .count()
            > 0
    );

    // 5. A second reset in the same second gets its own backup; the first stays where it is, whole.
    let (status, body) = reset(&h).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body["backup"], format!("{backup}-2"), "{body}");
    assert!(
        body["kept"]
            .as_array()
            .unwrap()
            .contains(&json!(backup.trim_start_matches(".fold/"))),
        "{body}"
    );
    assert_eq!(
        rows(&backup_dir.join("fold.db"), "SELECT count(*) FROM tasks").await,
        1
    );

    // 6. Only a human resets, over the socket: a signed-in browser session gets no route.
    let (status, _) = h
        .http(Method::POST, "/api/v1/projects/demo/reset", None, "ana")
        .await;
    assert_eq!(status, StatusCode::NOT_FOUND);
}

/// A project without Git starts again from the folder's files: `r1` records them as the human's change, and no Git data is made.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn acceptance_82_a_project_without_git_starts_again_from_the_folder() {
    let source = tempfile::TempDir::new().unwrap();
    std::fs::write(source.path().join("README.md"), "# demo\n").unwrap();
    let (mut h, _) = Harness::start_initialized(source.path()).await;
    h.lead_the_work_area().await;
    let root = PathBuf::from(h.root());
    let task = h.create_task("frontend", "Work").await;
    h.start_work("frontend", &task).await;
    let old_tree = fold_store::workspaces::head(h.handle.store.read())
        .await
        .unwrap()
        .unwrap()
        .tree_hash;

    // A file main tracks that an ignore rule now matches would leave the new main, so the reset is refused.
    let patterns = json!({"patterns": ["README.md"]});
    let (status, body) = socket(&h, Method::POST, "exclude", Some(&patterns)).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    let (status, body) = reset(&h).await;
    assert_eq!(status, StatusCode::CONFLICT, "{body}");
    assert_eq!(
        body["error"]["details"]["reason"], "ignored_tracked",
        "{body}"
    );
    let (status, body) = socket(&h, Method::POST, "exclude/remove", Some(&patterns)).await;
    assert_eq!(status, StatusCode::OK, "{body}");

    let (status, body) = reset(&h).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body["git_sync"], false, "{body}");
    assert_eq!(body["revision"], "r1", "{body}");
    assert!(!root.join(".git").exists());
    assert_eq!(board_tasks(&h).await, 0);
    let (status, revision) = socket(&h, Method::GET, "revisions/r1", None).await;
    assert_eq!(status, StatusCode::OK, "{revision}");
    let new = match h.state.projects.slot("demo") {
        Some(fold_daemon::projects::Slot::Open(handle)) => handle,
        other => panic!("the new project is open: {other:?}"),
    };
    let head = fold_store::workspaces::head(new.store.read())
        .await
        .unwrap()
        .unwrap();
    assert_eq!(
        head.tree_hash, old_tree,
        "the new main holds the old main's tree"
    );
    let backup = root.join(body["backup"].as_str().unwrap());
    assert_eq!(
        rows(&backup.join("fold.db"), "SELECT count(*) FROM tasks").await,
        1
    );
}
