use std::collections::HashMap;

use fold_core::cost::{HelperUsage, Tokens};
use serde_json::Value;

use super::{AssistantMessage, ClaudeMessage, ResultMessage, ResultSubtype, SystemMessage, Usage};

impl Usage {
    fn tokens(&self) -> Option<Tokens> {
        self.reported.then_some(Tokens {
            input: self.input_tokens,
            output: self.output_tokens,
            cache_read: self.cache_read_input_tokens,
            cache_write: self.cache_creation_input_tokens,
        })
    }
}

/// The recorded Claude Code results can have *only the last request* in
/// `iterations`. Even an explicit sequence is useful only if it reconciles.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) struct Iterations {
    messages: usize,
    advisor: HelperUsage,
}

impl Iterations {
    pub(super) fn read(rows: &Value, usage: &Usage) -> Option<Self> {
        let mut remaining = usage.tokens()?;
        let mut messages = 0;
        let mut advisor = HelperUsage::default();
        for row in rows.as_array()? {
            let tokens = Tokens {
                input: row.get("input_tokens")?.as_u64()?,
                output: row.get("output_tokens")?.as_u64()?,
                cache_read: row.get("cache_read_input_tokens")?.as_u64()?,
                cache_write: row.get("cache_creation_input_tokens")?.as_u64()?,
            };
            match row.get("type")?.as_str()? {
                "message" => {
                    messages += 1;
                    subtract(&mut remaining, tokens)?;
                }
                "advisor_message" => {
                    advisor.calls += 1;
                    advisor.tokens = sum_tokens(advisor.tokens, tokens)?;
                }
                _ => return None,
            }
        }
        // The API reports caller tokens alone. Accept an inclusive runtime
        // aggregate too, but never infer a consultation from a difference.
        let reconciled = remaining == Tokens::default() || remaining == advisor.tokens;
        (messages != 0 && reconciled).then_some(Self { messages, advisor })
    }
}

fn sum_tokens(left: Tokens, right: Tokens) -> Option<Tokens> {
    Some(Tokens {
        input: left.input.checked_add(right.input)?,
        output: left.output.checked_add(right.output)?,
        cache_read: left.cache_read.checked_add(right.cache_read)?,
        cache_write: left.cache_write.checked_add(right.cache_write)?,
    })
}

fn subtract(left: &mut Tokens, right: Tokens) -> Option<()> {
    left.input = left.input.checked_sub(right.input)?;
    left.output = left.output.checked_sub(right.output)?;
    left.cache_read = left.cache_read.checked_sub(right.cache_read)?;
    left.cache_write = left.cache_write.checked_sub(right.cache_write)?;
    Some(())
}

#[derive(Default, Debug, PartialEq, Eq)]
pub(crate) struct Helpers {
    pub(crate) advisor: Option<HelperUsage>,
    pub(crate) subagent: Option<HelperUsage>,
}

/// Attributes only measured helper calls. Advisor tokens can sit outside top-level token counts. `modelUsage` and `total_cost_usd` are session counters, including across `--resume`; they are never adjusted for helpers.
#[derive(Default)]
pub(crate) struct TurnUsage {
    // Only IDs and counts. A message may have a separate frame per content
    // block, with preliminary output counts even on the last such frame.
    requests: HashMap<String, Request>,
    incomplete: bool,
}

struct Request {
    nested: bool,
    final_usage: Option<Usage>,
}

impl TurnUsage {
    pub(crate) fn observe(&mut self, message: &ClaudeMessage) -> Helpers {
        match message {
            ClaudeMessage::Assistant(assistant) => self.record(assistant),
            ClaudeMessage::System(SystemMessage::Init(_)) => self.clear(),
            ClaudeMessage::Result(result) => {
                let helpers = self.finish(result).unwrap_or_default();
                self.clear();
                return helpers;
            }
            _ => {}
        }
        Helpers::default()
    }

    fn clear(&mut self) {
        self.requests.clear();
        self.incomplete = false;
    }

