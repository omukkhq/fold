#![cfg(test)]

use std::fs;
use std::os::unix::fs::{PermissionsExt, symlink};
use std::path::{Path, PathBuf};
use std::time::{Duration, SystemTime};

use axum::http::{Method, StatusCode};
use fold_core::{Actor, AgentName, HumanName, Timestamp};
use fold_daemon::services::workspaces::{
    SharedFileChange, TextEdit, WorkspaceError, WorkspaceService,
};
use fold_vcs::diff::MAX_INLINE_BYTES;
use serde_json::{Value, json};

use crate::common::acceptance::{HUMAN, Harness, SLUG, WAIT, body};

const MAIN: &str = "backend";
const WORKER: &str = "frontend";

/// A project whose `design/` folder and `secret.env` file are shared, with `home.pen` and `secret.env` in them, and `notes.md` that stays unshared.
async fn project() -> (Harness, PathBuf) {
    let harness = Harness::start_without_leads().await;
    harness.make_main(MAIN).await;
    let root = PathBuf::from(harness.root());
    let exclude = root.join(".fold/exclude");
    let mut rules = fs::read_to_string(&exclude).unwrap_or_default();
    rules.push_str("design/\nsecret.env\nnotes.md\n");
    fs::write(&exclude, rules).unwrap();
    fs::create_dir_all(root.join("design")).unwrap();
    fs::write(root.join("design/home.pen"), "home v1\nhome v1 end\n").unwrap();
    fs::write(root.join("secret.env"), "KEY=1\n").unwrap();
    fs::write(root.join("notes.md"), "notes\n").unwrap();
    harness
        .call(
            MAIN,
            "share_paths",
            json!({"paths": ["design", "secret.env"]}),
        )
        .await;
    (harness, root)
}

