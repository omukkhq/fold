use std::collections::HashMap;

use fold_core::context_size::TurnContext;
use fold_core::cost::HelperModel;

use super::{
    AssistantMessage, ClaudeMessage, ResultMessage, ResultSubtype, SubagentStats, SystemMessage,
};

#[derive(Default, Debug, PartialEq, Eq)]
pub(crate) struct Helpers {
    /// The subagent requests seen in the turn by model, without tokens; `None` when the turn's requests are not all known, `Some` of nothing for a turn that provably ran no subagent.
    pub(crate) subagent: Option<Vec<HelperModel>>,
    /// The requests of the worker's own model in the turn, the result's `num_turns`; `None` when the turn did not end in a success that a model answered.
    pub(crate) model_calls: Option<u64>,
}

/// Measures the helpers of one turn. Subagent requests are counted from their frames, which carry no stop reason and only preliminary output counts, so a subagent's model and requests are recorded, its tokens never. A background subagent's requests can straddle a result, and the frames between that result and the next turn's start belong to no turn, so both turns leave the subagent unknown.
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
            subagent,
            model_calls,
        }
    }
}

#[cfg(test)]
mod tests {
    use serde_json::{Value, json};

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

    #[test]
    fn a_recorded_turn_counts_its_subagents_and_model_calls() {
        for fixture in ["result", "tool_call", "interrupt"] {
            for helpers in results(fixture) {
                // Each recorded result counts no subagent and none still running, so a completed turn provably ran none; an interrupted one proves nothing.
                let subagent = (fixture != "interrupt").then(Vec::new);
                // Each completed turn made two requests; an interrupted turn's count is no count of answered requests.
                let model_calls = (fixture != "interrupt").then_some(2);
                assert_eq!(
                    helpers,
                    Helpers {
                        subagent,
                        model_calls,
                    },
                    "{fixture}"
                );
            }
        }
        assert_eq!(
            results("resumed"),
            vec![Helpers {
                subagent: Some(Vec::new()),
                model_calls: Some(1),
            }]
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

    fn assistant(id: &str, parent: Option<&str>, model: &str) -> Value {
        json!({"type":"assistant","parent_tool_use_id":parent,"message":{
            "id":id,"model":model,"usage":usage(1),"stop_reason":null}})
    }

    fn result(counts: Value) -> Value {
        json!({"type":"result","session_id":"s","subtype":"success","num_turns":1,
            "is_error":false,"usage":counts,"total_cost_usd":0.4,
            "subagent_stats":{"spawned":2,"completed":1,"failed":0,"killed":{"parent":0,"system":1,"user":0}}})
    }

    #[test]
    fn repeated_nested_frames_count_one_request_and_a_conflict_counts_none() {
        let mut turn = TurnUsage::default();
        let counts = usage(6);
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
        let counts = usage(6);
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
    fn a_partial_usage_is_no_measured_total() {
        let ClaudeMessage::Result(partial) = ClaudeMessage::parse(r#"{"type":"result","subtype":"success","is_error":false,"session_id":"s","usage":{"output_tokens":0}}"#).unwrap() else { panic!() };
        assert!(!partial.usage.reported);
        assert_eq!(partial.total_cost_usd, None);
    }
}
