#![cfg(test)]

use std::os::unix::fs::{PermissionsExt, symlink};
use std::path::{Path, PathBuf};
use std::time::Duration;

use fold_core::roles::Role;
use fold_store::testing::execute;
use fold_vcs::paths::RepoPath;
use fold_vcs::shared::write_shared;
use serde_json::{Value, json};

use crate::common::acceptance::{Harness, main_copies_dir};
use crate::common::roles::give_role;
use crate::flow_tests::{copy_report, ready_feature};

const MAIN: &str = "frontend";
const DAY: Duration = Duration::from_millis(24 * 60 * 60 * 1000);
const MS: Duration = Duration::from_millis(1);

/// `frontend` is the main agent, `backend` an area lead, `review` a reviewer, `builder` a task worker, `triage` the review lead and `loner` a session without a role.
async fn project() -> Harness {
    with_roles(Harness::start_without_leads().await).await
}

/// [`project`] with `files` on main's first revision.
async fn project_with(files: &[(&str, &str)]) -> Harness {
    with_roles(Harness::start_with_files(Default::default(), files).await).await
}

async fn with_roles(mut h: Harness) -> Harness {
    h.make_main(MAIN).await;
    h.lead_area("backend").await;
    give_role(&h.handle.store, "builder", Role::TaskWorker, None).await;
    give_role(&h.handle.store, "triage", Role::ReviewLead, None).await;
    for agent in ["builder", "triage", "loner"] {
        h.connect(agent).await;
    }
    h
}

fn copies(h: &Harness) -> PathBuf {
    main_copies_dir(&h.project).join("demo")
}

async fn make(h: &Harness) -> (String, PathBuf) {
    let made = h.call(MAIN, "create_main_copy", json!({})).await;
    (
        made["copy"].as_str().unwrap().to_owned(),
        PathBuf::from(made["path"].as_str().unwrap()),
    )
}

fn advance(h: &Harness, by: Duration) {
    h.project.clock().advance(by).unwrap();
}

/// Names in the copies folder, sorted.
fn listed(h: &Harness) -> Vec<String> {
    let mut names: Vec<String> = std::fs::read_dir(copies(h))
        .unwrap()
        .map(|entry| entry.unwrap().file_name().to_string_lossy().into_owned())
        .collect();
    names.sort();
    names
}

/// A folder in `dir` whose entries the daemon's user cannot remove, as files that a container owns; `None` when the test runs with the rights to remove them anyway, such as root.
fn locked_folder(dir: &Path) -> Option<PathBuf> {
    let locked = dir.join("data");
    std::fs::create_dir(&locked).unwrap();
    std::fs::write(locked.join("db"), b"rows").unwrap();
    std::fs::set_permissions(&locked, std::fs::Permissions::from_mode(0o500)).unwrap();
    if std::fs::write(locked.join("probe"), b"").is_ok() {
        unlock(&locked);
        return None;
    }
    Some(locked)
}

fn unlock(locked: &Path) {
    std::fs::set_permissions(locked, std::fs::Permissions::from_mode(0o700)).unwrap();
}

#[tokio::test]
async fn only_the_main_agent_makes_or_removes_a_copy_of_main() {
    let h = project().await;
    let (copy, _) = make(&h).await;
    for (agent, code) in [
        ("loner", "orchestrator_required"),
        ("backend", "main_agent_required"),
        ("triage", "main_agent_required"),
        ("review", "main_agent_required"),
        ("builder", "main_agent_required"),
    ] {
        for (tool, arguments) in [
            ("create_main_copy", json!({})),
            ("remove_main_copy", json!({"copy": copy})),
        ] {
            let refused = h.refused(agent, tool, arguments).await;
            assert_eq!(refused["code"], code, "{agent} {tool}: {refused}");
            let hint = refused["hint"].as_str().unwrap();
            if agent == "builder" || agent == "review" {
                assert!(hint.contains("your area lead"), "{agent}: {hint}");
            } else {
                assert_eq!(
                    hint,
                    "ask the main agent, which makes and removes the copies of main"
                );
            }
        }
    }
    assert_eq!(listed(&h), [copy.clone(), format!("{copy}.created")]);
}

