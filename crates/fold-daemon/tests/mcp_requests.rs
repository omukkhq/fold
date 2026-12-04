use rmcp::model::CallToolResult;
use serde_json::{Value, json};

use crate::common::acceptance::{Harness, body, footer};

/// The JSON of a successful result, which ends with the footer line.
#[cfg(test)]
async fn ok(h: &Harness, agent: &str, tool: &str, arguments: Value) -> Value {
    let result = h.call_raw(agent, tool, arguments).await;
    assert_eq!(result.is_error, Some(false), "{agent} {tool}: {result:?}");
    assert_footer(&result, tool);
    body(&result)
}

/// The `error` of a refused call, which carries a code, a message and a hint, and ends with the footer line.
#[cfg(test)]
async fn err(h: &Harness, agent: &str, tool: &str, arguments: Value) -> Value {
    let result = h.call_raw(agent, tool, arguments).await;
    assert_eq!(result.is_error, Some(true), "{agent} {tool}: {result:?}");
    assert_footer(&result, tool);
    let error = body(&result)["error"].clone();
    assert!(
        error["message"].as_str().is_some_and(|m| !m.is_empty()),
        "{error}"
    );
    assert!(
        error["hint"].as_str().is_some_and(|h| !h.is_empty()),
        "{tool}: {error}"
    );
    error
}

#[cfg(test)]
fn assert_footer(result: &CallToolResult, tool: &str) {
    let line = footer(result).unwrap_or_else(|| panic!("{tool} has no footer"));
    assert!(line.starts_with("fold: "), "{tool}: {line}");
    assert!(line.contains("unread"), "{tool}: {line}");
}

/// The harness with `backend` as an area lead and one unacknowledged message in each agent's inbox, so every result carries the footer.
#[cfg(test)]
async fn harness() -> Harness {
    let h = Harness::start().await;
    // `backend` leads an area, so it may claim a request it finds relevant.
    h.send("review", &["frontend", "backend"], "hello").await;
    h.send("frontend", &["review"], "hello").await;
    h
}

#[cfg(test)]
fn cards() -> Value {
    json!([
        {"key": "c1", "title": "Index the board query", "description": "Add the index.\n\n**Acceptance**\n- fast"},
        {"key": "c2", "title": "Show the faster board", "description": "Use it in #T-1 and @web/src/board.ts."},
    ])
}

