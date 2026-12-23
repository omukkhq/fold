use std::sync::Arc;
use std::time::Duration;

use axum::Router;
use axum::body::Body;
use axum::http::{Method, Request, StatusCode};
use fold_core::{
    Actor, Address, AgentActor, AgentName, HumanName, MAIN_TAG, MessageBody, RequestId, Role, Tag,
    TaskDescription, TaskId, TaskTitle, WorkerName, codes,
};
use fold_daemon::daemon::{AppState, DaemonState};
use fold_daemon::http::assets::AssetSource;
use fold_daemon::http::host::CLIENT_HEADER;
use fold_daemon::http::socket_router;
use fold_daemon::projects::{ProjectHandle, Projects};
use fold_daemon::services::agents::{
    ContextClaim, MAX_SESSION_CONTEXT, SessionFacts, render_session_context,
};
use fold_daemon::services::messages::{MessageService, SendMarks, SendMessage};
use fold_daemon::services::tasks::CreateTask;
use fold_store::agents::ClaimKind;
use fold_store::projects::ProjectRow;
use fold_store::testing::TestProject;
use http_body_util::BodyExt;
use serde_json::{Value, json};
use tower::ServiceExt;

#[cfg(test)]
fn t(number: u32) -> TaskId {
    TaskId::from_number(number).unwrap()
}

#[cfg(test)]
fn rq(number: u32) -> RequestId {
    RequestId::from_number(number).unwrap()
}

/// Creates a request of `by` with a body that no context may repeat.
#[cfg(test)]
async fn create_request(tasks: &fold_daemon::services::tasks::TaskService, by: &Actor) {
    tasks
        .create_request(by, "request text", Vec::new())
        .await
        .unwrap();
}

#[cfg(test)]
fn name(text: &str) -> AgentName {
    AgentName::parse(text).unwrap()
}

#[cfg(test)]
fn agent(worker: &str) -> Actor {
    let worker = WorkerName::parse(worker).unwrap();
    Actor::Agent(AgentActor {
        agent: worker.agent(),
        worker,
        tags: Vec::new(),
    })
}

/// Project `demo` with agents `frontend` and `backend`, and the tasks `T-1` to `T-8`, created at one instant so they are ready in number order.
#[cfg(test)]
struct Fixture {
    project: TestProject,
    state: AppState,
    handle: Arc<ProjectHandle>,
    root: String,
}

#[cfg(test)]
impl Fixture {
    async fn new() -> Self {
        let project = TestProject::new().await;
        let clock = Arc::new(project.clock().clone());
        let state: AppState = Arc::new(DaemonState {
            registry: project.registry().clone(),
            projects: Projects::default(),
            clock: clock.clone(),
            assets: AssetSource::Embedded,
            listen: "127.0.0.1:0".parse().unwrap(),
            session_lifetime: fold_daemon::services::projects::DEFAULT_SESSION_LIFETIME,
        });
        let root = project
            .paths()
            .root()
            .canonicalize()
            .unwrap()
            .to_string_lossy()
            .into_owned();
        let row = ProjectRow {
            slug: "demo".to_owned(),
            name: "Demo".to_owned(),
            root: root.clone(),
        };
        project
            .registry()
            .write(async |tx| fold_store::projects::insert_project(tx, &row, project.now()).await)
            .await
            .unwrap();
        let handle = state.projects.open(&row, clock).await.unwrap();
        let agents = handle.agents();
        for agent in ["frontend", "backend"] {
            let mut ctx = agents.start_session(1).await.unwrap();
            agents
                .register_agent(&mut ctx, &name(agent), &[])
                .await
                .unwrap();
        }
        let ana = HumanName::parse("ana").unwrap();
        project
            .registry()
            .write(async |tx| fold_store::projects::insert_human(tx, &ana, project.now()).await)
            .await
            .unwrap();
        for number in 1..=8 {
            crate::common::roles::lead_work_areas(&handle.store).await;
            handle
                .tasks
                .create_task(
                    &Actor::human(ana.clone()),
                    CreateTask {
                        title: TaskTitle::parse(&format!("Task {number}")).unwrap(),
                        description: TaskDescription::new(""),
                        labels: crate::common::roles::work_labels(),
                    },
                )
                .await
                .unwrap();
        }
        Self {
            project,
            state,
            handle,
            root,
        }
    }

