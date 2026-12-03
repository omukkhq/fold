#![cfg(test)]

use std::path::PathBuf;

use axum::http::{Method, StatusCode};
use fold_core::codes;
use fold_daemon::services::projects::RecordOutcome;
use serde_json::{Value, json};

use fold_store::testing::eventually;

use crate::common::acceptance::{Harness, WAIT};
use crate::human_changes::{branch_born, file_of, git, record_as_ana};

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn only_the_main_agent_adds_patterns_and_git_and_fold_leave_the_paths_out() {
    let mut h = Harness::start().await;
    branch_born(&h).await;
    h.connect_tagged("main", &["main"]).await;
    let root = PathBuf::from(h.root());
    for (agent, code) in [
        ("frontend", codes::MAIN_AGENT_REQUIRED),
        ("review", codes::MAIN_AGENT_REQUIRED),
    ] {
        let refused = h
            .refused(
                agent,
                "add_exclude_patterns",
                json!({"patterns": ["*.log"]}),
            )
            .await;
        assert_eq!(refused["code"], code, "{agent}: {refused}");
    }
    let bad = h
        .refused(
            "main",
            "add_exclude_patterns",
            json!({"patterns": ["# a comment"]}),
        )
        .await;
    assert_eq!(bad["code"], codes::INVALID_REQUEST, "{bad}");
    let added = h
        .call(
            "main",
            "add_exclude_patterns",
            json!({"patterns": ["local/", "*.log", "local/"]}),
        )
        .await;
    assert_eq!(added["added"], json!(["local/", "*.log"]), "{added}");
    let file = std::fs::read_to_string(root.join(".fold/exclude")).unwrap();
    assert!(
        file.contains("/.fold/\n") && file.ends_with("local/\n*.log\n"),
        "{file}"
    );
    assert_eq!(
        std::fs::read_link(root.join(".git/info/exclude")).unwrap(),
        std::path::Path::new("../../.fold/exclude")
    );

    // The human's own files that the rules exclude reach neither main nor Git.
    std::fs::create_dir_all(root.join("local")).unwrap();
    std::fs::write(root.join("local/notes.md"), "mine\n").unwrap();
    std::fs::write(root.join("debug.log"), "noise\n").unwrap();
    std::fs::write(root.join("plan.md"), "the plan\n").unwrap();
    let status = git(&root, &["status", "--porcelain", "--untracked-files=all"]);
    assert_eq!(status, "?? plan.md\n");
    let outcome = record_as_ana(&h).await.unwrap();
    let RecordOutcome::Recorded { files, .. } = outcome else {
        panic!("a clean record: {outcome:?}");
    };
    assert_eq!(files, ["plan.md"]);
    assert_eq!(file_of(&h, "r2", "debug.log").await, None);

    // A workspace follows the same file: an excluded file there is never recorded or proposed.
    let task = h.create_task("frontend", "Work").await;
    let work = h.start_work("frontend", &task).await;
    work.write(&[("src.txt", "code\n"), ("build.log", "noise\n")]);
    let recorded = h
        .call(
            "frontend",
            "record_changes",
            json!({"ws": work.workspace, "message": "work"}),
        )
        .await;
    let changeset = recorded["changeset"].as_str().unwrap().to_owned();
    let compared = h
        .call(
            "frontend",
            "compare_revisions",
            json!({"from": "r2", "to": changeset}),
        )
        .await;
    let paths: Vec<&str> = compared["files"]
        .as_array()
        .unwrap()
        .iter()
        .map(|file| file["path"].as_str().unwrap())
        .collect();
    assert_eq!(paths, ["src.txt"]);

    // A pattern the main agent adds takes effect in the live state of every workspace at once.
    work.write(&[("trace.out", "noise\n")]);
    let ws: fold_core::WorkspaceId = work.workspace.parse().unwrap();
    let lists_trace = || {
        h.handle.live.get(ws).is_some_and(|live| {
            live.view
                .files
                .iter()
                .any(|file| file.path.as_str() == "trace.out")
        })
    };
    eventually(WAIT, async || {
        if lists_trace() {
            Ok(())
        } else {
            Err("not yet")
        }
    })
    .await;
    h.call(
        "main",
        "add_exclude_patterns",
        json!({"patterns": ["*.out"]}),
    )
    .await;
    assert!(!lists_trace());
}

async fn exclude(
    h: &Harness,
    method: Method,
    route: &str,
    body: Option<&Value>,
) -> (StatusCode, Value) {
    h.socket(method, &format!("/api/v1/projects/demo/{route}"), body)
        .await
}

