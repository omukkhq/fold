#![cfg(test)]

use axum::http::{Method, StatusCode};
use fold_core::events::types;
use fold_core::roles::PermissionBehavior;
use fold_core::{
    Actor, AgentActor, AgentName, Clock, HumanName, LiveEvent, MessageBody, PermissionQuestionId,
    Role, WorkerName, WorkerState, codes,
};
use fold_daemon::push::PushTargets;
use fold_daemon::services::agents::{
    AgentError, AgentService, PAUSE_TURN, StartWorker, Supervisor,
};
use fold_daemon::services::events::EventBus;
use fold_daemon::services::messages::{Feedback, MessageService};
use fold_store::agents::WorkerProcessRow;
use fold_store::testing::{TestProject, eventually};
use serde_json::{Value, json};

use crate::common::acceptance::{Harness, SLUG, WAIT};
use crate::common::awaiting_human;
use crate::workers_support::{FakeClaude, Run};

const MAIN: &str = "frontend";

fn name(text: &str) -> AgentName {
    AgentName::parse(text).unwrap()
}

async fn worker(harness: &Harness, agent: &str) -> WorkerProcessRow {
    harness
        .handle
        .agents()
        .get_worker(&name(agent))
        .await
        .unwrap()
}

async fn until_state(harness: &Harness, agent: &str, state: WorkerState) -> WorkerProcessRow {
    eventually(WAIT, async || {
        let row = worker(harness, agent).await;
        if row.state == state {
            Ok(row)
        } else {
            Err(row.state)
        }
    })
    .await
}

/// The main agent defines area `web` over label `ui` and starts its lead `web-lead`.
async fn start_lead(harness: &Harness) -> String {
    harness
        .call(MAIN, "create_label", json!({"name": "ui", "color": "sage"}))
        .await;
    harness
        .call(MAIN, "define_area", json!({"name": "web", "label": "ui"}))
        .await;
    let started = harness
        .call(
            MAIN,
            "start_worker",
            json!({"role": "area_lead", "area": "web"}),
        )
        .await;
    started["worker"]["name"].as_str().unwrap().to_owned()
}

/// The answers fold wrote on a run's stdin.
fn responses(run: &Run) -> Vec<Value> {
    run.stdin
        .iter()
        .filter_map(|line| serde_json::from_str::<Value>(line).ok())
        .filter(|line| line["type"] == "control_response")
        .map(|line| line["response"]["response"].clone())
        .collect()
}

/// The runs of `agent` once there are `count` of them and the newest has `answers` answers on its stdin.
async fn until_answered(fake: &FakeClaude, agent: &str, count: usize, answers: usize) -> Vec<Run> {
    eventually(WAIT, async || {
        let runs = fake.runs_of(agent);
        match runs.last() {
            Some(last) if runs.len() == count && responses(last).len() >= answers => Ok(runs),
            _ => Err(runs.len()),
        }
    })
    .await
}

