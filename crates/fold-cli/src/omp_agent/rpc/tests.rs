use std::io::Cursor;

use super::*;

const PROVIDER: &str = "openai-codex";

fn route() -> Route {
    Route::parse("openai-codex/gpt-test", None).unwrap()
}

fn response(id: u32, command: &str, data: Value) -> Value {
    json!({"type":"response", "id":id.to_string(), "success":true, "command":command, "data":data})
}

fn tokens(input: u64) -> Value {
    json!({"input":input,"output":2,"cacheRead":4,"cacheWrite":7})
}

fn credentials() -> Value {
    json!({"accounts":[{"type":"oauth","provider":PROVIDER,"credentialId":1,"label":"review","detail":"oauth #1"}]})
}

fn start() -> Vec<Value> {
    vec![
        json!({"type":"ready", "protocolVersion":1, "supportedProtocolVersions":[1,2],"maxFrameBytes":FRAME,"maxReassembledFrameBytes":64 * FRAME}),
        response(1, "negotiate_protocol", json!({"protocolVersion":2})),
        response(2, "get_logout_accounts", credentials()),
        response(
            3,
            "open_session",
            json!({"sessionId":"review", "resumed":true, "cancelled":false}),
        ),
        response(
            4,
            "set_event_filter",
            json!({"events":["message_end", "tool_execution_start", "tool_execution_end", "retry_fallback_applied", "model_changed", "auto_retry_start", "cache_warming_start", "advisor_yielded"]}),
        ),
        response(5, "set_host_tools", json!({"toolNames":["get_proposal"]})),
        response(
            6,
            "get_state",
            json!({"sessionId":"review", "isSettled":true, "hasPendingAsyncWork":false,"autoCompactionEnabled":false,"queuedMessageCount":0,"dumpTools":[{"name":"get_proposal"}], "model":{"id":"gpt-test","api":"openai-codex-responses","provider":PROVIDER,"baseUrl":"https://chatgpt.com/backend-api"}}),
        ),
        response(
            7,
            "get_session_stats",
            json!({"sessionId":"review","tokens":tokens(13),"cost":0.25}),
        ),
    ]
}

fn wire(events: &[Value]) -> Rpc<Vec<u8>> {
    wire_on(events, route())
}

fn wire_on(events: &[Value], route: Route) -> Rpc<Vec<u8>> {
    let mut bytes = Vec::new();
    for frame in events {
        serde_json::to_writer(&mut bytes, frame).unwrap();
        bytes.push(b'\n');
    }
    Rpc::new(
        Cursor::new(bytes),
        Vec::new(),
        omp::rpc_identity(&credentials(), PROVIDER).unwrap(),
        route,
        1024,
    )
}

async fn register(events: &[Value], resume: bool) -> Result<Usage> {
    wire(events)
        .register(
            Path::new("/private"),
            "review",
            resume,
            vec![json!({"name":"get_proposal"})],
        )
        .await
}

#[tokio::test]
async fn recovery_never_adopts_another_session_or_an_unverified_tool_surface() {
    let mut events = start();
    assert_eq!(register(&events, true).await.unwrap().tokens.input, 13);
    assert!(matches!(
        register(&events, false).await,
        Err(Failure::Protocol)
    ));
    events[3]["data"]["resumed"] = json!(false);
    assert!(matches!(register(&events, true).await, Err(Failure::Lost)));
    for (index, key, value) in [
        (1, "/id", json!("stale")),
        (3, "/data/sessionId", json!("other")),
        (3, "/data/cancelled", json!(true)),
        (5, "/data/toolNames/0", json!("bash")),
        (
            6,
            "/data/dumpTools",
            json!([{"name":"get_proposal"},{"name":"eval"}]),
        ),
        (6, "/data/model/provider", json!("openai")),
        (6, "/data/model/id", json!("gpt-other")),
        (6, "/data/isSettled", json!(false)),
        (6, "/data/hasPendingAsyncWork", json!(true)),
        (7, "/data/sessionId", json!("old")),
        (7, "/data/cost", json!(-1)),
        (7, "/data/tokens/input", json!(1.5)),
    ] {
        let mut events = start();
        *events[index].pointer_mut(key).unwrap() = value;
        assert!(
            matches!(register(&events, true).await, Err(Failure::Protocol)),
            "{key}"
        );
    }
}