    async fn send_to_frontend(&self) {
        self.send_text_to_frontend("text").await;
    }

    async fn send_text_to_frontend(&self, body: &str) {
        self.send("backend", "frontend", body).await;
    }

    fn messages(&self) -> MessageService {
        MessageService::new(
            self.handle.store.clone(),
            self.project.registry().clone(),
            self.handle.bus.clone(),
            self.handle.clock.clone(),
        )
    }

    async fn send(&self, from: &str, to: &str, body: &str) {
        self.messages()
            .send(
                &agent(from),
                SendMessage {
                    to: Address::parse_all(&[to]).unwrap(),
                    body: MessageBody::parse(body).unwrap(),
                    task: None,
                    proposal: None,
                    reply_to: None,
                },
            )
            .await
            .unwrap();
    }

    /// A message from `backend` to `to` marked `no_reply`.
    async fn send_no_reply(&self, to: &str) {
        self.messages()
            .send_with_marks(
                &agent("backend"),
                SendMessage {
                    to: Address::parse_all(&[to]).unwrap(),
                    body: MessageBody::parse("Noted: the fixture moved.").unwrap(),
                    task: None,
                    proposal: None,
                    reply_to: None,
                },
                None,
                SendMarks {
                    no_reply: true,
                    ..SendMarks::default()
                },
            )
            .await
            .unwrap();
    }

    fn advance_minutes(&self, minutes: f64) {
        self.project
            .clock()
            .advance(Duration::from_secs_f64(minutes * 60.0))
            .unwrap();
    }
}

#[cfg(test)]
async fn post(router: Router, path: &str, body: &Value) -> (StatusCode, Value) {
    let request = Request::builder()
        .header(CLIENT_HEADER, "test")
        .method(Method::POST)
        .uri(path)
        .header("content-type", "application/json")
        .body(Body::from(body.to_string()))
        .unwrap();
    let response = router.oneshot(request).await.unwrap();
    let status = response.status();
    let bytes = response.into_body().collect().await.unwrap().to_bytes();
    (status, serde_json::from_slice(&bytes).unwrap())
}

#[tokio::test]
async fn the_context_names_the_agent_its_unread_messages_claims_with_minutes_left_and_ready_tasks()
{
    let fixture = Fixture::new().await;
    fixture.send_to_frontend().await;
    fixture.send_to_frontend().await;
    fixture
        .handle
        .tasks
        .claim_task(&agent("frontend"), t(1))
        .await
        .unwrap();
    fixture.advance_minutes(10.0);
    fixture
        .handle
        .tasks
        .claim_task(&agent("frontend"), t(2))
        .await
        .unwrap();
    fixture.advance_minutes(2.5);

    let context = fixture
        .handle
        .agents()
        .session_context("demo", &name("frontend"), &fixture.handle.tasks)
        .await
        .unwrap();
    assert_eq!(
        context,
        "fold project demo.\n\
         You are agent frontend.\n\
         Unread messages: 2. Call get_inbox.\n\
         Requests to claim: none.\n\
         Claims:\n\
         - T-1 implementation: 17 minutes left\n\
         - T-2 implementation: 27 minutes left\n\
         Ready tasks:\n\
         - T-3 Task 3\n\
         - T-4 Task 4\n\
         - T-5 Task 5\n\
         - T-6 Task 6\n\
         - T-7 Task 7"
    );

    let backend = fixture
        .handle
        .agents()
        .session_context("demo", &name("backend"), &fixture.handle.tasks)
        .await
        .unwrap();
    assert!(
        backend.starts_with(
            "fold project demo.\nYou are agent backend.\nUnread messages: 0.\nRequests to claim: none.\nClaims: none.\nReady tasks:\n- T-3 Task 3\n"
        ),
        "{backend}"
    );
}

