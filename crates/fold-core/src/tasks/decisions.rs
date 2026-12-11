use time::{Date, Month};

/// One list item of a task's `Decisions` section.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum DecisionLine {
    Entry(DecisionEntry),
    /// An item that does not have the entry form, kept as written so a reader still sees it.
    Text(String),
}

/// An entry of the form `<date>: <decision>. By: <who>. Source: <source>. Replaces: <old>.`, where the date may carry ` (UTC)` and `Replaces` may be left out.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DecisionEntry {
    /// A real calendar date as `YYYY-MM-DD`, so dates order as text.
    pub date: String,
    pub decision: String,
    pub by: String,
    pub source: String,
    pub replaces: Option<String>,
}

const HEADINGS: [&str; 3] = ["**Decisions**", "**Decisions**:", "**Decisions:**"];
const BY: &str = ". By: ";
const SOURCE: &str = ". Source: ";
const REPLACES: &str = ". Replaces: ";

/// The items of the list under the last `**Decisions**` heading of a Markdown description, up to the next bold heading or the end. A line that continues an item belongs to it; any other line under the heading is a [`DecisionLine::Text`].
pub fn parse_decisions(description: &str) -> Vec<DecisionLine> {
    let lines: Vec<&str> = description.lines().collect();
    let Some((heading, end)) = decisions_section(&lines) else {
        return Vec::new();
    };
    let mut items: Vec<String> = Vec::new();
    let mut continues = false;
    for line in &lines[heading + 1..end] {
        let line = line.trim();
        if line.is_empty() {
            continues = false;
        } else if let Some(item) = list_item(line) {
            items.push(item.to_owned());
            continues = true;
        } else if continues && let Some(last) = items.last_mut() {
            last.push(' ');
            last.push_str(line);
        } else {
            items.push(line.to_owned());
        }
    }
    items.into_iter().map(|item| parse_item(&item)).collect()
}

/// The description without the `Decisions` section that [`parse_decisions`] reads, its heading included, trimmed: the text that states the task's rules.
pub fn without_decisions(description: &str) -> String {
    let lines: Vec<&str> = description.lines().collect();
    let Some((heading, end)) = decisions_section(&lines) else {
        return description.trim().to_owned();
    };
    [&lines[..heading], &lines[end..]]
        .concat()
        .join("\n")
        .trim()
        .to_owned()
}

/// The line range of the `Decisions` section: from the last `**Decisions**` heading up to the next bold heading or the end.
fn decisions_section(lines: &[&str]) -> Option<(usize, usize)> {
    let heading = lines
        .iter()
        .rposition(|line| HEADINGS.contains(&line.trim()))?;
    let end = lines[heading + 1..]
        .iter()
        .position(|line| line.trim().starts_with("**"))
        .map_or(lines.len(), |at| heading + 1 + at);
    Some((heading, end))
}

/// True for a real calendar date written as `YYYY-MM-DD`.
pub fn is_date(text: &str) -> bool {
    let bytes = text.as_bytes();
    if bytes.len() != 10 || bytes[4] != b'-' || bytes[7] != b'-' {
        return false;
    }
    let digits = |range: std::ops::Range<usize>| {
        bytes[range.clone()]
            .iter()
            .all(u8::is_ascii_digit)
            .then(|| text.get(range))
            .flatten()
    };
    let (Some(year), Some(month), Some(day)) = (digits(0..4), digits(5..7), digits(8..10)) else {
        return false;
    };
    let (Ok(year), Ok(month), Ok(day)) =
        (year.parse::<i32>(), month.parse::<u8>(), day.parse::<u8>())
    else {
        return false;
    };
    Month::try_from(month).is_ok_and(|month| Date::from_calendar_date(year, month, day).is_ok())
}

/// True when every whitespace-separated word of `query` occurs in the line's text, compared after Unicode `to_lowercase` on both sides. An empty query matches every line.
pub fn matches(line: &DecisionLine, query: &str) -> bool {
    let text = match line {
        DecisionLine::Entry(entry) => [
            entry.date.as_str(),
            &entry.decision,
            &entry.by,
            &entry.source,
            entry.replaces.as_deref().unwrap_or_default(),
        ]
        .join(" "),
        DecisionLine::Text(text) => text.clone(),
    }
    .to_lowercase();
    query
        .split_whitespace()
        .all(|word| text.contains(&word.to_lowercase()))
}

/// The text of a `-` or `*` list item, trimmed; `None` for any other line.
fn list_item(line: &str) -> Option<&str> {
    let rest = line.strip_prefix('-').or_else(|| line.strip_prefix('*'))?;
    (rest.is_empty() || rest.starts_with(char::is_whitespace)).then(|| rest.trim())
}

fn parse_item(item: &str) -> DecisionLine {
    parse_entry(item).map_or_else(|| DecisionLine::Text(item.to_owned()), DecisionLine::Entry)
}

