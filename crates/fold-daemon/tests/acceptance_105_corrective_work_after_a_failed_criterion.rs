#![cfg(test)]

use axum::http::{Method, StatusCode};
use serde_json::{Value, json};

use crate::common::acceptance::{HUMAN, Harness};
use crate::common::invariants::assert_consistent;
use crate::delegation_support::{
    GOAL, MAIN, approve_and_grant, attest, graph, newest_evidence, outline, plan, read_plan,
    replan, revision, submit, task, terms,
};
use crate::flow_tests::copy_report;

fn human(key: &str) -> Value {
    let mut task = task(key, "frontend");
    task["kind"] = json!("human");
    task
}

/// Personal main with G-1 v1 approved under the delegation of [`terms`].
async fn delegated(draft: Value) -> Harness {
    let mut h = Harness::start().await;
    h.connect_tagged(MAIN, &["main"]).await;
    submit(&h, MAIN, 1, draft).await;
    approve_and_grant(&h, 1).await;
    h
}

/// A failed flow test of a feature parent of the milestone gets one corrective child under that feature.
#[tokio::test]
async fn acceptance_105_a_failed_flow_test_gets_a_corrective_child_under_the_feature() {
    let h = delegated(outline(terms())).await;
    let mut editor = task("editor", "frontend");
    editor["feature"] = json!(true);
    let mut enable = human("enable");
    enable["parent"] = json!("editor");
    let first = h
        .call(
            MAIN,
            "create_task_plan",
            plan("editor", 0, json!([editor, enable])),
        )
        .await;
    assert_eq!(first["route"], "delegated", "{first}");
    h.call(MAIN, "complete_task", json!({"id": "T-2"})).await;
    let copy = h.call(MAIN, "create_main_copy", json!({})).await;
    let report = copy_report(
        "T-1",
        &copy,
        false,
        "The saved edit disappeared on restart.",
    );
    let failed = h.call(MAIN, "record_flow_test", report).await;
    assert_eq!(failed["done"], false, "{failed}");
    h.call(MAIN, "remove_main_copy", json!({"copy": copy["copy"]}))
        .await;

    let mut fix = human("fix");
    fix["parent"] = json!("T-1");
    let mut change = replan(
        "fix-flow",
        1,
        json!([{"op": "retry", "task": "fix", "feature": "T-1"}]),
        json!([fix]),
    );
    change["criteria"] = json!(["recover"]);
    let mut outside = change.clone();
    outside["tasks"][0]["parent"] = Value::Null;
    outside["request_key"] = json!("fix-flow-outside");
    let misplaced = h.refused(MAIN, "propose_replan", outside).await;
    assert_eq!(
        misplaced["details"]["reason"], "corrective_placement",
        "{misplaced}"
    );
    let published = h.call(MAIN, "propose_replan", change).await;
    assert_eq!(published["state"], "published", "{published}");
    assert_eq!(published["route"], "delegated");
    assert_eq!(published["tasks"], json!([{"key": "fix", "id": "T-3"}]));
    let feature = h.call(MAIN, "get_task", json!({"id": "T-1"})).await;
    let children: Vec<Value> = feature["checklists"][0]["items"]
        .as_array()
        .unwrap()
        .iter()
        .map(|item| item["linked_task"].clone())
        .collect();
    assert!(children.contains(&json!("T-3")), "{feature}");
    let view = read_plan(&h, "fix-flow", 1).await;
    assert_eq!(
        view["summary"]["operations"],
        json!([{"op": "retry", "task": "fix", "criterion": null, "evidence": null, "feature": "T-1"}])
    );
    assert_consistent(&h.project).await;
}

