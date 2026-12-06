#![cfg(test)]

use crate::workspaces_support;

use std::sync::Arc;

use crate::workspaces_support::three_revisions;
use axum::body::Body;
use axum::http::{Request, StatusCode};
use fold_core::object::ObjectKind;
use fold_core::tree::{EntryKind, FlatEntry, FlatTree};
use fold_core::{Clock, ManualClock, Timestamp};
use fold_daemon::{Daemon, DaemonConfig, RunningDaemon};
use fold_store::projects::{self, ProjectRow};
use fold_store::testing::TestProject;
use fold_store::{Store, StoreError, workspaces};
use fold_vcs::revision_store::{write_initial_tree, write_revision};
use http_body_util::BodyExt;
use serde_json::{Value, json};
use tempfile::TempDir;
use tower::ServiceExt;

struct Host {
    _dir: TempDir,
    daemon: RunningDaemon,
}

/// A daemon whose registry lists `project` as `alpha`.
async fn host(project: &TestProject) -> Host {
    let dir = TempDir::new().unwrap();
    let config = DaemonConfig {
        listen: "127.0.0.1:0".parse().unwrap(),
        socket: dir.path().join("run").join("fold.sock"),
        data_dir: dir.path().join("data"),
        runtime_dir: dir.path().join("run"),
        web_dir: None,
        session_lifetime: fold_daemon::services::projects::DEFAULT_SESSION_LIFETIME,
    };
    let clock = ManualClock::new();
    let registry = Store::open_registry(&config.registry_path()).await.unwrap();
    let row = ProjectRow {
        slug: "alpha".to_owned(),
        name: "Alpha".to_owned(),
        root: project.paths().root().to_string_lossy().into_owned(),
    };
    let now = clock.now();
    registry
        .write(async |tx| {
            projects::insert_project(tx, &row, now).await?;
            Ok::<_, StoreError>(())
        })
        .await
        .unwrap();
    registry.close().await.unwrap();
    let daemon = Daemon::start(config, Arc::new(clock)).await.unwrap();
    Host { _dir: dir, daemon }
}

impl Host {
    async fn get(&self, path: &str) -> (StatusCode, Value) {
        let request = Request::builder()
            .uri(format!("/api/v1/projects/alpha{path}"))
            .body(Body::empty())
            .unwrap();
        let response = crate::common::signed_in_router(self.daemon.state(), "ana")
            .await
            .oneshot(request)
            .await
            .unwrap();
        let status = response.status();
        let bytes = response.into_body().collect().await.unwrap().to_bytes();
        (status, serde_json::from_slice(&bytes).unwrap())
    }

    /// A write of the signed-in human `ana`, as the web app sends it with the session cookie.
    async fn post(&self, path: &str) -> (StatusCode, Value) {
        let request = Request::builder()
            .method("POST")
            .uri(format!("/api/v1/projects/alpha{path}"))
            .header(fold_daemon::http::host::CLIENT_HEADER, "test")
            .body(Body::empty())
            .unwrap();
        let response = crate::common::signed_in_router(self.daemon.state(), "ana")
            .await
            .oneshot(request)
            .await
            .unwrap();
        let status = response.status();
        let bytes = response.into_body().collect().await.unwrap().to_bytes();
        (status, serde_json::from_slice(&bytes).unwrap())
    }
}

fn code(body: &Value) -> &str {
    body["error"]["code"].as_str().unwrap()
}

