use std::fmt::Write as _;

use super::Role;
use crate::agents::{AgentName, AreaName};
use crate::error::{FoldError, codes};
use crate::events::{EventActor, EventType, HANDOFF_CHANGE_TYPES, INTEGRATION_KIND_DIRECT, types};
use crate::ids::{ProposalId, TaskId};
use crate::tasks::LabelName;
use crate::tasks::status::TaskStatus;
use crate::text::shorten;
use crate::time::Timestamp;

/// How many turns of a lead, counted from the turn that asks for its hand-off note, may end without a note before fold starts the lead fresh with the fold summary alone.
pub const HANDOFF_TURNS: u64 = 3;

/// The longest hand-off note fold keeps, in characters. The note goes into the first turn of the fresh session, so it stays short next to the context it replaces.
pub const MAX_HANDOFF_CHARS: usize = 8000;

/// How many open tasks and how many open proposals the fold summary names before it only counts the rest.
pub const SUMMARY_ITEMS: usize = 20;

/// The longest task or proposal title the fold summary repeats, in characters.
const SUMMARY_TITLE: usize = 100;

/// The turn fold sends a lead whose context passed its role's `handoff_at`.
pub const HANDOFF_REQUEST: &str = "fold: your context is large, so fold will start you again with a fresh context. Call write_handoff now with a short hand-off note for your next session: what you are doing, your open decisions and what comes next. Tasks, proposals, reviews and messages stay in fold, so do not copy them. Then end your turn.";

/// The note the prompt hook adds once to a turn of the interactive main session, the user's own `fld claude` session, whose context passed the main role's `handoff_at`. fold never restarts that session, so the agent stores its note with `write_handoff` and the user clears the context; every new main session shows the stored note at its start. The supervised main gets [`HANDOFF_REQUEST`] instead, because fold starts it again from its note.
pub const MAIN_HANDOFF_NOTE: &str = "fold: your context is large. Call write_handoff now with a hand-off note for your next session: the approved scope, ids, decisions, checks and next steps. Tasks, proposals, reviews and messages stay in fold, so do not copy them. Then ask the user to run /clear; the new session shows your note at its start. fold does not restart this session.";

/// The turn fold sends an area lead or the review lead whose session started under another fold: its role, skill and tool text came from an older fold, and a long session keeps the habits of that text whatever a reload note says, so it goes on in a fresh session instead.
pub const UPGRADE_HANDOFF_REQUEST: &str = "fold: fold was updated, and your session holds the old role, skill and tool text, so fold will start you again in a fresh session. Call write_handoff now with a short hand-off note for your next session: what you are doing, your open decisions and what comes next. Tasks, proposals, reviews and messages stay in fold, so do not copy them. Then end your turn.";

/// The smallest window, in tokens, for which a lead hands off by default at [`DEFAULT_HANDOFF_LARGE_PERCENT`] instead of [`DEFAULT_HANDOFF_SMALL_PERCENT`].
pub const DEFAULT_HANDOFF_LARGE_WINDOW: u64 = 220_000;

/// The default hand-off share, in percent, of a window below [`DEFAULT_HANDOFF_LARGE_WINDOW`].
pub const DEFAULT_HANDOFF_SMALL_PERCENT: u64 = 85;

/// The default hand-off share, in percent, of a window of [`DEFAULT_HANDOFF_LARGE_WINDOW`] or more.
pub const DEFAULT_HANDOFF_LARGE_PERCENT: u64 = 60;

/// The smallest token count a `handoff_at` takes, so that a count such as `"60"` meant as a percent is refused instead of asking for a note at every turn.
const MIN_HANDOFF_TOKENS: u64 = 1000;

/// When fold asks a long-lived worker for its hand-off note.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum HandoffAt {
    /// The role's own `handoff_at` as a whole number: this percent of every window.
    Percent(u64),
    /// The role's own `handoff_at` as a token count such as `"600k"`: this many tokens of context, whatever the window.
    Tokens(u64),
    /// No `handoff_at`: the percent of [`default_handoff_percent`], which depends on the window.
    Default,
}

