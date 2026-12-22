use std::collections::BTreeMap;

use fold_core::agent_changes::may_write_files;
use fold_core::context_size::CacheWrites;
use fold_core::cost::{Tokens, TurnModel};
use fold_core::layout::MCP_SERVER_NAME;
use fold_core::recovery::turn_stop;
use fold_core::stall::CallKind;
use fold_core::turn_errors;
use fold_core::turn_waits::{TurnWait, is_refused_login, turn_wait};
use fold_store::agents::TurnTotals;

use crate::services::agents::claude::{
    CanUseTool, ClaudeMessage, ContentBlock, ControlRequest, ControlResponseBody, IncomingRequest,
    ModelUsage, PERMISSION_MODE, ResultMessage, SystemMessage, Usage, UserContent,
};

mod events;
pub(super) mod omp;

use events::Step;
pub(super) use events::{Activity, RowChange, ToolEvent, TurnError};

/// A line has one public step, but may contain several tool calls, including ones after a text block.
#[derive(Debug)]
pub(super) struct LineEffect {
    pub step: Step,
    pub activity: Activity,
    pub change: RowChange,
    pub request: Option<Request>,
    /// A user frame of the session's own loop, such as a tool result: the model's next request in the turn carries the user lines that Claude Code queued until then.
    pub input: bool,
}

impl LineEffect {
    fn new(step: Step) -> Self {
        Self {
            step,
            activity: Activity::Output,
            change: RowChange::None,
            request: None,
            input: false,
        }
    }
}

#[derive(Debug)]
pub(super) enum Request {
    Permission(ToolRequest),
    Unsupported(String),
}

/// A `can_use_tool` request and the id its answer must carry.
#[derive(Debug, Clone, PartialEq)]
pub(super) struct ToolRequest {
    pub request_id: String,
    pub call: Box<CanUseTool>,
}

/// The last error of a turn whose result names none.
const NO_ERROR_TEXT: &str = "Claude Code ended the turn in an error without a message";

/// A result without the error flag can signal a wait only when the turn reached no model. Its usage counts this turn alone, unlike the running cost and `modelUsage`.
fn result_error(result: &ResultMessage) -> Option<TurnError> {
    let reached_model = result.usage.output_tokens != 0 || context(&result.usage) != 0;
    if !result.is_error && reached_model {
        return None;
    }
    let text = result
        .result
        .as_deref()
        .and_then(turn_errors::error_text)
        .or_else(|| turn_errors::error_text(&result.errors.join("\n")))
        .unwrap_or_else(|| NO_ERROR_TEXT.to_owned());
    // A structured login refusal outranks any wording in the result.
    let wait = if is_refused_login(result.api_error_status, result.api_error_type.as_deref()) {
        Some(TurnWait::Login)
    } else {
        turn_wait(&text)
    };
    let stop = wait.is_none().then(|| turn_stop(&text)).flatten();
    (result.is_error || wait.is_some()).then_some(TurnError {
        text,
        reached_model,
        wait,
        stop,
    })
}

/// Whether Claude Code reported a permission mode in which the worker's calls wait for a person: any mode but [`PERMISSION_MODE`] and `plan`, which the worker enters itself with `EnterPlanMode` and leaves with `ExitPlanMode`. A report without a mode says nothing.
fn other_permission_mode(mode: Option<&str>) -> bool {
    mode.is_some_and(|mode| mode != PERMISSION_MODE && mode != "plan")
}