#[tokio::test]
async fn the_five_repository_routes_answer_for_a_known_revision() {
    let project = TestProject::new().await;
    three_revisions(&project).await;
    let host = host(&project).await;

    let (status, state) = host.get("/repository").await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(state["head"], "r3");
    assert_eq!(
        state["main_path"],
        project.paths().root().to_string_lossy().as_ref()
    );
    let ids: Vec<&str> = state["recent"]
        .as_array()
        .unwrap()
        .iter()
        .map(|revision| revision["id"].as_str().unwrap())
        .collect();
    assert_eq!(ids, ["r3", "r2", "r1"]);
    let r2 = &state["recent"][1];
    assert_eq!(r2["origin"], "proposal");
    assert_eq!(r2["author"], "backend");
    assert_eq!(r2["task"], "T-3");
    assert_eq!(r2["proposal"], "P-5");
    assert_eq!(r2["title"], "Add the guide");
    assert_eq!(r2["parent"], "r1");
    assert_eq!(r2["created_at"], 1002);
    assert_eq!(state["recent"][0]["pull"], "abc123");
    assert_eq!(state["recent"][2]["origin"], "initial");

    let (status, page) = host.get("/revisions?limit=2").await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(page["revisions"].as_array().unwrap().len(), 2);
    assert_eq!(page["before"], "r2");
    let (_, page) = host.get("/revisions?limit=2&before=r2").await;
    assert_eq!(page["revisions"][0]["id"], "r1");
    assert_eq!(page["before"], Value::Null);

    let (status, detail) = host.get("/revisions/r3").await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(detail["revision"]["id"], "r3");
    assert_eq!(detail["files"][0]["path"], "README.md");
    assert_eq!(detail["files"][0]["change"], "deleted");
    assert_eq!(detail["files"][0]["previous_path"], Value::Null);
    assert_eq!(detail["files"][0]["new_hash"], Value::Null);
    assert!(detail["files"][0]["old_hash"].is_string());
    assert_eq!(
        detail["totals"],
        json!({"files": 2, "added_lines": 1, "removed_lines": 1})
    );

    let (status, tree) = host.get("/revisions/r3/tree?path=src").await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(tree["path"], "src");
    assert_eq!(tree["entries"][1]["name"], "main.rs");
    assert_eq!(tree["entries"][1]["path"], "src/main.rs");
    assert_eq!(tree["entries"][1]["kind"], "file");
    assert_eq!(tree["entries"][1]["size"], 13);
    let (_, root) = host.get("/revisions/r3/tree").await;
    assert_eq!(root["entries"][0]["name"], "docs");
    assert_eq!(root["entries"][0]["kind"], "directory");
    assert_eq!(root["entries"][0]["size"], Value::Null);

    let (status, file) = host.get("/revisions/r1/file?path=README.md").await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(file["path"], "README.md");
    assert_eq!(file["text"], "hello\n");
    assert_eq!(file["binary"], false);
    assert_eq!(file["too_large"], false);
    assert_eq!(file["size"], 6);
    assert_eq!(file["kind"], "file");
    let (_, binary) = host.get("/revisions/r1/file?path=logo.png").await;
    assert_eq!(binary["binary"], true);
    assert!(binary.get("text").is_none());
    assert_eq!(binary["hash"].as_str().unwrap().len(), 64);
    host.daemon.shutdown().await;
}

#[tokio::test]
async fn the_tree_route_sends_a_symlink_target_and_no_target_for_a_file() {
    let project = TestProject::new().await;
    let objects = workspaces_support::objects(&project);
    let mut flat = FlatTree::new();
    for (path, kind, content) in [
        ("README.md", EntryKind::File, &b"hello\n"[..]),
        ("config.ts", EntryKind::Symlink, b"../shared/config.ts"),
    ] {
        let hash = objects.write(ObjectKind::Blob, content).unwrap();
        flat.insert(path.as_bytes().to_vec(), FlatEntry { kind, hash });
    }
    let tree = write_initial_tree(&objects, flat).unwrap();
    let r1 = workspaces::initial_revision(tree, Timestamp::from_millis(1_000).unwrap()).unwrap();
    let stored = write_revision(&objects, &r1).unwrap();
    workspaces::create_initial_revision(project.store(), &stored, None)
        .await
        .unwrap();
    let host = host(&project).await;

    let (status, tree) = host.get("/revisions/r1/tree").await;
    assert_eq!(status, StatusCode::OK, "{tree}");
    assert_eq!(tree["entries"][0]["name"], "README.md");
    assert!(tree["entries"][0].get("target").is_none());
    assert_eq!(tree["entries"][1]["kind"], "symlink");
    assert_eq!(tree["entries"][1]["target"], "../shared/config.ts");
    assert_eq!(tree["entries"][1]["size"], 19);
    host.daemon.shutdown().await;
}

