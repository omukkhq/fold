#![cfg(test)]

use fold_core::codes;
use serde_json::{Value, json};

use crate::common::acceptance::Harness;
use crate::common::invariants::assert_consistent;

const MAIN: &str = "frontend";
const LEAD: &str = "backend";

fn create() -> Value {
    json!({
        "request_key": "offline-first",
        "expected_goal_version": 0,
        "draft": {
            "outcome": "Save an issue offline and send it on reconnect.",
            "rationale": "Work can continue without a network.",
            "constraints": ["Keep the public API."],
            "exclusions": ["Conflict resolution"],
            "criteria": [
                {"key": "C1", "required": true, "proof": "check", "expect": "Edits survive a restart.", "target": "local queue"},
                {"key": "C2", "required": true, "proof": "flow", "expect": "Two reconnects create one issue.", "target": "web"}
            ],
            "milestones": [
                {"key": "save", "outcome": "Recover pending edits.", "criteria": ["C1"], "needs": []},
                {"key": "send", "outcome": "Send only once.", "criteria": ["C2"], "needs": ["save"]}
            ]
        }
    })
}

/// Acceptance 95: main revises an outcome without starting work. A lead can inspect even a removed milestone and the exact draft it belonged to, but cannot write a version.
#[tokio::test]
async fn acceptance_95_revising_a_goal_preserves_history_and_creates_no_tasks() {
    let mut h = Harness::start_without_leads().await;
    h.make_main(MAIN).await;
    h.lead_area(LEAD).await;
    let denied = h.refused(LEAD, "draft_goal", create()).await;
    assert_eq!(denied["code"], codes::MAIN_AGENT_REQUIRED, "{denied}");
    assert!(denied["hint"].is_string());
    assert_eq!(
        h.call(LEAD, "list_goals", json!({})).await["goals"],
        json!([])
    );

    let first = h.call(MAIN, "draft_goal", create()).await;
    assert_eq!(first["summary"]["goal"], "G-1");
    assert_eq!(first["summary"]["version"], 1);
    assert_eq!(first["draft"], create()["draft"]);
    assert_eq!(
        first["milestone_ids"],
        json!({"save": "MS-1", "send": "MS-2"})
    );

    let mut revision = create();
    revision["goal"] = json!("G-1");
    revision["request_key"] = json!("save-only");
    revision["expected_goal_version"] = json!("v1");
    revision["draft"]["outcome"] = json!("Recover an offline issue after a restart.");
    revision["draft"]["criteria"].as_array_mut().unwrap().pop();
    revision["draft"]["milestones"]
        .as_array_mut()
        .unwrap()
        .pop();
    let second = h.call(MAIN, "draft_goal", revision.clone()).await;
    assert_eq!(second["summary"]["version"], 2);
    assert_eq!(second["draft"], revision["draft"]);
    assert_eq!(second["milestone_ids"], json!({"save": "MS-1"}));

    assert_eq!(h.call(MAIN, "draft_goal", create()).await, first);
    revision["draft"]["outcome"] = json!("Another outcome");
    let conflict = h.refused(MAIN, "draft_goal", revision.clone()).await;
    assert_eq!(conflict["code"], codes::GOAL_REQUEST_CONFLICT, "{conflict}");
    assert!(conflict["hint"].as_str().unwrap().contains("get_goal"));
    assert_eq!(conflict["details"]["version"], 2);
    revision["request_key"] = json!("another-outcome");
    let stale = h.refused(MAIN, "draft_goal", revision).await;
    assert_eq!(stale["code"], codes::GOAL_VERSION_STALE, "{stale}");
    assert!(stale["hint"].as_str().unwrap().contains("get_goal"));

    for (tool, arguments, expected) in [
        ("get_goal", json!({"id": "G-1", "version": 1}), &first),
        ("get_milestone", json!({"id": "MS-2"}), &first),
        ("get_goal", json!({"id": "G-1"}), &second),
        ("get_milestone", json!({"id": "MS-1"}), &second),
    ] {
        assert_eq!(&h.call(LEAD, tool, arguments).await, expected, "{tool}");
    }
    let mut another = create();
    another["request_key"] = json!("second-goal");
    another["draft"]["outcome"] = json!("Save comments offline.");
    let other = h.call(MAIN, "draft_goal", another).await;
    let page = h.call(LEAD, "list_goals", json!({"limit": 1})).await;
    assert_eq!(page["goals"], json!([second["summary"]]));
    assert_eq!(page["next"], "G-1");
    let last = h
        .call(LEAD, "list_goals", json!({"after": page["next"]}))
        .await;
    assert_eq!(last["goals"], json!([other["summary"]]));
    assert!(last["next"].is_null());

    let graph = h
        .call(LEAD, "get_task_graph", json!({"include_done": true}))
        .await;
    assert_eq!(graph["tasks"], json!([]));
    let drafts: Vec<_> = h
        .events()
        .await
        .into_iter()
        .filter(|event| event.kind == "goal.drafted")
        .map(|event| event.data)
        .collect();
    assert_eq!(
        drafts,
        [
            json!({"goal": "G-1", "version": 1}),
            json!({"goal": "G-1", "version": 2}),
            json!({"goal": "G-2", "version": 1}),
        ]
    );
    assert_consistent(&h.project).await;
}

