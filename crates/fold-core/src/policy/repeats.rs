use std::collections::{BTreeSet, VecDeque};
use std::fmt::Write as _;

use serde_json::Value;

use crate::error::codes;
use crate::ids::CheckRunId;
use crate::reviews::checks::{Outcome, RunReason, RunState};

use super::PolicyDenied;
use super::workers::Starter;

/// The failed runs of one task on the same base and tree, with the same failed required checks and no pass between, after which fold refuses one more `run_checks`. One retry stays allowed, so a flaky check can still show itself by passing.
pub const CHECK_FAILURE_BOUND: u32 = 2;

/// The identical refusals in a row of one session's tool call at which fold gives the escalation hint and tells the agent's lead.
pub const REFUSAL_BOUND: u32 = 3;

/// What one ended proposal-stage run says to the repeat rule.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum RunOutcome {
    /// The checks passed, also when the command the run waited for was refused after: the run ends a chain of failures.
    Passed,
    /// Required checks failed: the run's failure signature, by check name, never empty.
    Failed(BTreeSet<String>),
    /// The run says nothing of the change, such as a time-out alone, a failed setup, a kill, a cancel, a wait for a build slot, an edit during the run or a fault of fold. It neither counts nor ends a chain.
    Outage,
}

impl RunOutcome {
    /// The outcome of a run that ended as `state` for `reason`, whose required checks that failed are `signature` ([`failure_signature`]).
    pub fn of(state: RunState, reason: Option<RunReason>, signature: BTreeSet<String>) -> Self {
        match (state, reason) {
            (RunState::Passed, _) | (RunState::Stopped, Some(RunReason::Refused)) => Self::Passed,
            (RunState::Failed, Some(RunReason::CheckFailed)) if !signature.is_empty() => {
                Self::Failed(signature)
            }
            _ => Self::Outage,
        }
    }
}

/// The names of the required checks of a run that failed, from its results as (check name, required, outcome); the setup is `None`. A time-out is an outage, not a failure of the change, so it is left out.
pub fn failure_signature<'a>(
    results: impl IntoIterator<Item = (Option<&'a str>, bool, Outcome)>,
) -> BTreeSet<String> {
    results
        .into_iter()
        .filter(|(_, required, outcome)| *required && *outcome == Outcome::Failed)
        .filter_map(|(check, _, _)| check.map(str::to_owned))
        .collect()
}

/// A chain of identical failures that [`repeated`] found.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RepeatFinding {
    /// The failed runs of the chain, oldest first.
    pub runs: Vec<CheckRunId>,
    /// The required checks that failed in each of them, by name.
    pub checks: Vec<String>,
    pub count: u32,
}

/// The chain of identical failures that ends with the newest run of `runs`, the ended runs of one task on one base and tree, newest first, once it holds at least `bound` runs. Outages are skipped; a pass or another signature ends the chain. A chain with a check of `flaky`, the checks known to fail flakily, is never a finding, so a flaky check never refuses a run.
pub fn repeated(
    runs: &[(CheckRunId, RunOutcome)],
    flaky: &BTreeSet<String>,
    bound: u32,
) -> Option<RepeatFinding> {
    let mut chain = Vec::new();
    let mut signature: Option<&BTreeSet<String>> = None;
    for (run, outcome) in runs {
        match outcome {
            RunOutcome::Outage => {}
            RunOutcome::Passed => break,
            RunOutcome::Failed(failed) => match signature {
                None => {
                    signature = Some(failed);
                    chain.push(*run);
                }
                Some(first) if first == failed => chain.push(*run),
                Some(_) => break,
            },
        }
    }
    let checks = signature?;
    let count = u32::try_from(chain.len()).unwrap_or(u32::MAX);
    if count < bound || checks.iter().any(|check| flaky.contains(check)) {
        return None;
    }
    chain.reverse();
    Some(RepeatFinding {
        runs: chain,
        checks: checks.iter().cloned().collect(),
        count,
    })
}

