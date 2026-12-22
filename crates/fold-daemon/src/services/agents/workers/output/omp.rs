use std::time::Duration;

use fold_core::Timestamp;
use fold_core::recovery::TurnStop;
use fold_core::stall::CallKind;
use fold_core::turn_waits::{LimitKind, TurnWait};
use fold_store::agents::TurnTotals;

use super::{Activity, LineEffect, RowChange, Step, ToolEvent, TurnError, micro_usd, tools};
use crate::services::agents::omp::WorkerEvent;

/// The row's text for an omp process whose adapter refused what omp sent. The names come from the adapter, so only a plain name of at most 64 characters is shown.
fn protocol_text(frame: Option<&str>, tool: Option<&str>) -> String {
    fn name(text: Option<&str>) -> Option<&str> {
        text.filter(|text| {
            !text.is_empty()
                && text.len() <= 64
                && text
                    .bytes()
                    .all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'_' | b'-' | b'.'))
        })
    }
    let last = match (name(frame), name(tool)) {
        (Some("closed"), _) => "after omp's output ended".to_owned(),
        (Some(frame), Some(tool)) => format!("at omp's {frame} frame for the tool {tool}"),
        (Some(frame), None) => format!("at omp's {frame} frame"),
        (None, _) => "before omp sent a frame".to_owned(),
    };
    format!(
        "fold's omp adapter stopped {last}: omp sent something the adapter does not accept. omp's own error output is in omp-stderr.log in the worker's folder; message this worker to resume it in its session, or restart it in a new session."
    )
}

/// `now` is when the daemon reads the line: a usage limit's delay counts from it.
pub(in crate::services::agents::workers) fn decode(
    line: &str,
    resume: bool,
    planned: Option<&str>,
    now: Timestamp,
) -> Result<(Option<bool>, LineEffect), ()> {
    let event: WorkerEvent = serde_json::from_str(line).map_err(|_| ())?;
    let plain = |name| LineEffect::new(Step::kind(name));
    let mut registered = None;
    let output = match event {
        WorkerEvent::Ready {
            resumed,
            model,
            api,
            base_url,
        } if resumed == resume && planned == Some(model.as_str()) => {
            registered = Some(true);
            LineEffect {
                change: RowChange::Destination { api, base_url },
                ..plain("init")
            }
        }
        WorkerEvent::Lost => {
            registered = Some(false);
            plain("system")
        }
        WorkerEvent::Unsupported => LineEffect {
            change: RowChange::Unsupported,
            ..plain("system")
        },
        WorkerEvent::ModelNotListed => LineEffect {
            change: RowChange::ModelNotListed,
            ..plain("system")
        },
        WorkerEvent::EffortNotListed => LineEffect {
            change: RowChange::EffortNotListed,
            ..plain("system")
        },
        WorkerEvent::RouteChanged => LineEffect {
            change: RowChange::RouteChanged,
            ..plain("system")
        },
        WorkerEvent::ProtocolFailed { frame, tool } => LineEffect {
            change: RowChange::ProtocolFailed(protocol_text(frame.as_deref(), tool.as_deref())),
            ..plain("system")
        },
        WorkerEvent::Ready { .. } | WorkerEvent::RegistrationFailed => LineEffect {
            change: RowChange::RegistrationFailed,
            ..plain("system")
        },
        WorkerEvent::Started => LineEffect {
            change: RowChange::TurnStarted {
                model: planned.map(str::to_owned),
            },
            ..plain("init")
        },
        WorkerEvent::ToolStart { id, name } => LineEffect {
            activity: tools(
                false,
                std::iter::once(ToolEvent::Opened {
                    id,
                    kind: CallKind::of(&name),
                    may_write: false,
                }),
            ),
            ..LineEffect::new(Step {
                kind: "tool_use",
                tool: Some(name),
                text_length: None,
            })
        },
        WorkerEvent::ToolEnd { id } => LineEffect {
            activity: tools(false, std::iter::once(ToolEvent::Closed { id })),
            ..plain("tool_result")
        },
        WorkerEvent::Finished {
            input,
            output,
            cache_read,
            cache_write,
            total_usd,
            baseline_usd,
            tokens_reported,
            error,
            retry_after_ms,
            resets_at,
            context_tokens,
            opening_context_tokens,
            context_window,
            model_calls,
        } => {
            let reached = input != 0 || output != 0 || cache_read != 0 || cache_write != 0;
            let resets_at = resets_at
                .and_then(|millis| Timestamp::from_millis(millis).ok())
                .or_else(|| {
                    retry_after_ms.and_then(|delay| now.checked_add(Duration::from_millis(delay)))
                });
            let error = error.as_deref().map(|cause| {
                let (text, wait, stop) = match cause {
                    "login" => ("The omp login of the model's provider is unavailable. Check the selected login in Settings → Accounts.", Some(TurnWait::Login), None),
                    "limit" => ("The omp login of the model's provider reached a usage limit.", Some(TurnWait::UsageLimit { kind: LimitKind::Usage, reset: None, resets_at }), None),
                    "network" => ("The model's provider is unreachable.", Some(TurnWait::Network), None),
                    "cost_cap" => ("omp sent no further request: the session reached its cost cap.", None, Some(TurnStop::CostCap)),
                    "context" => ("The session no longer fits the model's context window.", None, Some(TurnStop::ContextExhausted)),
                    "interrupted" => ("The turn was interrupted. Check the current fold records before continuing.", None, None),
                    "incomplete" => ("The reviewer returned without a decision or question. Check the proposal and ask the reviewer to finish.", None, None),
                    _ => ("The omp turn could not finish. Check the current fold records and the worker's assignment.", None, None),
                };
                TurnError {
                    text: text.to_owned(),
                    reached_model: reached,
                    wait,
                    stop,
                }
            });
            let totals = TurnTotals {
                reported_micro_usd: micro_usd(total_usd.unwrap_or_default()),
                cost_reported: total_usd.is_some_and(|cost| cost >= 0.0),
                tokens_reported,
                baseline_micro_usd: baseline_usd.map(micro_usd),
                input_tokens: input,
                output_tokens: output,
                cache_read_tokens: cache_read,
                cache_write_tokens: cache_write,
                model_calls,
                failed: error.is_some(),
                waited: error.as_ref().is_some_and(|err| err.wait.is_some()),
                ..TurnTotals::default()
            };
            LineEffect {
                activity: Activity::Settled,
                step: Step::kind(if error.is_some() {
                    "result_error"
                } else {
                    "result"
                }),
                change: RowChange::TurnEnded {
                    totals: Box::new(totals),
                    error: error.map(Box::new),
                    // The window of the planned model, so the hand-off point of its role can be reached.
                    windows: context_window
                        .filter(|window| *window > 0)
                        .zip(planned)
                        .map(|(window, model)| vec![(model.to_owned(), window)])
                        .unwrap_or_default(),
                    context: context_tokens,
                    opening: opening_context_tokens,
                },
                request: None,
                input: false,
            }
        }
    };
    Ok((registered, output))
}