#[tokio::test]
async fn unknown_revisions_and_bad_input_use_the_envelope() {
    let project = TestProject::new().await;
    three_revisions(&project).await;
    let host = host(&project).await;
    for path in [
        "/revisions/r9",
        "/revisions/r9/tree",
        "/revisions/r9/file?path=README.md",
    ] {
        let (status, body) = host.get(path).await;
        assert_eq!(status, StatusCode::NOT_FOUND, "{path}");
        assert_eq!(code(&body), "revision_not_found", "{path}");
    }
    for (path, status, expected) in [
        ("/revisions/T-1", StatusCode::BAD_REQUEST, "invalid_id"),
        (
            "/revisions?before=nine",
            StatusCode::BAD_REQUEST,
            "invalid_id",
        ),
        (
            "/revisions?limit=many",
            StatusCode::BAD_REQUEST,
            "invalid_request",
        ),
        (
            "/revisions/r1/tree?path=../x",
            StatusCode::BAD_REQUEST,
            "invalid_path",
        ),
        (
            "/revisions/r1/file",
            StatusCode::BAD_REQUEST,
            "invalid_path",
        ),
        (
            "/revisions/r1/file?path=nowhere",
            StatusCode::NOT_FOUND,
            "not_found",
        ),
        (
            "/revisions/r1/tree?path=README.md",
            StatusCode::NOT_FOUND,
            "not_found",
        ),
    ] {
        let (got, body) = host.get(path).await;
        assert_eq!((got, code(&body)), (status, expected), "{path}");
    }
    host.daemon.shutdown().await;
}

#[tokio::test]
async fn an_empty_project_has_a_null_head() {
    let project = TestProject::new().await;
    let host = host(&project).await;
    let (status, state) = host.get("/repository").await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(state["head"], Value::Null);
    assert_eq!(state["recent"], json!([]));
    host.daemon.shutdown().await;
}

/// A project made by `fld init` starts from the genesis `r0`, whose parent is none, so the revision pages end there and not at `r1`.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn the_revision_pages_reach_the_genesis_r0_and_end_there() {
    use crate::common::acceptance::{HUMAN, Harness, SLUG};
    use axum::http::Method;

    let source = TempDir::new().unwrap();
    std::fs::write(source.path().join("README.md"), "# demo\n").unwrap();
    let (h, _) = Harness::start_initialized(source.path()).await;
    std::fs::write(
        std::path::Path::new(h.root()).join("notes.md"),
        "the plan\n",
    )
    .unwrap();
    let human = fold_core::Actor::human(fold_core::HumanName::parse(HUMAN).unwrap());
    let recorded = fold_daemon::services::projects::record(
        &h.handle,
        &human,
        &fold_vcs::git::Git::default(),
        None,
    )
    .await
    .unwrap()
    .outcome;
    assert!(
        matches!(
            &recorded,
            fold_daemon::services::projects::RecordOutcome::Recorded { revision, .. }
                if revision.to_string() == "r2"
        ),
        "{recorded:?}"
    );

    let mut pages = Vec::new();
    let mut before: Option<String> = None;
    loop {
        let path = match &before {
            Some(before) => format!("/api/v1/projects/{SLUG}/revisions?limit=1&before={before}"),
            None => format!("/api/v1/projects/{SLUG}/revisions?limit=1"),
        };
        let (status, page) = h.http(Method::GET, &path, None, HUMAN).await;
        assert_eq!(status, StatusCode::OK, "{page}");
        let ids: Vec<&str> = page["revisions"]
            .as_array()
            .unwrap()
            .iter()
            .map(|revision| revision["id"].as_str().unwrap())
            .collect();
        pages.push((ids.join(","), page["before"].clone()));
        match page["before"].as_str() {
            Some(next) if pages.len() < 5 => before = Some(next.to_owned()),
            _ => break,
        }
    }
    assert_eq!(
        pages,
        [
            ("r2".to_owned(), json!("r2")),
            ("r1".to_owned(), json!("r1")),
            ("r0".to_owned(), Value::Null),
        ]
    );
}

