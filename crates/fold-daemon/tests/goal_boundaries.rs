#![cfg(test)]

use axum::http::{Method, StatusCode};
use fold_core::WorkerState;
use serde_json::{Value, json};

use crate::common::acceptance::{HUMAN, Harness};
use crate::common::invariants::assert_consistent;
use crate::delegation_support::{
    BASE, MAIN, approve_and_grant, first_plan, graph, outline, plan, read_plan, reasons, replan,
    revision, submit, supervised_with_areas, task, terms,
};
use crate::worker_resume::until_state;
use crate::workers_support::FakeClaude;

/// The terms of [`terms`] with one model, its provider, one payer, a $3 spending ceiling and one external resource.
fn bounded_terms() -> Value {
    let mut terms = terms();
    terms["models"] = json!(["openai-codex/gpt-5"]);
    terms["providers"] = json!(["openai-codex"]);
    terms["payers"] = json!(["work"]);
    terms["max_spend_micro_usd"] = json!(3_000_000);
    terms["external_resources"] = json!(["hosted queue"]);
    terms
}

/// A split of T-1 into one frontend child at `revision`, with the child's `model` and the change's `exposure` when given.
fn split(name: &str, revision: u32, model: Option<&str>, exposure: Option<Value>) -> Value {
    let mut child = task(&format!("{name}-part"), "frontend");
    child["parent"] = json!("T-1");
    if let Some(model) = model {
        child["model"] = json!(model);
    }
    let key = child["key"].clone();
    let mut change = replan(
        name,
        revision,
        json!([{"op": "split", "task": "T-1", "into": [key]}]),
        json!([child]),
    );
    if let Some(exposure) = exposure {
        change["exposure"] = exposure;
    }
    change
}

