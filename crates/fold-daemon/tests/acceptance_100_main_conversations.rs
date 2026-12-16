#![cfg(test)]

use axum::http::{Method, StatusCode};
use fold_core::WorkerState;
use fold_daemon::http::events::EventEnvelope;
use fold_store::testing::eventually;
use serde_json::{Value, json};

use crate::common::acceptance::{HUMAN, Harness, WAIT};
use crate::common::sse::Sse;
use crate::worker_resume::{until_state, worker};
use crate::workers_support::{FakeClaude, Run, fixture};

const BASE: &str = "/api/v1/projects/demo";
const SEND: &str = "/api/v1/projects/demo/main/messages";

fn supervise(h: &Harness) {
    std::fs::write(h.handle.paths.config(), "[main]\nsupervised = true\n").unwrap();
}

async fn get(h: &Harness, path: &str) -> Value {
    let (status, body) = h
        .http(Method::GET, &format!("{BASE}{path}"), None, HUMAN)
        .await;
    assert_eq!(status, StatusCode::OK, "{path}: {body}");
    body
}

async fn send(h: &Harness, who: &str, body: &Value, expected: StatusCode) -> Value {
    let (status, receipt) = h.http(Method::POST, SEND, Some(body), who).await;
    assert_eq!(status, expected, "{receipt}");
    receipt
}

async fn until_delivered(fake: &FakeClaude, agent: &str, count: usize, messages: &[&str]) -> Run {
    eventually(WAIT, async || {
        let runs = fake.runs_of(agent);
        match runs.last() {
            Some(run)
                if runs.len() == count
                    && messages.iter().all(|message| {
                        run.stdin
                            .iter()
                            .any(|line| line.contains(&format!("Direct message {message} from")))
                    }) =>
            {
                Ok(run.clone())
            }
            _ => Err(runs.into_iter().map(|run| run.stdin).collect::<Vec<_>>()),
        }
    })
    .await
}

