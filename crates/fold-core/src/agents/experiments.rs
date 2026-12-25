use std::fmt::Write as _;

use crate::agents::effort::Effort;
use crate::agents::roles::{CacheTtl, Role};
use crate::config::{RoleConfig, Runtime};
use crate::error::{FoldError, codes};
use crate::tasks::define_names;
use crate::time::Timestamp;

define_names!(
    /// The launch setting an experiment varies. fold applies `effort` and `cache_ttl` to a single launch; `assignment_summary` and `prompt` are named so their results can be stored once a launch can carry them, and `advisor` so that a stored experiment on the advisor reads and reports, though none can start, since fold gives no worker an advisor.
    #[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
    pub enum Variable {
        Advisor = "advisor",
        Effort = "effort",
        CacheTtl = "cache_ttl",
        AssignmentSummary = "assignment_summary",
        Prompt = "prompt",
    }
);

define_names!(
    #[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord)]
    pub enum Arm {
        Control = "control",
        Treatment = "treatment",
    }
);

define_names!(
    #[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
    pub enum ExperimentState {
        Running = "running",
        Decided = "decided",
    }
);

define_names!(
    #[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
    pub enum Decision {
        Adopt = "adopt",
        Reject = "reject",
    }
);

/// The tasks each arm needs before a report compares the arms, when the human names no other number. Fewer tasks show each arm's own numbers only.
pub const DEFAULT_MIN_TASKS: u32 = 5;

/// A reopen this soon after the completion shows the work was not done, so the outcome is not verified. A later reopen is new work.
pub const REOPEN_WINDOW_MS: i64 = 14 * 24 * 60 * 60 * 1000;

/// The value of `effort` that names no effort of its own, so the arm runs at fold's default, [`Effort::DEFAULT`], as a role without an effort does.
pub const FOLD_DEFAULT: &str = "default";

/// What one arm's value does to a launch.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Setting {
    /// `None` runs at fold's default effort, as a role without one does.
    Effort(Option<Effort>),
    CacheTtl(CacheTtl),
}

impl Variable {
    /// Whether fold can apply the variable to one launch on `runtime`. omp has no Claude Code prompt cache setting.
    pub fn applies(self, runtime: Runtime) -> bool {
        match self {
            Self::Effort => true,
            Self::CacheTtl => runtime == Runtime::Claude,
            Self::Advisor | Self::AssignmentSummary | Self::Prompt => false,
        }
    }

    /// The setting `value` stands for, `None` for a value the variable does not take on `runtime` and on a runtime the variable does not [apply](Self::applies) to.
    pub fn setting(self, value: &str, runtime: Runtime) -> Option<Setting> {
        if !self.applies(runtime) {
            return None;
        }
        match self {
            Self::Effort if value == FOLD_DEFAULT => Some(Setting::Effort(None)),
            Self::Effort => Effort::parse(value)
                .filter(|effort| effort.accepted(runtime))
                .map(|effort| Setting::Effort(Some(effort))),
            Self::CacheTtl => CacheTtl::parse(value).map(Setting::CacheTtl),
            Self::Advisor | Self::AssignmentSummary | Self::Prompt => None,
        }
    }

    fn values(self, runtime: Runtime) -> String {
        match self {
            Self::Effort => format!("{FOLD_DEFAULT}, {}", Effort::choices(runtime)),
            Self::CacheTtl => "1h, 5m".to_owned(),
            Self::Advisor | Self::AssignmentSummary | Self::Prompt => String::new(),
        }
    }
}

fn refused(message: String, hint: &str) -> FoldError {
    FoldError::new(codes::INVALID_REQUEST, message).with_hint(hint)
}

