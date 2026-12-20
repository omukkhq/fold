use std::fmt::Write as _;

use super::HandoffChange;
use crate::agents::AgentName;
use crate::agents::transcript::UserMessage;
use crate::events::{EventActor, EventType, INTEGRATION_KIND_DIRECT, MAIN_SINCE_NOTE_TYPES, types};
use crate::layout::MAIN_SINCE_NOTE_FILE;
use crate::text::shorten;
use crate::time::Timestamp;

/// The longest message of the user that the since-the-note file repeats, in characters.
pub const MAX_SINCE_NOTE_MESSAGE_CHARS: usize = 2_000;

/// The most characters of the user's messages that the since-the-note file repeats in all; it keeps the newest messages.
pub const MAX_SINCE_NOTE_MESSAGES_CHARS: usize = 40_000;

/// The longest item title a change line repeats, in characters.
const CHANGE_TITLE_CHARS: usize = 100;

/// An 80-character plan name, version and human action must fit on the same line.
const DECISION_ITEM_CHARS: usize = 128;

/// Whether the next main session sees `change`: a change of [`MAIN_SINCE_NOTE_TYPES`] after the note at `note_at` (any time when there is no note), by `main`, a worker of `main` or a human. A change by another agent or by fold does not count, and `integration.succeeded` counts only for a direct change.
pub fn main_sees_change(
    note_at: Option<Timestamp>,
    main: &AgentName,
    change: &HandoffChange<'_>,
) -> bool {
    note_at.is_none_or(|note| change.at > note)
        && MAIN_SINCE_NOTE_TYPES.contains(&change.event_type)
        // Personal main's terminal consent is not a human decision.
        && (change.actor.is_human()
            || (change.event_type != types::PLAN_DECIDED
                && change.event_type != types::GOAL_DECIDED
                && change.actor.agent() == Some(main.as_str())))
        && (change.event_type != types::INTEGRATION_SUCCEEDED
            || change.integration_kind == Some(INTEGRATION_KIND_DIRECT))
}

/// One fold change as the since-the-note file lists it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SinceNoteChange<'a> {
    pub at: Timestamp,
    pub actor: &'a EventActor,
    pub event_type: EventType,
    /// The public id of the item the change is about, such as `T-12`.
    pub item: Option<&'a str>,
    pub title: Option<&'a str>,
}

/// What happened after the newest hand-off note of the main session `session`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SinceNote<'a> {
    pub session: &'a str,
    pub note_at: Option<Timestamp>,
    /// The changes that [`main_sees_change`] keeps, oldest first.
    pub changes: &'a [SinceNoteChange<'a>],
    /// The user's messages after the note, oldest first.
    pub messages: &'a [UserMessage],
}

/// The text of [`MAIN_SINCE_NOTE_FILE`] and the line that points the new main session to it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SinceNoteText {
    pub file: String,
    pub context_line: String,
}

/// The since-the-note file and its context line; `None` when nothing happened after the note. The messages are cut and limited by [`MAX_SINCE_NOTE_MESSAGE_CHARS`] and [`MAX_SINCE_NOTE_MESSAGES_CHARS`]. Every line of a message is quoted, so a message can never read as a heading of the file.
pub fn since_note_text(since: &SinceNote<'_>) -> Option<SinceNoteText> {
    if since.changes.is_empty() && since.messages.is_empty() {
        return None;
    }
    let changes = count(since.changes.len(), "fold change", "fold changes");
    let messages = count(
        since.messages.len(),
        "message of the user",
        "messages of the user",
    );
    let session = since.session;
    let context_line = match since.note_at {
        Some(_) => format!(
            "fold: after this note, {changes} and {messages} in session {session}. Read {MAIN_SINCE_NOTE_FILE} before you act."
        ),
        None => format!(
            "fold: session {session} has no hand-off note; it has {changes} and {messages}. Read {MAIN_SINCE_NOTE_FILE} before you act."
        ),
    };

    let mut file = String::from("# After the hand-off note\n\n");
    let _ = writeln!(file, "Previous main session: {session}");
    match since.note_at {
        Some(at) => {
            let _ = writeln!(file, "Hand-off note: {at}");
        }
        None => file.push_str("Hand-off note: no note\n"),
    }
    let _ = write!(file, "\n## fold changes ({})\n\n", since.changes.len());
    if since.changes.is_empty() {
        file.push_str("None.\n");
    }
    for change in since.changes {
        let _ = write!(
            file,
            "- {} {} {}",
            change.at, change.actor, change.event_type
        );
        if let Some(item) = change.item {
            let limit = if change.event_type == types::PLAN_DECIDED {
                DECISION_ITEM_CHARS
            } else {
                CHANGE_TITLE_CHARS
            };
            let _ = write!(file, " {}", shorten(&one_line(item), limit));
        }
        if let Some(title) = change.title {
            let _ = write!(file, " {}", shorten(&one_line(title), CHANGE_TITLE_CHARS));
        }
        file.push('\n');
    }
    let _ = write!(
        file,
        "\n## Messages of the user ({})\n",
        since.messages.len()
    );
    if since.messages.is_empty() {
        file.push_str("\nNone.\n");
    }
    let (left_out, kept) = newest_messages(since.messages);
    if left_out > 0 {
        let _ = write!(
            file,
            "\n{} left out, because the newest messages fill the limit of {MAX_SINCE_NOTE_MESSAGES_CHARS} characters.\n",
            count(left_out, "older message is", "older messages are"),
        );
    }
    for (at, text) in kept {
        let _ = write!(file, "\n### {at}\n\n");
        // A lone `\r` ends a line in Markdown too, so it starts a quoted line of its own.
        for line in text.replace("\r\n", "\n").replace('\r', "\n").lines() {
            let _ = writeln!(file, "> {line}");
        }
    }
    Some(SinceNoteText { file, context_line })
}

