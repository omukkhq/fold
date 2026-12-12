#![cfg(test)]

use std::fs;
use std::os::unix::fs::symlink;
use std::path::{Path, PathBuf};

use fold_core::{Actor, HumanName};
use fold_daemon::services::workspaces::{
    SharedFileChange, TextEdit, WorkspaceError, WorkspaceService,
};
use serde_json::json;

use crate::common::acceptance::{HUMAN, Harness};

const BEFORE_WRITE: &str = "shared_file_before_write";

/// A project whose `design/` folder is shared and holds `sub/f.txt`, and a folder `outside` beside the project that holds one file.
async fn project() -> (Harness, PathBuf, tempfile::TempDir) {
    let harness = Harness::start_without_leads().await;
    harness.make_main("backend").await;
    let root = PathBuf::from(harness.root());
    let exclude = root.join(".fold/exclude");
    let mut rules = fs::read_to_string(&exclude).unwrap_or_default();
    rules.push_str("design/\n");
    fs::write(&exclude, rules).unwrap();
    fs::create_dir_all(root.join("design/sub")).unwrap();
    fs::write(root.join("design/sub/f.txt"), "one\n").unwrap();
    harness
        .call("backend", "share_paths", json!({"paths": ["design"]}))
        .await;
    let outside = tempfile::tempdir().unwrap();
    fs::write(outside.path().join("kept"), "outside\n").unwrap();
    (harness, root, outside)
}

/// Swaps the folder `design/sub` for a link to `outside` when the change reaches the failpoint between its check and its write.
fn swap_on_failpoint(root: &Path, outside: &Path) {
    let (sub, moved, target) = (
        root.join("design/sub"),
        root.join("design/sub-moved"),
        outside.to_path_buf(),
    );
    fail::cfg_callback(BEFORE_WRITE, move || {
        fs::rename(&sub, &moved).unwrap();
        symlink(&target, &sub).unwrap();
    })
    .unwrap();
}

fn link_refusal(error: WorkspaceError) {
    let WorkspaceError::Fold(error) = error else {
        panic!("{error:?}");
    };
    assert_eq!(error.code(), "invalid_path");
    let reason = error.details().and_then(|details| details.get("reason"));
    assert_eq!(reason, Some(&json!("link")));
}

fn nothing_outside(outside: &Path) {
    assert_eq!(fs::read(outside.join("kept")).unwrap(), b"outside\n");
    assert_eq!(fs::read_dir(outside).unwrap().count(), 1);
}

fn assert_moved_folder_holds_only_the_file(root: &Path) {
    assert_eq!(
        fs::read_dir(root.join("design/sub-moved"))
            .unwrap()
            .map(|entry| entry.unwrap().file_name())
            .collect::<Vec<_>>(),
        ["f.txt"],
        "no new file and no temporary file in the moved folder"
    );
}

/// A folder of the path swapped for a link to a folder outside the project after the check and before the write is refused as a link, for a new file and for a file that exists, and nothing is written outside the project or left in the moved folder.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_folder_swapped_for_a_link_before_the_write_is_refused_and_nothing_leaves_the_project() {
    let scenario = fail::FailScenario::setup();
    let (harness, root, outside) = project().await;
    let service = WorkspaceService::for_project(&harness.handle);
    let human = Actor::human(HumanName::parse(HUMAN).unwrap());

    swap_on_failpoint(&root, outside.path());
    let refused = service
        .change_shared_file(
            &human,
            "design/sub/new.txt",
            SharedFileChange::Content("new\n".to_owned()),
        )
        .await
        .unwrap_err();
    fail::remove(BEFORE_WRITE);
    link_refusal(refused);
    nothing_outside(outside.path());
    assert_moved_folder_holds_only_the_file(&root);

    fs::remove_file(root.join("design/sub")).unwrap();
    fs::rename(root.join("design/sub-moved"), root.join("design/sub")).unwrap();
    swap_on_failpoint(&root, outside.path());
    let refused = service
        .change_shared_file(
            &human,
            "design/sub/f.txt",
            SharedFileChange::Edits(vec![TextEdit {
                old_text: "one".to_owned(),
                new_text: "two".to_owned(),
            }]),
        )
        .await
        .unwrap_err();
    fail::remove(BEFORE_WRITE);
    link_refusal(refused);
    nothing_outside(outside.path());
    assert_moved_folder_holds_only_the_file(&root);
    assert_eq!(
        fs::read_to_string(root.join("design/sub-moved/f.txt")).unwrap(),
        "one\n"
    );
    scenario.teardown();
}
