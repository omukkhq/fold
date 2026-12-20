#![cfg(test)]

use std::fs;
use std::path::Path;
use std::sync::Arc;
use std::time::{Duration, SystemTime};

use fold_core::object::{ObjectHash, ObjectKind};
use fold_core::tree::{EntryKind, Tree, TreeEntry};
use fold_core::{ProjectPaths, Timestamp, WorkspaceId};
use fold_daemon::projects::ProjectHandle;
use fold_daemon::services::projects::gc;
use fold_store::projects::{self, ProjectRow};
use fold_store::testing::image::{Image, image};
use fold_store::testing::upgrade::soundness;
use fold_store::testing::{TestProject, execute};
use fold_store::workspaces::{
    CheckpointReason, create_initial_revision, initial_revision, insert_checkpoint,
};
use fold_store::{Store, StoreError};
use fold_vcs::objects::ObjectStore;
use fold_vcs::revision_store::write_revision;
use sqlx::sqlite::{SqliteConnectOptions, SqliteConnection};
use sqlx::{Connection, Row};
use tempfile::TempDir;

const WAIT: Duration = Duration::from_secs(10);

/// A project the daemon has open, with a real clock so that object modification times and a garbage collection's `now` share one clock domain, and its host registry with the project's row.
struct Live {
    project: TestProject,
    objects: ObjectStore,
}

impl Live {
    async fn new() -> Self {
        let project = TestProject::new().await;
        project
            .clock()
            .set(Timestamp::from_system_time(SystemTime::now()).unwrap());
        let objects = ObjectStore::open(&project.paths().fold_dir()).unwrap();
        let live = Self { project, objects };
        execute(
            live.store(),
            "INSERT INTO agents (id, name, created_at) VALUES (1, 'frontend', 0);
             INSERT INTO workers (id, agent_id, name, created_at) VALUES (1, 1, 'frontend', 0);
             INSERT INTO tasks (number, title, created_by, created_at, updated_at) VALUES (1, 'task', 'frontend', 0, 0);",
        )
        .await;
        let base = live.tree("base");
        let r1 = initial_revision(base, live.project.now()).unwrap();
        let stored = write_revision(&live.objects, &r1).unwrap();
        create_initial_revision(live.store(), &stored, None)
            .await
            .unwrap();
        execute(
            live.store(),
            "INSERT INTO workspaces (number, task_id, worker_id, kind, path, base_revision_id, state, created_at)
             VALUES (1, 1, 1, 'task', '.fold/ws/t-1', 1, 'active', 0);",
        )
        .await;
        live.checkpoint("first edit").await;
        let row = live.row();
        let now = live.project.now();
        live.project
            .registry()
            .write(async |tx| projects::insert_project(tx, &row, now).await)
            .await
            .unwrap();
        live
    }

    fn store(&self) -> &Store {
        self.project.store()
    }

    fn paths(&self) -> &ProjectPaths {
        self.project.paths()
    }

    fn row(&self) -> ProjectRow {
        row(self.paths().root())
    }

    /// A tree holding one file whose content is `label`, written to the object store.
    fn tree(&self, label: &str) -> ObjectHash {
        let blob = self
            .objects
            .write(ObjectKind::Blob, label.as_bytes())
            .unwrap();
        let tree = Tree {
            entries: vec![TreeEntry {
                name: b"file".to_vec(),
                kind: EntryKind::File,
                hash: blob,
            }],
        };
        self.objects
            .write(ObjectKind::Tree, &tree.encode().unwrap())
            .unwrap()
    }

    /// An explicit checkpoint of `ws-1` over a new tree, objects first, as a workspace's checkpoint is written.
    async fn checkpoint(&self, label: &str) -> ObjectHash {
        let tree = self.tree(label);
        let now = self.project.now();
        let reason = CheckpointReason::Explicit;
        self.store()
            .write(async |tx| {
                let ws = WorkspaceId::from_number(1).unwrap();
                insert_checkpoint(tx, ws, tree, reason.kind(), reason, None, now).await?;
                Ok::<_, StoreError>(())
            })
            .await
            .unwrap();
        tree
    }
}

fn row(root: &Path) -> ProjectRow {
    ProjectRow {
        slug: "shop".to_owned(),
        name: "shop".to_owned(),
        root: root.to_string_lossy().into_owned(),
    }
}

