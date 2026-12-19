#![cfg(test)]

use axum::http::{Method, StatusCode};
use serde_json::{Value, json};

use crate::common::acceptance::{HUMAN, Harness};
use crate::common::invariants::assert_consistent;
use crate::delegation_support::{
    BASE, MAIN, approve_and_grant, first_plan, graph, outline, read_plan, reasons, replan,
    revision, submit, supervised_with_areas, task, terms,
};
use crate::workers_support::FakeClaude;

/// The terms of [`terms`] with two models, one provider, one payer, a $3 spending ceiling and one external resource.
fn bounded_terms() -> Value {
    let mut terms = terms();
    terms["models"] = json!(["openai-codex/gpt-5", "together/llama-4"]);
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

    // A listed model of a provider the terms leave out still names that provider.
    let provider = h
        .call(
            MAIN,
            "propose_replan",
            split("provider", 1, Some("together/llama-4"), None),
        )
        .await;
    assert_eq!(provider["state"], "awaiting_approval", "{provider}");
    assert_eq!(reasons(&provider), ["provider_not_permitted"]);
    assert!(
        provider["escalations"][0]["hint"]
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
        staged["escalations"][0]["reason"], "provider_not_permitted",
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