#[tokio::test]
async fn a_copy_name_must_be_exact_and_there() {
    let h = project().await;
    let (_, path) = make(&h).await;
    for name in [
        "",
        "r1",
        "r1-01",
        "r1-0",
        "../r1-1",
        "r1-1/..",
        "/tmp",
        "r1-1.created",
    ] {
        let refused = h
            .refused(MAIN, "remove_main_copy", json!({"copy": name}))
            .await;
        assert_eq!(refused["code"], "invalid_id", "{name:?}: {refused}");
        assert_eq!(refused["details"]["field"], "copy");
    }
    let missing = h
        .refused(MAIN, "remove_main_copy", json!({"copy": "r9-1"}))
        .await;
    assert_eq!(missing["code"], "workspace_not_found", "{missing}");
    assert_eq!(missing["details"]["copy"], "r9-1");
    assert!(path.exists(), "no refusal removes a copy");
}

#[tokio::test]
async fn copies_of_one_revision_get_the_next_numbers() {
    let h = project().await;
    assert_eq!(make(&h).await.0, "r1-1");
    assert_eq!(make(&h).await.0, "r1-2");
    h.call(MAIN, "remove_main_copy", json!({"copy": "r1-1"}))
        .await;
    assert_eq!(make(&h).await.0, "r1-3");
}

#[tokio::test]
async fn removing_every_copy_then_restarting_and_expiring_copies_never_reuses_a_name() {
    let mut h = project().await;
    let task = ready_feature(&h, "Read the welcome page").await;
    let first = h.call(MAIN, "create_main_copy", json!({})).await;
    h.call(MAIN, "remove_main_copy", json!({"copy": first["copy"]}))
        .await;
    assert!(listed(&h).is_empty());
    let second = h.call(MAIN, "create_main_copy", json!({})).await;
    assert_eq!(second["copy"], "r1-2");
    h.call(MAIN, "remove_main_copy", json!({"copy": second["copy"]}))
        .await;
    h.restart().await;
    let third = h.call(MAIN, "create_main_copy", json!({})).await;
    assert_eq!(third["copy"], "r1-3");

    advance(&h, DAY + MS);
    let fourth = h.call(MAIN, "create_main_copy", json!({})).await;
    assert_eq!(fourth["copy"], "r1-4");
    assert_eq!(listed(&h), ["r1-4", "r1-4.created"]);
    for old in [&first, &second, &third] {
        let mut mixed = copy_report(&task, &fourth, true, "Read it");
        mixed["origin"] = old["origin"].clone();
        let error = h.refused(MAIN, "record_flow_test", mixed).await;
        assert_eq!(error["code"], "flow_origin_invalid", "{error}");
    }
    // The expired files are gone, but the revision and the proof still belong to that test.
    let result = h
        .call(
            MAIN,
            "record_flow_test",
            copy_report(&task, &third, true, "Read it"),
        )
        .await;
    assert_eq!(result["done"], true, "{result}");
    let view = h.call(MAIN, "get_task", json!({"id": task})).await;
    assert_eq!(view["flow_tests"][0]["origin"], third["origin"]);
}

#[tokio::test]
async fn failed_registration_discards_the_placed_files_and_spends_the_name_without_issuing_proof() {
    let h = project().await;
    execute(&h.handle.store, "CREATE TRIGGER reject_origin BEFORE INSERT ON flow_test_origins BEGIN SELECT RAISE(ABORT, 'registration failed'); END;").await;
    h.refused(MAIN, "create_main_copy", json!({})).await;
    assert!(listed(&h).is_empty());
    let usable: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM flow_test_origins")
        .fetch_one(h.handle.store.read())
        .await
        .unwrap();
    assert_eq!(usable, 0);

    execute(&h.handle.store, "DROP TRIGGER reject_origin").await;
    assert_eq!(make(&h).await.0, "r1-2");
}