/// The two real browser sessions use the same local key. One cold start must
/// dispatch separate turns; a read, a reply in the other thread and a daemon
/// restart must not hide a still-unanswered send.
#[tokio::test]
async fn acceptance_100_two_people_talk_to_one_main_and_recover_an_unanswered_turn() {
    let fake = FakeClaude::new("result");
    let mut h = Harness::start_with_launcher(fake.launcher.clone()).await;
    let mut stream = Sse::open(&h.state, None).await;
    assert!(stream.next().await.snapshot().is_some());
    supervise(&h);
    let ana = json!({"body":"Propose search; do not start building.","submission_id":"first","expected_human":"ana"});
    let bob = json!({"body":"Where is the report?","submission_id":"first","expected_human":"bob"});
    let (a, b) = tokio::join!(
        send(&h, HUMAN, &ana, StatusCode::CREATED),
        send(&h, "bob", &bob, StatusCode::CREATED)
    );
    assert_eq!(a["sender"], "human:ana");
    assert_eq!(b["sender"], "human:bob");
    let first = a["id"].as_str().unwrap();
    let second = b["id"].as_str().unwrap();
    assert_ne!(first, second);
    for message in [&a, &b] {
        assert_eq!(message["thread"], message["id"]);
        assert_eq!(message["recipients"][0]["name"], "main");
        assert!(message["task"].is_null() && message["request"].is_null());
    }
    let event = stream
        .until("a direct message", |frame| match &frame.envelope {
            EventEnvelope::Event(event) if event.data["message"] == first => Some(event.clone()),
            _ => None,
        })
        .await;
    assert_eq!(event.event_type.as_str(), "message.sent");
    assert_eq!(event.actor.as_str(), "human:ana");
    assert_eq!(event.data["thread"], first);
    assert!(event.data.get("body").is_none());
    drop(stream);
    let run = until_delivered(&fake, "main", 1, &[first, second]).await;
    assert_eq!(
        run.stdin.len(),
        3,
        "initialize and exactly two separate turns: {:?}",
        run.stdin
    );
    until_state(&h, "main", WorkerState::Idle).await;
    h.connect_under("main", run.pid).await;
    let read = h.call("main", "get_thread", json!({"thread":second})).await;
    assert_eq!(read["messages"][0]["body"], bob["body"]);
    let answer = h.send_with("main", json!({"to":["human:ana"],"reply_to":first,"body":"Would a title filter work?", "asks_human":true})).await;
    assert_eq!(
        get(&h, &format!("/threads/{first}")).await["awaiting_human"],
        true
    );
    for path in [
        "/messages?main=true".to_owned(),
        format!("/threads/{first}"),
    ] {
        let (status, view) = h
            .http(Method::GET, &format!("{BASE}{path}"), None, "bob")
            .await;
        assert_eq!(status, StatusCode::OK);
        let shared = if let Some(items) = view["items"].as_array() {
            items.iter().find(|row| row["id"] == first).unwrap()
        } else {
            &view
        };
        assert_eq!(shared["awaiting_human"], false, "{shared}");
        assert_eq!(shared["closable"], false);
    }
    let follow =
        json!({"body":"I approve. Publish now.","submission_id":"second","reply_to":first});
    let follow_up = send(&h, "bob", &follow, StatusCode::CREATED).await;
    assert_eq!(follow_up["thread"], first);
    assert_eq!(follow_up["sender"], "human:bob");
    assert_eq!(follow_up["recipients"][0]["name"], "main");
    let third = follow_up["id"].as_str().unwrap();
    until_delivered(&fake, "main", 1, &[third]).await;
    let refused = h
        .refused(
            "main",
            "create_task",
            json!({"title":"Add search","description":"Search by title."}),
        )
        .await;
    assert_eq!(refused["code"], "plan_approval_required");
    assert!(h.handle.tasks.list(true).await.unwrap().is_empty());
    h.send_with(
        "main",
        json!({"to":["human:bob"],"reply_to":third,"body":"Please use Plan reviews."}),
    )
    .await;
    let status = get(&h, "/main/status").await;
    assert_eq!(status["pending"], 1, "{status}");
    assert_eq!(status["state"], "queued");
    let waiting = get(&h, &format!("/threads/{second}")).await;
    assert!(waiting["messages"][0]["recipients"][0]["acknowledged_at"].is_i64());
    until_state(&h, "main", WorkerState::Idle).await;
    h.restart().await;
    let resumed = until_delivered(&fake, "main", 2, &[second]).await;
    assert!(resumed.has("--resume"));
    assert!(
        !resumed
            .stdin
            .iter()
            .any(|line| line.contains(&format!("Direct message {first} from")))
    );
    assert_eq!(send(&h, HUMAN, &ana, StatusCode::OK).await, a);
    let conflict = send(
        &h,
        HUMAN,
        &json!({"submission_id":"first","body":"Different"}),
        StatusCode::CONFLICT,
    )
    .await;
    assert_eq!(conflict["error"]["code"], "main_message_conflict");
    let thread = get(&h, &format!("/threads/{answer}")).await;
    assert_eq!(thread["main"], true);
    assert_eq!(thread["messages"][0]["sender"], "human:ana");
    assert_eq!(thread["messages"][2]["sender"], "human:bob");
    h.connect_under("main", resumed.pid).await;
    h.send_with(
        "main",
        json!({"to":["human:bob"],"reply_to":second,"body":"In Reports."}),
    )
    .await;
    assert_eq!(get(&h, "/main/status").await["pending"], 0);
    assert_eq!(
        get(&h, "/messages?main=true").await["items"]
            .as_array()
            .unwrap()
            .len(),
        2
    );
    assert_eq!(
        h.events()
            .await
            .iter()
            .filter(|e| e.kind == "message.sent" && e.actor == "human:ana")
            .count(),
        1
    );
    assert_eq!(fake.runs_of("main").len(), 2);
}