/// A human lists, adds and removes the patterns of `.fold/exclude` over the socket with the checks of the agents' tool: fold's own line and the line of a shared folder stay, a bad pattern is refused with its index, and the next record follows the file at once.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_human_lists_adds_and_removes_exclude_patterns() {
    let h = Harness::start().await;
    branch_born(&h).await;
    let root = PathBuf::from(h.root());
    let (status, listed) = exclude(&h, Method::GET, "exclude", None).await;
    assert_eq!(status, StatusCode::OK, "{listed}");
    let before: Vec<String> = serde_json::from_value(listed["patterns"].clone()).unwrap();
    assert!(
        !before
            .iter()
            .any(|line| line == "/.fold/" || line.starts_with('#'))
    );

    let (status, added) = exclude(
        &h,
        Method::POST,
        "exclude",
        Some(&json!({"patterns": ["local/", "*.log", "local/"]})),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{added}");
    assert_eq!(added["added"], json!(["local/", "*.log"]));
    let (_, listed) = exclude(&h, Method::GET, "exclude", None).await;
    let mut expected = before.clone();
    expected.extend(["local/".to_owned(), "*.log".to_owned()]);
    assert_eq!(listed["patterns"], json!(expected));
    std::fs::create_dir_all(root.join("local")).unwrap();
    std::fs::write(root.join("local/notes.md"), "mine\n").unwrap();

    // The checks of the tool, each with the field and the index of the pattern.
    for (patterns, index) in [
        (json!([]), None),
        (json!(["ok/", "# a comment"]), Some(1)),
        (json!(["!/.fold/"]), Some(0)),
    ] {
        for route in ["exclude", "exclude/remove"] {
            let (status, refused) = exclude(
                &h,
                Method::POST,
                route,
                Some(&json!({"patterns": patterns})),
            )
            .await;
            assert_eq!(status, StatusCode::BAD_REQUEST, "{route}: {refused}");
            assert_eq!(
                refused["error"]["code"],
                codes::INVALID_REQUEST,
                "{refused}"
            );
            assert_eq!(
                refused["error"]["details"]["field"], "patterns",
                "{refused}"
            );
            if let Some(index) = index {
                assert_eq!(refused["error"]["details"]["index"], index, "{refused}");
            }
        }
    }

    // The line of a shared folder goes only with the unshare.
    std::fs::create_dir_all(root.join("design")).unwrap();
    let (status, body) = exclude(
        &h,
        Method::POST,
        "exclude",
        Some(&json!({"patterns": ["design/"]})),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    let (status, body) = exclude(
        &h,
        Method::POST,
        "share",
        Some(&json!({"paths": ["design/"]})),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    let shared_line = std::fs::read_to_string(root.join(".fold/shared-excludes")).unwrap();
    let shared_line = shared_line.lines().next().unwrap().to_owned();
    let (status, refused) = exclude(
        &h,
        Method::POST,
        "exclude/remove",
        Some(&json!({"patterns": ["*.log", shared_line]})),
    )
    .await;
    assert_eq!(status, StatusCode::BAD_REQUEST, "{refused}");
    assert_eq!(
        refused["error"]["details"]["reason"], "shared_path",
        "{refused}"
    );
    assert_eq!(refused["error"]["details"]["index"], 1, "{refused}");

    // A remove takes out the lines it names, leaves fold's own line, and the next record sees the folder again.
    let (status, removed) = exclude(
        &h,
        Method::POST,
        "exclude/remove",
        Some(&json!({"patterns": ["local/", "/.fold/", "absent/"]})),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{removed}");
    assert_eq!(removed["removed"], json!(["local/"]));
    let file = std::fs::read_to_string(root.join(".fold/exclude")).unwrap();
    assert!(file.lines().any(|line| line == "/.fold/"), "{file}");
    let outcome = record_as_ana(&h).await.unwrap();
    let RecordOutcome::Recorded { files, .. } = outcome else {
        panic!("a clean record: {outcome:?}");
    };
    assert_eq!(files, ["local/notes.md"]);

    // No agent but the main agent removes a pattern; an area lead is refused before the file is read.
    let lead = fold_core::Actor::Agent(fold_core::AgentActor {
        agent: fold_core::AgentName::parse("frontend").unwrap(),
        worker: fold_core::WorkerName::parse("frontend").unwrap(),
        tags: Vec::new(),
    });
    let refused = fold_daemon::services::workspaces::WorkspaceService::for_project(&h.handle)
        .remove_exclude_patterns(&lead, vec!["*.log".to_owned()])
        .await
        .unwrap_err();
    assert_eq!(refused.code(), Some(codes::MAIN_AGENT_REQUIRED));
    assert!(
        std::fs::read_to_string(root.join(".fold/exclude"))
            .unwrap()
            .contains("*.log\n")
    );

    // Over HTTP a signed-in human lists the patterns, and the writes are socket only.
    let (status, listed) = h
        .http(Method::GET, "/api/v1/projects/demo/exclude", None, "ana")
        .await;
    assert_eq!(status, StatusCode::OK, "{listed}");
    let (status, _) = h
        .http(
            Method::POST,
            "/api/v1/projects/demo/exclude",
            Some(&json!({"patterns": ["x/"]})),
            "ana",
        )
        .await;
    assert_eq!(status, StatusCode::NOT_FOUND);
}