/// The error object of a refused call: its code, its `reason` detail and its hint.
async fn refused(
    harness: &Harness,
    agent: &str,
    arguments: Value,
) -> (String, Option<String>, String) {
    let result = harness
        .call_raw(agent, "change_shared_file", arguments)
        .await;
    assert_eq!(result.is_error, Some(true), "{result:?}");
    let error = body(&result)["error"].clone();
    (
        error["code"].as_str().unwrap().to_owned(),
        error["details"]["reason"].as_str().map(str::to_owned),
        error["hint"].as_str().unwrap_or_default().to_owned(),
    )
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn edits_replace_text_once_and_a_whole_write_replaces_the_file() {
    let (harness, root) = project().await;
    fs::set_permissions(root.join("secret.env"), fs::Permissions::from_mode(0o600)).unwrap();

    let result = harness
        .call(
            MAIN,
            "change_shared_file",
            json!({"path": "secret.env", "edits": [
                {"old_text": "KEY=1", "new_text": "KEY=22"},
                {"old_text": "22", "new_text": "333"},
            ]}),
        )
        .await;
    assert_eq!(
        result,
        json!({"path": "secret.env", "size_before": 6, "size_after": 8, "edits": 2})
    );
    assert_eq!(
        fs::read_to_string(root.join("secret.env")).unwrap(),
        "KEY=333\n"
    );
    assert_eq!(
        fs::metadata(root.join("secret.env"))
            .unwrap()
            .permissions()
            .mode()
            & 0o7777,
        0o600
    );

    let whole = harness
        .call(
            MAIN,
            "change_shared_file",
            json!({"path": "./design//home.pen", "content": "brand new\n"}),
        )
        .await;
    assert_eq!(
        whole,
        json!({"path": "design/home.pen", "size_before": 20, "size_after": 10, "edits": 0})
    );
    assert_eq!(
        fs::read_to_string(root.join("design/home.pen")).unwrap(),
        "brand new\n"
    );
    let left: Vec<String> = fs::read_dir(root.join("design"))
        .unwrap()
        .map(|entry| entry.unwrap().file_name().into_string().unwrap())
        .collect();
    assert_eq!(left, ["home.pen"], "no temporary file stays");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_new_file_is_made_in_a_shared_folder_and_a_worker_reads_it_through_its_link() {
    let (mut harness, root) = project().await;
    harness.lead_area(WORKER).await;
    let task = harness.create_task(WORKER, "design").await;
    let work = harness.start_work(WORKER, &task).await;
    assert!(
        work.dir.join("design").exists(),
        "the link exists after the share"
    );

    let made = harness
        .call(
            MAIN,
            "change_shared_file",
            json!({"path": "design/brief.md", "content": "the brief\n"}),
        )
        .await;
    assert_eq!(
        made,
        json!({"path": "design/brief.md", "size_before": null, "size_after": 10, "edits": 0})
    );
    let mode = fs::metadata(root.join("design/brief.md"))
        .unwrap()
        .permissions()
        .mode();
    assert_eq!(mode & 0o600, 0o600);
    assert_eq!(
        fs::read_to_string(work.dir.join("design/brief.md")).unwrap(),
        "the brief\n"
    );

    harness
        .call(
            MAIN,
            "change_shared_file",
            json!({"path": "design/brief.md", "edits": [{"old_text": "brief", "new_text": "plan"}]}),
        )
        .await;
    assert_eq!(
        fs::read_to_string(work.dir.join("design/brief.md")).unwrap(),
        "the plan\n"
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn each_refusal_has_a_stable_code_and_a_hint() {
    let (harness, root) = project().await;
    let outside = root.join("elsewhere");
    fs::create_dir_all(&outside).unwrap();
    fs::write(outside.join("f.md"), "x").unwrap();
    symlink(root.join("design/home.pen"), root.join("design/link.pen")).unwrap();
    symlink(&outside, root.join("design/out")).unwrap();
    fs::create_dir(root.join("design/sub")).unwrap();
    fs::write(root.join("design/dup.md"), "a b a\n").unwrap();
    fs::write(root.join("design/over.md"), "aaa\n").unwrap();
    let before = fs::read(root.join("design/home.pen")).unwrap();

    let cases = [
        (
            json!({"path": "notes.md", "content": "x"}),
            "path_not_shared",
            None,
        ),
        (
            json!({"path": "../x", "content": "x"}),
            "invalid_path",
            None,
        ),
        (
            json!({"path": "/etc/passwd", "content": "x"}),
            "invalid_path",
            None,
        ),
        (
            json!({"path": ".fold/shared", "content": "x"}),
            "invalid_path",
            None,
        ),
        (
            json!({"path": "design/link.pen", "content": "x"}),
            "invalid_path",
            Some("link"),
        ),
        (
            json!({"path": "design/out/f.md", "content": "x"}),
            "invalid_path",
            Some("link"),
        ),
        (
            json!({"path": "design/sub", "content": "x"}),
            "invalid_path",
            Some("not_a_file"),
        ),
        (
            json!({"path": "design/none/f.md", "content": "x"}),
            "invalid_path",
            Some("missing_folder"),
        ),
        (
            json!({"path": "secret.env/x", "content": "x"}),
            "invalid_path",
            Some("not_a_folder"),
        ),
        (
            json!({"path": "design/new.md", "edits": [{"old_text": "a", "new_text": "b"}]}),
            "invalid_path",
            Some("missing"),
        ),
        (
            json!({"path": "design/dup.md", "edits": [{"old_text": "a", "new_text": "b"}]}),
            "invalid_request",
            Some("edit_ambiguous"),
        ),
        (
            json!({"path": "design/over.md", "edits": [{"old_text": "aa", "new_text": "b"}]}),
            "invalid_request",
            Some("edit_ambiguous"),
        ),
        (
            json!({"path": "design/dup.md", "edits": [{"old_text": "zzz", "new_text": "b"}]}),
            "invalid_request",
            Some("edit_not_found"),
        ),
        (
            json!({"path": "design/dup.md", "edits": [{"old_text": "b", "new_text": "c"}, {"old_text": "a", "new_text": "c"}]}),
            "invalid_request",
            Some("edit_ambiguous"),
        ),
        (
            json!({"path": "design/dup.md", "edits": [{"old_text": "", "new_text": "c"}]}),
            "invalid_request",
            Some("empty_old_text"),
        ),
        (
            json!({"path": "design/dup.md", "edits": []}),
            "invalid_request",
            Some("no_edits"),
        ),
        (
            json!({"path": "design/dup.md"}),
            "invalid_request",
            Some("content_xor_edits"),
        ),
        (
            json!({"path": "design/dup.md", "content": "x", "edits": [{"old_text": "a", "new_text": "b"}]}),
            "invalid_request",
            Some("content_xor_edits"),
        ),
        (
            json!({"path": "design/dup.md", "content": "a\u{0}b"}),
            "invalid_request",
            Some("not_text"),
        ),
        (
            json!({"path": "design/dup.md", "content": "a".repeat(MAX_INLINE_BYTES + 1)}),
            "invalid_request",
            Some("too_large"),
        ),
    ];
    for (arguments, code, reason) in cases {
        let (found, found_reason, hint) = refused(&harness, MAIN, arguments.clone()).await;
        assert_eq!(found, code, "{arguments}");
        assert_eq!(found_reason.as_deref(), reason, "{arguments}");
        assert!(!hint.is_empty(), "{arguments}");
        // The main agent never writes the project folder, so a refusal that only a person can get past says that the main agent asks the user.
        if matches!(
            reason,
            Some("link" | "missing_folder" | "not_text" | "too_large")
        ) {
            assert!(
                hint.contains("the main agent asks the user"),
                "{arguments}: {hint}"
            );
            assert!(!hint.contains("yourself"), "{arguments}: {hint}");
        }
    }
    // A refusal writes nothing.
    assert_eq!(fs::read(root.join("design/home.pen")).unwrap(), before);
    assert_eq!(
        fs::read_to_string(root.join("design/dup.md")).unwrap(),
        "a b a\n"
    );
    assert_eq!(
        fs::read_to_string(root.join("design/over.md")).unwrap(),
        "aaa\n"
    );
    assert_eq!(fs::read_to_string(outside.join("f.md")).unwrap(), "x");
    assert!(!root.join("design/none").exists());

    // A binary or an oversize file is refused for an edit too.
    fs::write(root.join("design/bin.dat"), [0u8, 1, 2]).unwrap();
    let (code, reason, _) = refused(
        &harness,
        MAIN,
        json!({"path": "design/bin.dat", "edits": [{"old_text": "a", "new_text": "b"}]}),
    )
    .await;
    assert_eq!(
        (code.as_str(), reason.as_deref()),
        ("invalid_request", Some("not_text"))
    );
    fs::write(
        root.join("design/big.txt"),
        vec![b'a'; MAX_INLINE_BYTES + 1],
    )
    .unwrap();
    let (code, reason, _) = refused(
        &harness,
        MAIN,
        json!({"path": "design/big.txt", "edits": [{"old_text": "a", "new_text": "b"}]}),
    )
    .await;
    assert_eq!(
        (code.as_str(), reason.as_deref()),
        ("invalid_request", Some("too_large"))
    );
    // An edit that grows the text past the limit is refused whole.
    fs::write(
        root.join("design/grow.txt"),
        format!("{}y", "x".repeat(MAX_INLINE_BYTES - 1)),
    )
    .unwrap();
    let (code, reason, _) = refused(
        &harness,
        MAIN,
        json!({"path": "design/grow.txt", "edits": [{"old_text": "y", "new_text": "yy"}]}),
    )
    .await;
    assert_eq!(
        (code.as_str(), reason.as_deref()),
        ("invalid_request", Some("too_large"))
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn only_the_main_agent_and_a_human_may_change_a_shared_file() {
    let (mut harness, root) = project().await;
    // A session without a role, a reviewer and then an area lead.
    for step in 0..3 {
        let agent = [WORKER, "review", WORKER][step];
        if step == 2 {
            harness.lead_area(WORKER).await;
        }
        let (code, _, hint) = refused(
            &harness,
            agent,
            json!({"path": "secret.env", "content": "KEY=9\n"}),
        )
        .await;
        assert_eq!(code, "main_agent_required", "{agent}");
        assert!(hint.contains("send_message"), "{agent}: {hint}");
    }
    assert_eq!(
        fs::read_to_string(root.join("secret.env")).unwrap(),
        "KEY=1\n"
    );

    let service = WorkspaceService::for_project(&harness.handle);
    let content = || SharedFileChange::Content("KEY=2\n".to_owned());
    let denied = service
        .change_shared_file(&Actor::System, "secret.env", content())
        .await
        .unwrap_err();
    assert_eq!(denied.code(), Some("main_agent_required"));
    let human = Actor::human(HumanName::parse(HUMAN).unwrap());
    let changed = service
        .change_shared_file(&human, "secret.env", content())
        .await
        .unwrap();
    assert_eq!(changed.size_after, 6);
    assert_eq!(
        fs::read_to_string(root.join("secret.env")).unwrap(),
        "KEY=2\n"
    );
    let edited = service
        .change_shared_file(
            &human,
            "secret.env",
            SharedFileChange::Edits(vec![TextEdit {
                old_text: "2".to_owned(),
                new_text: "3".to_owned(),
            }]),
        )
        .await
        .unwrap();
    assert_eq!(edited.edits, 1);
    // A human gets the same hint as the main agent, which names what a person does.
    let too_large = service
        .change_shared_file(
            &human,
            "secret.env",
            SharedFileChange::Content("a".repeat(MAX_INLINE_BYTES + 1)),
        )
        .await
        .unwrap_err();
    let WorkspaceError::Fold(too_large) = too_large else {
        panic!("{too_large:?}");
    };
    let hint = too_large.hint().unwrap_or_default();
    assert!(hint.contains("a person changes a larger one"), "{hint}");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn the_change_is_a_stored_event_with_the_path_and_the_actor_only() {
    let (harness, _root) = project().await;
    harness
        .call(
            MAIN,
            "change_shared_file",
            json!({"path": "secret.env", "content": "KEY=secret-value\n"}),
        )
        .await;
    let refused_before = harness.events().await.len();
    refused(&harness, MAIN, json!({"path": "notes.md", "content": "x"})).await;
    let events: Vec<_> = harness
        .events()
        .await
        .into_iter()
        .filter(|event| event.kind == "shared.file_changed")
        .collect();
    assert_eq!(events.len(), 1);
    assert_eq!(events[0].actor, MAIN);
    assert_eq!(events[0].data, json!({"path": "secret.env", "actor": MAIN}));
    assert!(!events[0].data.to_string().contains("secret-value"));
    let written = harness.command_events_since(refused_before).await;
    assert!(written.is_empty(), "{written:?}");
}

/// The Needs you items of `kind`.
async fn needs_you_of(harness: &Harness, kind: &str) -> Vec<Value> {
    let (status, body) = harness
        .http(
            Method::GET,
            &format!("/api/v1/projects/{SLUG}/needs-you"),
            None,
            HUMAN,
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    body["items"]
        .as_array()
        .unwrap()
        .iter()
        .filter(|item| item["kind"] == kind)
        .cloned()
        .collect()
}

fn paths_of(item: &Value) -> Vec<String> {
    item["paths"]
        .as_array()
        .unwrap()
        .iter()
        .map(|path| path.as_str().unwrap().to_owned())
        .collect()
}

/// A worker's tool call is open all the time. The tool's own writes are never its change; a write of the worker itself is, also to a file the tool wrote before.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_write_of_the_tool_is_no_change_of_a_worker_with_a_tool_call_open() {
    let (harness, root) = project().await;
    let agent = AgentName::parse(WORKER).unwrap();
    let start = Timestamp::from_system_time(SystemTime::now() - Duration::from_secs(2)).unwrap();
    harness.handle.tool_windows.open(&agent, "call-1", start);

    harness
        .call(
            MAIN,
            "change_shared_file",
            json!({"path": "design/home.pen", "edits": [{"old_text": "home v1 end", "new_text": "home v2 end"}]}),
        )
        .await;
    harness
        .call(
            MAIN,
            "change_shared_file",
            json!({"path": "design/a.md", "content": "made by the tool\n"}),
        )
        .await;
    // The worker's own write, which no guard sees, is the change that must show.
    fs::write(root.join("design/b.md"), "made by the worker\n").unwrap();

    let item = fold_store::testing::eventually(WAIT, async || {
        needs_you_of(&harness, "shared_changed")
            .await
            .into_iter()
            .next()
            .ok_or(())
    })
    .await;
    assert_eq!(paths_of(&item), ["design/b.md"]);

    // A later write of the worker to a file the tool wrote shows too: the record is the tool's stamp, never the path.
    fs::write(root.join("design/a.md"), "the worker wrote here as well\n").unwrap();
    fold_store::testing::eventually(WAIT, async || {
        let items = needs_you_of(&harness, "shared_changed").await;
        let paths = items.first().map(paths_of).unwrap_or_default();
        if paths.contains(&"design/a.md".to_owned()) {
            Ok(paths)
        } else {
            Err(())
        }
    })
    .await;
    let items = needs_you_of(&harness, "shared_changed").await;
    let paths = paths_of(&items[0]);
    assert!(!paths.contains(&"design/home.pen".to_owned()), "{paths:?}");
    assert!(Path::new(harness.root()).join("design/a.md").is_file());
}