#[tokio::test]
async fn expired_login_or_an_alternate_key_blocks_even_opening_the_conversation() {
    let oauth = json!({"provider":PROVIDER,"type":"oauth"});
    let key = json!({"provider":PROVIDER,"type":"api_key"});
    for accounts in [
        json!([]),
        json!([key]),
        json!([oauth, key]),
        json!([oauth, oauth]),
        json!([{"type":"oauth","provider":PROVIDER,"credentialId":2,"label":"different","detail":"oauth #2"}]),
    ] {
        let mut events = start();
        events[2]["data"]["accounts"] = accounts;
        let mut rpc = wire(&events);
        assert!(matches!(
            rpc.register(Path::new("/private"), "review", true, vec![])
                .await,
            Err(Failure::Login)
        ));
        assert!(!String::from_utf8_lossy(&rpc.input).contains("open_session"));
    }
}

fn message(stop: &str, content: Value) -> Value {
    json!({"type":"message_end","message":{"role":"assistant","provider":PROVIDER,"model":"gpt-test","usage":tokens(9),"stopReason":stop,"content":content}})
}

fn host() -> Vec<Value> {
    let args = json!({"id":"P-1","version":1});
    vec![
        message(
            "toolUse",
            json!([{"type":"toolCall","name":"get_proposal","id":"a","arguments":args}]),
        ),
        json!({"type":"host_tool_call","toolCallId":"a","toolName":"get_proposal","arguments":args,"id":"host"}),
    ]
}

fn receive(turn: &mut Turn, events: Vec<Value>) -> Result<bool> {
    let mut calls = HashSet::new();
    let mut requests = HashSet::new();
    let mut settled = false;
    for frame in events {
        settled = turn.accept(
            frame,
            &route(),
            &["get_proposal".to_owned()],
            &mut calls,
            &mut requests,
            1024,
        )?;
    }
    Ok(settled)
}

#[test]
fn duplicate_or_substituted_calls_never_reach_a_second_dispatch() {
    for (key, value) in [
        ("toolName", json!("submit_review")),
        ("arguments", json!({"version":2})),
        ("toolCallId", json!("other")),
        ("id", json!("")),
    ] {
        let mut frames = host();
        frames[1][key] = value;
        let mut turn = Turn::default();
        assert!(receive(&mut turn, frames).is_err());
        assert!(turn.queue.is_empty());
    }
    let mut events = host();
    events.push(events[1].clone());
    let mut turn = Turn::default();
    assert!(receive(&mut turn, events).is_err());
    assert_eq!(turn.queue.len(), 1);
}

#[test]
fn codex_null_comments_can_be_absent_but_the_submitted_decision_must_match() {
    let body = json!({"id":"P-1","version":1,"verdict":"approve","body":"Checked."});
    let mut raw = body.clone();
    raw["comments"] = Value::Null;
    let mut changed = body.clone();
    changed["verdict"] = json!("request_changes");
    let mut invented = body.clone();
    invented["comments"] = json!([]);
    for (wire, accept) in [(changed, false), (invented, false), (body.clone(), true)] {
        let mut turn = Turn::default();
        let mut calls = HashSet::new();
        let mut requests = HashSet::new();
        let tools = ["submit_review".to_owned()];
        let response = message(
            "toolUse",
            json!([{"type":"toolCall","id":"c","name":"submit_review","arguments":raw}]),
        );
        turn.accept(response, &route(), &tools, &mut calls, &mut requests, 1024)
            .unwrap();
        let host = json!({"type":"host_tool_call","id":"h","toolName":"submit_review","toolCallId":"c","arguments":wire});
        assert_eq!(
            turn.accept(host, &route(), &tools, &mut calls, &mut requests, 1024)
                .is_ok(),
            accept
        );
        assert_eq!(
            turn.queue.front().map(|r| &r.arguments),
            accept.then_some(&body)
        );
    }
}