/// The latest failed evidence of a criterion gets a corrective task; an older or unknown result does not.
#[tokio::test]
async fn acceptance_105_failed_criterion_evidence_gets_a_corrective_task() {
    let h = delegated(outline(terms())).await;
    h.call(
        MAIN,
        "create_task_plan",
        plan("check", 0, json!([human("check")])),
    )
    .await;
    h.call(MAIN, "complete_task", json!({"id": "T-1"})).await;
    let failed = attest(&h, MAIN, "saved", false, "lost").await;
    let evidence = newest_evidence(&failed, "saved");
    let change = |number: u64, name: &str| {
        let mut change = replan(
            name,
            1,
            json!([{"op": "retry", "task": "fix", "criterion": "saved", "evidence": number}]),
            json!([human("fix")]),
        );
        change["criteria"] = json!(["saved"]);
        change
    };
    let stale = h
        .refused(MAIN, "propose_replan", change(evidence + 1, "unknown"))
        .await;
    assert_eq!(stale["code"], "goal_evidence_stale", "{stale}");
    let published = h
        .call(MAIN, "propose_replan", change(evidence, "fix"))
        .await;
    assert_eq!(published["state"], "published", "{published}");
    assert_eq!(published["route"], "delegated");
    assert_eq!(published["tasks"], json!([{"key": "fix", "id": "T-2"}]));
    let fix = h.call(MAIN, "get_task", json!({"id": "T-2"})).await;
    assert_eq!(fix["labels"], json!(["frontend-work"]));
    assert_eq!(revision(&h).await, 2);
    assert_consistent(&h.project).await;
}

/// After the goal is achieved, a regression cannot be answered with a corrective plan of this version, and a Done task does not reopen without the user's words.
#[tokio::test]
async fn acceptance_105_after_achievement_corrective_work_needs_a_successor_version() {
    let single = json!({
        "outcome": "Keep an offline edit.", "rationale": "Work through network outages.",
        "constraints": [], "exclusions": [],
        "criteria": [{"key": "saved", "required": true, "proof": "human", "expect": "The edit survives a restart", "target": "offline editor"}],
        "milestones": [{"key": "local", "outcome": "Save offline", "criteria": ["saved"], "needs": []}],
        "delegation": terms()
    });
    let h = delegated(single).await;
    h.call(
        MAIN,
        "create_task_plan",
        plan("check", 0, json!([human("check")])),
    )
    .await;
    h.call(MAIN, "complete_task", json!({"id": "T-1"})).await;
    let achieved = attest(&h, MAIN, "saved", true, "kept").await;
    assert_eq!(achieved["health"], "verified", "{achieved}");
    assert!(h.events().await.iter().any(|e| e.kind == "goal.achieved"));
    let (status, request) = h
        .create_request_form(
            &[(
                "body",
                None,
                None,
                b"The edit is lost again after a restart.",
            )],
            Some(HUMAN),
        )
        .await;
    assert_eq!(status, StatusCode::CREATED, "{request}");
    let (status, regressed) = h
        .http(
            Method::POST,
            &format!("{GOAL}/criteria/saved/evidence"),
            Some(&json!({
                "expected_goal_version": 1, "request_key": "regressed", "revision": achieved["head"],
                "regression": request["request"]["id"], "expected_scope": achieved["criteria"][0]["scope"],
                "note": "The edit is lost again."
            })),
            HUMAN,
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{regressed}");
    assert_eq!(regressed["health"], "regressed");
    let before = graph(&h, MAIN).await;
    let mut change = replan(
        "fix",
        1,
        json!([{"op": "retry", "task": "fix", "criterion": "saved", "evidence": newest_evidence(&regressed, "saved")}]),
        json!([human("fix")]),
    );
    change["criteria"] = json!(["saved"]);
    let blocked = h.refused(MAIN, "propose_replan", change).await;
    assert_eq!(blocked["code"], "milestone_blocked", "{blocked}");
    let reopen = h.refused(MAIN, "reopen_task", json!({"task": "T-1"})).await;
    assert_eq!(reopen["code"], "user_words_required", "{reopen}");
    assert_eq!(graph(&h, MAIN).await, before);
    assert_eq!(
        h.call(MAIN, "get_task", json!({"id": "T-1"})).await["status"],
        "done"
    );
    assert_consistent(&h.project).await;
}