impl HandoffAt {
    /// The token count of a `handoff_at` string: whole digits with an optional `k` (thousands) or `m` (millions) suffix, such as `"600k"`, `"1m"` or `"600000"`. `None` for any other text, and for a count below 1k tokens.
    pub fn parse_tokens(text: &str) -> Option<u64> {
        let (digits, unit) = match text.strip_suffix(['k', 'K']) {
            Some(digits) => (digits, 1_000),
            None => match text.strip_suffix(['m', 'M']) {
                Some(digits) => (digits, 1_000_000),
                None => (text, 1),
            },
        };
        if digits.is_empty() || !digits.bytes().all(|byte| byte.is_ascii_digit()) {
            return None;
        }
        let tokens = digits.parse::<u64>().ok()?.checked_mul(unit)?;
        (tokens >= MIN_HANDOFF_TOKENS).then_some(tokens)
    }
}

/// The default hand-off share of a window of `context_window` tokens: 85% of the window below 220k tokens and 60% from 220k, so a 200k window hands off at 170k tokens and a 1M window at 600k.
pub fn default_handoff_percent(context_window: u64) -> u64 {
    if context_window < DEFAULT_HANDOFF_LARGE_WINDOW {
        DEFAULT_HANDOFF_SMALL_PERCENT
    } else {
        DEFAULT_HANDOFF_LARGE_PERCENT
    }
}

/// Whether a context of `context_tokens` has reached the hand-off point `at` in a window of `context_window` tokens. A token count does not depend on the window; a share of an unknown window of 0 is never reached.
pub fn handoff_due(context_tokens: u64, context_window: u64, at: HandoffAt) -> bool {
    let percent = match at {
        HandoffAt::Tokens(tokens) => return context_tokens >= tokens,
        HandoffAt::Percent(percent) => percent,
        HandoffAt::Default => default_handoff_percent(context_window),
    };
    context_window > 0
        && u128::from(context_tokens) * 100 >= u128::from(context_window) * u128::from(percent)
}

/// Whether a lead that fold asked for a note after its `asked_turns`-th turn has used up its turns at `turns`, without a note.
pub fn handoff_overdue(asked_turns: u64, turns: u64) -> bool {
    turns.saturating_sub(asked_turns) >= HANDOFF_TURNS
}

/// Whether fold asks the supervised main for its hand-off note again at `turns`, after it asked at its `asked_turns`-th turn and got none: every [`HANDOFF_TURNS`] turns. The main agent's next session starts only from its own note, so a large context never starts it fresh without one.
pub fn handoff_reask_due(asked_turns: u64, turns: u64) -> bool {
    let since = turns.saturating_sub(asked_turns);
    since > 0 && since.is_multiple_of(HANDOFF_TURNS)
}

/// One stored event as [`main_handoff_due`] reads it: its type, who caused it, when, and for `integration.succeeded` the `kind` of its data.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct HandoffChange<'a> {
    pub event_type: EventType,
    pub actor: &'a EventActor,
    pub at: Timestamp,
    pub integration_kind: Option<&'a str>,
}