#[test]
fn codex_nulls_inside_a_proposal_intent_can_be_absent_but_every_other_value_must_match() {
    let intent = json!({"summary":"Adds beta.","parts":[{"name":"Notes","does":"Adds a line.","files":["notes.txt"]}]});
    let mut raw_intent = intent.clone();
    for field in ["contracts", "decisions", "not_changed"] {
        raw_intent[field] = Value::Null;
    }
    let raw = json!({"task":"T-1","title":"Append beta","intent":raw_intent,"evidence":null});
    let body = json!({"task":"T-1","title":"Append beta","intent":intent,"evidence":null});
    let mut kept = body.clone();
    kept["intent"]["decisions"] = Value::Null;
    let mut changed = body.clone();
    changed["intent"]["parts"][0]["files"] = json!(["notes.txt", "secret.txt"]);
    let mut invented = body.clone();
    invented["intent"]["decisions"] = json!(["invented"]);
    let mut added = body.clone();
    added["intent"]["parts"][0]["extra"] = json!("added");
    for (wire, accept) in [
        (changed, false),
        (invented, false),
        (added, false),
        (kept.clone(), true),
        (body.clone(), true),
    ] {
        let mut turn = Turn::default();
        let mut calls = HashSet::new();
        let mut requests = HashSet::new();
        let tools = ["create_proposal".to_owned()];
        let response = message(
            "toolUse",
            json!([{"type":"toolCall","id":"c","name":"create_proposal","arguments":raw}]),
        );
        turn.accept(response, &route(), &tools, &mut calls, &mut requests, 1024)
            .unwrap();
        let host = json!({"type":"host_tool_call","id":"h","toolName":"create_proposal","toolCallId":"c","arguments":wire});
        assert_eq!(
            turn.accept(host, &route(), &tools, &mut calls, &mut requests, 1024)
                .is_ok(),
            accept
        );
        assert_eq!(
            turn.queue.front().map(|r| &r.arguments),
            accept.then_some(&wire)
        );
    }
}

#[test]
fn a_verdict_cannot_depend_on_a_read_from_the_same_response() {
    for decision_first in [true, false] {
        let mut blocks = [
            json!({"type":"toolCall","id":"read","name":"get_proposal_diff","arguments":{"path":"file"}}),
            json!({"type":"toolCall","id":"write","name":"submit_review","arguments":{"verdict":"approve"}}),
        ];
        if decision_first {
            blocks.reverse();
        }
        let mut turn = Turn::default();
        let tools = ["get_proposal_diff".into(), "submit_review".into()];
        let result = turn.accept(
            message("toolUse", json!(blocks)),
            &route(),
            &tools,
            &mut HashSet::new(),
            &mut HashSet::new(),
            1024,
        );
        assert!(result.is_err());
        assert!(turn.active.is_empty());
    }
}

#[tokio::test]
async fn replaying_a_finished_call_does_not_inflate_partial_usage() {
    let mut frames = host();
    frames.push(json!({"type":"tool_execution_start","toolCallId":"a","toolName":"get_proposal"}));
    frames.push(json!({"type":"tool_execution_end","toolCallId":"a","toolName":"get_proposal","isError":false}));
    frames.push(frames[0].clone());
    let mut rpc = wire(&frames);
    rpc.tools.push("get_proposal".into());
    let mut turn = Turn::new("prompt".into());
    for _ in 0..3 {
        rpc.receive(&mut turn).await.unwrap();
    }
    let request = turn.request().unwrap();
    turn.replied(&request.call).unwrap();
    rpc.receive(&mut turn).await.unwrap();
    assert!(matches!(
        rpc.receive(&mut turn).await,
        Err(Failure::Protocol)
    ));
    let partial = json!(turn.partial(None, "failed"));
    assert_eq!(partial["input"], 9);
    assert_eq!(partial["model_calls"], 1);
    assert_eq!(partial["tokens_reported"], true);
    assert!(partial["total_usd"].is_null());
}

#[tokio::test]
async fn a_swapped_account_never_receives_material_even_when_its_provider_matches() {
    let mut replacement = credentials();
    replacement["accounts"][0]["label"] = json!("other");
    let mut rpc = wire(&[response(1, "get_logout_accounts", replacement)]);
    let result = json!({"content":[{"type":"text","text":"private diff"}]});
    let failure = rpc
        .reply(&mut Turn::default(), "host".to_owned(), result)
        .await;
    assert!(matches!(failure, Err(Failure::Login)));
    assert!(!String::from_utf8_lossy(&rpc.input).contains("private diff"));
}