#[tokio::test]
async fn every_request_tool_succeeds_through_a_whole_request() {
    let h = harness().await;
    let task = h.create_task("frontend", "Profile the board").await;
    let work = h.start_work("frontend", &task).await;
    work.write(&[("logs/run.log", "slow query\n")]);

    let created = ok(
        &h,
        "frontend",
        "create_request",
        json!({
            "body": "The board is slow\nSee #T-1 and @web/src/board.ts.",
            "attachments": ["logs/run.log"],
            "ws": work.workspace,
        }),
    )
    .await;
    assert_eq!(
        created,
        json!({"id": "RQ-1", "state": "open", "attachments": 1, "area": "frontend-work"}),
        "a worker's request is in its worker's area"
    );

    let listed = ok(&h, "backend", "list_requests", json!({"state": "open"})).await;
    assert_eq!(
        listed["requests"],
        json!([{
            "id": "RQ-1",
            "state": "open",
            "kind": null,
            "title": null,
            "excerpt": "The board is slow",
            "area": "frontend-work",
            "requester": "frontend",
            "drafter": null,
            "latest_version": null,
        }])
    );
    let mine = ok(&h, "backend", "list_requests", json!({"mine": true})).await;
    assert_eq!(mine["requests"], json!([]));

    let claimed = ok(
        &h,
        "backend",
        "claim_request",
        json!({"id": "RQ-1", "kind": "bug", "title": "Board is slow"}),
    )
    .await;
    assert_eq!(
        claimed,
        json!({"id": "RQ-1", "state": "drafting", "kind": "bug", "title": "Board is slow", "drafter": "backend"})
    );

    let asked = ok(
        &h,
        "backend",
        "send_message",
        json!({"to": ["frontend"], "body": "Which board?", "request": "RQ-1"}),
    )
    .await;
    let answered = ok(
        &h,
        "review",
        "send_message",
        json!({"to": ["backend"], "body": "The main one.", "request": "RQ-1"}),
    )
    .await;
    assert_eq!(answered["thread"], asked["id"]);
    let thread = ok(&h, "frontend", "get_thread", json!({"request": "RQ-1"})).await;
    let messages = thread["messages"].as_array().unwrap();
    assert_eq!(messages.len(), 2);
    assert!(messages.iter().all(|message| message["request"] == "RQ-1"));
    let by_id = ok(&h, "frontend", "get_thread", json!({"thread": asked["id"]})).await;
    assert_eq!(by_id, thread);

    let submitted = ok(
        &h,
        "backend",
        "submit_request_draft",
        json!({
            "id": "RQ-1",
            "cards": cards(),
            "edges": [{"prerequisite": "c1", "dependent": "c2"}],
            "note": "Two steps.",
        }),
    )
    .await;
    assert_eq!(
        submitted,
        json!({"id": "RQ-1", "state": "draft_ready", "version": 1})
    );

    let changes = ok(
        &h,
        "frontend",
        "request_draft_changes",
        json!({"id": "RQ-1", "version": 1, "comment": "Split c1."}),
    )
    .await;
    assert_eq!(
        changes,
        json!({"id": "RQ-1", "state": "changes_requested", "version": 1})
    );

    let released = ok(&h, "backend", "release_request", json!({"id": "RQ-1"})).await;
    assert_eq!(
        released,
        json!({"id": "RQ-1", "state": "changes_requested", "drafter": null})
    );
    ok(
        &h,
        "backend",
        "claim_request",
        json!({"id": "RQ-1", "kind": "bug", "title": "Board is slow"}),
    )
    .await;
    let second = ok(
        &h,
        "backend",
        "submit_request_draft",
        json!({"id": "RQ-1", "cards": cards(), "kind": "feature", "title": "Faster board"}),
    )
    .await;
    assert_eq!(second["version"], 2);

    let edited = ok(
        &h,
        "frontend",
        "edit_request_draft",
        json!({"id": "RQ-1", "cards": cards(), "edges": [{"prerequisite": "c1", "dependent": "c2"}]}),
    )
    .await;
    assert_eq!(
        edited,
        json!({"id": "RQ-1", "state": "draft_ready", "version": 3})
    );

    let first = ok(
        &h,
        "review",
        "get_request",
        json!({"id": "RQ-1", "version": 1}),
    )
    .await;
    assert_eq!(first["draft"]["version"], 1);
    assert_eq!(first["draft"]["note"], "Two steps.");
    assert_eq!(first["kind"], "feature");
    assert_eq!(first["title"], "Faster board");
    assert_eq!(first["versions"], json!([1, 2, 3]));
    assert_eq!(first["thread"], asked["id"]);
    assert_eq!(
        first["attachments"],
        json!([{"position": 1, "name": "run.log", "media_type": "text/plain", "size": 11}])
    );
    assert_eq!(
        first["comments"],
        json!([{"version": 1, "author": "frontend", "body": "Split c1."}])
    );

    let approved = ok(
        &h,
        "frontend",
        "approve_request_draft",
        json!({"id": "RQ-1", "expected_version": 3}),
    )
    .await;
    assert_eq!(
        approved,
        json!({"id": "RQ-1", "state": "approved", "tasks": ["T-2", "T-3"]})
    );
    let latest = ok(&h, "review", "get_request", json!({"id": "RQ-1"})).await;
    assert_eq!(latest["draft"]["version"], 3);
    assert_eq!(latest["tasks"], json!(["T-2", "T-3"]));

    let other = ok(
        &h,
        "review",
        "create_request",
        json!({"body": "Why two boards?"}),
    )
    .await;
    assert_eq!(other["id"], "RQ-2");
    let closed = ok(
        &h,
        "review",
        "close_request",
        json!({"id": "RQ-2", "reason": "Answered in #RQ-1."}),
    )
    .await;
    assert_eq!(closed, json!({"id": "RQ-2", "state": "closed"}));
}