/// A worker that asks for the checks again after [`repeated`] found `finding` on the same tree is refused: the same run would fail the same way. A human is never refused, and neither is the system. The hint names the step the refused agent can take instead.
pub fn can_run_checks_again(
    starter: &Starter,
    finding: Option<&RepeatFinding>,
) -> Result<(), PolicyDenied> {
    if finding.is_none() {
        return Ok(());
    }
    let hint = match starter {
        Starter::Human | Starter::System => return Ok(()),
        Starter::ShortLived => {
            "change the tracked files so the failed checks can pass, then call run_checks again; call get_check_run for the logs, or send_message to your lead with what you tried"
        }
        Starter::AreaLead(_) | Starter::ReviewLead => {
            "change the tracked files first, or start a worker with start_worker to find the cause, or ask the humans with send_message and asks_human"
        }
        Starter::MainAgent => {
            "change the tracked files first, or ask the user how to go on, or send_message with asks_human"
        }
        Starter::Unsupervised => {
            "change the tracked files first, or send_message to the main agent with what you tried"
        }
    };
    Err(PolicyDenied {
        code: codes::CHECKS_REPEATED_FAILURE,
        message: "the same required checks failed twice on this tree and base with no pass between, so fold does not run them again",
        hint,
    })
}

/// The hint that replaces the usual one once an agent repeated a refused call [`REFUSAL_BOUND`] times in a row: the same call would be refused again, so the step is to change it or to ask. `None` for a human and the system, which fold never refuses for repeating.
pub fn repeat_escalation_hint(starter: &Starter) -> Option<&'static str> {
    match starter {
        Starter::Human | Starter::System => None,
        Starter::ShortLived => Some(
            "fold refused this same call three times in a row, so do not send it again: change what the error names, or send_message to your lead with the refusal and what you tried",
        ),
        Starter::AreaLead(_) | Starter::ReviewLead => Some(
            "fold refused this same call three times in a row, so do not send it again: change what the error names, start a worker with start_worker to find the cause, or ask the humans with send_message and asks_human",
        ),
        Starter::MainAgent => Some(
            "fold refused this same call three times in a row, so do not send it again: change what the error names, or ask the user how to go on",
        ),
        Starter::Unsupervised => Some(
            "fold refused this same call three times in a row, so do not send it again: change what the error names, or send_message to the main agent",
        ),
    }
}

/// The key of a refused tool call: a hash of the tool, the error code and the arguments in a canonical form, whose object keys are sorted at every depth, so the same call gives the same key whatever order its keys came in. Only the hash is kept, never the arguments.
pub fn call_key(tool: &str, code: &str, arguments: &Value) -> [u8; 32] {
    let mut text = String::new();
    canonical(arguments, &mut text);
    let mut hasher = blake3::Hasher::new();
    for part in [tool, code, text.as_str()] {
        hasher.update(&u64::try_from(part.len()).unwrap_or(u64::MAX).to_le_bytes());
        hasher.update(part.as_bytes());
    }
    *hasher.finalize().as_bytes()
}

fn canonical(value: &Value, out: &mut String) {
    match value {
        Value::Object(map) => {
            let mut keys: Vec<&String> = map.keys().collect();
            keys.sort();
            out.push('{');
            for (index, key) in keys.into_iter().enumerate() {
                if index > 0 {
                    out.push(',');
                }
                string(key, out);
                out.push(':');
                if let Some(item) = map.get(key) {
                    canonical(item, out);
                }
            }
            out.push('}');
        }
        Value::Array(items) => {
            out.push('[');
            for (index, item) in items.iter().enumerate() {
                if index > 0 {
                    out.push(',');
                }
                canonical(item, out);
            }
            out.push(']');
        }
        Value::String(text) => string(text, out),
        Value::Null | Value::Bool(_) | Value::Number(_) => {
            let _ = write!(out, "{value}");
        }
    }
}

fn string(text: &str, out: &mut String) {
    let _ = write!(out, "{}", Value::String(text.to_owned()));
}