    fn record(&mut self, assistant: &AssistantMessage) {
        let message = &assistant.message;
        if self.incomplete || message.model.as_deref().is_some_and(|m| m.starts_with('<')) {
            return;
        }
        let Some(id) = message.id.as_ref().filter(|id| !id.is_empty()) else {
            self.incomplete = true;
            return;
        };
        let nested = assistant.parent_tool_use_id.is_some();
        let request = match self.requests.get_mut(id) {
            Some(request) => request,
            None => self.requests.entry(id.clone()).or_insert(Request {
                nested,
                final_usage: None,
            }),
        };
        if request.nested != nested || assistant.parent_tool_use_id.as_deref() == Some("") {
            self.incomplete = true;
        } else if message
            .stop_reason
            .as_deref()
            .is_some_and(|s| !s.is_empty())
        {
            if request.final_usage.is_some() && request.final_usage != message.usage {
                self.incomplete = true;
            }
            request.final_usage = message.usage;
        }
    }

    fn finish(&self, result: &ResultMessage) -> Option<Helpers> {
        if self.incomplete || result.is_error || result.subtype != ResultSubtype::Success {
            return None;
        }
        let mut remaining = result.usage.tokens()?;
        let parents = self.requests.values().filter(|r| !r.nested).count();
        if parents == 0 || parents != result.num_turns as usize {
            return None;
        }
        // A reconciled result alone suffices when there are no nested calls.
        // Never add its iterations to the same requests' assistant frames.
        if parents == self.requests.len()
            && let Some(rows) = result.usage.iterations
            && rows.messages >= parents
        {
            return Some(Helpers {
                advisor: Some(rows.advisor),
                subagent: None,
            });
        }
        let mut advisor = Some(HelperUsage::default());
        let mut subagent = HelperUsage::default();
        for request in self.requests.values() {
            let usage = request.final_usage?;
            let tokens = usage.tokens()?;
            subtract(&mut remaining, tokens)?;
            if request.nested {
                // Count the nested request's own reported tokens only.
                subagent.calls += 1;
                subagent.tokens = subagent.tokens.plus(tokens);
            } else if let (Some(sum), Some(rows)) = (&mut advisor, usage.iterations) {
                sum.calls += rows.advisor.calls;
                sum.tokens = sum_tokens(sum.tokens, rows.advisor.tokens)?;
            } else {
                advisor = None;
            }
        }
        (remaining == Tokens::default()).then_some(Helpers {
            advisor,
            subagent: (subagent.calls != 0).then_some(subagent),
        })
    }
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::*;

    fn feed(turn: &mut TurnUsage, line: Value) -> Helpers {
        turn.observe(&serde_json::from_value(line).unwrap())
    }

    #[test]
    fn partial_assistants_and_last_request_only_are_not_a_turn_breakdown() {
        let mut turn = TurnUsage::default();
        for fixture in ["result", "tool_call", "interrupt", "resumed"] {
            let path = format!(
                "{}/tests/fixtures/claude/{fixture}.jsonl",
                env!("CARGO_MANIFEST_DIR")
            );
            for line in std::fs::read_to_string(path).unwrap().lines() {
                let message = ClaudeMessage::parse(line).unwrap();
                let helpers = turn.observe(&message);
                if matches!(message, ClaudeMessage::Result(_)) {
                    // The single resumed request reconciles; the cumulative
                    // model's 924 output tokens do not belong to this turn.
                    assert_eq!(helpers.subagent, None);
                    assert_eq!(
                        helpers.advisor,
                        (fixture == "resumed").then(HelperUsage::default)
                    );
                }
            }
        }
    }

    fn usage(output: u64) -> Value {
        json!({"input_tokens":2,"output_tokens":output,"cache_read_input_tokens":8,"cache_creation_input_tokens":1})
    }

    fn assistant(id: &str, parent: Option<&str>, counts: Value) -> Value {
        json!({"type":"assistant","parent_tool_use_id":parent,"message":{
            "id":id,"model":"unknown-price","usage":counts,"stop_reason":"end_turn"}})
    }

    fn result(counts: Value) -> Value {
        json!({"type":"result","session_id":"s","subtype":"success","num_turns":1,
            "is_error":false,"usage":counts,"total_cost_usd":0.4})
    }