#[tokio::test]
async fn every_request_tool_refuses_with_a_code_and_a_hint() {
    let h = harness().await;
    let task = h.create_task("frontend", "Profile the board").await;
    let work = h.start_work("frontend", &task).await;
    work.write(&[("run.log", "x")]);

    let error = err(
        &h,
        "frontend",
        "create_request",
        json!({"body": "slow", "attachments": ["run.log"]}),
    )
    .await;
    assert_eq!(error["code"], "invalid_request");
    assert!(error["hint"].as_str().unwrap().contains("create_request"));
    let error = err(
        &h,
        "backend",
        "create_request",
        json!({"body": "slow", "attachments": ["run.log"], "ws": work.workspace}),
    )
    .await;
    assert_eq!(error["code"], "not_workspace_owner");
    let error = err(
        &h,
        "frontend",
        "create_request",
        json!({"body": "slow", "attachments": ["../secret"], "ws": work.workspace}),
    )
    .await;
    assert_eq!(error["code"], "invalid_path");
    let error = err(
        &h,
        "frontend",
        "create_request",
        json!({"body": "slow", "attachments": ["absent.log"], "ws": work.workspace}),
    )
    .await;
    assert_eq!(error["code"], "not_found");
    let error = err(
        &h,
        "frontend",
        "create_request",
        json!({"body": "slow", "attachments": vec!["absent.log"; 11], "ws": work.workspace}),
    )
    .await;
    assert_eq!(error["details"]["reason"], "too_many_attachments");

    let error = err(&h, "frontend", "list_requests", json!({"state": "nope"})).await;
    assert_eq!(error["code"], "invalid_request");
    let error = err(&h, "frontend", "get_request", json!({"id": "RQ-9"})).await;
    assert_eq!(error["code"], "request_not_found");
    assert!(error["hint"].as_str().unwrap().contains("list_requests"));

    ok(&h, "frontend", "create_request", json!({"body": "slow"})).await;
    let error = err(
        &h,
        "review",
        "claim_request",
        json!({"id": "RQ-1", "kind": "bug", "title": "Slow"}),
    )
    .await;
    assert_eq!(error["code"], "orchestrator_required");
    assert!(error["hint"].as_str().unwrap().contains("claim_request"));
    let error = err(&h, "review", "release_request", json!({"id": "RQ-1"})).await;
    assert_eq!(error["code"], "drafter_required");

    ok(
        &h,
        "backend",
        "claim_request",
        json!({"id": "RQ-1", "kind": "bug", "title": "Slow"}),
    )
    .await;
    let error = err(
        &h,
        "backend",
        "submit_request_draft",
        json!({"id": "RQ-1", "cards": []}),
    )
    .await;
    assert_eq!(error["code"], "invalid_draft");
    assert_eq!(error["details"]["reason"], "empty");
    for version in [1, 2] {
        let submitted = ok(
            &h,
            "backend",
            "submit_request_draft",
            json!({"id": "RQ-1", "cards": cards()}),
        )
        .await;
        assert_eq!(submitted["version"], version);
    }
    let error = err(
        &h,
        "backend",
        "request_draft_changes",
        json!({"id": "RQ-1", "version": 2, "comment": "more"}),
    )
    .await;
    assert_eq!(error["code"], "requester_required");
    assert!(error["hint"].as_str().unwrap().contains("get_request"));
    let error = err(
        &h,
        "review",
        "edit_request_draft",
        json!({"id": "RQ-1", "cards": cards()}),
    )
    .await;
    assert_eq!(error["code"], "requester_required");
    let error = err(
        &h,
        "frontend",
        "approve_request_draft",
        json!({"id": "RQ-1", "expected_version": 1}),
    )
    .await;
    assert_eq!(error["code"], "stale_version");
    assert_eq!(error["details"], json!({"expected": 1, "latest": 2}));
    // `version` is the alias agents send for `expected_version`, and "v1" is the form results print.
    let error = err(
        &h,
        "frontend",
        "approve_request_draft",
        json!({"id": "RQ-1", "version": "v1"}),
    )
    .await;
    assert_eq!(error["code"], "stale_version");
    assert_eq!(error["details"], json!({"expected": 1, "latest": 2}));
    for wrong in [json!("V2"), json!("2.0"), json!("two")] {
        let error = err(
            &h,
            "frontend",
            "approve_request_draft",
            json!({"id": "RQ-1", "expected_version": wrong}),
        )
        .await;
        assert_eq!(error["code"], "invalid_request", "{wrong}");
        assert_eq!(error["details"]["field"], "expected_version", "{wrong}");
    }
    let read = ok(
        &h,
        "frontend",
        "get_request",
        json!({"id": "RQ-1", "version": "1"}),
    )
    .await;
    assert_eq!(read["draft"]["version"], 1, "{read}");
    ok(
        &h,
        "frontend",
        "approve_request_draft",
        json!({"id": "RQ-1", "expected_version": "2"}),
    )
    .await;
    let error = err(
        &h,
        "frontend",
        "close_request",
        json!({"id": "RQ-1", "reason": "done"}),
    )
    .await;
    assert_eq!(error["code"], "request_not_open");
    assert!(error["hint"].as_str().unwrap().contains("create_request"));
    let error = err(
        &h,
        "review",
        "get_request",
        json!({"id": "RQ-1", "version": 7}),
    )
    .await;
    assert_eq!(error["code"], "not_found");
}

