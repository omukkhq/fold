use std::collections::BTreeMap;

use crate::TaskId;

/// Whether `byte` may be part of a key: an ASCII letter or digit, `-` or `_`. It is the one character rule for plan keys and draft card keys, and it finds where a mention of a key ends.
fn is_key_byte(byte: u8) -> bool {
    byte.is_ascii_alphanumeric() || matches!(byte, b'-' | b'_')
}

/// The longest plan key or draft card key, in bytes.
const MAX_KEY_LEN: usize = 32;

/// The rule of [`valid_key`] as every refusal of a key words it. It is a macro, so `concat!` can build the constant hints from it.
macro_rules! key_rule {
    () => {
        "1 to 32 letters, digits, - or _, and not in the form of a task id such as T-12"
    };
}

pub(crate) use key_rule;

/// Whether `key` may name a task of a plan or a card of a draft: 1 to [`MAX_KEY_LEN`] key characters that are not a task id, so a mention `#<key>` never reads as one of an existing task.
pub(crate) fn valid_key(key: &str) -> bool {
    !key.is_empty()
        && key.len() <= MAX_KEY_LEN
        && key.bytes().all(is_key_byte)
        && key.parse::<TaskId>().is_err()
}

/// The text with each mention `#<key>` of a key in `ids` replaced by `#T-n`, or `None` when no mention changes, so a plan's tasks can name each other before they have ids.
///
/// A mention is a `#` and the whole run of key characters after it, matched exactly and case-sensitively, so `#d1` never matches inside `#d10`. A run that is a task id, such as `#T-12`, is never replaced, even when `ids` holds it as a key, as a stored draft may. These are no mention and stay as written:
/// - a `#` after a letter, a digit, `_`, `-`, `/`, `.` or another `#`, as in an identifier, a path or a URL fragment such as `page.html#d1`;
/// - a `#` followed by a space or another `#`, as a Markdown heading is;
/// - a run followed by `/`, by `.` and a letter or digit, or by a non-ASCII letter or digit, as in `#d1/path`, `#d1.rs` or `#d1é`; a `.` that ends a sentence is no part of the run;
/// - text in an inline code span, which a run of backticks opens and the next run of the same number of backticks closes (an unclosed run is plain text), and in a fenced code block, which a line of three or more backticks or tildes opens and a line of at least as many of the same character closes (an unclosed fence runs to the end of the text).
///
/// Every byte the scan stops at is ASCII, so each slice starts and ends on a char boundary.
pub fn replace_plan_keys(text: &str, ids: &BTreeMap<&str, TaskId>) -> Option<String> {
    let bytes = text.as_bytes();
    let mut out = String::new();
    let mut copied = 0;
    let mut at = 0;
    while at < bytes.len() {
        if (at == 0 || bytes[at - 1] == b'\n')
            && let Some(end) = fenced_block_end(bytes, at)
        {
            at = end;
            continue;
        }
        match bytes[at] {
            b'`' => {
                let ticks = run_of(bytes, at, b'`');
                at = code_span_end(bytes, at + ticks, ticks).unwrap_or(at + ticks);
            }
            b'#' => {
                let start = at + 1;
                let end = start
                    + bytes[start..]
                        .iter()
                        .take_while(|b| is_key_byte(**b))
                        .count();
                let key = &text[start..end];
                if key.parse::<TaskId>().is_err()
                    && let Some(id) = ids.get(key)
                    && opens_mention(text, at)
                    && closes_mention(text, end)
                {
                    out.push_str(&text[copied..start]);
                    out.push_str(&id.to_string());
                    copied = end;
                }
                at = end;
            }
            _ => at += 1,
        }
    }
    if copied == 0 {
        return None;
    }
    out.push_str(&text[copied..]);
    Some(out)
}

/// Whether the `#` at byte `at` follows nothing that joins it to a word, a path or another `#`.
fn opens_mention(text: &str, at: usize) -> bool {
    text[..at].chars().next_back().is_none_or(|before| {
        !(before.is_alphanumeric() || matches!(before, '_' | '-' | '/' | '.' | '#'))
    })
}

/// Whether the run of key characters that ends at byte `end` is a whole token, not the start of a word, a path or a file name.
fn closes_mention(text: &str, end: usize) -> bool {
    let mut after = text[end..].chars();
    match after.next() {
        None => true,
        Some('/') => false,
        Some('.') => !after.next().is_some_and(char::is_alphanumeric),
        Some(next) => !next.is_alphanumeric(),
    }
}

