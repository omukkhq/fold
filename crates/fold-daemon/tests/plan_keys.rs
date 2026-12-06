#![cfg(test)]

use serde_json::{Value, json};

use crate::common::acceptance::Harness;

const MAIN: &str = "frontend";
const LEAD: &str = "backend";

async fn harness() -> Harness {
    let mut h = Harness::start_without_leads().await;
    h.make_main(MAIN).await;
    h.lead_area(LEAD).await;
    h
}

async fn task(h: &Harness, id: &str) -> Value {
    h.call(MAIN, "get_task", json!({"id": id})).await
}

async fn updated_events(h: &Harness) -> usize {
    h.events()
        .await
        .iter()
        .filter(|event| event.kind == "task.updated")
        .count()
}

#[test]
fn every_key_input_names_the_whole_key_rule() {
    const RULE: &str =
        "1 to 32 ASCII letters, digits, - or _, never in the form of a task id such as `T-5`.";
    let mut tools = fold_daemon::mcp::tasks::tools();
    tools.extend(fold_daemon::mcp::tasks::requests::tools());
    let openapi = serde_json::to_value(fold_daemon::http::openapi()).unwrap();
    let mut descriptions = vec![(
        "DraftCardView",
        openapi["components"]["schemas"]["DraftCardView"]["properties"]["key"]["description"]
            .clone(),
    )];
    for (name, input) in [
        ("create_task_plan", "PlannedTaskInput"),
        ("submit_request_draft", "CardInput"),
        ("edit_request_draft", "CardInput"),
    ] {
        let tool = tools.iter().find(|tool| tool.name == name).unwrap();
        let schema = Value::Object(tool.input_schema.as_ref().clone());
        descriptions.push((
            name,
            schema["$defs"][input]["properties"]["key"]["description"].clone(),
        ));
    }
    for (name, description) in descriptions {
        let description = description.as_str().unwrap();
        assert!(description.ends_with(RULE), "{name}: {description}");
    }
}

#[tokio::test]
async fn tasks_of_a_plan_that_name_each_other_get_ids() {
    let h = harness().await;
    let created = h
        .call(
            MAIN,
            "create_task_plan",
            json!({"tasks": [
                {"key": "api", "title": "Serve it", "description": "Feeds #ui. Not #uix, `#ui` or #nokey; see #T-99.", "checklist": [{"text": "Tell #ui"}, {"text": "Ship"}]},
                {"key": "ui", "title": "Show it", "description": "Läuft nach #api — und #api.rs bleibt.\n```\nfld #api\n```", "needs": ["api"]}
            ]}),
        )
        .await;
    assert_eq!(created["tasks"][0]["id"], "T-1");
    assert_eq!(created["tasks"][1]["id"], "T-2");
    let api = task(&h, "T-1").await;
    assert_eq!(
        api["description"],
        "Feeds #T-2. Not #uix, `#ui` or #nokey; see #T-99."
    );
    assert_eq!(api["checklists"][0]["items"][0]["text"], "Tell #T-2");
    assert_eq!(api["checklists"][0]["items"][1]["text"], "Ship");
    assert_eq!(
        task(&h, "T-2").await["description"],
        "Läuft nach #T-1 — und #api.rs bleibt.\n```\nfld #api\n```"
    );
    assert_eq!(updated_events(&h).await, 0);
}

#[tokio::test]
async fn a_published_draft_names_its_tasks_by_id() {
    let h = harness().await;
    h.call(
        MAIN,
        "create_task_plan",
        json!({"draft": "v1", "tasks": [
            {"key": "db", "title": "Store it", "description": "Read by #api."},
            {"key": "api", "title": "Serve it", "description": "Needs #db first.", "needs": ["db"], "checklist": [{"text": "Migrate #db"}]}
        ]}),
    )
    .await;
    let published = h
        .call(
            MAIN,
            "publish_task_plan",
            json!({"draft": "v1", "summary": "Two tasks", "approval": "Go ahead"}),
        )
        .await;
    let db = published["tasks"][0]["id"].as_str().unwrap().to_owned();
    let api = published["tasks"][1]["id"].as_str().unwrap().to_owned();
    assert_eq!(
        task(&h, &db).await["description"],
        format!("Read by #{api}.")
    );
    let api = task(&h, &api).await;
    assert_eq!(api["description"], format!("Needs #{db} first."));
    assert_eq!(
        api["checklists"][0]["items"][0]["text"],
        format!("Migrate #{db}")
    );
    let read = h.call(MAIN, "get_task_plan", json!({"name": "v1"})).await;
    assert_eq!(read["state"], "published");
}

#[tokio::test]
async fn an_approved_request_draft_names_its_cards_by_id() {
    let h = Harness::start_without_roles().await;
    crate::common::roles::give_role(
        &h.handle.store,
        "review",
        fold_core::roles::Role::AreaLead,
        None,
    )
    .await;
    h.call(
        "backend",
        "create_request",
        json!({"body": "Saving a task with an empty title gives a 500 error."}),
    )
    .await;
    h.call(
        "review",
        "claim_request",
        json!({"id": "RQ-1", "kind": "bug", "title": "Empty task title fails"}),
    )
    .await;
    h.call(
        "review",
        "submit_request_draft",
        json!({
            "id": "RQ-1",
            "cards": [
                {"key": "fix", "title": "Refuse an empty title", "description": "Checked by #test, not by #tests."},
                {"key": "test", "title": "Test an empty title", "description": "Covers #fix."}
            ],
        }),
    )
    .await;
    let approved = h
        .call(
            "backend",
            "approve_request_draft",
            json!({"id": "RQ-1", "expected_version": 1}),
        )
        .await;
    assert_eq!(approved["tasks"], json!(["T-1", "T-2"]));
    let fix = h.call("backend", "get_task", json!({"id": "T-1"})).await;
    assert_eq!(fix["description"], "Checked by #T-2, not by #tests.");
    let test = h.call("backend", "get_task", json!({"id": "T-2"})).await;
    assert_eq!(test["description"], "Covers #T-1.");
}
