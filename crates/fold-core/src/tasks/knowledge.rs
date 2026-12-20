use crate::error::{FoldError, codes};

/// The longest title of an entry, in characters: one line that a search lists.
pub const MAX_TITLE_CHARS: usize = 200;
/// The longest body of an entry, in characters. A lesson that needs more belongs in a document or a check.
pub const MAX_BODY_CHARS: usize = 4000;
/// The longest evidence or reason, in characters.
pub const MAX_NOTE_CHARS: usize = 2000;

/// What an entry is. An observation is a reusable, evidence-backed lesson an agent records; a rule is a standing instruction an agent proposes, which binds agents only once a person verifies it.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum KnowledgeKind {
    Observation,
    Rule,
}

impl KnowledgeKind {
    pub const fn as_str(self) -> &'static str {
        match self {
            KnowledgeKind::Observation => "observation",
            KnowledgeKind::Rule => "rule",
        }
    }

    pub fn parse(text: &str) -> Option<KnowledgeKind> {
        match text {
            "observation" => Some(KnowledgeKind::Observation),
            "rule" => Some(KnowledgeKind::Rule),
            _ => None,
        }
    }
}

/// Where an entry holds: the whole project, one area, one goal or one milestone.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum KnowledgeScope {
    Project,
    Area,
    Goal,
    Milestone,
}

impl KnowledgeScope {
    pub const fn as_str(self) -> &'static str {
        match self {
            KnowledgeScope::Project => "project",
            KnowledgeScope::Area => "area",
            KnowledgeScope::Goal => "goal",
            KnowledgeScope::Milestone => "milestone",
        }
    }

    pub fn parse(text: &str) -> Option<KnowledgeScope> {
        match text {
            "project" => Some(KnowledgeScope::Project),
            "area" => Some(KnowledgeScope::Area),
            "goal" => Some(KnowledgeScope::Goal),
            "milestone" => Some(KnowledgeScope::Milestone),
            _ => None,
        }
    }
}

/// A person's decision on an entry, or the supersession an agent records with its newer observation.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum KnowledgeAction {
    /// The person checked it: an observation is verified, and a rule becomes a project rule.
    Verify,
    /// It was never right: for a proposed rule, the person declines it.
    Reject,
    /// It held once and no longer does, with nothing in its place.
    Retire,
    /// A newer entry replaces it.
    Supersede,
}

impl KnowledgeAction {
    pub const fn as_str(self) -> &'static str {
        match self {
            KnowledgeAction::Verify => "verify",
            KnowledgeAction::Reject => "reject",
            KnowledgeAction::Retire => "retire",
            KnowledgeAction::Supersede => "supersede",
        }
    }

    pub fn parse(text: &str) -> Option<KnowledgeAction> {
        match text {
            "verify" => Some(KnowledgeAction::Verify),
            "reject" => Some(KnowledgeAction::Reject),
            "retire" => Some(KnowledgeAction::Retire),
            "supersede" => Some(KnowledgeAction::Supersede),
            _ => None,
        }
    }
}

/// Where an entry stands, from its decisions in order: unverified until a person verifies it, and ended once it is rejected, retired or superseded.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum KnowledgeStatus {
    Unverified,
    Verified,
    Rejected,
    Retired,
    Superseded,
}

impl KnowledgeStatus {
    pub const fn as_str(self) -> &'static str {
        match self {
            KnowledgeStatus::Unverified => "unverified",
            KnowledgeStatus::Verified => "verified",
            KnowledgeStatus::Rejected => "rejected",
            KnowledgeStatus::Retired => "retired",
            KnowledgeStatus::Superseded => "superseded",
        }
    }

    pub fn parse(text: &str) -> Option<KnowledgeStatus> {
        match text {
            "unverified" => Some(KnowledgeStatus::Unverified),
            "verified" => Some(KnowledgeStatus::Verified),
            "rejected" => Some(KnowledgeStatus::Rejected),
            "retired" => Some(KnowledgeStatus::Retired),
            "superseded" => Some(KnowledgeStatus::Superseded),
            _ => None,
        }
    }

    /// An entry that still holds: a search lists only these unless it asks for the ended ones.
    pub fn holds(self) -> bool {
        matches!(
            self,
            KnowledgeStatus::Unverified | KnowledgeStatus::Verified
        )
    }

    /// The status of an entry whose decisions are `actions`, oldest first.
    pub fn of(actions: impl IntoIterator<Item = KnowledgeAction>) -> KnowledgeStatus {
        actions
            .into_iter()
            .fold(KnowledgeStatus::Unverified, |_, action| match action {
                KnowledgeAction::Verify => KnowledgeStatus::Verified,
                KnowledgeAction::Reject => KnowledgeStatus::Rejected,
                KnowledgeAction::Retire => KnowledgeStatus::Retired,
                KnowledgeAction::Supersede => KnowledgeStatus::Superseded,
            })
    }
}