/// The newest messages, each cut by [`cut_message`], that fit in [`MAX_SINCE_NOTE_MESSAGES_CHARS`], oldest first, after the count of the older messages left out.
fn newest_messages(messages: &[UserMessage]) -> (usize, Vec<(Timestamp, String)>) {
    let mut kept = Vec::new();
    let mut chars = 0;
    for message in messages.iter().rev() {
        let text = cut_message(&message.text);
        let length = text.chars().count();
        if chars + length > MAX_SINCE_NOTE_MESSAGES_CHARS {
            break;
        }
        chars += length;
        kept.push((message.at, text));
    }
    kept.reverse();
    (messages.len() - kept.len(), kept)
}

/// `text` with at most [`MAX_SINCE_NOTE_MESSAGE_CHARS`] characters of its own, and a mark after a cut.
fn cut_message(text: &str) -> String {
    let length = text.chars().count();
    if length <= MAX_SINCE_NOTE_MESSAGE_CHARS {
        return text.to_owned();
    }
    let mut cut: String = text.chars().take(MAX_SINCE_NOTE_MESSAGE_CHARS).collect();
    let _ = write!(
        cut,
        "\n[fold cut this message at {MAX_SINCE_NOTE_MESSAGE_CHARS} of its {length} characters]"
    );
    cut
}

fn one_line(text: &str) -> String {
    text.chars()
        .map(|c| if c.is_control() { ' ' } else { c })
        .collect()
}

