use serde_json::json;

use crate::error::{FoldError, codes};
use crate::tasks::decisions::{DecisionLine, parse_decisions, without_decisions};

/// One of the three parts of the reason of a reopen.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ReasonPart {
    Defect,
    HowFound,
    Evidence,
}

impl ReasonPart {
    pub const fn as_str(self) -> &'static str {
        match self {
            ReasonPart::Defect => "defect",
            ReasonPart::HowFound => "how_found",
            ReasonPart::Evidence => "evidence",
        }
    }
}

/// Why a Done code task reopens: the defect in the integrated work, how it was found, and the evidence of it. Each part is trimmed and never empty.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ReopenReason {
    pub defect: String,
    pub how_found: String,
    pub evidence: String,
}

/// The inputs of a reopen of a Done code task: the three parts of the reason as the caller gave them, the description the task has now and the corrected one that replaces it.
#[derive(Debug, Clone, Copy)]
pub struct CodeReopen<'a> {
    pub defect: &'a str,
    pub how_found: &'a str,
    pub evidence: &'a str,
    pub current_description: &'a str,
    pub new_description: &'a str,
}

/// Why a reopen of a code task is refused. Each refusal has its own stable code and a hint that names the next step.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ReopenRefusal {
    ReasonMissing(ReasonPart),
    DescriptionUnchanged,
    DecisionMissing,
}

impl ReopenRefusal {
    pub const fn code(self) -> &'static str {
        match self {
            ReopenRefusal::ReasonMissing(_) => codes::TASK_REOPEN_REASON_MISSING,
            ReopenRefusal::DescriptionUnchanged => codes::TASK_REOPEN_DESCRIPTION_UNCHANGED,
            ReopenRefusal::DecisionMissing => codes::TASK_REOPEN_DECISION_MISSING,
        }
    }

    pub const fn message(self) -> &'static str {
        match self {
            ReopenRefusal::ReasonMissing(ReasonPart::Defect) => {
                "a reopen of a code task needs the defect"
            }
            ReopenRefusal::ReasonMissing(ReasonPart::HowFound) => {
                "a reopen of a code task needs how the defect was found"
            }
            ReopenRefusal::ReasonMissing(ReasonPart::Evidence) => {
                "a reopen of a code task needs the evidence of the defect"
            }
            ReopenRefusal::DescriptionUnchanged => {
                "the corrected description changes no text outside its Decisions section"
            }
            ReopenRefusal::DecisionMissing => {
                "the corrected description has no new dated entry with a source under Decisions"
            }
        }
    }

    pub const fn hint(self) -> &'static str {
        match self {
            ReopenRefusal::ReasonMissing(_) => {
                "give the defect, how it was found and the evidence, each as text that is not empty"
            }
            ReopenRefusal::DescriptionUnchanged => {
                "call get_task to read the description, then give the corrected Scope or Acceptance text, so the old value no longer shows"
            }
            ReopenRefusal::DecisionMissing => {
                "add a line `- <date, UTC>: <decision>. By: <who>. Source: <source>. Replaces: <old value>.` under the **Decisions** heading"
            }
        }
    }
}

impl From<ReopenRefusal> for FoldError {
    fn from(refusal: ReopenRefusal) -> Self {
        let error = FoldError::new(refusal.code(), refusal.message()).with_hint(refusal.hint());
        match refusal {
            ReopenRefusal::ReasonMissing(part) => {
                error.with_details([("part", json!(part.as_str()))])
            }
            _ => error,
        }
    }
}

/// Checks the reopen of a Done code task and returns its reason. The checks run in order, so a refusal names the first fault: a reason part that is empty or only white space (defect, how found, evidence); a corrected description whose text outside the `Decisions` section equals the current one after trimming, so a new entry alone does not pass; a corrected description whose `Decisions` section has no entry that the current description lacks. An entry has a calendar date, a decision, who decided and a source, as the decisions parser reads it, so a new entry without a source or a date counts as none. The check sees that the rule text changed, not that the old value is gone from it: that stays the writer's duty.
pub fn check_code_reopen(input: &CodeReopen<'_>) -> Result<ReopenReason, ReopenRefusal> {
    let part = |text: &str, part: ReasonPart| {
        let text = text.trim();
        if text.is_empty() {
            Err(ReopenRefusal::ReasonMissing(part))
        } else {
            Ok(text.to_owned())
        }
    };
    let reason = ReopenReason {
        defect: part(input.defect, ReasonPart::Defect)?,
        how_found: part(input.how_found, ReasonPart::HowFound)?,
        evidence: part(input.evidence, ReasonPart::Evidence)?,
    };
    if without_decisions(input.new_description) == without_decisions(input.current_description) {
        return Err(ReopenRefusal::DescriptionUnchanged);
    }
    let before = parse_decisions(input.current_description);
    let added = parse_decisions(input.new_description)
        .into_iter()
        .any(|line| matches!(line, DecisionLine::Entry(_)) && !before.contains(&line));
    if !added {
        return Err(ReopenRefusal::DecisionMissing);
    }
    Ok(reason)
}

#[cfg(test)]
mod tests {
    use super::*;

    const CURRENT: &str = "Scope: the cache holds 40k entries.\n\n**Decisions**\n- 2026-12-01: use a cache. By: user. Source: #m-1.";
    const CORRECTED: &str = "Scope: the cache holds 80k entries.\n\n**Decisions**\n- 2026-12-01: use a cache. By: user. Source: #m-1.\n- 2026-12-11: the cache holds 80k entries. By: user. Source: #m-9. Replaces: 40k entries.";

