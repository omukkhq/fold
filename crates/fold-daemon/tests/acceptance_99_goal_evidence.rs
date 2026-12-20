#![cfg(test)]

use axum::http::{Method, StatusCode};
use fold_core::{codes, roles::Role};
use serde_json::{Value, json};

use crate::common::acceptance::{HUMAN, Harness};
use crate::common::invariants::assert_consistent;
use crate::common::roles::give_role;
use crate::flow_tests::copy_report;
use crate::goal_evidence::{GOAL, MAIN, activate, evidence, plan, progress};

fn outline() -> Value {
    json!({
        "outcome":"Recover an offline edit and make its pending state clear.",
        "rationale":"Work through network outages.", "constraints":[], "exclusions":[],
        "criteria":[
            {"key":"recover", "required":true, "proof":"flow", "expect":"Recover the edit on restart", "target":"offline editor"},
            {"key":"label", "required":true, "proof":"human", "expect":"The pending label is legible", "target":"editor toolbar"}
        ],
        "milestones":[
            {"key":"local", "outcome":"Save locally", "criteria":["recover"], "needs":[]},
            {"key":"display", "outcome":"Show pending state", "criteria":["label"], "needs":["local"]}
        ]
    })
}

async fn advance_unrelated(h: &Harness, text: &str) {
    let change = h
        .record_on_main(MAIN, &[("news.txt", text)], "Edit the news")
        .await;
    let submitted = h
        .call(
            MAIN,
            "submit_main_change",
            json!({
                "changeset":change["changeset"], "message":"Edit the news"
            }),
        )
        .await;
    assert_eq!(submitted["result"], "succeeded", "{submitted}");
}

async fn finish_feature(h: &Harness) -> Value {
    let local = plan(
        "local",
        "MS-1",
        0,
        json!([
            {"key":"editor", "title":"Offline editor", "description":"Save locally.", "feature":true},
            {"key":"enable", "title":"Enable local storage", "description":"Set the offline flag.", "kind":"human", "parent":"editor"}
        ]),
    );
    let published = h.call(MAIN, "create_task_plan", local).await;
    assert_eq!(
        published["tasks"],
        json!([{"key":"editor", "id":"T-1"}, {"key":"enable", "id":"T-2"}])
    );
    h.call(MAIN, "complete_task", json!({"id":"T-2"})).await;
    let copy = h.call(MAIN, "create_main_copy", json!({})).await;
    report(h, &copy, true, "certify-flow").await
}

async fn report(h: &Harness, copy: &Value, passed: bool, key: &str) -> Value {
    let observation = if passed {
        "Edited offline, restarted, and saw the saved edit."
    } else {
        "The saved edit disappeared on restart."
    };
    let result = h
        .call(
            MAIN,
            "record_flow_test",
            copy_report("T-1", copy, passed, observation),
        )
        .await;
    assert_eq!(result["done"], true, "{result}");
    h.call(MAIN, "remove_main_copy", json!({"copy":copy["copy"]}))
        .await;
    let inspected = progress(h).await;
    json!({
        "goal":"G-1", "key":"recover", "expected_goal_version":1, "request_key":key,
        "expected_scope":inspected["criteria"][0]["scope"],
        "task":"T-1", "origin":copy["origin"], "note":"The restart exercised recovery from local storage."
    })
}