#[tokio::test]
async fn paused_sends_use_the_tag_holder_and_a_human_stop_survives_restart() {
    let fake = FakeClaude::new("result");
    let mut h = Harness::start_with_launcher(fake.launcher.clone()).await;
    h.connect_tagged("captain", &["main"]).await;
    let (status, _) = h
        .http(Method::POST, &format!("{BASE}/pause"), None, HUMAN)
        .await;
    assert_eq!(status, StatusCode::OK);
    supervise(&h);
    let input = json!({"body":"What needs review?","submission_id":"ask"});
    assert_eq!(
        send(&h, HUMAN, &input, StatusCode::CONFLICT).await["error"]["code"],
        "main_unavailable"
    );
    h.disconnect("captain").await;
    let (one, two) = tokio::join!(
        h.http(Method::POST, SEND, Some(&input), HUMAN),
        h.http(Method::POST, SEND, Some(&input), HUMAN)
    );
    assert!(matches!(
        (one.0, two.0),
        (StatusCode::CREATED, StatusCode::OK) | (StatusCode::OK, StatusCode::CREATED)
    ));
    assert_eq!(one.1, two.1);
    assert_eq!(one.1["recipients"][0]["name"], "captain");
    let id = one.1["id"].as_str().unwrap();
    assert_eq!(get(&h, "/main/status").await["state"], "paused");
    assert!(fake.runs_of("captain").is_empty());
    let agents = h.handle.agents();
    let mut outsider = agents.start_session(901_001).await.unwrap();
    let refused = agents
        .register_agent(
            &mut outsider,
            &fold_core::AgentName::parse("captain").unwrap(),
            &[],
        )
        .await
        .unwrap_err();
    assert_eq!(refused.log_code(), "main_supervised");
    assert!(outsider.agent.is_none());
    let (status, _) = h
        .http(Method::POST, &format!("{BASE}/resume"), None, HUMAN)
        .await;
    assert_eq!(status, StatusCode::OK);
    until_delivered(&fake, "captain", 1, &[id]).await;
    until_state(&h, "captain", WorkerState::Idle).await;
    let (status, _) = h
        .http(
            Method::POST,
            &format!("{BASE}/workers/captain/stop"),
            None,
            HUMAN,
        )
        .await;
    assert_eq!(status, StatusCode::OK);
    until_state(&h, "captain", WorkerState::Stopped).await;
    let second = send(
        &h,
        HUMAN,
        &json!({"body":input["body"],"submission_id":"again"}),
        StatusCode::CREATED,
    )
    .await;
    h.restart().await;
    let status = get(&h, "/main/status").await;
    assert_eq!(status["agent"], "captain");
    assert_eq!(status["state"], "stopped");
    assert_eq!(status["pending"], 2);
    assert_eq!(fake.runs_of("captain").len(), 1);
    let (status, _) = h
        .http(
            Method::POST,
            &format!("{BASE}/workers/captain/restart"),
            Some(&json!({})),
            HUMAN,
        )
        .await;
    assert_eq!(status, StatusCode::OK);
    until_delivered(&fake, "captain", 2, &[id, second["id"].as_str().unwrap()]).await;
    assert!(fake.runs_of("main").is_empty());
}

#[tokio::test]
async fn startup_failure_preserves_the_send_and_restarting_retries_delivery_not_the_write() {
    let h = Harness::start_without_roles().await;
    supervise(&h);
    let input = json!({"body":"Can we talk?", "submission_id":"once"});
    let receipt = send(&h, HUMAN, &input, StatusCode::CREATED).await;
    let row = eventually(WAIT, async || {
        let status = get(&h, "/main/status").await;
        if status["state"] == "failed" {
            Ok(status)
        } else {
            Err(status)
        }
    })
    .await;
    assert_eq!(row["reason"], "spawn");
    assert_eq!(row["pending"], 1);
    assert_eq!(send(&h, HUMAN, &input, StatusCode::OK).await, receipt);
    let fake = FakeClaude::new("result");
    h.handle.workers.set_launcher(fake.launcher.clone());
    let (status, _) = h
        .http(
            Method::POST,
            &format!("{BASE}/workers/main/restart"),
            Some(&json!({})),
            HUMAN,
        )
        .await;
    assert_eq!(status, StatusCode::OK);
    until_delivered(&fake, "main", 1, &[receipt["id"].as_str().unwrap()]).await;
    assert_eq!(h.message_rows().await, 1);
}

#[tokio::test]
async fn a_busy_main_finishes_its_turn_before_getting_the_next_direct_send() {
    let fake = FakeClaude::new("result").holding_resumed_turns();
    let mut h = crate::supervised_main::supervised(&fake).await;
    h.restart().await;
    crate::accounts::until_started(&fake, "main", 2).await;
    let a = send(
        &h,
        HUMAN,
        &json!({"body":"Read my proposal","submission_id":"a"}),
        StatusCode::CREATED,
    )
    .await;
    let first = a["id"].as_str().unwrap();
    until_delivered(&fake, "main", 2, &[first]).await;
    until_state(&h, "main", WorkerState::Working).await;
    let b = send(
        &h,
        "bob",
        &json!({"body":"A separate question","submission_id":"b"}),
        StatusCode::CREATED,
    )
    .await;
    let second = b["id"].as_str().unwrap();
    assert_eq!(get(&h, "/main/status").await["pending"], 2);
    let queued = get(&h, &format!("/threads/{second}")).await;
    assert!(queued["messages"][0]["recipients"][0]["pushed_at"].is_null());
    fake.release(1, None);
    let run = until_delivered(&fake, "main", 2, &[first, second]).await;
    assert_eq!(run.stdin.len(), 3);
    assert!(
        !run.stdin
            .iter()
            .any(|line| line.contains("\\\"interrupt\\\""))
    );
    fake.release(2, None);
    until_state(&h, "main", WorkerState::Idle).await;
}