#[tokio::test]
async fn acceptance_95_a_draft_cannot_smuggle_authority_or_depend_on_itself() {
    let h = Harness::start_without_leads().await;
    h.make_main(MAIN).await;
    let mut forged = create();
    forged["actor"] = json!("human:ana");
    let mut approval = create();
    approval["draft"]["approved"] = json!(true);
    let mut blind = create();
    blind
        .as_object_mut()
        .unwrap()
        .remove("expected_goal_version");
    for (input, field) in [
        (forged, "actor"),
        (approval, "draft.approved"),
        (blind, "expected_goal_version"),
    ] {
        let error = h.refused(MAIN, "draft_goal", input).await;
        assert_eq!(error["code"], codes::INVALID_REQUEST, "{error}");
        assert_eq!(error["details"]["field"], field);
    }
    for (pointer, positional) in [
        ("/draft", json!(["Edit offline", "", [], [], [], []])),
        (
            "/draft/criteria/0",
            json!(["C1", true, "check", "Persist", ""]),
        ),
        ("/draft/milestones/0", json!(["save", "Save", ["C1"], []])),
    ] {
        let mut input = create();
        *input.pointer_mut(pointer).unwrap() = positional;
        let error = h.refused(MAIN, "draft_goal", input).await;
        assert_eq!(error["code"], codes::INVALID_REQUEST, "{error}");
    }
    assert!(!h.events().await.iter().any(|e| e.kind == "goal.drafted"));
    let mut cyclic = create();
    cyclic["draft"]["milestones"][0]["needs"] = json!(["send"]);
    let cycle = h.refused(MAIN, "draft_goal", cyclic).await;
    assert_eq!(cycle["code"], codes::INVALID_REQUEST, "{cycle}");
    assert_eq!(cycle["details"]["reason"], "cycle");
    assert!(cycle["hint"].is_string());
    assert_eq!(
        h.call(MAIN, "list_goals", json!({})).await["goals"],
        json!([])
    );
    for (tool, id, code, next) in [
        ("get_goal", "MS-1", codes::INVALID_ID, "list_goals"),
        ("get_milestone", "G-1", codes::INVALID_ID, "get_goal"),
        ("get_goal", "G-1", codes::NOT_FOUND, "list_goals"),
        ("get_milestone", "MS-1", codes::NOT_FOUND, "get_goal"),
    ] {
        let error = h.refused(MAIN, tool, json!({"id": id})).await;
        assert_eq!(error["code"], code);
        assert!(error["hint"].as_str().unwrap().contains(next));
    }
}