#[tokio::test]
async fn a_signed_in_human_dismisses_the_changed_shared_files_from_the_web_app() {
    let project = TestProject::new().await;
    let lead = fold_core::AgentName::parse("web-lead").unwrap();
    project
        .store()
        .write(async |tx| {
            fold_store::agents::insert_agent(tx, &lead, Timestamp::from_millis(1).unwrap()).await?;
            workspaces::note_shared_change(
                tx,
                &lead,
                &["design/home.pen".to_owned()],
                Timestamp::from_millis(2).unwrap(),
            )
            .await?;
            Ok::<_, StoreError>(())
        })
        .await
        .unwrap();
    let host = host(&project).await;
    let kinds = |items: &Value| -> Vec<String> {
        items["items"]
            .as_array()
            .unwrap()
            .iter()
            .map(|item| item["kind"].as_str().unwrap().to_owned())
            .collect()
    };
    let (_, needs) = host.get("/needs-you").await;
    assert_eq!(kinds(&needs), ["shared_changed"]);

    let (status, dismissed) = host.post("/shared/dismiss").await;
    assert_eq!(status, StatusCode::OK, "{dismissed}");
    assert_eq!(dismissed["dismissed"], 1);
    let (_, needs) = host.get("/needs-you").await;
    assert!(kinds(&needs).is_empty(), "{needs}");
}

#[tokio::test]
async fn the_changed_shared_files_route_gives_each_path_its_size_and_time_and_never_follows_a_link()
{
    let project = TestProject::new().await;
    let lead = fold_core::AgentName::parse("web-lead").unwrap();
    let root = project.paths().root().to_path_buf();
    std::fs::create_dir_all(root.join("design/sub")).unwrap();
    std::fs::write(root.join("design/home.pen"), "12345").unwrap();
    std::os::unix::fs::symlink("/etc/hostname", root.join("design/out")).unwrap();
    project
        .store()
        .write(async |tx| {
            fold_store::agents::insert_agent(tx, &lead, Timestamp::from_millis(1).unwrap()).await?;
            let paths = [
                "design/home.pen",
                "design/out",
                "design/sub",
                "design/gone.pen",
            ]
            .map(str::to_owned);
            workspaces::note_shared_change(tx, &lead, &paths, Timestamp::from_millis(2).unwrap())
                .await?;
            Ok::<_, StoreError>(())
        })
        .await
        .unwrap();
    let host = host(&project).await;

    let (status, changed) = host.get("/shared/changes").await;
    assert_eq!(status, StatusCode::OK, "{changed}");
    let files = changed["files"].as_array().unwrap();
    let kinds: Vec<(&str, &str)> = files
        .iter()
        .map(|file| {
            (
                file["path"].as_str().unwrap(),
                file["kind"].as_str().unwrap(),
            )
        })
        .collect();
    assert_eq!(
        kinds,
        [
            ("design/gone.pen", "missing"),
            ("design/home.pen", "file"),
            ("design/out", "symlink"),
            ("design/sub", "folder"),
        ]
    );
    assert_eq!(files[0]["size"], Value::Null);
    assert_eq!(files[0]["modified"], Value::Null);
    assert_eq!(files[1]["size"], 5);
    assert!(files[1]["modified"].as_i64().unwrap() > 0);
    assert_eq!(files[2]["size"], "/etc/hostname".len());
    assert_eq!(files[3]["size"], Value::Null);
}

#[tokio::test]
async fn the_shared_route_ends_a_shared_folder_with_a_slash_and_never_follows_a_link() {
    let project = TestProject::new().await;
    let root = project.paths().root().to_path_buf();
    std::fs::create_dir_all(root.join("design")).unwrap();
    std::fs::write(root.join("spec.pdf"), "pdf").unwrap();
    std::os::unix::fs::symlink("design", root.join("styles")).unwrap();
    let listed = ["design", "spec.pdf", "styles", "gone"]
        .map(|path| fold_vcs::paths::RepoPath::parse(path.as_bytes()).unwrap());
    fold_vcs::shared::write_shared(&project.paths().fold_dir(), &listed).unwrap();
    let host = host(&project).await;

    let (status, state) = host.get("/shared").await;
    assert_eq!(status, StatusCode::OK, "{state}");
    assert_eq!(
        state["shared"],
        json!(["design/", "gone", "spec.pdf", "styles"])
    );
}

