#![cfg(test)]

use axum::http::{Method, StatusCode};
use fold_core::{AgentName, Role, WorkerState};
use fold_daemon::mcp::handshake::{self, Answer, PROTOCOL_VERSION};
use fold_store::testing::eventually;
use serde_json::{Value, json};
use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};

use crate::common::acceptance::{HUMAN, Harness, WAIT};
use crate::worker_resume::{until_runs, until_state, worker};
use crate::workers_support::{FakeClaude, Run};

const MAIN: &str = "main";
const BASE: &str = "/api/v1/projects/demo";

fn supervise(harness: &Harness, on: bool) {
    std::fs::write(
        std::path::Path::new(harness.root()).join(".fold/config.toml"),
        format!("[main]\nsupervised = {on}\n"),
    )
    .unwrap();
}

/// A project whose setting has fold run the main agent, after a daemon start ran it: `main` is idle after its first turn, and [`HUMAN`] is a human of the project.
pub(crate) async fn supervised(fake: &FakeClaude) -> Harness {
    let mut harness = Harness::start_with_launcher(fake.launcher.clone()).await;
    fold_daemon::services::projects::ensure_human(
        harness.project.registry(),
        harness.project.clock(),
        &fold_core::HumanName::parse(HUMAN).unwrap(),
    )
    .await
    .unwrap();
    supervise(&harness, true);
    harness.restart().await;
    until_runs(fake, MAIN, 1).await;
    until_state(&harness, MAIN, WorkerState::Idle).await;
    harness
}

async fn http(
    harness: &Harness,
    method: Method,
    path: &str,
    body: Option<Value>,
) -> (StatusCode, Value) {
    harness
        .http(method, &format!("{BASE}{path}"), body.as_ref(), HUMAN)
        .await
}

/// A human's reply in the thread of `message`, returned by id.
async fn reply(harness: &Harness, message: &str, body: &str) -> String {
    let (status, sent) = http(
        harness,
        Method::POST,
        "/feedback",
        Some(json!({"reply_to": message, "body": body})),
    )
    .await;
    assert_eq!(status, StatusCode::CREATED, "{sent}");
    sent["id"].as_str().unwrap().to_owned()
}

/// A session of the supervised main's own adapter, from inside the process tree of its newest run.
pub(crate) async fn connect_main(harness: &mut Harness, fake: &FakeClaude) {
    let run = fake.runs_of(MAIN).pop().expect("the supervised main runs");
    harness.connect_under(MAIN, run.pid).await;
}

/// The supervised main asks the humans to approve its plan, linked to no task, and ends its turn; returns the ask.
async fn ask_for_the_plan(harness: &mut Harness, fake: &FakeClaude) -> String {
    connect_main(harness, fake).await;
    let ask = harness
        .send_with(
            MAIN,
            json!({
                "to": ["humans"],
                "body": "Plan: one task, T-1, for the search box. OK?",
                "choices": ["OK", "Change it"],
                "asks_human": true,
            }),
        )
        .await;
    harness.disconnect(MAIN).await;
    ask
}

/// A human's stop of the supervised main on the Agents screen, which holds it.
async fn stop(harness: &Harness) {
    let (status, body) = http(harness, Method::POST, "/workers/main/stop", None).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    until_state(harness, MAIN, WorkerState::Stopped).await;
}

/// A stop of the supervised main that fold makes itself, such as the stop once it has answered its messages: the row is not held. It returns once the exit is recorded; work that waits can start the main again at once.
pub(crate) async fn stop_by_fold(harness: &Harness) {
    harness
        .handle
        .agents()
        .stop_worker(&fold_core::Actor::System, &AgentName::parse(MAIN).unwrap())
        .await
        .unwrap();
}

/// Whether a human's stop holds the supervised main.
async fn held(harness: &Harness) -> bool {
    let row = worker(harness, MAIN).await;
    fold_store::agents::worker_held(harness.handle.store.read(), row.id)
        .await
        .unwrap()
}

/// One handshake of `agent` with `tags` and the daemon's answer; an accepted session is closed again.
async fn handshake_of(harness: &Harness, agent: &str, tags: &[&str]) -> Answer {
    let (client_end, server_end) = tokio::io::duplex(64 * 1024);
    let server = tokio::spawn(handshake::accept(
        harness.state.clone(),
        server_end,
        Default::default(),
    ));
    let (read, mut write) = tokio::io::split(client_end);
    let hello = json!({"fold": PROTOCOL_VERSION, "cwd": harness.root(), "pid": 910_000, "agent": agent, "tags": tags});
    write
        .write_all(format!("{hello}\n").as_bytes())
        .await
        .unwrap();
    let mut read = BufReader::new(read);
    let mut line = String::new();
    tokio::time::timeout(WAIT, read.read_line(&mut line))
        .await
        .expect("the handshake answer within the wait")
        .unwrap();
    drop((read, write));
    tokio::time::timeout(WAIT, server)
        .await
        .expect("the session ends within the wait")
        .unwrap();
    serde_json::from_str(&line).unwrap()
}

/// The user turns of `run` that hold `text`.
fn turns_with<'a>(run: &'a Run, text: &str) -> Vec<&'a String> {
    run.stdin
        .iter()
        .filter(|line| line.contains(text))
        .collect()
}

/// The newest run of `main` once one of its stdin lines holds `text`.
pub(crate) async fn until_told(fake: &FakeClaude, text: &str) -> Run {
    eventually(WAIT, async || {
        let run = fake.runs_of(MAIN).pop();
        match run {
            Some(run) if !turns_with(&run, text).is_empty() => Ok(run),
            other => Err(other.map(|run| run.stdin)),
        }
    })
    .await
}