/// The recorded flow closes the feature, not the criterion. A separate certification
/// unlocks the next plan; the last required decision must come from a person.
#[tokio::test]
async fn acceptance_99_certification_unlocks_the_next_milestone_and_preserves_achievement() {
    let mut h = Harness::start().await;
    h.connect_tagged(MAIN, &["main"]).await;
    h.connect("builder").await;
    give_role(
        &h.handle.store,
        "builder",
        Role::TaskWorker,
        Some("backend-work"),
    )
    .await;
    activate(&h, 1, outline()).await;
    let link = finish_feature(&h).await;
    let next = plan(
        "display",
        "MS-2",
        0,
        json!([
            {"key":"label", "kind":"human", "title":"Set the pending label", "description":"Choose the toolbar text."}
        ]),
    );
    let blocked = h.refused(MAIN, "create_task_plan", next.clone()).await;
    assert_eq!(blocked["code"], "milestone_blocked", "{blocked}");
    for agent in ["builder", "backend", "review"] {
        let denied = h.refused(agent, "link_goal_evidence", link.clone()).await;
        assert_eq!(
            denied["code"],
            codes::MAIN_AGENT_REQUIRED,
            "{agent}: {denied}"
        );
    }
    let pending = progress(&h).await;
    assert_eq!(pending["milestones"][0]["state"], "verifying");
    assert_eq!(pending["milestones"][1]["state"], "blocked");
    assert_eq!(pending["criteria"][0]["state"], "missing");
    assert_eq!(pending["criteria"][0]["history"], json!([]));
    assert_eq!(pending["achieved_revision"], Value::Null);

    // The test's immutable target survives cleanup and an unrelated main change.
    advance_unrelated(&h, "First release").await;
    let unlocked = h.call(MAIN, "link_goal_evidence", link.clone()).await;
    assert_eq!(unlocked["head"], "r2");
    let proof = &unlocked["criteria"][0]["history"][0];
    assert_eq!(proof["actor"], MAIN);
    assert_eq!(proof["origin"], link["origin"]);
    assert_eq!(proof["revision"], "r1");
    assert_eq!(proof["task"], "T-1");
    assert_eq!(unlocked["milestones"][0]["state"], "verified");
    assert_eq!(unlocked["milestones"][1]["state"], "needs_plan");
    assert_eq!(unlocked["achieved_revision"], Value::Null);
    assert_eq!(h.call(MAIN, "link_goal_evidence", link).await, unlocked);
    let published = h.call(MAIN, "create_task_plan", next).await;
    assert_eq!(published["tasks"][0]["id"], "T-3");
    let mut attestation = json!({
        "expected_goal_version":1, "expected_human":HUMAN, "request_key":"read-label",
        "expected_scope":progress(&h).await["criteria"][1]["scope"],
        "revision":"r2", "passed":true, "note":"I read the pending state at 200% zoom."
    });
    let (status, error) = evidence(&h, "label", &attestation, HUMAN).await;
    assert_eq!(status, StatusCode::CONFLICT, "{error}");
    assert_eq!(error["error"]["code"], "goal_evidence_blocked");
    h.call(MAIN, "complete_task", json!({"id":"T-3"})).await;
    let waiting = progress(&h).await;
    attestation["expected_scope"] = waiting["criteria"][1]["scope"].clone();
    assert_eq!(waiting["health"], "needs_verification");
    assert_eq!(waiting["verified"], 1);
    assert_eq!(waiting["required"], 2);
    assert_eq!(waiting["criteria"][1]["state"], "missing");
    assert_eq!(waiting["achieved_at"], Value::Null);
    let forged = json!({
        "goal":"G-1", "key":"label", "expected_goal_version":1, "request_key":"model-signoff",
        "expected_scope":waiting["criteria"][1]["scope"],
        "revision":"r2", "passed":true, "note":"The user said it is readable."
    });
    h.refused(MAIN, "link_goal_evidence", forged).await;
    let (status, error) = evidence(&h, "label", &attestation, "bea").await;
    assert_eq!(status, StatusCode::UNAUTHORIZED, "{error}");
    let mut stale = attestation.clone();
    stale["revision"] = json!("r1");
    let (status, error) = evidence(&h, "label", &stale, HUMAN).await;
    assert_eq!(status, StatusCode::CONFLICT, "{error}");
    assert_eq!(error["error"]["code"], "goal_evidence_stale");
    assert_eq!(progress(&h).await, waiting);
    assert!(!h.events().await.iter().any(|e| e.kind == "goal.achieved"));

    let (status, achieved) = evidence(&h, "label", &attestation, HUMAN).await;
    assert_eq!(status, StatusCode::OK, "{achieved}");
    assert_eq!(achieved["health"], "verified");
    assert_eq!(achieved["achieved_revision"], "r2");
    assert!(achieved["achieved_at"].is_i64());
    assert_eq!(achieved["criteria"][1]["history"][0]["actor"], "human:ana");
    for criterion in achieved["criteria"].as_array().unwrap() {
        assert_eq!(criterion["history"][0]["used_for_achievement"], true);
    }
    h.restart().await;
    h.connect_tagged(MAIN, &["main"]).await;
    let (status, retry) = evidence(&h, "label", &attestation, HUMAN).await;
    assert_eq!(status, StatusCode::OK, "{retry}");
    assert_eq!(retry, achieved);
    advance_unrelated(&h, "Second release").await;
    let current = progress(&h).await;
    assert_eq!(current["head"], "r3");
    assert_eq!(current["health"], "verified");
    assert_eq!(current["achieved_revision"], "r2");

    let mut regression = json!({
        "expected_goal_version":1, "request_key":"report", "revision":"r3", "regression":"RQ-1",
        "expected_scope":current["criteria"][1]["scope"],
        "note":"The label is hidden in high contrast mode."
    });
    let (status, error) = evidence(&h, "label", &regression, HUMAN).await;
    assert!(status.is_client_error(), "{error}");
    assert_eq!(progress(&h).await, current);
    let (status, request) = h
        .create_request_form(
            &[(
                "body",
                None,
                None,
                b"Restore the pending label in high contrast mode.",
            )],
            Some(HUMAN),
        )
        .await;
    assert_eq!(status, StatusCode::CREATED, "{request}");
    regression["regression"] = request["request"]["id"].clone();
    let (status, regressed) = evidence(&h, "label", &regression, HUMAN).await;
    assert_eq!(status, StatusCode::OK, "{regressed}");
    assert_eq!(regressed["health"], "regressed");
    assert_eq!(regressed["achieved_at"], achieved["achieved_at"]);
    assert_eq!(regressed["achieved_revision"], "r2");
    let label = &regressed["criteria"][1];
    assert_eq!(label["state"], "regressed");
    assert_eq!(label["history"][0]["regression"], "RQ-1");
    assert_eq!(label["history"][0]["revision"], "r3");
    assert_eq!(label["history"][0]["used_for_achievement"], false);
    assert_eq!(label["history"][1], achieved["criteria"][1]["history"][0]);
    let (status, retry) = evidence(&h, "label", &regression, HUMAN).await;
    assert_eq!(status, StatusCode::OK, "{retry}");
    assert_eq!(retry, regressed);
    let (status, saved) = h
        .http(
            Method::GET,
            &format!("{GOAL}/progress?version=1"),
            None,
            HUMAN,
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{saved}");
    assert_eq!(saved, regressed);
    let (status, replay) = evidence(&h, "label", &attestation, HUMAN).await;
    assert_eq!(status, StatusCode::OK, "{replay}");
    assert_eq!(
        replay, regressed,
        "the r2 receipt cannot undo the regression"
    );
    let events = h.events().await;
    for (name, count) in [
        ("milestone.verified", 2),
        ("goal.achieved", 1),
        ("goal.regression_reported", 1),
    ] {
        let matching: Vec<_> = events.iter().filter(|e| e.kind == name).collect();
        assert_eq!(matching.len(), count, "{name}: {matching:?}");
        for event in matching {
            assert_eq!(event.data["goal"], "G-1");
            assert_eq!(event.data["version"], 1);
        }
    }
    assert_consistent(&h.project).await;
    h.stop().await;
}

#[tokio::test]
async fn acceptance_99_restoring_a_feature_mark_settles_the_last_required_proof() {
    let mut h = Harness::start().await;
    h.connect_tagged(MAIN, &["main"]).await;
    let mut draft = outline();
    draft["milestones"].as_array_mut().unwrap().pop();
    draft["milestones"][0]["criteria"] = json!(["recover", "label"]);
    activate(&h, 1, draft).await;
    let link = finish_feature(&h).await;
    let certified = h.call(MAIN, "link_goal_evidence", link.clone()).await;
    assert_eq!(certified["criteria"][0]["state"], "passed");

    h.call(MAIN, "update_task", json!({"id":"T-1", "feature":false}))
        .await;
    let stale = progress(&h).await;
    assert_eq!(stale["criteria"][0]["state"], "stale");
    assert_eq!(
        stale["criteria"][0]["history"],
        certified["criteria"][0]["history"]
    );
    let task = h.call(MAIN, "get_task", json!({"id":"T-1"})).await;
    assert_eq!(task["status"], "done");
    assert_eq!(task["flow_tests"][0]["origin"], link["origin"]);
    assert_eq!(task["flow_tests"][0]["current"], false);
    let label = json!({
        "expected_goal_version":1, "expected_scope":stale["criteria"][1]["scope"],
        "request_key":"label", "revision":"r1", "passed":true, "note":"The label is readable."
    });
    let (status, pending) = evidence(&h, "label", &label, HUMAN).await;
    assert_eq!(status, StatusCode::OK, "{pending}");
    assert_eq!(pending["achieved_revision"], Value::Null);
    assert_eq!(pending["verified"], 1);

    // Reinstating the mark changes applicability but adds no completion or proof.
    h.call(MAIN, "update_task", json!({"id":"T-1", "feature":true}))
        .await;
    let restored = progress(&h).await;
    assert_eq!(restored["health"], "verified");
    assert_eq!(restored["achieved_revision"], "r1");
    assert_eq!(
        restored["criteria"][0]["history"][0]["used_for_achievement"],
        true
    );
    assert_eq!(h.completions("T-1").await, 1);
    let events = h.events().await;
    for name in ["milestone.verified", "goal.achieved"] {
        assert_eq!(
            events.iter().filter(|e| e.kind == name).count(),
            1,
            "{name}"
        );
    }
    h.stop().await;
}

async fn report_regression(h: &Harness, prior: &Value, key: &str) -> Value {
    let (status, request) = h
        .create_request_form(
            &[(
                "body",
                None,
                None,
                b"Fix the loss of offline edits on restart.",
            )],
            Some(HUMAN),
        )
        .await;
    assert_eq!(status, StatusCode::CREATED, "{request}");
    let result = h
        .call(
            MAIN,
            "link_goal_evidence",
            json!({
                "goal":"G-1", "key":"recover", "expected_goal_version":1, "request_key":key,
                "expected_scope":prior["criteria"][0]["scope"], "revision":prior["head"],
                "regression":request["request"]["id"], "note":"The recovery issue has returned."
            }),
        )
        .await;
    assert_eq!(result["health"], "regressed");
    assert_eq!(
        result["criteria"][0]["history"][0]["regression"],
        request["request"]["id"]
    );
    result
}

#[tokio::test]
async fn acceptance_99_only_a_test_started_after_the_regression_can_restore_verification() {
    let mut h = Harness::start().await;
    h.connect_tagged(MAIN, &["main"]).await;
    let mut draft = outline();
    draft["criteria"].as_array_mut().unwrap().pop();
    draft["milestones"].as_array_mut().unwrap().pop();
    activate(&h, 1, draft).await;
    let original = finish_feature(&h).await;
    let achieved = h.call(MAIN, "link_goal_evidence", original).await;
    assert_eq!(achieved["achieved_revision"], "r1");

    // Both copies are newer than the achieved proof. Neither was made in
    // response to the reported defect, even the one on the same revision.
    let older = h.call(MAIN, "create_main_copy", json!({})).await;
    advance_unrelated(&h, "First release").await;
    let same = h.call(MAIN, "create_main_copy", json!({})).await;
    let current = progress(&h).await;
    assert_eq!(current["head"], "r2");
    let regressed = report_regression(&h, &current, "defect").await;
    for (copy, key) in [(&older, "old-main"), (&same, "same-main")] {
        let late = report(&h, copy, true, key).await;
        let denied = h.refused(MAIN, "link_goal_evidence", late).await;
        assert_eq!(denied["code"], "goal_evidence_stale", "{denied}");
        assert_eq!(progress(&h).await, regressed);
    }

    let fresh = h.call(MAIN, "create_main_copy", json!({})).await;
    let pass = report(&h, &fresh, true, "recovery").await;
    let recovered = h.call(MAIN, "link_goal_evidence", pass).await;
    assert_eq!(recovered["health"], "verified");
    assert_eq!(recovered["achieved_revision"], "r1");

    // A genuine failed retest must not require claiming a pass to file a request.
    let retest = h.call(MAIN, "create_main_copy", json!({})).await;
    let failure = report(&h, &retest, false, "failure").await;
    let failed = h.call(MAIN, "link_goal_evidence", failure).await;
    assert_eq!(failed["criteria"][0]["state"], "failed");
    let second = report_regression(&h, &failed, "second-defect").await;
    let history = &second["criteria"][0]["history"];
    assert_eq!(history[1]["passed"], false);
    assert_eq!(history[1]["origin"], retest["origin"]);
    assert_eq!(history[4], achieved["criteria"][0]["history"][0]);
    assert_eq!(second["achieved_revision"], "r1");
    assert_consistent(&h.project).await;
    h.stop().await;
}