/// The number of `byte` in a row from `at`.
fn run_of(bytes: &[u8], at: usize, byte: u8) -> usize {
    bytes[at..].iter().take_while(|b| **b == byte).count()
}

/// The byte after the run of exactly `ticks` backticks that closes a code span whose content starts at `from`.
fn code_span_end(bytes: &[u8], from: usize, ticks: usize) -> Option<usize> {
    let mut at = from;
    while at < bytes.len() {
        if bytes[at] == b'`' {
            let run = run_of(bytes, at, b'`');
            if run == ticks {
                return Some(at + run);
            }
            at += run;
        } else {
            at += 1;
        }
    }
    None
}

/// The fence character and its count when the line at `at` is a fence: at most three spaces, then three or more backticks or tildes.
fn fence_at(bytes: &[u8], at: usize) -> Option<(u8, usize)> {
    let indent = run_of(bytes, at, b' ');
    if indent > 3 {
        return None;
    }
    let start = at + indent;
    let mark = *bytes.get(start)?;
    if mark != b'`' && mark != b'~' {
        return None;
    }
    let count = run_of(bytes, start, mark);
    (count >= 3).then_some((mark, count))
}

/// The byte after the fenced code block that opens on the line at `at`: the start of the line after its closing fence, or the end of the text.
fn fenced_block_end(bytes: &[u8], at: usize) -> Option<usize> {
    let (mark, count) = fence_at(bytes, at)?;
    let mut line = next_line(bytes, at);
    while let Some(start) = line {
        let next = next_line(bytes, start);
        let end = next.unwrap_or(bytes.len());
        if let Some((close, closing)) = fence_at(bytes, start)
            && close == mark
            && closing >= count
            && rest_is_blank(&bytes[start..end], mark)
        {
            return Some(end);
        }
        line = next;
    }
    Some(bytes.len())
}

/// Whether a closing fence line holds only the fence and white space.
fn rest_is_blank(line: &[u8], mark: u8) -> bool {
    line.iter()
        .skip_while(|b| **b == b' ')
        .skip_while(|b| **b == mark)
        .all(u8::is_ascii_whitespace)
}

/// The start of the line after the one that holds `at`.
fn next_line(bytes: &[u8], at: usize) -> Option<usize> {
    bytes[at..]
        .iter()
        .position(|b| *b == b'\n')
        .map(|offset| at + offset + 1)
}

#[cfg(test)]
mod tests {
    use proptest::prelude::*;

    use super::*;