#[tokio::test]
async fn expiry_during_inspection_settles_without_a_reply_and_requires_verified_reopen() {
    let events = start();
    let mut trace = host();
    trace.extend([
        json!({"type":"tool_execution_start","toolCallId":"a","toolName":"get_proposal"}),
        response(1, "get_logout_accounts", json!({"accounts":[]})),
        json!({"type":"host_tool_cancel","targetId":"host"}),
        json!({"type":"tool_execution_end","toolCallId":"a","isError":true}),
        json!({"type":"prompt_result","id":"pending","status":"aborted","agentInvoked":true}),
        json!({"type":"session_settled"}),
        json!({"type":"response","command":"abort","id":"stop","success":true}),
        response(2, "get_state", events[6]["data"].clone()),
        response(
            3,
            "get_session_stats",
            json!({"sessionId":"review","tokens":tokens(9),"cost":0.07}),
        ),
    ]);
    let mut rpc = wire(&trace);
    rpc.tools.push("get_proposal".into());
    let mut turn = Turn::new("pending".into());
    for _ in 0..3 {
        rpc.receive(&mut turn).await.unwrap();
    }
    let request = turn.request().unwrap();
    let result = json!({"content":[{"type":"text","text":"private"}]});
    assert!(matches!(
        rpc.reply(&mut turn, request.id, result).await,
        Err(Failure::Login)
    ));
    let event = json!(
        rpc.interrupt("review", &turn, &Usage::default(), "login")
            .await
            .unwrap()
    );
    assert_eq!(event["error"], "login");
    assert_eq!(event["total_usd"], 0.07);
    assert!(!String::from_utf8_lossy(&rpc.input).contains("host_tool_result"));
    let mut expired = events.clone();
    expired[2]["data"]["accounts"] = json!([]);
    assert!(matches!(
        register(&expired, true).await,
        Err(Failure::Login)
    ));
    assert_eq!(register(&events, true).await.unwrap().cost, 0.25);
}

#[test]
fn cancellation_and_late_results_do_not_complete_the_next_turn() {
    let mut events = host();
    events.push(json!({"type":"host_tool_cancel","targetId":"host"}));
    let mut turn = Turn::new("fresh".into());
    assert!(matches!(
        receive(&mut turn, events),
        Err(Failure::Rejected("interrupted"))
    ));
    let mut aborted =
        json!({"type":"prompt_result","status":"aborted","id":"previous","agentInvoked":true});
    assert!(receive(&mut turn, vec![aborted.clone()]).is_err());
    aborted["id"] = json!("fresh");
    assert!(!receive(&mut turn, vec![aborted.clone()]).unwrap());
    assert_eq!(turn.error, Some("interrupted"));
    assert!(receive(&mut turn, vec![aborted]).is_err());
}

#[tokio::test]
async fn abort_waits_for_matching_settlement_and_does_not_issue_a_late_tool_reply() {
    let events = start();
    let mut trace = vec![
        json!({"type":"host_tool_cancel","targetId":"host"}),
        json!({"type":"response","command":"abort","id":"stop","success":true}),
        message("aborted", json!([])),
        json!({"type":"prompt_result","id":"pending","status":"aborted","agentInvoked":true}),
        json!({"type":"session_settled"}),
        response(1, "get_state", events[6]["data"].clone()),
        response(
            2,
            "get_session_stats",
            json!({"sessionId":"review","tokens":{"input":18,"output":4,"cacheRead":8,"cacheWrite":14},"cost":0.12}),
        ),
    ];
    let mut turn = Turn::new("pending".into());
    receive(&mut turn, host()).unwrap();
    let mut rpc = wire(&trace);
    rpc.tools.push("get_proposal".into());
    let event = json!(
        rpc.interrupt("review", &turn, &Usage::default(), "interrupted")
            .await
            .unwrap()
    );
    assert_eq!(event["error"], "interrupted");
    assert_eq!(event["input"], 18);
    assert_eq!(event["tokens_reported"], true);
    assert_eq!(event["total_usd"], 0.12);
    let commands = String::from_utf8_lossy(&rpc.input);
    assert!(commands.contains("\"type\":\"abort\""));
    assert!(!commands.contains("host_tool_result"));
    trace.remove(4);
    assert!(
        wire(&trace)
            .interrupt("review", &turn, &Usage::default(), "interrupted")
            .await
            .is_err()
    );
}

