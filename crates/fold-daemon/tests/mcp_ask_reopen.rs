#![cfg(test)]

use axum::http::{Method, StatusCode};
use fold_core::{Actor, AgentActor, MessageId, WorkerName};
use serde_json::{Value, json};

use fold_store::testing::eventually;

use crate::common::acceptance::{HUMAN, Harness, WAIT};
use crate::workers_support::FakeClaude;

const MAIN: &str = "frontend";
const ASKER: &str = "backend";

/// An ask of [`ASKER`] to the humans, marked with `asks_human`; returns its id.
async fn marked_ask(h: &Harness, text: &str) -> String {
    h.send_with(
        ASKER,
        json!({"to": ["humans"], "body": text, "asks_human": true}),
    )
    .await
}

/// A question set of [`ASKER`] to the humans with two questions; returns its id.
async fn set_ask(h: &Harness) -> String {
    h.send_with(
        ASKER,
        json!({
            "to": ["humans"],
            "body": "I wait for the server.",
            "questions": [
                {"text": "Is the server connected again?", "choices": ["Yes", "Not yet"]},
                {"text": "Which keys?", "choices": ["Production keys", "Mock the calls"]},
            ],
        }),
    )
    .await
}

/// Each closure of `ask` as `(round, closed_by, relayed_by, user_words)`, oldest first.
async fn closures(h: &Harness, ask: &str) -> Vec<(i64, String, Option<String>, Option<String>)> {
    sqlx::query_as(
        "SELECT c.round, c.closed_by, c.relayed_by, c.user_words FROM message_ask_closures c \
         JOIN messages m ON m.id = c.message_id WHERE m.number = ? ORDER BY c.id",
    )
    .bind(number(ask))
    .fetch_all(h.handle.store.read())
    .await
    .unwrap()
}

/// Each answer to `ask` as `(round, answer, relayed_by, user_words)`, in round and question order.
async fn answers(h: &Harness, ask: &str) -> Vec<(i64, String, Option<String>, Option<String>)> {
    sqlx::query_as(
        "SELECT a.round, a.answer, a.relayed_by, a.user_words FROM message_answers a \
         JOIN messages m ON m.id = a.ask_id WHERE m.number = ? ORDER BY a.round, a.question",
    )
    .bind(number(ask))
    .fetch_all(h.handle.store.read())
    .await
    .unwrap()
}

fn number(id: &str) -> i64 {
    id.trim_start_matches("m-").parse().unwrap()
}

async fn open_asks(h: &Harness) -> Vec<String> {
    h.call(MAIN, "list_open_asks", json!({})).await["asks"]
        .as_array()
        .unwrap()
        .iter()
        .map(|ask| ask["id"].as_str().unwrap().to_owned())
        .collect()
}

/// The stored `message.ask_reopened` events as `(actor, data)`.
async fn reopened_events(h: &Harness) -> Vec<(String, Value)> {
    h.events()
        .await
        .into_iter()
        .filter(|event| event.kind == "message.ask_reopened")
        .map(|event| (event.actor, event.data))
        .collect()
}

async fn answers_of(h: &Harness, ask: &str) -> Option<(Vec<String>, String)> {
    let id: MessageId = ask.parse().unwrap();
    fold_store::messages::answers_of(h.handle.store.read(), id)
        .await
        .unwrap()
        .map(|(answers, by)| (answers, by.as_str().to_owned()))
}

