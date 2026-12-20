use std::collections::HashMap;

use fold_core::context_size::TurnContext;
use fold_core::cost::{HelperModel, Tokens};
use serde_json::Value;

use super::{
    AssistantMessage, ClaudeMessage, ResultMessage, ResultSubtype, SubagentStats, SystemMessage,
    Usage,
};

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

/// The rows of a result's `usage.iterations`: one `message` row per caller step of the last API request and one `advisor_message` row per consultation, which names the advisor's model. A turn of several API requests lists only the last request's rows, so the rows describe the turn only when the caller rows add up to the turn's usage.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) struct Iterations {
    messages: usize,
    /// By model, in the order the rows first name it.
    advisor: Vec<HelperModel>,
}

impl Iterations {
    pub(super) fn read(rows: &Value, usage: &Usage) -> Option<Self> {
        let mut remaining = usage.tokens()?;
        let mut messages = 0;
        let mut advisor: Vec<HelperModel> = Vec::new();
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
                    let model = match row.get("model") {
                        None | Some(Value::Null) => None,
                        Some(name) => Some(name.as_str().filter(|name| !name.is_empty())?),
                    };
                    match advisor.iter_mut().find(|r| r.model.as_deref() == model) {
                        Some(found) => {
                            found.calls += 1;
                            found.tokens = Some(sum_tokens(found.tokens?, tokens)?);
                        }
                        None => advisor.push(HelperModel {
                            model: model.map(str::to_owned),
                            calls: 1,
                            tokens: Some(tokens),
                        }),
                    }
                }
                _ => return None,
            }
        }
        // The turn's usage counts the caller's requests alone, so the advisor's tokens are never part of it.
        (messages != 0 && remaining == Tokens::default()).then_some(Self { messages, advisor })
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
    /// The advisor's calls by model; `None` when the turn's result does not account for them, `Some` of nothing for a turn that consulted no advisor.
    pub(crate) advisor: Option<Vec<HelperModel>>,
    /// The subagent requests seen in the turn by model, without tokens; `None` when the turn's requests are not all known, `Some` of nothing for a turn that provably ran no subagent.
    pub(crate) subagent: Option<Vec<HelperModel>>,
    /// The requests of the worker's own model in the turn, the result's `num_turns`; `None` when the turn did not end in a success that a model answered.
    pub(crate) model_calls: Option<u64>,
}

/// Measures the helpers of one turn. The advisor comes from the result's own iterations, never from a difference of totals. Subagent requests are counted from their frames, which carry no stop reason and only preliminary output counts, so a subagent's model and requests are recorded, its tokens never. A background subagent's requests can straddle a result, and the frames between that result and the next turn's start belong to no turn, so both turns leave the subagent unknown.
#[derive(Default)]
pub(crate) struct TurnUsage {
    /// The nested requests by message id, with their model. Only ids and names.
    nested: HashMap<String, Option<String>>,
    incomplete: bool,
    /// The previous result left a subagent running; it outlives [`TurnUsage::clear`].
    straddled: bool,
    /// A caller frame of the turn came from Claude Code itself, not the model, such as an API error or a usage limit, so the result's `num_turns` counts a request no model answered.
    synthetic: bool,
    /// The caller's requests of the turn so far; [`TurnUsage::take_context`] takes it at the turn's result.
    context: Option<TurnContext>,
}

impl TurnUsage {
    pub(crate) fn observe(&mut self, message: &ClaudeMessage) -> Helpers {
        match message {
            ClaudeMessage::Assistant(assistant) => self.record(assistant),
            ClaudeMessage::System(SystemMessage::Init(_)) => {
                self.clear();
                self.context = None;
            }
            ClaudeMessage::Result(result) => {
                let helpers = self.finish(result);
                self.clear();
                return helpers;
            }
            _ => {}
        }
        Helpers::default()
    }

    /// Counts one caller request of `tokens` of context in the turn under way.
    pub(crate) fn request(&mut self, tokens: u64) {
        self.context = Some(TurnContext::with_request(self.context, tokens));
    }

    /// The context of the turn that ends, which starts the next turn without one.
    pub(crate) fn take_context(&mut self) -> Option<TurnContext> {
        self.context.take()
    }

    fn clear(&mut self) {
        self.nested.clear();
        self.incomplete = false;
        self.synthetic = false;
    }

    fn record(&mut self, assistant: &AssistantMessage) {
        let message = &assistant.message;
        let Some(parent) = assistant.parent_tool_use_id.as_deref() else {
            if message.model.as_deref().is_some_and(|m| m.starts_with('<')) {
                self.synthetic = true;
            }
            return;
        };
        if message.model.as_deref().is_some_and(|m| m.starts_with('<')) {
            return;
        }
        match message.id.as_ref().filter(|id| !id.is_empty()) {
            Some(id) if !parent.is_empty() => {
                let model = message.model.clone().filter(|m| !m.is_empty());
                if self
                    .nested
                    .insert(id.clone(), model.clone())
                    .is_some_and(|seen| seen != model)
                {
                    self.incomplete = true;
                }
            }
            _ => self.incomplete = true,
        }
    }