/// Checks a new experiment of `role`, whose workers run on `runtime`, before anything is stored.
pub fn check_start(
    role: Role,
    runtime: Runtime,
    variable: Variable,
    control: &str,
    treatment: &str,
    min_tasks: u32,
) -> Result<(), FoldError> {
    if !matches!(role, Role::TaskWorker | Role::Reviewer) {
        return Err(refused(
            format!("an experiment assigns its arms by task, and {role} works on no single task"),
            "run the experiment on task_worker or reviewer",
        ));
    }
    if variable == Variable::Advisor {
        return Err(refused(
            "fold gives no worker an advisor".to_owned(),
            "vary effort or cache_ttl",
        ));
    }
    if matches!(variable, Variable::AssignmentSummary | Variable::Prompt) {
        return Err(refused(
            format!("fold cannot apply {variable} to a single launch yet"),
            "vary effort or cache_ttl",
        ));
    }
    if !variable.applies(runtime) {
        return Err(refused(
            format!(
                "{role} runs on {}, which has no {variable} setting",
                runtime.label()
            ),
            "vary effort, or run the experiment on a Claude Code role",
        ));
    }
    if control == treatment || same_effort(variable, runtime, [control, treatment]) {
        return Err(refused(
            "the control and the treatment are the same value".to_owned(),
            "give the treatment the value to test and the control the value to compare it with",
        ));
    }
    for (arm, value) in [("control", control), ("treatment", treatment)] {
        if variable.setting(value, runtime).is_none() {
            return Err(refused(
                format!("the {arm} is not a {variable} value of {}", runtime.label()),
                &format!("use one of {}", variable.values(runtime)),
            ));
        }
    }
    if min_tasks == 0 {
        return Err(refused(
            "an arm needs at least one task before a comparison".to_owned(),
            "give a minimum of 1 or more tasks per arm",
        ));
    }
    Ok(())
}

/// Whether the two values of an effort experiment run at the same effort on `runtime`: `default` is fold's default, so `default` against `medium` changes nothing between the arms.
pub fn same_effort(variable: Variable, runtime: Runtime, values: [&str; 2]) -> bool {
    let effort = |value| match variable.setting(value, runtime) {
        Some(Setting::Effort(effort)) => Some(effort.unwrap_or(Effort::DEFAULT)),
        _ => None,
    };
    variable == Variable::Effort
        && effort(values[0]).is_some()
        && effort(values[0]) == effort(values[1])
}

/// The efforts among an experiment's two values that the launch's omp model must list: omp lowers a level its model does not list without an error, so that arm would run like the other. `default` is fold's default, which an omp model must list too, as a model without it runs at omp's own default. Empty off omp and for another variable.
pub fn listed_efforts(variable: Variable, runtime: Runtime, values: [&str; 2]) -> Vec<Effort> {
    if variable != Variable::Effort || runtime != Runtime::Omp {
        return Vec::new();
    }
    values
        .into_iter()
        .filter_map(|value| match variable.setting(value, runtime) {
            Some(Setting::Effort(effort)) => Some(effort.unwrap_or(Effort::DEFAULT)),
            _ => None,
        })
        .collect()
}

/// Refuses an experiment of an omp role whose `model` does not list each effort of [`listed_efforts`]. `levels` is what omp lists for the model, `None` when omp lists no such model.
pub fn check_listed(
    variable: Variable,
    runtime: Runtime,
    values: [&str; 2],
    model: &str,
    levels: Option<&[String]>,
) -> Result<(), FoldError> {
    let Some(effort) = listed_efforts(variable, runtime, values)
        .into_iter()
        .find(|effort| !levels.is_some_and(|levels| effort.listed(levels)))
    else {
        return Ok(());
    };
    let Some(levels) = levels else {
        return Err(FoldError::new(
            codes::OMP_MODEL_NOT_LISTED,
            format!("omp lists no model {model} for the role's login"),
        )
        .with_hint("choose a model that omp lists for the role in Settings → Agents, or sign omp in to its provider, then start the experiment"));
    };
    let runs = if levels.is_empty() {
        "no thinking level".to_owned()
    } else {
        levels.join(", ")
    };
    Err(FoldError::new(
        codes::OMP_EFFORT_NOT_LISTED,
        format!("omp runs {model} at {runs}, so it cannot run the arm at effort {effort}"),
    )
    .with_hint("use efforts that `omp models --json` lists for the role's model, or default, as the control and the treatment"))
}

/// The arm of the next task of a stratum that already has `control` and `treatment` tasks: the arm with fewer, the control on a tie, so the arms alternate in the order their tasks first launch.
pub fn next_arm(control: u64, treatment: u64) -> Arm {
    if control <= treatment {
        Arm::Control
    } else {
        Arm::Treatment
    }
}