#[tokio::test]
async fn startup_reserves_a_legacy_marker_before_sweeping_it_even_without_its_folder() {
    let mut h = project().await;
    let dir = copies(&h);
    let task = ready_feature(&h, "Read the welcome page").await;
    h.stop().await;
    std::fs::create_dir_all(dir.join("r1-5")).unwrap();
    std::fs::write(
        dir.join("r1-5.created"),
        h.project.now().as_millis().to_string(),
    )
    .unwrap();
    std::fs::write(dir.join("r1-8.created"), "unreadable").unwrap();
    h.start_again().await;
    h.connect(MAIN).await;
    let copy = h.call(MAIN, "create_main_copy", json!({})).await;
    assert_eq!(copy["copy"], "r1-9");
    assert_eq!(listed(&h), ["r1-5", "r1-5.created", "r1-9", "r1-9.created"]);

    // A surviving pre-upgrade folder has a name but no authority to certify a test.
    let mut legacy = copy_report(&task, &copy, true, "Read it");
    legacy["copy"] = json!("r1-5");
    let refused = h.refused(MAIN, "record_flow_test", legacy).await;
    assert_eq!(refused["code"], "flow_origin_invalid", "{refused}");
    assert_eq!(h.completions(&task).await, 0);
}

#[tokio::test]
async fn a_failed_removal_names_the_path_and_keeps_the_time() {
    let h = project().await;
    let (copy, path) = make(&h).await;
    let Some(locked) = locked_folder(&path) else {
        return;
    };
    let refused = h
        .refused(MAIN, "remove_main_copy", json!({"copy": copy}))
        .await;
    assert_eq!(refused["code"], "workspace_io", "{refused}");
    assert_eq!(
        refused["details"]["path"].as_str().unwrap(),
        path.to_string_lossy()
    );
    assert!(refused["hint"].as_str().unwrap().contains("[preview] down"));
    assert!(copies(&h).join(format!("{copy}.created")).exists());
    unlock(&locked);
    h.call(MAIN, "remove_main_copy", json!({"copy": copy}))
        .await;
    assert!(listed(&h).is_empty(), "{:?}", listed(&h));
}

#[tokio::test]
async fn a_create_removes_the_copies_older_than_a_day_and_what_a_stopped_make_left() {
    let h = project().await;
    let (old, _) = make(&h).await;
    advance(&h, DAY / 2);
    let (young, _) = make(&h).await;
    let dir = copies(&h);
    std::fs::create_dir(dir.join("r1-7")).unwrap();
    std::fs::create_dir(dir.join(".new-1-1")).unwrap();
    std::fs::write(dir.join("notes.txt"), b"kept").unwrap();
    advance(&h, DAY / 2 + MS);
    let (newest, _) = make(&h).await;
    assert_eq!(
        (old.as_str(), young.as_str(), newest.as_str()),
        ("r1-1", "r1-2", "r1-8")
    );
    assert_eq!(
        listed(&h),
        ["notes.txt", "r1-2", "r1-2.created", "r1-8", "r1-8.created"]
    );
}

#[tokio::test]
async fn a_copy_of_exactly_one_day_stays() {
    let h = project().await;
    let (copy, path) = make(&h).await;
    advance(&h, DAY);
    make(&h).await;
    assert!(path.exists(), "{copy} is not older than a day");
}

#[tokio::test]
async fn a_failed_cleanup_never_fails_the_create() {
    let h = project().await;
    let (_, path) = make(&h).await;
    let Some(locked) = locked_folder(&path) else {
        return;
    };
    advance(&h, DAY + MS);
    let made: Value = h.call(MAIN, "create_main_copy", json!({})).await;
    assert_eq!(made["copy"], "r1-2");
    assert!(path.exists(), "the copy that could not be removed stays");
    unlock(&locked);
}