#[tokio::test]
async fn a_daemon_start_runs_the_supervised_main_with_its_role_and_the_main_tag() {
    let mut fake = FakeClaude::new("result");
    fake.launcher
        .env
        .push(("GIT_DIR".to_owned(), "/srv/kept/.git".to_owned()));
    let harness = supervised(&fake).await;
    let runs = fake.runs_of(MAIN);
    assert_eq!(runs.len(), 1);
    assert_eq!(runs[0].env["GIT_DIR"], "/srv/kept/.git");
    // The main works in the project folder, so fold neither adds a ceiling nor removes an inherited one.
    let fold_dir = std::path::Path::new(harness.root()).join(".fold");
    let ceiling = runs[0].env.get("GIT_CEILING_DIRECTORIES");
    assert_eq!(
        ceiling.map(String::as_str),
        std::env::var("GIT_CEILING_DIRECTORIES").ok().as_deref()
    );
    assert_ne!(ceiling.map(std::path::Path::new), Some(fold_dir.as_path()));
    assert!(runs[0].has("--session-id"));
    assert!(
        runs[0].stdin[1].contains("fold started you as main, the main agent of this project"),
        "{}",
        runs[0].stdin[1]
    );
    let prompt =
        std::fs::read_to_string(runs[0].flag("--append-system-prompt-file").unwrap()).unwrap();
    assert!(prompt.starts_with("# Main agent\n"), "{prompt}");
    assert!(prompt.contains("## Supervised main: no terminal"));
    let row = worker(&harness, MAIN).await;
    assert_eq!((row.role, row.area), (Role::Main, None));
    let agents = harness.handle.agents();
    let starter = agents
        .starter(&agents.actor_of(&main_worker(&harness).await).await.unwrap())
        .await
        .unwrap();
    assert_eq!(starter, fold_core::policy::Starter::MainAgent);
    let refused = harness
        .refused("frontend", "start_worker", json!({"role": "main"}))
        .await;
    assert_eq!(refused["code"], "worker_start_denied", "{refused}");
    let main = fold_core::AgentName::parse(MAIN).unwrap();
    let context = agents
        .session_context("demo", &main, &harness.handle.tasks)
        .await
        .unwrap();
    assert!(
        !context.contains("from fold records"),
        "the supervised main reads its summary in the first turn of a new session, not at each session start: {context}"
    );
    let facts = agents.assignment(&main).await.unwrap().unwrap();
    assert_eq!(
        fold_core::assignment::render(&facts, 2000),
        "The project, from fold records:\nOpen milestones: none.\nGoals that wait for a person's decision: none.\nPlans that wait for a decision: none.",
        "what else waits for a person comes from get_needs_you, never from a count of the summary"
    );
    use fold_core::tasks::goals::{CriterionDraft, GoalDraft, MilestoneDraft, ProofKind};
    let ana = fold_core::Actor::human(fold_core::HumanName::parse("ana").unwrap());
    let draft = GoalDraft {
        outcome: "Recover offline edits".into(),
        rationale: String::new(),
        constraints: vec![],
        exclusions: vec![],
        criteria: vec![CriterionDraft {
            key: "recovery".into(),
            required: true,
            proof: ProofKind::Human,
            expect: "A person can see the edits after restart".into(),
            target: "offline queue".into(),
        }],
        milestones: vec![MilestoneDraft {
            key: "storage".into(),
            outcome: "Store edits locally".into(),
            criteria: vec![],
            needs: vec![],
        }],
        delegation: None,
    };
    let goal = harness
        .handle
        .tasks
        .draft_goal(&ana, None, 0, "draft", &draft)
        .await
        .unwrap()
        .summary
        .goal;
    harness
        .handle
        .tasks
        .submit_goal(&ana, goal, 1, "submit")
        .await
        .unwrap();
    let facts = agents.assignment(&main).await.unwrap().unwrap();
    assert!(
        fold_core::assignment::render(&facts, 2000).contains(&format!(
            "\nGoals that wait for a person's decision (1): {goal} v1\n"
        )),
        "a submitted goal version waits for a person's decision"
    );
}

pub(crate) async fn main_worker(harness: &Harness) -> fold_store::agents::WorkerRow {
    let store = &harness.handle.store;
    let agent = fold_store::agents::find_agent(store.read(), &AgentName::parse(MAIN).unwrap())
        .await
        .unwrap()
        .unwrap();
    fold_store::agents::main_worker(store.read(), agent.id)
        .await
        .unwrap()
        .unwrap()
}