/// The exact change to `[roles.<role>]` that makes the treatment the role's own setting, against the role's section as the config file has it now. Adoption prints it for the owner to apply; fold never writes the config itself.
pub fn adoption_diff(
    role: Role,
    variable: Variable,
    treatment: &str,
    section: Option<&RoleConfig>,
) -> String {
    let mut removed = Vec::new();
    let mut added = Vec::new();
    let current = section.cloned().unwrap_or_default();
    let runtime = current.runtime.unwrap_or_default();
    let header = format!("[roles.{role}]");
    if variable == Variable::Advisor {
        return format!(
            "{header} takes no advisor setting, because fold gives no worker an advisor; nothing to change\n"
        );
    }
    let Some(setting) = variable.setting(treatment, runtime) else {
        return format!(
            "{header} runs on {} now, which takes no {variable} {treatment}; nothing to change until the role's runtime takes it\n",
            runtime.label()
        );
    };
    match setting {
        Setting::Effort(effort) => {
            if current.effort != effort {
                if let Some(old) = current.effort {
                    removed.push(format!("effort = \"{old}\""));
                }
                if let Some(new) = effort {
                    added.push(format!("effort = \"{new}\""));
                }
            }
        }
        Setting::CacheTtl(ttl) => {
            if current.cache_ttl != Some(ttl) {
                if let Some(old) = current.cache_ttl {
                    removed.push(format!("cache_ttl = \"{}\"", old.as_str()));
                }
                added.push(format!("cache_ttl = \"{}\"", ttl.as_str()));
            }
        }
    }
    if removed.is_empty() && added.is_empty() {
        return format!(
            "{header} already launches with {variable} {treatment}; nothing to change\n"
        );
    }
    // A file without the section gets it, so the header is part of the change.
    let mut diff = if section.is_some() {
        format!(" {header}\n")
    } else {
        format!("+{header}\n")
    };
    for line in removed {
        let _ = writeln!(diff, "-{line}");
    }
    for line in added {
        let _ = writeln!(diff, "+{line}");
    }
    diff
}

/// One task of an experiment and what its arm's launches did, read from stored rows. Cost and token sums hold only the turns that reported them; the counts of turns that did not keep the unknown part unknown.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ArmTask {
    pub arm: Arm,
    pub assigned_at: Timestamp,
    /// The task's first completion by an integration since the arm was assigned.
    pub completed_at: Option<Timestamp>,
    /// When a reopen reversed that completion.
    pub reopened_at: Option<Timestamp>,
    /// Whether the integration's checks on the merged tree passed; `None` when no such run exists.
    pub checks_passed: Option<bool>,
    pub turns: u64,
    pub failed_turns: u64,
    pub interrupted_turns: u64,
    pub cost_micro_usd: u64,
    pub cost_unknown_turns: u64,
    pub input_tokens: u64,
    pub output_tokens: u64,
    pub cache_read_tokens: u64,
    pub cache_write_tokens: u64,
    pub tokens_unknown_turns: u64,
    /// The input, cache read and cache write tokens of the arm's first turn of the task, `None` when it did not report them.
    pub first_request_tokens: Option<u64>,
    /// The task's proposal versions from the arm's start: for a task worker those made since the assignment, for a reviewer also the version it found under review.
    pub versions: u64,
    pub failed_check_runs: u64,
    pub request_changes: u64,
    /// Turns that the arm's launches ran on another task or on no task, such as a reviewer's later proposal of another task. They ran with this arm's value but belong to no task of it, so they stay out of every number above.
    pub outside_turns: u64,
    /// The cost of those turns that reported one.
    pub outside_cost_micro_usd: u64,
    pub outside_cost_unknown_turns: u64,
}

impl ArmTask {
    /// Completed by an integration whose merged-tree checks passed, and not reopened within [`REOPEN_WINDOW_MS`].
    pub fn verified(&self) -> bool {
        self.completed_at.is_some_and(|done| {
            self.checks_passed == Some(true)
                && self.reopened_at.is_none_or(|reopened| {
                    reopened.as_millis() - done.as_millis() > REOPEN_WINDOW_MS
                })
        })
    }
}

/// The smallest, middle and largest value over tasks; the median of an even count is the lower middle value.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Spread {
    pub min: u64,
    pub median: u64,
    pub max: u64,
}

impl Spread {
    pub fn of(mut values: Vec<u64>) -> Option<Self> {
        values.sort_unstable();
        Some(Self {
            min: *values.first()?,
            median: values[(values.len() - 1) / 2],
            max: *values.last()?,
        })
    }
}