#[tokio::test]
async fn host_request_and_start_in_either_order_produce_one_result_with_error_and_footer() {
    for host_first in [true, false] {
        let mut events = host();
        events.push(
            json!({"type":"tool_execution_start","toolName":"get_proposal","toolCallId":"a"}),
        );
        if !host_first {
            events.swap(1, 2);
        }
        events.push(response(1, "get_logout_accounts", credentials()));
        let mut rpc = wire(&events);
        rpc.tools.push("get_proposal".into());
        let mut turn = Turn::new("p".into());
        for _ in 0..2 {
            assert!(!rpc.receive(&mut turn).await.unwrap());
            assert!(turn.request().is_none());
        }
        assert!(!rpc.receive(&mut turn).await.unwrap());
        let request = turn.request().unwrap();
        assert_eq!(request.arguments["version"], 1);
        assert!(turn.request().is_none());
        let content = json!([{"type":"text","text":"refused"},{"type":"text","text":"footer"}]);
        rpc.reply(
            &mut turn,
            request.id,
            json!({"isError":true,"content":content}),
        )
        .await
        .unwrap();
        let reply: Value =
            serde_json::from_slice(rpc.input.split(|&b| b == b'\n').nth(1).unwrap()).unwrap();
        assert_eq!(reply["isError"], true);
        assert_eq!(reply["id"], "host");
        assert_eq!(reply["result"]["content"], content);
    }
}

#[test]
fn provider_failure_is_sanitized_and_awaits_settlement() {
    for (status, reason) in [
        (401, "login"),
        (429, "limit"),
        (503, "network"),
        (400, "failed"),
    ] {
        let mut turn = Turn::new("p".into());
        let failure = json!({"type":"prompt_result","id":"p","agentInvoked":true,"status":"error","error":{"httpStatus":status,"message":"private contents"}});
        assert!(!receive(&mut turn, vec![message("error", json!([])), failure]).unwrap());
        assert!(receive(&mut turn, vec![json!({"type":"session_settled"})]).unwrap());
        let event = json!(turn.partial(None, turn.error.unwrap()));
        assert_eq!(event["error"], reason);
        assert!(!event.to_string().contains("private contents"));
    }
}

/// The `prompt_result` error of omp 19.8.2 for `error`, after an assistant message that stopped in an error.
fn failed_turn(error: Value) -> Value {
    let mut turn = Turn::new("p".into());
    let failure =
        json!({"type":"prompt_result","id":"p","agentInvoked":true,"status":"error","error":error});
    assert!(!receive(&mut turn, vec![message("error", json!([])), failure]).unwrap());
    json!(turn.partial(None, turn.error.unwrap()))
}

#[test]
fn a_cost_cap_and_a_full_context_are_classes_of_their_own() {
    // omp sends no request once the session reached `session.maxCost`, and says so with the code, not the status.
    let capped = failed_turn(
        json!({"message":"Session cost cap reached","retryable":false,"code":"cost_cap"}),
    );
    assert_eq!(capped["error"], "cost_cap");
    let full = failed_turn(
        json!({"message":"prompt is too long: 213000 tokens > 200000 maximum","httpStatus":400,"retryable":false,"provider":PROVIDER,"model":"gpt-test"}),
    );
    assert_eq!(full["error"], "context");
    assert!(full.get("retry_after_ms").is_none() && full.get("resets_at").is_none());
}

#[test]
fn a_usage_limit_carries_the_reset_its_message_names_and_nothing_else() {
    let known = failed_turn(
        json!({"message":"You have hit your ChatGPT usage limit (plus plan). Try again in ~90 min.","httpStatus":429,"retryable":false}),
    );
    assert_eq!(known["error"], "limit");
    assert_eq!(known["retry_after_ms"], 90 * 60 * 1000);
    assert!(known.get("resets_at").is_none());
    assert!(!known.to_string().contains("ChatGPT"));
    let at = failed_turn(
        json!({"message":"Daily quota exhausted; it will reset at 2026-12-20T00:00:00Z.","httpStatus":429,"retryable":false}),
    );
    assert_eq!(at["resets_at"], 1_797_724_800_000_i64);
    let unknown = failed_turn(
        json!({"message":"rate_limit_error: This request would exceed your account's rate limit. Please try again later.","httpStatus":429,"retryable":true}),
    );
    assert_eq!(unknown["error"], "limit");
    assert!(unknown.get("retry_after_ms").is_none() && unknown.get("resets_at").is_none());
    // A delay in the text of another class is no reset.
    let network = failed_turn(
        json!({"message":"upstream timed out, try again in 30s","httpStatus":503,"retryable":true}),
    );
    assert_eq!(network["error"], "network");
    assert!(network.get("retry_after_ms").is_none());
}