/// Copies the files below `from` into `to`, as `rsync -a` without `--delete` does for files that never change: a file that is there already stays, and nothing in `to` is removed. `skip` leaves out a path relative to `from`.
fn copy_tree(from: &Path, to: &Path, skip: &dyn Fn(&Path) -> bool) {
    copy_below(from, from, to, skip);
}

fn copy_below(root: &Path, from: &Path, to: &Path, skip: &dyn Fn(&Path) -> bool) {
    fs::create_dir_all(to).unwrap();
    for entry in fs::read_dir(from).unwrap() {
        let entry = entry.unwrap();
        let path = entry.path();
        if skip(path.strip_prefix(root).unwrap()) {
            continue;
        }
        let target = to.join(entry.file_name());
        let kind = entry.file_type().unwrap();
        if kind.is_dir() {
            copy_below(root, &path, &target, skip);
        } else if kind.is_symlink() {
            if fs::symlink_metadata(&target).is_err() {
                std::os::unix::fs::symlink(fs::read_link(&path).unwrap(), &target).unwrap();
            }
        } else if !target.exists() {
            fs::copy(&path, &target).unwrap();
        }
    }
}

fn nothing(_: &Path) -> bool {
    false
}

/// `sqlite3 <live> "VACUUM INTO '<copy>'"`: a consistent copy of a database that another process writes, committed WAL content included.
async fn vacuum_into(live: &Path, copy: &Path) {
    fs::create_dir_all(copy.parent().unwrap()).unwrap();
    let options = SqliteConnectOptions::new().filename(live);
    let mut conn = SqliteConnection::connect_with(&options).await.unwrap();
    sqlx::query("VACUUM INTO ?1")
        .bind(copy.to_str().unwrap())
        .execute(&mut conn)
        .await
        .unwrap();
    conn.close().await.unwrap();
}

async fn image_of(store: &Store) -> Image {
    let mut conn = store.read().acquire().await.unwrap();
    image(&mut conn).await
}