    // Controlled variations of the redacted wire shape. These explicitly
    // exercise metadata not available in the checked-in paid recordings.
    #[test]
    fn duplicate_frames_do_not_double_count_parent_or_nested_usage() {
        let mut turn = TurnUsage::default();
        let mut parent = json!({"input_tokens":4,"output_tokens":15,"cache_read_input_tokens":16,"cache_creation_input_tokens":2});
        let mut caller = usage(12);
        caller["type"] = json!("message");
        let mut consultation = usage(3);
        consultation["type"] = json!("advisor_message");
        parent["iterations"] = json!([caller, consultation]);
        let frame = assistant("one", None, parent.clone());
        let mut partial = assistant("one", None, usage(1));
        partial["message"]["stop_reason"] = Value::Null;
        feed(&mut turn, partial);
        feed(&mut turn, frame.clone());
        feed(&mut turn, frame.clone());
        let helpers = feed(&mut turn, result(parent));
        let advisor = helpers.advisor.unwrap();
        assert_eq!(advisor.calls, 1);
        assert_eq!(
            advisor.tokens,
            Tokens {
                input: 2,
                output: 3,
                cache_read: 8,
                cache_write: 1
            }
        );
        feed(&mut turn, frame);
        let child = assistant("two", Some("agent"), usage(7));
        feed(&mut turn, child.clone());
        feed(&mut turn, child);
        let totals = json!({"input_tokens":6,"output_tokens":22,"cache_read_input_tokens":24,"cache_creation_input_tokens":3});
        let helpers = feed(&mut turn, result(totals.clone()));
        assert_eq!(helpers.advisor, Some(advisor));
        let nested = helpers.subagent.unwrap();
        assert_eq!(nested.calls, 1);
        assert_eq!(nested.tokens.output, 7);
        assert_eq!(feed(&mut turn, result(totals)), Helpers::default());
    }

    #[test]
    fn separate_advisor_tokens_may_exceed_the_caller_total() {
        let mut turn = TurnUsage::default();
        let mut caller = usage(6);
        caller["type"] = json!("message");
        let mut consultation = usage(90);
        consultation["type"] = json!("advisor_message");
        let mut counts = usage(6);
        counts["iterations"] = json!([caller, consultation]);
        let frame = assistant("one", None, counts.clone());
        feed(&mut turn, frame.clone());
        feed(&mut turn, frame);
        let helpers = feed(&mut turn, result(counts.clone()));
        let advisor = helpers.advisor.unwrap();
        assert_eq!(advisor.calls, 1);
        assert_eq!(advisor.tokens.output, 90);

        // A partial aggregate covering neither boundary is not a split.
        counts["output_tokens"] = json!(7);
        feed(&mut turn, assistant("two", None, counts.clone()));
        assert_eq!(feed(&mut turn, result(counts)), Helpers::default());
    }

    #[test]
    fn missing_fields_or_conflicting_finals_leave_helpers_unknown() {
        let mut turn = TurnUsage::default();
        for detail in [
            json!([]),
            json!([{"type":"advisor_message"}]),
            json!("unexpected"),
        ] {
            let mut counts = usage(7);
            counts["iterations"] = detail;
            feed(&mut turn, assistant("one", None, counts.clone()));
            assert_eq!(feed(&mut turn, result(counts)), Helpers::default());
        }
        let mut complete = usage(6);
        let mut row = usage(6);
        row["type"] = json!("message");
        complete["iterations"] = json!([row]);
        feed(&mut turn, assistant("one", None, usage(7)));
        feed(&mut turn, assistant("one", None, complete.clone()));
        assert_eq!(
            feed(&mut turn, result(complete.clone())),
            Helpers::default()
        );

        feed(&mut turn, assistant("two", None, complete.clone()));
        let mut interrupted = result(complete);
        interrupted["subtype"] = json!("error_during_execution");
        interrupted["is_error"] = json!(true);
        assert_eq!(feed(&mut turn, interrupted), Helpers::default());
        let ClaudeMessage::Result(partial) = ClaudeMessage::parse(r#"{"type":"result","subtype":"success","is_error":false,"session_id":"s","usage":{"output_tokens":0}}"#).unwrap() else { panic!() };
        assert!(!partial.usage.reported);
        assert_eq!(partial.total_cost_usd, None);
    }
}