#[tokio::test]
async fn the_supervised_main_runs_its_role_model_without_an_advisor_and_a_reported_model_never_reaches_its_restart()
 {
    let mut fake = FakeClaude::new("result");
    fake.launcher.claude_version = Some(fold_daemon::services::agents::claude::ClaudeVersion::new(
        2, 1, 337,
    ));
    let mut harness = Harness::start_with_launcher(fake.launcher.clone()).await;
    fold_daemon::services::projects::ensure_human(
        harness.project.registry(),
        harness.project.clock(),
        &fold_core::HumanName::parse(HUMAN).unwrap(),
    )
    .await
    .unwrap();
    std::fs::write(
        std::path::Path::new(harness.root()).join(".fold/config.toml"),
        "[main]\nsupervised = true\n\n[roles.main]\nmodel = \"claude-sonnet-5-5\"\nadvisor = \"claude-fable-5-2\"\n",
    )
    .unwrap();
    harness.restart().await;
    let first = until_runs(&fake, MAIN, 1).await.remove(0);
    let idle = until_state(&harness, MAIN, WorkerState::Idle).await;
    assert_eq!(idle.model.as_deref(), Some("claude-haiku-5-5"));
    assert_eq!(first.flag("--model"), Some("claude-sonnet-5-5"));
    let settings: Value =
        serde_json::from_str(&std::fs::read_to_string(first.flag("--settings").unwrap()).unwrap())
            .unwrap();
    assert!(settings.get("advisorModel").is_none(), "{settings}");
    let (status, body) = http(
        &harness,
        Method::POST,
        "/workers/main/restart",
        Some(json!({})),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    let runs = until_runs(&fake, MAIN, 2).await;
    assert_eq!(runs[1].flag("--model"), Some("claude-sonnet-5-5"));
}

#[tokio::test]
async fn a_message_to_the_stopped_supervised_main_resumes_it_once() {
    let fake = FakeClaude::new("result");
    let mut harness = supervised(&fake).await;
    let session = worker(&harness, MAIN).await.session_id;
    let ask = ask_for_the_plan(&mut harness, &fake).await;
    stop_by_fold(&harness).await;

    let answer = reply(&harness, &ask, "OK").await;
    let runs = until_runs(&fake, MAIN, 2).await;
    assert_eq!(runs[1].flag("--resume"), Some(session.as_str()));
    assert!(
        runs[1].stdin[1].contains(&format!("- {answer} from human:{HUMAN}")),
        "{}",
        runs[1].stdin[1]
    );
    until_state(&harness, MAIN, WorkerState::Idle).await;
    assert_eq!(fake.runs_of(MAIN).len(), 2, "one start for the message");
}

async fn submit_goal(harness: &mut Harness, fake: &FakeClaude) {
    connect_main(harness, fake).await;
    harness.call(MAIN, "draft_goal", json!({
        "request_key":"draft", "expected_goal_version":0,
        "draft":{
            "outcome":"Keep edits offline", "rationale":"", "constraints":[], "exclusions":[],
            "criteria":[{"key":"edit","required":true,"proof":"flow","expect":"Keep edits after restart","target":"local"}],
            "milestones":[{"key":"save","outcome":"Save locally","criteria":["edit"],"needs":[]}]
        }
    })).await;
    harness
        .call(
            MAIN,
            "submit_goal",
            json!({"goal":"G-1","expected_goal_version":1,"request_key":"submit"}),
        )
        .await;
    harness.disconnect(MAIN).await;
}

async fn approve_goal(harness: &Harness) {
    let (status, body) = http(
        harness,
        Method::POST,
        "/goals/G-1/versions/1/decision",
        Some(json!({"action":"approve", "request_key":"accept"})),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{body}");
}

#[tokio::test]
async fn a_goal_decision_resumes_stopped_main_once_without_a_task() {
    let fake = FakeClaude::new("result");
    let mut harness = supervised(&fake).await;
    submit_goal(&mut harness, &fake).await;
    stop_by_fold(&harness).await;
    approve_goal(&harness).await;
    approve_goal(&harness).await;
    let run = until_told(&fake, UNREAD_TURN).await;
    assert!(run.has("--resume"));
    until_state(&harness, MAIN, WorkerState::Idle).await;
    assert_eq!(fake.runs_of(MAIN).len(), 2);
    assert!(harness.handle.tasks.list(true).await.unwrap().is_empty());
}

#[tokio::test]
async fn a_returned_plan_resumes_stopped_main_without_ready_work() {
    let fake = FakeClaude::new("result");
    let mut harness = supervised(&fake).await;
    connect_main(&mut harness, &fake).await;
    harness.call(MAIN, "create_task", json!({
        "title":"Search everything", "description":"Match all fields.",
        "candidate":{"name":"search","expected_version":0,"request_key":"preview","summary":"Search the board."}
    })).await;
    harness.disconnect(MAIN).await;
    stop_by_fold(&harness).await;
    let (status, body) = http(
        &harness,
        Method::POST,
        "/main/plans/search/versions/1/decision",
        Some(json!({"action":"request_changes","reason":"Search titles only"})),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    let run = until_told(&fake, UNREAD_TURN).await;
    assert!(run.has("--resume"));
    until_state(&harness, MAIN, WorkerState::Idle).await;
    assert_eq!(fake.runs_of(MAIN).len(), 2);
}

#[tokio::test]
async fn the_unread_goal_decision_waits_for_project_resume() {
    let fake = FakeClaude::new("result");
    let mut harness = supervised(&fake).await;
    submit_goal(&mut harness, &fake).await;
    stop_by_fold(&harness).await;
    let (status, body) = http(&harness, Method::POST, "/pause", None).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    approve_goal(&harness).await;
    assert_eq!(fake.runs_of(MAIN).len(), 1);
    let (status, body) = http(&harness, Method::POST, "/resume", None).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    let run = until_told(&fake, UNREAD_TURN).await;
    assert!(run.has("--resume"));
    assert_eq!(fake.runs_of(MAIN).len(), 2);
}

#[tokio::test]
async fn a_goal_decision_cannot_override_a_human_stop() {
    let fake = FakeClaude::new("result");
    let mut harness = supervised(&fake).await;
    submit_goal(&mut harness, &fake).await;
    stop(&harness).await;
    approve_goal(&harness).await;
    harness.restart().await;
    assert!(held(&harness).await);
    assert_eq!(worker(&harness, MAIN).await.state, WorkerState::Stopped);
    assert_eq!(fake.runs_of(MAIN).len(), 1);
}

#[tokio::test]
async fn a_humans_stop_holds_the_supervised_main_until_a_human_starts_it_again() {
    let fake = FakeClaude::new("result");
    let mut harness = supervised(&fake).await;
    let ask = ask_for_the_plan(&mut harness, &fake).await;
    stop(&harness).await;
    assert!(held(&harness).await);

    let answer = reply(&harness, &ask, "OK").await;
    let (status, created) = harness
        .create_request_form(&[("body", None, None, b"Search the board")], Some(HUMAN))
        .await;
    assert_eq!(status, StatusCode::CREATED, "{created}");
    harness.restart().await;
    assert_eq!(worker(&harness, MAIN).await.state, WorkerState::Stopped);
    assert!(held(&harness).await, "a daemon start keeps the hold");

    let (status, body) = http(
        &harness,
        Method::POST,
        "/workers/main/restart",
        Some(json!({})),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    let runs = until_runs(&fake, MAIN, 2).await;
    assert!(
        !runs[1].has("--resume"),
        "no reply, request or daemon start resumed the held main before the human's new session"
    );
    until_state(&harness, MAIN, WorkerState::Idle).await;
    assert!(!held(&harness).await, "the human's start clears the hold");

    stop_by_fold(&harness).await;
    assert!(!held(&harness).await);
    let run = until_told(&fake, &format!("- {answer} from human:{HUMAN}")).await;
    assert!(
        run.has("--resume"),
        "fold's own stop holds nothing: the reply the held main owed resumes it"
    );
}

#[tokio::test]
async fn a_paused_project_holds_the_supervised_main_until_its_resume() {
    let fake = FakeClaude::new("result");
    let mut harness = supervised(&fake).await;
    let ask = ask_for_the_plan(&mut harness, &fake).await;
    stop_by_fold(&harness).await;
    let (status, body) = http(&harness, Method::POST, "/pause", None).await;
    assert_eq!(status, StatusCode::OK, "{body}");

    let answer = reply(&harness, &ask, "OK").await;
    let (status, created) = harness
        .create_request_form(&[("body", None, None, b"Search the board")], Some(HUMAN))
        .await;
    assert_eq!(status, StatusCode::CREATED, "{created}");
    assert_eq!(
        fake.runs_of(MAIN).len(),
        1,
        "a paused project starts nobody"
    );

    let (status, body) = http(&harness, Method::POST, "/resume", None).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    // The resume serves both what waits, the reply and the request, in one resumed run: a start for the reply names it, one for the request counts it as unread.
    let run = until_told(&fake, "RQ-1").await;
    assert!(run.has("--resume"));
    assert!(
        !turns_with(&run, &answer).is_empty()
            || !turns_with(&run, "Unread messages to you: 1.").is_empty(),
        "{:?}",
        run.stdin
    );
    assert_eq!(fake.runs_of(MAIN).len(), 2);
}

#[tokio::test]
async fn the_plan_waits_for_a_human_reply_in_its_thread() {
    let fake = FakeClaude::new("result");
    let mut harness = supervised(&fake).await;
    let ask = ask_for_the_plan(&mut harness, &fake).await;
    let (status, needs) = http(&harness, Method::GET, "/needs-you", None).await;
    assert_eq!(status, StatusCode::OK);
    assert!(
        needs["items"]
            .as_array()
            .unwrap()
            .iter()
            .any(|item| item["kind"] == "question" && item["message"] == ask.as_str()),
        "{needs}"
    );
    let run = fake.runs_of(MAIN).pop().unwrap();
    assert_eq!(
        run.stdin.len(),
        2,
        "no turn before the reply: {:?}",
        run.stdin
    );
    assert_eq!(worker(&harness, MAIN).await.state, WorkerState::Idle);

    let answer = reply(&harness, &ask, "OK").await;
    let told = until_told(&fake, &answer).await;
    assert_eq!(
        told.pid, run.pid,
        "the idle main gets the reply as its next turn"
    );
    assert_eq!(fake.runs_of(MAIN).len(), 1);
}

#[tokio::test]
async fn terminal_consent_belongs_to_the_interactive_session_not_the_stopped_main_row() {
    let fake = FakeClaude::new("result");
    let mut h = supervised(&fake).await;
    connect_main(&mut h, &fake).await;
    supervise(&h, false);
    let single = json!({"title": "Index", "description": "Index the board."});
    let direct =
        json!({"tasks": [{"key":"filter", "title":"Filter", "description":"Filter cards."}]});
    h.call(MAIN, "create_task_plan", json!({
        "draft":"search", "tasks":[{"key":"query", "title":"Search", "description":"Search cards."}]
    })).await;
    let publish = json!({"draft":"search", "summary":"Add search", "approval":"Go ahead"});
    for (tool, args) in [
        ("create_task", &single),
        ("create_task_plan", &direct),
        ("publish_task_plan", &publish),
    ] {
        let refusal = h.refused(MAIN, tool, args.clone()).await;
        assert_eq!(refusal["code"], "plan_approval_required", "{refusal}");
    }
    h.disconnect(MAIN).await;
    stop(&h).await;
    h.connect_tagged(MAIN, &["main"]).await;

    let actor = h
        .handle
        .agents()
        .actor_of(&main_worker(&h).await)
        .await
        .unwrap();
    assert!(h.handle.tasks.supervised_main(&actor).await.unwrap());
    let mut stage_single = single.clone();
    stage_single["candidate"] = json!({
        "name":"index", "expected_version":0, "request_key":"index", "summary":"Index"
    });
    let refused = h.refused(MAIN, "create_task", stage_single).await;
    assert_eq!(refused["code"], "main_not_supervised", "{refused}");
    let indexed = h.call(MAIN, "create_task", single).await;
    assert_eq!(indexed["id"], "T-1");
    let filtered = h.call(MAIN, "create_task_plan", direct).await;
    assert_eq!(filtered["tasks"][0]["id"], "T-2");
    let searched = h.call(MAIN, "publish_task_plan", publish).await;
    assert_eq!(searched["tasks"][0]["id"], "T-3");
}

#[tokio::test]
async fn only_supervised_main_is_barred_from_approving_its_own_request_version() {
    let fake = FakeClaude::new("result");
    let mut h = supervised(&fake).await;
    connect_main(&mut h, &fake).await;
    h.lead_area("frontend").await;
    for (requester, drafter, expected) in [
        ("frontend", MAIN, "T-1"),
        (MAIN, "frontend", "T-2"),
        (MAIN, MAIN, "T-3"),
    ] {
        let request = h
            .call(requester, "create_request", json!({"body":"Add search"}))
            .await;
        let id = &request["id"];
        h.call(
            drafter,
            "claim_request",
            json!({"id":id, "kind":"feature", "title":"Search"}),
        )
        .await;
        h.call(
            drafter,
            "submit_request_draft",
            json!({
                "id":id, "cards":[{"key":"query", "title":"Search", "description":"Search cards."}]
            }),
        )
        .await;
        let approve = json!({"id":id, "expected_version":1});
        if requester == drafter {
            let refusal = h
                .refused(MAIN, "approve_request_draft", approve.clone())
                .await;
            assert_eq!(refusal["code"], "plan_approval_required", "{refusal}");
            h.disconnect(MAIN).await;
            supervise(&h, false);
            stop(&h).await;
            h.connect_tagged(MAIN, &["main"]).await;
        }
        let approved = h.call(requester, "approve_request_draft", approve).await;
        assert_eq!(approved["tasks"], json!([expected]));
    }
}

#[tokio::test]
async fn a_frozen_draft_is_still_hidden_from_another_areas_lead() {
    let fake = FakeClaude::new("result");
    let mut h = supervised(&fake).await;
    h.lead_area("frontend").await;
    connect_main(&mut h, &fake).await;
    h.call(MAIN, "create_task_plan", json!({
        "draft":"private", "tasks":[{"key":"query", "title":"Search", "description":"Search cards.", "labels":["main"]}]
    })).await;
    let staged = h.call(MAIN, "publish_task_plan", json!({
        "draft":"private",
        "candidate":{"name":"search", "expected_version":0, "request_key":"search", "summary":"Search"}
    })).await;
    assert_eq!(staged["state"], "awaiting_approval");
    let part = json!({
        "draft":"private", "tasks":[{"key":"filter", "title":"Filter", "description":"Filter cards.", "labels":Harness::work_labels()}]
    });
    let publish = json!({"draft":"private", "summary":"Filter", "approval":"Go ahead"});
    for (tool, args) in [("create_task_plan", part), ("publish_task_plan", publish)] {
        let refusal = h.refused("frontend", tool, args).await;
        assert_eq!(refusal["code"], "not_found", "{refusal}");
    }
}

#[tokio::test]
async fn the_interactive_and_the_supervised_main_refuse_each_other() {
    let fake = FakeClaude::new("result");
    let mut harness = supervised(&fake).await;

    let refused = handshake_of(&harness, MAIN, &["main"]).await;
    assert!(!refused.ok);
    let error = refused.error.unwrap();
    assert_eq!(error.code, "main_supervised", "{error:?}");
    let untagged = handshake_of(&harness, MAIN, &[]).await;
    assert_eq!(
        untagged.error.map(|error| error.code),
        Some("main_supervised".to_owned()),
        "a terminal session that names the running supervised main is a second main agent"
    );
    connect_main(&mut harness, &fake).await;
    harness.call(MAIN, "get_inbox", json!({})).await;
    harness.disconnect(MAIN).await;
    harness
        .call(
            "frontend",
            "create_label",
            json!({"name": "ui", "color": "sage"}),
        )
        .await;
    let (status, body) = http(
        &harness,
        Method::POST,
        "/areas",
        Some(json!({"name": "web", "label": "ui"})),
    )
    .await;
    assert!(status.is_success(), "{body}");
    let (status, body) = http(
        &harness,
        Method::POST,
        "/workers",
        Some(json!({"role": "area_lead", "area": "web"})),
    )
    .await;
    assert!(status.is_success(), "{body}");
    until_state(&harness, "web-lead", WorkerState::Idle).await;
    let lead = handshake_of(&harness, "web-lead", &["main"]).await;
    assert_eq!(
        lead.error.map(|error| error.code),
        Some("main_tag_denied".to_owned()),
        "a running lead is no main agent"
    );

    stop(&harness).await;
    harness.connect_tagged(MAIN, &["main"]).await;
    let (status, body) = http(
        &harness,
        Method::POST,
        "/workers/main/restart",
        Some(json!({})),
    )
    .await;
    assert_eq!(status, StatusCode::CONFLICT, "{body}");
    assert_eq!(body["error"]["code"], "main_interactive", "{body}");
    let (status, created) = harness
        .create_request_form(&[("body", None, None, b"Search the board")], Some(HUMAN))
        .await;
    assert_eq!(status, StatusCode::CREATED, "{created}");
    assert_eq!(
        fake.runs_of(MAIN).len(),
        1,
        "an interactive main keeps fold from starting one"
    );

    harness.disconnect(MAIN).await;
    let (status, body) = http(
        &harness,
        Method::POST,
        "/workers/main/restart",
        Some(json!({})),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    let first = fake.runs_of(MAIN)[0]
        .flag("--session-id")
        .unwrap()
        .to_owned();
    eventually(WAIT, async || {
        let runs = fake.runs_of(MAIN);
        match runs.last().and_then(|run| run.flag("--session-id")) {
            Some(session) if session != first => Ok(()),
            _ => Err(runs.len()),
        }
    })
    .await;
}

#[tokio::test]
async fn a_request_starts_the_supervised_main_and_never_while_the_setting_is_off() {
    let fake = FakeClaude::new("result");
    let harness = Harness::start_with_launcher(fake.launcher.clone()).await;
    let (status, created) = harness
        .create_request_form(&[("body", None, None, b"Search the board")], Some(HUMAN))
        .await;
    assert_eq!(status, StatusCode::CREATED, "{created}");
    let (status, workers) = http(&harness, Method::GET, "/workers", None).await;
    assert_eq!(status, StatusCode::OK);
    assert!(
        !workers["workers"]
            .as_array()
            .unwrap()
            .iter()
            .any(|row| row["role"] == "main"),
        "{workers}"
    );
    assert!(fake.runs_of(MAIN).is_empty());

    supervise(&harness, true);
    let (status, created) = harness
        .create_request_form(&[("body", None, None, b"Filter the board")], Some(HUMAN))
        .await;
    assert_eq!(status, StatusCode::CREATED, "{created}");
    let runs = until_runs(&fake, MAIN, 1).await;
    let turn = &runs[0].stdin[1];
    assert!(turn.contains("fold started you as main"), "{turn}");
    assert!(
        turn.contains("RQ-2 created by human:ana: Filter the board. Call claim_request."),
        "{turn}"
    );
    let (_, workers) = http(&harness, Method::GET, "/workers", None).await;
    let main = workers["workers"]
        .as_array()
        .unwrap()
        .iter()
        .find(|row| row["name"] == MAIN)
        .cloned()
        .unwrap();
    assert_eq!(main["role"], "main", "{main}");

    until_state(&harness, MAIN, WorkerState::Idle).await;
    stop(&harness).await;
    supervise(&harness, false);
    let (status, body) = http(
        &harness,
        Method::POST,
        "/workers/main/restart",
        Some(json!({})),
    )
    .await;
    assert_eq!(status, StatusCode::CONFLICT, "{body}");
    assert_eq!(body["error"]["code"], "main_not_supervised", "{body}");
    assert_eq!(fake.runs_of(MAIN).len(), 1);
}

#[tokio::test]
async fn a_closed_workspace_of_the_supervised_main_goes_once_its_turn_ends() {
    let fake = FakeClaude::new("result");
    let mut harness = supervised(&fake).await;
    connect_main(&mut harness, &fake).await;
    let opened = harness.call(MAIN, "open_main_workspace", json!({})).await;
    let ws = opened["workspace"].as_str().unwrap().to_owned();
    let dir = std::path::Path::new(harness.root()).join(opened["path"].as_str().unwrap());
    assert!(dir.is_dir());
    let row = worker(&harness, MAIN).await;
    assert!(
        harness
            .handle
            .store
            .write(async |tx| fold_store::agents::mark_worker_working(tx, row.id).await)
            .await
            .unwrap()
    );

    harness
        .call(
            MAIN,
            "abandon_workspace",
            json!({"ws": ws, "reason": "The plan changed."}),
        )
        .await;
    assert!(dir.is_dir(), "a working main keeps its closed workspace");
    let message = harness.send("frontend", &[MAIN], "Done with T-1.").await;
    until_told(&fake, &message).await;
    eventually(WAIT, async || if dir.exists() { Err(()) } else { Ok(()) }).await;
    assert_eq!(worker(&harness, MAIN).await.state, WorkerState::Idle);
}

/// A task of main, ready at once; returns its id.
async fn main_task(harness: &Harness, title: &str) -> String {
    let created = harness
        .call(
            "frontend",
            "create_task",
            json!({"title": title, "labels": ["main"]}),
        )
        .await;
    created["id"].as_str().unwrap().to_owned()
}

/// What the catch-up turn says of the ready task `task` of main.
fn ready_for_main(task: &str) -> String {
    format!("These tasks of main are ready for you: {task}.")
}

#[tokio::test]
async fn a_daemon_start_tells_the_stopped_main_its_messages_with_the_work_that_waits() {
    let fake = FakeClaude::new("result");
    let mut harness = supervised(&fake).await;
    supervise(&harness, false);
    harness.restart().await;
    assert_eq!(
        worker(&harness, MAIN).await.state,
        WorkerState::Stopped,
        "a daemon start with the setting off ends the running row"
    );
    let task = main_task(&harness, "Add the checks").await;
    let message = harness.send("frontend", &[MAIN], "Which checks?").await;

    // The setting turns on while the daemon is down, so only the start serves what waits.
    harness.stop().await;
    supervise(&harness, true);
    harness.start_again().await;
    harness.connect("frontend").await;
    let run = until_told(&fake, &message).await;
    assert!(run.has("--resume"));
    assert_eq!(fake.runs_of(MAIN).len(), 2);
    let first = &run.stdin[1];
    assert!(first.contains(&ready_for_main(&task)), "{first}");
    assert!(
        first.contains(&format!("- {message} from frontend")),
        "{first}"
    );
    until_state(&harness, MAIN, WorkerState::Idle).await;

    connect_main(&mut harness, &fake).await;
    harness
        .send_with(
            MAIN,
            json!({"to": ["frontend"], "reply_to": message, "body": "Lint and tests."}),
        )
        .await;
    let later = harness.send("frontend", &[MAIN], "Thanks.").await;
    let told = until_told(&fake, &later).await;
    assert_eq!(
        told.pid, run.pid,
        "a main told of other work stays after its answer"
    );
}

#[tokio::test]
async fn work_that_reaches_the_main_while_it_answers_starts_it_again_after_its_stop() {
    let fake = FakeClaude::new("result");
    let mut harness = supervised(&fake).await;
    stop_by_fold(&harness).await;
    let message = harness.send("frontend", &[MAIN], "Which checks?").await;
    let answering = until_told(&fake, &message).await;
    assert!(answering.has("--resume"));
    let task = main_task(&harness, "Add the checks").await;
    until_told(&fake, &format!("{task} is ready in area main")).await;
    until_state(&harness, MAIN, WorkerState::Idle).await;

    connect_main(&mut harness, &fake).await;
    harness
        .send_with(
            MAIN,
            json!({"to": ["frontend"], "reply_to": message, "body": "Lint and tests."}),
        )
        .await;
    harness.disconnect(MAIN).await;
    let again = until_told(&fake, &ready_for_main(&task)).await;
    assert_ne!(
        again.pid, answering.pid,
        "fold stopped the main once it answered, then started it for the task"
    );
    assert!(again.has("--resume"));
}

/// A message from `frontend` to the main agent marked `no_reply`, which waits in its digest.
async fn send_no_reply(harness: &Harness) -> String {
    harness
        .send_with(
            "frontend",
            json!({"to": [MAIN], "body": "Noted: the fixture moved.", "no_reply": true}),
        )
        .await
}

pub(crate) const UNREAD_TURN: &str = "Unread messages to you";

/// A stopped supervised main with only a `no_reply` row is not started again: neither for the message nor for a catch-up turn of unread messages. The task of main that comes next is the only start, and its turn names neither.
#[tokio::test]
async fn a_stopped_main_with_only_a_no_reply_message_is_not_started_again() {
    let fake = FakeClaude::new("result");
    let harness = supervised(&fake).await;
    let quiet = send_no_reply(&harness).await;
    stop_by_fold(&harness).await;
    let task = main_task(&harness, "Add the checks").await;
    until_told(&fake, &task).await;
    until_state(&harness, MAIN, WorkerState::Idle).await;
    let runs = fake.runs_of(MAIN);
    assert_eq!(runs.len(), 2, "the first start and the start for the task");
    for run in runs {
        assert!(turns_with(&run, UNREAD_TURN).is_empty(), "{:?}", run.stdin);
        assert!(turns_with(&run, &quiet).is_empty(), "{:?}", run.stdin);
    }
}

#[tokio::test]
async fn a_main_started_to_answer_stops_once_it_answered_with_a_no_reply_message_unread() {
    let fake = FakeClaude::new("result");
    let mut harness = supervised(&fake).await;
    stop_by_fold(&harness).await;
    let message = harness.send("frontend", &[MAIN], "Which checks?").await;
    until_told(&fake, &message).await;
    until_state(&harness, MAIN, WorkerState::Idle).await;
    let quiet = send_no_reply(&harness).await;

    connect_main(&mut harness, &fake).await;
    harness
        .send_with(
            MAIN,
            json!({"to": ["frontend"], "reply_to": message, "body": "Lint and tests."}),
        )
        .await;
    harness.disconnect(MAIN).await;
    until_state(&harness, MAIN, WorkerState::Stopped).await;
    let unread = fold_store::messages::unread_count(
        harness.handle.store.read(),
        main_worker(&harness).await.agent_id,
    )
    .await
    .unwrap();
    assert_eq!(unread, 1, "the digest row {quiet} stays unread");
}

#[tokio::test]
async fn the_end_of_the_interactive_main_session_starts_the_supervised_main() {
    let fake = FakeClaude::new("result");
    let mut harness = Harness::start_with_launcher(fake.launcher.clone()).await;
    harness.connect_tagged(MAIN, &["main"]).await;
    supervise(&harness, true);
    let (status, created) = harness
        .create_request_form(&[("body", None, None, b"Search the board")], Some(HUMAN))
        .await;
    assert_eq!(status, StatusCode::CREATED, "{created}");
    assert!(
        fake.runs_of(MAIN).is_empty(),
        "the interactive main keeps fold from starting one"
    );

    harness.disconnect(MAIN).await;
    let run = until_told(&fake, "RQ-1").await;
    assert_eq!(fake.runs_of(MAIN).len(), 1, "fold starts one main");
    let first = &run.stdin[1];
    assert!(first.contains("fold started you as main"), "{first}");
    // The supervisor can handle request.created only after the session ended, and then its wake starts the main with the request's notice before the catch-up at the end of the session runs.
    assert!(
        first.contains("These open requests wait for a drafter: RQ-1.")
            || first.contains("RQ-1 created by human:"),
        "{first}"
    );
}

#[tokio::test]
async fn the_supervised_main_hands_off_through_its_note_and_is_asked_again_without_one() {
    let fake = FakeClaude::new("result");
    let mut harness = supervised(&fake).await;
    let row = worker(&harness, MAIN).await;
    let first_session = row.session_id.clone();
    harness
        .handle
        .store
        .write(async |tx| {
            fold_store::agents::set_handoff_asked(tx, row.id, row.turns, row.started_at).await
        })
        .await
        .unwrap();
    let asked = row.turns;
    let run = fake.runs_of(MAIN).pop().unwrap();
    for n in 1..=3 {
        let message = harness
            .send("frontend", &[MAIN], &format!("Status {n}?"))
            .await;
        until_told(&fake, &message).await;
        eventually(WAIT, async || {
            let turns = worker(&harness, MAIN).await.turns;
            if turns >= asked + n {
                Ok(())
            } else {
                Err(turns)
            }
        })
        .await;
    }
    let reasked = until_told(&fake, "Call write_handoff now").await;
    assert_eq!(
        reasked.pid, run.pid,
        "the ask comes again in the same session"
    );
    assert_eq!(worker(&harness, MAIN).await.session_id, first_session);

    connect_main(&mut harness, &fake).await;
    harness
        .call(
            MAIN,
            "write_handoff",
            json!({"text": "Waiting for the OK to the plan in m-1."}),
        )
        .await;
    harness.disconnect(MAIN).await;
    let fresh = until_told(&fake, "Waiting for the OK to the plan in m-1.").await;
    assert!(!fresh.has("--resume"), "the note starts a fresh session");
    assert_ne!(worker(&harness, MAIN).await.session_id, first_session);
    let turn = fresh
        .stdin
        .iter()
        .find(|line| line.contains("Waiting for the OK to the plan in m-1."))
        .unwrap();
    for wanted in [
        r"The project, from fold records:\nOpen milestones: none.",
        r"Open tasks: none.",
    ] {
        assert!(
            turn.contains(wanted),
            "the main's summary names no open task, so its refresh keeps the list: {wanted} in {turn}"
        );
    }
}

/// The supervised main works in the project folder for the humans, so a file its own shell command writes there is no worker's change: the human's record takes it with no question.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn the_supervised_mains_own_shell_writes_never_wait_as_a_workers_change() {
    let fake = FakeClaude::new("bash_call").running_tool_scripts();
    let mut harness = Harness::start_with_launcher(fake.launcher.clone()).await;
    fold_daemon::services::projects::ensure_human(
        harness.project.registry(),
        harness.project.clock(),
        &fold_core::HumanName::parse(HUMAN).unwrap(),
    )
    .await
    .unwrap();
    let root = std::path::PathBuf::from(harness.root());
    fake.set_tool_script(&format!(
        "printf 'from main\\n' > '{}/notes.txt'\n",
        root.display()
    ));
    supervise(&harness, true);
    harness.restart().await;
    until_runs(&fake, MAIN, 1).await;
    until_state(&harness, MAIN, WorkerState::Idle).await;
    assert!(root.join("notes.txt").is_file());
    let (status, recorded) = harness
        .socket(Method::POST, &format!("{BASE}/record"), None)
        .await;
    assert_eq!(status, StatusCode::OK, "{recorded}");
    assert_eq!(recorded["outcome"], "recorded");
    assert_eq!(recorded["files"], json!(["notes.txt"]));
}

#[tokio::test]
async fn the_supervised_main_waits_for_a_working_login_and_runs_its_turn_again_in_its_session() {
    use crate::login_waits::login_turn;
    use crate::turn_waits::{
        advance, fake_with_turn, needs_you, read_fixture, set_turn, until_idle, until_turns,
    };
    use fold_core::turn_waits::{LOGIN_FIRST_WAIT, LOGIN_RERUN_TURN, WaitReason};
    let dir = tempfile::TempDir::new().unwrap();
    let (fake, turn) = fake_with_turn(&dir, &read_fixture("result"));
    let mut harness = supervised(&fake).await;
    let session = worker(&harness, MAIN).await.session_id;
    let ask = ask_for_the_plan(&mut harness, &fake).await;
    set_turn(&turn, &login_turn("Invalid API key · Please run /login"));
    reply(&harness, &ask, "OK").await;
    let waiting = until_idle(&harness, MAIN, |row| row.wait.is_some()).await;
    assert_eq!(waiting.wait.unwrap().reason, WaitReason::Login);
    assert_eq!(waiting.failed_turns, 0, "a refused login is no failed turn");
    let items = needs_you(&harness).await;
    let refused: Vec<&Value> = items
        .iter()
        .filter(|item| item["kind"] == "login_refused")
        .collect();
    assert_eq!(refused.len(), 1, "{items:?}");
    assert_eq!(refused[0]["agents"], json!([MAIN]));
    assert_eq!(refused[0]["account"], "default");

    set_turn(&turn, &read_fixture("result"));
    let before = fake.runs_of(MAIN).len();
    advance(&harness, LOGIN_FIRST_WAIT);
    let runs = until_turns(&fake, MAIN, LOGIN_RERUN_TURN, 1).await;
    assert_eq!(
        runs.len(),
        before,
        "the turn runs again in the main's own process"
    );
    let done = until_idle(&harness, MAIN, |row| row.wait.is_none()).await;
    assert_eq!(done.session_id, session);
}

#[tokio::test]
async fn a_supervised_main_at_a_spend_limit_takes_no_turn_for_a_reply_until_a_person_continues_it()
{
    use crate::turn_waits::{fake_with_turn, limit_turn, needs_you, read_fixture, set_turn};

    let dir = tempfile::TempDir::new().unwrap();
    let (fake, turn) = fake_with_turn(
        &dir,
        &limit_turn("You've hit your monthly spend limit · Run /usage-credits to raise it"),
    );
    let mut harness = supervised(&fake).await;
    let row = worker(&harness, MAIN).await;
    assert_eq!(row.stop, Some(fold_core::recovery::TurnStop::CostCap));
    let ask = ask_for_the_plan(&mut harness, &fake).await;
    stop_by_fold(&harness).await;
    set_turn(&turn, &read_fixture("result"));

    // The reply would resume the stopped main into a turn that stops again, so it waits and Needs you shows the stop.
    let answer = reply(&harness, &ask, "OK").await;
    eventually(WAIT, async || {
        let items = needs_you(&harness).await;
        if items
            .iter()
            .any(|item| item["kind"] == "cost_cap" && item["agents"] == json!([MAIN]))
        {
            Ok(())
        } else {
            Err(items)
        }
    })
    .await;
    assert_eq!(fake.runs_of(MAIN).len(), 1);

    let (status, body) = http(&harness, Method::POST, "/workers/main/continue", None).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    let runs = until_runs(&fake, MAIN, 2).await;
    assert_eq!(runs[1].flag("--resume"), Some(row.session_id.as_str()));
    assert!(
        runs[1]
            .stdin
            .iter()
            .any(|line| line.contains(&answer)
                && line.contains("asked fold to continue your session")),
        "{:?}",
        runs[1].stdin
    );
    until_state(&harness, MAIN, WorkerState::Idle).await;
    assert_eq!(fake.runs_of(MAIN).len(), 2, "one start for the continue");
}

#[tokio::test]
async fn a_daemon_start_runs_no_turn_for_the_idle_supervised_main_whose_turn_stopped() {
    use crate::turn_waits::{fake_with_turn, limit_turn, read_fixture, set_turn};

    let dir = tempfile::TempDir::new().unwrap();
    let (fake, turn) = fake_with_turn(
        &dir,
        &limit_turn("You've hit your monthly spend limit · Run /usage-credits to raise it"),
    );
    let mut harness = supervised(&fake).await;
    let row = worker(&harness, MAIN).await;
    assert_eq!(row.stop, Some(fold_core::recovery::TurnStop::CostCap));
    let ask = ask_for_the_plan(&mut harness, &fake).await;
    set_turn(&turn, &read_fixture("result"));
    // The reply waits for the stop, and the daemon start would run the main for it.
    let answer = reply(&harness, &ask, "OK").await;
    harness.restart().await;
    assert_eq!(worker(&harness, MAIN).await.state, WorkerState::Idle);

    let (status, body) = http(&harness, Method::POST, "/workers/main/continue", None).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    let runs = until_runs(&fake, MAIN, 2).await;
    assert_eq!(runs[1].flag("--resume"), Some(row.session_id.as_str()));
    let first = turns_with(&runs[1], "\"type\":\"user\"");
    assert!(
        first[0].contains("asked fold to continue your session") && first[0].contains(&answer),
        "{:?}",
        runs[1].stdin
    );
    until_state(&harness, MAIN, WorkerState::Idle).await;
    assert_eq!(fake.runs_of(MAIN).len(), 2, "no run for the daemon start");
}