#[cfg(test)]
mod tests {
    use super::*;

    const NOW: Timestamp = Timestamp::EPOCH;

    #[test]
    fn a_refused_omp_frame_fails_with_its_frame_and_tool_and_never_names_the_login() {
        let failed = |frame: Option<&str>, tool: Option<&str>| {
            let line = serde_json::to_string(&WorkerEvent::ProtocolFailed {
                frame: frame.map(str::to_owned),
                tool: tool.map(str::to_owned),
            })
            .unwrap();
            let (_, effect) = decode(&line, false, None, NOW).unwrap();
            let RowChange::ProtocolFailed(text) = effect.change else {
                panic!("a refused frame fails the worker");
            };
            text
        };
        let text = failed(Some("host_tool_call"), Some("create_proposal"));
        assert!(
            text.contains("at omp's host_tool_call frame for the tool create_proposal"),
            "{text}"
        );
        assert!(
            text.contains("omp-stderr.log")
                && text.contains("resume it in its session")
                && !text.contains("login"),
            "{text}"
        );
        assert!(failed(Some("closed"), None).contains("after omp's output ended"));
        assert!(failed(None, None).contains("before omp sent a frame"));
        let odd = failed(Some("frame\nwith text"), Some(&"t".repeat(65)));
        assert!(
            odd.contains("before omp sent a frame") && !odd.contains("with text"),
            "{odd}"
        );
    }

