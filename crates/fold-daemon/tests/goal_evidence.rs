#![cfg(test)]

use axum::http::{Method, StatusCode};
use fold_core::codes;
use fold_store::testing::eventually;
use serde_json::{Value, json};

use crate::common::acceptance::{HUMAN, Harness, WAIT};
use crate::common::intents::WHOLE_CHANGE;
use crate::common::invariants::assert_consistent;

pub(super) const MAIN: &str = "main";
pub(super) const GOAL: &str = "/api/v1/projects/demo/goals/G-1";

pub(super) async fn activate(h: &Harness, version: u32, draft: Value) {
    let mut args = json!({
        "request_key":format!("draft-{version}"), "expected_goal_version":version - 1, "draft":draft
    });
    if version > 1 {
        args["goal"] = json!("G-1");
    }
    h.call(MAIN, "draft_goal", args).await;
    h.call(
        MAIN,
        "submit_goal",
        json!({
            "goal":"G-1", "expected_goal_version":version, "request_key":format!("submit-{version}")
        }),
    )
    .await;
    let (status, decision) = h
        .http(
            Method::POST,
            &format!("{GOAL}/versions/{version}/decision"),
            Some(&json!({"action":"approve", "request_key":format!("approve-{version}")})),
            HUMAN,
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{decision}");
    assert_eq!(decision["summary"]["review"]["active_version"], version);
}

pub(super) fn plan(name: &str, milestone: &str, revision: u32, tasks: Value) -> Value {
    json!({
        "candidate":{
            "name":name, "summary":format!("Implement {name}"), "request_key":name, "expected_version":0,
            "approval":"Proceed with this milestone plan.",
            "scope":{"goal":"G-1", "goal_version":1, "milestone":milestone, "expected_plan_revision":revision}
        },
        "tasks":tasks
    })
}

pub(super) async fn progress(h: &Harness) -> Value {
    h.call(MAIN, "get_goal_progress", json!({"goal":"G-1"}))
        .await
}

pub(super) async fn evidence(
    h: &Harness,
    key: &str,
    body: &Value,
    human: &str,
) -> (StatusCode, Value) {
    h.http(
        Method::POST,
        &format!("{GOAL}/criteria/{key}/evidence"),
        Some(body),
        human,
    )
    .await
}

fn outline(proof: &str) -> Value {
    json!({
        "outcome":"Offer a readable offline status.", "rationale":"", "constraints":[], "exclusions":[],
        "criteria":[{"key":"status", "required":true, "proof":proof,
            "expect":"The offline indicator says Pending", "target":"status text in the editor"}],
        "milestones":[{"key":"editor", "outcome":"Show the indicator", "criteria":["status"], "needs":[]}]
    })
}

async fn publish_human_task(h: &Harness, key: &str, revision: u32) {
    let candidate = plan(
        key,
        "MS-1",
        revision,
        json!([{
            "key":key, "kind":"human", "title":format!("Set the {key} text"), "description":"Configure the offline indicator."
        }]),
    );
    let published = h.call(MAIN, "create_task_plan", candidate).await;
    assert_eq!(published["state"], "published", "{published}");
}

async fn completed_indicator(draft: Value) -> Harness {
    let mut h = Harness::start().await;
    h.connect_tagged(MAIN, &["main"]).await;
    activate(&h, 1, draft).await;
    publish_human_task(&h, "indicator", 0).await;
    h.call(MAIN, "complete_task", json!({"id":"T-1"})).await;
    h
}

async fn record(h: &Harness, body: &Value) -> Value {
    let (status, response) = evidence(h, "status", body, HUMAN).await;
    assert_eq!(status, StatusCode::OK, "{response}");
    response
}

fn attestation(inspected: &Value, key: &str, passed: bool, note: &str) -> Value {
    json!({
        "expected_goal_version":inspected["version"], "expected_scope":inspected["criteria"][0]["scope"],
        "request_key":key, "revision":inspected["head"], "passed":passed, "note":note
    })
}

#[tokio::test]
async fn only_the_published_integration_run_can_certify_its_own_task() {
    const CHECKS: &str = r#"
[[check]]
name = "proposal-text"
run = "test -s status.txt"

[[check]]
name = "merged-text"
stage = "integration"
run = "grep -qx Pending status.txt"

[[check]]
name = "unrelated-docs"
stage = "integration"
files = "^docs/"
run = "exit 1"
"#;
    let mut h = Harness::start_with_main_files(&[("fold-checks.toml", CHECKS)]).await;
    h.connect_tagged(MAIN, &["main"]).await;
    activate(&h, 1, outline("check")).await;
    let candidate = plan(
        "offline",
        "MS-1",
        0,
        json!([
            {"key":"code", "title":"Write the status text", "description":"Show Pending.", "labels":Harness::work_labels_of("backend")},
            {"key":"flag", "title":"Enable the editor", "description":"Enable offline mode.", "kind":"human"}
        ]),
    );
    h.call(MAIN, "create_task_plan", candidate).await;
    h.call(MAIN, "complete_task", json!({"id":"T-2"})).await;
    let work = h.start_work("backend", "T-1").await;
    work.write(&[("status.txt", "Pending\n")]);
    let started = h.call("backend", "create_proposal", json!({
        "task":"T-1", "intent":WHOLE_CHANGE, "title":"Show Pending", "evidence":"Check the status text."
    })).await;
    assert_eq!(started["checks"], "running", "{started}");
    let proposal = eventually(WAIT, async || {
        let open = h
            .call("review", "list_proposals", json!({"state":"open"}))
            .await;
        match open["proposals"][0]["id"].as_str() {
            Some(id) => Ok(id.to_owned()),
            None => Err(open),
        }
    })
    .await;
    h.give_review("review", &proposal).await;
    h.approve(&proposal).await;
    h.call(
        "review",
        "integrate_proposal",
        json!({"id":proposal, "expected_version":1}),
    )
    .await;
    eventually(WAIT, async || {
        let view = h
            .call("review", "get_proposal", json!({"id":proposal}))
            .await;
        if view["state"] == "integrated" {
            Ok(())
        } else {
            Err(view)
        }
    })
    .await;
    let runs = h
        .call(
            MAIN,
            "list_check_runs",
            json!({"task":"T-1", "state":"passed"}),
        )
        .await;
    let integration = &runs["runs"][0];
    let proposal = &runs["runs"][1];
    assert_eq!(integration["stage"], "integration", "{runs}");
    assert_eq!(proposal["stage"], "proposal", "{runs}");
    let before = progress(&h).await;
    assert_eq!(before["criteria"][0]["state"], "missing");
    assert_eq!(before["achieved_revision"], Value::Null);
    let (status, error) = evidence(
        &h,
        "status",
        &json!({
            "expected_goal_version":1, "expected_scope":before["criteria"][0]["scope"],
            "request_key":"manual", "revision":"r2", "passed":true, "note":"I saw the text."
        }),
        HUMAN,
    )
    .await;
    assert_eq!(status, StatusCode::BAD_REQUEST, "{error}");
    assert_eq!(error["error"]["code"], "goal_evidence_invalid");
    let mut link = json!({
        "goal":"G-1", "key":"status", "expected_goal_version":1, "request_key":"check-text",
        "expected_scope":before["criteria"][0]["scope"],
        "task":"T-1", "check":proposal["run"], "note":"The merged-text check requires the exact pending label."
    });
    h.refused(MAIN, "link_goal_evidence", link.clone()).await;
    link["check"] = integration["run"].clone();
    link["task"] = json!("T-2");
    h.refused(MAIN, "link_goal_evidence", link.clone()).await;
    assert_eq!(progress(&h).await, before);
    link["task"] = json!("T-1");
    let verified = h.call(MAIN, "link_goal_evidence", link).await;
    assert_eq!(verified["health"], "verified");
    assert_eq!(verified["achieved_revision"], "r2");
    let proof = &verified["criteria"][0]["history"][0];
    assert_eq!(proof["check"], integration["run"]);
    assert_eq!(proof["task"], "T-1");
    assert_eq!(proof["revision"], "r2");
    assert_eq!(proof["used_for_achievement"], true);
    assert_consistent(&h.project).await;
    h.stop().await;
}

#[tokio::test]
async fn corrections_and_invalidations_append_without_replacing_the_achievement_proof() {
    let mut h = completed_indicator(outline("human")).await;
    let initial = progress(&h).await;
    for note in [" \n\t ".to_owned(), "é".repeat(1001)] {
        let (status, error) = evidence(
            &h,
            "status",
            &attestation(&initial, "inspect", false, &note),
            HUMAN,
        )
        .await;
        assert_eq!(status, StatusCode::BAD_REQUEST, "{error}");
        assert_eq!(error["error"]["code"], "goal_evidence_invalid");
    }
    let first = attestation(&initial, "inspect", false, &"é".repeat(1000));
    let mut missing = first.clone();
    missing.as_object_mut().unwrap().remove("expected_scope");
    let (status, error) = evidence(&h, "status", &missing, HUMAN).await;
    assert_eq!(status, StatusCode::BAD_REQUEST, "{error}");
    for field in ["invalidate", "actor", "origin"] {
        let mut mixed = first.clone();
        mixed[field] = match field {
            "invalidate" => json!(1),
            "actor" => json!("human:bea"),
            _ => json!("another-source"),
        };
        let (status, error) = evidence(&h, "status", &mixed, HUMAN).await;
        assert_eq!(status, StatusCode::BAD_REQUEST, "{error}");
    }
    let failed = record(&h, &first).await;
    assert_eq!(failed["criteria"][0]["state"], "failed");
    assert_eq!(failed["criteria"][0]["history"][0]["number"], 1);
    assert_eq!(failed["achieved_revision"], Value::Null);
    let correction = attestation(
        &failed,
        "correct",
        true,
        "I was looking at the online state. Offline reads Pending.",
    );
    let (left, right) = tokio::join!(record(&h, &correction), record(&h, &correction));
    assert_eq!(left, right);
    let history = &left["criteria"][0]["history"];
    assert_eq!(history[0]["number"], 2);
    assert_eq!(history[0]["used_for_achievement"], true);
    assert_eq!(history[1], failed["criteria"][0]["history"][0]);
    assert_ne!(left["criteria"][0]["scope"], failed["criteria"][0]["scope"]);
    let late = attestation(&failed, "lost", false, "I did not see Pending.");
    let (status, error) = evidence(&h, "status", &late, HUMAN).await;
    assert_eq!(status, StatusCode::CONFLICT, "{error}");
    assert_eq!(error["error"]["code"], "goal_evidence_stale");
    assert_eq!(
        record(&h, &first).await,
        left,
        "an old receipt returns current progress"
    );
    let mut rebound = correction.clone();
    rebound["expected_scope"] = left["criteria"][0]["scope"].clone();
    let (status, error) = evidence(&h, "status", &rebound, HUMAN).await;
    assert_eq!(status, StatusCode::CONFLICT, "{error}");
    assert_eq!(error["error"]["code"], codes::GOAL_REQUEST_CONFLICT);
    let mut changed = correction.clone();
    changed["note"] = json!("A different justification");
    let (status, error) = evidence(&h, "status", &changed, HUMAN).await;
    assert_eq!(status, StatusCode::CONFLICT, "{error}");
    assert_eq!(error["error"]["code"], codes::GOAL_REQUEST_CONFLICT);
    let mut revoke = json!({
        "expected_goal_version":1, "request_key":"withdraw", "invalidate":1,
        "expected_scope":left["criteria"][0]["scope"],
        "note":"I inspected a different installation."
    });
    let (status, error) = evidence(&h, "status", &revoke, HUMAN).await;
    assert_eq!(status, StatusCode::CONFLICT, "{error}");
    assert_eq!(error["error"]["code"], "goal_evidence_stale");
    revoke["invalidate"] = json!(2);
    let mut agent = revoke.clone();
    agent["goal"] = json!("G-1");
    agent["key"] = json!("status");
    let denied = h.refused(MAIN, "link_goal_evidence", agent).await;
    assert_eq!(denied["code"], codes::HUMAN_REQUIRED, "{denied}");
    let withdrawn = record(&h, &revoke).await;
    let criterion = &withdrawn["criteria"][0];
    assert_eq!(criterion["state"], "invalidated");
    assert_eq!(criterion["history"][0]["invalidates"], 2);
    assert_eq!(criterion["history"][0]["note"], revoke["note"]);
    assert_eq!(criterion["history"][1], history[0]);
    assert_eq!(withdrawn["verified"], 0);
    assert_eq!(withdrawn["achieved_revision"], "r1");
    assert_eq!(record(&h, &revoke).await, withdrawn);
    assert_eq!(
        record(&h, &correction).await,
        withdrawn,
        "a retry cannot restore withdrawn evidence"
    );
    let fresh = record(
        &h,
        &attestation(
            &withdrawn,
            "recheck",
            true,
            "I checked the offline label on this installation.",
        ),
    )
    .await;
    assert_eq!(fresh["health"], "verified");
    let restored = &fresh["criteria"][0]["history"];
    assert_eq!(restored[0]["number"], 4);
    assert_eq!(restored[0]["used_for_achievement"], false);
    assert_eq!(restored[2], history[0]);
    assert_eq!(
        h.events()
            .await
            .iter()
            .filter(|e| e.kind == "goal.achieved")
            .count(),
        1
    );
    h.stop().await;
}

#[tokio::test]
async fn completing_more_work_does_not_restore_old_scope_or_carry_proof_to_a_replacement() {
    let mut draft = outline("human");
    // Leave a goal-wide sign-off outstanding while the editor plan is extended.
    draft["criteria"].as_array_mut().unwrap().push(json!({
        "key":"signoff", "required":true, "proof":"human", "expect":"Confirm the final release", "target":"release"
    }));
    let mut h = completed_indicator(draft.clone()).await;
    let original = attestation(
        &progress(&h).await,
        "inspect",
        true,
        "The editor displays Pending.",
    );
    let verified = record(&h, &original).await;
    assert_eq!(verified["milestones"][0]["state"], "verified");
    assert_eq!(verified["achieved_revision"], Value::Null);
    let late = attestation(&verified, "late", true, "I also checked the indicator.");
    publish_human_task(&h, "tooltip", 1).await;
    h.call(MAIN, "complete_task", json!({"id":"T-2"})).await;
    let stale = progress(&h).await;
    assert_eq!(stale["head"], verified["head"]);
    assert_eq!(stale["criteria"][0]["state"], "stale");
    assert_eq!(stale["milestones"][0]["state"], "verifying");
    assert_eq!(stale["verified"], 0);
    assert_eq!(
        stale["criteria"][0]["history"],
        verified["criteria"][0]["history"]
    );
    assert_ne!(
        stale["criteria"][0]["scope"],
        verified["criteria"][0]["scope"]
    );
    let (status, error) = evidence(&h, "status", &late, HUMAN).await;
    assert_eq!(status, StatusCode::CONFLICT, "{error}");
    assert_eq!(error["error"]["code"], "goal_evidence_stale");
    assert_eq!(record(&h, &original).await, stale);
    let renewed = record(
        &h,
        &attestation(
            &stale,
            "tooltip",
            true,
            "Both label and tooltip read Pending.",
        ),
    )
    .await;
    assert_eq!(renewed["criteria"][0]["state"], "passed");
    draft["criteria"][0]["expect"] = json!("Show Pending and the number of unsent edits");
    activate(&h, 2, draft).await;
    let replacement = progress(&h).await;
    assert_eq!(replacement["version"], 2);
    assert_eq!(replacement["criteria"][0]["history"], json!([]));
    assert_eq!(replacement["verified"], 0);
    let old = attestation(
        &renewed,
        "superseded",
        true,
        "Another inspection of the original label.",
    );
    let (status, error) = evidence(&h, "status", &old, HUMAN).await;
    assert_eq!(status, StatusCode::CONFLICT, "{error}");
    assert_eq!(error["error"]["code"], codes::GOAL_NOT_APPROVED);
    let archived = h
        .call(
            MAIN,
            "get_goal_progress",
            json!({"goal":"G-1", "version":1}),
        )
        .await;
    assert_eq!(archived["active"], false);
    assert_eq!(
        archived["criteria"][0]["history"],
        renewed["criteria"][0]["history"]
    );
    assert_eq!(progress(&h).await, replacement);
    h.stop().await;
}

/// Archiving or deleting the last open task leaves nothing to finish, so the proof is due at once, and the refusal before it names the tasks that hold it back.
#[tokio::test]
async fn an_archived_or_deleted_task_holds_no_criterion_back() {
    let mut h = Harness::start().await;
    h.connect_tagged(MAIN, &["main"]).await;
    activate(&h, 1, outline("human")).await;
    let tasks: Vec<_> = ["label", "tooltip", "icon"]
        .iter()
        .map(|key| json!({"key":key, "kind":"human", "title":format!("Set the {key}"), "description":"Configure the offline indicator."}))
        .collect();
    h.call(
        MAIN,
        "create_task_plan",
        plan("indicator", "MS-1", 0, json!(tasks)),
    )
    .await;
    h.call(MAIN, "complete_task", json!({"id":"T-1"})).await;

    let early = attestation(
        &progress(&h).await,
        "early",
        true,
        "The label reads Pending.",
    );
    let (status, error) = evidence(&h, "status", &early, HUMAN).await;
    assert_eq!(status, StatusCode::CONFLICT, "{error}");
    assert_eq!(error["error"]["code"], codes::GOAL_EVIDENCE_BLOCKED);
    assert_eq!(error["error"]["details"]["tasks"], json!(["T-2", "T-3"]));
    assert_eq!(error["error"]["details"]["unplanned"], json!([]));

    h.call(MAIN, "archive_task", json!({"id":"T-2"})).await;
    assert_eq!(progress(&h).await["criteria"][0]["ready"], false);
    h.call(MAIN, "delete_task", json!({"id":"T-3"})).await;
    let due = progress(&h).await;
    assert_eq!(due["criteria"][0]["ready"], true);
    assert_eq!(due["milestones"][0]["state"], "verifying");
    assert_eq!(due["health"], "needs_verification");

    let proof = attestation(&due, "proof", true, "The label reads Pending.");
    let verified = record(&h, &proof).await;
    assert_eq!(verified["criteria"][0]["state"], "passed");
    assert_eq!(verified["milestones"][0]["state"], "verified");
    h.stop().await;
}

/// Removing the last open task tells main that a check or flow result is due, since no other change follows to tell it.
#[tokio::test]
async fn removing_the_last_open_task_asks_for_the_proof() {
    for removal in ["archive_task", "delete_task"] {
        let mut h = Harness::start().await;
        h.connect_tagged(MAIN, &["main"]).await;
        activate(&h, 1, outline("flow")).await;
        publish_human_task(&h, "label", 0).await;
        publish_human_task(&h, "tooltip", 1).await;
        h.call(MAIN, "complete_task", json!({"id":"T-1"})).await;
        let asked = async || {
            h.events()
                .await
                .iter()
                .filter(|e| e.kind == "goal.verification_needed")
                .count()
        };
        assert_eq!(asked().await, 0, "{removal}");
        h.call(MAIN, removal, json!({"id":"T-2"})).await;
        assert_eq!(asked().await, 1, "{removal}");
        h.stop().await;
    }
}

/// Each owned task counts once in the column of its cached status, beside the criteria and never as a share: a task that waits for a prerequisite is blocked, and an archived task leaves the counts.
#[tokio::test]
async fn milestone_work_counts_the_own_tasks_by_column_beside_the_criteria() {
    let mut h = Harness::start().await;
    h.connect_tagged(MAIN, &["main"]).await;
    activate(&h, 1, outline("human")).await;
    let task = |key: &str| json!({"key":key, "kind":"human", "title":format!("Set the {key}"), "description":"Configure the offline indicator."});
    let mut tooltip = task("tooltip");
    tooltip["needs"] = json!(["label"]);
    let published = h
        .call(
            MAIN,
            "create_task_plan",
            plan(
                "indicator",
                "MS-1",
                0,
                json!([task("label"), tooltip, task("icon")]),
            ),
        )
        .await;
    assert_eq!(published["state"], "published", "{published}");
    let counts = |todo: u32, done: u32, blocked: u32| json!({"todo":todo, "in_progress":0, "review":0, "done":done, "blocked":blocked});
    let before = progress(&h).await;
    assert_eq!(before["milestones"][0]["work"], counts(2, 0, 1));
    assert_eq!(before["criteria"][0]["state"], "missing");

    h.call(MAIN, "complete_task", json!({"id":"T-1"})).await;
    h.call(MAIN, "archive_task", json!({"id":"T-3"})).await;
    let after = progress(&h).await;
    assert_eq!(after["milestones"][0]["work"], counts(1, 1, 0));
    assert_eq!(
        after["milestones"][0]["tasks"],
        json!(["T-1", "T-2", "T-3"])
    );
    assert_eq!(after["required"], 1);
    assert_eq!(after["verified"], 0);

    let (status, listed) = h
        .http(Method::GET, &format!("{GOAL}/milestones"), None, HUMAN)
        .await;
    assert_eq!(status, StatusCode::OK, "{listed}");
    assert_eq!(
        listed,
        json!({
            "goal":"G-1", "version":1, "active":true,
            "milestones":[{
                "id":"MS-1", "key":"editor", "outcome":"Show the indicator", "criteria":["status"],
                "needs":[], "state":"working", "plan_revision":1, "tasks":["T-1", "T-2", "T-3"],
                "work":counts(1, 1, 0), "missing":["status"]
            }]
        })
    );
    let (status, zero) = h
        .http(
            Method::GET,
            &format!("{GOAL}/milestones?version=0"),
            None,
            HUMAN,
        )
        .await;
    assert_eq!(status, StatusCode::BAD_REQUEST, "{zero}");
    assert_eq!(zero["error"]["code"], "invalid_request");
    let (status, missing) = h
        .http(
            Method::GET,
            "/api/v1/projects/demo/goals/G-9/milestones",
            None,
            HUMAN,
        )
        .await;
    assert_eq!(status, StatusCode::NOT_FOUND, "{missing}");
    assert_eq!(missing["error"]["code"], "not_found");
    h.stop().await;
}