fn parse_entry(item: &str) -> Option<DecisionEntry> {
    let date = item.get(..10).filter(|date| is_date(date))?;
    let rest = item.get(10..)?;
    let rest = rest
        .strip_prefix(" (UTC):")
        .or_else(|| rest.strip_prefix(':'))?
        .trim_start();
    let (head, replaces) = match rest.rfind(REPLACES) {
        Some(at) => (&rest[..at], Some(field(&rest[at + REPLACES.len()..])?)),
        None => (rest, None),
    };
    let at = head.rfind(SOURCE)?;
    let source = field(&head[at + SOURCE.len()..])?;
    let head = &head[..at];
    let at = head.rfind(BY)?;
    let by = field(&head[at + BY.len()..])?;
    let decision = field(&head[..at])?;
    Some(DecisionEntry {
        date: date.to_owned(),
        decision,
        by,
        source,
        replaces,
    })
}

/// The text of one field without its closing period; `None` when it is empty.
fn field(text: &str) -> Option<String> {
    let text = text.trim();
    let text = text.strip_suffix('.').unwrap_or(text).trim_end();
    (!text.is_empty()).then(|| text.to_owned())
}

#[cfg(test)]
mod tests {
    use super::*;
    use proptest::prelude::*;

    fn entry(
        date: &str,
        decision: &str,
        by: &str,
        source: &str,
        replaces: Option<&str>,
    ) -> DecisionLine {
        DecisionLine::Entry(DecisionEntry {
            date: date.to_owned(),
            decision: decision.to_owned(),
            by: by.to_owned(),
            source: source.to_owned(),
            replaces: replaces.map(str::to_owned),
        })
    }

    #[test]
    fn decisions_of_an_empty_description_or_one_without_heading_are_none() {
        assert!(parse_decisions("").is_empty());
        assert!(
            parse_decisions("Summary.\n\n**Scope**: a thing.\n- 2026-12-04: x. By: a. Source: b.")
                .is_empty()
        );
    }

    #[test]
    fn decisions_take_both_date_forms_and_an_optional_replaces() {
        let text = "**Decisions**:\n- 2026-11-22 (UTC): the cache holds 80k entries. By: @ana. Source: #m-210. Replaces: 40k entries.\n- 2026-11-23: the export also writes CSV. By: @ana. Source: the main agent's conversation.";
        assert_eq!(
            parse_decisions(text),
            vec![
                entry(
                    "2026-11-22",
                    "the cache holds 80k entries",
                    "@ana",
                    "#m-210",
                    Some("40k entries")
                ),
                entry(
                    "2026-11-23",
                    "the export also writes CSV",
                    "@ana",
                    "the main agent's conversation",
                    None
                ),
            ]
        );
    }

    #[test]
    fn decisions_come_from_the_last_heading_up_to_the_next_bold_heading() {
        let text = "**Decisions**\n- 2026-01-01: old. By: a. Source: b.\n\n**Decisions**\n- 2026-02-01: new. By: a. Source: b.\n\n**Notes**\n- 2026-03-01: after. By: a. Source: b.";
        assert_eq!(
            parse_decisions(text),
            vec![entry("2026-02-01", "new", "a", "b", None)]
        );
        assert_eq!(
            without_decisions(text),
            "**Decisions**\n- 2026-01-01: old. By: a. Source: b.\n\n**Notes**\n- 2026-03-01: after. By: a. Source: b."
        );
    }

    #[test]
    fn the_text_without_decisions_is_the_trimmed_rest() {
        assert_eq!(without_decisions("  Scope: a.\n"), "Scope: a.");
        assert_eq!(
            without_decisions("Scope: a.\n\n**Decisions**\n- 2026-01-01: x. By: a. Source: b.\n"),
            "Scope: a."
        );
        assert_eq!(
            without_decisions("**Decisions**:\n- 2026-01-01: x. By: a. Source: b."),
            ""
        );
    }

    #[test]
    fn decisions_in_another_form_or_with_an_invalid_date_are_text() {
        let text = "**Decisions**\n- 2026-02-30: no such day. By: a. Source: b.\n- 2026-12-04 the colon is missing. By: a. Source: b.\n- 2026-12-04: no source. By: a.\n- we chose SQLite\nstray line\n- 2026-12-04: x. By: a. Source: b.\n  continued here.";
        assert_eq!(
            parse_decisions(text),
            vec![
                DecisionLine::Text("2026-02-30: no such day. By: a. Source: b.".to_owned()),
                DecisionLine::Text("2026-12-04 the colon is missing. By: a. Source: b.".to_owned()),
                DecisionLine::Text("2026-12-04: no source. By: a.".to_owned()),
                DecisionLine::Text("we chose SQLite stray line".to_owned()),
                entry("2026-12-04", "x", "a", "b. continued here", None),
            ]
        );
    }

