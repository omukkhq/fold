#![cfg(test)]

use std::sync::Arc;

use fold_core::{AgentName, Tag};
use fold_daemon::mcp::FoldServer;
use fold_daemon::services::agents::AgentService;
use fold_daemon::services::events::{EventBus, EventService};
use fold_daemon::services::messages::MessageService;
use fold_daemon::services::tasks::TaskService;
use fold_daemon::services::workspaces::WorkspaceService;
use fold_store::testing::TestProject;
use rmcp::model::CallToolRequestParams;
use rmcp::service::RunningService;
use rmcp::{RoleClient, ServiceExt};
use serde_json::{Value, json};

const LEASE: u64 = 30;

type Client = RunningService<RoleClient, ()>;

/// A session of the agent `name` over an in-memory stream, served by a fold server of `project`.
async fn connect(project: &TestProject, agents: &AgentService, name: &str) -> Client {
    let bus = EventBus::new();
    let clock = Arc::new(project.clock().clone());
    let session = agents.start_session(7).await.unwrap();
    let server = FoldServer::new(
        agents.clone(),
        EventService::new(project.store().clone(), bus.clone()),
        WorkspaceService::new(
            project.store().clone(),
            bus.clone(),
            clock.clone(),
            project.paths().clone(),
            LEASE,
        ),
        TaskService::new(project.store().clone(), bus.clone(), clock.clone(), LEASE),
        MessageService::new(
            project.store().clone(),
            project.registry().clone(),
            bus,
            clock,
        ),
        session,
    );
    let (client_end, server_end) = tokio::io::duplex(256 * 1024);
    tokio::spawn(async move {
        if let Ok(running) = server.serve(server_end).await {
            let _ = running.waiting().await;
        }
    });
    let client = ().serve(client_end).await.unwrap();
    let registered = call(&client, "register_agent", json!({"name": name})).await;
    assert!(registered.get("error").is_none(), "{registered}");
    client
}

/// The JSON of the call's result: the tool's answer, or `{"error": ...}` for a refusal.
async fn call(client: &Client, tool: &str, arguments: Value) -> Value {
    let Value::Object(arguments) = arguments else {
        panic!("arguments must be an object");
    };
    let result = client
        .call_tool(CallToolRequestParams::new(tool.to_owned()).with_arguments(arguments))
        .await
        .unwrap();
    serde_json::from_str(&result.content[0].as_text().unwrap().text).unwrap()
}

async fn hint_of_missing_task(client: &Client) -> String {
    let answer = call(client, "get_task", json!({"id": "T-99"})).await;
    assert_eq!(answer["error"]["code"], "task_not_found", "{answer}");
    answer["error"]["hint"]
        .as_str()
        .unwrap_or_default()
        .to_owned()
}

async fn repeating(project: &TestProject) -> Vec<Value> {
    let rows: Vec<String> =
        sqlx::query_scalar("SELECT data FROM events WHERE type = 'worker.repeating' ORDER BY seq")
            .fetch_all(project.store().read())
            .await
            .unwrap();
    rows.iter()
        .map(|data| serde_json::from_str(data).unwrap())
        .collect()
}

async fn fold_messages_to(project: &TestProject, worker: &str) -> Vec<String> {
    sqlx::query_scalar(
        "SELECT m.body FROM messages m
         JOIN message_recipients r ON r.message_id = m.id
         JOIN workers w ON w.id = r.worker_id
         WHERE m.sender_kind = 'fold' AND w.name = ?1
         ORDER BY m.number",
    )
    .bind(worker)
    .fetch_all(project.store().read())
    .await
    .unwrap()
}

#[tokio::test]
async fn the_third_identical_refusal_escalates_once_and_tells_the_main_agent() {
    let project = TestProject::new().await;
    let agents = AgentService::new(
        project.store().clone(),
        EventBus::new(),
        Arc::new(project.clock().clone()),
    );
    let mut boss = agents.start_session(8).await.unwrap();
    agents
        .register_agent(
            &mut boss,
            &AgentName::parse("boss").unwrap(),
            &[Tag::parse("main").unwrap()],
        )
        .await
        .unwrap();
    let client = connect(&project, &agents, "web").await;

    for _ in 0..2 {
        let hint = hint_of_missing_task(&client).await;
        assert!(!hint.contains("do not send it again"), "{hint}");
    }
    assert!(repeating(&project).await.is_empty());
    let hint = hint_of_missing_task(&client).await;
    assert!(hint.contains("three times in a row"), "{hint}");
    // `web` is a session without a role, so its step is the main agent.
    assert!(hint.contains("send_message to the main agent"), "{hint}");
    assert_eq!(
        repeating(&project).await,
        [json!({"agent": "web", "tool": "get_task", "code": "task_not_found", "count": 3})]
    );
    let told = fold_messages_to(&project, "boss").await;
    assert_eq!(told.len(), 1, "{told:?}");
    assert!(
        told[0].contains("@web") && told[0].contains("get_task"),
        "{}",
        told[0]
    );

    let hint = hint_of_missing_task(&client).await;
    assert!(hint.contains("three times in a row"), "{hint}");
    assert_eq!(repeating(&project).await.len(), 1);

    let answered = call(&client, "list_agents", json!({})).await;
    assert!(answered.get("error").is_none(), "{answered}");
    let hint = hint_of_missing_task(&client).await;
    assert!(!hint.contains("do not send it again"), "{hint}");
}

#[tokio::test]
async fn other_arguments_or_another_refusal_between_start_the_count_again() {
    let project = TestProject::new().await;
    let agents = AgentService::new(
        project.store().clone(),
        EventBus::new(),
        Arc::new(project.clock().clone()),
    );
    let client = connect(&project, &agents, "web").await;
    hint_of_missing_task(&client).await;
    hint_of_missing_task(&client).await;
    let other = call(&client, "get_task", json!({"id": "T-98"})).await;
    assert_eq!(other["error"]["code"], "task_not_found");
    hint_of_missing_task(&client).await;
    let hint = hint_of_missing_task(&client).await;
    assert!(!hint.contains("do not send it again"), "{hint}");
    assert!(repeating(&project).await.is_empty());
}
