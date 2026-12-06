use serde_json::json;

use crate::FoldError;
use crate::error::codes;

use super::{PolicyDenied, Starter};

/// The longest text of [`UserWords`], in characters. The words are a quote of the user's instruction for one action, so they may be longer than a hold reason (500) but stay far shorter than a request text (20000).
pub const MAX_USER_WORDS_CHARS: usize = 2000;

/// The user's own words for one action, which the main agent quotes from the user's instruction. They are trimmed, at most [`MAX_USER_WORDS_CHARS`] characters and never empty, so an action that only the user decides carries the instruction that decided it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct UserWords(String);

impl UserWords {
    /// Refuses with `user_words_required` a text that shows nothing: empty, or only white space and invisible format characters such as U+200B. Refuses with `invalid_request` a text longer than [`MAX_USER_WORDS_CHARS`]. The error never repeats the text.
    pub fn parse(text: &str) -> Result<Self, FoldError> {
        let words = text.trim();
        if words.chars().all(|c| c.is_whitespace() || is_invisible(c)) {
            return Err(FoldError::new(
                codes::USER_WORDS_REQUIRED,
                "user_words shows no text",
            )
            .with_details([("field", json!("user_words"))])
            .with_hint("quote the user's instruction for this call as user_words; without one, ask the user"));
        }
        if words.chars().count() > MAX_USER_WORDS_CHARS {
            return Err(FoldError::new(
                codes::INVALID_REQUEST,
                format!("user_words must be at most {MAX_USER_WORDS_CHARS} characters"),
            )
            .with_details([
                ("field", json!("user_words")),
                ("max_chars", json!(MAX_USER_WORDS_CHARS)),
            ])
            .with_hint("quote only the part of the user's instruction that decides this call"));
        }
        Ok(Self(words.to_owned()))
    }

    pub fn as_str(&self) -> &str {
        &self.0
    }
}

/// Format and filler characters that a screen shows as nothing, so text made only of them is as empty as white space.
fn is_invisible(c: char) -> bool {
    matches!(
        c,
        '\u{00AD}'
            | '\u{034F}'
            | '\u{061C}'
            | '\u{115F}'
            | '\u{1160}'
            | '\u{17B4}'
            | '\u{17B5}'
            | '\u{180B}'..='\u{180F}'
            | '\u{200B}'..='\u{200F}'
            | '\u{202A}'..='\u{202E}'
            | '\u{2060}'..='\u{206F}'
            | '\u{3164}'
            | '\u{FE00}'..='\u{FE0F}'
            | '\u{FEFF}'
            | '\u{FFA0}'
    )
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

/// [`human_or_main_with_words`] for a gate that stores who relayed the user's words: `Some(words)` when the main agent passes, `None` when a human passes, because a human's own word needs no relay.
pub(super) fn relayed_words<'w>(
    starter: &Starter,
    words: Option<&'w UserWords>,
    refused: PolicyDenied,
) -> Result<Option<&'w UserWords>, PolicyDenied> {
    human_or_main_with_words(starter, words, refused)?;
    Ok(words.filter(|_| *starter == Starter::MainAgent))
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
    }

    #[test]
    fn words_that_show_nothing_are_refused() {
        for text in [
            "",
            " \t\r\n ",
            "\u{200B}",
            "\u{200B}\u{200C}\u{200D}\u{2060}\u{FEFF}",
            " \u{FEFF} \u{200B}\n",
            "\u{00A0}\u{3000}\u{00AD}",
        ] {
            let error = UserWords::parse(text).unwrap_err();
            assert_eq!(error.code(), codes::USER_WORDS_REQUIRED, "{text:?}");
            assert!(error.hint().unwrap().contains("user_words"));
        }
        let joined = UserWords::parse("\u{200B}ok\u{200D}").unwrap();
        assert_eq!(joined.as_str(), "\u{200B}ok\u{200D}");
    }

    #[test]
    fn words_are_counted_in_characters_up_to_the_limit() {
        let longest = "a".repeat(MAX_USER_WORDS_CHARS);
        assert_eq!(UserWords::parse(&longest).unwrap().as_str(), longest);
        let padded = format!("  {longest}\n");
        assert_eq!(UserWords::parse(&padded).unwrap().as_str(), longest);

        let wide = "ö".repeat(MAX_USER_WORDS_CHARS);
        assert!(wide.len() > MAX_USER_WORDS_CHARS);
        assert_eq!(UserWords::parse(&wide).unwrap().as_str(), wide);

        for text in [
            "a".repeat(MAX_USER_WORDS_CHARS + 1),
            "ö".repeat(MAX_USER_WORDS_CHARS + 1),
        ] {
            let error = UserWords::parse(&text).unwrap_err();
            assert_eq!(error.code(), codes::INVALID_REQUEST);
            assert_eq!(error.details().unwrap()["field"], json!("user_words"));
            assert_eq!(
                error.details().unwrap()["max_chars"],
                json!(MAX_USER_WORDS_CHARS)
            );
            assert!(!error.message().contains(text.as_str()));
        }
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

    #[test]
    fn only_the_main_agent_relays_the_words() {
        let refused = || PolicyDenied {
            code: codes::HUMAN_REQUIRED,
            message: "refused",
            hint: "ask",
        };
        let words = UserWords::parse("yes").unwrap();
        assert_eq!(
            relayed_words(&Starter::MainAgent, Some(&words), refused()),
            Ok(Some(&words))
        );
        assert_eq!(
            relayed_words(&Starter::Human, Some(&words), refused()),
            Ok(None)
        );
        assert_eq!(relayed_words(&Starter::Human, None, refused()), Ok(None));
        assert_eq!(
            relayed_words(&Starter::MainAgent, None, refused())
                .unwrap_err()
                .code(),
            codes::USER_WORDS_REQUIRED
        );
        assert_eq!(
            relayed_words(&Starter::ShortLived, Some(&words), refused()),
            Err(refused())
        );
    }
}