/// The effect of one line of a Claude Code process. `checks_mode` is whether a reported permission mode other than auto fails the process: true for a worker fold starts apart from the project folder, false for the supervised main, the person's own conversation, whose permission questions reach the person.
pub(super) fn effect_of(message: ClaudeMessage, checks_mode: bool) -> LineEffect {
    let plain = |kind| LineEffect::new(Step::kind(kind));
    match message {
        ClaudeMessage::System(SystemMessage::Init(init)) => {
            // A pending server can still connect during the turn. No entry means fold configured none.
            let failed = init
                .mcp_servers
                .iter()
                .any(|server| server.name == MCP_SERVER_NAME && server.status == "failed");
            LineEffect {
                change: if failed {
                    RowChange::RegistrationFailed
                } else if checks_mode && other_permission_mode(init.permission_mode.as_deref()) {
                    RowChange::PermissionMode
                } else {
                    RowChange::TurnStarted {
                        model: Some(init.model).filter(|model| real_model(model).is_some()),
                    }
                },
                ..plain("init")
            }
        }
        ClaudeMessage::System(SystemMessage::PermissionDenied(denied)) => LineEffect::new(Step {
            kind: "permission_denied",
            tool: Some(denied.tool_name),
            text_length: None,
        }),
        ClaudeMessage::System(_) => plain("system"),
        ClaudeMessage::Assistant(assistant) => {
            let message = assistant.message;
            let step = message
                .content
                .first()
                .map_or_else(|| Step::kind("assistant"), block_step);
            let made_up = message
                .model
                .as_deref()
                .is_some_and(|model| real_model(model).is_none());
            let change = match message.usage {
                Some(usage) if !made_up && assistant.parent_tool_use_id.is_none() => {
                    RowChange::Context {
                        tokens: context(&usage),
                        model: message.model,
                    }
                }
                _ => RowChange::None,
            };
            let calls = message.content.into_iter().filter_map(|block| match block {
                ContentBlock::ToolUse { id, name, .. } => Some(ToolEvent::Opened {
                    id,
                    kind: CallKind::of(&name),
                    may_write: may_write_files(&name),
                }),
                _ => None,
            });
            LineEffect {
                activity: tools(assistant.parent_tool_use_id.is_some(), calls),
                change,
                ..LineEffect::new(step)
            }
        }
        ClaudeMessage::User(user) => {
            let input = user.parent_tool_use_id.is_none();
            let UserContent::Blocks(blocks) = user.message.content else {
                return LineEffect {
                    input,
                    ..plain("user")
                };
            };
            let step = blocks
                .first()
                .map_or_else(|| Step::kind("user"), block_step);
            let calls = blocks.into_iter().filter_map(|block| match block {
                ContentBlock::ToolResult { tool_use_id, .. } => {
                    Some(ToolEvent::Closed { id: tool_use_id })
                }
                _ => None,
            });
            LineEffect {
                activity: tools(!input, calls),
                input,
                ..LineEffect::new(step)
            }
        }
        ClaudeMessage::StreamEvent(_) => plain("stream"),
        ClaudeMessage::Result(result) => {
            let error = result_error(&result);
            let totals = TurnTotals {
                reported_micro_usd: micro_usd(result.total_cost_usd.unwrap_or_default()),
                cost_reported: result.total_cost_usd.is_some_and(|cost| cost >= 0.0),
                baseline_micro_usd: None,
                tokens_reported: result.usage.reported,
                models: result
                    .model_usage_since_last_result
                    .as_ref()
                    .and_then(turn_models)
                    .unwrap_or_default(),
                thinking_tokens: result.usage.thinking_tokens,
                input_tokens: result.usage.input_tokens,
                output_tokens: result.usage.output_tokens,
                cache_read_tokens: result.usage.cache_read_input_tokens,
                cache_write_tokens: result.usage.cache_creation_input_tokens,
                cache_writes: result
                    .usage
                    .cache_creation
                    .filter(|_| result.usage.reported)
                    .and_then(|split| {
                        CacheWrites::of(
                            split.ephemeral_5m_input_tokens,
                            split.ephemeral_1h_input_tokens,
                            result.usage.cache_creation_input_tokens,
                        )
                    }),
                failed: error.is_some(),
                waited: error.as_ref().is_some_and(|error| error.wait.is_some()),
                ..TurnTotals::default()
            };
            LineEffect {
                step: Step {
                    kind: if result.is_error {
                        "result_error"
                    } else {
                        "result"
                    },
                    tool: None,
                    text_length: result.result.as_ref().map(String::len),
                },
                activity: Activity::Settled,
                change: RowChange::TurnEnded {
                    totals: Box::new(totals),
                    windows: result
                        .model_usage
                        .into_iter()
                        .filter(|(model, _)| real_model(model).is_some())
                        .map(|(model, usage)| (model, usage.context_window))
                        .collect(),
                    error: error.map(Box::new),
                    context: None,
                    opening: None,
                },
                request: None,
                input: false,
            }
        }
        ClaudeMessage::ControlRequest(ControlRequest {
            request_id,
            request,
        }) => match request {
            IncomingRequest::CanUseTool(call) => {
                let step = Step {
                    kind: "permission_request",
                    tool: Some(call.tool_name.clone()),
                    text_length: None,
                };
                LineEffect {
                    request: Some(Request::Permission(ToolRequest { request_id, call })),
                    ..LineEffect::new(step)
                }
            }
            IncomingRequest::Other => LineEffect {
                request: Some(Request::Unsupported(request_id)),
                ..plain("control_request")
            },
        },
        ClaudeMessage::ControlResponse(control) => {
            // Only the answer to `initialize` names the mode.
            let mode = match &control.response {
                ControlResponseBody::Success { response, .. } => {
                    response["current_permission_mode"].as_str()
                }
                _ => None,
            };
            LineEffect {
                change: if checks_mode && other_permission_mode(mode) {
                    RowChange::PermissionMode
                } else {
                    RowChange::None
                },
                ..plain("control_response")
            }
        }
        ClaudeMessage::Other => plain("other"),
    }
}