/// Whether agents treat the entry as a project rule: only a rule a person verified, which no later decision ended. A proposed rule, or an observation however well verified, is not one.
pub fn is_rule(kind: KnowledgeKind, status: KnowledgeStatus) -> bool {
    kind == KnowledgeKind::Rule && status == KnowledgeStatus::Verified
}

/// The status an entry takes when `action` is decided on it now. Each entry is verified at most once and ends at most once, so the history of an entry reads as one line; an entry that has ended takes no decision (`knowledge_closed`). A rejection reads only on an entry nobody verified yet: a verified entry that no longer holds is retired or superseded instead.
pub fn decide(
    current: KnowledgeStatus,
    action: KnowledgeAction,
) -> Result<KnowledgeStatus, FoldError> {
    if !current.holds() {
        return Err(FoldError::new(
            codes::KNOWLEDGE_CLOSED,
            format!(
                "the entry is {} and takes no more decisions",
                current.as_str()
            ),
        )
        .with_hint(
            "record a new observation or propose a new rule; its history stays with the entry",
        ));
    }
    match (current, action) {
        (KnowledgeStatus::Verified, KnowledgeAction::Verify) => Err(FoldError::new(
            codes::INVALID_REQUEST,
            "the entry is verified already",
        )
        .with_hint("retire or supersede it when it no longer holds")),
        (KnowledgeStatus::Verified, KnowledgeAction::Reject) => Err(FoldError::new(
            codes::INVALID_REQUEST,
            "a verified entry is retired or superseded, not rejected",
        )
        .with_hint("retire it, or supersede it with the entry that replaces it")),
        _ => Ok(KnowledgeStatus::of([action])),
    }
}

/// Checks one text field of an entry: not blank and at most `max` characters. `field` names it in the refusal; the text itself never goes in an error.
pub fn check_text(field: &'static str, text: &str, max: usize) -> Result<(), FoldError> {
    let count = text.chars().count();
    if text.trim().is_empty() || count > max {
        return Err(FoldError::new(
            codes::INVALID_REQUEST,
            format!("{field} must be 1 to {max} characters and not blank"),
        )
        .with_details([("field", serde_json::json!(field))])
        .with_hint(format!("pass a shorter, non-empty {field}")));
    }
    Ok(())
}

