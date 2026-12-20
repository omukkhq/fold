use std::time::Duration;

use crate::time::Timestamp;

/// Why a turn stopped for a cause that no timed retry passes and no other login of the same provider is sure to fix: a spend limit, or a context too long for the model. fold never runs such a turn again by itself; a person acts first. Neither is a usage limit, which resets by itself.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub enum TurnStop {
    /// A spend limit or cost cap: omp's `session.maxCost`, or the monthly spend limit or the usage credits of the account.
    CostCap,
    /// The session's context no longer fits the model's context window.
    ContextExhausted,
}

impl TurnStop {
    pub const ALL: [Self; 2] = [Self::CostCap, Self::ContextExhausted];

    pub fn as_str(self) -> &'static str {
        match self {
            Self::CostCap => "cost_cap",
            Self::ContextExhausted => "context_exhausted",
        }
    }

    pub fn parse(text: &str) -> Option<Self> {
        Self::ALL.into_iter().find(|stop| stop.as_str() == text)
    }

    /// What the human does about the turns that stopped. Both keep the worker's claims and assignment.
    pub fn hint(self) -> &'static str {
        match self {
            Self::CostCap => COST_CAP_HINT,
            Self::ContextExhausted => CONTEXT_EXHAUSTED_HINT,
        }
    }
}

/// What a human knows and can do of turns that stopped at a spend limit.
pub const COST_CAP_HINT: &str = "fold runs no turn of these workers again by itself, and a message to one of them waits, because a spend limit does not reset on a retry; raise the limit or wait for its period to end, then continue each worker in its own session in Needs you or with fld worker continue, or restart it in a new session; either step gives it the messages that waited. Or pause the agents to start no new paid work";

/// What a human knows and can do of a turn whose context no longer fits the model.
pub const CONTEXT_EXHAUSTED_HINT: &str = "fold runs no turn of this worker again, and a message to it waits, because the same context fails again; restart the worker in a new session, which gives it the messages that waited: it keeps its claims, tasks and proposals";

/// The starts of Claude Code's messages at a spend limit, after an optional `API Error: `. Claude Code 2.1.353 says `You've hit your monthly spend limit` and `You're out of usage credits`; an API key with no credit gets `Credit balance is too low`.
const COST_CAP_TEXTS: [&str; 3] = [
    "You've hit your monthly spend limit",
    "You're out of usage credits",
    "Credit balance is too low",
];

/// The start of Claude Code's message when the context does not fit the model, after an optional `API Error: `.
const CONTEXT_TEXT: &str = "Prompt is too long";

/// What a turn that ended with Claude Code's `text`, cleaned as [`crate::turn_errors::error_text`] cleans it, stopped for; `None` for any other text. Only the start of the first line counts. A typographic apostrophe counts as a plain one.
pub fn turn_stop(text: &str) -> Option<TurnStop> {
    let text = text.trim_start().replace('\u{2019}', "'");
    let first = text.lines().next().unwrap_or_default();
    let first = first.strip_prefix("API Error: ").unwrap_or(first);
    if COST_CAP_TEXTS.iter().any(|start| first.starts_with(start)) {
        return Some(TurnStop::CostCap);
    }
    first
        .starts_with(CONTEXT_TEXT)
        .then_some(TurnStop::ContextExhausted)
}

/// Lowercase parts of the providers' messages when a request does not fit the model's context window, from the ones omp 19.8.2 classifies as such. Its looser `too many tokens` and `token limit exceeded` are left out, since a rate limit per minute can say them.
const CONTEXT_PARTS: [&str; 14] = [
    "prompt is too long",
    "input is too long for requested model",
    "exceeds the context window",
    "maximum context length is",
    "exceeds the available context size",
    "context_length_exceeded",
    "context length exceeded",
    "context_window_exceeded",
    "model_context_window_exceeded",
    "greater than the context length",
    "context window exceeds limit",
    "exceeded model token limit",
    "reduce the length of the messages",
    "prompt filled the context window",
];