/// The objects a garbage collection of the project at `root` would find missing: a row refers to them and the store does not hold them. The daemon opens the project, as it does after a restore, without its background tasks.
async fn missing_objects(root: &Path) -> Vec<ObjectHash> {
    let clock = Arc::new(fold_core::ManualClock::new());
    clock.set(Timestamp::from_system_time(SystemTime::now()).unwrap());
    let handle = ProjectHandle::open(&row(root), clock).await.unwrap();
    handle.bus.close();
    handle.stop_tasks(WAIT).await;
    let report = gc(&handle, true).await.unwrap();
    handle.store.close().await.unwrap();
    report.missing
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_project_backed_up_while_the_daemon_runs_restores_to_a_new_folder_with_every_row_and_object()
 {
    let live = Live::new().await;
    let backup = TempDir::new().unwrap();
    let project_copy = backup.path().join("shop");
    let data_copy = backup.path().join("fold-data");
    let first_pass = backup.path().join("first-pass-objects");
    let objects = live.paths().objects();
    let copied_objects = ProjectPaths::new(&project_copy).objects();

    // 1. The first copy of the objects.
    copy_tree(&objects, &copied_objects, &nothing);
    copy_tree(&objects, &first_pass, &nothing);

    // Work goes on: a checkpoint writes objects the first copy does not have.
    let later_tree = live.checkpoint("second edit").await;

    // 2. The databases, while the daemon holds them open with work in their WAL.
    assert!(
        fs::metadata(format!("{}-wal", live.paths().db().display()))
            .unwrap()
            .len()
            > 0
    );
    let expected = image_of(live.store()).await;
    let registry_expected = image_of(live.project.registry()).await;
    let registry_file = live
        .project
        .registry()
        .read()
        .connect_options()
        .get_filename()
        .to_owned();
    vacuum_into(&live.paths().db(), &ProjectPaths::new(&project_copy).db()).await;
    vacuum_into(&registry_file, &data_copy.join("registry.db")).await;

    // Work after the copy of the databases is not part of the backup.
    execute(
        live.store(),
        "INSERT INTO tasks (number, title, created_by, created_at, updated_at) VALUES (2, 'after the backup', 'frontend', 0, 0);",
    )
    .await;

    // 3. The second copy of the objects, which keeps the first one's files.
    copy_tree(&objects, &copied_objects, &nothing);

    // 4. The rest of the project folder.
    let database_or_objects = |path: &Path| {
        path.starts_with(".fold/objects")
            || path
                .to_str()
                .is_some_and(|text| text.starts_with(".fold/fold.db"))
    };
    copy_tree(live.paths().root(), &project_copy, &database_or_objects);

    // Restore to a new folder and open it as the daemon does.
    let restored = TempDir::new().unwrap();
    let root = restored.path().join("shop");
    copy_tree(&project_copy, &root, &nothing);
    let store = Store::open_project(&ProjectPaths::new(&root))
        .await
        .unwrap();
    let opened = image_of(&store).await;
    assert_eq!(opened, expected);
    let mut conn = store.read().acquire().await.unwrap();
    let (broken, integrity) = soundness(&mut conn).await;
    assert!(broken.is_empty(), "{broken:?}");
    assert_eq!(integrity, "ok");
    let mode: String = sqlx::query("PRAGMA journal_mode")
        .fetch_one(&mut *conn)
        .await
        .unwrap()
        .get(0);
    assert_eq!(mode, "wal");
    drop(conn);
    store.close().await.unwrap();
    assert_eq!(missing_objects(&root).await, []);

    let registry_file = restored.path().join("fold-data").join("registry.db");
    copy_tree(&data_copy, &restored.path().join("fold-data"), &nothing);
    let registry = Store::open_registry(&registry_file).await.unwrap();
    assert_eq!(image_of(&registry).await, registry_expected);
    registry.close().await.unwrap();

    // Without the second copy of the objects, the checkpoint taken between the copies has lost its tree.
    let partial = restored.path().join("partial");
    copy_tree(&project_copy, &partial, &|path: &Path| {
        path.starts_with(".fold/objects")
    });
    copy_tree(
        &first_pass,
        &ProjectPaths::new(&partial).objects(),
        &nothing,
    );
    assert!(missing_objects(&partial).await.contains(&later_tree));
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_copy_of_a_database_file_without_its_wal_misses_committed_work_and_a_stopped_daemons_folder_is_complete()
 {
    let live = Live::new().await;
    let db = live.paths().db();
    let wal = format!("{}-wal", db.display());
    // Everything so far goes into the database file; the next task is committed into the WAL only.
    let mut conn = SqliteConnection::connect_with(&SqliteConnectOptions::new().filename(&db))
        .await
        .unwrap();
    sqlx::query("PRAGMA wal_checkpoint(TRUNCATE)")
        .execute(&mut conn)
        .await
        .unwrap();
    conn.close().await.unwrap();
    execute(
        live.store(),
        "INSERT INTO tasks (number, title, created_by, created_at, updated_at) VALUES (2, 'committed', 'frontend', 0, 0);",
    )
    .await;
    let tasks_in = async |path: &Path| -> i64 {
        let options = SqliteConnectOptions::new().filename(path).read_only(true);
        let mut conn = SqliteConnection::connect_with(&options).await.unwrap();
        let count = sqlx::query_scalar("SELECT count(*) FROM tasks")
            .fetch_one(&mut conn)
            .await
            .unwrap();
        conn.close().await.unwrap();
        count
    };
    let copies = TempDir::new().unwrap();
    let alone = copies.path().join("alone").join("fold.db");
    fs::create_dir_all(alone.parent().unwrap()).unwrap();
    fs::copy(&db, &alone).unwrap();
    assert_eq!(
        tasks_in(&alone).await,
        1,
        "the file alone lacks the WAL's commit"
    );
    let with_wal = copies.path().join("with-wal").join("fold.db");
    fs::create_dir_all(with_wal.parent().unwrap()).unwrap();
    fs::copy(&db, &with_wal).unwrap();
    fs::copy(&wal, format!("{}-wal", with_wal.display())).unwrap();
    assert_eq!(tasks_in(&with_wal).await, 2);

    // With the daemon stopped, a copy of the whole folder holds everything.
    let expected = image_of(live.store()).await;
    live.project.store().close().await.unwrap();
    let root = copies.path().join("restored");
    copy_tree(live.paths().root(), &root, &nothing);
    let store = Store::open_project(&ProjectPaths::new(&root))
        .await
        .unwrap();
    assert_eq!(image_of(&store).await, expected);
    store.close().await.unwrap();
    assert_eq!(missing_objects(&root).await, []);
}