#[test]
fn resumed_usage_counts_only_this_turn_but_keeps_session_cost() {
    let mut turn = Turn::new("p".into());
    let message = message("stop", json!([{"type":"text","text":"private"}]));
    let result = json!({"type":"prompt_result","id":"p","agentInvoked":true,"status":"completed"});
    assert!(!receive(&mut turn, vec![message.clone(), result]).unwrap());
    assert!(receive(&mut turn, vec![json!({"type":"session_settled"})]).unwrap());
    let before = Usage {
        tokens: Tokens::parse(&tokens(13)).unwrap(),
        cost: 0.25,
    };
    let mut after = Usage {
        tokens: Tokens {
            input: 22,
            output: 4,
            cache_read: 8,
            cache_write: 14,
        },
        cost: 0.31,
    };
    let event = json!(turn.reconcile(&before, &after).unwrap());
    assert_eq!(event["input"], 9);
    assert_eq!(event["cache_read"], 4);
    assert_eq!(event["total_usd"], 0.31);
    assert_eq!(event["baseline_usd"], 0.25);
    assert_eq!(event["tokens_reported"], true);
    after.cost = 0.01;
    assert!(turn.reconcile(&before, &after).is_err());
    after.cost = 0.32;
    after.tokens.input += 1;
    assert!(turn.reconcile(&before, &after).is_err());
    assert!(receive(&mut Turn::default(), vec![message.clone(), message]).is_err());
}

#[test]
fn text_is_incomplete_without_a_confirmed_verdict_or_question_even_when_metrics_are_zero() {
    let mut terminal = message("stop", json!([{"type":"text","text":"Looks good."}]));
    terminal["message"]["usage"] = json!({"input":0,"output":0,"cacheRead":0,"cacheWrite":0});
    for resolved in [false, true] {
        let mut turn = Turn::new("p".into());
        let frames = vec![
            terminal.clone(),
            json!({"type":"prompt_result","id":"p","agentInvoked":true,"status":"completed"}),
            json!({"type":"session_settled"}),
        ];
        assert!(receive(&mut turn, frames).unwrap());
        turn.require_resolution(resolved);
        let outcome = json!(
            turn.reconcile(&Usage::default(), &Usage::default())
                .unwrap()
        );
        assert_eq!(outcome["tokens_reported"], true);
        assert_eq!(
            outcome["error"].as_str(),
            (!resolved).then_some("incomplete")
        );
    }
}

#[tokio::test]
async fn malformed_frame_or_local_ack_never_starts_review() {
    let mut rpc = Rpc::new(&b"{broken}\n"[..], Vec::new(), String::new(), route(), 1024);
    assert!(matches!(rpc.next().await, Err(Failure::Protocol)));
    let mut rpc = wire(&[response(1, "prompt", json!({"agentInvoked":false}))]);
    assert!(matches!(
        rpc.prompt("review".into()).await,
        Err(Failure::Rejected("failed"))
    ));
}

#[test]
fn a_model_of_any_provider_in_selector_form_has_a_route() {
    for (model, provider) in [
        ("openai-codex/gpt-test", "openai-codex"),
        ("anthropic/claude-opus-4-8", "anthropic"),
        ("openai/gpt-test", "openai"),
        ("together/meta-llama/Llama-4", "together"),
    ] {
        let route = Route::parse(model, None).unwrap();
        assert_eq!(route.model(), model);
        assert_eq!(route.provider(), provider);
        assert!(route.destination().is_none());
    }
    for model in [
        "gpt-test",
        "openai-codex/",
        "openai-codex/gpt test",
        "openai-codex/-x",
        "Anthropic/claude",
    ] {
        assert!(Route::parse(model, None).is_err(), "{model}");
    }
}

#[tokio::test]
async fn the_first_destination_is_kept_and_any_other_one_refused() {
    let events = start();
    let mut rpc = wire(&events);
    rpc.register(
        Path::new("/private"),
        "review",
        true,
        vec![json!({"name":"get_proposal"})],
    )
    .await
    .unwrap();
    assert_eq!(
        rpc.route().destination(),
        Some(&(
            "openai-codex-responses".to_owned(),
            "https://chatgpt.com/backend-api".to_owned()
        ))
    );
    let pinned = |api: &str, url: &str| {
        Route::parse(
            "openai-codex/gpt-test",
            Some((api.to_owned(), url.to_owned())),
        )
        .unwrap()
    };
    let register = async |route| {
        wire_on(&events, route)
            .register(
                Path::new("/private"),
                "review",
                true,
                vec![json!({"name":"get_proposal"})],
            )
            .await
    };
    assert!(
        register(pinned(
            "openai-codex-responses",
            "https://chatgpt.com/backend-api"
        ))
        .await
        .is_ok()
    );
    for route in [
        pinned("openai-codex-responses", "https://gateway.invalid"),
        pinned("openai-responses", "https://chatgpt.com/backend-api"),
    ] {
        assert!(matches!(register(route).await, Err(Failure::Route)));
    }
    for refused in [
        "",
        "https://user:secret@gateway.invalid/v1",
        "https://key@gateway.invalid",
    ] {
        let mut changed = events.clone();
        changed[6]["data"]["model"]["baseUrl"] = json!(refused);
        assert!(
            matches!(
                wire(&changed)
                    .register(
                        Path::new("/private"),
                        "review",
                        true,
                        vec![json!({"name":"get_proposal"})],
                    )
                    .await,
                Err(Failure::Protocol)
            ),
            "{refused}"
        );
    }
    let mut path = events.clone();
    path[6]["data"]["model"]["baseUrl"] = json!("https://gateway.invalid/v1/@scope?api-version=1");
    assert!(
        wire(&path)
            .register(
                Path::new("/private"),
                "review",
                true,
                vec![json!({"name":"get_proposal"})],
            )
            .await
            .is_ok()
    );
}

