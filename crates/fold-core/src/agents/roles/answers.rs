use std::time::Duration;

use serde_json::Value;

use crate::time::Timestamp;

/// A human's answer to a worker's permission question.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum PermissionBehavior {
    Allow,
    Deny,
}

impl PermissionBehavior {
    pub fn as_str(self) -> &'static str {
        match self {
            PermissionBehavior::Allow => "allow",
            PermissionBehavior::Deny => "deny",
        }
    }

    pub fn parse(text: &str) -> Option<PermissionBehavior> {
        match text {
            "allow" => Some(PermissionBehavior::Allow),
            "deny" => Some(PermissionBehavior::Deny),
            _ => None,
        }
    }
}

/// Whether a permission question whose wait started at `asked_at` waited its `wait_minutes` at `now`: true from exactly `asked_at` plus the wait on, and false for a `now` before `asked_at`. The caller passes the later of the question's time and the project's latest resume as `asked_at`, so a pause never uses up a person's wait.
pub fn permission_wait_over(asked_at: Timestamp, now: Timestamp, wait_minutes: u64) -> bool {
    let wait = Duration::from_secs(wait_minutes.saturating_mul(60));
    now.duration_since(asked_at)
        .is_some_and(|waited| waited >= wait)
}

/// Who answered a permission question, and how.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PermissionAnswer<'a> {
    /// A named human allowed or denied the call, with an optional note to the worker.
    Human {
        allowed: bool,
        note: Option<&'a str>,
    },
    /// Nobody answered within the project's wait, so fold denied the call; `wait_minutes` is the wait when the caller knows it.
    WaitedOut { wait_minutes: Option<u64> },
}

/// The first user turn of a worker that fold resumed after a restart with a permission question answered: Claude Code drops an open `can_use_tool` request when its process ends and the resumed model sees the tool call as interrupted, so the answer arrives as text.
pub fn permission_answer_turn(tool: &str, input: &Value, answer: PermissionAnswer<'_>) -> String {
    let asked = format!("Before fold restarted you asked to use {tool} with this input: {input}.");
    match answer {
        PermissionAnswer::Human { allowed, note } => {
            let decision = if allowed {
                "The human allowed it. Run it again now."
            } else {
                "The human denied it. Do not run it; continue without it."
            };
            match note.map(str::trim).filter(|text| !text.is_empty()) {
                Some(note) => format!("{asked} {decision} The human's note: {note}"),
                None => format!("{asked} {decision}"),
            }
        }
        PermissionAnswer::WaitedOut { wait_minutes } => {
            let within = wait_minutes.map_or_else(
                || "in time".to_owned(),
                |minutes| format!("within {minutes} min"),
            );
            format!(
                "{asked} Nobody answered {within}, so fold denied it. Do not run it again: use one plain command in each Bash call, or Read or Grep, or continue without it."
            )
        }
    }
}

/// The first user turn of a worker that fold resumed after a restart with its `AskUserQuestion` call answered. `answers` holds each question with the human's answer, in the call's order.
pub fn ask_answer_turn(answers: &[(String, String)]) -> String {
    let lines: Vec<String> = answers
        .iter()
        .map(|(question, answer)| format!("\"{question}\": \"{answer}\""))
        .collect();
    format!(
        "Before fold restarted you asked the human a question. The human answered: {}. Continue with these answers in mind.",
        lines.join("; ")
    )
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::*;

    #[test]
    fn a_permission_wait_is_over_from_exactly_its_bound() {
        let at = |millis| Timestamp::from_millis(millis).unwrap();
        let asked = at(1_000_000);
        let bound = 1_000_000 + 2 * 60_000;
        assert!(!permission_wait_over(asked, at(bound - 1), 2));
        assert!(permission_wait_over(asked, at(bound), 2));
        assert!(permission_wait_over(asked, at(bound + 1), 2));
        assert!(
            !permission_wait_over(asked, at(999_999), 2),
            "a now before the question"
        );
        assert!(permission_wait_over(asked, asked, 0));
        assert!(!permission_wait_over(
            asked,
            at(253_402_300_799_999),
            u64::MAX
        ));
    }

    #[test]
    fn behaviors_round_trip_their_names() {
        for behavior in [PermissionBehavior::Allow, PermissionBehavior::Deny] {
            assert_eq!(PermissionBehavior::parse(behavior.as_str()), Some(behavior));
        }
        assert_eq!(PermissionBehavior::parse("maybe"), None);
    }

    #[test]
    fn a_permission_answer_names_the_call_and_who_decided() {
        let input = json!({"command": "make deploy"});
        let human = |allowed, note| PermissionAnswer::Human { allowed, note };
        let allowed = permission_answer_turn("Bash", &input, human(true, None));
        assert_eq!(
            allowed,
            r#"Before fold restarted you asked to use Bash with this input: {"command":"make deploy"}. The human allowed it. Run it again now."#
        );
        let denied = permission_answer_turn("Bash", &input, human(false, Some(" use staging ")));
        assert!(
            denied.ends_with("Do not run it; continue without it. The human's note: use staging")
        );
        let blank = permission_answer_turn("Bash", &input, human(false, Some("  ")));
        assert!(blank.ends_with("continue without it."));
        let waited = permission_answer_turn(
            "Bash",
            &input,
            PermissionAnswer::WaitedOut {
                wait_minutes: Some(2),
            },
        );
        assert_eq!(
            waited,
            r#"Before fold restarted you asked to use Bash with this input: {"command":"make deploy"}. Nobody answered within 2 min, so fold denied it. Do not run it again: use one plain command in each Bash call, or Read or Grep, or continue without it."#
        );
        assert!(!waited.contains("human"));
        let unknown = permission_answer_turn(
            "Bash",
            &input,
            PermissionAnswer::WaitedOut { wait_minutes: None },
        );
        assert!(unknown.contains("Nobody answered in time, so fold denied it."));
    }

    #[test]
    fn an_ask_answer_lists_each_question_and_answer() {
        let turn = ask_answer_turn(&[
            ("Which colour?".to_owned(), "Red".to_owned()),
            ("Which size?".to_owned(), "large".to_owned()),
        ]);
        assert_eq!(
            turn,
            r#"Before fold restarted you asked the human a question. The human answered: "Which colour?": "Red"; "Which size?": "large". Continue with these answers in mind."#
        );
    }
}