#[tokio::test]
async fn the_main_agent_closes_or_answers_another_agents_ask_only_with_the_users_words() {
    let h = Harness::start_without_leads().await;
    h.make_main(MAIN).await;
    let marked = marked_ask(&h, "Is the token renewed?").await;
    let set = set_ask(&h).await;

    for arguments in [
        json!({"message": marked}),
        json!({"message": marked, "user_words": " \u{200B} "}),
        json!({"message": set, "answers": ["Yes", "Mock the calls"]}),
    ] {
        let refused = h.refused(MAIN, "mark_answered", arguments).await;
        assert_eq!(refused["code"], "user_words_required", "{refused}");
    }
    let too_long = h
        .refused(
            MAIN,
            "mark_answered",
            json!({"message": marked, "user_words": "a".repeat(2001)}),
        )
        .await;
    assert_eq!(too_long["code"], "invalid_request");
    assert!(closures(&h, &marked).await.is_empty());
    assert!(answers(&h, &set).await.is_empty());
    assert_eq!(open_asks(&h).await, [marked.clone(), set.clone()]);

    let closed = h
        .call(
            MAIN,
            "mark_answered",
            json!({"message": marked, "user_words": " yes, I renewed it "}),
        )
        .await;
    assert_eq!(closed, json!({"answered": marked}));
    assert_eq!(
        closures(&h, &marked).await,
        [(
            0,
            MAIN.to_owned(),
            Some(MAIN.to_owned()),
            Some("yes, I renewed it".to_owned())
        )]
    );

    let answered = h
        .call(
            MAIN,
            "mark_answered",
            json!({"message": set, "answers": ["yes", "Mock the calls"], "user_words": "it runs; mock them"}),
        )
        .await;
    assert_eq!(answered["answered"], set);
    let relayed = |answer: &str| {
        (
            0,
            answer.to_owned(),
            Some(MAIN.to_owned()),
            Some("it runs; mock them".to_owned()),
        )
    };
    assert_eq!(
        answers(&h, &set).await,
        [relayed("Yes"), relayed("Mock the calls")]
    );
    assert!(open_asks(&h).await.is_empty());
}

#[tokio::test]
async fn the_asker_closes_its_own_ask_without_words_and_relays_nothing() {
    let h = Harness::start_without_leads().await;
    h.make_main(MAIN).await;
    let first = marked_ask(&h, "Port 8080 or 3000?").await;
    let second = marked_ask(&h, "Is 200 lines too long?").await;
    h.call(ASKER, "mark_answered", json!({"message": first}))
        .await;
    h.call(
        ASKER,
        "mark_answered",
        json!({"message": second, "user_words": "the user said no"}),
    )
    .await;
    for ask in [&first, &second] {
        assert_eq!(closures(&h, ask).await, [(0, ASKER.to_owned(), None, None)]);
    }
    let other = marked_ask(&h, "Which colour?").await;
    let denied = h
        .refused(
            "review",
            "mark_answered",
            json!({"message": other, "user_words": "red"}),
        )
        .await;
    assert_eq!(denied["code"], "ask_close_denied");
}

#[tokio::test]
async fn the_asker_reopens_its_answered_ask_and_no_other_agent_does() {
    let h = Harness::start_without_leads().await;
    h.make_main(MAIN).await;
    let ask = marked_ask(&h, "Is the token renewed?").await;

    let still = h
        .refused(ASKER, "reopen_ask", json!({"message": ask}))
        .await;
    assert_eq!(still["code"], "ask_still_open");
    assert_eq!(still["details"]["message"], ask);
    assert!(still["hint"].is_string());

    h.call(
        MAIN,
        "mark_answered",
        json!({"message": ask, "user_words": "yes, renewed"}),
    )
    .await;
    for agent in [MAIN, "review"] {
        let denied = h
            .refused(agent, "reopen_ask", json!({"message": ask}))
            .await;
        assert_eq!(denied["code"], "ask_reopen_denied", "{agent}");
        assert!(denied["hint"].is_string());
    }
    assert!(reopened_events(&h).await.is_empty());

    let before = h.fold_messages(ASKER).await.len();
    let reopened = h.call(ASKER, "reopen_ask", json!({"message": ask})).await;
    assert_eq!(reopened, json!({"reopened": ask}));
    assert_eq!(open_asks(&h).await, std::slice::from_ref(&ask));
    assert_eq!(
        reopened_events(&h).await,
        [(ASKER.to_owned(), json!({"message": ask, "thread": ask}))]
    );
    assert_eq!(
        h.fold_messages(ASKER).await.len(),
        before,
        "the asker needs no notice of its own reopen"
    );
    let again = h
        .refused(ASKER, "reopen_ask", json!({"message": ask}))
        .await;
    assert_eq!(again["code"], "ask_still_open");

    h.call(
        MAIN,
        "mark_answered",
        json!({"message": ask, "user_words": "no, it failed again"}),
    )
    .await;
    let rounds: Vec<(i64, Option<String>)> = closures(&h, &ask)
        .await
        .into_iter()
        .map(|(round, _, _, words)| (round, words))
        .collect();
    assert_eq!(
        rounds,
        [
            (0, Some("yes, renewed".to_owned())),
            (1, Some("no, it failed again".to_owned()))
        ]
    );

    let report = h.send(ASKER, &["humans"], "The build passes.").await;
    let not_an_ask = h
        .refused(ASKER, "reopen_ask", json!({"message": report}))
        .await;
    assert_eq!(not_an_ask["code"], "invalid_request");
    assert_eq!(not_an_ask["details"]["reason"], "not_an_ask");
    let missing = h
        .refused(ASKER, "reopen_ask", json!({"message": "m-999"}))
        .await;
    assert_eq!(missing["code"], "message_not_found");
    let malformed = h
        .refused(ASKER, "reopen_ask", json!({"message": "T-1"}))
        .await;
    assert_eq!(malformed["code"], "invalid_id");
}