/// Whether a provider's error `message` says that the request did not fit the model's context window.
pub fn context_exhausted(message: &str) -> bool {
    let message = message.to_ascii_lowercase();
    CONTEXT_PARTS.iter().any(|part| message.contains(part))
}

/// When a provider's message says its limit resets: after a delay from the time fold saw the message, or at an instant.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ResetHint {
    After(Duration),
    At(Timestamp),
}

impl ResetHint {
    /// The reset instant, a delay counted from `seen`, the time fold saw the message.
    pub fn instant(self, seen: Timestamp) -> Option<Timestamp> {
        match self {
            Self::After(delay) => seen.checked_add(delay),
            Self::At(at) => Some(at),
        }
    }
}

/// The longest delay fold takes from a provider's message, so a misread number never holds a wait for longer.
pub const MAX_RESET_DELAY: Duration = Duration::from_secs(31 * 24 * 60 * 60);

/// The phrases before a delay in the providers' messages, lowercase: omp's own `Try again in ~12 min.` for a ChatGPT usage limit, `Please retry in 3.5s` and `resets in 2h 10m`.
const DELAY_PHRASES: [&str; 4] = ["try again in", "retry in", "resets in", "reset in"];

/// The phrases before an RFC 3339 instant, lowercase.
const INSTANT_PHRASES: [&str; 3] = ["reset at", "resets at", "will reset at"];

/// The reset a provider's error `message` names, as omp passes it on; `None` when it names none, which is the common case, since omp's error frames carry no reset field. A delay of zero or longer than [`MAX_RESET_DELAY`] is no reset.
pub fn reset_hint(message: &str) -> Option<ResetHint> {
    let lower = message.to_ascii_lowercase();
    for phrase in INSTANT_PHRASES {
        if let Some(at) = lower.find(phrase) {
            let rest = message[at + phrase.len()..].trim_start();
            let end = rest
                .find(|c: char| c.is_whitespace() || c == ',' || c == ';' || c == ')')
                .unwrap_or(rest.len());
            let word = rest[..end].trim_end_matches('.');
            if let Ok(instant) = Timestamp::parse_rfc3339(word) {
                return Some(ResetHint::At(instant));
            }
        }
    }
    for phrase in DELAY_PHRASES {
        let Some(at) = lower.find(phrase) else {
            continue;
        };
        if let Some(delay) = delay_of(&lower[at + phrase.len()..])
            && !delay.is_zero()
            && delay <= MAX_RESET_DELAY
        {
            return Some(ResetHint::After(delay));
        }
    }
    None
}

/// The delay at the start of `text`, such as ` ~12 min.`, ` 3.5s` or ` 2h 10m`: one or more numbers, each with its unit.
fn delay_of(text: &str) -> Option<Duration> {
    let mut rest = text.trim_start().trim_start_matches('~').trim_start();
    let mut total = Duration::ZERO;
    let mut parts = 0;
    loop {
        let digits = rest
            .find(|c: char| !(c.is_ascii_digit() || c == '.'))
            .unwrap_or(rest.len());
        if digits == 0 {
            break;
        }
        let Ok(number) = rest[..digits].parse::<f64>() else {
            break;
        };
        let after = rest[digits..].trim_start();
        let unit_len = after
            .find(|c: char| !c.is_ascii_alphabetic())
            .unwrap_or(after.len());
        let seconds = match &after[..unit_len] {
            "ms" => 0.001,
            "s" | "sec" | "secs" | "second" | "seconds" => 1.0,
            "m" | "min" | "mins" | "minute" | "minutes" => 60.0,
            "h" | "hr" | "hrs" | "hour" | "hours" => 3600.0,
            "d" | "day" | "days" => 86_400.0,
            _ => break,
        };
        total = total.checked_add(Duration::try_from_secs_f64(number * seconds).ok()?)?;
        parts += 1;
        rest = after[unit_len..].trim_start();
    }
    (parts > 0).then_some(total)
}

