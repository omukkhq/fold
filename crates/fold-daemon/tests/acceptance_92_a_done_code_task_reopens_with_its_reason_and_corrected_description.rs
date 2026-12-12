#![cfg(test)]

use axum::http::{Method, StatusCode};
use fold_core::codes;
use serde_json::{Value, json};

use crate::common::acceptance::{HUMAN, Harness, SLUG, assert_in_order};
use crate::common::invariants::assert_consistent;

const ENDPOINT: (&str, &str) = ("src/login.txt", "POST /login\n");
const FIXED: (&str, &str) = ("src/login.txt", "POST /login\nGET /login -> 405\n");

const DESCRIPTION: &str = "Scope: the endpoint answers POST /login.\n\n**Decisions**\n- 2026-12-01: the login is a POST. By: the user. Source: the main agent's conversation.";
const CORRECTED: &str = "Scope: the endpoint answers POST /login and refuses GET /login with 405.\n\n**Decisions**\n- 2026-12-01: the login is a POST. By: the user. Source: the main agent's conversation.\n- 2026-12-11: GET /login is refused with 405. By: the user. Source: the main agent's conversation. Replaces: any answer to GET /login.";

async fn reopen(harness: &Harness, task: &str, body: Option<&Value>) -> (StatusCode, Value) {
    harness
        .http(
            Method::POST,
            &format!("/api/v1/projects/{SLUG}/tasks/{task}/reopen"),
            body,
            HUMAN,
        )
        .await
}

async fn task(harness: &Harness, task: &str) -> Value {
    harness
        .call("review", "get_task", json!({"id": task}))
        .await
}

async fn integrate(harness: &Harness, proposal: &str) {
    harness.approve(proposal).await;
    let version = harness.version_of("review", proposal).await;
    let integrated = harness
        .call(
            "review",
            "integrate_proposal",
            json!({"id": proposal, "expected_version": version}),
        )
        .await;
    assert_eq!(integrated["result"], "succeeded", "{integrated}");
}

/// Acceptance 92: a human reopens a Done code task with the defect, how it was found, the evidence and the corrected description. A reopen without a part of it is refused and changes nothing. The task leaves Done, keeps its first proposal and integration in history, its area lead is told it is ready, a task worker sends a new proposal, and the integration of that proposal completes the task again.
#[tokio::test]
async fn acceptance_92_a_done_code_task_reopens_with_its_reason_and_the_next_proposal_completes_it_again()
 {
    let harness = Harness::start().await;
    let created = harness
        .call(
            "backend",
            "create_task",
            json!({"title": "Add the login endpoint", "description": DESCRIPTION, "labels": ["backend-work"]}),
        )
        .await;
    let id = created["id"].as_str().unwrap().to_owned();
    let work = harness.start_work("backend", &id).await;
    work.write(&[ENDPOINT]);
    let first = harness
        .propose("backend", &work, "Add the login endpoint")
        .await;
    harness.give_review("review", &first).await;
    integrate(&harness, &first).await;
    assert_eq!(task(&harness, &id).await["status"], "done");

    let fields = |defect: &str, description: &str| {
        json!({
            "defect": defect,
            "how_found": "a user sent GET /login",
            "evidence": "the endpoint answered 200",
            "description": description,
        })
    };
    let before = harness.events().await.len();
    for (body, code, part) in [
        (None, codes::TASK_REOPEN_REASON_MISSING, Some("defect")),
        (
            Some(fields("", CORRECTED)),
            codes::TASK_REOPEN_REASON_MISSING,
            Some("defect"),
        ),
        (
            Some(fields("GET is not refused", DESCRIPTION)),
            codes::TASK_REOPEN_DESCRIPTION_UNCHANGED,
            None,
        ),
        (
            Some(fields(
                "GET is not refused",
                "Scope: the endpoint refuses GET /login with 405.\n\n**Decisions**\n- 2026-12-01: the login is a POST. By: the user. Source: the main agent's conversation.",
            )),
            codes::TASK_REOPEN_DECISION_MISSING,
            None,
        ),
    ] {
        let (status, refused) = reopen(&harness, &id, body.as_ref()).await;
        assert_eq!(status, StatusCode::BAD_REQUEST, "{refused}");
        assert_eq!(refused["error"]["code"], code, "{refused}");
        assert_eq!(
            refused["error"]["details"]["part"].as_str(),
            part,
            "{refused}"
        );
        assert!(refused["error"]["details"]["hint"].is_string(), "{refused}");
    }
    let still = task(&harness, &id).await;
    assert_eq!(still["status"], "done", "{still}");
    assert_eq!(still["description"], DESCRIPTION, "{still}");
    assert!(harness.command_events_since(before).await.is_empty());

    let (status, reopened) = reopen(
        &harness,
        &id,
        Some(&fields("GET is not refused", CORRECTED)),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{reopened}");
    assert_eq!(reopened["status"], "todo", "{reopened}");
    assert_eq!(reopened["description"], CORRECTED, "{reopened}");
    let rows: Vec<(String, String, String)> = sqlx::query_as(
        "SELECT r.defect, r.how_found, r.evidence FROM task_reopens r JOIN tasks t ON t.id = r.task_id WHERE t.number = 1",
    )
    .fetch_all(harness.handle.store.read())
    .await
    .unwrap();
    assert_eq!(
        rows,
        [(
            "GET is not refused".to_owned(),
            "a user sent GET /login".to_owned(),
            "the endpoint answered 200".to_owned()
        )]
    );
    let (status, view) = harness
        .http(
            Method::GET,
            &format!("/api/v1/projects/{SLUG}/tasks/{id}"),
            None,
            HUMAN,
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{view}");
    let listed = view["reopens"].as_array().unwrap();
    assert_eq!(listed.len(), 1, "{view}");
    assert_eq!(listed[0]["by"], format!("human:{HUMAN}"), "{view}");
    assert_eq!(listed[0]["defect"], "GET is not refused", "{view}");
    assert_eq!(listed[0]["how_found"], "a user sent GET /login", "{view}");
    assert_eq!(listed[0]["evidence"], "the endpoint answered 200", "{view}");
    assert!(listed[0]["at"].is_i64(), "{view}");
    let inbox = harness.call("backend", "get_inbox", json!({})).await;
    let notice = inbox["messages"]
        .as_array()
        .unwrap()
        .iter()
        .find(|message| {
            message["task"] == id.as_str()
                && message["body"].as_str().unwrap().contains("ready again")
        })
        .unwrap_or_else(|| panic!("no notice: {inbox}"));
    assert_eq!(notice["from"], "fold", "{notice}");
    let old = harness
        .call("review", "get_proposal", json!({"id": first}))
        .await;
    assert_eq!(old["state"], "integrated", "{old}");

    let again = harness.start_work("backend", &id).await;
    again.write(&[FIXED]);
    let second = harness
        .propose("backend", &again, "Refuse GET on the login endpoint")
        .await;
    assert_ne!(second, first);
    harness.give_review("review", &second).await;
    integrate(&harness, &second).await;
    let done = task(&harness, &id).await;
    assert_eq!(done["status"], "done", "{done}");

    let events = harness.events().await;
    let of_task: Vec<_> = events
        .into_iter()
        .filter(|event| event.task.as_deref() == Some(id.as_str()))
        .collect();
    assert_in_order(
        &of_task,
        &[
            "proposal.integrated",
            "task.updated",
            "task.reopened",
            "task.status_changed",
            "proposal.integrated",
        ],
    );
    assert_consistent(&harness.project).await;
}