#[tokio::test]
async fn a_reopen_sets_aside_the_main_agents_picks_and_the_next_answer_is_the_only_round() {
    let h = Harness::start_without_leads().await;
    h.make_main(MAIN).await;
    let set = set_ask(&h).await;
    h.call(
        MAIN,
        "mark_answered",
        json!({"message": set, "answers": ["Yes", "Production keys"], "user_words": "yes, use production"}),
    )
    .await;
    assert_eq!(
        answers_of(&h, &set).await,
        Some((
            vec!["Yes".to_owned(), "Production keys".to_owned()],
            MAIN.to_owned()
        ))
    );

    h.call(ASKER, "reopen_ask", json!({"message": set})).await;
    assert_eq!(answers_of(&h, &set).await, None);
    assert_eq!(open_asks(&h).await, std::slice::from_ref(&set));

    let (status, reply) = h
        .http(
            Method::POST,
            &format!("/api/v1/projects/demo/asks/{set}/answer"),
            Some(&json!({"answers": ["Not yet", "Mock the calls"]})),
            HUMAN,
        )
        .await;
    assert_eq!(status, StatusCode::CREATED, "{reply}");
    assert_eq!(
        answers_of(&h, &set).await,
        Some((
            vec!["Not yet".to_owned(), "Mock the calls".to_owned()],
            format!("human:{HUMAN}")
        ))
    );
    let rounds: Vec<(i64, Option<String>)> = answers(&h, &set)
        .await
        .into_iter()
        .map(|(round, _, relayed_by, _)| (round, relayed_by))
        .collect();
    assert_eq!(
        rounds,
        [
            (0, Some(MAIN.to_owned())),
            (0, Some(MAIN.to_owned())),
            (1, None),
            (1, None)
        ],
        "the earlier round stays stored and the human's answers relay nothing"
    );
    assert!(open_asks(&h).await.is_empty());
}