/// Words that each occur, in any case, in the title or the body; every entry matches an empty query.
pub fn matches(query: &str, title: &str, body: &str) -> bool {
    let title = title.to_lowercase();
    let body = body.to_lowercase();
    query
        .split_whitespace()
        .map(str::to_lowercase)
        .all(|word| title.contains(&word) || body.contains(&word))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn every_name_reads_back() {
        for kind in [KnowledgeKind::Observation, KnowledgeKind::Rule] {
            assert_eq!(KnowledgeKind::parse(kind.as_str()), Some(kind));
        }
        for scope in [
            KnowledgeScope::Project,
            KnowledgeScope::Area,
            KnowledgeScope::Goal,
            KnowledgeScope::Milestone,
        ] {
            assert_eq!(KnowledgeScope::parse(scope.as_str()), Some(scope));
        }
        for action in [
            KnowledgeAction::Verify,
            KnowledgeAction::Reject,
            KnowledgeAction::Retire,
            KnowledgeAction::Supersede,
        ] {
            assert_eq!(KnowledgeAction::parse(action.as_str()), Some(action));
        }
        for status in [
            KnowledgeStatus::Unverified,
            KnowledgeStatus::Verified,
            KnowledgeStatus::Rejected,
            KnowledgeStatus::Retired,
            KnowledgeStatus::Superseded,
        ] {
            assert_eq!(KnowledgeStatus::parse(status.as_str()), Some(status));
        }
        assert_eq!(KnowledgeKind::parse("memo"), None);
        assert_eq!(KnowledgeScope::parse("team"), None);
        assert_eq!(KnowledgeAction::parse("approve"), None);
        assert_eq!(KnowledgeStatus::parse("open"), None);
    }

    #[test]
    fn only_a_verified_rule_is_a_project_rule() {
        assert!(is_rule(KnowledgeKind::Rule, KnowledgeStatus::Verified));
        for status in [
            KnowledgeStatus::Unverified,
            KnowledgeStatus::Rejected,
            KnowledgeStatus::Retired,
            KnowledgeStatus::Superseded,
        ] {
            assert!(!is_rule(KnowledgeKind::Rule, status), "{status:?}");
        }
        assert!(!is_rule(
            KnowledgeKind::Observation,
            KnowledgeStatus::Verified
        ));
    }

    #[test]
    fn the_status_follows_the_decisions_in_order() {
        assert_eq!(KnowledgeStatus::of([]), KnowledgeStatus::Unverified);
        assert_eq!(
            KnowledgeStatus::of([KnowledgeAction::Verify]),
            KnowledgeStatus::Verified
        );
        assert_eq!(
            KnowledgeStatus::of([KnowledgeAction::Verify, KnowledgeAction::Supersede]),
            KnowledgeStatus::Superseded
        );
        assert_eq!(
            KnowledgeStatus::of([KnowledgeAction::Verify, KnowledgeAction::Retire]),
            KnowledgeStatus::Retired
        );
    }

    #[test]
    fn an_entry_is_verified_once_and_ends_once() {
        use KnowledgeAction::{Reject, Retire, Supersede, Verify};
        use KnowledgeStatus::{Rejected, Retired, Superseded, Unverified, Verified};
        assert_eq!(decide(Unverified, Verify).unwrap(), Verified);
        assert_eq!(decide(Unverified, Reject).unwrap(), Rejected);
        assert_eq!(decide(Unverified, Retire).unwrap(), Retired);
        assert_eq!(decide(Unverified, Supersede).unwrap(), Superseded);
        assert_eq!(decide(Verified, Retire).unwrap(), Retired);
        assert_eq!(decide(Verified, Supersede).unwrap(), Superseded);
        for action in [Verify, Reject] {
            assert_eq!(
                decide(Verified, action).unwrap_err().code(),
                codes::INVALID_REQUEST,
                "{action:?}"
            );
        }
        for ended in [Rejected, Retired, Superseded] {
            for action in [Verify, Reject, Retire, Supersede] {
                let refused = decide(ended, action).unwrap_err();
                assert_eq!(
                    refused.code(),
                    codes::KNOWLEDGE_CLOSED,
                    "{ended:?} {action:?}"
                );
                assert!(refused.hint().unwrap().contains("record a new observation"));
            }
        }
    }

    #[test]
    fn a_text_is_not_blank_and_not_too_long_and_never_echoed() {
        assert!(check_text("title", "Run the migrations first", MAX_TITLE_CHARS).is_ok());
        let long = "é".repeat(MAX_TITLE_CHARS + 1);
        for text in ["", "   ", long.as_str()] {
            let refused = check_text("title", text, MAX_TITLE_CHARS).unwrap_err();
            assert_eq!(refused.code(), codes::INVALID_REQUEST);
            assert!(!refused.to_string().contains('é'));
        }
        assert!(check_text("title", &"é".repeat(MAX_TITLE_CHARS), MAX_TITLE_CHARS).is_ok());
    }

    #[test]
    fn every_word_of_a_query_occurs_in_the_title_or_the_body() {
        assert!(matches("", "Migrations", "Run them first"));
        assert!(matches("migrations FIRST", "Migrations", "Run them first"));
        assert!(!matches("migrations seed", "Migrations", "Run them first"));
    }
}