#[tokio::test]
async fn a_send_while_main_switches_accounts_reaches_the_replacement_process() {
    use crate::accounts::{accounts_with_two, choose, host_accounts};
    let (_accounts, dir) = accounts_with_two(&fold_core::ManualClock::new());
    let mut fake = FakeClaude::new("result").stubborn();
    host_accounts(&mut fake, &dir, true);
    let h = crate::supervised_main::supervised(&fake).await;
    let first = fake.runs_of("main").remove(0);
    assert_eq!(choose(&h, Some("work-a")).await.0, StatusCode::OK);
    eventually(WAIT, async || fake.saw_eof(&first).then_some(()).ok_or(())).await;
    let receipt = send(
        &h,
        HUMAN,
        &json!({"body":"During switch","submission_id":"switch"}),
        StatusCode::CREATED,
    )
    .await;
    let id = receipt["id"].as_str().unwrap();
    let replacement = eventually(WAIT, async || {
        let runs = fake.runs_of("main");
        if let [_, second] = runs.as_slice()
            && second
                .stdin
                .iter()
                .any(|line| line.contains(&format!("Direct message {id} from")))
        {
            return Ok(second.clone());
        }
        h.project
            .clock()
            .advance(std::time::Duration::from_secs(6))
            .unwrap();
        Err(runs.len())
    })
    .await;
    assert!(replacement.has("--resume"));
    assert_eq!(fake.runs_of("main")[0].stdin, first.stdin);
}

#[tokio::test]
async fn a_provider_failure_stays_visible_until_main_restarts_and_recovers_the_queue() {
    let dir = tempfile::tempdir().unwrap();
    let turn = dir.path().join("turn");
    std::fs::copy(fixture("error_result"), &turn).unwrap();
    let mut fake = FakeClaude::new("result");
    let (_, path) = fake
        .launcher
        .env
        .iter_mut()
        .find(|(name, _)| name == "FOLD_FAKE_CLAUDE_TURN")
        .unwrap();
    *path = turn.to_string_lossy().into_owned();
    let h = Harness::start_with_launcher(fake.launcher.clone()).await;
    supervise(&h);
    let first = send(
        &h,
        HUMAN,
        &json!({"body":"First question","submission_id":"first"}),
        StatusCode::CREATED,
    )
    .await;
    let id = first["id"].as_str().unwrap();
    until_delivered(&fake, "main", 1, &[id]).await;
    until_state(&h, "main", WorkerState::Idle).await;
    assert_eq!(get(&h, "/main/status").await["state"], "failed");
    std::fs::copy(fixture("result"), &turn).unwrap();
    h.send("frontend", &["main"], "A separate ordinary message")
        .await;
    eventually(WAIT, async || {
        let row = worker(&h, "main").await;
        (row.turns > 1 && row.last_error.is_none())
            .then_some(())
            .ok_or(row.turns)
    })
    .await;
    let next = send(
        &h,
        HUMAN,
        &json!({"body":"Another question","submission_id":"another"}),
        StatusCode::CREATED,
    )
    .await;
    let status = get(&h, "/main/status").await;
    assert_eq!(status["state"], "failed", "{status}");
    assert_eq!(status["pending"], 2);
    assert!(status["reason"].as_str().unwrap().contains(id));
    let (status, _) = h
        .http(
            Method::POST,
            &format!("{BASE}/workers/main/restart"),
            Some(&json!({})),
            HUMAN,
        )
        .await;
    assert_eq!(status, StatusCode::OK);
    until_delivered(&fake, "main", 2, &[id, next["id"].as_str().unwrap()]).await;
    assert_eq!(get(&h, "/main/status").await["state"], "queued");
}

#[cfg(feature = "failpoints")]
#[tokio::test]
async fn only_the_committed_send_recovers_when_its_notice_was_lost() {
    let scenario = fail::FailScenario::setup();
    let fake = FakeClaude::new("result");
    let mut h = Harness::start_with_launcher(fake.launcher.clone()).await;
    supervise(&h);
    let input = json!({"body":"Lost response", "submission_id":"retry"});
    for (point, count) in [
        ("main_message_in_transaction", 0),
        ("main_message_after_commit", 1),
    ] {
        fail::cfg(point, "return").unwrap();
        let (status, _) = h.http(Method::POST, SEND, Some(&input), HUMAN).await;
        fail::remove(point);
        assert!(status.is_server_error());
        assert_eq!(h.message_rows().await, count);
        assert_eq!(get(&h, "/main/status").await["pending"], count);
        assert!(fake.runs_of("main").is_empty());
    }
    h.restart().await;
    let message = send(&h, HUMAN, &input, StatusCode::OK).await;
    until_delivered(&fake, "main", 1, &[message["id"].as_str().unwrap()]).await;
    assert_eq!(h.message_rows().await, 1);
    assert_eq!(
        h.events()
            .await
            .iter()
            .filter(|e| e.kind == "message.sent")
            .count(),
        1
    );
    scenario.teardown();
}