async fn decide(h: &Harness, name: &str) -> Value {
    let (status, body) = h
        .http(
            Method::POST,
            &format!("{BASE}/main/plans/{name}/versions/1/decision"),
            Some(&json!({"action": "approve_and_publish", "expected_human": HUMAN})),
            HUMAN,
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    body
}

/// D-03: under granted terms, a change that names a provider, payer, spending or external resource the terms leave out waits for a person and creates no work, and model fallback never stands in for a provider; a person may still publish it, and changes inside the terms publish at once.
#[tokio::test]
async fn a_new_provider_payer_spend_or_resource_waits_for_a_person() {
    let fake = FakeClaude::new("result");
    let h = supervised_with_areas(&fake).await;
    submit(&h, MAIN, 1, outline(bounded_terms())).await;
    approve_and_grant(&h, 1).await;
    let goal = h.call(MAIN, "get_goal", json!({"id": "G-1"})).await;
    assert_eq!(
        goal["draft"]["delegation"]["providers"],
        json!(["openai-codex"]),
        "{goal}"
    );
    first_plan(&h).await;

    // Terms that list a model without its provider would escalate every task that names the model, so a draft is refused.
    let mut contradiction = bounded_terms();
    contradiction["models"] = json!(["openai-codex/gpt-5", "together/llama-4"]);
    let refused = h
        .refused(
            MAIN,
            "draft_goal",
            json!({"goal": "G-1", "request_key": "contradiction", "expected_goal_version": 1, "draft": outline(contradiction)}),
        )
        .await;
    assert_eq!(
        refused["details"]["reason"], "provider_not_listed",
        "{refused}"
    );

    // A model of a provider the terms leave out names that provider as well as the model.
    let provider = h
        .call(
            MAIN,
            "propose_replan",
            split("provider", 1, Some("together/llama-4"), None),
        )
        .await;
    assert_eq!(provider["state"], "awaiting_approval", "{provider}");
    assert_eq!(
        reasons(&provider),
        ["model_not_permitted", "provider_not_permitted"]
    );
    assert!(
        provider["escalations"][1]["hint"]
            .as_str()
            .unwrap()
            .contains("a fallback model never stands in for it"),
        "{provider}"
    );
    let staged = read_plan(&h, "provider", 1).await;
    assert_eq!(
        staged["summary"]["exposure"],
        json!({"providers": ["together"], "payers": [], "spend_micro_usd": null, "external_resources": []})
    );
    assert_eq!(
        staged["escalations"][1]["reason"], "provider_not_permitted",
        "{staged}"
    );
    let before = graph(&h, MAIN).await;
    assert_eq!(revision(&h).await, 1);
    // A person who may authorize the provider publishes the change.
    let decided = decide(&h, "provider").await;
    assert_eq!(decided["summary"]["route"], "human", "{decided}");
    assert_eq!(revision(&h).await, 2);
    assert_ne!(graph(&h, MAIN).await, before);

    let before = graph(&h, MAIN).await;
    for (name, exposure, reason) in [
        ("payer", json!({"payers": ["home"]}), "payer_not_permitted"),
        (
            "resource",
            json!({"external_resources": ["hosted database"]}),
            "external_resource_not_permitted",
        ),
        (
            "declared",
            json!({"providers": ["together"]}),
            "provider_not_permitted",
        ),
    ] {
        let staged = h
            .call(MAIN, "propose_replan", split(name, 2, None, Some(exposure)))
            .await;
        assert_eq!(staged["state"], "awaiting_approval", "{name}: {staged}");
        assert_eq!(reasons(&staged), [reason], "{name}");
    }
    assert_eq!(graph(&h, MAIN).await, before);
    assert_eq!(revision(&h).await, 2);

    // Spending inside the ceiling publishes; the next declaration goes past it.
    let spend = json!({"payers": ["work"], "spend_micro_usd": 2_000_000});
    let first = h
        .call(
            MAIN,
            "propose_replan",
            split("spend", 2, None, Some(spend.clone())),
        )
        .await;
    assert_eq!(first["route"], "delegated", "{first}");
    assert_eq!(first["state"], "published");
    let second = h
        .call(MAIN, "propose_replan", split("more", 3, None, Some(spend)))
        .await;
    assert_eq!(second["state"], "awaiting_approval", "{second}");
    assert_eq!(reasons(&second), ["spend_ceiling"]);
    let listed = h
        .call(
            MAIN,
            "propose_replan",
            split(
                "listed",
                3,
                Some("openai-codex/gpt-5"),
                Some(json!({"external_resources": ["hosted queue"]})),
            ),
        )
        .await;
    assert_eq!(listed["route"], "delegated", "{listed}");
    assert_eq!(revision(&h).await, 4);
    let progress = h
        .call(MAIN, "get_goal_progress", json!({"goal": "G-1"}))
        .await;
    assert_eq!(
        progress["delegation"]["usage"]["spend_micro_usd"], 2_000_000,
        "{progress}"
    );

    replans_read_the_same_on_mcp_and_http(&h).await;
    assert_consistent(&h.project).await;
}

/// `get_replan` and the HTTP routes give one view of the milestone's revisions and of the goal's history.
async fn replans_read_the_same_on_mcp_and_http(h: &Harness) {
    let mcp = h
        .call(MAIN, "get_replan", json!({"milestone": "MS-1"}))
        .await;
    let (status, http) = h
        .http(
            Method::GET,
            &format!("{BASE}/milestones/MS-1/replans"),
            None,
            HUMAN,
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{http}");
    assert_eq!(mcp, http);
    assert_eq!(http["revision"], 4);
    let revisions: Vec<(u64, String, String, String)> = http["replans"]
        .as_array()
        .unwrap()
        .iter()
        .map(|replan| {
            let plan = &replan["plan"];
            (
                replan["revision"].as_u64().unwrap(),
                plan["name"].as_str().unwrap().to_owned(),
                plan["route"].as_str().unwrap().to_owned(),
                plan["decision"]["actor"].as_str().unwrap().to_owned(),
            )
        })
        .collect();
    assert_eq!(
        revisions,
        [
            (1, "offline".into(), "delegated".into(), MAIN.into()),
            (2, "provider".into(), "human".into(), "human:ana".into()),
            (3, "spend".into(), "delegated".into(), MAIN.into()),
            (4, "listed".into(), "delegated".into(), MAIN.into()),
        ]
    );
    let provider = &http["replans"][1]["plan"];
    assert_eq!(provider["kind"], "amendment");
    assert_eq!(provider["reason"], "The milestone needs provider.");
    assert_eq!(provider["operations"][0]["op"], "split");
    let one = h
        .call(
            MAIN,
            "get_replan",
            json!({"milestone": "MS-1", "revision": 2}),
        )
        .await;
    let (status, single) = h
        .http(
            Method::GET,
            &format!("{BASE}/milestones/MS-1/replans/2"),
            None,
            HUMAN,
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{single}");
    assert_eq!(one, single);
    assert_eq!(single, http["replans"][1]);

    let mcp = h.call(MAIN, "get_replan", json!({"goal": "G-1"})).await;
    let (status, http) = h
        .http(
            Method::GET,
            &format!("{BASE}/goals/G-1/history"),
            None,
            HUMAN,
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{http}");
    assert_eq!(mcp, http);
    let kinds: Vec<&str> = http["entries"]
        .as_array()
        .unwrap()
        .iter()
        .map(|entry| entry["kind"].as_str().unwrap())
        .collect();
    assert_eq!(
        kinds,
        [
            "version",
            "submitted",
            "approved",
            "delegation_granted",
            "plan_published",
            "plan_published",
            "plan_published",
            "plan_published"
        ]
    );
    assert_eq!(http["next"], Value::Null);
    // A revision's entry gives the reason of its change, not the fit or the decision of its route.
    let reasons: Vec<&Value> = http["entries"].as_array().unwrap()[4..]
        .iter()
        .map(|entry| &entry["reason"])
        .collect();
    assert_eq!(
        reasons,
        [
            &Value::Null,
            &json!("The milestone needs provider."),
            &json!("The milestone needs spend."),
            &json!("The milestone needs listed."),
        ]
    );
    let page = h
        .call(
            MAIN,
            "get_replan",
            json!({"goal": "G-1", "after": 2, "limit": 2}),
        )
        .await;
    assert_eq!(
        page["entries"],
        json!(http["entries"].as_array().unwrap()[2..4])
    );
    assert_eq!(page["next"], 4);
    let refused = h
        .refused(
            MAIN,
            "get_replan",
            json!({"goal": "G-1", "milestone": "MS-1"}),
        )
        .await;
    assert_eq!(refused["code"], "invalid_request", "{refused}");
    // Like the candidates, the history of plans is main's to read through MCP.
    let lead = h
        .refused("frontend", "get_replan", json!({"milestone": "MS-1"}))
        .await;
    let candidates = h
        .refused(
            "frontend",
            "get_plan_candidate",
            json!({"milestone": "MS-1"}),
        )
        .await;
    assert_eq!(lead["code"], candidates["code"], "{lead}");
    assert_eq!(lead["code"], "main_agent_required", "{lead}");
}

/// A provider reaches goal work only through the terms or a person: supervised main that sets a task's model, or an area lead that starts the task's worker with a model, of a provider the granted terms leave out is refused with a step of its own, and a person may set it.
#[tokio::test]
async fn a_model_of_an_unlisted_provider_reaches_goal_work_only_through_a_person() {
    let fake = FakeClaude::new("result");
    let h = supervised_with_areas(&fake).await;
    submit(&h, MAIN, 1, outline(bounded_terms())).await;
    approve_and_grant(&h, 1).await;
    first_plan(&h).await;

    let main = h
        .refused(
            MAIN,
            "update_task",
            json!({"id": "T-1", "model": "together/llama-4"}),
        )
        .await;
    assert_eq!(main["code"], "delegation_exceeded", "{main}");
    assert_eq!(main["details"]["provider"], "together", "{main}");
    assert!(
        main["hint"]
            .as_str()
            .unwrap()
            .starts_with("ask a person to set this model"),
        "{main}"
    );
    let lead = h
        .refused(
            "frontend",
            "start_worker",
            json!({"role": "task_worker", "tasks": ["T-1"], "model": "together/llama-4", "queue": false}),
        )
        .await;
    assert_eq!(lead["code"], "delegation_exceeded", "{lead}");
    assert!(
        lead["hint"]
            .as_str()
            .unwrap()
            .starts_with("leave out model"),
        "{lead}"
    );

    // A listed provider, and a model without a provider, stay main's to set.
    for model in ["openai-codex/gpt-5", "sonnet"] {
        h.call(MAIN, "update_task", json!({"id": "T-1", "model": model}))
            .await;
    }
    // A person decides any provider.
    let (status, body) = h
        .http(
            Method::PATCH,
            &format!("{BASE}/tasks/T-2"),
            Some(&json!({"model": "together/llama-4"})),
            HUMAN,
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    let task = h.call(MAIN, "get_task", json!({"id": "T-2"})).await;
    assert_eq!(task["model"], "together/llama-4", "{task}");
    assert_consistent(&h.project).await;
}

/// An area's model and servers run every task of the area: supervised main that sets an omp area model of a provider the granted terms leave out, gives the area a server, or starts the area's lead with such a model, while an active goal has open work there, is refused with a step of its own. A listed provider, a Claude Code model, a narrower list, an area without goal work and a person pass.
#[tokio::test]
async fn an_area_reaches_goal_work_beyond_the_terms_only_through_a_person() {
    let fake = FakeClaude::new("result");
    let h = supervised_with_areas(&fake).await;
    submit(&h, MAIN, 1, outline(bounded_terms())).await;
    approve_and_grant(&h, 1).await;

    // Before any goal work the area is main's to change.
    h.call(
        MAIN,
        "update_area",
        json!({"name": "frontend-work", "model": "together/llama-4", "mcp": ["fold", "pencil"]}),
    )
    .await;
    first_plan(&h).await;

    let refused = h
        .refused(
            MAIN,
            "update_area",
            json!({"name": "frontend-work", "model": "together/kimi-k2"}),
        )
        .await;
    assert_eq!(refused["code"], "delegation_exceeded", "{refused}");
    assert_eq!(refused["details"]["reason"], "area_provider", "{refused}");
    assert_eq!(refused["details"]["goal"], "G-1", "{refused}");
    assert_eq!(refused["details"]["provider"], "together", "{refused}");
    assert!(
        refused["hint"]
            .as_str()
            .unwrap()
            .starts_with("ask a person to run `fld area set` with this model"),
        "{refused}"
    );
    for change in [
        json!({"name": "frontend-work", "mcp": ["fold", "pencil", "github"]}),
        json!({"name": "frontend-work", "clear_mcp": true}),
    ] {
        let refused = h.refused(MAIN, "update_area", change).await;
        assert_eq!(refused["code"], "delegation_exceeded", "{refused}");
        assert_eq!(refused["details"]["reason"], "area_tool", "{refused}");
        assert!(
            refused["hint"]
                .as_str()
                .unwrap()
                .starts_with("ask a person to run `fld area set` with this server"),
            "{refused}"
        );
    }
    assert_eq!(
        h.refused(
            MAIN,
            "update_area",
            json!({"name": "frontend-work", "mcp": ["fold", "github"]})
        )
        .await["details"]["servers"],
        json!(["github"])
    );
    let lead = h
        .refused(
            MAIN,
            "start_worker",
            json!({"role": "area_lead", "area": "frontend-work", "model": "together/kimi-k2"}),
        )
        .await;
    assert_eq!(lead["code"], "delegation_exceeded", "{lead}");
    assert_eq!(lead["details"]["reason"], "lead_provider", "{lead}");
    assert!(
        lead["hint"]
            .as_str()
            .unwrap()
            .starts_with("leave out model so the area's model runs"),
        "{lead}"
    );

    // A listed provider, a Claude Code model, a narrower list, a gateway alias and the other fields stay main's to change.
    for change in [
        json!({"name": "frontend-work", "model": "openai-codex/gpt-5"}),
        json!({"name": "frontend-work", "model": "sonnet"}),
        json!({"name": "frontend-work", "mcp": ["fold"]}),
        json!({"name": "frontend-work", "model": "gateway-fast"}),
        json!({"name": "frontend-work", "clear_model": true}),
        json!({"name": "frontend-work", "instructions": "Own web/."}),
    ] {
        h.call(MAIN, "update_area", change).await;
    }
    // A person decides any provider and server.
    let (status, body) = h
        .http(
            Method::PATCH,
            &format!("{BASE}/areas/frontend-work"),
            Some(&json!({"model": "together/kimi-k2", "mcp": ["fold", "github"]})),
            HUMAN,
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body["model"], "together/kimi-k2", "{body}");
    assert_consistent(&h.project).await;
}

/// Only open work of an active goal holds an area's change: once the goal's tasks of the area are Done, supervised main changes its model and servers again, while another area with open goal work stays a person's decision.
#[tokio::test]
async fn an_area_whose_goal_tasks_are_done_is_mains_to_change() {
    let fake = FakeClaude::new("result");
    let h = supervised_with_areas(&fake).await;
    submit(&h, MAIN, 1, outline(bounded_terms())).await;
    approve_and_grant(&h, 1).await;
    let mut design = task("design", "frontend");
    design["kind"] = json!("no_proposal");
    let mut api = task("api", "backend");
    api["human_review"] = json!({"reason": "Check the API contract"});
    let mut first = plan("offline", 0, json!([design, api]));
    first["candidate"]["criteria"] = json!(["saved"]);
    // The terms leave out a no_proposal task, so a person publishes the plan.
    let staged = h.call(MAIN, "create_task_plan", first).await;
    assert_eq!(reasons(&staged), ["kind_not_permitted"], "{staged}");
    decide(&h, "offline").await;

    let widen =
        json!({"name": "frontend-work", "model": "together/kimi-k2", "mcp": ["fold", "github"]});
    let refused = h.refused(MAIN, "update_area", widen.clone()).await;
    assert_eq!(refused["details"]["reason"], "area_provider", "{refused}");
    h.call("frontend", "claim_task", json!({"id": "T-1"})).await;
    h.call(
        "frontend",
        "report_task",
        json!({"id": "T-1", "note": "Drew it."}),
    )
    .await;
    let (status, body) = h
        .http(
            Method::POST,
            &format!("{BASE}/tasks/T-1/complete"),
            None,
            HUMAN,
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(h.completions("T-1").await, 1);

    let area = h.call(MAIN, "update_area", widen).await;
    assert_eq!(area["area"]["model"], "together/kimi-k2", "{area}");
    let refused = h
        .refused(
            MAIN,
            "update_area",
            json!({"name": "backend-work", "model": "together/kimi-k2"}),
        )
        .await;
    assert_eq!(refused["details"]["reason"], "area_provider", "{refused}");
    assert_consistent(&h.project).await;
}

/// The user's interactive main on fold's stopped supervised main agent carries the user's words, so its area changes beyond the goal's terms pass, while the supervised main itself was refused.
#[tokio::test]
async fn personal_main_changes_an_area_beyond_the_terms() {
    let fake = FakeClaude::new("result");
    let mut h = supervised_with_areas(&fake).await;
    submit(&h, MAIN, 1, outline(bounded_terms())).await;
    approve_and_grant(&h, 1).await;
    first_plan(&h).await;
    let widen = json!({"name": "frontend-work", "model": "together/kimi-k2"});
    let refused = h.refused(MAIN, "update_area", widen.clone()).await;
    assert_eq!(refused["code"], "delegation_exceeded", "{refused}");

    to_interactive_main(&mut h).await;
    for change in [
        widen,
        json!({"name": "frontend-work", "mcp": ["fold", "github"]}),
        json!({"name": "frontend-work", "clear_mcp": true}),
    ] {
        h.call(MAIN, "update_area", change).await;
    }
    assert_consistent(&h.project).await;
}

/// A person stops fold's supervised main and turns supervision off, and the user's interactive main connects on the same agent.
async fn to_interactive_main(h: &mut Harness) {
    h.disconnect(MAIN).await;
    std::fs::write(
        std::path::Path::new(h.root()).join(".fold/config.toml"),
        "[main]\nsupervised = false\n",
    )
    .unwrap();
    let (status, body) = h
        .http(
            Method::POST,
            &format!("{BASE}/workers/main/stop"),
            None,
            HUMAN,
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    until_state(h, MAIN, WorkerState::Stopped).await;
    h.connect_tagged(MAIN, &["main"]).await;
}

/// In the compact team main starts the task worker of a goal task whose area has no lead: supervised main's start with a model of a provider the terms leave out is refused as its task update is, and the user's interactive main, which carries the user's words, passes the terms.
#[tokio::test]
async fn compact_main_starts_a_goal_task_with_an_unlisted_provider_only_with_the_users_words() {
    let fake = FakeClaude::new("result");
    let mut h = supervised_with_areas(&fake).await;
    h.call(MAIN, "create_label", json!({"name": "ui", "color": "sage"}))
        .await;
    h.call(MAIN, "define_area", json!({"name": "web", "label": "ui"}))
        .await;
    let (status, body) = h
        .socket(
            Method::PUT,
            &format!("{BASE}/team-mode"),
            Some(&json!({"mode": "compact"})),
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    submit(&h, MAIN, 1, outline(bounded_terms())).await;
    approve_and_grant(&h, 1).await;
    let page = json!({"key": "page", "title": "Draw the page", "description": "Draw it.", "labels": ["ui"]});
    let mut first = plan("offline", 0, json!([page]));
    first["candidate"]["criteria"] = json!(["saved"]);
    h.call(MAIN, "create_task_plan", first).await;
    decide(&h, "offline").await;

    let start = json!({"role": "task_worker", "tasks": ["T-1"], "model": "together/llama-4", "queue": false});
    let refused = h.refused(MAIN, "start_worker", start.clone()).await;
    assert_eq!(refused["code"], "delegation_exceeded", "{refused}");
    assert_eq!(refused["details"]["provider"], "together", "{refused}");
    assert!(
        refused["hint"]
            .as_str()
            .unwrap()
            .starts_with("ask a person to set this model on the task"),
        "{refused}"
    );

    to_interactive_main(&mut h).await;
    // The goal's terms no longer stop it; only a reviewer runs with omp, so the task worker's runtime refuses the model next.
    let runtime = h.refused(MAIN, "start_worker", start).await;
    assert_eq!(runtime["code"], "invalid_request", "{runtime}");
    assert!(
        runtime["message"]
            .as_str()
            .unwrap()
            .starts_with("a model override for task_worker"),
        "{runtime}"
    );
    assert_consistent(&h.project).await;
}