/// One arm's numbers. Failed and interrupted turns count in the cost, so a cheaper arm that needs more attempts shows it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ArmReport {
    pub arm: Arm,
    pub tasks: u64,
    pub verified: u64,
    pub turns: u64,
    pub failed_turns: u64,
    pub interrupted_turns: u64,
    /// The cost of the turns that reported one.
    pub cost_micro_usd: u64,
    /// Turns whose cost is unknown; while any is, no cost per verified outcome is given.
    pub cost_unknown_turns: u64,
    pub cost_per_verified_micro_usd: Option<u64>,
    /// Over the tasks whose every turn reported its cost.
    pub cost_per_task: Option<Spread>,
    pub input_tokens: u64,
    pub output_tokens: u64,
    pub cache_read_tokens: u64,
    pub cache_write_tokens: u64,
    pub tokens_unknown_turns: u64,
    pub first_request_tokens: Option<Spread>,
    /// Proposal versions after each task's first.
    pub extra_versions: u64,
    pub failed_check_runs: u64,
    pub request_changes: u64,
    pub time_to_integration_ms: Option<Spread>,
    /// Turns of the arm's launches outside its tasks, in no number above; see [`ArmTask::outside_turns`].
    pub outside_turns: u64,
    pub outside_cost_micro_usd: u64,
    pub outside_cost_unknown_turns: u64,
}

/// The treatment against the control, in thousandths: 1000 is equal.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Comparison {
    pub control_verified_permille: u64,
    pub treatment_verified_permille: u64,
    /// `None` while either arm has a turn of unknown cost or no verified outcome.
    pub cost_per_verified_permille: Option<u64>,
    /// The treatment's median cost per task against the control's, `None` without a complete cost in both.
    pub median_cost_per_task_permille: Option<u64>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ExperimentReport {
    pub min_tasks: u64,
    pub control: ArmReport,
    pub treatment: ArmReport,
    /// Only when both arms have [`Self::min_tasks`] tasks.
    pub comparison: Option<Comparison>,
}

fn arm_report(arm: Arm, rows: &[&ArmTask]) -> ArmReport {
    let sum = |field: fn(&ArmTask) -> u64| rows.iter().map(|row| field(row)).sum::<u64>();
    let verified = rows.iter().filter(|row| row.verified()).count() as u64;
    let cost_micro_usd = sum(|row| row.cost_micro_usd);
    let cost_unknown_turns = sum(|row| row.cost_unknown_turns);
    ArmReport {
        arm,
        tasks: rows.len() as u64,
        verified,
        turns: sum(|row| row.turns),
        failed_turns: sum(|row| row.failed_turns),
        interrupted_turns: sum(|row| row.interrupted_turns),
        cost_micro_usd,
        cost_unknown_turns,
        cost_per_verified_micro_usd: (cost_unknown_turns == 0 && verified > 0)
            .then(|| cost_micro_usd / verified),
        cost_per_task: Spread::of(
            rows.iter()
                .filter(|row| row.cost_unknown_turns == 0)
                .map(|row| row.cost_micro_usd)
                .collect(),
        ),
        input_tokens: sum(|row| row.input_tokens),
        output_tokens: sum(|row| row.output_tokens),
        cache_read_tokens: sum(|row| row.cache_read_tokens),
        cache_write_tokens: sum(|row| row.cache_write_tokens),
        tokens_unknown_turns: sum(|row| row.tokens_unknown_turns),
        first_request_tokens: Spread::of(
            rows.iter()
                .filter_map(|row| row.first_request_tokens)
                .collect(),
        ),
        extra_versions: sum(|row| row.versions.saturating_sub(1)),
        failed_check_runs: sum(|row| row.failed_check_runs),
        request_changes: sum(|row| row.request_changes),
        time_to_integration_ms: Spread::of(
            rows.iter()
                .filter_map(|row| {
                    let done = row.completed_at?.as_millis() - row.assigned_at.as_millis();
                    u64::try_from(done).ok()
                })
                .collect(),
        ),
        outside_turns: sum(|row| row.outside_turns),
        outside_cost_micro_usd: sum(|row| row.outside_cost_micro_usd),
        outside_cost_unknown_turns: sum(|row| row.outside_cost_unknown_turns),
    }
}

fn permille(part: u64, whole: u64) -> Option<u64> {
    (whole > 0).then(|| part.saturating_mul(1000) / whole)
}