#[tokio::test]
async fn a_clarification_joins_the_request_thread_and_a_reply_keeps_it() {
    let h = harness().await;
    ok(&h, "frontend", "create_request", json!({"body": "slow"})).await;
    let empty = ok(&h, "backend", "get_thread", json!({"request": "RQ-1"})).await;
    assert_eq!(empty, json!({"messages": []}));

    let first = h
        .send_with(
            "backend",
            json!({"to": ["frontend"], "body": "Which board?", "request": "RQ-1"}),
        )
        .await;
    let reply = ok(
        &h,
        "frontend",
        "send_message",
        json!({"to": ["backend"], "body": "Main.", "reply_to": first}),
    )
    .await;
    assert_eq!(reply["thread"], first);
    let inbox = ok(&h, "backend", "get_inbox", json!({})).await;
    let replied = inbox["messages"]
        .as_array()
        .unwrap()
        .iter()
        .find(|message| message["id"] == reply["id"])
        .unwrap();
    assert_eq!(replied["request"], "RQ-1");

    let unrelated = h.send("review", &["frontend"], "other").await;
    let error = err(
        &h,
        "frontend",
        "send_message",
        json!({"to": ["review"], "body": "x", "request": "RQ-1", "reply_to": unrelated}),
    )
    .await;
    assert_eq!(error["code"], "invalid_request");
    assert_eq!(error["details"]["reason"], "request_thread");
    assert!(error["hint"].as_str().unwrap().contains("get_thread"));
    let error = err(
        &h,
        "frontend",
        "send_message",
        json!({"to": ["review"], "body": "x", "request": "RQ-7"}),
    )
    .await;
    assert_eq!(error["code"], "request_not_found");
    let both = ok(
        &h,
        "frontend",
        "get_thread",
        json!({"thread": first, "request": "RQ-1"}),
    )
    .await;
    assert_eq!(both["messages"].as_array().unwrap().len(), 2);
    let error = err(&h, "frontend", "get_thread", json!({"request": "RQ-7"})).await;
    assert_eq!(error["code"], "request_not_found");

    let thread = ok(&h, "review", "get_thread", json!({"request": "RQ-1"})).await;
    assert_eq!(thread["messages"].as_array().unwrap().len(), 2);
    let detail = ok(&h, "review", "get_request", json!({"id": "RQ-1"})).await;
    assert_eq!(detail["thread"], first);
}

#[test]
fn every_input_field_has_a_description() {
    let mut tools = fold_daemon::mcp::tasks::requests::tools();
    assert_eq!(tools.len(), 11);
    tools.extend(fold_daemon::mcp::messages::tools());
    for tool in &tools {
        assert!(tool.description.is_some(), "{}", tool.name);
        let properties = tool
            .input_schema
            .get("properties")
            .and_then(serde_json::Value::as_object)
            .cloned()
            .unwrap_or_default();
        assert!(!properties.contains_key("as"), "{}", tool.name);
        for (field, schema) in &properties {
            let described = schema["description"]
                .as_str()
                .is_some_and(|text| !text.trim().is_empty());
            assert!(described, "{}.{field} has no description", tool.name);
        }
    }
    let send = tools
        .iter()
        .find(|tool| tool.name == "send_message")
        .unwrap();
    let marks = send.input_schema["properties"]["body"]["description"]
        .as_str()
        .unwrap();
    assert!(marks.contains("`#` names a fold item") && marks.contains("`@` names a file"));
    assert!(send.input_schema["properties"].get("request").is_some());
}