    fn finish(&mut self, result: &ResultMessage) -> Helpers {
        let complete = !result.is_error && result.subtype == ResultSubtype::Success;
        let advisor = result
            .usage
            .iterations
            .as_ref()
            .filter(|rows| {
                complete && result.num_turns > 0 && rows.messages >= result.num_turns as usize
            })
            .map(|rows| rows.advisor.clone());
        let running = result
            .subagent_stats
            .as_ref()
            .is_none_or(SubagentStats::running);
        let straddled = std::mem::replace(&mut self.straddled, running);
        // An interrupted or failed result can cut a subagent off before its requests are all seen.
        let subagent = (complete && !self.incomplete && !straddled && !running).then(|| {
            let mut subagent: Vec<HelperModel> = Vec::new();
            for model in self.nested.values() {
                match subagent.iter_mut().find(|row| &row.model == model) {
                    Some(row) => row.calls += 1,
                    None => subagent.push(HelperModel {
                        model: model.clone(),
                        calls: 1,
                        tokens: None,
                    }),
                }
            }
            subagent.sort_by(|left, right| left.model.cmp(&right.model));
            subagent
        });
        let model_calls = (complete && !self.synthetic && result.num_turns > 0)
            .then_some(u64::from(result.num_turns));
        Helpers {
            advisor,
            subagent,
            model_calls,
        }
    }
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::*;

    fn feed(turn: &mut TurnUsage, line: Value) -> Helpers {
        turn.observe(&serde_json::from_value(line).unwrap())
    }

    /// The helpers of each result of a recorded fixture, in order.
    fn results(fixture: &str) -> Vec<Helpers> {
        let path = format!(
            "{}/tests/fixtures/claude/{fixture}.jsonl",
            env!("CARGO_MANIFEST_DIR")
        );
        let mut turn = TurnUsage::default();
        let mut found = Vec::new();
        for line in std::fs::read_to_string(path).unwrap().lines() {
            let message = ClaudeMessage::parse(line).unwrap();
            let helpers = turn.observe(&message);
            if matches!(message, ClaudeMessage::Result(_)) {
                found.push(helpers);
            }
        }
        found
    }

    fn counts(input: u64, output: u64, cache_read: u64, cache_write: u64) -> Tokens {
        Tokens {
            input,
            output,
            cache_read,
            cache_write,
        }
    }

    fn advisor(model: &str, calls: u64, tokens: Tokens) -> HelperModel {
        HelperModel {
            model: Some(model.to_owned()),
            calls,
            tokens: Some(tokens),
        }
    }

    #[test]
    fn last_request_only_iterations_are_not_a_turn_breakdown() {
        for fixture in ["result", "tool_call", "interrupt"] {
            for helpers in results(fixture) {
                // Each recorded result counts no subagent and none still running, so a completed turn provably ran none; an interrupted one proves nothing.
                let subagent = (fixture != "interrupt").then(Vec::new);
                // Each completed turn made two requests; an interrupted turn's count is no count of answered requests.
                let model_calls = (fixture != "interrupt").then_some(2);
                assert_eq!(
                    helpers,
                    Helpers {
                        advisor: None,
                        subagent,
                        model_calls,
                    },
                    "{fixture}"
                );
            }
        }
        // The single resumed request reconciles: it consulted no advisor.
        assert_eq!(
            results("resumed"),
            vec![Helpers {
                advisor: Some(Vec::new()),
                subagent: Some(Vec::new()),
                model_calls: Some(1),
            }]
        );
    }

    #[test]
    fn a_recorded_consultation_names_the_advisor_model_and_an_interrupt_measures_nothing() {
        let [consult, interrupted] = results("advisor_consult").try_into().unwrap();
        assert_eq!(
            consult.advisor,
            Some(vec![advisor(
                "claude-opus-5-5",
                1,
                counts(31_914, 94, 0, 0)
            )])
        );
        assert_eq!(interrupted, Helpers::default());
        // The advisor is the caller's own model: its tokens are still its own, though its dollars merge into the caller's modelUsage entry.
        let [same] = results("advisor_same_model").try_into().unwrap();
        assert_eq!(
            same.advisor,
            Some(vec![advisor(
                "claude-opus-5-5",
                1,
                counts(31_201, 311, 0, 0)
            )])
        );
    }