    #[test]
    fn substitute_models_and_silent_session_replacement_never_register() {
        const PLANNED: &str = "openai-codex/gpt-6.4";
        let ready = |resumed, model: &str| {
            serde_json::to_string(&WorkerEvent::Ready {
                resumed,
                model: model.to_owned(),
                api: "openai-codex-responses".to_owned(),
                base_url: "https://chatgpt.com/backend-api".to_owned(),
            })
            .unwrap()
        };
        for (resumed, model, planned) in [
            (true, "other", Some(PLANNED)),
            (true, "anthropic/claude-sonnet-5-5", Some(PLANNED)),
            (false, PLANNED, Some(PLANNED)),
            (true, PLANNED, None),
        ] {
            let (signal, effect) = decode(&ready(resumed, model), true, planned, NOW).unwrap();
            assert_eq!(signal, None);
            assert_eq!(effect.change, RowChange::RegistrationFailed);
        }
        let (signal, effect) = decode(&ready(true, PLANNED), true, Some(PLANNED), NOW).unwrap();
        assert_eq!(signal, Some(true));
        assert_eq!(
            effect.change,
            RowChange::Destination {
                api: "openai-codex-responses".to_owned(),
                base_url: "https://chatgpt.com/backend-api".to_owned(),
            }
        );
        let (_, started) = decode(r#"{"type":"started"}"#, true, Some(PLANNED), NOW).unwrap();
        assert_eq!(
            started.change,
            RowChange::TurnStarted {
                model: Some(PLANNED.to_owned())
            }
        );
        assert_eq!(
            decode(r#"{"type":"lost"}"#, true, Some(PLANNED), NOW)
                .unwrap()
                .0,
            Some(false)
        );
    }

    #[test]
    fn authenticated_usage_and_missing_cost_have_independent_coverage() {
        let event = WorkerEvent::Finished {
            input: 33,
            output: 7,
            cache_read: 15,
            cache_write: 20,
            total_usd: None,
            baseline_usd: Some(2.0),
            tokens_reported: true,
            error: Some("limit".to_owned()),
            retry_after_ms: None,
            resets_at: None,
            context_tokens: Some(35),
            opening_context_tokens: Some(20),
            context_window: Some(200),
            model_calls: Some(4),
        };
        let (_, effect) = decode(
            &serde_json::to_string(&event).unwrap(),
            false,
            Some("openai-codex/gpt-6.4"),
            NOW,
        )
        .unwrap();
        let RowChange::TurnEnded {
            totals,
            error,
            context,
            opening,
            windows,
        } = effect.change
        else {
            panic!("missing result")
        };
        assert_eq!((context, opening), (Some(35), Some(20)));
        assert_eq!(windows, [("openai-codex/gpt-6.4".to_owned(), 200)]);
        assert!(totals.tokens_reported && totals.waited && totals.failed);
        assert!(!totals.cost_reported);
        assert_eq!(totals.model_calls, Some(4));
        assert_eq!(
            (
                totals.input_tokens,
                totals.output_tokens,
                totals.cache_read_tokens,
                totals.cache_write_tokens
            ),
            (33, 7, 15, 20)
        );
        assert!(matches!(
            error.unwrap().wait,
            Some(TurnWait::UsageLimit { .. })
        ));
    }

    fn ended(
        error: &str,
        retry_after_ms: Option<u64>,
        resets_at: Option<i64>,
        now: Timestamp,
    ) -> TurnError {
        let event = WorkerEvent::Finished {
            input: 0,
            output: 0,
            cache_read: 0,
            cache_write: 0,
            total_usd: None,
            baseline_usd: None,
            tokens_reported: false,
            error: Some(error.to_owned()),
            retry_after_ms,
            resets_at,
            context_tokens: None,
            opening_context_tokens: None,
            context_window: None,
            model_calls: None,
        };
        let (_, effect) =
            decode(&serde_json::to_string(&event).unwrap(), false, None, now).unwrap();
        let RowChange::TurnEnded { error, .. } = effect.change else {
            panic!("missing result")
        };
        *error.unwrap()
    }

    #[test]
    fn an_omp_limit_keeps_the_reset_its_message_named_and_else_none() {
        let now = Timestamp::from_millis(1_800_000_000_000).unwrap();
        let reset = |error: TurnError| match error.wait {
            Some(TurnWait::UsageLimit {
                resets_at, reset, ..
            }) => {
                assert_eq!(reset, None, "omp gives no wording of the reset");
                resets_at
            }
            other => panic!("no usage limit: {other:?}"),
        };
        assert_eq!(reset(ended("limit", None, None, now)), None);
        assert_eq!(
            reset(ended("limit", Some(90_000), None, now)),
            Some(Timestamp::from_millis(1_800_000_090_000).unwrap()),
            "a delay counts from the read of the line"
        );
        assert_eq!(
            reset(ended("limit", None, Some(1_800_000_500_000), now)),
            Some(Timestamp::from_millis(1_800_000_500_000).unwrap())
        );
        // A process of an older fld sends no reset fields at all.
        let old = r#"{"type":"finished","input":0,"output":0,"cache_read":0,"cache_write":0,"total_usd":null,"baseline_usd":null,"tokens_reported":false,"error":"limit"}"#;
        assert!(decode(old, false, None, now).is_ok());
    }

    #[test]
    fn a_cost_cap_and_a_full_context_stop_without_a_wait() {
        let capped = ended("cost_cap", None, None, NOW);
        assert_eq!((capped.wait, capped.stop), (None, Some(TurnStop::CostCap)));
        let full = ended("context", None, None, NOW);
        assert_eq!(
            (full.wait, full.stop),
            (None, Some(TurnStop::ContextExhausted))
        );
        assert_eq!(ended("failed", None, None, NOW).stop, None);
    }
}