fn tools(nested: bool, calls: impl Iterator<Item = ToolEvent>) -> Activity {
    let calls: Vec<_> = calls.collect();
    if calls.is_empty() {
        Activity::Output
    } else {
        Activity::Tools { nested, calls }
    }
}

/// Claude Code labels messages without a model request `<synthetic>`. Never store that label as a model for a later start.
fn real_model(model: &str) -> Option<&str> {
    (!model.is_empty() && !model.starts_with('<')).then_some(model)
}

fn block_step(block: &ContentBlock) -> Step {
    match block {
        ContentBlock::Text { text } => Step {
            kind: "text",
            tool: None,
            text_length: Some(text.len()),
        },
        ContentBlock::Thinking { .. } => Step::kind("thinking"),
        ContentBlock::ToolUse { name, .. } => Step {
            kind: "tool_use",
            tool: Some(name.clone()),
            text_length: None,
        },
        ContentBlock::ToolResult { .. } => Step::kind("tool_result"),
        ContentBlock::Other => Step::kind("other"),
    }
}

fn context(usage: &Usage) -> u64 {
    usage
        .input_tokens
        .saturating_add(usage.cache_creation_input_tokens)
        .saturating_add(usage.cache_read_input_tokens)
}

/// Each real model's own counts and dollars since the process's previous result; `None` when any entry lacks one of them, so a partial split is never stored.
fn turn_models(since: &BTreeMap<String, ModelUsage>) -> Option<Vec<TurnModel>> {
    since
        .iter()
        .filter(|(model, _)| real_model(model).is_some())
        .map(|(model, usage)| {
            let cost = usage
                .cost_usd
                .filter(|cost| cost.is_finite() && *cost >= 0.0)?;
            Some(TurnModel {
                model: model.clone(),
                cost_micro_usd: micro_usd(cost),
                tokens: Tokens {
                    input: usage.input_tokens?,
                    output: usage.output_tokens?,
                    cache_read: usage.cache_read_input_tokens?,
                    cache_write: usage.cache_creation_input_tokens?,
                },
                thinking_tokens: usage.thinking_tokens,
            })
        })
        .collect()
}