/// The codes of a fault of fold or of its project, and of a pause the user made, which say nothing of the call: a repeat of them never counts toward [`REFUSAL_BOUND`], so it never replaces their own hint and never tells a lead.
pub fn counts_as_refusal(code: &str) -> bool {
    ![
        codes::INTERNAL_ERROR,
        codes::DATABASE_LOCKED,
        codes::DAEMON_RESTARTING,
        codes::PROJECT_UNAVAILABLE,
        codes::PROJECT_PAUSED,
    ]
    .contains(&code)
}

/// The escalated keys a session remembers as told; the oldest is forgotten first, so a session that lives for days holds a fixed amount.
const TOLD_KEPT: usize = 64;

/// The refused calls in a row of one session, as fold counts them toward [`REFUSAL_BOUND`]: any other call, answered or refused, starts the count again.
#[derive(Debug, Clone, Default)]
pub struct RefusalStreak {
    key: Option<[u8; 32]>,
    count: u32,
    /// The last [`TOLD_KEPT`] keys whose escalation fold told, so each key is told once while it is kept.
    told: VecDeque<[u8; 32]>,
}

/// What a refusal of a repeated call calls for.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Escalation {
    /// The identical refusals in a row, this one included.
    pub count: u32,
    /// The first escalation of this key: fold tells the agent's lead.
    pub tell: bool,
}

impl RefusalStreak {
    /// Counts a refusal of the call `key`, and gives the escalation once the same key was refused [`REFUSAL_BOUND`] times in a row.
    pub fn refused(&mut self, key: [u8; 32]) -> Option<Escalation> {
        if self.key == Some(key) {
            self.count = self.count.saturating_add(1);
        } else {
            self.key = Some(key);
            self.count = 1;
        }
        if self.count < REFUSAL_BOUND {
            return None;
        }
        let tell = !self.told.contains(&key);
        if tell {
            if self.told.len() == TOLD_KEPT {
                self.told.pop_front();
            }
            self.told.push_back(key);
        }
        Some(Escalation {
            count: self.count,
            tell,
        })
    }

