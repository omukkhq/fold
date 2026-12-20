use super::*;

fn packet() -> Packet {
    Packet {
        proposal: "P-3".into(),
        version: 2,
        revision: "r4".into(),
        requirements: vec!["Keep every page".into()],
        checks: vec!["unit".into()],
        patch: "confidential-fixture".into(),
    }
}

fn trace() -> Vec<Value> {
    let state = json!({"sessionId":"one", "isSettled":true, "hasPendingAsyncWork":false, "model":{"id":"model","provider":"provider"}});
    let usage = json!({"input":11,"output":3,"cacheRead":2,"cacheWrite":1});
    let reply = |id, command, data| json!({"type":"response", "id":id, "success":true, "command":command, "data":data});
    vec![
        json!({"type":"ready", "protocolVersion":1, "supportedProtocolVersions":[1,2],"maxFrameBytes":FRAME,"maxReassembledFrameBytes":64 * FRAME}),
        reply("1", "negotiate_protocol", json!({"protocolVersion":2})),
        reply("2", "get_state", state.clone()),
        reply(
            "3",
            "set_host_tools",
            json!({"toolNames":["inspect_proposal"]}),
        ),
        reply("4", "prompt", json!({})),
        json!({"type":"message_end","message":{"role":"assistant","provider":"provider","model":"model","usage":usage,"stopReason":"toolUse","content":[{"type":"toolCall","id":"call","name":"inspect_proposal","arguments":{}}]}}),
        json!({"type":"host_tool_call","toolName":"inspect_proposal","toolCallId":"call","id":"host","arguments":{}}),
        json!({"type":"tool_execution_start","toolName":"inspect_proposal","toolCallId":"call"}),
        json!({"type":"tool_execution_end","toolName":"inspect_proposal","toolCallId":"call","isError":false}),
        json!({"type":"message_end","message":{"role":"assistant","provider":"provider","model":"model","usage":usage,"stopReason":"stop","content":[{"type":"text","text":r#"{"verdict":"request_changes","findings":["lost-page"]}"#}]}}),
        json!({"type":"prompt_result","status":"completed","id":"4","agentInvoked":true}),
        json!({"type":"session_settled"}),
        reply("5", "get_state", state),
        reply(
            "6",
            "get_session_stats",
            json!({"tokens":{"input":22,"output":6,"cacheRead":4,"cacheWrite":2}}),
        ),
    ]
}

async fn run(events: &[Value]) -> (Result<Review, Error>, Vec<Value>) {
    let mut wire = Vec::new();
    for event in events {
        writeln_json(&mut wire, event);
    }
    let mut sent = Vec::new();
    let result = inspect(
        &wire[..],
        &mut sent,
        async { Ok(packet()) },
        "provider",
        "model",
    )
    .await;
    (
        result,
        serde_json::Deserializer::from_slice(&sent)
            .into_iter()
            .map(Result::unwrap)
            .collect(),
    )
}

#[tokio::test]
async fn supplies_only_the_frozen_packet_and_waits_for_matching_settlement() {
    for first in [true, false] {
        let mut events = trace();
        if !first {
            events.swap(6, 7);
        }
        let (result, sent) = run(&events).await;
        let result = result.unwrap();
        assert_eq!(result.assessment.findings, ["lost-page"]);
        assert_eq!(result.usage.input, 22);
        let replies: Vec<_> = sent
            .iter()
            .filter(|e| e["type"] == "host_tool_result")
            .collect();
        assert_eq!(replies.len(), 1);
        assert_eq!(replies[0]["id"], "host");
        assert_eq!(
            replies[0]["result"]["content"][0]["text"],
            serde_json::to_string(&packet()).unwrap()
        );
    }
}

#[tokio::test]
async fn no_material_for_wrong_registration_model_invocation_or_tool() {
    for (index, route) in [
        (0, "/protocolVersion"),
        (1, "/data/protocolVersion"),
        (2, "/data/model/provider"),
        (3, "/data/toolNames/0"),
        (4, "/id"),
        (5, "/message/model"),
        (6, "/toolName"),
        (6, "/toolCallId"),
        (6, "/arguments"),
    ] {
        let mut events = trace();
        *events[index].pointer_mut(route).unwrap() = json!("other");
        let (result, sent) = run(&events).await;
        assert!(result.is_err(), "{route}");
        assert!(!json!(sent).to_string().contains("confidential-fixture"));
        assert_eq!(sent.last().unwrap()["type"], "abort");
    }
}

#[tokio::test]
async fn cancellation_duplicate_results_and_unsettled_turns_cannot_publish_an_answer() {
    let mut cases = vec![trace()[..11].to_vec()];
    for (i, key, value) in [
        (4, "agentInvoked", json!(false)),
        (8, "isError", json!(true)),
        (10, "status", json!("aborted")),
        (10, "id", json!("late")),
        (12, "hasPendingAsyncWork", json!(true)),
        (12, "sessionId", json!("new")),
        (
            13,
            "tokens",
            json!({"input":11,"output":3,"cacheRead":2,"cacheWrite":1}),
        ),
    ] {
        let mut events = trace();
        let event = &mut events[i];
        if event["type"] == "response" {
            event["data"][key] = value;
        } else {
            event[key] = value;
        }
        cases.push(events);
    }
    for i in [6, 9, 10, 11] {
        let mut events = trace();
        events.insert(i, events[i].clone());
        cases.push(events);
    }
    for events in cases {
        assert!(run(&events).await.0.is_err());
    }
}

#[tokio::test]
async fn permission_requests_are_cancelled_even_for_an_informational_method() {
    let mut events = trace();
    events.insert(
        5,
        json!({"type":"extension_ui_request","method":"notify","approval":true,"id":"must-deny"}),
    );
    let (result, sent) = run(&events).await;
    assert!(matches!(result, Err(Error::Permission)));
    assert!(
        sent.contains(&json!({"type":"extension_ui_response","cancelled":true,"id":"must-deny"}))
    );
}

#[tokio::test]
async fn superseded_assignment_aborts_before_any_host_reply() {
    let events = trace();
    let mut wire = Vec::new();
    for frame in &events[..7] {
        writeln_json(&mut wire, frame);
    }
    let mut sent = Vec::new();
    let result = inspect(
        &wire[..],
        &mut sent,
        async { Err(Error::Permission) },
        "provider",
        "model",
    )
    .await;
    assert!(matches!(result, Err(Error::Permission)));
    let requests: Vec<Value> = serde_json::Deserializer::from_slice(&sent)
        .into_iter()
        .map(Result::unwrap)
        .collect();
    assert_eq!(requests.last().unwrap()["type"], "abort");
    assert!(!requests.iter().any(|r| r["type"] == "host_tool_result"));
}

fn writeln_json(wire: &mut Vec<u8>, frame: &Value) {
    serde_json::to_writer(&mut *wire, frame).unwrap();
    wire.push(b'\n');
}

#[test]
fn no_unscored_verdict_or_hidden_answer_key() {
    let mut input = json!(packet());
    input["previous_verdict"] = json!("approve");
    assert!(serde_json::from_value::<Packet>(input).is_err());
    for text in [
        r#"{"verdict":"approve","findings":["bug"]}"#,
        r#"{"verdict":"request_changes","findings":[]}"#,
        r#"{"verdict":"approve","findings":[],"notes":"private"}"#,
    ] {
        assert!(Assessment::parse(text).is_err());
    }
}
