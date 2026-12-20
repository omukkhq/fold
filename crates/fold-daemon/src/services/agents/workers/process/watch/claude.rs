use super::super::resume::session_signal;
use fold_core::cost::{HelperUsage, helper_total};

use crate::services::agents::claude::{ClaudeMessage, measurement::TurnUsage};
use crate::services::agents::workers::output::{LineEffect, RowChange, effect_of};

pub(super) fn decode(
    line: &str,
    resumed: bool,
    usage: &mut TurnUsage,
) -> Result<(Option<bool>, LineEffect), serde_json::Error> {
    let message = ClaudeMessage::parse(line)?;
    let session = session_signal(&message, resumed);
    let helpers = usage.observe(&message);
    let mut output = effect_of(message);
    // A frame with no counts is no request the model answered.
    if let RowChange::Context { tokens, .. } = &output.change
        && *tokens > 0
    {
        usage.request(*tokens);
    }
    // A missing session ends the stream's calls but ran no turn to account for.
    if session == Some(false) {
        usage.take_context();
        output.change = RowChange::None;
    } else if let RowChange::TurnEnded { totals, .. } = &mut output.change {
        totals.context = usage.take_context();
        totals.advisor = helpers.advisor.as_deref().and_then(helper_total);
        totals.advisor_models = helpers.advisor.unwrap_or_default();
        // Subagent tokens cannot be attributed to the turn, so only its requests by model are kept. A turn that provably ran no subagent records zero, which tells it apart from a turn whose subagents are unknown.
        totals.subagent = helpers
            .subagent
            .as_ref()
            .filter(|models| models.is_empty())
            .map(|_| HelperUsage::default());
        totals.subagent_models = helpers.subagent.unwrap_or_default();
        totals.model_calls = helpers.model_calls;
    }
    Ok((session, output))
}

#[cfg(test)]
mod tests {
    use fold_core::cost::{HelperModel, HelperUsage, Tokens, TurnModel};
    use fold_core::stall::CallKind;
    use fold_core::turn_waits::TurnWait;
    use fold_store::agents::TurnTotals;
    use serde_json::json;

    use super::*;
    use crate::services::agents::workers::output::{Activity, ToolEvent};

    #[test]
    fn lost_sessions_settle_without_charging_a_turn_but_interrupts_count() {
        let lost = r#"{"type":"result","subtype":"error_during_execution","session_id":"s","num_turns":0,"is_error":true}"#;
        let mut usage = TurnUsage::default();
        let (session, output) = decode(lost, true, &mut usage).unwrap();
        assert_eq!(session, Some(false));
        assert_eq!(output.activity, Activity::Settled);
        assert_eq!(output.change, RowChange::None);
        let (session, fresh) = decode(lost, false, &mut usage).unwrap();
        assert_eq!(session, Some(true));
        assert!(matches!(fresh.change, RowChange::TurnEnded { .. }));

        let interrupted = r#"{"type":"result","subtype":"error_during_execution","session_id":"s","num_turns":1,"is_error":true,"total_cost_usd":0.00613}"#;
        let (session, output) = decode(interrupted, true, &mut usage).unwrap();
        assert_eq!(session, Some(true));
        assert_eq!(output.activity, Activity::Settled);
        let RowChange::TurnEnded { totals, .. } = output.change else {
            panic!("the interrupted turn must end");
        };
        assert_eq!(
            *totals,
            TurnTotals {
                reported_micro_usd: 6130,
                cost_reported: true,
                failed: true,
                ..TurnTotals::default()
            }
        );
    }