#[tokio::test]
async fn a_human_reopens_an_ask_over_http_and_fold_tells_the_asker() {
    let h = Harness::start_without_leads().await;
    h.make_main(MAIN).await;
    let ask = marked_ask(&h, "Recharts or plain SVG?").await;
    let reopen = format!("/api/v1/projects/demo/asks/{ask}/reopen");

    let (status, still) = h.http(Method::POST, &reopen, None, HUMAN).await;
    assert_eq!(status, StatusCode::CONFLICT, "{still}");
    assert_eq!(still["error"]["code"], "ask_still_open");

    let (status, reply) = h
        .http(
            Method::POST,
            "/api/v1/projects/demo/feedback",
            Some(&json!({"reply_to": ask, "body": "Plain SVG."})),
            HUMAN,
        )
        .await;
    assert_eq!(status, StatusCode::CREATED, "{reply}");
    assert!(open_asks(&h).await.is_empty());

    let (status, reopened) = h.http(Method::POST, &reopen, None, HUMAN).await;
    assert_eq!(status, StatusCode::OK, "{reopened}");
    assert_eq!(reopened, json!({"reopened": ask}));
    assert_eq!(
        open_asks(&h).await,
        std::slice::from_ref(&ask),
        "the human's earlier reply answers the ask no more"
    );
    assert_eq!(
        reopened_events(&h).await,
        [(
            format!("human:{HUMAN}"),
            json!({"message": ask, "thread": ask})
        )]
    );
    let notices = h.fold_messages(ASKER).await;
    let notice = notices.last().unwrap();
    assert!(
        notice.starts_with(&format!("human:{HUMAN} reopened your ask {ask}")),
        "{notice}"
    );

    let (status, again) = h.http(Method::POST, &reopen, None, HUMAN).await;
    assert_eq!(status, StatusCode::CONFLICT, "{again}");
    assert_eq!(again["error"]["code"], "ask_still_open");
    let report = h.send(ASKER, &["humans"], "The build passes.").await;
    let (status, not_an_ask) = h
        .http(
            Method::POST,
            &format!("/api/v1/projects/demo/asks/{report}/reopen"),
            None,
            HUMAN,
        )
        .await;
    assert_eq!(status, StatusCode::BAD_REQUEST, "{not_an_ask}");
    assert_eq!(not_an_ask["error"]["details"]["reason"], "not_an_ask");
    let (status, missing) = h
        .http(
            Method::POST,
            "/api/v1/projects/demo/asks/m-999/reopen",
            None,
            HUMAN,
        )
        .await;
    assert_eq!(status, StatusCode::NOT_FOUND, "{missing}");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_workers_answered_ask_user_question_never_reopens() {
    let fake = FakeClaude::new("ask_question");
    let mut h = Harness::start_with_launcher(fake.launcher.clone()).await;
    fold_daemon::services::projects::ensure_human(
        h.project.registry(),
        h.project.clock(),
        &fold_core::HumanName::parse(HUMAN).unwrap(),
    )
    .await
    .unwrap();
    h.make_main(MAIN).await;
    h.call(MAIN, "create_label", json!({"name": "ui", "color": "sage"}))
        .await;
    h.call(MAIN, "define_area", json!({"name": "web", "label": "ui"}))
        .await;
    let started = h
        .call(
            MAIN,
            "start_worker",
            json!({"role": "area_lead", "area": "web"}),
        )
        .await;
    let lead = started["worker"]["name"].as_str().unwrap().to_owned();
    let question = eventually(WAIT, async || {
        let asks = h.call(MAIN, "list_open_asks", json!({})).await;
        match asks["asks"].as_array().unwrap().as_slice() {
            [ask] if ask["reply_only"] == true => Ok(ask["id"].as_str().unwrap().to_owned()),
            other => Err(other.to_vec()),
        }
    })
    .await;
    let (status, reply) = h
        .http(
            Method::POST,
            "/api/v1/projects/demo/feedback",
            Some(&json!({"reply_to": question, "body": "Red"})),
            HUMAN,
        )
        .await;
    assert_eq!(status, StatusCode::CREATED, "{reply}");

    h.connect(&lead).await;
    let refused = h
        .refused(&lead, "reopen_ask", json!({"message": question}))
        .await;
    assert_eq!(refused["code"], "invalid_request", "{refused}");
    assert_eq!(refused["details"]["reason"], "reply_only");
    let denied = h
        .refused(ASKER, "reopen_ask", json!({"message": question}))
        .await;
    assert_eq!(denied["code"], "ask_reopen_denied");
    assert!(reopened_events(&h).await.is_empty());
}

/// The `ask` of message `id` in its thread, as the thread route reads it for [`HUMAN`].
async fn thread_ask(h: &Harness, id: &str) -> Value {
    let (status, thread) = h
        .http(
            Method::GET,
            &format!("/api/v1/projects/demo/threads/{id}"),
            None,
            HUMAN,
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{thread}");
    thread["messages"]
        .as_array()
        .unwrap()
        .iter()
        .find(|message| message["id"] == id)
        .unwrap()["ask"]
        .clone()
}

fn ask_status(state: &str, can_reopen: bool, relay: Option<&str>) -> Value {
    json!({
        "state": state,
        "can_reopen": can_reopen,
        "relayed_by": relay.map(|_| MAIN),
        "user_words": relay,
    })
}

#[tokio::test]
async fn the_thread_routes_show_each_asks_state_its_reopen_right_and_the_users_relayed_words() {
    let h = Harness::start_without_leads().await;
    h.make_main(MAIN).await;

    let asked = marked_ask(&h, "Recharts or plain SVG?").await;
    assert_eq!(
        thread_ask(&h, &asked).await,
        ask_status("open", false, None)
    );
    let (status, reply) = h
        .http(
            Method::POST,
            "/api/v1/projects/demo/feedback",
            Some(&json!({"reply_to": asked, "body": "Plain SVG."})),
            HUMAN,
        )
        .await;
    assert_eq!(status, StatusCode::CREATED, "{reply}");
    assert_eq!(reply["ask"], Value::Null, "a human's reply is no ask");
    assert_eq!(
        thread_ask(&h, &asked).await,
        ask_status("answered", true, None)
    );

    // The main agent's closure without answers: the words come on the ask itself.
    let closed = marked_ask(&h, "Is the token renewed?").await;
    h.call(
        MAIN,
        "mark_answered",
        json!({"message": closed, "user_words": "yes, I renewed it"}),
    )
    .await;
    assert_eq!(
        thread_ask(&h, &closed).await,
        ask_status("closed", true, Some("yes, I renewed it"))
    );

    // The main agent's picked answers, sent as its reply in the ask's thread.
    let set = set_ask(&h).await;
    let picked = h
        .call(
            MAIN,
            "mark_answered",
            json!({"message": set, "answers": ["Yes", "Production keys"], "user_words": "yes, use production"}),
        )
        .await;
    assert_eq!(
        thread_ask(&h, &set).await,
        ask_status("answered", true, Some("yes, use production"))
    );
    let pick_reply = picked["reply"].as_str().unwrap();
    assert_eq!(thread_ask(&h, pick_reply).await, Value::Null);
    let (status, list) = h
        .http(Method::GET, "/api/v1/projects/demo/messages", None, HUMAN)
        .await;
    assert_eq!(status, StatusCode::OK, "{list}");
    let listed = list["items"]
        .as_array()
        .unwrap()
        .iter()
        .flat_map(|thread| thread["messages"].as_array().unwrap())
        .find(|message| message["id"] == set.as_str())
        .unwrap();
    assert_eq!(
        listed["ask"],
        ask_status("answered", true, Some("yes, use production")),
        "the thread list reads the same status"
    );

    // After a reopen and a new answer only the new round shows.
    let (status, reopened) = h
        .http(
            Method::POST,
            &format!("/api/v1/projects/demo/asks/{set}/reopen"),
            None,
            HUMAN,
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{reopened}");
    assert_eq!(thread_ask(&h, &set).await, ask_status("open", false, None));
    let (status, answer) = h
        .http(
            Method::POST,
            &format!("/api/v1/projects/demo/asks/{set}/answer"),
            Some(&json!({"answers": ["Not yet", "Mock the calls"]})),
            HUMAN,
        )
        .await;
    assert_eq!(status, StatusCode::CREATED, "{answer}");
    assert_eq!(
        thread_ask(&h, &set).await,
        ask_status("answered", true, None)
    );

    let report = h.send(ASKER, &["humans"], "The build passes.").await;
    assert_eq!(thread_ask(&h, &report).await, Value::Null);

    // Without a reader nobody may reopen; the main agent and another agent may not, the asker may.
    let messages = h.handle.messages(h.project.registry());
    let read = async |reader: Option<&Actor>| {
        messages
            .thread_view(asked.parse().unwrap(), reader)
            .await
            .unwrap()
            .messages[0]
            .ask
            .clone()
            .unwrap()
            .can_reopen
    };
    assert!(!read(None).await);
    for (agent, right) in [(MAIN, false), (ASKER, true)] {
        let worker = WorkerName::parse(agent).unwrap();
        let actor = Actor::Agent(AgentActor {
            agent: worker.agent(),
            worker,
            tags: Vec::new(),
        });
        assert_eq!(read(Some(&actor)).await, right, "{agent}");
    }
}