/// `r4` integrates proposal `P-6` with an intent, `r5` is a direct change of the main workspace `ws-2`, `r6` a change `fld record` read without a title, and `r7` a change of the project folder with a title, on top of [`three_revisions`].
async fn every_revision_kind(project: &TestProject) {
    three_revisions(project).await;
    let r1_tree = workspaces_support::tree(
        &workspaces_support::objects(project),
        workspaces_support::R1,
    );
    workspaces_support::exec(
        project.store(),
        &format!(
            "INSERT INTO tasks (id, number, title, created_by, created_at, updated_at) VALUES (2, 4, 'four', 'backend', 0, 0);
             INSERT INTO proposals (id, number, task_id, author_worker_id, title, created_at, updated_at) VALUES (2, 6, 2, 1, 'Add the index', 0, 0);
             INSERT INTO proposal_versions (id, proposal_id, version, base_revision_id, tree_hash, head_changeset_id, created_by, created_at, intent_summary) VALUES (2, 2, 1, 1, '{r1_tree}', 100, 'backend/api', 0, 'Adds the guide index.');
             INSERT INTO proposal_intent_parts (id, version_id, position, name, does) VALUES (1, 2, 1, 'Index', 'Lists the guides.');
             INSERT INTO integrations (id, number, kind, proposal_id, version_id, result, actor, created_at) VALUES (3, 3, 'proposal', 2, 2, 'succeeded', 'review', 0);
             INSERT INTO workspaces (id, number, task_id, worker_id, kind, path, base_revision_id, state, created_at) VALUES (2, 2, NULL, 1, 'main', '.fold/ws/main', 1, 'archived', 0);
             INSERT INTO changesets (id, number, workspace_id, task_id, base_revision_id, tree_hash, message, stats, created_by, created_at) VALUES (101, 101, 2, NULL, 1, '{r1_tree}', 'step', '{stats}', 'main', 0);
             INSERT INTO integrations (id, number, kind, changeset_id, message, result, actor, created_at) VALUES (4, 4, 'direct', 101, '\nFix the build\n\nThe build named the old command.\n', 'succeeded', 'main', 0);
             INSERT INTO integrations (id, number, kind, result, actor, created_at) VALUES (5, 5, 'record', 'succeeded', 'ana', 0);
             INSERT INTO integrations (id, number, kind, message, result, actor, created_at) VALUES (6, 6, 'record', 'Untrack build output', 'succeeded', 'ana', 0);",
            stats = workspaces_support::STATS
        ),
    )
    .await;
    let r4: &[(&str, &[u8])] = &[
        ("docs/guide.md", b"# Guide\n"),
        ("docs/index.md", b"a\nb\n"),
        ("logo.png", b"\x89PNG\0\x01"),
        ("src/lib.rs", b"fn a() {}\nfn b() {}\n"),
        ("src/main.rs", b"fn main() {}\n"),
    ];
    let r5: &[(&str, &[u8])] = &[
        ("docs/guide.md", b"# Guide\n"),
        ("docs/index.md", b"a\nb\n"),
        ("logo.png", b"\x89PNG\0\x01"),
        ("src/lib.rs", b"fn a() {}\nfn b() {}\n"),
        ("src/main.rs", b"fn main() {}\nfn x() {}\n"),
    ];
    let r6: &[(&str, &[u8])] = &[
        ("docs/guide.md", b"# Guide\n"),
        ("logo.png", b"\x89PNG\0\x01"),
        ("src/lib.rs", b"fn a() {}\nfn b() {}\n"),
        ("src/main.rs", b"fn main() {}\nfn x() {}\n"),
    ];
    let r7: &[(&str, &[u8])] = &[
        ("docs/guide.md", b"# Guide\n"),
        ("logo.png", b"\x89PNG\0\x01"),
        ("notes.txt", b"n\n"),
        ("src/lib.rs", b"fn a() {}\nfn b() {}\n"),
        ("src/main.rs", b"fn main() {}\nfn x() {}\n"),
    ];
    for (number, files) in [(4, r4), (5, r5), (6, r6), (7, r7)] {
        workspaces_support::append_revision(project, number, files).await;
    }
}