#[tokio::test]
async fn an_agent_the_project_does_not_know_gets_its_context_and_no_push_target() {
    let fixture = Fixture::new().await;
    let body = json!({
        "cwd": format!("{}/ws/t-1", fixture.root),
        "agent": "newcomer",
        "socket": "/run/user/1000/claude/inbox.sock",
        "token": "secret",
    });
    let (status, answer) = post(
        socket_router(fixture.state.clone()),
        "/api/v1/hooks/session-start",
        &body,
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{answer}");
    let context = answer["context"].as_str().unwrap();
    assert!(
        context.starts_with(
            "fold project demo.\nYou are agent newcomer, not registered in this project yet; the fold MCP server registers it when it connects.\nClaims: none.\nReady tasks:\n- T-1 Task 1\n"
        ),
        "{context}"
    );
    assert!(fixture.handle.push.sockets(&name("newcomer")).is_empty());
}

#[tokio::test]
async fn the_session_start_route_stores_the_push_target_only_with_socket_and_token() {
    let fixture = Fixture::new().await;
    let socket = socket_router(fixture.state.clone());
    let path = "/api/v1/hooks/session-start";
    let frontend = name("frontend");
    let (status, _) = post(
        socket.clone(),
        path,
        &json!({"cwd": fixture.root, "agent": "frontend", "socket": "/run/a.sock"}),
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    assert!(fixture.handle.push.sockets(&frontend).is_empty());
    let (status, answer) = post(
        socket.clone(),
        path,
        &json!({"cwd": fixture.root, "agent": "frontend", "socket": "/run/a.sock", "token": "t0k"}),
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    assert!(
        answer["context"]
            .as_str()
            .unwrap()
            .contains("agent frontend")
    );
    assert_eq!(
        fixture.handle.push.sockets(&frontend),
        [std::path::PathBuf::from("/run/a.sock")]
    );
    let (status, answer) = post(
        socket,
        path,
        &json!({"cwd": fixture.root, "agent": "frontend", "socket": "relative.sock", "token": "t"}),
    )
    .await;
    assert_eq!(status, StatusCode::BAD_REQUEST);
    assert_eq!(answer["error"]["code"], codes::INVALID_PUSH_TARGET);
}

#[tokio::test]
async fn the_stop_route_counts_unread_messages_and_refuses_a_directory_outside_the_project() {
    let fixture = Fixture::new().await;
    let socket = socket_router(fixture.state.clone());
    let path = "/api/v1/hooks/stop";
    let body = json!({"cwd": fixture.root, "agent": "frontend"});
    assert_eq!(
        post(socket.clone(), path, &body).await,
        (
            StatusCode::OK,
            json!({"unread": 0, "reason": null, "messages": [], "named": []})
        )
    );
    fixture.send_to_frontend().await;
    let carried = json!({
        "unread": 1,
        "reason": "fold: 1 new message. [m-1 from backend] \"text\"",
        "messages": ["m-1"],
        "named": ["m-1"],
    });
    assert_eq!(
        post(socket.clone(), path, &body).await,
        (StatusCode::OK, carried.clone())
    );
    assert_eq!(
        post(socket.clone(), path, &body).await,
        (StatusCode::OK, carried),
        "a hook that never reported its reason as used leaves the message undelivered for the next wake"
    );
    let delivered = json!({"cwd": fixture.root, "agent": "frontend", "messages": ["m-1"]});
    assert_eq!(
        post(socket.clone(), "/api/v1/hooks/stop/delivered", &delivered).await,
        (StatusCode::OK, json!({"delivered": 1}))
    );
    assert_eq!(
        post(socket.clone(), "/api/v1/hooks/stop/delivered", &delivered).await,
        (StatusCode::OK, json!({"delivered": 0})),
        "a delivered row keeps its first time"
    );
    assert_eq!(
        post(socket.clone(), path, &body).await,
        (
            StatusCode::OK,
            json!({"unread": 1, "reason": null, "messages": [], "named": ["m-1"]})
        ),
        "the reported message counts as delivered and stays unread until acknowledged"
    );
    let (status, answer) = post(
        socket.clone(),
        path,
        &json!({"cwd": fixture.root, "agent": "ghost"}),
    )
    .await;
    assert_eq!(status, StatusCode::NOT_FOUND);
    assert_eq!(answer["error"]["code"], codes::AGENT_NOT_REGISTERED);
    let (status, answer) = post(
        socket.clone(),
        path,
        &json!({"cwd": "/", "agent": "frontend"}),
    )
    .await;
    assert_eq!(status, StatusCode::NOT_FOUND);
    assert_eq!(answer["error"]["code"], codes::PROJECT_NOT_FOUND);
    let (status, answer) = post(
        socket,
        path,
        &json!({"cwd": fixture.root, "agent": "Not A Name"}),
    )
    .await;
    assert_eq!(status, StatusCode::BAD_REQUEST);
    assert_eq!(answer["error"]["code"], codes::INVALID_NAME);
}

#[tokio::test]
async fn a_stop_names_a_shown_message_once_and_a_new_message_names_them_again() {
    let fixture = Fixture::new().await;
    let socket = socket_router(fixture.state.clone());
    let path = "/api/v1/hooks/stop";
    let body = json!({"cwd": fixture.root, "agent": "frontend"});
    fixture.send_to_frontend().await;
    fixture.messages().inbox(&agent("frontend")).await.unwrap();
    let shown = json!({"unread": 1, "reason": null, "messages": [], "named": ["m-1"]});
    assert_eq!(
        post(socket.clone(), path, &body).await,
        (StatusCode::OK, shown.clone()),
        "an inbox read showed the message, so the stop names it without carrying it"
    );
    assert_eq!(
        post(socket.clone(), path, &body).await,
        (StatusCode::OK, shown),
        "a hook that never reported its block leaves the message for the next stop"
    );
    let used = json!({"cwd": fixture.root, "agent": "frontend", "messages": [], "named": ["m-1"]});
    assert_eq!(
        post(socket.clone(), "/api/v1/hooks/stop/delivered", &used).await,
        (StatusCode::OK, json!({"delivered": 0}))
    );
    let none = json!({"unread": 0, "reason": null, "messages": [], "named": []});
    assert_eq!(
        post(socket.clone(), path, &body).await,
        (StatusCode::OK, none.clone()),
        "a stop named the unacknowledged message once, so it keeps no later turn going"
    );

    fixture.send_to_frontend().await;
    let (status, again) = post(socket.clone(), path, &body).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(again["unread"], 2);
    assert_eq!(again["messages"], json!(["m-2"]));
    assert_eq!(again["named"], json!(["m-1", "m-2"]));
    let used = json!({"cwd": fixture.root, "agent": "frontend", "messages": ["m-2"], "named": ["m-1", "m-2"]});
    post(socket.clone(), "/api/v1/hooks/stop/delivered", &used).await;
    assert_eq!(
        post(socket.clone(), path, &body).await,
        (StatusCode::OK, none)
    );

    fixture
        .messages()
        .acknowledge(&agent("frontend"), "m-1".parse().unwrap(), false)
        .await
        .unwrap();
    assert_eq!(
        post(socket, path, &body).await.1["unread"],
        0,
        "acknowledging one of them brings no named message back"
    );
}

#[tokio::test]
async fn the_stop_route_leaves_out_what_the_agent_sent_itself_and_the_inbox_keeps_it() {
    let fixture = Fixture::new().await;
    let agents = fixture.handle.agents();
    let mut ctx = agents.start_session(1).await.unwrap();
    agents
        .register_agent(&mut ctx, &name("main"), &[Tag::parse(MAIN_TAG).unwrap()])
        .await
        .unwrap();
    let socket = socket_router(fixture.state.clone());
    let path = "/api/v1/hooks/stop";
    let body = json!({"cwd": fixture.root, "agent": "main"});
    fixture.send("main", "main", "note").await;
    assert_eq!(
        post(socket.clone(), path, &body).await,
        (
            StatusCode::OK,
            json!({"unread": 0, "reason": null, "messages": [], "named": []})
        )
    );

    fixture.send("backend", "main", "text").await;
    assert_eq!(
        post(socket.clone(), path, &body).await,
        (
            StatusCode::OK,
            json!({
                "unread": 1,
                "reason": "fold: 1 new message. [m-2 from backend] \"text\"",
                "messages": ["m-2"],
                "named": ["m-2"],
            })
        )
    );
    let used = json!({"cwd": fixture.root, "agent": "main", "messages": ["m-2"]});
    assert_eq!(
        post(socket, "/api/v1/hooks/stop/delivered", &used).await,
        (StatusCode::OK, json!({"delivered": 1}))
    );

    let context = agents
        .session_context("demo", &name("main"), &fixture.handle.tasks)
        .await
        .unwrap();
    assert!(context.contains("Unread messages: 2."), "{context}");
    fixture.advance_minutes(1.0);
    let inbox = fixture.messages().inbox(&agent("main")).await.unwrap();
    let note = &inbox[0];
    assert_eq!(note.id.to_string(), "m-1");
    assert_eq!(
        note.delivered_at,
        fixture.project.now(),
        "no stop marked the note delivered, so this read is the first"
    );
    assert_eq!(inbox.len(), 2);
}

#[tokio::test]
async fn the_stop_route_neither_counts_nor_carries_a_no_reply_message_to_the_main_agent() {
    let fixture = Fixture::new().await;
    let agents = fixture.handle.agents();
    let mut ctx = agents.start_session(1).await.unwrap();
    agents
        .register_agent(&mut ctx, &name("main"), &[Tag::parse(MAIN_TAG).unwrap()])
        .await
        .unwrap();
    let socket = socket_router(fixture.state.clone());
    let path = "/api/v1/hooks/stop";
    let body = json!({"cwd": fixture.root, "agent": "main"});
    fixture.send_no_reply("main").await;
    assert_eq!(
        post(socket.clone(), path, &body).await,
        (
            StatusCode::OK,
            json!({"unread": 0, "reason": null, "messages": [], "named": []})
        ),
        "a no_reply message waits in the main agent's digest and keeps no turn going"
    );
    assert_eq!(
        fixture
            .messages()
            .inbox(&agent("main"))
            .await
            .unwrap()
            .len(),
        1
    );

    fixture.send_no_reply("frontend").await;
    assert_eq!(
        post(
            socket,
            path,
            &json!({"cwd": fixture.root, "agent": "frontend"})
        )
        .await,
        (
            StatusCode::OK,
            json!({
                "unread": 1,
                "reason": "fold: 1 new message. [m-2 from backend] \"Noted: the fixture moved.\"",
                "messages": ["m-2"],
                "named": ["m-2"],
            })
        ),
        "an agent without a digest gets a no_reply message as any message"
    );
}

#[tokio::test]
async fn the_stop_route_carries_what_fits_and_leaves_the_rest_undelivered() {
    let fixture = Fixture::new().await;
    let socket = socket_router(fixture.state.clone());
    let path = "/api/v1/hooks/stop";
    let body = json!({"cwd": fixture.root, "agent": "frontend"});
    let long = "x".repeat(7000);
    for _ in 0..3 {
        fixture.send_text_to_frontend(&long).await;
    }
    let entry = |n: u32| format!(" [m-{n} from backend] \"{long}\"");

    let (_, first) = post(socket.clone(), path, &body).await;
    assert_eq!(
        first["reason"],
        json!(format!(
            "fold: 3 new messages.{}{} 1 more message: call get_inbox.",
            entry(1),
            entry(2)
        ))
    );
    assert_eq!(first["messages"], json!(["m-1", "m-2"]));
    let used = json!({"cwd": fixture.root, "agent": "frontend", "messages": first["messages"]});
    post(socket.clone(), "/api/v1/hooks/stop/delivered", &used).await;
    let (_, second) = post(socket.clone(), path, &body).await;
    assert_eq!(
        second["reason"],
        json!(format!("fold: 1 new message.{}", entry(3))),
        "only the carried messages were marked delivered"
    );
    assert_eq!(second["unread"], json!(3));
    let used = json!({"cwd": fixture.root, "agent": "frontend", "messages": second["messages"]});
    post(socket.clone(), "/api/v1/hooks/stop/delivered", &used).await;

    fixture.send_text_to_frontend(&"y".repeat(20_000)).await;
    let (_, cut) = post(socket, path, &body).await;
    let reason = cut["reason"].as_str().unwrap();
    assert!(reason.len() <= 16 * 1024, "{}", reason.len());
    assert!(
        reason.ends_with("y\" (cut: read m-4 whole with get_thread)"),
        "{}",
        &reason[reason.len() - 80..]
    );
}

#[tokio::test]
async fn every_hook_route_is_not_found_on_the_tcp_router() {
    let fixture = Fixture::new().await;
    let body = json!({
        "cwd": fixture.root,
        "agent": "frontend",
        "socket": "/run/a.sock",
        "token": "t0k",
        "workspace": ".fold/ws/review-p-1",
    });
    for path in [
        "/api/v1/hooks/session-start",
        "/api/v1/hooks/stop",
        "/api/v1/hooks/stop/delivered",
        "/api/v1/hooks/edit",
    ] {
        let (status, answer) = post(
            crate::common::signed_in_router(&fixture.state, "ana").await,
            path,
            &body,
        )
        .await;
        assert_eq!(status, StatusCode::NOT_FOUND, "{path}");
        assert_eq!(answer["error"]["code"], codes::NOT_FOUND, "{path}");
    }
    assert!(fixture.handle.push.sockets(&name("frontend")).is_empty());
}

#[test]
fn the_context_is_capped_at_1500_characters_and_counts_the_claims_it_leaves_out() {
    let claims = (1..=14)
        .map(|number| ContextClaim {
            task: t(number),
            kind: if number % 2 == 0 {
                ClaimKind::Review
            } else {
                ClaimKind::Implementation
            },
            minutes_left: u64::from(number % 3),
        })
        .collect();
    let facts = SessionFacts {
        project: "p".repeat(600),
        agent: name("frontend"),
        registered: true,
        unread: 3,
        requests: None,
        claims,
        ready: (20..25)
            .map(|number| (t(number), "é".repeat(400)))
            .collect(),
        note: None,
        assignment: None,
    };
    let text = render_session_context(&facts);
    assert_eq!(text.chars().count(), MAX_SESSION_CONTEXT);
    assert!(text.ends_with('…'));
    assert!(text.contains("- T-1 implementation: 1 minute left\n"));
    assert!(text.contains("- T-2 review: 2 minutes left\n"));
    assert!(text.contains("- T-3 implementation: lease expired\n"));
    assert!(text.contains("- and 4 more\n"));
    let title = format!("- T-20 {}…\n", "é".repeat(99));
    assert!(text.contains(&title), "a title is cut to 100 characters");

    let short = SessionFacts {
        project: "demo".to_owned(),
        claims: Vec::new(),
        ready: Vec::new(),
        unread: 0,
        ..facts
    };
    assert_eq!(
        render_session_context(&short),
        "fold project demo.\nYou are agent frontend.\nUnread messages: 0.\nClaims: none.\nReady tasks: none."
    );

    let orchestrator = |requests: Vec<u32>| SessionFacts {
        project: "demo".to_owned(),
        agent: name("frontend"),
        registered: true,
        unread: 0,
        requests: Some(requests.into_iter().map(rq).collect()),
        claims: Vec::new(),
        ready: Vec::new(),
        note: None,
        assignment: None,
    };
    assert_eq!(
        render_session_context(&orchestrator(Vec::new())),
        "fold project demo.\nYou are agent frontend.\nUnread messages: 0.\nRequests to claim: none.\nClaims: none.\nReady tasks: none."
    );
    let many = render_session_context(&orchestrator((1..=12).collect()));
    assert!(
        many.contains(
            "\nRequests to claim: RQ-1, RQ-2, RQ-3, RQ-4, RQ-5, RQ-6, RQ-7, RQ-8, RQ-9, RQ-10 and 2 more. Call get_request for each, then claim_request.\n"
        ),
        "{many}"
    );
}

#[test]
fn a_supervised_task_workers_summary_takes_the_place_of_its_claims_and_leaves_the_ready_tasks_room()
{
    use fold_core::assignment::{AssignedTask, AssignmentFacts, DecisionFact};
    let tasks = (1..=30)
        .map(|number| AssignedTask {
            id: t(number),
            title: "é".repeat(200),
            kind: fold_core::TaskKind::NoProposal,
            claim_minutes: Some(5),
            workspace: None,
            proposal: None,
            failed_runs: Vec::new(),
            decisions: vec![DecisionFact {
                date: "2026-12-01".to_owned(),
                text: "d".repeat(120),
            }],
        })
        .collect();
    let facts = SessionFacts {
        project: "demo".to_owned(),
        agent: name("web-worker"),
        registered: true,
        unread: 0,
        requests: None,
        claims: vec![ContextClaim {
            task: t(1),
            kind: ClaimKind::Implementation,
            minutes_left: 20,
        }],
        ready: (40..45)
            .map(|number| (t(number), "r".repeat(100)))
            .collect(),
        note: None,
        assignment: Some(AssignmentFacts::TaskWorker(tasks)),
    };
    let text = render_session_context(&facts);
    assert!(text.chars().count() <= MAX_SESSION_CONTEXT, "{text}");
    assert!(!text.contains("Claims"), "{text}");
    assert!(
        text.contains("Unread messages: 0.\nYour tasks, from fold records:\nT-1 "),
        "{text}"
    );
    let more = text
        .lines()
        .find(|line| line.starts_with("- and "))
        .unwrap_or_else(|| panic!("no count of the lines left out: {text}"));
    assert!(more.ends_with(" more"), "{more}");
    assert!(
        text.ends_with(&format!(
            "Ready tasks:\n- T-40 {}\n- T-41 {}\n- T-42 {}\n- T-43 {}\n- T-44 {}",
            "r".repeat(100),
            "r".repeat(100),
            "r".repeat(100),
            "r".repeat(100),
            "r".repeat(100)
        )),
        "the ready tasks keep their room: {text}"
    );
    assert!(!text.ends_with('…'), "no line is cut: {text}");
}

#[test]
fn a_supervised_reviewers_summary_names_changed_contracts_and_earlier_findings_within_the_limit() {
    use fold_core::assignment::{AssignedReview, AssignmentFacts, Finding};
    use fold_core::reviews::{ContractKind, Verdict};
    use fold_core::{CommentId, ProposalId};
    let review = AssignedReview {
        proposal: ProposalId::from_number(3).unwrap(),
        task: t(7),
        version: 30,
        own_verdict: Some((29, Verdict::RequestChanges)),
        scope: None,
        runs: Vec::new(),
        checkout: None,
        contracts: vec![(ContractKind::Routes, 2), (ContractKind::Database, 1)],
        earlier_findings: (1..30)
            .rev()
            .map(|version| Finding {
                version,
                reviewer: "reviewer".to_owned(),
                comments: (1..=9)
                    .map(|n| CommentId::from_number(n).unwrap())
                    .collect(),
            })
            .collect(),
    };
    let facts = SessionFacts {
        project: "demo".to_owned(),
        agent: name("reviewer"),
        registered: true,
        unread: 0,
        requests: None,
        claims: Vec::new(),
        ready: Vec::new(),
        note: None,
        assignment: Some(AssignmentFacts::Reviewer(vec![review])),
    };
    let text = render_session_context(&facts);
    assert!(text.chars().count() <= MAX_SESSION_CONTEXT, "{text}");
    assert!(
        text.contains(
            "P-3 for T-7: review v30 since v29, where your verdict was request_changes; no review checkout yet\n\
             - changed contracts: routes 2, database 1\n\
             - earlier findings on v29 by reviewer: 9 comments (rc-1, rc-2, rc-3, rc-4, rc-5 and 4 more)\n"
        ),
        "the newest findings come first: {text}"
    );
    assert!(
        text.lines()
            .any(|line| line.starts_with("- and ") && line.ends_with(" more")),
        "the summary counts the findings it leaves out: {text}"
    );
}

#[tokio::test]
async fn an_orchestrator_that_starts_after_a_request_was_made_gets_the_requests_that_wait_for_a_drafter()
 {
    let fixture = Fixture::new().await;
    let tasks = &fixture.handle.tasks;
    let ana = Actor::human(HumanName::parse("ana").unwrap());
    for _ in 0..3 {
        create_request(tasks, &ana).await;
    }
    create_request(tasks, &agent("frontend")).await;
    tasks
        .claim_request(
            &agent("backend"),
            rq(2),
            fold_core::requests::RequestKind::Bug,
            "Fix the board",
        )
        .await
        .unwrap();
    tasks
        .close_request(&ana, rq(3), "not needed")
        .await
        .unwrap();

    let context = async |agent: &str| {
        fixture
            .handle
            .agents()
            .session_context("demo", &name(agent), tasks)
            .await
            .unwrap()
    };
    let lead = context("frontend").await;
    assert!(
        lead.contains(
            "\nUnread messages: 0.\nRequests to claim: RQ-1. Call get_request for each, then claim_request.\nClaims:"
        ),
        "a claimed, a closed and its own request are left out: {lead}"
    );
    assert!(
        !lead.contains("Fix the board") && !lead.contains("request text"),
        "ids, never the text: {lead}"
    );
    crate::common::roles::give_role(&fixture.handle.store, "review", Role::Reviewer, None).await;
    let reviewer = context("review").await;
    assert!(!reviewer.contains("Requests"), "{reviewer}");

    tasks
        .release_request(&agent("backend"), rq(2))
        .await
        .unwrap();
    let lead = context("frontend").await;
    assert!(
        lead.contains("Requests to claim: RQ-1, RQ-2."),
        "a released request waits again: {lead}"
    );
}