    fn input<'a>(
        defect: &'a str,
        how_found: &'a str,
        evidence: &'a str,
        new_description: &'a str,
    ) -> CodeReopen<'a> {
        CodeReopen {
            defect,
            how_found,
            evidence,
            current_description: CURRENT,
            new_description,
        }
    }

    fn ok() -> CodeReopen<'static> {
        input(
            "it drops entries",
            "a user report",
            "test X fails",
            CORRECTED,
        )
    }

    #[test]
    fn a_complete_reopen_returns_its_trimmed_reason() {
        let reason = check_code_reopen(&input(
            "  it drops entries ",
            "a user report\n",
            " test X fails",
            CORRECTED,
        ))
        .unwrap();
        assert_eq!(
            reason,
            ReopenReason {
                defect: "it drops entries".to_owned(),
                how_found: "a user report".to_owned(),
                evidence: "test X fails".to_owned(),
            }
        );
    }

    #[test]
    fn each_missing_reason_part_is_refused_with_its_part_named() {
        for (defect, how_found, evidence, part) in [
            ("", "found", "proof", ReasonPart::Defect),
            ("  \n", "found", "proof", ReasonPart::Defect),
            ("bug", "", "proof", ReasonPart::HowFound),
            ("bug", "\t", "proof", ReasonPart::HowFound),
            ("bug", "found", "", ReasonPart::Evidence),
            ("bug", "found", "   ", ReasonPart::Evidence),
        ] {
            let refusal =
                check_code_reopen(&input(defect, how_found, evidence, CORRECTED)).unwrap_err();
            assert_eq!(refusal, ReopenRefusal::ReasonMissing(part));
            let error = FoldError::from(refusal);
            assert_eq!(error.code(), codes::TASK_REOPEN_REASON_MISSING);
            assert_eq!(error.details().unwrap()["part"], part.as_str());
            assert!(error.hint().unwrap().contains("evidence"));
        }
        let first = check_code_reopen(&input("", "", "", CORRECTED)).unwrap_err();
        assert_eq!(first, ReopenRefusal::ReasonMissing(ReasonPart::Defect));
    }

    #[test]
    fn a_description_that_does_not_differ_is_refused() {
        let entry_only = CORRECTED.replace("80k entries.\n", "40k entries.\n");
        let restated = format!("{CURRENT}\n- 2026-12-01: use a cache. By: user. Source: #m-1.");
        for same in [
            CURRENT,
            "\n  Scope: the cache holds 40k entries.\n\n**Decisions**\n- 2026-12-01: use a cache. By: user. Source: #m-1.\n\n",
            &entry_only,
            &restated,
        ] {
            let refusal = check_code_reopen(&input("bug", "found", "proof", same)).unwrap_err();
            assert_eq!(refusal, ReopenRefusal::DescriptionUnchanged);
            let error = FoldError::from(refusal);
            assert_eq!(error.code(), codes::TASK_REOPEN_DESCRIPTION_UNCHANGED);
            assert!(error.hint().unwrap().contains("get_task"));
            assert!(error.details().is_none());
        }
    }

    #[test]
    fn a_description_without_a_new_dated_entry_with_a_source_is_refused() {
        let no_entry = CORRECTED.replace(
            "\n- 2026-12-11: the cache holds 80k entries. By: user. Source: #m-9. Replaces: 40k entries.",
            "",
        );
        let no_source = CORRECTED.replace(" Source: #m-9.", "");
        let no_date = CORRECTED.replace("2026-12-11", "yesterday");
        let bad_date = CORRECTED.replace("2026-12-11", "2026-13-40");
        let no_heading = "Scope: the cache holds 80k entries.";
        let moved_old = CORRECTED.replace("**Decisions**", "**Notes**");
        for description in [
            no_entry.as_str(),
            &no_source,
            &no_date,
            &bad_date,
            no_heading,
            &moved_old,
        ] {
            let refusal =
                check_code_reopen(&input("bug", "found", "proof", description)).unwrap_err();
            assert_eq!(refusal, ReopenRefusal::DecisionMissing, "{description}");
            let error = FoldError::from(refusal);
            assert_eq!(error.code(), codes::TASK_REOPEN_DECISION_MISSING);
            assert!(error.hint().unwrap().contains("**Decisions**"));
        }
    }

    #[test]
    fn a_new_entry_is_accepted_with_either_date_form_and_without_replaces() {
        for entry in [
            "- 2026-12-11 (UTC): a rule. By: @ana. Source: the main agent's conversation.",
            "- 2026-12-11: a rule. By: @ana. Source: #m-9. Replaces: x.",
        ] {
            let description = format!("{}\n{entry}", CURRENT.replace("40k", "80k"));
            assert!(check_code_reopen(&input("bug", "found", "proof", &description)).is_ok());
        }
        assert!(check_code_reopen(&ok()).is_ok());
    }

    #[test]
    fn the_first_fault_decides_the_refusal() {
        let refusal = check_code_reopen(&input("bug", "found", "", CURRENT)).unwrap_err();
        assert_eq!(refusal, ReopenRefusal::ReasonMissing(ReasonPart::Evidence));
        let refusal = check_code_reopen(&input("bug", "found", "proof", CURRENT)).unwrap_err();
        assert_eq!(refusal, ReopenRefusal::DescriptionUnchanged);
    }

    #[test]
    fn the_codes_are_stable() {
        assert_eq!(
            ReopenRefusal::ReasonMissing(ReasonPart::Defect).code(),
            "task_reopen_reason_missing"
        );
        assert_eq!(
            ReopenRefusal::DescriptionUnchanged.code(),
            "task_reopen_description_unchanged"
        );
        assert_eq!(
            ReopenRefusal::DecisionMissing.code(),
            "task_reopen_decision_missing"
        );
    }
}