#[tokio::test]
async fn a_bad_kind_or_state_filter_names_the_tool_that_lists_requests() {
    let h = harness().await;
    for filter in [json!({"kind": "chore"}), json!({"state": "stuck"})] {
        let error = err(&h, "frontend", "list_requests", filter).await;
        assert_eq!(error["code"], "invalid_request");
        assert!(error["hint"].as_str().unwrap().contains("list_requests"));
        let text = error.to_string();
        assert!(!text.contains("chore") && !text.contains("stuck"), "{text}");
    }
}

#[tokio::test]
async fn list_requests_returns_the_newest_up_to_its_limit() {
    let h = harness().await;
    for body in ["first", "second", "third"] {
        ok(&h, "frontend", "create_request", json!({"body": body})).await;
    }
    let ids = |listed: &Value| -> Vec<String> {
        listed["requests"]
            .as_array()
            .unwrap()
            .iter()
            .map(|request| request["id"].as_str().unwrap().to_owned())
            .collect()
    };
    let two = ok(&h, "backend", "list_requests", json!({"limit": 2})).await;
    assert_eq!(ids(&two), ["RQ-3", "RQ-2"]);
    let none = err(&h, "backend", "list_requests", json!({"limit": 0})).await;
    assert_eq!(none["code"], "invalid_request", "{none}");
    assert_eq!(none["details"]["field"], "limit", "{none}");
    let all = ok(&h, "backend", "list_requests", json!({})).await;
    assert_eq!(ids(&all), ["RQ-3", "RQ-2", "RQ-1"]);
}

#[tokio::test]
async fn a_card_carries_its_kind_and_its_needed_tasks_into_the_approved_task() {
    let h = harness().await;
    let existing = h.create_task("backend", "Sign the provider contract").await;
    ok(
        &h,
        "frontend",
        "create_request",
        json!({"body": "Verify the provider"}),
    )
    .await;
    ok(
        &h,
        "backend",
        "claim_request",
        json!({"id": "RQ-1", "kind": "feature", "title": "Verify the provider"}),
    )
    .await;
    let card = |extra: Value| {
        let mut card = json!({"key": "c1", "title": "Verify the provider", "description": "Check the provider by hand."});
        for (name, value) in extra.as_object().unwrap() {
            card[name] = value.clone();
        }
        json!({"id": "RQ-1", "cards": [card]})
    };

    let unknown = err(
        &h,
        "backend",
        "submit_request_draft",
        card(json!({"needs": ["T-99"]})),
    )
    .await;
    assert_eq!(unknown["code"], "task_not_found");
    let bad_id = err(
        &h,
        "backend",
        "submit_request_draft",
        card(json!({"needs": ["c2"]})),
    )
    .await;
    assert_eq!(bad_id["code"], "invalid_id");
    let bad_kind = err(
        &h,
        "backend",
        "submit_request_draft",
        card(json!({"kind": "later"})),
    )
    .await;
    assert_eq!(bad_kind["code"], "invalid_task_kind");
    let outside = err(
        &h,
        "backend",
        "submit_request_draft",
        card(json!({"kind": "human"})),
    )
    .await;
    assert_eq!(outside["code"], "task_kind_denied");

    ok(
        &h,
        "backend",
        "submit_request_draft",
        card(json!({"kind": "human", "needs": [existing], "label": "backend-work"})),
    )
    .await;
    let read = ok(&h, "frontend", "get_request", json!({"id": "RQ-1"})).await;
    assert_eq!(read["draft"]["cards"][0]["kind"], "human");
    assert_eq!(read["draft"]["cards"][0]["needs"], json!([existing]));

    let approved = ok(
        &h,
        "frontend",
        "approve_request_draft",
        json!({"id": "RQ-1", "expected_version": 1}),
    )
    .await;
    assert_eq!(approved["tasks"], json!(["T-2"]));
    let task = ok(&h, "frontend", "get_task", json!({"id": "T-2"})).await;
    assert_eq!(task["kind"], "human");
    assert_eq!(task["status"], "backlog");
    assert_eq!(task["needs"][0]["id"], json!(existing));
}