/// Dollars as whole millionths, the unit of `worker_processes.cost_micro_usd`.
fn micro_usd(dollars: f64) -> u64 {
    let micro = (dollars * 1_000_000.0).round();
    if micro.is_finite() && micro > 0.0 {
        // The value is finite, positive and rounded, so the conversion only saturates.
        micro as u64
    } else {
        0
    }
}

#[cfg(test)]
mod tests {
    use std::path::Path;

    use serde_json::json;

    use super::*;

    fn effect_of(message: ClaudeMessage) -> LineEffect {
        super::effect_of(message, true)
    }

    fn lines(name: &str) -> Vec<ClaudeMessage> {
        let path = Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("tests/fixtures/claude")
            .join(format!("{name}.jsonl"));
        std::fs::read_to_string(path)
            .unwrap()
            .lines()
            .map(|line| ClaudeMessage::parse(line).unwrap())
            .collect()
    }

    fn effects(name: &str) -> Vec<LineEffect> {
        lines(name).into_iter().map(effect_of).collect()
    }

    #[test]
    fn a_worker_that_reports_another_permission_mode_than_auto_is_caught_at_init_and_initialize() {
        let init = |mode: &str| {
            effect_of(
                ClaudeMessage::parse(&format!(
                    r#"{{"type":"system","subtype":"init","session_id":"s","model":"claude-haiku-5-5"{mode}}}"#
                ))
                .unwrap(),
            )
            .change
        };
        assert_eq!(
            init(r#","permissionMode":"default""#),
            RowChange::PermissionMode
        );
        assert_eq!(
            init(r#","permissionMode":"acceptEdits""#),
            RowChange::PermissionMode
        );
        assert!(matches!(
            init(r#","permissionMode":"auto""#),
            RowChange::TurnStarted { .. }
        ));
        assert!(
            matches!(init(""), RowChange::TurnStarted { .. }),
            "no mode says nothing"
        );
        assert!(
            matches!(
                init(r#","permissionMode":"plan""#),
                RowChange::TurnStarted { .. }
            ),
            "a worker enters plan mode itself"
        );
        let main = super::effect_of(
            ClaudeMessage::parse(r#"{"type":"system","subtype":"init","session_id":"s","model":"claude-haiku-5-5","permissionMode":"default"}"#).unwrap(),
            false,
        );
        assert!(
            matches!(main.change, RowChange::TurnStarted { .. }),
            "the supervised main is never failed for its mode"
        );
        let main_answer = super::effect_of(
            ClaudeMessage::parse(r#"{"type":"control_response","response":{"subtype":"success","request_id":"fold-1","response":{"current_permission_mode":"default"}}}"#).unwrap(),
            false,
        );
        assert_eq!(main_answer.change, RowChange::None);
        let answer = |response: &str| {
            effect_of(
                ClaudeMessage::parse(&format!(
                    r#"{{"type":"control_response","response":{{"subtype":"success","request_id":"fold-1","response":{response}}}}}"#
                ))
                .unwrap(),
            )
            .change
        };
        assert_eq!(
            answer(r#"{"current_permission_mode":"default"}"#),
            RowChange::PermissionMode
        );
        assert_eq!(
            answer(r#"{"current_permission_mode":"auto"}"#),
            RowChange::None
        );
        assert_eq!(answer(r#"{"still_queued":[]}"#), RowChange::None);
        assert!(
            effects("init")
                .iter()
                .all(|effect| effect.change != RowChange::PermissionMode),
            "the recorded session runs in auto mode"
        );
    }

    #[test]
    fn only_an_init_whose_fold_server_failed_counts_as_unreachable() {
        let fold_unreachable = |effect: &LineEffect| effect.change == RowChange::RegistrationFailed;
        let failed: Vec<bool> = effects("mcp_failed").iter().map(fold_unreachable).collect();
        assert_eq!(failed, [false, false, false, true]);
        assert!(!effects("init").iter().any(fold_unreachable));
        let init = |servers: &str| {
            effect_of(ClaudeMessage::parse(&format!(
                r#"{{"type":"system","subtype":"init","session_id":"s","mcp_servers":{servers}}}"#
            ))
            .unwrap())
        };
        assert!(!fold_unreachable(&init("[]")));
        assert!(!fold_unreachable(&init(
            r#"[{"name":"fold","status":"pending"}]"#
        )));
        assert!(!fold_unreachable(&init(
            r#"[{"name":"pencil","status":"failed"},{"name":"fold","status":"connected"}]"#
        )));
        assert!(fold_unreachable(&init(
            r#"[{"name":"pencil","status":"connected"},{"name":"fold","status":"failed"}]"#
        )));
    }

    #[test]
    fn a_turn_reports_its_steps_its_context_and_its_end() {
        let all = effects("init")
            .into_iter()
            .chain(effects("result"))
            .collect::<Vec<_>>();
        assert!(all.iter().any(|effect| matches!(
            &effect.change,
            RowChange::TurnStarted { model: Some(model) } if !model.is_empty()
        )));
        assert!(
            all.iter().any(|effect| matches!(
                &effect.change,
                RowChange::Context { tokens, model: Some(model) } if *tokens > 0 && model == "claude-haiku-5-5"
            ))
        );
        let text = all
            .iter()
            .find(|effect| effect.step.kind == "text")
            .unwrap();
        assert_eq!(text.step.text_length, Some("ok heron".len()));
        let end = all
            .iter()
            .find_map(|effect| match &effect.change {
                RowChange::TurnEnded { totals, .. } => Some(totals),
                _ => None,
            })
            .unwrap();
        assert!(end.reported_micro_usd > 0);
        assert!(end.cache_read_tokens > 0);
        assert!(all.iter().all(|effect| effect.request.is_none()));
        assert!(all.iter().any(|effect| effect.step.kind == "system"));
        assert!(all.iter().any(|effect| effect.step.kind == "thinking"));
        assert!(
            all.iter()
                .any(|effect| effect.step.kind == "control_response")
        );
        assert!(all.iter().any(|effect| effect.step.kind == "other"));
    }

    #[test]
    fn a_tool_call_names_the_tool_and_never_its_input() {
        let all = effects("tool_call");
        let call = all
            .iter()
            .find(|effect| effect.step.kind == "tool_use")
            .unwrap();
        assert_eq!(call.step.tool.as_deref(), Some("Read"));
        let data = call.step.data("web-worker");
        assert_eq!(
            data,
            json!({"agent": "web-worker", "step": "tool_use", "tool": "Read"})
        );
        assert!(all.iter().any(|effect| effect.step.kind == "tool_result"));
    }

    #[test]
    fn a_permission_question_waits_for_an_answer() {
        let all = effects("permission_request");
        let asked = all
            .iter()
            .find(|effect| effect.step.kind == "permission_request")
            .unwrap();
        assert_eq!(asked.step.tool.as_deref(), Some("Bash"));
        let Some(Request::Permission(request)) = &asked.request else {
            panic!("a permission question must wait for an answer");
        };
        assert_eq!(request.request_id, "00000000-0000-4000-8000-000000000103");
        assert_eq!(request.call.input["command"], "echo fold-probe-allow");
        assert!(
            all.iter()
                .filter(|effect| effect.step.kind != "permission_request")
                .all(|effect| !matches!(effect.request, Some(Request::Permission(_))))
        );
        let denied = effects("denied_by_rule");
        assert!(
            denied
                .iter()
                .any(|effect| effect.step.kind == "permission_denied")
        );
        let unknown = effect_of(
            ClaudeMessage::parse(
                r#"{"type":"control_request","request_id":"r1","request":{"subtype":"mcp_message"}}"#,
            )
            .unwrap(),
        );
        assert!(matches!(
            unknown.request,
            Some(Request::Unsupported(id)) if id == "r1"
        ));
    }

    #[test]
    fn an_interrupted_turn_ends_in_an_error_result() {
        let all = effects("interrupt");
        assert!(all.iter().any(|effect| effect.step.kind == "result_error"));
        let text = effect_of(
            ClaudeMessage::parse(r#"{"type":"user","message":{"content":"go on"}}"#).unwrap(),
        );
        assert_eq!(text.step.kind, "user");
        let empty = effect_of(
            ClaudeMessage::parse(r#"{"type":"assistant","message":{"content":[]}}"#).unwrap(),
        );
        assert_eq!(empty.step.kind, "assistant");
        assert_eq!(empty.change, RowChange::None);
        let blocks =
            effect_of(ClaudeMessage::parse(r#"{"type":"user","message":{"content":[]}}"#).unwrap());
        assert_eq!(blocks.step.kind, "user");
        let stream = effect_of(
            ClaudeMessage::parse(r#"{"type":"stream_event","event":{"type":"message_stop"}}"#)
                .unwrap(),
        );
        assert_eq!(stream.step.kind, "stream");
        let other_block = effect_of(
            ClaudeMessage::parse(
                r#"{"type":"assistant","message":{"content":[{"type":"image"}]}}"#,
            )
            .unwrap(),
        );
        assert_eq!(other_block.step.kind, "other");
    }

    /// The result Claude Code 2.1.3xx printed for a check turn with an invalid token, with fixed ids.
    fn refused_result() -> String {
        std::fs::read_to_string(
            std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
                .join("tests/fixtures/claude/login_refused_result.json"),
        )
        .unwrap()
    }

    #[test]
    fn a_result_whose_fields_name_a_refused_login_waits_for_a_working_login() {
        let recorded = effect_of(ClaudeMessage::parse(refused_result().trim()).unwrap());
        assert_eq!(
            turn_error_of(&[recorded]),
            Some(Some(TurnError {
                text: "Failed to authenticate. API Error: 401 OAuth access token is invalid."
                    .to_owned(),
                reached_model: false,
                wait: Some(TurnWait::Login),
                stop: None,
            }))
        );
        let unknown_words = effect_of(
            ClaudeMessage::parse(
                r#"{"type":"result","subtype":"success","is_error":true,"session_id":"s","result":"Some new wording","api_error_status":401,"usage":{"input_tokens":0,"output_tokens":0}}"#,
            )
            .unwrap(),
        );
        assert_eq!(
            turn_error_of(&[unknown_words]).flatten().unwrap().wait,
            Some(TurnWait::Login),
            "the fields outrank the text"
        );
        let typed = effect_of(
            ClaudeMessage::parse(
                r#"{"type":"result","subtype":"success","is_error":true,"session_id":"s","result":"x","api_error_type":"authentication_error","usage":{"input_tokens":0,"output_tokens":0}}"#,
            )
            .unwrap(),
        );
        assert_eq!(
            turn_error_of(&[typed]).flatten().unwrap().wait,
            Some(TurnWait::Login)
        );
        let forbidden = effect_of(
            ClaudeMessage::parse(
                r#"{"type":"result","subtype":"success","is_error":true,"session_id":"s","result":"API Error: 403 forbidden","api_error_status":403,"api_error_type":"permission_error","usage":{"input_tokens":0,"output_tokens":0}}"#,
            )
            .unwrap(),
        );
        assert_eq!(turn_error_of(&[forbidden]).flatten().unwrap().wait, None);
        let midway = effect_of(
            ClaudeMessage::parse(
                r#"{"type":"result","subtype":"success","is_error":true,"session_id":"s","result":"Some new wording","api_error_status":401,"usage":{"input_tokens":120,"output_tokens":30}}"#,
            )
            .unwrap(),
        );
        let error = turn_error_of(&[midway]).flatten().unwrap();
        assert_eq!(
            (error.wait, error.reached_model),
            (Some(TurnWait::Login), true),
            "a login refused after the turn reached the model waits too"
        );
    }

    fn turn_error_of(effects: &[LineEffect]) -> Option<Option<TurnError>> {
        effects.iter().find_map(|effect| match &effect.change {
            RowChange::TurnEnded { error, .. } => Some(error.as_deref().cloned()),
            _ => None,
        })
    }

    #[test]
    fn an_error_result_keeps_claude_codes_text_and_whether_the_turn_reached_the_model() {
        assert_eq!(
            turn_error_of(&effects("error_result")),
            Some(Some(TurnError {
                text: "No conversation found with session ID: 00000000-0000-4000-8000-000000000074"
                    .to_owned(),
                reached_model: false,
                wait: None,
                stop: None,
            }))
        );
        assert_eq!(turn_error_of(&effects("result")), Some(None));
        let interrupted = turn_error_of(&effects("interrupt")).flatten().unwrap();
        assert!(
            !interrupted.reached_model,
            "an interrupted turn reports no tokens of its own"
        );
        let result = |line: &str| turn_error_of(&[effect_of(ClaudeMessage::parse(line).unwrap())]);
        assert_eq!(
            result(
                r#"{"type":"result","subtype":"success","is_error":true,"session_id":"s","result":"\u001b[31mNo access\u001b[0m","errors":["other"],"usage":{"output_tokens":5}}"#
            ),
            Some(Some(TurnError {
                text: "No access".to_owned(),
                reached_model: true,
                wait: None,
                stop: None,
            }))
        );
        assert_eq!(
            result(
                r#"{"type":"result","subtype":"error_max_turns","is_error":true,"session_id":"s","result":" ","errors":["first","second"]}"#
            ),
            Some(Some(TurnError {
                text: "first\nsecond".to_owned(),
                reached_model: false,
                wait: None,
                stop: None,
            }))
        );
        assert_eq!(
            result(
                r#"{"type":"result","subtype":"error_during_execution","is_error":true,"session_id":"s"}"#
            ),
            Some(Some(TurnError {
                text: NO_ERROR_TEXT.to_owned(),
                reached_model: false,
                wait: None,
                stop: None,
            }))
        );
    }

    #[test]
    fn a_turn_that_ends_for_the_network_or_a_usage_limit_waits() {
        let network = turn_error_of(&effects("network_error")).flatten().unwrap();
        assert_eq!(network.wait, Some(TurnWait::Network));
        assert!(!network.reached_model);
        let limit = turn_error_of(&effects("usage_limit")).flatten().unwrap();
        assert_eq!(
            limit.wait,
            Some(TurnWait::UsageLimit {
                kind: fold_core::turn_waits::LimitKind::Session,
                reset: Some("1:50am (Asia/Tokyo)".to_owned()),
                resets_at: None,
            })
        );
        let result = |line: &str| turn_error_of(&[effect_of(ClaudeMessage::parse(line).unwrap())]);
        for (text, stop) in [
            (
                "You've hit your monthly spend limit · Run /usage-credits to raise it",
                fold_core::recovery::TurnStop::CostCap,
            ),
            (
                "Prompt is too long",
                fold_core::recovery::TurnStop::ContextExhausted,
            ),
        ] {
            let line = json!({"type":"result","subtype":"success","is_error":true,"session_id":"s","result":text}).to_string();
            let error = result(&line).flatten().unwrap();
            assert_eq!(
                (error.wait, error.stop),
                (None, Some(stop)),
                "a spend limit or a full context is no usage limit: {text}"
            );
        }
        let unmarked = result(
            r#"{"type":"result","subtype":"success","is_error":false,"session_id":"s","result":"You've hit your weekly limit · resets Mon 12:00am"}"#,
        );
        assert!(
            matches!(
                &unmarked,
                Some(Some(TurnError {
                    wait: Some(TurnWait::UsageLimit { .. }),
                    ..
                }))
            ),
            "a result not marked as an error that reached no model still waits: {unmarked:?}"
        );
        assert_eq!(
            result(
                r#"{"type":"result","subtype":"success","is_error":false,"session_id":"s","result":"You've hit your weekly limit","usage":{"output_tokens":3}}"#
            ),
            Some(None),
            "a turn that ended well and only says the words is no wait"
        );
        let midway = result(
            r#"{"type":"result","subtype":"success","is_error":true,"session_id":"s","result":"API Error: Can't reach the API server","usage":{"output_tokens":40}}"#,
        )
        .flatten()
        .unwrap();
        assert_eq!(
            (midway.wait, midway.reached_model),
            (Some(TurnWait::Network), true),
            "a turn the network cut after some work waits too"
        );
    }

    #[test]
    fn a_stop_comes_only_from_claude_codes_error_and_never_from_the_models_words() {
        let result =
            |line: String| turn_error_of(&[effect_of(ClaudeMessage::parse(&line).unwrap())]);
        let line = |is_error: bool, text: &str, output: u64| {
            json!({"type":"result","subtype":"success","is_error":is_error,"session_id":"s","result":text,"usage":{"output_tokens":output}}).to_string()
        };
        for text in [
            "Prompt is too long: the agent wrote this as its answer",
            "You've hit your monthly spend limit, as the docs say",
        ] {
            assert_eq!(
                result(line(false, text, 40)),
                Some(None),
                "an answer of the model is no error: {text}"
            );
            assert_eq!(
                result(line(false, text, 0)),
                Some(None),
                "a result without the error flag never stops a turn: {text}"
            );
        }
        for text in [
            "The tool failed\nPrompt is too long",
            "The reviewer said: Prompt is too long",
            "Note: You've hit your monthly spend limit",
        ] {
            let error = result(line(true, text, 0)).flatten().unwrap();
            assert_eq!(
                error.stop, None,
                "only the start of the error's first line counts: {text}"
            );
        }
    }

    #[test]
    fn a_model_claude_code_made_up_is_never_reported() {
        let all = effects("synthetic_error");
        let changes: Vec<&RowChange> = all.iter().map(|effect| &effect.change).collect();
        assert_eq!(
            changes[..2],
            [
                &RowChange::TurnStarted {
                    model: Some("claude-haiku-5-5".to_owned())
                },
                &RowChange::None,
            ],
            "the synthetic message neither names the model nor sizes the context"
        );
        assert_eq!(
            turn_error_of(&all),
            Some(Some(TurnError {
                text: "Not logged in · Please run /login".to_owned(),
                reached_model: false,
                wait: Some(TurnWait::Login),
                stop: None,
            }))
        );
        let init = effect_of(
            ClaudeMessage::parse(
                r#"{"type":"system","subtype":"init","session_id":"s","model":"<synthetic>"}"#,
            )
            .unwrap(),
        );
        assert_eq!(init.change, RowChange::TurnStarted { model: None });
        let windows = effect_of(
            ClaudeMessage::parse(
                r#"{"type":"result","subtype":"success","is_error":true,"session_id":"s","modelUsage":{"<synthetic>":{"contextWindow":5},"opus":{"contextWindow":9}}}"#,
            )
            .unwrap(),
        );
        assert!(matches!(
            windows.change,
            RowChange::TurnEnded { ref windows, .. } if windows == &[("opus".to_owned(), 9)]
        ));
        assert_eq!(real_model("opus"), Some("opus"));
        assert_eq!(real_model("<synthetic>"), None);
        assert_eq!(real_model(""), None);
    }

    #[test]
    fn dollars_become_micro_dollars() {
        assert_eq!(micro_usd(0.00297035), 2970);
        assert_eq!(micro_usd(0.0), 0);
        assert_eq!(micro_usd(-1.0), 0);
        assert_eq!(micro_usd(f64::NAN), 0);
    }
}