    fn ids() -> BTreeMap<&'static str, TaskId> {
        [("d1", 7), ("d10", 8), ("api-v2", 9)]
            .into_iter()
            .map(|(key, number)| (key, TaskId::from_number(number).unwrap()))
            .collect()
    }

    fn replaced(text: &str) -> String {
        replace_plan_keys(text, &ids()).unwrap_or_else(|| text.to_owned())
    }

    #[test]
    fn a_whole_run_matches_exactly() {
        assert_eq!(replaced("after #d1 and #d10"), "after #T-7 and #T-8");
        assert_eq!(replaced("#d100 and #d"), "#d100 and #d");
        assert_eq!(replaced("#D1 and #api-v2"), "#D1 and #T-9");
    }

    #[test]
    fn a_key_in_the_form_of_a_task_id_is_never_replaced() {
        let ids: BTreeMap<&str, TaskId> = [("T-5", 7), ("d1", 8)]
            .into_iter()
            .map(|(key, number)| (key, TaskId::from_number(number).unwrap()))
            .collect();
        assert_eq!(replace_plan_keys("#T-5", &ids), None);
        assert_eq!(
            replace_plan_keys("#T-5 needs #d1, not #T-5.", &ids).as_deref(),
            Some("#T-5 needs #T-8, not #T-5.")
        );
    }

    #[test]
    fn a_key_is_refused_exactly_when_it_parses_as_a_task_id() {
        for (key, is_task_id) in [
            ("T-5", true),
            ("t-5", false),
            ("T-0", false),
            ("T-05", false),
            ("T-4294967296", false),
            ("t5", false),
            ("d1", false),
            ("c-1", false),
        ] {
            assert_eq!(key.parse::<TaskId>().is_ok(), is_task_id, "{key}");
            assert_eq!(valid_key(key), !is_task_id, "{key}");
        }
    }

    #[test]
    fn a_key_holds_1_to_32_key_characters() {
        assert!(key_rule!().starts_with(&format!("1 to {MAX_KEY_LEN} ")));
        assert!(valid_key(&"k".repeat(32)));
        assert!(valid_key("a_B-9"));
        for key in ["", "c 1", "é", "a.b", "#d1", &"k".repeat(33)] {
            assert!(!valid_key(key), "{key}");
        }
    }

    #[test]
    fn a_key_at_the_start_and_the_end_of_the_text_is_replaced() {
        assert_eq!(replaced("#d1 needs #d10"), "#T-7 needs #T-8");
        assert_eq!(replaced("#d1"), "#T-7");
    }

    #[test]
    fn punctuation_after_a_mention_ends_it() {
        assert_eq!(replaced("Wait for #d1."), "Wait for #T-7.");
        assert_eq!(replaced("#d1, then (#d10)"), "#T-7, then (#T-8)");
        assert_eq!(replaced("#d1: done; #d10!"), "#T-7: done; #T-8!");
    }

    #[test]
    fn identifiers_paths_and_fragments_stay() {
        for text in [
            "x#d1",
            "a/#d1",
            "page.html#d1",
            "a_#d1 b-#d1",
            "#d1/path",
            "#d1.rs",
            "##d1",
        ] {
            assert_eq!(replace_plan_keys(text, &ids()), None, "{text}");
        }
    }

    #[test]
    fn an_existing_task_id_and_a_heading_stay() {
        assert_eq!(replace_plan_keys("See #T-12 and #T-7", &ids()), None);
        assert_eq!(replace_plan_keys("# d1\n## d10\n#", &ids()), None);
        assert_eq!(replaced("## Needs\n#d1"), "## Needs\n#T-7");
    }

    #[test]
    fn inline_code_stays_and_closes_with_the_same_number_of_backticks() {
        assert_eq!(replace_plan_keys("Run `fld #d1` now", &ids()), None);
        assert_eq!(replace_plan_keys("``a ` #d1 ``", &ids()), None);
        assert_eq!(replaced("`code` #d1 ``x`` #d10"), "`code` #T-7 ``x`` #T-8");
        assert_eq!(replaced("an open ` tick #d1"), "an open ` tick #T-7");
    }

    #[test]
    fn a_fenced_block_stays_and_an_unclosed_fence_runs_to_the_end() {
        let fenced = "Before #d1\n```sh\nfld #d1\n```\nAfter #d10";
        assert_eq!(
            replaced(fenced),
            "Before #T-7\n```sh\nfld #d1\n```\nAfter #T-8"
        );
        let tilde = "~~~~\n#d1\n~~~\n#d1\n~~~~\n#d1";
        assert_eq!(replaced(tilde), "~~~~\n#d1\n~~~\n#d1\n~~~~\n#T-7");
        assert_eq!(replace_plan_keys("#x\n  ```\n#d1\n#d10", &ids()), None);
        assert_eq!(replaced("    ```\n#d1"), "    ```\n#T-7");
        assert_eq!(
            replace_plan_keys("#d1 x\n```", &ids()).as_deref(),
            Some("#T-7 x\n```")
        );
        assert_eq!(replace_plan_keys("```\n#d1", &ids()), None);
    }

    #[test]
    fn non_ascii_text_next_to_a_mention_keeps_char_boundaries() {
        assert_eq!(replaced("Läuft nach #d1 — ok"), "Läuft nach #T-7 — ok");
        assert_eq!(replaced("«#d1»"), "«#T-7»");
        assert_eq!(replace_plan_keys("#d1é", &ids()), None);
        assert_eq!(replace_plan_keys("é#d1", &ids()), None);
        assert_eq!(replaced("日本#d1"), "日本#d1");
        assert_eq!(replaced("日本 #d1。"), "日本 #T-7。");
    }

    #[test]
    fn no_key_gives_none() {
        assert_eq!(replace_plan_keys("", &ids()), None);
        assert_eq!(replace_plan_keys("#d1", &BTreeMap::new()), None);
        assert_eq!(replace_plan_keys("no mention", &ids()), None);
    }

    proptest! {
        #[test]
        fn plan_keys_never_panic_and_are_idempotent(
            text in "(\\PC|#|`|~|\n|d1|d10|api-v2|/|\\.){0,60}",
        ) {
            let ids = ids();
            if let Some(once) = replace_plan_keys(&text, &ids) {
                prop_assert_ne!(&once, &text);
                prop_assert_eq!(replace_plan_keys(&once, &ids), None);
            }
        }

        #[test]
        fn plan_keys_leave_text_without_a_hash(text in "[^#]{0,80}") {
            prop_assert_eq!(replace_plan_keys(&text, &ids()), None);
        }
    }
}