/// Whether the main agent `main` owes a new hand-off note: after its newest note at `newest_note_at` (or with no note), `main` or a human made a change of plan or decision, one of [`HANDOFF_CHANGE_TYPES`]. A change at or before the newest note, a change by another agent or by fold, and an integration other than a direct change do not count.
pub fn main_handoff_due(
    newest_note_at: Option<Timestamp>,
    main: &AgentName,
    changes: &[HandoffChange<'_>],
) -> bool {
    changes.iter().any(|change| {
        newest_note_at.is_none_or(|note| change.at > note)
            && HANDOFF_CHANGE_TYPES.contains(&change.event_type)
            && (change.actor.is_human() || change.actor.agent() == Some(main.as_str()))
            && (change.event_type != types::INTEGRATION_SUCCEEDED
                || change.integration_kind == Some(INTEGRATION_KIND_DIRECT))
    })
}

/// The note without its surrounding white space. An empty note or one longer than [`MAX_HANDOFF_CHARS`] is refused with `invalid_request`; the error names the length, never the text.
pub fn check_handoff(body: &str) -> Result<&str, FoldError> {
    let body = body.trim();
    if body.is_empty() {
        return Err(
            FoldError::new(codes::INVALID_REQUEST, "a hand-off note cannot be empty")
                .with_hint("write what you are doing, your open decisions and what comes next"),
        );
    }
    let length = body.chars().count();
    if length > MAX_HANDOFF_CHARS {
        return Err(FoldError::new(
            codes::INVALID_REQUEST,
            format!("a hand-off note has at most {MAX_HANDOFF_CHARS} characters, not {length}"),
        )
        .with_details([
            ("length", serde_json::json!(length)),
            ("max", serde_json::json!(MAX_HANDOFF_CHARS)),
        ])
        .with_hint("shorten the note; tasks, proposals and messages stay in fold"));
    }
    Ok(body)
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SummaryTask {
    pub id: TaskId,
    pub status: TaskStatus,
    pub title: String,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SummaryProposal {
    pub id: ProposalId,
    pub task: TaskId,
    pub title: String,
}

/// What the first turn of a lead's fresh session holds: its hand-off note, if it wrote one, and the fold state it works on.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RefreshFacts<'a> {
    pub role: Role,
    pub name: &'a AgentName,
    pub area: Option<(&'a AreaName, &'a LabelName)>,
    pub note: Option<&'a str>,
    /// The open tasks of the lead's area, every open task for the review lead, at most [`SUMMARY_ITEMS`].
    pub tasks: &'a [SummaryTask],
    /// How many open tasks there are in all.
    pub task_count: u64,
    /// The open proposals the lead works on, at most [`SUMMARY_ITEMS`].
    pub proposals: &'a [SummaryProposal],
    pub proposal_count: u64,
    pub unread: u64,
}

/// The first user turn of a lead's fresh session: who it is, its own hand-off note, then a compact fold summary of its open tasks, open proposals and unread messages.
pub fn refresh_turn(facts: &RefreshFacts<'_>) -> String {
    let mut text = String::new();
    let name = facts.name;
    let who = match (facts.role, facts.area) {
        (Role::AreaLead, Some((area, label))) => {
            format!("the area lead of area {area}, which owns the tasks labelled {label}")
        }
        (Role::ReviewLead, _) => "the review lead".to_owned(),
        (Role::Main, _) => "the main agent of this project, supervised by fold".to_owned(),
        (role, _) => format!("a worker of role {role}"),
    };
    let _ = writeln!(
        text,
        "fold started you again as {name}, {who}, with a fresh context. The state below comes from fold; read more with the fold tools."
    );
    match facts.note.map(str::trim).filter(|note| !note.is_empty()) {
        Some(note) => {
            let _ = write!(
                text,
                "\nYour hand-off note from your last session:\n{note}\n"
            );
        }
        None => text.push_str("\nYour last session wrote no hand-off note.\n"),
    }
    let tasks_heading = match facts.role {
        Role::AreaLead => "Open tasks of your area",
        _ => "Open tasks",
    };
    list(
        &mut text,
        tasks_heading,
        facts.task_count,
        facts.tasks.iter().map(|task| {
            format!(
                "{} {} {}",
                task.id,
                task.status,
                shorten(&task.title, SUMMARY_TITLE)
            )
        }),
    );
    list(
        &mut text,
        "Open proposals",
        facts.proposal_count,
        facts.proposals.iter().map(|proposal| {
            format!(
                "{} for {} {}",
                proposal.id,
                proposal.task,
                shorten(&proposal.title, SUMMARY_TITLE)
            )
        }),
    );
    let _ = write!(
        text,
        "\nUnread messages: {}.{}",
        facts.unread,
        if facts.unread > 0 {
            " Call get_inbox."
        } else {
            ""
        }
    );
    text
}

fn list(text: &mut String, heading: &str, count: u64, lines: impl Iterator<Item = String>) {
    if count == 0 {
        let _ = write!(text, "\n{heading}: none.\n");
        return;
    }
    let _ = write!(text, "\n{heading} ({count}):\n");
    let mut shown: u64 = 0;
    for line in lines {
        let _ = writeln!(text, "- {line}");
        shown += 1;
    }
    let more = count.saturating_sub(shown);
    if more > 0 {
        let _ = writeln!(text, "- and {more} more");
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_upgrade_request_gives_its_own_reason_and_the_same_steps() {
        assert!(UPGRADE_HANDOFF_REQUEST.contains("fold was updated"));
        assert!(!UPGRADE_HANDOFF_REQUEST.contains("context is large"));
        let steps =
            |text: &'static str| text.split_once("Call write_handoff").map(|(_, rest)| rest);
        assert_eq!(steps(UPGRADE_HANDOFF_REQUEST), steps(HANDOFF_REQUEST));
        assert!(steps(HANDOFF_REQUEST).is_some());
    }

    #[test]
    fn the_main_note_asks_for_write_handoff_and_a_clear_never_for_a_message_to_itself() {
        assert!(MAIN_HANDOFF_NOTE.contains("write_handoff"));
        assert!(MAIN_HANDOFF_NOTE.contains("/clear"));
        assert!(!MAIN_HANDOFF_NOTE.contains("send_message"));
        assert!(!MAIN_HANDOFF_NOTE.contains("start you again"));
    }

    #[test]
    fn no_worker_role_gets_the_main_note() {
        for role in Role::ALL {
            assert!(!role.prompt().contains(MAIN_HANDOFF_NOTE), "{role:?}");
            assert!(
                !role.with_own_text("").contains(MAIN_HANDOFF_NOTE),
                "{role:?}"
            );
        }
        assert_ne!(MAIN_HANDOFF_NOTE, HANDOFF_REQUEST);
    }

    #[test]
    fn a_hand_off_is_due_at_the_share_of_the_window() {
        let at = HandoffAt::Percent(60);
        assert!(!handoff_due(599_999, 1_000_000, at));
        assert!(handoff_due(600_000, 1_000_000, at));
        assert!(handoff_due(700_000, 1_000_000, at));
        assert!(!handoff_due(25_310, 1_000_000, at));
        assert!(!handoff_due(u64::MAX, 0, at));
        assert!(handoff_due(u64::MAX, u64::MAX, HandoffAt::Percent(99)));
    }

    #[test]
    fn by_default_a_hand_off_is_due_at_85_percent_below_220k_and_60_percent_from_220k() {
        let at = HandoffAt::Default;
        assert!(!handoff_due(169_999, 200_000, at));
        assert!(handoff_due(170_000, 200_000, at));
        assert!(!handoff_due(599_999, 1_000_000, at));
        assert!(handoff_due(600_000, 1_000_000, at));
        assert_eq!(default_handoff_percent(219_999), 85);
        assert_eq!(default_handoff_percent(220_000), 60);
        assert!(!handoff_due(131_999, 220_000, at));
        assert!(handoff_due(132_000, 220_000, at));
        assert!(!handoff_due(u64::MAX, 0, at));
    }

    #[test]
    fn a_token_count_is_due_at_that_count_in_every_window() {
        let at = HandoffAt::Tokens(600_000);
        assert!(!handoff_due(599_999, 1_000_000, at));
        assert!(handoff_due(600_000, 1_000_000, at));
        assert!(handoff_due(600_000, 200_000, at));
        assert!(handoff_due(600_000, 0, at), "an unknown window");
        assert!(!handoff_due(0, 0, at));
    }

    #[test]
    fn a_token_count_takes_a_k_or_m_suffix_and_at_least_1k() {
        assert_eq!(HandoffAt::parse_tokens("600k"), Some(600_000));
        assert_eq!(HandoffAt::parse_tokens("600K"), Some(600_000));
        assert_eq!(HandoffAt::parse_tokens("1m"), Some(1_000_000));
        assert_eq!(HandoffAt::parse_tokens("2M"), Some(2_000_000));
        assert_eq!(HandoffAt::parse_tokens("600000"), Some(600_000));
        assert_eq!(HandoffAt::parse_tokens("1k"), Some(MIN_HANDOFF_TOKENS));
        for bad in [
            "",
            "k",
            "60",
            "999",
            "0k",
            "-5k",
            "+5k",
            "1.5m",
            "60%",
            "600 k",
            "600kb",
            "６00k",
            "99999999999999999999k",
            "18446744073709551615m",
        ] {
            assert_eq!(HandoffAt::parse_tokens(bad), None, "{bad:?}");
        }
    }

    #[test]
    fn a_role_percent_wins_over_the_default_for_every_window() {
        let at = HandoffAt::Percent(50);
        assert!(handoff_due(100_000, 200_000, at));
        assert!(!handoff_due(169_999, 400_000, at));
        assert!(handoff_due(500_000, 1_000_000, at));
        assert!(!handoff_due(700_000, 1_000_000, HandoffAt::Percent(80)));
    }

    #[test]
    fn a_lead_without_a_note_is_overdue_after_its_turns() {
        assert!(!handoff_overdue(4, 4));
        assert!(!handoff_overdue(4, 6));
        assert!(handoff_overdue(4, 7));
        assert!(!handoff_overdue(9, 3));
    }

    #[test]
    fn a_note_is_trimmed_and_limited_by_its_length() {
        assert_eq!(check_handoff("  next: T-3  ").unwrap(), "next: T-3");
        assert_eq!(
            check_handoff(" \n ").unwrap_err().code(),
            codes::INVALID_REQUEST
        );
        let long = "é".repeat(MAX_HANDOFF_CHARS + 1);
        let error = check_handoff(&long).unwrap_err();
        assert_eq!(error.code(), codes::INVALID_REQUEST);
        assert!(!error.message().contains('é'));
        assert_eq!(
            error.details().unwrap()["length"],
            serde_json::json!(MAX_HANDOFF_CHARS + 1)
        );
        assert!(check_handoff(&"é".repeat(MAX_HANDOFF_CHARS)).is_ok());
    }

    fn at(millis: i64) -> Timestamp {
        Timestamp::from_millis(millis).unwrap()
    }

    fn due(
        note: Option<i64>,
        event_type: EventType,
        actor: &str,
        millis: i64,
        kind: Option<&str>,
    ) -> bool {
        let actor = EventActor::parse(actor).unwrap();
        let change = HandoffChange {
            event_type,
            actor: &actor,
            at: at(millis),
            integration_kind: kind,
        };
        main_handoff_due(note.map(at), &AgentName::parse("main").unwrap(), &[change])
    }

    #[test]
    fn each_change_kind_of_main_or_a_human_makes_a_note_due() {
        assert_eq!(HANDOFF_CHANGE_TYPES.len(), 12);
        for event_type in HANDOFF_CHANGE_TYPES {
            let kind = (*event_type == types::INTEGRATION_SUCCEEDED).then_some("direct");
            assert!(!event_type.is_live(), "{event_type}");
            for actor in ["main", "main/ui", "human:ana"] {
                assert!(
                    due(Some(10), *event_type, actor, 11, kind),
                    "{event_type} {actor}"
                );
                assert!(
                    due(None, *event_type, actor, 11, kind),
                    "{event_type} {actor}"
                );
            }
        }
    }

    #[test]
    fn a_flow_test_of_main_or_a_human_makes_a_note_due_and_one_of_another_agent_does_not() {
        for actor in ["main", "human:ana"] {
            assert!(
                due(Some(10), types::FLOW_TEST_RECORDED, actor, 11, None),
                "{actor}"
            );
        }
        for actor in ["backend", "daemon-lead", "fold"] {
            assert!(
                !due(Some(10), types::FLOW_TEST_RECORDED, actor, 11, None),
                "{actor}"
            );
        }
    }

    #[test]
    fn a_change_by_another_agent_or_fold_or_an_other_type_or_before_the_note_does_not_count() {
        for actor in ["backend", "mainframe", "fold"] {
            assert!(!due(None, types::TASK_CREATED, actor, 11, None), "{actor}");
        }
        assert!(
            !due(Some(10), types::TASK_CREATED, "main", 10, None),
            "at the note"
        );
        assert!(!due(Some(10), types::TASK_CREATED, "human:ana", 9, None));
        assert!(!due(None, types::MESSAGE_SENT, "main", 11, None));
        assert!(!due(None, types::CLAIM_ACQUIRED, "human:ana", 11, None));
        assert!(!main_handoff_due(
            None,
            &AgentName::parse("main").unwrap(),
            &[]
        ));
    }

    #[test]
    fn only_a_direct_integration_counts() {
        let kinds = [Some("proposal"), Some("record"), Some("pull"), None];
        for kind in kinds {
            assert!(
                !due(None, types::INTEGRATION_SUCCEEDED, "main", 11, kind),
                "{kind:?}"
            );
        }
        assert!(due(
            None,
            types::INTEGRATION_SUCCEEDED,
            "main",
            11,
            Some("direct")
        ));
    }

    #[test]
    fn one_late_change_among_old_and_foreign_ones_makes_a_note_due() {
        let main = AgentName::parse("main").unwrap();
        let human = EventActor::parse("human:ana").unwrap();
        let other = EventActor::parse("backend").unwrap();
        let change = |actor, at_millis| HandoffChange {
            event_type: types::TASK_UPDATED,
            actor,
            at: at(at_millis),
            integration_kind: None,
        };
        let changes = [change(&human, 5), change(&other, 20), change(&human, 21)];
        assert!(main_handoff_due(Some(at(10)), &main, &changes));
        assert!(!main_handoff_due(Some(at(21)), &main, &changes));
    }

    #[test]
    fn the_main_note_limit_keeps_the_session_start_text_under_the_hook_limit() {
        const HOOK_TEXT_LIMIT: usize = 10_000;
        const { assert!(MAX_HANDOFF_CHARS + 2_000 <= HOOK_TEXT_LIMIT) };
        assert!(check_handoff(&"x".repeat(MAX_HANDOFF_CHARS)).is_ok());
        assert!(check_handoff(&"x".repeat(MAX_HANDOFF_CHARS + 1)).is_err());
    }

    #[test]
    fn the_refresh_turn_holds_the_note_and_the_fold_summary() {
        let name = AgentName::parse("web-lead").unwrap();
        let area = AreaName::parse("web").unwrap();
        let label = LabelName::parse("ui").unwrap();
        let tasks = vec![SummaryTask {
            id: TaskId::from_number(3).unwrap(),
            status: TaskStatus::InProgress,
            title: format!("Draw {}", "a".repeat(200)),
        }];
        let proposals = vec![SummaryProposal {
            id: ProposalId::from_number(2).unwrap(),
            task: TaskId::from_number(3).unwrap(),
            title: "Draw the page".to_owned(),
        }];
        let turn = refresh_turn(&RefreshFacts {
            role: Role::AreaLead,
            name: &name,
            area: Some((&area, &label)),
            note: Some("  Next: split T-3.  "),
            tasks: &tasks,
            task_count: 4,
            proposals: &proposals,
            proposal_count: 1,
            unread: 2,
        });
        assert!(turn.starts_with("fold started you again as web-lead, the area lead of area web"));
        assert!(turn.contains("hand-off note from your last session:\nNext: split T-3.\n"));
        assert!(turn.contains("Open tasks of your area (4):\n- T-3 in_progress Draw "));
        assert!(turn.contains("…\n- and 3 more\n"));
        assert!(turn.contains("Open proposals (1):\n- P-2 for T-3 Draw the page\n"));
        assert!(turn.ends_with("Unread messages: 2. Call get_inbox."));

        let review = AgentName::parse("review-lead").unwrap();
        let bare = refresh_turn(&RefreshFacts {
            role: Role::ReviewLead,
            name: &review,
            area: None,
            note: None,
            tasks: &[],
            task_count: 0,
            proposals: &[],
            proposal_count: 0,
            unread: 0,
        });
        assert!(bare.contains("as review-lead, the review lead,"));
        assert!(bare.contains("wrote no hand-off note"));
        assert!(bare.contains("Open tasks: none."));
        assert!(bare.contains("Open proposals: none."));
        assert!(bare.ends_with("Unread messages: 0."));
        let other = refresh_turn(&RefreshFacts {
            role: Role::AreaLead,
            note: Some(" "),
            ..RefreshFacts {
                role: Role::TaskWorker,
                name: &review,
                area: None,
                note: None,
                tasks: &[],
                task_count: 0,
                proposals: &[],
                proposal_count: 0,
                unread: 0,
            }
        });
        assert!(other.contains("a worker of role area_lead"));
        assert!(other.contains("wrote no hand-off note"));
        assert!(!handoff_reask_due(4, 4));
        assert!(!handoff_reask_due(4, 6));
        assert!(handoff_reask_due(4, 7));
        assert!(!handoff_reask_due(4, 8));
        assert!(handoff_reask_due(4, 10));
        let main = AgentName::parse("main").unwrap();
        let supervised = refresh_turn(&RefreshFacts {
            role: Role::Main,
            name: &main,
            area: None,
            note: Some("Waiting for the OK to the plan in m-4."),
            tasks: &[],
            task_count: 0,
            proposals: &[],
            proposal_count: 0,
            unread: 1,
        });
        assert!(
            supervised.contains("as main, the main agent of this project, supervised by fold,")
        );
        assert!(supervised.contains("Waiting for the OK to the plan in m-4."));
    }
}
