#![cfg(test)]

use axum::http::{Method, StatusCode};
use fold_core::codes;
use fold_core::tasks::knowledge::KnowledgeKind;
use fold_daemon::services::tasks::{RecordKnowledge, TaskError};
use fold_store::tasks::knowledge::{ScopeRef, Sources};
use serde_json::{Value, json};

use crate::common::acceptance::{Harness, SLUG};

const MAIN: &str = "frontend";

const CACHE: &str = "Keep the cache small.\n\n**Decisions**\n- 2026-11-22 (UTC): the cache holds 80k entries. By: @ana. Source: #m-210.\n";

async fn switch(harness: &Harness, enabled: bool) -> Value {
    let (status, body) = harness
        .socket(
            Method::PUT,
            &format!("/api/v1/projects/{SLUG}/knowledge-switch"),
            Some(&json!({"enabled": enabled})),
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    body
}

/// The main agent `frontend`, area `web` over label `ui`, and T-1, whose Decisions section names the cache, with knowledge on.
async fn project() -> Harness {
    let harness = off_project().await;
    switch(&harness, true).await;
    harness
}

/// [`project`] before a person turns knowledge on.
async fn off_project() -> Harness {
    let harness = Harness::start_without_leads().await;
    harness.make_main(MAIN).await;
    harness
        .call(MAIN, "create_label", json!({"name": "ui", "color": "sage"}))
        .await;
    harness
        .call(MAIN, "define_area", json!({"name": "web", "label": "ui"}))
        .await;
    harness
        .call(
            MAIN,
            "create_task",
            json!({"title": "Cache", "description": CACHE, "labels": ["ui"]}),
        )
        .await;
    harness
}

fn observation(title: &str, extra: Value) -> Value {
    let mut arguments = json!({"title": title, "body": "What the work showed.", "task": "T-1"});
    if let (Some(arguments), Value::Object(extra)) = (arguments.as_object_mut(), extra) {
        arguments.extend(extra);
    }
    arguments
}

async fn decide(harness: &Harness, entry: &str, body: Value) -> (StatusCode, Value) {
    harness
        .socket(
            Method::POST,
            &format!("/api/v1/projects/{SLUG}/knowledge/{entry}/decision"),
            Some(&body),
        )
        .await
}

fn ids(found: &Value) -> Vec<&str> {
    found["entries"]
        .as_array()
        .unwrap()
        .iter()
        .map(|entry| entry["id"].as_str().unwrap())
        .collect()
}

#[tokio::test]
async fn a_record_needs_a_source_one_scope_and_short_text_and_names_a_missing_item() {
    let harness = project().await;
    let no_source = harness
        .refused(
            "backend",
            "record_observation",
            json!({"title": "Cache", "body": "Small."}),
        )
        .await;
    assert_eq!(no_source["code"], codes::INVALID_REQUEST);
    assert!(no_source["message"].as_str().unwrap().contains("source"));
    let two = harness
        .refused(
            "backend",
            "record_observation",
            observation("Cache", json!({"area": "web", "goal": "G-1"})),
        )
        .await;
    assert_eq!(two["code"], codes::INVALID_REQUEST);
    let blank = harness
        .refused(
            "backend",
            "record_observation",
            observation("  ", json!({})),
        )
        .await;
    assert_eq!(blank["details"]["field"], "title");
    let long = harness
        .refused(
            "backend",
            "propose_project_rule",
            json!({"title": "Rule", "body": "x".repeat(4001), "task": "T-1"}),
        )
        .await;
    assert_eq!(long["details"]["field"], "body");
    assert!(
        !long.to_string().contains("xxxx"),
        "the text stays out of the error"
    );
    for (extra, field) in [
        (json!({"task": "T-9"}), "task"),
        (json!({"area": "mobile"}), "area"),
        (json!({"goal": "G-4"}), "goal"),
        (json!({"milestone": "MS-4"}), "milestone"),
        (json!({"revision": "r9"}), "revision"),
        (json!({"proposal": "P-2"}), "proposal"),
        (json!({"comment": "rc-2"}), "comment"),
        (json!({"check_run": "cr-2"}), "check_run"),
    ] {
        let missing = harness
            .refused("backend", "record_observation", observation("Cache", extra))
            .await;
        assert_eq!(missing["code"], codes::NOT_FOUND, "{field}");
        assert_eq!(missing["details"]["field"], field);
    }
    let unknown = harness
        .refused(
            "backend",
            "record_observation",
            observation("Cache", json!({"supersedes": "K-9"})),
        )
        .await;
    assert_eq!(unknown["code"], codes::NOT_FOUND);
    let refused = harness
        .handle
        .tasks
        .record_knowledge(
            &fold_core::Actor::human(fold_core::HumanName::parse("ana").unwrap()),
            RecordKnowledge {
                kind: KnowledgeKind::Observation,
                title: "Cache".to_owned(),
                body: "Small.".to_owned(),
                scope: ScopeRef::Project,
                sources: Sources {
                    task: "T-1".parse().ok(),
                    ..Sources::default()
                },
                revision: None,
                evidence: None,
                supersedes: None,
            },
        )
        .await
        .unwrap_err();
    assert!(matches!(refused, TaskError::Fold(error) if error.code() == codes::INVALID_REQUEST));
    let listed = harness
        .call(MAIN, "search_knowledge", json!({"include_ended": true}))
        .await;
    assert_eq!(listed["matched"], 0, "no refused record stored anything");
}

#[tokio::test]
async fn a_search_narrows_by_scope_kind_words_and_limit_and_finds_task_decisions() {
    let harness = project().await;
    harness
        .call(
            "backend",
            "record_observation",
            observation("Cache warms on start", json!({"area": "web"})),
        )
        .await;
    harness
        .call(
            "backend",
            "record_observation",
            observation("Cache needs the seed", json!({})),
        )
        .await;
    let rule = harness
        .call(
            "backend",
            "propose_project_rule",
            observation("Keep the cache small", json!({"area": "web"})),
        )
        .await;
    assert_eq!(rule["id"], "K-3");

    let web = harness
        .call(MAIN, "search_knowledge", json!({"area": "web"}))
        .await;
    assert_eq!(
        ids(&web),
        ["K-3", "K-2", "K-1"],
        "an entry of the whole project holds in the area too"
    );
    assert_eq!(web["entries"][0]["scope"], "area web");
    assert_eq!(web["entries"][1]["scope"], "project");
    let project = harness
        .call(MAIN, "search_knowledge", json!({"project": true}))
        .await;
    assert_eq!(ids(&project), ["K-2"]);
    let rules = harness
        .call(MAIN, "search_knowledge", json!({"kind": "rule"}))
        .await;
    assert_eq!(ids(&rules), ["K-3"]);
    let limited = harness
        .call(MAIN, "search_knowledge", json!({"limit": 1}))
        .await;
    assert_eq!(ids(&limited), ["K-3"]);
    assert_eq!(limited["matched"], 3);
    assert!(limited.get("decisions").is_none(), "no query, no decisions");

    let worded = harness
        .call(
            MAIN,
            "search_knowledge",
            json!({"query": "CACHE small", "area": "web"}),
        )
        .await;
    assert_eq!(ids(&worded), ["K-3"]);
    assert!(worded.get("decisions").is_none(), "{worded}");
    let worded = harness
        .call(
            MAIN,
            "search_knowledge",
            json!({"query": "cache", "area": "web"}),
        )
        .await;
    assert_eq!(ids(&worded), ["K-3", "K-2", "K-1"]);
    assert_eq!(worded["decisions_count"], 1);
    assert_eq!(worded["decisions"][0]["task"], "T-1");
    assert_eq!(
        worded["decisions"][0]["decision"],
        "the cache holds 80k entries"
    );
    for (arguments, code) in [
        (json!({"kind": "memo"}), codes::INVALID_REQUEST),
        (
            json!({"project": true, "area": "web"}),
            codes::INVALID_REQUEST,
        ),
        (json!({"goal": "goal"}), codes::INVALID_ID),
    ] {
        let refused = harness.refused(MAIN, "search_knowledge", arguments).await;
        assert_eq!(refused["code"], code);
    }
}

#[tokio::test]
async fn an_agent_supersedes_only_an_unverified_observation_of_the_same_scope() {
    let harness = project().await;
    harness
        .call(
            "backend",
            "record_observation",
            observation("Cache warms on start", json!({"area": "web"})),
        )
        .await;
    let other_scope = harness
        .refused(
            "backend",
            "record_observation",
            observation("Cache warms later", json!({"supersedes": "K-1"})),
        )
        .await;
    assert_eq!(other_scope["code"], codes::HUMAN_REQUIRED);
    assert_eq!(other_scope["details"]["entry"], "K-1");
    let (status, _) = decide(&harness, "K-1", json!({"action": "verify"})).await;
    assert_eq!(status, StatusCode::OK);
    let verified = harness
        .refused(
            "backend",
            "record_observation",
            observation(
                "Cache warms later",
                json!({"area": "web", "supersedes": "K-1"}),
            ),
        )
        .await;
    assert_eq!(verified["code"], codes::HUMAN_REQUIRED);
    let found = harness.call(MAIN, "search_knowledge", json!({})).await;
    assert_eq!(ids(&found), ["K-1"], "a refused correction stores nothing");
    assert_eq!(found["entries"][0]["status"], "verified");
}

#[tokio::test]
async fn a_person_decides_an_entry_once_and_every_refusal_names_its_reason() {
    let harness = project().await;
    for title in ["Cache warms on start", "Cache warms later"] {
        harness
            .call(
                "backend",
                "record_observation",
                observation(title, json!({})),
            )
            .await;
    }
    for (body, field) in [
        (json!({"action": "supersede"}), "superseded_by"),
        (
            json!({"action": "supersede", "superseded_by": "K-1"}),
            "superseded_by",
        ),
        (
            json!({"action": "verify", "superseded_by": "K-2"}),
            "superseded_by",
        ),
    ] {
        let (status, refused) = decide(&harness, "K-1", body).await;
        assert_eq!(status, StatusCode::BAD_REQUEST, "{refused}");
        assert_eq!(refused["error"]["details"]["field"], field);
    }
    let (status, missing) = decide(&harness, "K-9", json!({"action": "verify"})).await;
    assert_eq!(status, StatusCode::NOT_FOUND, "{missing}");
    let (status, bad) = decide(&harness, "T-1", json!({"action": "verify"})).await;
    assert_eq!(status, StatusCode::BAD_REQUEST, "{bad}");

    let (status, verified) = decide(&harness, "K-1", json!({"action": "verify"})).await;
    assert_eq!(status, StatusCode::OK, "{verified}");
    assert_eq!(verified["rule"], false, "a verified observation is no rule");
    let (status, again) = decide(&harness, "K-1", json!({"action": "reject"})).await;
    assert_eq!(status, StatusCode::BAD_REQUEST, "{again}");
    let (status, rejected) = decide(
        &harness,
        "K-2",
        json!({"action": "reject", "reason": "It never warmed later."}),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{rejected}");
    assert_eq!(rejected["decisions"][0]["reason"], "It never warmed later.");
    let (status, ended) = decide(
        &harness,
        "K-1",
        json!({"action": "supersede", "superseded_by": "K-2"}),
    )
    .await;
    assert_eq!(status, StatusCode::CONFLICT, "{ended}");
    assert_eq!(ended["error"]["code"], "knowledge_closed");
    let (status, retired) = decide(&harness, "K-1", json!({"action": "retire"})).await;
    assert_eq!(status, StatusCode::OK, "{retired}");
    assert_eq!(retired["status"], "retired");
    let (status, listed) = harness
        .socket(
            Method::GET,
            &format!("/api/v1/projects/{SLUG}/knowledge?status=retired"),
            None,
        )
        .await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(ids(&listed), ["K-1"]);
}

#[tokio::test]
async fn the_tools_refuse_while_knowledge_is_off_and_the_switch_outlives_a_restart() {
    let mut harness = off_project().await;
    let listed = harness.call(MAIN, "list_workers", json!({})).await;
    assert_eq!(listed["knowledge"], "off", "knowledge is off by default");
    for (agent, tool, arguments, step) in [
        (MAIN, "search_knowledge", json!({}), "ask the user"),
        (
            "backend",
            "record_observation",
            observation("Cache", json!({})),
            "ask the user",
        ),
        (
            "backend",
            "propose_project_rule",
            observation("Cache", json!({})),
            "ask the user",
        ),
    ] {
        let refused = harness.refused(agent, tool, arguments).await;
        assert_eq!(refused["code"], codes::KNOWLEDGE_OFF, "{tool}");
        assert!(
            refused["hint"].as_str().unwrap().contains(step),
            "{tool}: {refused}"
        );
    }
    let refused = harness
        .handle
        .tasks
        .set_knowledge(&crate::team_modes::agent_actor(MAIN), true)
        .await
        .unwrap_err();
    assert!(matches!(refused, TaskError::Fold(error) if error.code() == codes::HUMAN_REQUIRED));

    let on = switch(&harness, true).await;
    assert_eq!(on["enabled"], true);
    assert_eq!(on["set_by"], "human:ana");
    switch(&harness, true).await;
    harness
        .call(
            "backend",
            "record_observation",
            observation("Cache", json!({})),
        )
        .await;
    harness.restart().await;
    let listed = harness.call(MAIN, "list_workers", json!({})).await;
    assert_eq!(listed["knowledge"], "on");
    let (_, workers) = harness
        .socket(
            Method::GET,
            &format!("/api/v1/projects/{SLUG}/workers"),
            None,
        )
        .await;
    assert_eq!(workers["knowledge"]["enabled"], true);
    switch(&harness, false).await;
    let refused = harness.refused(MAIN, "search_knowledge", json!({})).await;
    assert_eq!(refused["code"], codes::KNOWLEDGE_OFF);
    let (status, listed) = harness
        .socket(
            Method::GET,
            &format!("/api/v1/projects/{SLUG}/knowledge"),
            None,
        )
        .await;
    assert_eq!(
        status,
        StatusCode::OK,
        "a person still reads and decides the entries"
    );
    assert_eq!(listed["matched"], 1);
    let switched: Vec<Value> = harness
        .events()
        .await
        .into_iter()
        .filter(|event| event.kind == "knowledge.switched")
        .map(|event| event.data)
        .collect();
    assert_eq!(
        switched,
        [json!({"enabled": true}), json!({"enabled": false})],
        "a repeated choice appends no event"
    );
}

async fn correct(harness: &Harness, entry: &str, body: Value) -> (StatusCode, Value) {
    harness
        .socket(
            Method::POST,
            &format!("/api/v1/projects/{SLUG}/knowledge/{entry}/correction"),
            Some(&body),
        )
        .await
}

#[tokio::test]
async fn a_person_corrects_an_entry_with_a_verified_one_of_the_same_kind_scope_and_sources() {
    let harness = project().await;
    harness
        .call(
            "backend",
            "propose_project_rule",
            json!({"title": "Keep the cache at 40k", "body": "Reviews asked for it.", "task": "T-1", "area": "web"}),
        )
        .await;

    let (status, corrected) = correct(
        &harness,
        "K-1",
        json!({"title": "Keep the cache at 80k", "body": "The decision of T-1 says 80k.", "reason": "The number was wrong."}),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{corrected}");
    assert_eq!(corrected["id"], "K-2");
    assert_eq!(corrected["kind"], "rule");
    assert_eq!(corrected["status"], "verified");
    assert_eq!(
        corrected["rule"], true,
        "a person's corrected rule binds at once"
    );
    assert_eq!(corrected["scope"]["area"], "web");
    assert_eq!(corrected["sources"]["task"], "T-1");
    assert_eq!(corrected["recorded_by"], "human:ana");
    assert_eq!(corrected["supersedes"], json!(["K-1"]));
    let (_, old) = harness
        .socket(
            Method::GET,
            &format!("/api/v1/projects/{SLUG}/knowledge?status=superseded"),
            None,
        )
        .await;
    assert_eq!(ids(&old), ["K-1"]);
    assert_eq!(old["entries"][0]["decisions"][0]["superseded_by"], "K-2");
    assert_eq!(
        old["entries"][0]["decisions"][0]["reason"],
        "The number was wrong."
    );
    let found = harness
        .call(MAIN, "search_knowledge", json!({"area": "web"}))
        .await;
    assert_eq!(ids(&found), ["K-2"], "the old text no longer shows");

    let (status, closed) =
        correct(&harness, "K-1", json!({"title": "Again", "body": "Again."})).await;
    assert_eq!(status, StatusCode::CONFLICT, "{closed}");
    assert_eq!(closed["error"]["code"], "knowledge_closed");
    let (status, blank) = correct(&harness, "K-2", json!({"title": " ", "body": "Text."})).await;
    assert_eq!(status, StatusCode::BAD_REQUEST, "{blank}");
    assert_eq!(blank["error"]["details"]["field"], "title");
    let (status, missing) = correct(&harness, "K-9", json!({"title": "T", "body": "B."})).await;
    assert_eq!(status, StatusCode::NOT_FOUND, "{missing}");

    let refused = harness
        .handle
        .tasks
        .correct_knowledge(
            &crate::team_modes::agent_actor(MAIN),
            "K-2".parse().unwrap(),
            fold_daemon::services::tasks::KnowledgeCorrection {
                title: "Mine".to_owned(),
                body: "Mine.".to_owned(),
                evidence: None,
                reason: None,
            },
        )
        .await
        .unwrap_err();
    let TaskError::Fold(refused) = refused else {
        panic!("{refused:?}");
    };
    assert_eq!(refused.code(), codes::HUMAN_REQUIRED);
    assert!(refused.hint().unwrap().contains("show the user"));
    let kinds: Vec<(String, Value)> = harness
        .events()
        .await
        .into_iter()
        .filter(|event| event.kind.starts_with("knowledge."))
        .map(|event| (event.kind, event.data))
        .collect();
    assert_eq!(
        kinds[kinds.len() - 3..],
        [
            (
                "knowledge.recorded".to_owned(),
                json!({"entry": "K-2", "kind": "rule", "scope": "area", "task": "T-1"})
            ),
            (
                "knowledge.decided".to_owned(),
                json!({"entry": "K-1", "action": "supersede", "kind": "rule", "superseded_by": "K-2"})
            ),
            (
                "knowledge.decided".to_owned(),
                json!({"entry": "K-2", "action": "verify", "kind": "rule"})
            ),
        ],
        "no text of an entry goes into an event"
    );
}

async fn waiting_rules(harness: &Harness) -> Vec<Value> {
    let (status, listed) = harness
        .socket(
            Method::GET,
            &format!("/api/v1/projects/{SLUG}/needs-you"),
            None,
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{listed}");
    listed["items"]
        .as_array()
        .unwrap()
        .iter()
        .filter(|item| item["kind"] == "knowledge_rule")
        .cloned()
        .collect()
}

#[tokio::test]
async fn needs_you_lists_a_proposed_rule_until_a_person_decides_it() {
    let harness = project().await;
    harness
        .call(
            "backend",
            "record_observation",
            observation("Cache warms on start", json!({})),
        )
        .await;
    assert!(
        waiting_rules(&harness).await.is_empty(),
        "an observation waits for nobody"
    );
    for title in ["Keep the cache at 80k", "Name every cache key"] {
        harness
            .call(
                "backend",
                "propose_project_rule",
                json!({"title": title, "body": "Reviews asked for it.", "task": "T-1"}),
            )
            .await;
    }
    let waiting = waiting_rules(&harness).await;
    assert_eq!(waiting.len(), 2, "{waiting:?}");
    assert_eq!(waiting[0]["knowledge"], "K-2");
    assert_eq!(waiting[0]["screen"], "knowledge");
    assert_eq!(waiting[0]["title"], "Keep the cache at 80k");
    let listed = harness.call(MAIN, "get_needs_you", json!({})).await;
    let shown = listed.to_string();
    assert!(shown.contains("\"knowledge_rule\""), "{shown}");
    assert!(shown.contains("\"K-3\""), "{shown}");

    let (status, _) = decide(&harness, "K-2", json!({"action": "verify"})).await;
    assert_eq!(status, StatusCode::OK);
    let (status, _) = correct(
        &harness,
        "K-3",
        json!({"title": "Name every cache key by its table", "body": "Text."}),
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    assert!(
        waiting_rules(&harness).await.is_empty(),
        "a decision and a person's correction end the items"
    );
}