    #[test]
    fn decisions_keep_non_ascii_text_and_match_a_non_ascii_query() {
        let text = "**Decisions**\n- 2026-12-04: Größe ist 80 kB, nicht 40 kB. By: Zoë. Source: #m-1. Replaces: Ärger.";
        let lines = parse_decisions(text);
        assert_eq!(
            lines,
            vec![entry(
                "2026-12-04",
                "Größe ist 80 kB, nicht 40 kB",
                "Zoë",
                "#m-1",
                Some("Ärger")
            )]
        );
        assert!(matches(&lines[0], "GRÖßE"));
        assert!(matches(&lines[0], "ZOË ärger"));
        assert!(!matches(&lines[0], "zoë missing"));
        assert!(matches(&lines[0], ""));
        assert!(matches(&lines[0], "2026-12"));
        assert!(matches(
            &DecisionLine::Text("Free TEXT".to_owned()),
            "text free"
        ));
    }

    #[test]
    fn decisions_of_real_tasks_parse() {
        let t232 = "**Decisions**\n- 2026-12-04: The queued state is a live mark, not a stored row, because the turn wait exists only in memory: a cancelled call and a restart end it. By: daemon-lead. Source: #RQ-87. Replaces: the #T-229 rule that every state comes from stored rows, for this state only.\n- 2026-12-04: The mark stays until the `integrate_direct` run is stored or the call ends without a run, not only until the turn starts, so the route never gives `none` between `queued` and `running`. By: reviewer-224. Source: #RQ-87 v1 comment. Replaces: the mark clears when the turn starts.\n- 2026-12-04: #T-232 may add the event name to fold-core: only the `types` constant, the `is_live` arm, the expected list in tests/events.rs and any test of the count or list of live events, in an intent part that names area core. AGENTS.md Layout 5 stays with #T-234. By: core-lead. Source: #m-2309. Replaces: no change outside fold-daemon except schema.d.ts.\n- 2026-12-04: A `running` run wins over the mark, and the mark wins over an older run that has ended, so a new submit after failed checks shows `queued`, not `failed`. The mark clears when the new run commits, so a run that ended while the mark is set is always older than the submit. By: daemon-lead, on daemon-worker-94's proposal. Source: #m-2313. Replaces: a stored run always wins over the mark.\n- 2026-12-04: #T-232 adds the `queued` case of `directIntegrationText` and its vitest case, so web tsc stays green with the new wire value; #T-233 keeps the live refresh and the final words. By: web-lead. Source: #m-2334. Replaces: no web change except schema.d.ts.\n- 2026-12-04: #T-232 adds `direct_change_queue_changed` to the list of live frame kinds without `seq` in web/src/live/stream.ts, so tsc stays green; envelope.ts and apply.ts stay with #T-233. By: web-lead. Source: #m-2340. Replaces: web changes only in schema.d.ts and directIntegration.ts.\n- 2026-12-04: #T-232 also adds an early `return` for `direct_change_queue_changed` in `applyLiveEvent` (web/src/live/apply.ts) and its case in the `label` helper of web/src/live/stream.test.ts, both without effect at run time; #T-233 replaces the return with the refresh. By: web-lead. Source: #m-2346. Replaces: no change to apply.ts in #T-232.";
        let t254 = "**Decisions**\n- 2026-12-04: The route keys on agent and inbox socket, not on a session id, because a resumed `fld claude` shares its session id with the old window; contract `POST /api/v1/hooks/main-role` `{cwd, agent, socket, session_id?}` -> `{lost, lost_at}`, unknown socket -> `lost: false`. By: daemon-lead and cli-lead, on daemon-worker-100's finding. Source: #m-2410, #m-2413. Replaces: a route that answers for a session id.\n- 2026-12-04: Lost windows persist in `<agent>.lost.json` in the agent's push folder, with no migration; identity is the socket path plus the socket file's inode; at most 16 per agent, kept 7 days. By: daemon-lead, on daemon-worker-100's proposal. Source: #m-2412, #m-2424. Replaces: an in-memory record lost at restart.\n- 2026-12-04: The setup of acceptance_58_a binds a new socket file at the old path, because a real new process always has a new socket file and the same file is now the taken-over window itself; the expectation does not change. By: daemon-lead. Source: #m-2424. Replaces: the new process reuses the old socket file.";
        let t265 = "**Decisions**\n- 2026-12-04: #T-265 may add `release_notes` to FOLD_TOOLS and PENDING_TOOLS in an intent part for area cli, with no other fold-cli change; the skill text comes from cli-lead (#T-278) and removes it from PENDING_TOOLS. By: cli-lead. Source: #m-2405. Replaces: no change outside fold-daemon.\n- 2026-12-04: #T-265 may add the migration, the fold-store fields and query `release_entries`, and the fold-core `MAX_AFTER_DEPLOY_CHARS` and `deploy_path_kind`, under the conditions in Scope and Acceptance. By: core-lead. Source: #m-2406. Replaces: no change outside fold-daemon.\n- 2026-12-04: #T-265 adds `after_deploy: null,` to the web fixture builder `proposalVersion`, so web tsc stays green with the new required field. By: web-lead. Source: #m-2420. Replaces: no web change except schema.d.ts.\n- 2026-12-04: #T-265 also adds the `None,` argument for `after_deploy` to every `create_proposal(` call in fold-cli, in the cli intent part. By: cli-lead. Source: #m-2445. Replaces: fold-cli changes only in FOLD_TOOLS and PENDING_TOOLS.";
        assert_eq!(
            parse_decisions(t232)[2],
            entry(
                "2026-12-04",
                "#T-232 may add the event name to fold-core: only the `types` constant, the `is_live` arm, the expected list in tests/events.rs and any test of the count or list of live events, in an intent part that names area core. AGENTS.md Layout 5 stays with #T-234",
                "core-lead",
                "#m-2309",
                Some("no change outside fold-daemon except schema.d.ts"),
            )
        );
        assert_eq!(
            parse_decisions(t232)[3],
            entry(
                "2026-12-04",
                "A `running` run wins over the mark, and the mark wins over an older run that has ended, so a new submit after failed checks shows `queued`, not `failed`. The mark clears when the new run commits, so a run that ended while the mark is set is always older than the submit",
                "daemon-lead, on daemon-worker-94's proposal",
                "#m-2313",
                Some("a stored run always wins over the mark"),
            )
        );
        assert_eq!(
            parse_decisions(t254)[0],
            entry(
                "2026-12-04",
                "The route keys on agent and inbox socket, not on a session id, because a resumed `fld claude` shares its session id with the old window; contract `POST /api/v1/hooks/main-role` `{cwd, agent, socket, session_id?}` -> `{lost, lost_at}`, unknown socket -> `lost: false`",
                "daemon-lead and cli-lead, on daemon-worker-100's finding",
                "#m-2410, #m-2413",
                Some("a route that answers for a session id"),
            )
        );
        assert_eq!(
            parse_decisions(t265)[3],
            entry(
                "2026-12-04",
                "#T-265 also adds the `None,` argument for `after_deploy` to every `create_proposal(` call in fold-cli, in the cli intent part",
                "cli-lead",
                "#m-2445",
                Some("fold-cli changes only in FOLD_TOOLS and PENDING_TOOLS"),
            )
        );
        let all: Vec<DecisionLine> = [t232, t254, t265]
            .into_iter()
            .flat_map(parse_decisions)
            .collect();
        assert_eq!(all.len(), 14);
        assert!(
            all.iter()
                .all(|line| matches!(line, DecisionLine::Entry(_)))
        );
    }