    /// A call that fold answered ends the run of refusals.
    pub fn answered(&mut self) {
        self.key = None;
        self.count = 0;
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::agents::AreaName;
    use proptest::prelude::*;

    fn run(number: u32) -> CheckRunId {
        CheckRunId::from_number(number).unwrap()
    }

    fn failed(names: &[&str]) -> RunOutcome {
        RunOutcome::Failed(names.iter().map(|name| (*name).to_owned()).collect())
    }

    /// `outcomes` newest first, the newest with the highest run number.
    fn newest_first(outcomes: Vec<RunOutcome>) -> Vec<(CheckRunId, RunOutcome)> {
        let len = u32::try_from(outcomes.len()).unwrap();
        (0..len)
            .map(|index| run(len - index))
            .zip(outcomes)
            .collect()
    }

    #[test]
    fn the_signature_holds_only_required_failed_checks() {
        let signature = failure_signature([
            (None, true, Outcome::Failed),
            (Some("unit"), true, Outcome::Failed),
            (Some("style"), false, Outcome::Failed),
            (Some("slow"), true, Outcome::TimedOut),
            (Some("lint"), true, Outcome::Passed),
            (Some("docs"), true, Outcome::Skipped),
            (Some("e2e"), true, Outcome::NotRun),
        ]);
        assert_eq!(signature, BTreeSet::from(["unit".to_owned()]));
    }

    #[test]
    fn only_a_check_failure_with_a_signature_is_a_failure() {
        let unit = BTreeSet::from(["unit".to_owned()]);
        assert_eq!(
            RunOutcome::of(RunState::Failed, Some(RunReason::CheckFailed), unit.clone()),
            RunOutcome::Failed(unit.clone())
        );
        assert_eq!(
            RunOutcome::of(
                RunState::Failed,
                Some(RunReason::CheckFailed),
                BTreeSet::new()
            ),
            RunOutcome::Outage
        );
        assert_eq!(
            RunOutcome::of(RunState::Passed, None, BTreeSet::new()),
            RunOutcome::Passed
        );
        assert_eq!(
            RunOutcome::of(RunState::Stopped, Some(RunReason::Refused), BTreeSet::new()),
            RunOutcome::Passed
        );
        for reason in [
            RunReason::SetupFailed,
            RunReason::Killed,
            RunReason::NoBuildSlot,
            RunReason::Cancelled,
            RunReason::FilesChanged,
            RunReason::WorkspaceChanged,
            RunReason::FoldFailed,
            RunReason::DaemonStopped,
        ] {
            assert_eq!(
                RunOutcome::of(RunState::Failed, Some(reason), unit.clone()),
                RunOutcome::Outage,
                "{reason:?}"
            );
            assert_eq!(
                RunOutcome::of(RunState::Stopped, Some(reason), unit.clone()),
                RunOutcome::Outage,
                "{reason:?}"
            );
        }
    }

    #[test]
    fn two_identical_failures_are_a_finding_and_one_is_not() {
        let flaky = BTreeSet::new();
        let one = newest_first(vec![failed(&["unit"])]);
        assert_eq!(repeated(&one, &flaky, CHECK_FAILURE_BOUND), None);
        let two = newest_first(vec![failed(&["unit"]), failed(&["unit"])]);
        let finding = repeated(&two, &flaky, CHECK_FAILURE_BOUND).unwrap();
        assert_eq!(finding.count, 2);
        assert_eq!(finding.runs, [run(1), run(2)]);
        assert_eq!(finding.checks, ["unit"]);
    }

    #[test]
    fn outages_are_skipped_and_a_pass_ends_the_chain() {
        let flaky = BTreeSet::new();
        let skipped = newest_first(vec![
            failed(&["unit"]),
            RunOutcome::Outage,
            failed(&["unit"]),
        ]);
        assert_eq!(
            repeated(&skipped, &flaky, CHECK_FAILURE_BOUND)
                .unwrap()
                .runs,
            [run(1), run(3)]
        );
        let passed = newest_first(vec![
            failed(&["unit"]),
            RunOutcome::Passed,
            failed(&["unit"]),
        ]);
        assert_eq!(repeated(&passed, &flaky, CHECK_FAILURE_BOUND), None);
        let newest_outage = newest_first(vec![RunOutcome::Outage, failed(&["unit"])]);
        assert_eq!(repeated(&newest_outage, &flaky, CHECK_FAILURE_BOUND), None);
    }

    #[test]
    fn another_signature_ends_the_chain() {
        let flaky = BTreeSet::new();
        let runs = newest_first(vec![
            failed(&["unit"]),
            failed(&["unit", "lint"]),
            failed(&["unit"]),
        ]);
        assert_eq!(repeated(&runs, &flaky, CHECK_FAILURE_BOUND), None);
    }

    fn signature() -> impl Strategy<Value = BTreeSet<String>> {
        proptest::collection::btree_set("[a-d]", 1..4)
    }

    fn outcome() -> impl Strategy<Value = RunOutcome> {
        prop_oneof![
            Just(RunOutcome::Passed),
            Just(RunOutcome::Outage),
            signature().prop_map(RunOutcome::Failed),
        ]
    }

    proptest! {
        #[test]
        fn a_finding_is_a_chain_of_one_signature_at_the_bound(
            outcomes in proptest::collection::vec(outcome(), 0..12),
            bound in 1u32..4,
        ) {
            let runs = newest_first(outcomes);
            let Some(finding) = repeated(&runs, &BTreeSet::new(), bound) else {
                return Ok(());
            };
            prop_assert!(finding.count >= bound);
            prop_assert_eq!(finding.runs.len(), finding.count as usize);
            let expected: BTreeSet<String> = finding.checks.iter().cloned().collect();
            for id in &finding.runs {
                let outcome = &runs.iter().find(|(run, _)| run == id).unwrap().1;
                prop_assert_eq!(outcome, &RunOutcome::Failed(expected.clone()));
            }
            let newest = runs.iter().find(|(_, outcome)| *outcome != RunOutcome::Outage).unwrap();
            prop_assert_eq!(finding.runs.last(), Some(&newest.0));
        }

        #[test]
        fn a_flaky_check_never_makes_a_finding(
            outcomes in proptest::collection::vec(outcome(), 0..12),
            flaky in signature(),
        ) {
            let runs = newest_first(outcomes);
            if let Some(finding) = repeated(&runs, &flaky, CHECK_FAILURE_BOUND) {
                prop_assert!(finding.checks.iter().all(|check| !flaky.contains(check)));
            }
        }

        #[test]
        fn equal_signatures_repeat_and_unequal_ones_do_not(
            first in signature(),
            second in signature(),
        ) {
            let runs = newest_first(vec![
                RunOutcome::Failed(second.clone()),
                RunOutcome::Failed(first.clone()),
            ]);
            let found = repeated(&runs, &BTreeSet::new(), CHECK_FAILURE_BOUND).is_some();
            prop_assert_eq!(found, first == second);
        }

        #[test]
        fn the_call_key_ignores_the_order_of_object_keys(
            entries in proptest::collection::btree_map("[a-z]{1,6}", "[a-z0-9 ]{0,8}", 0..8),
        ) {
            let forward: serde_json::Map<String, Value> = entries
                .iter()
                .map(|(key, value)| (key.clone(), Value::String(value.clone())))
                .collect();
            let backward: serde_json::Map<String, Value> = entries
                .iter()
                .rev()
                .map(|(key, value)| (key.clone(), Value::String(value.clone())))
                .collect();
            let nested = |map: serde_json::Map<String, Value>| serde_json::json!({ "outer": map, "list": [1, 2] });
            prop_assert_eq!(
                call_key("get_task", codes::TASK_NOT_FOUND, &Value::Object(forward.clone())),
                call_key("get_task", codes::TASK_NOT_FOUND, &Value::Object(backward.clone()))
            );
            prop_assert_eq!(
                call_key("get_task", codes::TASK_NOT_FOUND, &nested(forward)),
                call_key("get_task", codes::TASK_NOT_FOUND, &nested(backward))
            );
        }
    }

    #[test]
    fn the_call_key_tells_tools_codes_and_arguments_apart() {
        let task = serde_json::json!({"task": "T-1"});
        let key = call_key("get_task", codes::TASK_NOT_FOUND, &task);
        assert_ne!(key, call_key("get_proposal", codes::TASK_NOT_FOUND, &task));
        assert_ne!(key, call_key("get_task", codes::INVALID_ID, &task));
        assert_ne!(
            key,
            call_key(
                "get_task",
                codes::TASK_NOT_FOUND,
                &serde_json::json!({"task": "T-2"})
            )
        );
        assert_ne!(
            call_key("ab", "c", &Value::Null),
            call_key("a", "bc", &Value::Null)
        );
    }

    #[test]
    fn the_third_identical_refusal_escalates_and_tells_once_per_key() {
        let mut streak = RefusalStreak::default();
        let key = [1; 32];
        assert_eq!(streak.refused(key), None);
        assert_eq!(streak.refused(key), None);
        assert_eq!(
            streak.refused(key),
            Some(Escalation {
                count: 3,
                tell: true
            })
        );
        assert_eq!(
            streak.refused(key),
            Some(Escalation {
                count: 4,
                tell: false
            })
        );
        streak.answered();
        for _ in 0..2 {
            assert_eq!(streak.refused(key), None);
        }
        assert_eq!(
            streak.refused(key),
            Some(Escalation {
                count: 3,
                tell: false
            })
        );
    }

    #[test]
    fn another_call_between_refusals_starts_the_count_again() {
        let mut streak = RefusalStreak::default();
        let (key, other) = ([1; 32], [2; 32]);
        streak.refused(key);
        streak.refused(key);
        streak.refused(other);
        assert_eq!(streak.refused(key), None);
        assert_eq!(streak.refused(key), None);
        assert_eq!(
            streak.refused(key),
            Some(Escalation {
                count: 3,
                tell: true
            })
        );
    }

    #[test]
    fn a_session_forgets_the_oldest_told_key_past_its_bound() {
        let mut streak = RefusalStreak::default();
        let escalate = |streak: &mut RefusalStreak, key: [u8; 32]| {
            streak.refused(key);
            streak.refused(key);
            streak.refused(key).unwrap().tell
        };
        for number in 0..=TOLD_KEPT {
            let key = [u8::try_from(number).unwrap(); 32];
            assert!(escalate(&mut streak, key), "{number}");
        }
        assert_eq!(streak.told.len(), TOLD_KEPT);
        let newest = [u8::try_from(TOLD_KEPT).unwrap(); 32];
        assert!(!escalate(&mut streak, newest));
        assert!(escalate(&mut streak, [0; 32]));
    }

    #[test]
    fn faults_and_a_pause_never_count_as_refusals() {
        for code in [
            codes::INTERNAL_ERROR,
            codes::DATABASE_LOCKED,
            codes::DAEMON_RESTARTING,
            codes::PROJECT_UNAVAILABLE,
            codes::PROJECT_PAUSED,
        ] {
            assert!(!counts_as_refusal(code), "{code}");
        }
        for code in [
            codes::TASK_NOT_FOUND,
            codes::CHECKS_RUNNING,
            codes::CHECKS_REPEATED_FAILURE,
        ] {
            assert!(counts_as_refusal(code), "{code}");
        }
    }

    fn every_starter() -> Vec<Starter> {
        vec![
            Starter::Human,
            Starter::System,
            Starter::MainAgent,
            Starter::Unsupervised,
            Starter::AreaLead(AreaName::parse("web").unwrap()),
            Starter::ReviewLead,
            Starter::ShortLived,
        ]
    }

    #[test]
    fn a_repeated_failure_refuses_every_agent_with_its_own_step_and_never_a_human() {
        let finding = RepeatFinding {
            runs: vec![run(1), run(2)],
            checks: vec!["unit".to_owned()],
            count: 2,
        };
        for starter in every_starter() {
            assert!(can_run_checks_again(&starter, None).is_ok(), "{starter:?}");
            let refused = can_run_checks_again(&starter, Some(&finding));
            match starter {
                Starter::Human | Starter::System => assert!(refused.is_ok(), "{starter:?}"),
                _ => {
                    let denied = refused.unwrap_err();
                    assert_eq!(denied.code(), codes::CHECKS_REPEATED_FAILURE);
                    let hint = denied.hint();
                    assert!(hint.contains("change the tracked files"), "{starter:?}");
                    let step = match starter {
                        Starter::ShortLived => "send_message to your lead",
                        Starter::AreaLead(_) | Starter::ReviewLead => "start_worker",
                        Starter::MainAgent => "ask the user",
                        Starter::Unsupervised => "send_message to the main agent",
                        Starter::Human | Starter::System => unreachable!(),
                    };
                    assert!(hint.contains(step), "{starter:?}: {hint}");
                }
            }
        }
    }

    #[test]
    fn the_escalation_hint_names_each_agents_own_step_and_no_human_gets_one() {
        for starter in every_starter() {
            let hint = repeat_escalation_hint(&starter);
            let step = match starter {
                Starter::Human | Starter::System => {
                    assert_eq!(hint, None, "{starter:?}");
                    continue;
                }
                Starter::ShortLived => "send_message to your lead",
                Starter::AreaLead(_) | Starter::ReviewLead => "asks_human",
                Starter::MainAgent => "ask the user",
                Starter::Unsupervised => "send_message to the main agent",
            };
            let hint = hint.unwrap();
            assert!(hint.contains("do not send it again"), "{starter:?}");
            assert!(hint.contains(step), "{starter:?}: {hint}");
        }
    }
}