async fn open_questions(harness: &Harness) -> Vec<Value> {
    let (status, list) = harness
        .socket(
            Method::GET,
            &format!("/api/v1/projects/{SLUG}/worker-questions"),
            None,
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{list}");
    list["items"].as_array().unwrap().clone()
}

async fn until_questions(harness: &Harness, count: usize) -> Vec<Value> {
    eventually(WAIT, async || {
        let items = open_questions(harness).await;
        if items.len() == count {
            Ok(items)
        } else {
            Err(items.len())
        }
    })
    .await
}

async fn needs_you(harness: &Harness) -> Vec<Value> {
    let (status, list) = harness
        .socket(
            Method::GET,
            &format!("/api/v1/projects/{SLUG}/needs-you"),
            None,
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{list}");
    list["items"].as_array().unwrap().clone()
}

async fn answer(harness: &Harness, question: &str, body: Value) -> (StatusCode, Value) {
    harness
        .socket(
            Method::POST,
            &format!("/api/v1/projects/{SLUG}/worker-questions/{question}/answer"),
            Some(&body),
        )
        .await
}

/// Sends the lead a message from the main agent, which reaches its stdin as a new turn, and returns the message id.
async fn nudge(harness: &Harness, lead: &str) -> String {
    let sent = harness
        .call(
            MAIN,
            "send_message",
            json!({"to": [lead], "body": "carry on"}),
        )
        .await;
    sent["id"].as_str().unwrap().to_owned()
}

async fn stored(harness: &Harness, kind: &str) -> Vec<Value> {
    harness
        .events()
        .await
        .into_iter()
        .filter(|event| event.kind == kind)
        .map(|event| event.data)
        .collect()
}

#[tokio::test]
async fn an_ask_rule_call_waits_for_one_question_and_the_humans_allow() {
    let fake = FakeClaude::new("permission_request");
    let harness = Harness::start_with_launcher(fake.launcher.clone()).await;
    harness.make_main(MAIN).await;
    let lead = start_lead(&harness).await;
    let questions = until_questions(&harness, 1).await;
    assert_eq!(questions[0]["id"], "pq-1");
    assert_eq!(questions[0]["worker"], lead);
    assert_eq!(questions[0]["tool"], "Bash");
    assert_eq!(questions[0]["input"]["command"], "echo fold-probe-allow");
    assert_eq!(questions[0]["answer"], Value::Null);
    let waiting = needs_you(&harness).await;
    assert_eq!(waiting.len(), 1, "{waiting:?}");
    assert_eq!(waiting[0]["kind"], "permission");
    assert_eq!(waiting[0]["screen"], "worker");
    assert_eq!(waiting[0]["question"], "pq-1");
    assert_eq!(waiting[0]["agent"], lead);
    assert_eq!(worker(&harness, &lead).await.state, WorkerState::Working);
    assert!(
        responses(&fake.runs_of(&lead)[0]).is_empty(),
        "the request waits for the human"
    );

    let agent_worker = WorkerName::main(&name(MAIN));
    let agent = Actor::Agent(AgentActor {
        agent: agent_worker.agent(),
        worker: agent_worker,
        tags: Vec::new(),
    });
    let by_agent = harness
        .handle
        .agents()
        .answer_worker_permission(
            &agent,
            PermissionQuestionId::from_number(1).unwrap(),
            PermissionBehavior::Allow,
            None,
        )
        .await
        .unwrap_err();
    assert!(matches!(by_agent, AgentError::Fold(error) if error.code() == codes::HUMAN_REQUIRED));

    let (status, answered) = answer(&harness, "pq-1", json!({"behavior": "allow"})).await;
    assert_eq!(status, StatusCode::OK, "{answered}");
    assert_eq!(answered["answer"]["behavior"], "allow");
    assert_eq!(answered["answer"]["answered_by"], "human:ana");
    let run = until_answered(&fake, &lead, 1, 1).await.remove(0);
    let allowed = responses(&run).remove(0);
    assert_eq!(allowed["behavior"], "allow");
    assert_eq!(allowed["updatedInput"]["command"], "echo fold-probe-allow");
    let idle = until_state(&harness, &lead, WorkerState::Idle).await;
    assert_eq!(idle.turns, 1, "the turn ended after the tool ran");

    let (status, again) = answer(&harness, "pq-1", json!({"behavior": "deny"})).await;
    assert_eq!(status, StatusCode::CONFLICT, "{again}");
    assert_eq!(again["error"]["code"], codes::PERMISSION_QUESTION_CLOSED);
    let (status, missing) = answer(&harness, "pq-9", json!({"behavior": "deny"})).await;
    assert_eq!(status, StatusCode::NOT_FOUND, "{missing}");
    assert!(open_questions(&harness).await.is_empty());
    assert!(needs_you(&harness).await.is_empty());
    let asked = stored(&harness, "worker.permission_asked").await;
    assert_eq!(
        asked,
        [json!({"question": "pq-1", "agent": lead, "tool": "Bash"})]
    );
    let answered = stored(&harness, "worker.permission_answered").await;
    assert_eq!(
        answered,
        [json!({"question": "pq-1", "agent": lead, "tool": "Bash", "behavior": "allow"})]
    );
    let events = serde_json::to_string(
        &harness
            .events()
            .await
            .into_iter()
            .map(|e| e.data)
            .collect::<Vec<_>>(),
    )
    .unwrap();
    assert!(
        !events.contains("fold-probe-allow"),
        "an event holds the tool input"
    );
}

#[tokio::test]
async fn an_answer_never_decides_a_later_call_of_a_live_worker() {
    let fake = FakeClaude::new("permission_request");
    let harness = Harness::start_with_launcher(fake.launcher.clone()).await;
    harness.make_main(MAIN).await;
    let lead = start_lead(&harness).await;
    until_questions(&harness, 1).await;
    let (status, answered) = answer(&harness, "pq-1", json!({"behavior": "allow"})).await;
    assert_eq!(status, StatusCode::OK, "{answered}");
    until_answered(&fake, &lead, 1, 1).await;
    until_state(&harness, &lead, WorkerState::Idle).await;
    nudge(&harness, &lead).await;
    let questions = until_questions(&harness, 1).await;
    assert_eq!(
        questions[0]["id"], "pq-2",
        "the same call asks the human again"
    );
    assert_eq!(responses(&fake.runs_of(&lead)[0]).len(), 1);
}

#[tokio::test]
async fn a_denied_call_reaches_the_worker_with_the_humans_note() {
    let fake = FakeClaude::new("permission_deny");
    let harness = Harness::start_with_launcher(fake.launcher.clone()).await;
    harness.make_main(MAIN).await;
    let lead = start_lead(&harness).await;
    until_questions(&harness, 1).await;
    let (status, answered) = answer(
        &harness,
        "pq-1",
        json!({"behavior": "deny", "message": "use the staging target"}),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{answered}");
    let run = until_answered(&fake, &lead, 1, 1).await.remove(0);
    assert_eq!(
        responses(&run)[0],
        json!({"behavior": "deny", "message": "use the staging target"})
    );
    until_state(&harness, &lead, WorkerState::Idle).await;
}

#[tokio::test]
async fn a_stop_closes_the_open_question() {
    let fake = FakeClaude::new("permission_request");
    let harness = Harness::start_with_launcher(fake.launcher.clone()).await;
    harness.make_main(MAIN).await;
    let lead = start_lead(&harness).await;
    until_questions(&harness, 1).await;
    harness
        .call(MAIN, "stop_worker", json!({"name": lead}))
        .await;
    assert!(open_questions(&harness).await.is_empty());
    let (status, closed) = answer(&harness, "pq-1", json!({"behavior": "allow"})).await;
    assert_eq!(status, StatusCode::CONFLICT, "{closed}");
}

#[tokio::test]
async fn a_restart_keeps_one_question_and_the_resumed_worker_gets_the_answer_first() {
    let fake = FakeClaude::new("permission_request");
    let mut harness = Harness::start_with_launcher(fake.launcher.clone()).await;
    harness.make_main(MAIN).await;
    let lead = start_lead(&harness).await;
    until_questions(&harness, 1).await;
    let session = worker(&harness, &lead).await.session_id;
    harness.stop().await;
    harness.start_again().await;
    let questions = open_questions(&harness).await;
    assert_eq!(questions.len(), 1);
    assert_eq!(questions[0]["id"], "pq-1");
    assert_eq!(
        fake.runs_of(&lead).len(),
        1,
        "a worker that waits for an answer is not resumed yet"
    );
    let waiting = worker(&harness, &lead).await;
    assert_eq!(waiting.state, WorkerState::Working);
    assert_eq!(waiting.pid, None);

    let (status, answered) = answer(&harness, "pq-1", json!({"behavior": "allow"})).await;
    assert_eq!(status, StatusCode::OK, "{answered}");
    let runs = until_answered(&fake, &lead, 2, 1).await;
    let resumed = &runs[1];
    assert_eq!(resumed.flag("--resume"), Some(session.as_str()));
    assert!(resumed.stdin[1].contains("\"type\":\"user\""));
    assert!(resumed.stdin[1].contains("The human allowed it. Run it again now."));
    assert!(resumed.stdin[1].contains("echo fold-probe-allow"));
    let again = responses(resumed).remove(0);
    assert_eq!(
        again["behavior"], "allow",
        "the repeated call takes the stored answer"
    );
    assert_eq!(again["updatedInput"]["command"], "echo fold-probe-allow");
    until_state(&harness, &lead, WorkerState::Idle).await;
    assert_eq!(stored(&harness, "worker.permission_asked").await.len(), 1);
    assert!(open_questions(&harness).await.is_empty());
    harness.connect(MAIN).await;
    nudge(&harness, &lead).await;
    let questions = until_questions(&harness, 1).await;
    assert_eq!(
        questions[0]["id"], "pq-2",
        "the stored answer took only the repeat of the lost request"
    );
}

#[tokio::test]
async fn an_answer_given_during_a_pause_reaches_the_worker_with_the_pause_note_at_the_resume() {
    let fake = FakeClaude::new("permission_request");
    let harness = Harness::start_with_launcher(fake.launcher.clone()).await;
    harness.make_main(MAIN).await;
    let lead = start_lead(&harness).await;
    until_questions(&harness, 1).await;
    let session = worker(&harness, &lead).await.session_id;
    let ana = Actor::human(HumanName::parse("ana").unwrap());
    harness.handle.agents().pause_project(&ana).await.unwrap();
    eventually(WAIT, async || {
        if harness.handle.workers.is_running(&name(&lead)) {
            Err(())
        } else {
            Ok(())
        }
    })
    .await;

    let (status, answered) = answer(&harness, "pq-1", json!({"behavior": "allow"})).await;
    assert_eq!(status, StatusCode::OK, "{answered}");
    assert_eq!(
        fake.runs_of(&lead).len(),
        1,
        "a paused worker hears nothing"
    );

    harness.handle.agents().resume_project(&ana).await.unwrap();
    let runs = until_answered(&fake, &lead, 2, 1).await;
    let resumed = &runs[1];
    assert_eq!(resumed.flag("--resume"), Some(session.as_str()));
    assert!(
        resumed.stdin[1].contains(PAUSE_TURN),
        "{}",
        resumed.stdin[1]
    );
    assert!(resumed.stdin[1].contains("The human allowed it. Run it again now."));
    let again = responses(resumed).remove(0);
    assert_eq!(
        again["behavior"], "allow",
        "the repeated call takes the stored answer"
    );
}

#[tokio::test]
async fn an_ask_user_question_becomes_a_question_with_choices_and_the_reply_answers_it() {
    let fake = FakeClaude::new("ask_question");
    let harness = Harness::start_with_launcher(fake.launcher.clone()).await;
    harness.make_main(MAIN).await;
    let ana = fold_core::HumanName::parse("ana").unwrap();
    let now = harness.project.now();
    harness
        .project
        .registry()
        .write(async |tx| fold_store::projects::ensure_human(tx, &ana, now).await)
        .await
        .unwrap();
    assert!(needs_you(&harness).await.is_empty());
    let lead = start_lead(&harness).await;
    let waiting = eventually(WAIT, async || {
        let items = needs_you(&harness).await;
        if items.len() == 1 {
            Ok(items)
        } else {
            Err(items.len())
        }
    })
    .await;
    assert_eq!(waiting[0]["kind"], "question");
    assert_eq!(waiting[0]["screen"], "messages");
    assert_eq!(waiting[0]["agent"], lead);
    assert_eq!(
        waiting[0]["choices"],
        json!([
            {"label": "Red", "description": "Use red for the fold probe."},
            {"label": "Blue", "description": "Use blue for the fold probe."},
        ])
    );
    assert_eq!(waiting[0]["header"], "Fold probe");
    let message = waiting[0]["message"].as_str().unwrap().to_owned();
    assert!(
        open_questions(&harness).await.is_empty(),
        "a question with choices is a message"
    );
    let (status, thread) = harness
        .socket(
            Method::GET,
            &format!("/api/v1/projects/{SLUG}/threads/{message}"),
            None,
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{thread}");
    assert!(thread["awaiting_human"].as_bool().unwrap());
    assert_eq!(thread["messages"][0]["sender"], lead);
    assert_eq!(
        thread["messages"][0]["body"],
        "Which colour should the fold probe use?"
    );
    assert_eq!(
        thread["messages"][0]["choices"],
        json!([
            {"label": "Red", "description": "Use red for the fold probe."},
            {"label": "Blue", "description": "Use blue for the fold probe."},
        ])
    );
    assert_eq!(thread["messages"][0]["header"], "Fold probe");
    assert!(stored(&harness, "worker.permission_asked").await.is_empty());

    let (status, reply) = harness
        .socket(
            Method::POST,
            &format!("/api/v1/projects/{SLUG}/feedback"),
            Some(&json!({"reply_to": message, "body": " blue "})),
        )
        .await;
    assert_eq!(status, StatusCode::CREATED, "{reply}");
    let run = until_answered(&fake, &lead, 1, 1).await.remove(0);
    let allowed = responses(&run).remove(0);
    assert_eq!(allowed["behavior"], "allow");
    assert_eq!(
        allowed["updatedInput"]["answers"],
        json!({"Which colour should the fold probe use?": "Blue"})
    );
    assert_eq!(
        allowed["updatedInput"]["questions"][0]["options"][1]["label"],
        "Blue"
    );
    assert!(needs_you(&harness).await.is_empty());
    let reply = reply["id"].as_str().unwrap().to_owned();
    let later = nudge(&harness, &lead).await;
    let run = eventually(WAIT, async || {
        let run = fake.runs_of(&lead).remove(0);
        let arrived = format!("message {later} arrived");
        if run.stdin.iter().any(|line| line.contains(&arrived)) {
            Ok(run)
        } else {
            Err(run.stdin.len())
        }
    })
    .await;
    let echoed = format!("message {reply} arrived");
    assert!(
        !run.stdin.iter().any(|line| line.contains(&echoed)),
        "the reply reaches the worker once, as the tool's answer"
    );
}

#[tokio::test]
async fn an_agent_asks_humans_a_question_with_choices() {
    let harness = Harness::start().await;
    let sent = harness
        .call(
            MAIN,
            "send_message",
            json!({
                "to": ["humans"],
                "body": "Ship the page today?",
                "choices": ["Yes", {"label": "No, tomorrow", "description": " After the review. "}],
            }),
        )
        .await;
    let id = sent["id"].as_str().unwrap().to_owned();
    let thread = harness
        .call(MAIN, "get_thread", json!({"thread": id}))
        .await;
    let options = json!([
        {"label": "Yes"},
        {"label": "No, tomorrow", "description": "After the review."},
    ]);
    assert_eq!(thread["messages"][0]["choices"], options);
    assert!(thread["messages"][0].get("header").is_none());
    let plain = harness
        .call(
            MAIN,
            "send_message",
            json!({"to": ["backend"], "body": "plain"}),
        )
        .await;
    let inbox = harness.call("backend", "get_inbox", json!({})).await;
    let item = inbox["messages"]
        .as_array()
        .unwrap()
        .iter()
        .find(|item| item["id"] == plain["id"])
        .unwrap();
    assert!(item.get("choices").is_none());
    let refused = harness
        .refused(
            MAIN,
            "send_message",
            json!({"to": ["humans"], "body": "Pick", "choices": ["only one"]}),
        )
        .await;
    assert_eq!(refused["code"], codes::INVALID_REQUEST);
    assert_eq!(refused["details"]["reason"], "choices");
    let refused = harness
        .refused(
            MAIN,
            "send_message",
            json!({
                "to": ["humans"],
                "body": "Pick",
                "choices": ["a", {"label": "b", "description": "one\ntwo"}],
            }),
        )
        .await;
    assert_eq!(refused["details"]["reason"], "choices");
    harness
        .call(
            MAIN,
            "send_message",
            json!({"to": ["humans"], "body": "The page is up."}),
        )
        .await;
    let waiting = needs_you(&harness).await;
    assert_eq!(waiting.len(), 1);
    assert_eq!(waiting[0]["message"], id);
    assert_eq!(waiting[0]["agent"], MAIN);
    assert_eq!(
        waiting[0]["choices"],
        json!([
            {"label": "Yes", "description": null},
            {"label": "No, tomorrow", "description": "After the review."},
        ])
    );
    assert_eq!(waiting[0]["header"], Value::Null);
}

#[tokio::test]
async fn a_question_without_a_human_to_ask_is_denied_so_the_turn_goes_on() {
    let fake = FakeClaude::new("ask_question");
    let harness = Harness::start_with_launcher(fake.launcher.clone()).await;
    harness.make_main(MAIN).await;
    let lead = start_lead(&harness).await;
    let run = until_answered(&fake, &lead, 1, 1).await.remove(0);
    let denied = responses(&run).remove(0);
    assert_eq!(denied["behavior"], "deny");
    assert!(
        denied["message"]
            .as_str()
            .unwrap()
            .contains("could not put this tool call to a human")
    );
    assert!(needs_you(&harness).await.is_empty());
}

#[tokio::test]
async fn a_restart_while_a_question_with_choices_waits_resumes_the_worker_with_the_reply() {
    let fake = FakeClaude::new("ask_question");
    let mut harness = Harness::start_with_launcher(fake.launcher.clone()).await;
    harness.make_main(MAIN).await;
    let ana = fold_core::HumanName::parse("ana").unwrap();
    let now = harness.project.now();
    harness
        .project
        .registry()
        .write(async |tx| fold_store::projects::ensure_human(tx, &ana, now).await)
        .await
        .unwrap();
    let lead = start_lead(&harness).await;
    let waiting = eventually(WAIT, async || {
        let items = needs_you(&harness).await;
        if items.len() == 1 {
            Ok(items)
        } else {
            Err(items.len())
        }
    })
    .await;
    let message = waiting[0]["message"].as_str().unwrap().to_owned();
    harness.stop().await;
    harness.start_again().await;
    assert_eq!(fake.runs_of(&lead).len(), 1);
    let (status, reply) = harness
        .socket(
            Method::POST,
            &format!("/api/v1/projects/{SLUG}/feedback"),
            Some(&json!({"reply_to": message, "body": "a darker red"})),
        )
        .await;
    assert_eq!(status, StatusCode::CREATED, "{reply}");
    let runs = until_answered(&fake, &lead, 2, 1).await;
    assert!(runs[1].stdin[1].contains(
        r#"The human answered: \"Which colour should the fold probe use?\": \"a darker red\""#
    ));
    let again = responses(&runs[1]).remove(0);
    assert_eq!(
        again["updatedInput"]["answers"],
        json!({"Which colour should the fold probe use?": "a darker red"}),
        "the repeated question takes the stored reply"
    );
}

/// A supervisor whose watcher falls behind its bus checks the stored state: the human's reply, whose event it never received, still answers the worker's waiting question.
#[tokio::test]
async fn a_supervisor_that_falls_behind_its_bus_still_answers_a_replied_question() {
    let fake = FakeClaude::new("ask_question");
    let project = TestProject::new().await;
    let clock: std::sync::Arc<dyn Clock> = std::sync::Arc::new(project.clock().clone());
    let ana = HumanName::parse("ana").unwrap();
    let now = project.now();
    project
        .registry()
        .write(async |tx| fold_store::projects::ensure_human(tx, &ana, now).await)
        .await
        .unwrap();
    let bus = EventBus::with_capacity(4);
    let push = PushTargets::new();
    let workers = Supervisor::new(
        project.store().clone(),
        bus.clone(),
        clock.clone(),
        project.paths().clone(),
        push.clone(),
        fake.launcher.clone(),
    );
    workers.set_registry(project.registry().clone());
    let service = AgentService::new(project.store().clone(), bus.clone(), clock.clone())
        .with_project_config(project.paths().clone())
        .with_push_targets(push)
        .with_workers(workers);
    let human = Actor::human(ana);
    let lead = service
        .start_worker(
            &human,
            StartWorker {
                role: Some(Role::ReviewLead),
                ..StartWorker::default()
            },
        )
        .await
        .unwrap()
        .worker
        .agent;
    // The reply goes out on a bus of its own, so its event never reaches the supervisor.
    let messages = MessageService::new(
        project.store().clone(),
        project.registry().clone(),
        EventBus::new(),
        clock,
    );
    let question = eventually(WAIT, async || {
        let waiting = awaiting_human(project.store()).await;
        waiting
            .first()
            .map(|message| message.id)
            .ok_or(waiting.len())
    })
    .await;
    messages
        .feedback(
            &human,
            Feedback {
                body: MessageBody::parse("blue".to_owned()).unwrap(),
                task: None,
                request: None,
                reply_to: Some(question),
                to: None,
            },
        )
        .await
        .unwrap();
    // More messages than the bus holds, sent while the watcher cannot run, so it falls behind.
    for _ in 0..8 {
        bus.publish_live(LiveEvent::new(types::WORKER_OUTPUT, None, json!({})).unwrap());
    }
    let run = until_answered(&fake, lead.as_str(), 1, 1).await.remove(0);
    let allowed = responses(&run).remove(0);
    assert_eq!(allowed["behavior"], "allow");
    assert_eq!(
        allowed["updatedInput"]["answers"],
        json!({"Which colour should the fold probe use?": "Blue"})
    );
}

#[tokio::test]
async fn an_ask_user_question_of_several_questions_is_one_set_that_one_reply_answers() {
    let fake = FakeClaude::new("ask_questions");
    let harness = Harness::start_with_launcher(fake.launcher.clone()).await;
    harness.make_main(MAIN).await;
    let ana = fold_core::HumanName::parse("ana").unwrap();
    let now = harness.project.now();
    harness
        .project
        .registry()
        .write(async |tx| fold_store::projects::ensure_human(tx, &ana, now).await)
        .await
        .unwrap();
    let lead = start_lead(&harness).await;
    let waiting = eventually(WAIT, async || {
        let items = needs_you(&harness).await;
        if items.len() == 1 {
            Ok(items)
        } else {
            Err(items.len())
        }
    })
    .await;
    assert_eq!(waiting[0]["kind"], "question");
    assert_eq!(
        waiting[0]["questions"], 2,
        "one set, not one item per question"
    );
    let message = waiting[0]["message"].as_str().unwrap().to_owned();
    let (status, thread) = harness
        .socket(
            Method::GET,
            &format!("/api/v1/projects/{SLUG}/threads/{message}"),
            None,
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{thread}");
    let set = &thread["messages"][0];
    assert_eq!(set["worker_question"], true);
    assert_eq!(set["choices"], json!([]));
    assert_eq!(
        set["questions"][1],
        json!({
            "text": "Which size should the fold probe use?",
            "header": "Probe size",
            "choices": [
                {"label": "Small", "description": "A small fold probe."},
                {"label": "Large", "description": "A large fold probe."},
            ],
        })
    );

    let (status, reply) = harness
        .socket(
            Method::POST,
            &format!("/api/v1/projects/{SLUG}/asks/{message}/answer"),
            Some(&json!({"answers": ["blue", "Large"]})),
        )
        .await;
    assert_eq!(status, StatusCode::CREATED, "{reply}");
    let run = until_answered(&fake, &lead, 1, 1).await.remove(0);
    let allowed = responses(&run).remove(0);
    assert_eq!(allowed["behavior"], "allow");
    assert_eq!(
        allowed["updatedInput"]["answers"],
        json!({
            "Which colour should the fold probe use?": "Blue",
            "Which size should the fold probe use?": "Large",
        })
    );
    assert!(needs_you(&harness).await.is_empty());
}

#[tokio::test]
async fn an_ask_user_question_of_more_than_four_questions_is_denied_with_the_reason() {
    let fake = FakeClaude::new("ask_five_questions");
    let harness = Harness::start_with_launcher(fake.launcher.clone()).await;
    harness.make_main(MAIN).await;
    let ana = fold_core::HumanName::parse("ana").unwrap();
    let now = harness.project.now();
    harness
        .project
        .registry()
        .write(async |tx| fold_store::projects::ensure_human(tx, &ana, now).await)
        .await
        .unwrap();
    let lead = start_lead(&harness).await;
    let run = until_answered(&fake, &lead, 1, 1).await.remove(0);
    let denied = responses(&run).remove(0);
    assert_eq!(denied["behavior"], "deny");
    assert!(
        denied["message"]
            .as_str()
            .unwrap()
            .contains("at most 4 questions in one set"),
        "{denied}"
    );
    assert!(needs_you(&harness).await.is_empty());
}

/// The fold messages in the main agent's inbox, which takes the message to the lead of an area lead.
async fn fold_notices(harness: &Harness) -> Vec<String> {
    let inbox = harness.call(MAIN, "get_inbox", json!({})).await;
    inbox["messages"]
        .as_array()
        .unwrap()
        .iter()
        .filter(|message| message["from"] == "fold")
        .map(|message| message["body"].as_str().unwrap().to_owned())
        .collect()
}

fn advance(harness: &Harness, by: std::time::Duration) {
    harness.project.clock().advance(by).unwrap();
}

const SECOND: std::time::Duration = std::time::Duration::from_secs(1);

#[tokio::test]
async fn a_question_nobody_answers_is_denied_after_its_wait_and_the_lead_hears_of_it() {
    let fake = FakeClaude::new("permission_request");
    let harness = Harness::start_with_launcher(fake.launcher.clone()).await;
    harness.make_main(MAIN).await;
    let lead = start_lead(&harness).await;
    until_questions(&harness, 1).await;
    let waiting = needs_you(&harness).await;
    assert_eq!(waiting[0]["kind"], "permission");
    assert_eq!(waiting[0]["title"], "echo fold-probe-allow");
    let listed = harness.call(MAIN, "get_needs_you", json!({})).await;
    assert_eq!(
        listed["items"][0]["line"], "asks to use Bash: echo fold-probe-allow",
        "{listed}"
    );

    advance(
        &harness,
        2 * 60 * SECOND - std::time::Duration::from_millis(1),
    );
    assert_eq!(
        harness
            .handle
            .workers
            .deny_waited_questions()
            .await
            .unwrap(),
        0,
        "the wait is not over before 2 minutes"
    );
    assert_eq!(open_questions(&harness).await.len(), 1);
    advance(&harness, std::time::Duration::from_millis(1));
    assert_eq!(
        harness
            .handle
            .workers
            .deny_waited_questions()
            .await
            .unwrap(),
        1
    );
    let run = until_answered(&fake, &lead, 1, 1).await.remove(0);
    let denied = responses(&run).remove(0);
    assert_eq!(denied["behavior"], "deny");
    let reason = denied["message"].as_str().unwrap();
    assert!(reason.contains("within 2 min"), "{reason}");
    assert!(reason.contains("Read or Grep"), "{reason}");
    assert!(open_questions(&harness).await.is_empty());
    assert!(needs_you(&harness).await.is_empty());
    let answered: Vec<_> = harness
        .events()
        .await
        .into_iter()
        .filter(|event| event.kind == "worker.permission_answered")
        .collect();
    assert_eq!(answered.len(), 1);
    assert_eq!(answered[0].actor, "fold");
    assert_eq!(
        answered[0].data,
        json!({"question": "pq-1", "agent": lead, "tool": "Bash", "behavior": "deny", "timed_out": true})
    );
    let notices = fold_notices(&harness).await;
    assert_eq!(notices.len(), 1, "{notices:?}");
    assert_eq!(
        notices[0],
        format!(
            "@{lead} asked to use Bash (pq-1): `echo fold-probe-allow`. Nobody answered within 2 min, so fold denied it and told the worker to use one plain command, Read or Grep instead. Check that the worker can go on without it."
        )
    );

    advance(&harness, 10 * 60 * SECOND);
    assert_eq!(
        harness
            .handle
            .workers
            .deny_waited_questions()
            .await
            .unwrap(),
        0,
        "a question is denied once"
    );
    let (status, late) = answer(&harness, "pq-1", json!({"behavior": "allow"})).await;
    assert_eq!(status, StatusCode::CONFLICT, "{late}");
    assert_eq!(late["error"]["code"], codes::PERMISSION_QUESTION_CLOSED);
    let question = fold_store::agents::find_question(
        harness.handle.store.read(),
        PermissionQuestionId::from_number(1).unwrap(),
    )
    .await
    .unwrap()
    .unwrap();
    let stored = question.answer.unwrap();
    assert_eq!(stored.answered_by, "fold");
    assert_eq!(stored.message.as_deref(), Some(reason));
}

#[tokio::test]
async fn a_persons_answer_before_the_wait_runs_out_wins() {
    let fake = FakeClaude::new("permission_request");
    let harness = Harness::start_with_launcher(fake.launcher.clone()).await;
    harness.make_main(MAIN).await;
    let lead = start_lead(&harness).await;
    until_questions(&harness, 1).await;
    advance(&harness, 60 * SECOND);
    let (status, answered) = answer(&harness, "pq-1", json!({"behavior": "allow"})).await;
    assert_eq!(status, StatusCode::OK, "{answered}");
    advance(&harness, 10 * 60 * SECOND);
    assert_eq!(
        harness
            .handle
            .workers
            .deny_waited_questions()
            .await
            .unwrap(),
        0
    );
    let run = until_answered(&fake, &lead, 1, 1).await.remove(0);
    let replies = responses(&run);
    assert_eq!(replies.len(), 1);
    assert_eq!(replies[0]["behavior"], "allow");
    assert!(fold_notices(&harness).await.is_empty());
    assert_eq!(
        stored(&harness, "worker.permission_answered").await,
        [json!({"question": "pq-1", "agent": lead, "tool": "Bash", "behavior": "allow"})]
    );
}

#[tokio::test]
async fn a_question_asked_before_a_pause_gets_its_whole_wait_after_the_resume() {
    let fake = FakeClaude::new("permission_request");
    let harness = Harness::start_with_launcher(fake.launcher.clone()).await;
    harness.make_main(MAIN).await;
    let lead = start_lead(&harness).await;
    until_questions(&harness, 1).await;
    advance(&harness, 60 * SECOND);
    let ana = Actor::human(HumanName::parse("ana").unwrap());
    harness.handle.agents().pause_project(&ana).await.unwrap();
    eventually(WAIT, async || {
        if harness.handle.workers.is_running(&name(&lead)) {
            Err(())
        } else {
            Ok(())
        }
    })
    .await;
    advance(&harness, 30 * 60 * SECOND);
    assert_eq!(
        harness
            .handle
            .workers
            .deny_waited_questions()
            .await
            .unwrap(),
        0,
        "nothing is denied while the project is paused"
    );
    harness.handle.agents().resume_project(&ana).await.unwrap();
    assert_eq!(
        harness
            .handle
            .workers
            .deny_waited_questions()
            .await
            .unwrap(),
        0,
        "the first tick after the resume denies nothing"
    );
    advance(&harness, 2 * 60 * SECOND - SECOND);
    assert_eq!(
        harness
            .handle
            .workers
            .deny_waited_questions()
            .await
            .unwrap(),
        0
    );
    assert_eq!(open_questions(&harness).await.len(), 1);
    advance(&harness, SECOND);
    assert_eq!(
        harness
            .handle
            .workers
            .deny_waited_questions()
            .await
            .unwrap(),
        1,
        "the wait counts from the resume"
    );
    assert!(open_questions(&harness).await.is_empty());
    assert_eq!(fold_notices(&harness).await.len(), 1);
}

#[tokio::test]
async fn a_worker_whose_process_ended_hears_that_fold_denied_its_waited_question() {
    let fake = FakeClaude::new("permission_request");
    let mut harness = Harness::start_with_launcher(fake.launcher.clone()).await;
    harness.make_main(MAIN).await;
    let lead = start_lead(&harness).await;
    until_questions(&harness, 1).await;
    harness.stop().await;
    harness.start_again().await;
    advance(&harness, 2 * 60 * SECOND);
    assert_eq!(
        harness
            .handle
            .workers
            .deny_waited_questions()
            .await
            .unwrap(),
        1
    );
    let runs = until_answered(&fake, &lead, 2, 1).await;
    let resumed = &runs[1];
    assert!(
        resumed.stdin[1].contains("Nobody answered within 2 min, so fold denied it."),
        "{}",
        resumed.stdin[1]
    );
    assert!(!resumed.stdin[1].contains("The human"));
    let again = responses(resumed).remove(0);
    assert_eq!(
        again["behavior"], "deny",
        "the repeated call takes fold's deny"
    );
}