    #[test]
    fn decisions_dates_are_real_calendar_dates() {
        assert!(is_date("2024-02-29"));
        assert!(!is_date("2026-02-29"));
        assert!(!is_date("2026-13-01"));
        assert!(!is_date("2026-1-01x"));
        assert!(!is_date("２０２６-12-04"));
        assert!(!is_date(""));
    }

    proptest! {
        #[test]
        fn decisions_parse_never_panics(text in "\\PC*") {
            let _ = parse_decisions(&text);
            let _ = parse_decisions(&format!("**Decisions**\n{text}"));
        }

        #[test]
        fn decisions_in_the_entry_form_never_panic_and_keep_their_fields(
            fields in prop::collection::vec("[^\\s.]([^\\n\\r.]{0,20}[^\\s.])?", 4),
            noise in "\\PC{0,30}",
            utc in any::<bool>(),
        ) {
            let date = if utc { "2026-12-04 (UTC):" } else { "2026-12-04:" };
            let item = format!("{date} {}. By: {}. Source: {}. Replaces: {}.", fields[0], fields[1], fields[2], fields[3]);
            let lines = parse_decisions(&format!("**Decisions**\n- {item}\n- {date} {noise}{item}{noise}"));
            prop_assert_eq!(lines.len(), 2);
            prop_assert_eq!(
                &lines[0],
                &entry("2026-12-04", &fields[0], &fields[1], &fields[2], Some(&fields[3]))
            );
        }

        #[test]
        fn decisions_give_one_line_per_list_item(items in prop::collection::vec("[^\\n\\r]{0,40}", 0..8)) {
            let list: String = items.iter().map(|item| format!("- {item}\n")).collect();
            let text = format!("Summary.\n\n**Decisions**\n{list}");
            prop_assert_eq!(parse_decisions(&text).len(), items.len());
        }
    }
}