#[tokio::test]
async fn each_revision_kind_gives_its_commit_message_and_totals_in_the_list_and_alone() {
    let project = TestProject::new().await;
    every_revision_kind(&project).await;
    let host = host(&project).await;

    let (status, plain) = host.get("/revisions").await;
    assert_eq!(status, StatusCode::OK, "{plain}");
    assert_eq!(plain["revisions"][2]["totals"], Value::Null);
    assert_eq!(
        plain["revisions"][2]["message"],
        "Fix the build\n\nThe build named the old command."
    );

    let (status, page) = host.get("/revisions?totals=true").await;
    assert_eq!(status, StatusCode::OK, "{page}");
    let listed: Vec<(&str, &str, Value, Value)> = page["revisions"]
        .as_array()
        .unwrap()
        .iter()
        .map(|revision| {
            (
                revision["id"].as_str().unwrap(),
                revision["origin"].as_str().unwrap(),
                revision["message"].clone(),
                revision["totals"].clone(),
            )
        })
        .collect();
    let totals = |files: u32, added: u32, removed: u32| json!({"files": files, "added_lines": added, "removed_lines": removed});
    assert_eq!(
        listed,
        [
            (
                "r7",
                "record",
                json!("Untrack build output"),
                totals(1, 1, 0)
            ),
            ("r6", "record", Value::Null, totals(1, 0, 2)),
            (
                "r5",
                "direct",
                json!("Fix the build\n\nThe build named the old command."),
                totals(1, 1, 0)
            ),
            (
                "r4",
                "proposal",
                json!("Add the index\n\nAdds the guide index.\n\nIndex: Lists the guides."),
                totals(1, 2, 0)
            ),
            ("r3", "pull", Value::Null, totals(2, 1, 1)),
            (
                "r2",
                "proposal",
                json!("Add the guide\n\nthree"),
                totals(2, 2, 0)
            ),
            ("r1", "initial", Value::Null, totals(3, 2, 0)),
        ]
    );
    assert_eq!(page["revisions"][2]["title"], "Fix the build");
    assert_eq!(page["revisions"][2]["author"], "main");

    for (id, at) in [("r7", 0), ("r6", 1), ("r5", 2), ("r4", 3), ("r3", 4)] {
        let (status, detail) = host.get(&format!("/revisions/{id}")).await;
        assert_eq!(status, StatusCode::OK, "{detail}");
        assert_eq!(detail["revision"]["id"], id);
        assert_eq!(detail["message"], page["revisions"][at]["message"], "{id}");
        assert_eq!(detail["totals"], page["revisions"][at]["totals"], "{id}");
    }
    let (_, direct) = host.get("/revisions/r5").await;
    assert_eq!(direct["files"][0]["path"], "src/main.rs");
    assert_eq!(direct["files"][0]["change"], "modified");
    host.daemon.shutdown().await;
}

