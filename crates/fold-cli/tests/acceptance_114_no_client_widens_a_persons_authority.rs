#![cfg(test)]

use std::net::SocketAddr;
use std::process::Output;
use std::sync::Arc;
use std::time::Duration;

use fold_core::{Clock, ManualClock};
use fold_daemon::http::host::CLIENT_HEADER;
use fold_daemon::{Daemon, DaemonConfig, RunningDaemon};
use serde_json::{Value, json};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::TcpStream;

use crate::common::{Host, Session};

const MAIN: &str = "frontend";
const BASE: &str = "/api/v1/projects/app";

/// The host's daemon in this process, on its default socket, so `fld` and an agent's MCP session reach it, and on a free loopback port for a browser. Its clock moves only when the test moves it.
async fn daemon(host: &Host, clock: Arc<ManualClock>) -> (RunningDaemon, SocketAddr) {
    let daemon = Daemon::start(
        DaemonConfig {
            listen: "127.0.0.1:0".parse().unwrap(),
            socket: host.default_socket(),
            data_dir: host.data_home().join("fold"),
            runtime_dir: host.runtime_base().join("fold"),
            web_dir: None,
            session_lifetime: fold_daemon::services::projects::DEFAULT_SESSION_LIFETIME,
        },
        clock,
    )
    .await
    .unwrap();
    let addr = daemon.http_addr();
    (daemon, addr)
}

/// `fld args` in the project as the person `ana` at the host's terminal.
async fn fld(host: &Host, args: &[&str]) -> Output {
    host.fold(args, &host.root)
        .env("FOLD_HUMAN", "ana")
        .output()
        .await
        .unwrap()
}

fn stdout(output: &Output) -> String {
    assert!(output.status.success(), "{output:?}");
    String::from_utf8(output.stdout.clone()).unwrap()
}

/// One request of a browser over TCP with its session cookie; gives the status and the JSON body, if any.
async fn browser(
    addr: SocketAddr,
    method: &str,
    path: &str,
    cookie: &str,
    body: Option<&Value>,
) -> (u16, Value) {
    let mut stream = TcpStream::connect(addr).await.unwrap();
    let body = body.map_or_else(String::new, Value::to_string);
    let request = format!(
        "{method} {BASE}{path} HTTP/1.1\r\nhost: 127.0.0.1\r\nconnection: close\r\ncookie: {cookie}\r\n{CLIENT_HEADER}: test\r\ncontent-type: application/json\r\ncontent-length: {}\r\n\r\n{body}",
        body.len()
    );
    stream.write_all(request.as_bytes()).await.unwrap();
    let mut response = Vec::new();
    stream.read_to_end(&mut response).await.unwrap();
    let text = String::from_utf8(response).unwrap();
    let status = text.split_whitespace().nth(1).unwrap().parse().unwrap();
    let (_, payload) = text.split_once("\r\n\r\n").unwrap();
    // A chunked answer carries its JSON between the chunk sizes.
    let json = payload
        .find('{')
        .and_then(|start| payload.rfind('}').map(|end| &payload[start..=end]))
        .and_then(|text| serde_json::from_str(text).ok())
        .unwrap_or(Value::Null);
    (status, json)
}

/// Signs the person in with a new web token over TCP; gives the `fold_session` cookie pair.
async fn sign_in(host: &Host, addr: SocketAddr) -> String {
    let token = stdout(&fld(host, &["token", "create", "ana", "--label", "browser"]).await);
    let token = token.trim_end();
    let mut stream = TcpStream::connect(addr).await.unwrap();
    let body = format!("{{\"token\":\"{token}\"}}");
    let request = format!(
        "POST /api/v1/session HTTP/1.1\r\nhost: 127.0.0.1\r\nconnection: close\r\n{CLIENT_HEADER}: test\r\ncontent-type: application/json\r\ncontent-length: {}\r\n\r\n{body}",
        body.len()
    );
    stream.write_all(request.as_bytes()).await.unwrap();
    let mut response = Vec::new();
    stream.read_to_end(&mut response).await.unwrap();
    let text = String::from_utf8(response).unwrap();
    text.lines()
        .find_map(|line| {
            line.split_once(':')
                .filter(|(name, _)| name.eq_ignore_ascii_case("set-cookie"))
                .and_then(|(_, value)| value.trim().split(';').next())
                .map(str::to_owned)
        })
        .unwrap_or_else(|| panic!("{text}"))
}

fn task(key: &str) -> Value {
    json!({"key": key, "title": format!("Build {key}"), "description": format!("Implement {key}."), "labels": ["ui"]})
}