    #[test]
    fn a_partial_turn_can_wait_without_losing_its_usage() {
        let line = r#"{"type":"result","subtype":"success","session_id":"s","num_turns":1,"is_error":true,"result":"API Error: Can't reach the API server","total_cost_usd":0.00297035,"usage":{"input_tokens":8,"output_tokens":2,"cache_read_input_tokens":55,"cache_creation_input_tokens":12}}"#;
        let (_, output) = decode(line, true, &mut TurnUsage::default()).unwrap();
        let RowChange::TurnEnded { totals, error, .. } = output.change else {
            panic!("the wait must end this turn");
        };
        assert_eq!(error.unwrap().wait, Some(TurnWait::Network));
        assert_eq!(
            *totals,
            TurnTotals {
                reported_micro_usd: 2970,
                cost_reported: true,
                tokens_reported: true,
                input_tokens: 8,
                output_tokens: 2,
                cache_read_tokens: 55,
                cache_write_tokens: 12,
                failed: true,
                waited: true,
                ..TurnTotals::default()
            }
        );
    }

    #[test]
    fn a_model_session_total_is_not_a_turn_or_advisor_total() {
        let mut usage = TurnUsage::default();
        let assistant = r#"{"type":"assistant","message":{"id":"m","model":"unpriced","usage":{"output_tokens":1}}}"#;
        for _ in 0..2 {
            decode(assistant, true, &mut usage).unwrap();
        }
        let line = r#"{"type":"result","subtype":"success","session_id":"s","num_turns":1,"is_error":false,"total_cost_usd":2.4,
            "usage":{"input_tokens":2,"output_tokens":10,"cache_read_input_tokens":6,"cache_creation_input_tokens":0,"iterations":[
                {"type":"message","input_tokens":2,"output_tokens":10,"cache_read_input_tokens":6,"cache_creation_input_tokens":0},
                {"type":"advisor_message","input_tokens":1,"output_tokens":2,"cache_read_input_tokens":3,"cache_creation_input_tokens":0}
            ]},"modelUsage":{"unpriced":{"outputTokens":812,"costUSD":2.4}}}"#;
        let (_, output) = decode(line, true, &mut usage).unwrap();
        let RowChange::TurnEnded { totals, .. } = output.change else {
            panic!("expected metered turn");
        };
        assert_eq!(totals.reported_micro_usd, 2_400_000);
        assert_eq!(totals.output_tokens, 10);
        let advisor = totals.advisor.unwrap();
        assert_eq!(advisor.calls, 1);
        assert_eq!(advisor.tokens.output, 2);
        assert_eq!(totals.subagent, None);
    }

    #[test]
    fn nested_writes_and_all_their_results_are_separate_from_the_public_step() {
        let mut usage = TurnUsage::default();
        let line = r#"{"type":"assistant","parent_tool_use_id":"p","message":{"content":[{"type":"text","text":"private"},{"type":"tool_use","id":"a","name":"Read"},{"type":"tool_use","id":"b","name":"Bash","input":{"command":"private"}}]}}"#;
        let (session, output) = decode(line, false, &mut usage).unwrap();
        assert_eq!(session, Some(true));
        assert_eq!(
            output.step.data("worker"),
            json!({"agent":"worker", "step":"text", "text_length":7})
        );
        assert_eq!(
            output.activity,
            Activity::Tools {
                nested: true,
                calls: vec![
                    ToolEvent::Opened {
                        id: "a".to_owned(),
                        kind: CallKind::Tool,
                        may_write: false
                    },
                    ToolEvent::Opened {
                        id: "b".to_owned(),
                        kind: CallKind::Command,
                        may_write: true
                    },
                ],
            }
        );
        let line = r#"{"type":"user","parent_tool_use_id":"p","message":{"content":[{"type":"tool_result","tool_use_id":"b","is_error":true},{"type":"tool_result","tool_use_id":"a"}]}}"#;
        let (session, output) = decode(line, false, &mut usage).unwrap();
        assert_eq!(session, None);
        assert_eq!(
            output.activity,
            Activity::Tools {
                nested: true,
                calls: vec![
                    ToolEvent::Closed { id: "b".to_owned() },
                    ToolEvent::Closed { id: "a".to_owned() },
                ],
            }
        );
    }

    /// The totals of each turn a recorded fixture ends, in order.
    fn ended(fixture: &str) -> Vec<TurnTotals> {
        let path = format!(
            "{}/tests/fixtures/claude/{fixture}.jsonl",
            env!("CARGO_MANIFEST_DIR")
        );
        let mut usage = TurnUsage::default();
        std::fs::read_to_string(path)
            .unwrap()
            .lines()
            .filter_map(
                |line| match decode(line, false, &mut usage).unwrap().1.change {
                    RowChange::TurnEnded { totals, .. } => Some(*totals),
                    _ => None,
                },
            )
            .collect()
    }

    #[test]
    fn a_recorded_consultation_splits_the_turn_by_model_and_names_the_advisor() {
        let [consult, interrupted] = ended("advisor_consult").try_into().unwrap();
        let opus = |cost, input, output, thinking| TurnModel {
            model: "claude-opus-5-5".to_owned(),
            cost_micro_usd: cost,
            tokens: Tokens {
                input,
                output,
                ..Tokens::default()
            },
            thinking_tokens: thinking,
        };
        let advisor = Tokens {
            input: 31_914,
            output: 94,
            ..Tokens::default()
        };
        assert_eq!(
            consult.advisor,
            Some(HelperUsage {
                calls: 1,
                tokens: advisor,
            })
        );
        assert_eq!(
            consult.advisor_models,
            [HelperModel {
                model: Some("claude-opus-5-5".to_owned()),
                calls: 1,
                tokens: Some(advisor),
            }]
        );
        // The caller's own tokens leave the advisor's out; the per-model counts hold both.
        assert_eq!(consult.input_tokens, 4);
        assert_eq!(consult.thinking_tokens, Some(0));
        assert_eq!(consult.models.len(), 2);
        assert_eq!(consult.models[0].model, "claude-haiku-5-5");
        assert_eq!(consult.models[0].cost_micro_usd, 3_840);
        assert_eq!(consult.models[1], opus(129_536, 31_914, 94, Some(0)));
        assert!(fold_core::cost::models_reconcile(
            &consult.models,
            consult.reported_micro_usd
        ));
        // An interrupt measures no advisor, but its per-model counts still cover the turn's cost.
        assert_eq!(interrupted.advisor, None);
        assert!(interrupted.advisor_models.is_empty());
        assert_eq!(interrupted.models.len(), 1);
        assert_eq!(
            interrupted.models[0].cost_micro_usd,
            interrupted.reported_micro_usd - consult.reported_micro_usd
        );
    }

    #[test]
    fn a_background_subagent_leaves_its_turns_without_subagent_counts() {
        let turns = ended("subagent_background");
        assert_eq!(turns.len(), 3);
        assert!(
            turns
                .iter()
                .all(|totals| totals.subagent.is_none() && totals.subagent_models.is_empty())
        );
        // The hand-back turn's window holds the subagent's requests: its per-model input is the caller's 4 and the subagent's 8.
        assert_eq!(turns[2].input_tokens, 4);
        assert_eq!(turns[2].models[0].tokens.input, 12);
    }

    #[test]
    fn a_resumed_process_counts_each_model_from_its_own_previous_result() {
        let [resumed] = ended("advisor_resume").try_into().unwrap();
        assert_eq!(
            resumed.models,
            [TurnModel {
                model: "claude-haiku-5-5".to_owned(),
                cost_micro_usd: 352,
                tokens: Tokens {
                    input: 2,
                    output: 5,
                    cache_read: 30_471,
                    cache_write: 222,
                },
                thinking_tokens: Some(0),
            }]
        );
        // The session's running total grew from the interrupted turn's $0.13371898 of the process before.
        let (added, _) = fold_core::cost::session_turn(resumed.reported_micro_usd, 133_719);
        assert!(fold_core::cost::models_reconcile(&resumed.models, added));
        assert_eq!(resumed.advisor, Some(HelperUsage::default()));
    }

    #[test]
    fn a_launch_without_the_advisor_tool_reports_no_advisor_rows() {
        let [off] = ended("advisor_off").try_into().unwrap();
        assert_eq!(off.advisor, None);
        assert!(off.advisor_models.is_empty());
        assert_eq!(off.models.len(), 1);
    }

    #[test]
    fn a_turn_records_its_first_and_largest_caller_request_and_its_cache_writes_by_lifetime() {
        use fold_core::context_size::{CacheWrites, TurnContext};

        let context = |first, peak| Some(TurnContext { first, peak });
        let one_hour = |tokens| {
            Some(CacheWrites {
                five_minutes: 0,
                one_hour: tokens,
            })
        };
        let turns = ended("subagent_background");
        let seen: Vec<_> = turns
            .iter()
            .map(|turn| (turn.context, turn.cache_writes))
            .collect();
        assert_eq!(
            seen,
            [
                (context(30_336, 30_895), one_hour(17_442)),
                // The subagent's own request of 16,987 tokens is no request of the caller.
                (context(31_001, 31_001), one_hour(106)),
                (context(32_090, 33_053), one_hour(2_052)),
            ]
        );
        let [fresh] = ended("cache_5m").try_into().unwrap();
        assert_eq!(
            (fresh.context, fresh.cache_writes),
            (
                context(25_234, 25_234),
                Some(CacheWrites {
                    five_minutes: 12_550,
                    one_hour: 0
                })
            )
        );
        let [consult, interrupted] = ended("advisor_consult").try_into().unwrap();
        assert_eq!(consult.context, context(30_333, 30_333));
        assert_eq!(
            consult.cache_writes, None,
            "a split of 16,880 does not add up to the turn's 16,974 cache writes"
        );
        assert_eq!(interrupted.context, context(30_473, 30_473));
        assert_eq!(interrupted.cache_writes, Some(CacheWrites::default()));

        let mut usage = TurnUsage::default();
        let result = r#"{"type":"result","subtype":"success","session_id":"s","num_turns":0,"is_error":false,"total_cost_usd":0,
            "usage":{"input_tokens":0,"output_tokens":0,"cache_read_input_tokens":0,"cache_creation_input_tokens":0}}"#;
        let (_, output) = decode(result, false, &mut usage).unwrap();
        let RowChange::TurnEnded { totals, .. } = output.change else {
            panic!("the result ends the turn");
        };
        assert_eq!(
            (totals.context, totals.cache_writes),
            (None, None),
            "a turn without a caller request or a split is unknown, not zero"
        );
    }

    #[test]
    fn a_nested_frame_sent_twice_with_one_message_id_is_one_subagent_request() {
        let mut usage = TurnUsage::default();
        let nested = r#"{"type":"assistant","parent_tool_use_id":"toolu_agent","message":{"id":"msg_nested","model":"claude-haiku-5-5","usage":{"input_tokens":9,"output_tokens":5,"cache_read_input_tokens":100,"cache_creation_input_tokens":10}}}"#;
        for _ in 0..2 {
            decode(nested, false, &mut usage).unwrap();
        }
        let result = r#"{"type":"result","subtype":"success","session_id":"s","num_turns":1,"is_error":false,"total_cost_usd":0.01,
            "usage":{"input_tokens":4,"output_tokens":20,"cache_read_input_tokens":50,"cache_creation_input_tokens":5,"iterations":[
                {"type":"message","input_tokens":4,"output_tokens":20,"cache_read_input_tokens":50,"cache_creation_input_tokens":5}]},
            "subagent_stats":{"spawned":1,"completed":1,"failed":0,"killed":{}}}"#;
        let (_, output) = decode(result, false, &mut usage).unwrap();
        let RowChange::TurnEnded { totals, .. } = output.change else {
            panic!("the result ends the turn");
        };
        assert_eq!(
            totals.subagent_models,
            [HelperModel {
                model: Some("claude-haiku-5-5".to_owned()),
                calls: 1,
                tokens: None,
            }]
        );
        assert_eq!(
            totals.subagent, None,
            "a subagent's tokens are not the turn's"
        );
        assert_eq!(totals.reported_micro_usd, 10_000);
        assert_eq!(
            (
                totals.input_tokens,
                totals.output_tokens,
                totals.cache_read_tokens,
                totals.cache_write_tokens
            ),
            (4, 20, 50, 5),
            "the turn's tokens are the result's, whatever the frames repeat"
        );
    }
}