#[tokio::test]
async fn a_message_to_an_area_name_reaches_its_lead() {
    let h = harness().await;
    let sent = ok(
        &h,
        "review",
        "send_message",
        json!({"to": ["frontend-work", "frontend"], "body": "Your area?"}),
    )
    .await;
    assert_eq!(sent["recipients"], json!(["frontend"]));
    let unknown = err(
        &h,
        "review",
        "send_message",
        json!({"to": ["mobile-work"], "body": "x"}),
    )
    .await;
    assert_eq!(unknown["code"], "recipient_not_found");
}

#[tokio::test]
async fn get_thread_takes_a_thread_and_a_request_that_name_the_same_thread() {
    let h = harness().await;
    ok(&h, "frontend", "create_request", json!({"body": "slow"})).await;
    let asked = ok(
        &h,
        "backend",
        "send_message",
        json!({"to": ["frontend"], "body": "Which board?", "request": "RQ-1"}),
    )
    .await;
    let by_request = ok(&h, "frontend", "get_thread", json!({"request": "RQ-1"})).await;
    let both = ok(
        &h,
        "frontend",
        "get_thread",
        json!({"thread": asked["id"], "request": "RQ-1"}),
    )
    .await;
    assert_eq!(both, by_request);
    let other = ok(
        &h,
        "backend",
        "send_message",
        json!({"to": ["frontend"], "body": "Unrelated."}),
    )
    .await;
    for request in ["RQ-1", "RQ-7"] {
        let error = err(
            &h,
            "frontend",
            "get_thread",
            json!({"thread": other["id"], "request": request}),
        )
        .await;
        assert_eq!(error["code"], "invalid_request", "{request}");
        assert_eq!(
            error["details"]["reason"], "thread_request_mismatch",
            "{request}"
        );
    }
    let neither = err(&h, "frontend", "get_thread", json!({})).await;
    assert_eq!(neither["code"], "invalid_request");
}

#[tokio::test]
async fn a_second_request_about_the_same_file_lists_the_first() {
    let h = harness().await;
    let first = ok(
        &h,
        "frontend",
        "create_request",
        json!({"body": "Cards jump on reload; see @web/src/board.ts."}),
    )
    .await;
    assert!(first.get("similar").is_none(), "{first}");
    let task = h
        .create_task("frontend", "Count the cards in @web/src/board.ts")
        .await;

    let second = ok(
        &h,
        "backend",
        "create_request",
        json!({"body": "Another bug in (@web/src/board.ts): the counts are wrong"}),
    )
    .await;
    assert_eq!(second["id"], "RQ-2", "the request is still created");
    assert_eq!(
        second["similar"],
        json!([
            {"id": task, "title": "Count the cards in @web/src/board.ts", "status": "todo", "shared": ["@web/src/board.ts"]},
            {"id": "RQ-1", "title": "Cards jump on reload; see @web/src/board.ts.", "state": "open", "shared": ["@web/src/board.ts"]},
        ])
    );
    assert!(second.get("flaky").is_none(), "{second}");
}

#[tokio::test]
async fn an_unrelated_or_closed_request_is_not_listed() {
    let h = harness().await;
    ok(
        &h,
        "frontend",
        "create_request",
        json!({"body": "The board test fails when the cards reload @web/src/board.ts"}),
    )
    .await;
    let unrelated = ok(
        &h,
        "backend",
        "create_request",
        json!({"body": "The login page test needs a dark theme toggle"}),
    )
    .await;
    assert_eq!(
        unrelated,
        json!({"id": "RQ-2", "state": "open", "attachments": 0, "area": "backend-work"}),
        "an unrelated request has neither similar nor flaky"
    );

    ok(
        &h,
        "frontend",
        "close_request",
        json!({"id": "RQ-1", "reason": "Not needed."}),
    )
    .await;
    let after_close = ok(
        &h,
        "backend",
        "create_request",
        json!({"body": "Same as before in @web/src/board.ts"}),
    )
    .await;
    assert!(after_close.get("similar").is_none(), "{after_close}");
}