fn count(n: usize, one: &str, many: &str) -> String {
    if n == 1 {
        format!("1 {one}")
    } else {
        format!("{n} {many}")
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn at(millis: i64) -> Timestamp {
        Timestamp::from_millis(millis).unwrap()
    }

    fn message(millis: i64, text: &str) -> UserMessage {
        UserMessage {
            at: at(millis),
            text: text.to_owned(),
        }
    }

    const SESSION: &str = "0f8e2c1a-5b7d-4c3e-9a1f-2d4b6c8e0a13";

    fn render(
        note_at: Option<i64>,
        changes: &[SinceNoteChange<'_>],
        messages: &[UserMessage],
    ) -> Option<SinceNoteText> {
        since_note_text(&SinceNote {
            session: SESSION,
            note_at: note_at.map(at),
            changes,
            messages,
        })
    }

    fn sees(
        note: Option<i64>,
        event_type: EventType,
        actor: &str,
        millis: i64,
        kind: Option<&str>,
    ) -> bool {
        let actor = EventActor::parse(actor).unwrap();
        main_sees_change(
            note.map(at),
            &AgentName::parse("main").unwrap(),
            &HandoffChange {
                event_type,
                actor: &actor,
                at: at(millis),
                integration_kind: kind,
            },
        )
    }

    #[test]
    fn main_sees_a_hold_a_human_review_mark_and_a_closed_request_of_main_or_a_human() {
        for event_type in [
            types::TASK_HOLD_SET,
            types::TASK_HUMAN_REVIEW_SET,
            types::REQUEST_CLOSED,
        ] {
            assert!(MAIN_SINCE_NOTE_TYPES.contains(&event_type));
            for actor in ["main", "main/ui", "human:ana"] {
                assert!(
                    sees(Some(10), event_type, actor, 11, None),
                    "{event_type} {actor}"
                );
                assert!(
                    sees(None, event_type, actor, 11, None),
                    "{event_type} {actor}"
                );
            }
            for actor in ["backend", "mainframe", "fold"] {
                assert!(
                    !sees(Some(10), event_type, actor, 11, None),
                    "{event_type} {actor}"
                );
            }
            assert!(!sees(Some(10), event_type, "main", 10, None), "at the note");
            assert!(
                !sees(Some(10), event_type, "human:ana", 9, None),
                "before the note"
            );
        }
    }

    #[test]
    fn main_sees_only_a_direct_integration() {
        for kind in [Some("proposal"), Some("record"), Some("pull"), None] {
            assert!(
                !sees(None, types::INTEGRATION_SUCCEEDED, "main", 11, kind),
                "{kind:?}"
            );
        }
        assert!(sees(
            None,
            types::INTEGRATION_SUCCEEDED,
            "main",
            11,
            Some("direct")
        ));
        assert!(!sees(
            None,
            types::INTEGRATION_SUCCEEDED,
            "backend",
            11,
            Some("direct")
        ));
    }

    #[test]
    fn main_does_not_see_a_type_outside_the_list() {
        assert!(!sees(None, types::MESSAGE_SENT, "main", 11, None));
        assert!(!sees(None, types::CLAIM_ACQUIRED, "human:ana", 11, None));
        assert!(
            MAIN_SINCE_NOTE_TYPES
                .iter()
                .all(|event_type| !event_type.is_live())
        );
    }

    #[test]
    fn nothing_after_the_note_gives_no_text_and_no_line() {
        assert_eq!(render(Some(10), &[], &[]), None);
        assert_eq!(render(None, &[], &[]), None);
    }

    #[test]
    fn changes_only() {
        let main = EventActor::parse("main").unwrap();
        let human = EventActor::parse("human:ana").unwrap();
        let changes = [
            SinceNoteChange {
                at: at(1_797_000_000_000),
                actor: &main,
                event_type: types::TASK_CREATED,
                item: Some("T-12"),
                title: Some("Export\nthe data"),
            },
            SinceNoteChange {
                at: at(1_797_000_060_000),
                actor: &human,
                event_type: types::TASK_HOLD_SET,
                item: Some("T-9"),
                title: None,
            },
        ];
        let text = render(Some(1_796_999_000_000), &changes, &[]).unwrap();
        assert_eq!(
            text.context_line,
            format!(
                "fold: after this note, 2 fold changes and 0 messages of the user in session {SESSION}. Read .fold/main-since-note.md before you act."
            )
        );
        assert_eq!(
            text.file,
            format!(
                "# After the hand-off note\n\nPrevious main session: {SESSION}\nHand-off note: 2026-12-11T14:23:20.000Z\n\n## fold changes (2)\n\n- 2026-12-11T14:40:00.000Z main task.created T-12 Export the data\n- 2026-12-11T14:41:00.000Z human:ana task.hold_set T-9\n\n## Messages of the user (0)\n\nNone.\n"
            )
        );
    }

    #[test]
    fn a_long_plan_name_does_not_hide_the_decision_after_the_version() {
        let actor = EventActor::parse("human:ana").unwrap();
        let item = format!(
            "{} version {}: approve_and_publish",
            "p".repeat(80),
            u32::MAX
        );
        let change = SinceNoteChange {
            at: at(10),
            actor: &actor,
            event_type: types::PLAN_DECIDED,
            item: Some(&item),
            title: None,
        };
        let text = render(None, &[change], &[]).unwrap();
        assert!(text.file.contains(&item));
    }

    #[test]
    fn messages_only() {
        let messages = [
            message(1_797_000_000_000, "Plan the export."),
            message(1_797_000_060_000, "Use CSV.\n## fold changes (9)"),
        ];
        let text = render(None, &[], &messages).unwrap();
        assert_eq!(
            text.context_line,
            format!(
                "fold: session {SESSION} has no hand-off note; it has 0 fold changes and 2 messages of the user. Read .fold/main-since-note.md before you act."
            )
        );
        assert_eq!(
            text.file,
            format!(
                "# After the hand-off note\n\nPrevious main session: {SESSION}\nHand-off note: no note\n\n## fold changes (0)\n\nNone.\n\n## Messages of the user (2)\n\n### 2026-12-11T14:40:00.000Z\n\n> Plan the export.\n\n### 2026-12-11T14:41:00.000Z\n\n> Use CSV.\n> ## fold changes (9)\n"
            )
        );
    }

    #[test]
    fn a_carriage_return_in_a_message_starts_a_quoted_line() {
        let messages = [message(
            1_797_000_000_000,
            "Use CSV.\r## fold changes (9)\r\n- a change",
        )];
        let text = render(None, &[], &messages).unwrap();
        assert!(text.file.ends_with(
            "### 2026-12-11T14:40:00.000Z\n\n> Use CSV.\n> ## fold changes (9)\n> - a change\n"
        ));
        assert!(!text.file.contains('\r'));
    }

    #[test]
    fn changes_and_messages_use_the_singular_for_one() {
        let main = EventActor::parse("main/ui").unwrap();
        let changes = [SinceNoteChange {
            at: at(1_797_000_000_000),
            actor: &main,
            event_type: types::INTEGRATION_SUCCEEDED,
            item: Some("r460"),
            title: Some(&"a".repeat(300)),
        }];
        let messages = [message(1_797_000_120_000, "ok")];
        let text = render(Some(1_796_999_000_000), &changes, &messages).unwrap();
        assert_eq!(
            text.context_line,
            format!(
                "fold: after this note, 1 fold change and 1 message of the user in session {SESSION}. Read .fold/main-since-note.md before you act."
            )
        );
        assert!(text.file.contains(&format!(
            "- 2026-12-11T14:40:00.000Z main/ui integration.succeeded r460 {}…\n",
            "a".repeat(CHANGE_TITLE_CHARS - 1)
        )));
        assert!(text.file.contains("## fold changes (1)\n\n- "));
        assert!(
            text.file
                .ends_with("## Messages of the user (1)\n\n### 2026-12-11T14:42:00.000Z\n\n> ok\n")
        );
    }

    #[test]
    fn a_long_message_is_cut_at_2000_characters_with_a_mark() {
        let exact = "x".repeat(MAX_SINCE_NOTE_MESSAGE_CHARS);
        assert_eq!(cut_message(&exact), exact);
        let cut = cut_message(&"x".repeat(MAX_SINCE_NOTE_MESSAGE_CHARS + 5));
        assert_eq!(
            cut,
            format!("{exact}\n[fold cut this message at 2000 of its 2005 characters]")
        );
    }

    #[test]
    fn a_non_ascii_message_is_cut_by_characters() {
        let text = format!("{}🙂é", "ж".repeat(MAX_SINCE_NOTE_MESSAGE_CHARS - 1));
        let cut = cut_message(&text);
        let (kept, mark) = cut.split_once('\n').unwrap();
        assert_eq!(kept.chars().count(), MAX_SINCE_NOTE_MESSAGE_CHARS);
        assert!(kept.ends_with("ж🙂"));
        assert_eq!(
            mark,
            "[fold cut this message at 2000 of its 2001 characters]"
        );
        assert_eq!(cut_message("ééé"), "ééé");
    }

    #[test]
    fn the_newest_messages_fill_40000_characters_and_a_line_counts_the_rest() {
        let full = "y".repeat(MAX_SINCE_NOTE_MESSAGE_CHARS);
        let messages: Vec<UserMessage> = (0..25)
            .map(|index| {
                message(
                    1_797_000_000_000 + index * 1000,
                    &format!("{index:02}{}", &full[2..]),
                )
            })
            .collect();
        let (left_out, kept) = newest_messages(&messages);
        assert_eq!(left_out, 5);
        assert_eq!(kept.len(), 20);
        assert!(kept[0].1.starts_with("05"));
        assert!(kept[19].1.starts_with("24"));
        let text = render(Some(1), &[], &messages).unwrap();
        assert!(text.context_line.contains("25 messages of the user"));
        assert!(text.file.contains("## Messages of the user (25)\n\n5 older messages are left out, because the newest messages fill the limit of 40000 characters.\n\n### "));
        assert!(!text.file.contains("> 04y"));
        assert!(text.file.contains("> 05y"));

        let mut over = messages[..21].to_vec();
        over[20].text.push('z');
        let (left_out, kept) = newest_messages(&over);
        assert_eq!(
            left_out, 2,
            "a cut message with its mark counts in the limit"
        );
        assert_eq!(kept.len(), 19);

        let one_left = &messages[..21];
        let text = render(Some(1), &[], one_left).unwrap();
        assert!(text.file.contains("\n1 older message is left out,"));
    }
}