#[tokio::test]
async fn the_paths_route_lists_every_file_and_symlink_in_path_order() {
    let project = TestProject::new().await;
    let objects = workspaces_support::objects(&project);
    let mut flat = FlatTree::new();
    for (path, kind, content) in [
        ("a/b/deep.txt", EntryKind::File, &b"deep\n"[..]),
        ("a-b.txt", EntryKind::File, b"dash\n"),
        ("a/link", EntryKind::Symlink, b"b/deep.txt"),
        ("run.sh", EntryKind::Executable, b"#!/bin/sh\n"),
        ("README.md", EntryKind::File, b"hello\n"),
    ] {
        let hash = objects.write(ObjectKind::Blob, content).unwrap();
        flat.insert(path.as_bytes().to_vec(), FlatEntry { kind, hash });
    }
    let tree = write_initial_tree(&objects, flat).unwrap();
    let r1 = workspaces::initial_revision(tree, Timestamp::from_millis(1_000).unwrap()).unwrap();
    let stored = write_revision(&objects, &r1).unwrap();
    workspaces::create_initial_revision(project.store(), &stored, None)
        .await
        .unwrap();
    let host = host(&project).await;

    let (status, body) = host.get("/revisions/r1/paths").await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(
        body,
        json!({"paths": [
            {"path": "README.md", "kind": "file"},
            {"path": "a-b.txt", "kind": "file"},
            {"path": "a/b/deep.txt", "kind": "file"},
            {"path": "a/link", "kind": "symlink"},
            {"path": "run.sh", "kind": "executable"},
        ]})
    );

    let (status, missing) = host.get("/revisions/r9/paths").await;
    let (tree_status, tree_missing) = host.get("/revisions/r9/tree").await;
    assert_eq!((status, code(&missing)), (tree_status, code(&tree_missing)));
    assert_eq!(code(&missing), "revision_not_found");
    let (status, invalid) = host.get("/revisions/T-1/paths").await;
    assert_eq!(
        (status, code(&invalid)),
        (StatusCode::BAD_REQUEST, "invalid_id")
    );
    host.daemon.shutdown().await;
}

/// A stored run of the integration checks of the main workspace's changeset `changeset`.
fn direct_run(number: u32, changeset: u32, tree: &str, state: &str, reason: &str) -> String {
    let (finished, reason) = if state == "running" {
        ("NULL".to_owned(), "NULL".to_owned())
    } else {
        ("20".to_owned(), format!("'{reason}'"))
    };
    format!(
        "INSERT INTO check_runs (number, stage, purpose, base_revision_id, tree_hash, actor, state, reason, created_at, finished_at, changeset_id)
         SELECT {number}, 'integration', 'integrate_direct', 3, '{tree}', 'main', '{state}', {reason}, 10, {finished}, id FROM changesets WHERE number = {changeset};"
    )
}

#[tokio::test]
async fn the_waiting_changes_give_the_main_changeset_its_direct_integration_state() {
    let project = TestProject::new().await;
    three_revisions(&project).await;
    let tree = workspaces_support::tree(
        &workspaces_support::objects(&project),
        workspaces_support::R1,
    );
    let tree = tree.to_string();
    let changeset = |number: u32| {
        format!(
            "INSERT INTO changesets (number, workspace_id, task_id, base_revision_id, tree_hash, message, stats, created_by, created_at) VALUES ({number}, 2, NULL, 3, '{tree}', 'change {number}', '{stats}', 'main', {number});",
            stats = workspaces_support::STATS
        )
    };
    workspaces_support::exec(
        project.store(),
        &format!(
            "INSERT INTO workspaces (id, number, task_id, worker_id, kind, path, base_revision_id, state, created_at) VALUES (2, 2, NULL, 1, 'main', '.fold/ws/main', 3, 'active', 0);{}",
            changeset(101)
        ),
    )
    .await;
    workspaces_support::workspace_dir(&project, workspaces_support::R1);
    let host = host(&project).await;
    let state = async |host: &Host| {
        let (status, body) = host.get("/waiting-changes").await;
        assert_eq!(status, StatusCode::OK, "{body}");
        let main = body["workspaces"][0]["direct_integration"].clone();
        let task = body["workspaces"][1]["direct_integration"].clone();
        assert_eq!(task, Value::Null);
        main
    };

    // Not submitted.
    assert_eq!(state(&host).await, json!({"state": "none"}));

    // Its integration checks run now.
    workspaces_support::exec(project.store(), &direct_run(1, 101, &tree, "running", "")).await;
    assert_eq!(
        state(&host).await,
        json!({"state": "running", "check_run": "cr-1"})
    );

    // Its checks failed.
    workspaces_support::exec(
        project.store(),
        "UPDATE check_runs SET state = 'failed', reason = 'check_failed', finished_at = 20 WHERE number = 1",
    )
    .await;
    assert_eq!(
        state(&host).await,
        json!({"state": "failed", "reason": "checks_failed", "check_run": "cr-1"})
    );

    // A new changeset after the failure is not submitted.
    workspaces_support::exec(project.store(), &changeset(102)).await;
    assert_eq!(state(&host).await, json!({"state": "none"}));

    // A run that fold itself could not finish says nothing of the change.
    workspaces_support::exec(
        project.store(),
        &direct_run(2, 102, &tree, "stopped", "fold_failed"),
    )
    .await;
    assert_eq!(state(&host).await, json!({"state": "none"}));

    // The newest run of the newest changeset decides: a retry that runs again.
    workspaces_support::exec(project.store(), &direct_run(3, 102, &tree, "running", "")).await;
    assert_eq!(
        state(&host).await,
        json!({"state": "running", "check_run": "cr-3"})
    );
    host.daemon.shutdown().await;
}