#[test]
fn an_answer_from_another_model_never_counts_for_the_planned_one() {
    let mut other = message("stop", json!([{"type":"text","text":"done"}]));
    other["message"]["model"] = json!("gpt-other");
    assert!(receive(&mut Turn::new("p".into()), vec![other]).is_err());
}

/// [`start`] with the effort fold sets after the host tools, and the level omp then reports.
fn start_at(level: &str) -> Vec<Value> {
    let mut events = start();
    events.insert(6, response(6, "set_thinking_level", Value::Null));
    events[7]["id"] = json!("7");
    events[7]["data"]["thinkingLevel"] = json!(level);
    events[8]["id"] = json!("8");
    events
}

#[tokio::test]
async fn an_effort_is_set_on_the_opened_session_and_must_be_the_level_omp_reports() {
    let at_medium = route().with_effort(Some(Effort::Medium));
    let mut rpc = wire_on(&start_at("medium"), at_medium.clone());
    let usage = rpc
        .register(
            Path::new("/private"),
            "review",
            true,
            vec![json!({"name":"get_proposal"})],
        )
        .await
        .unwrap();
    assert_eq!(usage.tokens.input, 13);
    let sent = String::from_utf8(rpc.input).unwrap();
    let set = sent
        .lines()
        .map(|line| serde_json::from_str::<Value>(line).unwrap())
        .find(|frame| frame["type"] == "set_thinking_level")
        .unwrap();
    assert_eq!(set["level"], "medium");
    // A model whose highest level is below the one set runs at its highest: the review must not run.
    let mut lowered = wire_on(&start_at("low"), at_medium);
    assert!(matches!(
        lowered
            .register(
                Path::new("/private"),
                "review",
                true,
                vec![json!({"name":"get_proposal"})],
            )
            .await,
        Err(Failure::Effort)
    ));
    // Without an effort fold sets none and reads none.
    let mut plain = wire(&start());
    plain
        .register(
            Path::new("/private"),
            "review",
            true,
            vec![json!({"name":"get_proposal"})],
        )
        .await
        .unwrap();
    assert!(!String::from_utf8(plain.input).unwrap().contains("thinking"));
}

/// `message` with the cost omp reports for the response.
fn costed(stop: &str, content: Value, total: f64) -> Value {
    let mut frame = message(stop, content);
    frame["message"]["usage"]["cost"] = json!({"total": total});
    frame
}

#[test]
fn a_refused_response_keeps_its_usage_and_cost_in_the_turn() {
    let call = json!([{"type":"toolCall","name":"get_proposal","id":"a","arguments":{"id":"P-1"}}]);
    let mut turn = Turn::new("p".into());
    let mut other = costed("toolUse", call, 0.002);
    other["message"]["model"] = json!("gpt-other");
    let first = costed(
        "toolUse",
        json!([{"type":"toolCall","name":"get_proposal","id":"b","arguments":{"id":"P-1"}}]),
        0.001,
    );
    assert!(receive(&mut turn, vec![first, other]).is_err());
    let before = Usage {
        tokens: Tokens::default(),
        cost: 0.5,
    };
    let event = json!(turn.partial(Some(&before), "failed"));
    assert_eq!(event["input"], 18);
    assert_eq!(event["model_calls"], 2);
    assert_eq!(event["tokens_reported"], true);
    assert_eq!(event["baseline_usd"], 0.5);
    assert!(
        (event["total_usd"].as_f64().unwrap() - 0.503).abs() < 1e-9,
        "{event}"
    );
    // A response without a cost leaves the turn's cost unknown, never zero.
    let mut turn = Turn::new("p".into());
    let mut late = message("stop", json!([{"type":"text","text":"done"}]));
    late["message"]["model"] = json!("gpt-other");
    assert!(receive(&mut turn, vec![late]).is_err());
    let event = json!(turn.partial(Some(&before), "failed"));
    assert_eq!(event["tokens_reported"], true);
    assert!(event["total_usd"].is_null());
}