/// The words a person reads when no reset of a usage limit is known.
pub const RESET_UNKNOWN: &str = "Reset time unknown";

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn claude_codes_spend_and_context_texts_are_stops_and_limits_are_not() {
        for text in [
            "You've hit your monthly spend limit · Run /usage-credits to raise it",
            "You\u{2019}re out of usage credits. Run /usage-credits to continue",
            "API Error: Credit balance is too low",
        ] {
            assert_eq!(turn_stop(text), Some(TurnStop::CostCap), "{text}");
        }
        assert_eq!(
            turn_stop("Prompt is too long"),
            Some(TurnStop::ContextExhausted)
        );
        assert_eq!(
            turn_stop("API Error: Prompt is too long: 210000 tokens > 200000 maximum"),
            Some(TurnStop::ContextExhausted)
        );
        for other in [
            "You've hit your weekly limit · resets Mon 12:00am",
            "Claude AI usage limit reached|1789999200",
            "The tool said: Prompt is too long",
            "API Error: 529",
        ] {
            assert_eq!(turn_stop(other), None, "{other}");
        }
    }

    #[test]
    fn provider_context_messages_are_context_exhaustion() {
        for message in [
            "prompt is too long: 213000 tokens > 200000 maximum",
            "This model's maximum context length is 128000 tokens. However, your messages resulted in 130000 tokens.",
            "Your input exceeds the context window of this model.",
            "context_length_exceeded",
            "Model returned no content: prompt filled the context window; raise Ollama num_ctx or shorten the prompt.",
        ] {
            assert!(context_exhausted(message), "{message}");
        }
        for message in [
            "You have hit your ChatGPT usage limit (plus plan).",
            "rate_limit_error: This request would exceed your account's rate limit.",
            "",
        ] {
            assert!(!context_exhausted(message), "{message}");
        }
    }

    #[test]
    fn a_reset_is_read_only_where_the_message_names_one() {
        let minutes = |n: u64| Some(ResetHint::After(Duration::from_secs(n * 60)));
        assert_eq!(
            reset_hint("You have hit your ChatGPT usage limit (plus plan). Try again in ~123 min."),
            minutes(123)
        );
        assert_eq!(
            reset_hint("ChatGPT rate limit exceeded. Try again in ~0 min."),
            None,
            "a zero delay names no reset"
        );
        assert_eq!(
            reset_hint("Resource exhausted. Please retry in 3.5s."),
            Some(ResetHint::After(Duration::from_millis(3500)))
        );
        assert_eq!(reset_hint("Your quota resets in 2h 10m"), minutes(130));
        assert_eq!(
            reset_hint("Daily quota exhausted; it will reset at 2026-12-20T00:00:00Z."),
            Some(ResetHint::At(
                Timestamp::parse_rfc3339("2026-12-20T00:00:00Z").unwrap()
            ))
        );
        assert_eq!(
            reset_hint("Try again in 400 days"),
            None,
            "a delay past the cap is no reset"
        );
        for none in [
            "rate_limit_error: This request would exceed your account's rate limit. Please try again later.",
            "You have hit your ChatGPT usage limit (plus plan).",
            "try again in a while",
            "",
        ] {
            assert_eq!(reset_hint(none), None, "{none}");
        }
    }

    #[test]
    fn a_delay_counts_from_the_time_fold_saw_it() {
        let seen = Timestamp::from_millis(1_000_000).unwrap();
        assert_eq!(
            ResetHint::After(Duration::from_secs(60)).instant(seen),
            Some(Timestamp::from_millis(1_060_000).unwrap())
        );
        let at = Timestamp::from_millis(5).unwrap();
        assert_eq!(ResetHint::At(at).instant(seen), Some(at));
    }

    #[test]
    fn every_stop_reads_back_and_has_its_own_hint() {
        for stop in TurnStop::ALL {
            assert_eq!(TurnStop::parse(stop.as_str()), Some(stop));
            assert!(!stop.hint().is_empty());
        }
        assert_ne!(TurnStop::CostCap.hint(), TurnStop::ContextExhausted.hint());
        assert_eq!(TurnStop::parse("usage_limit"), None);
    }
}