    #[test]
    fn a_background_subagent_leaves_every_turn_it_straddles_unknown() {
        let [first, second, handback] = results("subagent_background").try_into().unwrap();
        // Two requests, but the iterations list only the last one.
        assert_eq!(
            first,
            Helpers {
                model_calls: Some(2),
                ..Helpers::default()
            }
        );
        // One of the subagent's requests came before this result and three after it, while `subagent_stats` still counted it running.
        assert_eq!(
            second,
            Helpers {
                advisor: Some(Vec::new()),
                subagent: None,
                model_calls: Some(1),
            }
        );
        assert_eq!(
            handback,
            Helpers {
                model_calls: Some(2),
                ..Helpers::default()
            }
        );
    }

    #[test]
    fn a_turn_no_model_answered_counts_no_model_calls() {
        // Claude Code reports a success of one turn for an API error or a usage limit, with a caller frame it wrote itself.
        for fixture in ["network_error", "usage_limit", "synthetic_error"] {
            let [helpers] = results(fixture).try_into().unwrap();
            assert_eq!(helpers.model_calls, None, "{fixture}");
        }
        let mut turn = TurnUsage::default();
        feed(&mut turn, assistant("a", None, "<synthetic>"));
        assert_eq!(feed(&mut turn, result(usage(1))).model_calls, None);
        // The next turn's count stands on its own frames.
        feed(&mut turn, assistant("b", None, "claude-haiku-5-5"));
        assert_eq!(feed(&mut turn, result(usage(1))).model_calls, Some(1));
    }

    fn usage(output: u64) -> Value {
        json!({"input_tokens":2,"output_tokens":output,"cache_read_input_tokens":8,"cache_creation_input_tokens":1})
    }

    fn row(kind: &str, output: u64, model: Option<&str>) -> Value {
        let mut row = usage(output);
        row["type"] = json!(kind);
        if let Some(model) = model {
            row["model"] = json!(model);
        }
        row
    }

    fn assistant(id: &str, parent: Option<&str>, model: &str) -> Value {
        json!({"type":"assistant","parent_tool_use_id":parent,"message":{
            "id":id,"model":model,"usage":usage(1),"stop_reason":null}})
    }

    fn result(counts: Value) -> Value {
        json!({"type":"result","session_id":"s","subtype":"success","num_turns":1,
            "is_error":false,"usage":counts,"total_cost_usd":0.4,
            "subagent_stats":{"spawned":2,"completed":1,"failed":0,"killed":{"parent":0,"system":1,"user":0}}})
    }

    // Controlled variations of the recorded wire shape.
    #[test]
    fn advisor_rows_group_by_model_and_an_unnamed_model_stays_unnamed() {
        let mut turn = TurnUsage::default();
        let mut totals = usage(12);
        totals["iterations"] = json!([
            row("message", 6, None),
            row("advisor_message", 3, Some("claude-opus-5-5")),
            row("message", 6, None),
            row("advisor_message", 4, Some("claude-opus-5-5")),
            row("advisor_message", 5, None),
        ]);
        totals["input_tokens"] = json!(4);
        totals["cache_read_input_tokens"] = json!(16);
        totals["cache_creation_input_tokens"] = json!(2);
        let helpers = feed(&mut turn, result(totals));
        assert_eq!(
            helpers.advisor,
            Some(vec![
                advisor("claude-opus-5-5", 2, counts(4, 7, 16, 2)),
                HelperModel {
                    model: None,
                    calls: 1,
                    tokens: Some(counts(2, 5, 8, 1)),
                },
            ])
        );
    }

    #[test]
    fn only_a_caller_only_usage_reconciles_with_its_iterations() {
        let mut turn = TurnUsage::default();
        let mut counts = usage(6);
        counts["iterations"] = json!([
            row("message", 6, None),
            row("advisor_message", 90, Some("a")),
        ]);
        let helpers = feed(&mut turn, result(counts.clone()));
        assert_eq!(helpers.advisor.unwrap()[0].calls, 1);
        // A usage that also counts the advisor's tokens would count them twice beside the advisor's own columns.
        counts["output_tokens"] = json!(96);
        counts["input_tokens"] = json!(4);
        counts["cache_read_input_tokens"] = json!(16);
        counts["cache_creation_input_tokens"] = json!(2);
        assert_eq!(feed(&mut turn, result(counts.clone())).advisor, None);
        counts["output_tokens"] = json!(7);
        assert_eq!(feed(&mut turn, result(counts)).advisor, None);
    }

