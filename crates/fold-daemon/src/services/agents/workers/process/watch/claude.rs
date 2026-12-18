use super::super::resume::session_signal;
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
    // A missing session ends the stream's calls but ran no turn to account for.
    if session == Some(false) {
        output.change = RowChange::None;
    } else if let RowChange::TurnEnded { totals, .. } = &mut output.change {
        totals.advisor = helpers.advisor;
        totals.subagent = helpers.subagent;
    }
    Ok((session, output))
}

#[cfg(test)]
mod tests {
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
            totals,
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
            totals,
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
            "usage":{"input_tokens":3,"output_tokens":12,"cache_read_input_tokens":9,"cache_creation_input_tokens":0,"iterations":[
                {"type":"message","input_tokens":2,"output_tokens":10,"cache_read_input_tokens":6,"cache_creation_input_tokens":0},
                {"type":"advisor_message","input_tokens":1,"output_tokens":2,"cache_read_input_tokens":3,"cache_creation_input_tokens":0}
            ]},"modelUsage":{"unpriced":{"outputTokens":812,"costUSD":2.4}}}"#;
        let (_, output) = decode(line, true, &mut usage).unwrap();
        let RowChange::TurnEnded { totals, .. } = output.change else {
            panic!("expected metered turn");
        };
        assert_eq!(totals.reported_micro_usd, 2_400_000);
        assert_eq!(totals.output_tokens, 12);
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
}