#[test]
fn a_replayed_response_after_a_failed_one_adds_nothing() {
    let mut turn = Turn::new("p".into());
    let mut calls = HashSet::from(["a".to_owned()]);
    let mut accept = |turn: &mut Turn, frame| {
        turn.accept(
            frame,
            &route(),
            &["get_proposal".to_owned()],
            &mut calls,
            &mut HashSet::new(),
            1024,
        )
    };
    let call = |id: &str| json!([{"type":"toolCall","name":"get_proposal","id":id,"arguments":{"id":"P-1"}}]);
    assert!(!accept(&mut turn, message("error", json!([]))).unwrap());
    assert!(accept(&mut turn, message("toolUse", call("a"))).is_err());
    assert_eq!(turn.calls, 1);
    assert!(accept(&mut turn, message("toolUse", call("b"))).is_err());
    let event = json!(turn.partial(None, "failed"));
    assert_eq!(
        (event["input"].clone(), event["model_calls"].clone()),
        (json!(18), json!(2))
    );
}

#[test]
fn omp_answers_a_tool_it_does_not_offer_and_the_turn_goes_on() {
    let unknown = json!([{"type":"toolCall","name":"eval","id":"e","arguments":{"code":"1"}}]);
    let answered = vec![
        message("toolUse", unknown.clone()),
        json!({"type":"tool_execution_start","toolCallId":"e","toolName":"eval"}),
        json!({"type":"tool_execution_end","toolCallId":"e","toolName":"eval","isError":true}),
        json!({"type":"message_end","message":{"role":"toolResult","toolName":"eval","isError":true,"content":[{"type":"text","text":"Tool eval not found"}]}}),
        message("stop", json!([{"type":"text","text":"done"}])),
        json!({"type":"prompt_result","id":"p","agentInvoked":true,"status":"completed"}),
        json!({"type":"session_settled"}),
    ];
    let mut turn = Turn::new("p".into());
    assert!(receive(&mut turn, answered).unwrap());
    assert!(turn.error.is_none() && turn.queue.is_empty() && turn.active.is_empty());
    assert_eq!(turn.calls, 2);
    // fold never runs a tool it did not register, and omp never runs one as a success.
    for refused in [
        json!({"type":"host_tool_call","id":"h","toolCallId":"e","toolName":"eval","arguments":{"code":"1"}}),
        json!({"type":"tool_execution_end","toolCallId":"e","toolName":"eval","isError":false}),
    ] {
        let mut turn = Turn::new("p".into());
        let mut frames = vec![
            message("toolUse", unknown.clone()),
            json!({"type":"tool_execution_start","toolCallId":"e","toolName":"eval"}),
        ];
        frames.push(refused.clone());
        assert!(
            matches!(receive(&mut turn, frames), Err(Failure::Protocol)),
            "{refused}"
        );
        assert!(turn.queue.is_empty());
    }
}

#[tokio::test]
async fn the_last_frame_names_its_type_and_tool_but_never_a_long_or_odd_text() {
    let mut rpc = wire(&[
        json!({"type":"host_tool_call","id":"h","toolName":"create_proposal","toolCallId":"c","arguments":{"title":"secret"}}),
        json!({"type":"tool_execution_start","toolName":"a tool with spaces","toolCallId":"c"}),
    ]);
    assert_eq!(rpc.last_frame(), (None, None));
    rpc.next().await.unwrap();
    assert_eq!(
        rpc.last_frame(),
        (
            Some("host_tool_call".to_owned()),
            Some("create_proposal".to_owned())
        )
    );
    rpc.next().await.unwrap();
    assert_eq!(
        rpc.last_frame(),
        (Some("tool_execution_start".to_owned()), None)
    );
    assert!(matches!(rpc.next().await, Err(Failure::Protocol)));
    assert_eq!(rpc.last_frame(), (Some("closed".to_owned()), None));
}