#[tokio::test]
async fn the_project_open_removes_the_copies_older_than_a_day() {
    let mut h = project().await;
    let (_, old) = make(&h).await;
    advance(&h, DAY / 2);
    let (_, young) = make(&h).await;
    advance(&h, DAY / 2 + MS);
    h.start_again().await;
    // The open starts the cleanup in its own task and does not wait for it.
    tokio::time::timeout(Duration::from_secs(10), async {
        while old.exists() {
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    })
    .await
    .expect("the open removes the old copy");
    assert!(young.exists());
}

#[tokio::test]
async fn a_project_that_leaves_fold_takes_its_copies_with_it() {
    let h = project().await;
    make(&h).await;
    assert!(copies(&h).exists());
    let removed = h
        .state
        .projects
        .remove_for_person(h.project.registry(), "demo", h.project.now())
        .await
        .unwrap();
    assert!(removed);
    assert!(!copies(&h).exists());
    assert!(
        main_copies_dir(&h.project).exists(),
        "other projects' copies stay"
    );
}

fn share(h: &Harness, paths: &[&str]) {
    let paths: Vec<RepoPath> = paths
        .iter()
        .map(|path| RepoPath::parse(path.as_bytes()).unwrap())
        .collect();
    write_shared(&h.project.paths().fold_dir(), &paths).unwrap();
}

#[tokio::test]
async fn a_copy_gets_a_real_copy_of_each_shared_path() {
    let h = project().await;
    let root = PathBuf::from(h.root());
    std::fs::create_dir_all(root.join("design/inner")).unwrap();
    std::fs::write(root.join("design/inner/a.txt"), b"a").unwrap();
    symlink("inner/a.txt", root.join("design/to-a")).unwrap();
    std::fs::write(root.join(".env"), b"KEY=1").unwrap();
    symlink(".env", root.join("env-link")).unwrap();
    symlink("design", root.join("linked")).unwrap();
    std::fs::write(root.join("README.md"), b"# changed in the folder\n").unwrap();
    share(
        &h,
        &[
            ".env",
            "design",
            "env-link",
            "gone",
            "linked/inner",
            "README.md",
        ],
    );

    let made = h.call(MAIN, "create_main_copy", json!({})).await;
    assert_eq!(
        made["holds"],
        "a copy of the shared paths .env, design; no other ignored file of the project, such as installed dependencies"
    );
    let copy = PathBuf::from(made["path"].as_str().unwrap());
    let env = std::fs::symlink_metadata(copy.join(".env")).unwrap();
    assert!(env.is_file(), "a real file, never a link");
    assert_eq!(std::fs::read(copy.join(".env")).unwrap(), b"KEY=1");
    assert!(
        std::fs::symlink_metadata(copy.join("design"))
            .unwrap()
            .is_dir()
    );
    assert_eq!(
        std::fs::read(copy.join("design/inner/a.txt")).unwrap(),
        b"a"
    );
    assert_eq!(
        std::fs::read_link(copy.join("design/to-a")).unwrap(),
        Path::new("inner/a.txt"),
        "a link inside a shared folder stays a link"
    );
    for left_out in ["env-link", "gone", "linked"] {
        assert!(
            std::fs::symlink_metadata(copy.join(left_out)).is_err(),
            "{left_out}"
        );
    }
    assert_eq!(
        std::fs::read(copy.join("README.md")).unwrap(),
        b"# demo\n",
        "a tracked file keeps main's version"
    );

    std::fs::write(root.join(".env"), b"KEY=2").unwrap();
    assert_eq!(
        std::fs::read(copy.join(".env")).unwrap(),
        b"KEY=1",
        "the copy is not the project folder's file"
    );
}

#[tokio::test]
async fn a_shared_path_that_cannot_be_read_leaves_no_copy() {
    let h = project().await;
    let root = PathBuf::from(h.root());
    let secret = root.join("design/secret");
    std::fs::create_dir_all(&secret).unwrap();
    std::fs::write(secret.join("key"), b"k").unwrap();
    share(&h, &["design"]);
    std::fs::set_permissions(&secret, std::fs::Permissions::from_mode(0o000)).unwrap();
    if std::fs::read_dir(&secret).is_ok() {
        unlock(&secret);
        return;
    }
    let refused = h.refused(MAIN, "create_main_copy", json!({})).await;
    unlock(&secret);
    assert_eq!(refused["code"], "workspace_io", "{refused}");
    assert_eq!(refused["details"]["path"], "design/secret");
    assert!(listed(&h).is_empty(), "{:?}", listed(&h));
}

#[tokio::test]
async fn a_read_only_shared_folder_never_stops_the_removal() {
    let h = project().await;
    let root = PathBuf::from(h.root());
    let fixed = root.join("assets/fixed");
    std::fs::create_dir_all(&fixed).unwrap();
    std::fs::write(fixed.join("logo.svg"), b"<svg/>").unwrap();
    std::fs::set_permissions(&fixed, std::fs::Permissions::from_mode(0o555)).unwrap();
    share(&h, &["assets"]);
    let (copy, path) = make(&h).await;
    unlock(&fixed);
    assert_eq!(
        std::fs::read(path.join("assets/fixed/logo.svg")).unwrap(),
        b"<svg/>"
    );
    h.call(MAIN, "remove_main_copy", json!({"copy": copy}))
        .await;
    assert!(!path.exists());
}

#[tokio::test]
async fn a_project_whose_fold_was_deleted_takes_its_copies_with_it() {
    let h = project().await;
    make(&h).await;
    std::fs::remove_dir_all(h.project.paths().fold_dir()).unwrap();
    let row = fold_store::projects::ProjectRow {
        slug: "demo".to_owned(),
        name: "Demo".to_owned(),
        root: h.root().to_owned(),
    };
    assert!(h.state.projects.remove_if_deleted(&row).await);
    assert!(!copies(&h).exists());
}

/// A file outside every copy that a `[preview]` `down` appends to, so its runs show after the copy is gone.
fn down_log() -> (tempfile::TempDir, PathBuf) {
    let dir = tempfile::tempdir().unwrap();
    let log = dir.path().join("down.log");
    (dir, log)
}

fn preview_down(run: &str) -> String {
    format!(
        "[preview]\nup = \"true\"\ndown = {}\nurl = \"http://localhost:8080\"\n",
        toml_literal(run)
    )
}

fn toml_literal(text: &str) -> String {
    format!("'{text}'")
}

fn runs(log: &Path) -> String {
    std::fs::read_to_string(log).unwrap_or_default()
}

#[tokio::test]
async fn a_create_runs_the_recorded_preview_down_in_an_expired_copy_before_it_goes() {
    let (_dir, log) = down_log();
    let checks = preview_down(&format!(
        "echo \"main $FOLD_WORKSPACE $(pwd -P)\" >> {}",
        log.display()
    ));
    let h = project_with(&[("fold-checks.toml", &checks)]).await;
    let (old, path) = make(&h).await;
    // The copy's own file never chooses the command.
    std::fs::write(
        path.join("fold-checks.toml"),
        preview_down(&format!("echo tampered >> {}", log.display())),
    )
    .unwrap();
    advance(&h, DAY + MS);
    let (newest, _) = make(&h).await;
    let real = std::fs::canonicalize(copies(&h)).unwrap().join(&old);
    assert_eq!(runs(&log), format!("main {old} {}\n", real.display()));
    assert!(!path.exists(), "the stopped copy goes");
    assert_eq!(listed(&h), [newest.clone(), format!("{newest}.created")]);
}

#[tokio::test]
async fn a_failed_preview_down_still_lets_the_expired_copy_go() {
    let (_dir, log) = down_log();
    let checks = preview_down(&format!("echo ran >> {}; exit 3", log.display()));
    let h = project_with(&[("fold-checks.toml", &checks)]).await;
    let (_, path) = make(&h).await;
    advance(&h, DAY + MS);
    make(&h).await;
    assert_eq!(runs(&log), "ran\n");
    assert!(!path.exists());
}

#[tokio::test]
async fn a_young_copy_keeps_its_preview_and_a_copy_is_stopped_once() {
    let (_dir, log) = down_log();
    let checks = preview_down(&format!("echo ran >> {}", log.display()));
    let h = project_with(&[("fold-checks.toml", &checks)]).await;
    let (_, old) = make(&h).await;
    advance(&h, DAY);
    make(&h).await;
    assert_eq!(runs(&log), "", "a copy of exactly one day is not stopped");
    assert!(old.exists());
    advance(&h, MS);
    make(&h).await;
    make(&h).await;
    assert_eq!(runs(&log), "ran\n");
}

#[tokio::test]
async fn the_project_open_stops_an_expired_copy_before_it_removes_it() {
    let (_dir, log) = down_log();
    let checks = preview_down(&format!("echo \"$FOLD_WORKSPACE\" >> {}", log.display()));
    let mut h = project_with(&[("fold-checks.toml", &checks)]).await;
    let (copy, path) = make(&h).await;
    advance(&h, DAY + MS);
    h.start_again().await;
    tokio::time::timeout(Duration::from_secs(10), async {
        while path.exists() {
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    })
    .await
    .expect("the open removes the expired copy");
    assert_eq!(runs(&log), format!("{copy}\n"));
}
