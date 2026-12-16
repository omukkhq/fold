#![cfg(test)]

use std::collections::BTreeMap;
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};

use serde_json::json;

use crate::common::acceptance::{Harness, main_copies_dir, read_tree};
use crate::flow_tests::{copy_report, ready_feature};

const ENDPOINT: (&str, &str) = ("src/login.txt", "POST /login\n");

fn mode(path: &Path) -> u32 {
    std::fs::symlink_metadata(path)
        .unwrap()
        .permissions()
        .mode()
        & 0o777
}

/// Acceptance 93: the main agent makes a copy of main for a flow test, a proposal integrates while the copy is in use, and the copy still holds the first revision; a second copy holds the new one, and the main agent removes the first copy when the test is over.
#[tokio::test]
async fn acceptance_93_a_copy_of_main_keeps_its_revision_while_a_proposal_integrates() {
    let mut harness = Harness::start_without_leads().await;
    harness.make_main("frontend").await;
    harness.lead_area("backend").await;
    let feature = ready_feature(&harness, "Read the welcome page").await;

    let made = harness
        .call("frontend", "create_main_copy", json!({}))
        .await;
    assert_eq!(made["copy"], "r1-1", "{made}");
    assert_eq!(made["revision"], "r1");
    assert!(made["origin"].as_str().is_some_and(|s| !s.is_empty()));
    assert_eq!(
        made["holds"],
        "no shared path of the project, and no other ignored file of the project, such as installed dependencies"
    );
    let copy = PathBuf::from(made["path"].as_str().unwrap());
    let copies = main_copies_dir(&harness.project).join("demo");
    assert_eq!(copy, copies.join("r1-1"));
    assert!(copy.is_absolute());
    assert!(
        !copy.starts_with(harness.root()),
        "outside the project folder"
    );
    let first = BTreeMap::from([("README.md".to_owned(), b"# demo\n".to_vec())]);
    assert_eq!(read_tree(&copy), first);
    assert!(!copy.join(".fold").exists(), "no .fold folder in a copy");
    for level in [&copy, &copies, &main_copies_dir(&harness.project)] {
        assert_eq!(mode(level), 0o700, "{}", level.display());
    }

    let task = harness
        .create_task("backend", "Add the login endpoint")
        .await;
    let work = harness.start_work("backend", &task).await;
    work.write(&[ENDPOINT]);
    let proposal = harness
        .propose("backend", &work, "Add the login endpoint")
        .await;
    harness.give_review("review", &proposal).await;
    harness.approve(&proposal).await;
    let integrated = harness
        .call(
            "review",
            "integrate_proposal",
            json!({"id": proposal, "expected_version": 1}),
        )
        .await;
    assert_eq!(integrated["revision"], "r2", "{integrated}");

    assert_eq!(
        read_tree(&copy),
        first,
        "an integration never changes a copy"
    );
    let second = harness
        .call("frontend", "create_main_copy", json!({}))
        .await;
    assert_eq!(second["copy"], "r2-1", "{second}");
    assert_ne!(second["origin"], made["origin"]);
    let mut newer = first.clone();
    newer.insert(ENDPOINT.0.to_owned(), ENDPOINT.1.as_bytes().to_vec());
    assert_eq!(
        read_tree(Path::new(second["path"].as_str().unwrap())),
        newer
    );

    let removed = harness
        .call("frontend", "remove_main_copy", json!({"copy": "r1-1"}))
        .await;
    assert_eq!(removed, json!({"copy": "r1-1", "removed": true}));
    assert!(!copy.exists());
    assert!(!copies.join("r1-1.created").exists());
    assert!(copies.join("r2-1").exists(), "the other copy stays");
    let again = harness
        .refused("frontend", "remove_main_copy", json!({"copy": "r1-1"}))
        .await;
    assert_eq!(again["code"], "workspace_not_found", "{again}");

    // The endpoint is unrelated. Neither an advance of main, another copy nor
    // removing the tested files changes what the original test covered.
    let result = harness
        .call(
            "frontend",
            "record_flow_test",
            copy_report(&feature, &made, true, "Read the welcome page offline"),
        )
        .await;
    assert_eq!(result["done"], true, "{result}");
    let view = harness
        .call("frontend", "get_task", json!({"id": feature}))
        .await;
    let test = &view["flow_tests"][0];
    assert_eq!(test["origin"], made["origin"]);
    assert_eq!(test["revision"], "r1");
    assert_eq!(test["current"], true);
}