#[tokio::test]
async fn the_waiting_changes_list_the_main_changeset_and_each_task_workspace_for_a_human_only() {
    let project = TestProject::new().await;
    three_revisions(&project).await;
    let r1_tree = workspaces_support::tree(
        &workspaces_support::objects(&project),
        workspaces_support::R1,
    );
    workspaces_support::exec(
        project.store(),
        &format!(
            "INSERT INTO workspaces (id, number, task_id, worker_id, kind, path, base_revision_id, state, created_at) VALUES (2, 2, NULL, 1, 'main', '.fold/ws/main', 3, 'active', 0);
             INSERT INTO changesets (number, workspace_id, task_id, base_revision_id, tree_hash, message, stats, created_by, created_at) VALUES (101, 2, NULL, 3, '{r1_tree}', 'Fix the build', '{stats}', 'main', 5);",
            stats = workspaces_support::STATS
        ),
    )
    .await;
    workspaces_support::checkpoint(&project, 7, workspaces_support::R1).await;
    workspaces_support::checkpoint(&project, 8, workspaces_support::R2).await;
    workspaces_support::workspace_dir(&project, workspaces_support::R1);
    let host = host(&project).await;

    let (status, body) = host.get("/waiting-changes").await;
    assert_eq!(status, StatusCode::OK, "{body}");
    let main = &body["workspaces"][0];
    assert_eq!(main["id"], "ws-2");
    assert_eq!(main["kind"], "main");
    assert_eq!(
        (&main["task"], &main["task_title"]),
        (&Value::Null, &Value::Null)
    );
    assert_eq!(main["base"], "r3");
    assert_eq!(main["checkpoint"], Value::Null);
    assert_eq!(
        main["changesets"],
        json!([{"id": "C-101", "message": "Fix the build", "created_at": 5}])
    );
    let task = &body["workspaces"][1];
    assert_eq!(task["id"], "ws-1");
    assert_eq!(task["kind"], "task");
    assert_eq!(task["state"], "active");
    assert_eq!(task["task"], "T-3");
    assert_eq!(task["task_title"], "three");
    assert_eq!(task["owner"], "backend/api");
    assert_eq!(task["checkpoint"]["id"], "ck-8");
    assert_eq!(task["changesets"][0]["id"], "C-100");
    assert_eq!(body["workspaces"].as_array().unwrap().len(), 2);

    // An agent's shell reaches the socket without a human's name, and the network without a session.
    let refused = |router: axum::Router| async move {
        let request = Request::builder()
            .uri("/api/v1/projects/alpha/waiting-changes")
            .body(Body::empty())
            .unwrap();
        let response = router.oneshot(request).await.unwrap();
        let status = response.status();
        let bytes = response.into_body().collect().await.unwrap().to_bytes();
        let body: Value = serde_json::from_slice(&bytes).unwrap();
        (status, code(&body).to_owned())
    };
    let state = host.daemon.state();
    assert_eq!(
        refused(fold_daemon::http::socket_router(state.clone())).await,
        (StatusCode::UNAUTHORIZED, "human_name_required".to_owned())
    );
    assert_eq!(
        refused(fold_daemon::http::router(state.clone())).await.0,
        StatusCode::UNAUTHORIZED
    );
    host.daemon.shutdown().await;
}
