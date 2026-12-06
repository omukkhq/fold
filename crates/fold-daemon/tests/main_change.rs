#![cfg(test)]

use std::path::Path;

use axum::http::{Method, StatusCode};
use serde_json::{Value, json};

use crate::common::acceptance::{HUMAN, Harness};

const MAIN: &str = "main";

/// Writes `files` into the main workspace `opened` and records them as the main agent; returns the `record_changes` result.
async fn record(h: &Harness, opened: &Value, files: &[(&str, &str)], message: &str) -> Value {
    let dir = Path::new(h.root()).join(opened["path"].as_str().unwrap());
    for (path, text) in files {
        std::fs::write(dir.join(path), text).unwrap();
    }
    h.call(
        MAIN,
        "record_changes",
        json!({"ws": opened["workspace"], "message": message}),
    )
    .await
}

async fn diff(h: &Harness, query: &str) -> (StatusCode, Value) {
    h.http(
        Method::GET,
        &format!("/api/v1/projects/demo/diff?{query}"),
        None,
        HUMAN,
    )
    .await
}

fn assert_no_main_change(status: StatusCode, body: &Value) {
    assert_eq!(status, StatusCode::NOT_FOUND, "{body}");
    assert_eq!(body["error"]["code"], "not_found", "{body}");
    assert_eq!(
        body["error"]["details"]["reason"], "no_main_change",
        "{body}"
    );
}

#[tokio::test]
async fn a_new_record_of_the_main_workspace_names_the_changeset_it_replaces() {
    let mut h = Harness::start().await;
    h.connect_tagged(MAIN, &["main"]).await;
    let opened = h.call(MAIN, "open_main_workspace", json!({})).await;

    let first = record(&h, &opened, &[("NOTES.md", "one\n")], "Add notes").await;
    assert!(first.get("replaces").is_none(), "{first}");
    let second = record(&h, &opened, &[("NOTES.md", "two\n")], "Fix notes").await;
    assert_eq!(second["replaces"], first["changeset"], "{second}");
    let third = record(&h, &opened, &[("NOTES.md", "three\n")], "Fix again").await;
    assert_eq!(third["replaces"], second["changeset"], "{third}");
}

#[tokio::test]
async fn a_record_of_a_task_workspace_names_no_replaced_changeset() {
    let h = Harness::start().await;
    let task = h.create_task("frontend", "Readme").await;
    let work = h.start_work("frontend", &task).await;
    for text in ["one\n", "two\n"] {
        work.write(&[("README.md", text)]);
        let recorded = h
            .call(
                "frontend",
                "record_changes",
                json!({"ws": work.workspace, "message": "Edit the readme"}),
            )
            .await;
        assert!(recorded["changeset"].is_string(), "{recorded}");
        assert!(recorded.get("replaces").is_none(), "{recorded}");
    }
}

#[tokio::test]
async fn main_change_is_the_newest_changeset_of_the_open_main_workspace() {
    let mut h = Harness::start().await;
    h.connect_tagged(MAIN, &["main"]).await;

    let (status, body) = diff(&h, "to=main-change").await;
    assert_no_main_change(status, &body);
    let opened = h.call(MAIN, "open_main_workspace", json!({})).await;
    let (status, body) = diff(&h, "to=main-change").await;
    assert_no_main_change(status, &body);
    let (status, body) = diff(&h, "from=r1&to=main-change").await;
    assert_no_main_change(status, &body);

    let base = h.head().await.number.to_string();
    record(&h, &opened, &[("NOTES.md", "one\n")], "Add notes").await;
    let newest = record(&h, &opened, &[("NOTES.md", "two\n")], "Fix notes").await;
    let changeset = newest["changeset"].as_str().unwrap();

    let (status, alias) = diff(&h, "to=main-change").await;
    assert_eq!(status, StatusCode::OK, "{alias}");
    let (_, named) = diff(&h, &format!("to={changeset}")).await;
    assert_eq!(alias, named);
    assert_eq!(alias["to"]["kind"], "changeset");
    assert_eq!(alias["to"]["id"], changeset);
    assert_eq!(alias["from"]["id"], base);
    assert_eq!(alias["files"][0]["path"], "NOTES.md");

    let (status, file) = diff(&h, "to=main-change&path=NOTES.md").await;
    assert_eq!(status, StatusCode::OK, "{file}");
    let (_, named) = diff(&h, &format!("to={changeset}&path=NOTES.md")).await;
    assert_eq!(file, named);
    assert_eq!(file["hunks"][0]["lines"][0]["text"], "two\n");

    let (status, body) = diff(&h, "from=main-change&to=r1").await;
    assert_eq!(status, StatusCode::BAD_REQUEST, "{body}");
    assert_eq!(body["error"]["code"], "invalid_state_ref");

    let submitted = h
        .call(
            MAIN,
            "submit_main_change",
            json!({"changeset": changeset, "message": "Add notes"}),
        )
        .await;
    assert_eq!(submitted["result"], "succeeded", "{submitted}");
    let (status, body) = diff(&h, "to=main-change").await;
    assert_no_main_change(status, &body);
}
