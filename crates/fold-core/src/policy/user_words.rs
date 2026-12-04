use crate::error::codes;

use super::{PolicyDenied, Starter};

/// The user's own words for one action, which the main agent quotes from the user's instruction. They are trimmed and never empty, so an action that only the user decides carries the instruction that decided it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct UserWords(String);

impl UserWords {
    /// `None` for a text that is empty or only white space.
    pub fn parse(text: &str) -> Option<Self> {
        let words = text.trim();
        (!words.is_empty()).then(|| Self(words.to_owned()))
    }

    pub fn as_str(&self) -> &str {
        &self.0
    }
}

/// Some corrections belong to the user alone: a human makes them, and the main agent makes them only when the call carries the user's words for it, never on an inference or because a lead asks. Every other starter gets `refused`, the refusal of the calling gate.
pub(super) fn human_or_main_with_words(
    starter: &Starter,
    words: Option<&UserWords>,
    refused: PolicyDenied,
) -> Result<(), PolicyDenied> {
    match (starter, words) {
        (Starter::Human, _) | (Starter::MainAgent, Some(_)) => Ok(()),
        (Starter::MainAgent, None) => Err(PolicyDenied {
            code: codes::USER_WORDS_REQUIRED,
            message: "the main agent does this only with the user's own words for it",
            hint: "quote the user's instruction for this call as user_words; without one, ask the user",
        }),
        _ => Err(refused),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::agents::AreaName;

    #[test]
    fn words_are_trimmed_and_never_empty() {
        assert_eq!(
            UserWords::parse("  clear the mark of T-12 \n")
                .unwrap()
                .as_str(),
            "clear the mark of T-12"
        );
        assert_eq!(
            UserWords::parse("ja, öffne T-3").unwrap().as_str(),
            "ja, öffne T-3"
        );
        assert_eq!(UserWords::parse(""), None);
        assert_eq!(UserWords::parse(" \t\r\n "), None);
    }

    #[test]
    fn a_human_or_the_main_agent_with_words_passes() {
        let refused = || PolicyDenied {
            code: codes::HUMAN_REQUIRED,
            message: "refused",
            hint: "ask",
        };
        let words = UserWords::parse("yes").unwrap();
        for words in [None, Some(&words)] {
            assert!(human_or_main_with_words(&Starter::Human, words, refused()).is_ok());
        }
        assert!(human_or_main_with_words(&Starter::MainAgent, Some(&words), refused()).is_ok());
        let without = human_or_main_with_words(&Starter::MainAgent, None, refused()).unwrap_err();
        assert_eq!(without.code(), codes::USER_WORDS_REQUIRED);
        assert!(without.hint().contains("user_words"));
        for starter in [
            Starter::Unsupervised,
            Starter::AreaLead(AreaName::parse("web").unwrap()),
            Starter::ReviewLead,
            Starter::ShortLived,
            Starter::System,
        ] {
            let denied = human_or_main_with_words(&starter, Some(&words), refused()).unwrap_err();
            assert_eq!(denied, refused(), "{starter:?}");
        }
    }
}