/// Each arm's numbers from its tasks, and a comparison once both arms have `min_tasks` tasks.
pub fn experiment_report(rows: &[ArmTask], min_tasks: u64) -> ExperimentReport {
    let of = |arm: Arm| -> Vec<&ArmTask> { rows.iter().filter(|row| row.arm == arm).collect() };
    let control = arm_report(Arm::Control, &of(Arm::Control));
    let treatment = arm_report(Arm::Treatment, &of(Arm::Treatment));
    let comparison =
        (control.tasks >= min_tasks && treatment.tasks >= min_tasks).then(|| Comparison {
            control_verified_permille: permille(control.verified, control.tasks).unwrap_or(0),
            treatment_verified_permille: permille(treatment.verified, treatment.tasks).unwrap_or(0),
            cost_per_verified_permille: treatment
                .cost_per_verified_micro_usd
                .zip(control.cost_per_verified_micro_usd)
                .and_then(|(treated, base)| permille(treated, base)),
            median_cost_per_task_permille: (control.cost_unknown_turns == 0
                && treatment.cost_unknown_turns == 0)
                .then(|| {
                    treatment
                        .cost_per_task
                        .zip(control.cost_per_task)
                        .and_then(|(treated, base)| permille(treated.median, base.median))
                })
                .flatten(),
        });
    ExperimentReport {
        min_tasks,
        control,
        treatment,
        comparison,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn at(millis: i64) -> Timestamp {
        Timestamp::from_millis(millis).unwrap()
    }

    fn task(arm: Arm, cost: u64) -> ArmTask {
        ArmTask {
            arm,
            assigned_at: at(1_000),
            completed_at: Some(at(61_000)),
            reopened_at: None,
            checks_passed: Some(true),
            turns: 2,
            failed_turns: 0,
            interrupted_turns: 0,
            cost_micro_usd: cost,
            cost_unknown_turns: 0,
            input_tokens: 10,
            output_tokens: 5,
            cache_read_tokens: 100,
            cache_write_tokens: 20,
            tokens_unknown_turns: 0,
            first_request_tokens: Some(130),
            versions: 1,
            failed_check_runs: 0,
            request_changes: 0,
            outside_turns: 0,
            outside_cost_micro_usd: 0,
            outside_cost_unknown_turns: 0,
        }
    }

    #[test]
    fn a_failed_attempt_counts_in_the_cost_per_verified_outcome() {
        let mut failed = task(Arm::Treatment, 300);
        failed.completed_at = None;
        failed.failed_turns = 2;
        let report = experiment_report(&[task(Arm::Treatment, 100), failed], 1);
        assert_eq!(report.treatment.tasks, 2);
        assert_eq!(report.treatment.verified, 1);
        assert_eq!(report.treatment.cost_micro_usd, 400);
        assert_eq!(report.treatment.cost_per_verified_micro_usd, Some(400));
        assert_eq!(report.treatment.failed_turns, 2);
        assert_eq!(
            report.treatment.cost_per_task,
            Some(Spread {
                min: 100,
                median: 100,
                max: 300
            })
        );
    }

    #[test]
    fn an_unknown_cost_stays_unknown_and_gives_no_ratio() {
        let mut unknown = task(Arm::Control, 50);
        unknown.cost_unknown_turns = 1;
        let rows = [unknown, task(Arm::Treatment, 80)];
        let report = experiment_report(&rows, 1);
        assert_eq!(report.control.cost_micro_usd, 50);
        assert_eq!(report.control.cost_unknown_turns, 1);
        assert_eq!(report.control.cost_per_verified_micro_usd, None);
        assert_eq!(report.control.cost_per_task, None);
        let comparison = report.comparison.unwrap();
        assert_eq!(comparison.cost_per_verified_permille, None);
        assert_eq!(comparison.median_cost_per_task_permille, None);
        assert_eq!(comparison.treatment_verified_permille, 1000);
    }

    #[test]
    fn the_arms_are_compared_only_when_both_reach_the_minimum() {
        let mut rows = vec![task(Arm::Control, 200), task(Arm::Control, 200)];
        rows.push(task(Arm::Treatment, 100));
        assert_eq!(experiment_report(&rows, 2).comparison, None);
        rows.push(task(Arm::Treatment, 100));
        let comparison = experiment_report(&rows, 2).comparison.unwrap();
        assert_eq!(comparison.cost_per_verified_permille, Some(500));
        assert_eq!(comparison.median_cost_per_task_permille, Some(500));
    }

    #[test]
    fn an_early_reopen_or_checks_that_did_not_pass_leave_the_outcome_unverified() {
        let mut reopened = task(Arm::Control, 1);
        reopened.reopened_at = Some(at(61_000 + REOPEN_WINDOW_MS));
        assert!(!reopened.verified());
        reopened.reopened_at = Some(at(61_001 + REOPEN_WINDOW_MS));
        assert!(reopened.verified());
        let mut unchecked = task(Arm::Control, 1);
        unchecked.checks_passed = None;
        assert!(!unchecked.verified());
        unchecked.checks_passed = Some(false);
        assert!(!unchecked.verified());
        let mut retried = task(Arm::Control, 1);
        retried.versions = 3;
        let report = experiment_report(&[retried], 1);
        assert_eq!(report.control.extra_versions, 2);
        assert_eq!(
            report
                .control
                .time_to_integration_ms
                .map(|spread| spread.median),
            Some(60_000)
        );
    }

    #[test]
    fn arms_alternate_with_the_control_first_on_a_tie() {
        assert_eq!(next_arm(0, 0), Arm::Control);
        assert_eq!(next_arm(1, 0), Arm::Treatment);
        assert_eq!(next_arm(1, 1), Arm::Control);
        assert_eq!(next_arm(3, 5), Arm::Control);
    }

    #[test]
    fn a_start_names_what_fold_cannot_apply() {
        let start = |role, runtime, variable, control: &str, treatment: &str| {
            check_start(role, runtime, variable, control, treatment, 3)
        };
        assert!(
            start(
                Role::TaskWorker,
                Runtime::Claude,
                Variable::Effort,
                "high",
                "medium"
            )
            .is_ok()
        );
        assert!(
            start(
                Role::Reviewer,
                Runtime::Omp,
                Variable::Effort,
                "default",
                "minimal"
            )
            .is_ok()
        );
        for runtime in [Runtime::Claude, Runtime::Omp] {
            for values in [["default", "medium"], ["medium", "default"]] {
                let same = start(
                    Role::TaskWorker,
                    runtime,
                    Variable::Effort,
                    values[0],
                    values[1],
                )
                .unwrap_err();
                assert!(same.message().contains("the same value"), "{values:?}");
                assert!(same_effort(Variable::Effort, runtime, values));
            }
        }
        assert!(!same_effort(
            Variable::Effort,
            Runtime::Claude,
            ["default", "high"]
        ));
        assert!(!same_effort(
            Variable::CacheTtl,
            Runtime::Claude,
            ["1h", "5m"]
        ));
        for (role, runtime, variable, control, treatment, words) in [
            (
                Role::AreaLead,
                Runtime::Claude,
                Variable::Effort,
                "high",
                "low",
                "works on no single task",
            ),
            (
                Role::TaskWorker,
                Runtime::Claude,
                Variable::Prompt,
                "a",
                "b",
                "cannot apply prompt",
            ),
            (
                Role::Reviewer,
                Runtime::Omp,
                Variable::CacheTtl,
                "1h",
                "5m",
                "has no cache_ttl",
            ),
            (
                Role::TaskWorker,
                Runtime::Claude,
                Variable::Effort,
                "high",
                "high",
                "the same value",
            ),
            (
                Role::TaskWorker,
                Runtime::Claude,
                Variable::Effort,
                "high",
                "minimal",
                "treatment is not",
            ),
            (
                Role::TaskWorker,
                Runtime::Claude,
                Variable::Advisor,
                "on",
                "off",
                "gives no worker an advisor",
            ),
        ] {
            let error = start(role, runtime, variable, control, treatment).unwrap_err();
            assert_eq!(error.code(), codes::INVALID_REQUEST);
            assert!(error.message().contains(words), "{}", error.message());
        }
        assert!(
            check_start(
                Role::TaskWorker,
                Runtime::Claude,
                Variable::Effort,
                "high",
                "low",
                0
            )
            .is_err()
        );
    }

    #[test]
    fn adoption_prints_the_exact_role_section_change() {
        let section = RoleConfig {
            effort: Some(Effort::High),
            ..RoleConfig::default()
        };
        assert_eq!(
            adoption_diff(Role::TaskWorker, Variable::Effort, "medium", Some(&section)),
            " [roles.task_worker]\n-effort = \"high\"\n+effort = \"medium\"\n"
        );
        assert_eq!(
            adoption_diff(
                Role::TaskWorker,
                Variable::Effort,
                "default",
                Some(&section)
            ),
            " [roles.task_worker]\n-effort = \"high\"\n"
        );
        assert_eq!(
            adoption_diff(Role::TaskWorker, Variable::Advisor, "off", Some(&section)),
            "[roles.task_worker] takes no advisor setting, because fold gives no worker an advisor; nothing to change\n"
        );
        // A file without the role's section gets the header too.
        assert_eq!(
            adoption_diff(Role::Reviewer, Variable::CacheTtl, "1h", None),
            "+[roles.reviewer]\n+cache_ttl = \"1h\"\n"
        );
    }

    #[test]
    fn adoption_never_claims_a_treatment_the_role_runtime_does_not_take() {
        let omp = RoleConfig {
            runtime: Some(Runtime::Omp),
            model: Some("anthropic/claude-haiku-4-5".to_owned()),
            ..RoleConfig::default()
        };
        let claude = RoleConfig::default();
        assert_eq!(
            adoption_diff(Role::Reviewer, Variable::Effort, "minimal", Some(&claude)),
            "[roles.reviewer] runs on Claude Code now, which takes no effort minimal; nothing to change until the role's runtime takes it\n"
        );
        assert!(
            adoption_diff(Role::Reviewer, Variable::CacheTtl, "1h", Some(&omp))
                .contains("runs on omp now, which takes no cache_ttl 1h")
        );
        assert_eq!(
            adoption_diff(Role::Reviewer, Variable::Effort, "minimal", Some(&omp)),
            " [roles.reviewer]\n+effort = \"minimal\"\n"
        );
    }

    #[test]
    fn an_omp_effort_arm_needs_a_level_the_model_lists() {
        let levels = ["low".to_owned(), "medium".to_owned(), "high".to_owned()];
        assert_eq!(
            listed_efforts(Variable::Effort, Runtime::Omp, ["default", "max"]),
            [Effort::DEFAULT, Effort::Max]
        );
        assert!(listed_efforts(Variable::Effort, Runtime::Claude, ["high", "max"]).is_empty());
        assert!(listed_efforts(Variable::CacheTtl, Runtime::Omp, ["1h", "5m"]).is_empty());
        let model = "anthropic/claude-haiku-4-5";
        let check =
            |values, levels| check_listed(Variable::Effort, Runtime::Omp, values, model, levels);
        assert!(check(["low", "high"], Some(&levels[..])).is_ok());
        assert!(check(["default", "high"], Some(&levels[..])).is_ok());
        let no_medium = ["low".to_owned(), "high".to_owned()];
        assert!(
            check(["default", "high"], Some(&no_medium[..])).is_err(),
            "a model without fold's default runs the default arm at omp's own"
        );
        let over = check(["default", "max"], Some(&levels[..])).unwrap_err();
        assert_eq!(over.code(), codes::OMP_EFFORT_NOT_LISTED);
        assert!(
            over.message()
                .contains("omp runs anthropic/claude-haiku-4-5 at low, medium, high, so it cannot run the arm at effort max"),
            "{}",
            over.message()
        );
        let unlisted = check(["low", "high"], None).unwrap_err();
        // No effort makes a model omp does not list run, so the step names the model.
        assert_eq!(unlisted.code(), codes::OMP_MODEL_NOT_LISTED);
        assert!(unlisted.hint().unwrap().contains("choose a model"));
        let none = check(["minimal", "low"], Some(&[])).unwrap_err();
        assert!(
            none.message().contains("at no thinking level"),
            "{}",
            none.message()
        );
        // Claude Code takes every effort of its list on every model.
        assert!(
            check_listed(
                Variable::Effort,
                Runtime::Claude,
                ["low", "max"],
                "opus",
                None
            )
            .is_ok()
        );
    }

    #[test]
    fn turns_outside_the_arm_tasks_are_counted_apart() {
        let mut row = task(Arm::Treatment, 100);
        row.outside_turns = 3;
        row.outside_cost_micro_usd = 900;
        row.outside_cost_unknown_turns = 1;
        let report = experiment_report(&[row, task(Arm::Treatment, 100)], 1);
        assert_eq!(report.treatment.cost_micro_usd, 200);
        assert_eq!(report.treatment.cost_per_verified_micro_usd, Some(100));
        assert_eq!(
            (
                report.treatment.outside_turns,
                report.treatment.outside_cost_micro_usd,
                report.treatment.outside_cost_unknown_turns
            ),
            (3, 900, 1)
        );
    }
}