    #[test]
    fn repeated_nested_frames_count_one_request_and_a_conflict_counts_none() {
        let mut turn = TurnUsage::default();
        let mut counts = usage(6);
        counts["iterations"] = json!([row("message", 6, None)]);
        feed(&mut turn, assistant("one", None, "caller"));
        for _ in 0..3 {
            feed(
                &mut turn,
                assistant("two", Some("agent"), "claude-haiku-5-5"),
            );
        }
        feed(
            &mut turn,
            assistant("three", Some("agent"), "claude-haiku-5-5"),
        );
        feed(
            &mut turn,
            assistant("four", Some("other"), "claude-sonnet-5-5"),
        );
        feed(&mut turn, assistant("five", Some("other"), "<synthetic>"));
        let helpers = feed(&mut turn, result(counts.clone()));
        let named = |model: &str, calls| HelperModel {
            model: Some(model.to_owned()),
            calls,
            tokens: None,
        };
        assert_eq!(
            helpers,
            Helpers {
                advisor: Some(Vec::new()),
                subagent: Some(vec![
                    named("claude-haiku-5-5", 2),
                    named("claude-sonnet-5-5", 1)
                ]),
                model_calls: Some(1),
            }
        );

        feed(
            &mut turn,
            assistant("two", Some("agent"), "claude-haiku-5-5"),
        );
        feed(
            &mut turn,
            assistant("two", Some("agent"), "claude-sonnet-5-5"),
        );
        assert_eq!(feed(&mut turn, result(counts.clone())).subagent, None);
        let mut nameless = assistant("", Some("agent"), "claude-haiku-5-5");
        feed(&mut turn, nameless.clone());
        assert_eq!(feed(&mut turn, result(counts.clone())).subagent, None);
        nameless["message"]["id"] = json!("six");
        nameless["parent_tool_use_id"] = json!("");
        feed(&mut turn, nameless);
        assert_eq!(feed(&mut turn, result(counts)).subagent, None);
    }

    #[test]
    fn a_subagent_running_at_a_result_leaves_that_turn_and_the_next_unknown() {
        let mut turn = TurnUsage::default();
        let mut counts = usage(6);
        counts["iterations"] = json!([row("message", 6, None)]);
        let haiku = vec![HelperModel {
            model: Some("claude-haiku-5-5".to_owned()),
            calls: 1,
            tokens: None,
        }];
        let ended = |turn: &mut TurnUsage, stats: Value| {
            feed(turn, assistant("one", Some("agent"), "claude-haiku-5-5"));
            let mut line = result(counts.clone());
            line["subagent_stats"] = stats;
            feed(turn, line).subagent
        };
        let running = json!({"spawned":1,"completed":0,"failed":0,"killed":{}});
        let done = json!({"spawned":1,"completed":0,"failed":1,"killed":{}});
        assert_eq!(ended(&mut turn, running.clone()), None);
        assert_eq!(ended(&mut turn, done.clone()), None);
        assert_eq!(ended(&mut turn, done.clone()), Some(haiku.clone()));
        assert_eq!(ended(&mut turn, Value::Null), None, "no counters");
        assert_eq!(ended(&mut turn, done), None);
        assert_eq!(
            ended(
                &mut turn,
                json!({"spawned":3,"completed":1,"failed":1,"killed":{"user":1}})
            ),
            Some(haiku.clone())
        );
        assert_eq!(
            ended(
                &mut turn,
                json!({"spawned":3,"completed":1,"failed":0,"killed":{"user":1}})
            ),
            None
        );
    }

    #[test]
    fn missing_fields_interrupts_and_resumed_requests_leave_the_advisor_unknown() {
        let mut turn = TurnUsage::default();
        for detail in [
            json!([]),
            json!([{"type":"advisor_message"}]),
            json!([row("message", 7, None), row("other", 0, None)]),
            json!([row("message", 7, None), {"type":"advisor_message","model":3,
                "input_tokens":0,"output_tokens":0,"cache_read_input_tokens":0,"cache_creation_input_tokens":0}]),
            json!("unexpected"),
        ] {
            let mut counts = usage(7);
            counts["iterations"] = detail;
            assert_eq!(feed(&mut turn, result(counts)).advisor, None);
        }
        let mut complete = usage(6);
        complete["iterations"] = json!([row("message", 6, None)]);
        let mut interrupted = result(complete.clone());
        interrupted["subtype"] = json!("error_during_execution");
        interrupted["is_error"] = json!(true);
        assert_eq!(feed(&mut turn, interrupted).advisor, None);
        // Two requests with only the last one's rows.
        let mut two = result(complete);
        two["num_turns"] = json!(2);
        assert_eq!(feed(&mut turn, two).advisor, None);
        let ClaudeMessage::Result(partial) = ClaudeMessage::parse(r#"{"type":"result","subtype":"success","is_error":false,"session_id":"s","usage":{"output_tokens":0}}"#).unwrap() else { panic!() };
        assert!(!partial.usage.reported);
        assert_eq!(partial.total_cost_usd, None);
    }
}