fn split(name: &str, revision: u32, approval: Option<&str>) -> Value {
    let mut request = json!({
        "goal": "G-1", "expected_goal_version": 1, "milestone": "MS-1", "expected_plan_revision": revision,
        "name": name, "expected_version": 0, "request_key": name,
        "summary": "Split the editor", "reason": "The editor has two parts.",
        "operations": [{"op": "split", "task": "T-2", "into": ["toolbar"]}],
        "tasks": [{
            "key": "toolbar", "title": "Build the toolbar", "description": "Implement the toolbar.",
            "labels": ["ui"], "parent": "T-2", "needs": ["T-1"]
        }]
    });
    if let Some(approval) = approval {
        request["approval"] = json!(approval);
    }
    request
}

/// One project, reached three ways: the person's browser over TCP with a session, the person's `fld` at the host's terminal, and the user's own main agent over MCP. A stale plan revision is refused on every path; an expired delegation stops delegated writes while personal main's approval with the user's words still publishes; a revoked browser session writes nothing more, while the person at the terminal keeps their own authority, also to adopt and move a task.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn acceptance_114_no_client_widens_a_persons_authority() {
    let host = Host::new().await;
    let clock = Arc::new(ManualClock::new());
    let (daemon, addr) = daemon(&host, clock.clone()).await;
    let cookie = sign_in(&host, addr).await;
    let main = Session::connect_main(&host.default_socket(), &host.root, MAIN).await;
    main.ok("create_label", json!({"name": "ui", "color": "sage"}))
        .await;
    main.ok("define_area", json!({"name": "web", "label": "ui"}))
        .await;

    // Main drafts the goal with delegation terms that end in an hour; the person approves it and grants them in the browser.
    let expires = clock.now().as_millis() + 3_600_000;
    let draft = json!({
        "outcome": "Keep an offline edit and send it once.", "rationale": "Work through outages.",
        "constraints": [], "exclusions": [],
        "criteria": [{"key": "saved", "required": true, "proof": "human", "expect": "The edit survives a restart", "target": "editor"}],
        "milestones": [
            {"key": "local", "outcome": "Save offline", "criteria": ["saved"], "needs": []},
            {"key": "share", "outcome": "Sync on reconnect", "criteria": ["saved"], "needs": ["local"]}
        ],
        "delegation": {
            "operations": ["publish", "split"], "areas": ["web"], "kinds": ["proposal"],
            "human_review_areas": [], "allow_main_approves": false,
            "limits": {"max_tasks_per_revision": 4, "max_revisions": 10, "max_retries": 1},
            "expires_at": expires
        }
    });
    main.ok(
        "draft_goal",
        json!({"request_key": "draft-1", "expected_goal_version": 0, "draft": draft}),
    )
    .await;
    main.ok(
        "submit_goal",
        json!({"goal": "G-1", "expected_goal_version": 1, "request_key": "submit-1"}),
    )
    .await;
    let (status, goal) = browser(addr, "GET", "/goals/G-1", &cookie, None).await;
    assert_eq!(status, 200, "{goal}");
    let digest = goal["delegation"]["digest"].clone();
    let (status, decided) = browser(
        addr,
        "POST",
        "/goals/G-1/versions/1/decision",
        &cookie,
        Some(&json!({"action": "approve_with_delegation", "delegation_digest": digest, "request_key": "approve-1"})),
    )
    .await;
    assert_eq!(status, 200, "{decided}");
    assert_eq!(decided["delegation"]["standing"], "granted", "{decided}");

    // Main publishes the first plan under the delegation: T-1 and T-2 in MS-1. T-3 is a task of no goal.
    let mut editor = task("editor");
    editor["needs"] = json!(["store"]);
    let first = json!({
        "candidate": {
            "name": "offline", "summary": "Save offline", "request_key": "offline", "expected_version": 0,
            "scope": {"goal": "G-1", "goal_version": 1, "milestone": "MS-1", "expected_plan_revision": 0}
        },
        "tasks": [task("store"), editor]
    });
    let published = main.ok("create_task_plan", first.clone()).await;
    assert_eq!(
        (&published["state"], &published["route"]),
        (&json!("published"), &json!("delegated")),
        "{published}"
    );
    let footer = main
        .ok(
            "create_task",
            json!({"title": "Fix the footer", "labels": ["ui"]}),
        )
        .await;
    assert_eq!(footer["id"], "T-3");

    // A stale revision is refused the same way on each path.
    let mut stale = first;
    stale["candidate"]["name"] = json!("again");
    stale["candidate"]["request_key"] = json!("again");
    let (failed, refused) = main.call("create_task_plan", stale).await;
    assert!(failed, "{refused}");
    assert_eq!(refused["error"]["code"], "plan_version_stale", "{refused}");
    let (status, refused) = browser(
        addr,
        "POST",
        "/milestones/MS-1/adoptions",
        &cookie,
        Some(&json!({
            "tasks": ["T-3"], "expected_plan_revision": 0, "preview_digest": "0".repeat(64),
            "reason": "The footer is part of it.", "request_key": "adopt-stale"
        })),
    )
    .await;
    assert_eq!(status, 409, "{refused}");
    assert_eq!(refused["error"]["code"], "plan_version_stale");
    let output = fld(
        &host,
        &[
            "goal",
            "adopt",
            "MS-1",
            "--tasks",
            "T-3",
            "--revision",
            "0",
            "--reason",
            "The footer is part of it.",
            "--yes",
        ],
    )
    .await;
    assert!(!output.status.success(), "{output:?}");
    assert!(
        String::from_utf8_lossy(&output.stderr).contains("plan_version_stale"),
        "{output:?}"
    );

    // Once the delegation expires, main's split no longer publishes on its own; the user's words still do in personal mode.
    clock.advance(Duration::from_secs(2 * 3600)).unwrap();
    let (failed, expired) = main.call("propose_replan", split("toolbar", 1, None)).await;
    assert!(failed, "{expired}");
    assert_eq!(expired["error"]["code"], "delegation_inactive", "{expired}");
    assert_eq!(expired["error"]["details"]["standing"], "expired");
    let split = main
        .ok(
            "propose_replan",
            split("toolbar-words", 1, Some("Yes, split the editor.")),
        )
        .await;
    assert_eq!(split["state"], "published", "{split}");
    assert_eq!(split["route"], "terminal");

    // A revoked browser session writes nothing more; the person at the terminal still adopts and moves the task.
    assert_eq!(
        stdout(&fld(&host, &["token", "revoke", "wt-1"]).await),
        "revoked wt-1\n"
    );
    let (status, refused) = browser(
        addr,
        "POST",
        "/milestones/MS-2/transfers",
        &cookie,
        Some(&json!({"task": "T-1", "reason": "Later.", "request_key": "browser-move"})),
    )
    .await;
    assert_eq!(status, 401, "{refused}");
    assert_eq!(refused["error"]["code"], "auth_required");
    let adopted = stdout(
        &fld(
            &host,
            &[
                "goal",
                "adopt",
                "MS-1",
                "--tasks",
                "T-3",
                "--revision",
                "2",
                "--reason",
                "The footer is part of it.",
                "--yes",
            ],
        )
        .await,
    );
    assert!(adopted.contains("T-3"), "{adopted}");
    let moved = stdout(
        &fld(
            &host,
            &[
                "goal",
                "transfer",
                "T-3",
                "--to",
                "MS-2",
                "--reason",
                "The footer ships with sync.",
            ],
        )
        .await,
    );
    assert!(
        moved.contains("Moved T-3 from MS-1 to MS-2 of G-1 v1"),
        "{moved}"
    );
    let owned = main.ok("get_task_ownership", json!({"task": "T-3"})).await;
    assert_eq!(owned["milestone"], "MS-2", "{owned}");
    let kinds: Vec<_> = owned["records"]
        .as_array()
        .unwrap()
        .iter()
        .map(|record| (record["kind"].clone(), record["by"].clone()))
        .collect();
    assert_eq!(
        kinds,
        [
            (json!("adoption"), Value::Null),
            (json!("transfer"), json!("human:ana"))
        ]
    );
    assert_eq!(owned["records"][1]["reason"], "The footer ships with sync.");
    let history = stdout(&fld(&host, &["goal", "history", "G-1"]).await);
    assert!(
        history.contains("v1 T-3 moved from MS-1 to MS-2"),
        "{history}"
    );
    assert!(
        history.contains("reason: The footer ships with sync."),
        "{history}"
    );
    // The revoked browser's move of T-1 left no record: its receipt is still its only owner.
    let untouched = main.ok("get_task_ownership", json!({"task": "T-1"})).await;
    assert_eq!(untouched["milestone"], "MS-1", "{untouched}");
    assert_eq!(untouched["records"].as_array().unwrap().len(), 1);
    assert_eq!(untouched["records"][0]["kind"], "receipt");
    daemon.shutdown().await;
}
