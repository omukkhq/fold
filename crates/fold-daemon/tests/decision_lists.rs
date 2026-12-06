#![cfg(test)]

use fold_core::codes;
use serde_json::{Value, json};

use crate::common::acceptance::Harness;

const MAIN: &str = "frontend";

const CACHE: &str = "Keep the cache small.\n\n**Scope**: a cache.\n\n**Decisions**\n- 2026-11-22 (UTC): the cache holds 80k entries. By: @ana. Source: #m-210. Replaces: 40k entries.\n- we chose SQLite after a call\n";
const EXPORT: &str = "Export the data.\n\n**Decisions**:\n- 2026-12-04: the export also writes CSV, by request. By: daemon-lead and cli-lead, on a finding. Source: #m-2410, #m-2413.\n";

/// Area `web` over label `ui`; T-1 (the cache) carries `ui`, T-2 (the export) carries none, T-3 has no Decisions section.
async fn tasks_with_decisions() -> Harness {
    let harness = Harness::start_without_leads().await;
    harness.make_main(MAIN).await;
    harness
        .call(MAIN, "create_label", json!({"name": "ui", "color": "sage"}))
        .await;
    harness
        .call(MAIN, "define_area", json!({"name": "web", "label": "ui"}))
        .await;
    for (title, description, labels) in [
        ("Cache", CACHE, json!(["ui"])),
        ("Export", EXPORT, json!([])),
        ("Plain", "No decisions here.", json!([])),
    ] {
        harness
            .call(
                MAIN,
                "create_task",
                json!({"title": title, "description": description, "labels": labels}),
            )
            .await;
    }
    harness
}

async fn decisions(harness: &Harness, arguments: Value) -> Vec<Value> {
    harness.call(MAIN, "list_decisions", arguments).await["decisions"]
        .as_array()
        .unwrap()
        .clone()
}

#[tokio::test]
async fn list_decisions_parses_the_entries_of_two_tasks_and_keeps_a_malformed_line_as_text() {
    let harness = tasks_with_decisions().await;
    assert_eq!(
        decisions(&harness, json!({})).await,
        [
            json!({"task": "T-1", "date": "2026-11-22", "decision": "the cache holds 80k entries", "by": "@ana", "source": "#m-210", "replaces": "40k entries"}),
            json!({"task": "T-1", "text": "we chose SQLite after a call"}),
            json!({"task": "T-2", "date": "2026-12-04", "decision": "the export also writes CSV, by request", "by": "daemon-lead and cli-lead, on a finding", "source": "#m-2410, #m-2413"}),
        ]
    );
}

#[tokio::test]
async fn list_decisions_filters_by_query_area_and_since() {
    let harness = tasks_with_decisions().await;
    let tasks = |list: Vec<Value>| -> Vec<String> {
        list.iter()
            .map(|item| item["task"].as_str().unwrap().to_owned())
            .collect()
    };
    assert_eq!(
        tasks(decisions(&harness, json!({"query": "CSV daemon-lead"})).await),
        ["T-2"]
    );
    assert_eq!(
        tasks(decisions(&harness, json!({"query": "sqlite"})).await),
        ["T-1"]
    );
    assert!(
        decisions(&harness, json!({"query": "csv sqlite"}))
            .await
            .is_empty()
    );
    assert_eq!(
        tasks(decisions(&harness, json!({"area": "web"})).await),
        ["T-1", "T-1"]
    );
    let since = decisions(&harness, json!({"since": "2026-12-01"})).await;
    assert_eq!(tasks(since.clone()), ["T-1", "T-2"]);
    assert!(since[0]["text"].is_string(), "an undated line stays");

    harness
        .call(MAIN, "archive_task", json!({"id": "T-2"}))
        .await;
    assert_eq!(
        tasks(decisions(&harness, json!({"query": "csv"})).await),
        ["T-2"],
        "an archived task's decisions stay listed"
    );
}

#[tokio::test]
async fn list_decisions_refuses_a_bad_since_and_an_unknown_area() {
    let harness = tasks_with_decisions().await;
    for since in ["2026-02-30", "yesterday", ""] {
        let refused = harness
            .refused(MAIN, "list_decisions", json!({"since": since}))
            .await;
        assert_eq!(
            refused["code"],
            codes::INVALID_REQUEST,
            "{since}: {refused}"
        );
        assert_eq!(refused["details"]["field"], "since");
    }
    let refused = harness
        .refused(MAIN, "list_decisions", json!({"area": "mobile"}))
        .await;
    assert_eq!(refused["code"], codes::AREA_NOT_FOUND, "{refused}");
}
