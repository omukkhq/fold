use std::io::Write;

use clap::{Args, Subcommand, ValueEnum};
use fold_core::ExperimentId;
use serde::Deserialize;
use serde_json::json;

use super::cost::{dollars, tokens_text};
use super::goals::Options;
use super::remote::RemoteError;
use crate::output::escape_control;

#[derive(Args, Debug)]
pub struct ExperimentArgs {
    #[command(subcommand)]
    command: ExperimentCommand,
    #[command(flatten)]
    options: Options,
}

#[derive(ValueEnum, Clone, Copy, Debug)]
enum RoleArg {
    TaskWorker,
    Reviewer,
}

#[derive(ValueEnum, Clone, Copy, Debug)]
enum VariableArg {
    Advisor,
    Effort,
    CacheTtl,
}

#[derive(ValueEnum, Clone, Copy, Debug)]
enum DecisionArg {
    Adopt,
    Reject,
}

#[derive(Subcommand, Debug)]
enum ExperimentCommand {
    /// Start an experiment: the role's workers take the control or the treatment by task at their first launch; the config does not change
    Start {
        /// The role whose workers launch with the two values
        #[arg(long, value_enum)]
        role: RoleArg,
        /// The launch setting that differs between the arms
        #[arg(long, value_enum)]
        variable: VariableArg,
        /// The value to compare with: an effort level or `default`, `on` or `off` for the advisor, `1h` or `5m` for cache_ttl
        #[arg(long)]
        control: String,
        /// The value under test, of the same kind as --control
        #[arg(long)]
        treatment: String,
        /// The tasks each arm needs before the arms are compared (5 when left out)
        #[arg(long, value_name = "N")]
        min_tasks: Option<u32>,
    },
    /// Show each arm's numbers of one experiment, or list every experiment
    Show {
        /// The experiment, such as X-3; every experiment without it
        experiment: Option<ExperimentId>,
    },
    /// Record the decision with its reason; adopt prints the exact [roles.<role>] change for you to apply, fold never writes .fold/config.toml
    Decide {
        /// The experiment, such as X-3
        experiment: ExperimentId,
        #[arg(value_enum)]
        decision: DecisionArg,
        /// What the report showed, kept with the decision
        #[arg(long)]
        reason: String,
    },
}

#[derive(Deserialize)]
struct Spread {
    min: u64,
    median: u64,
    max: u64,
}

#[derive(Deserialize)]
struct ArmView {
    tasks: u64,
    verified: u64,
    turns: u64,
    failed_turns: u64,
    interrupted_turns: u64,
    cost_micro_usd: u64,
    cost_unknown_turns: u64,
    cost_per_verified_micro_usd: Option<u64>,
    cost_per_task: Option<Spread>,
    input_tokens: u64,
    output_tokens: u64,
    cache_read_tokens: u64,
    cache_write_tokens: u64,
    tokens_unknown_turns: u64,
    extra_versions: u64,
    failed_check_runs: u64,
    request_changes: u64,
    outside_turns: u64,
    outside_cost_micro_usd: u64,
    outside_cost_unknown_turns: u64,
}

#[derive(Deserialize)]
struct ComparisonView {
    control_verified_permille: u64,
    treatment_verified_permille: u64,
    cost_per_verified_permille: Option<u64>,
    median_cost_per_task_permille: Option<u64>,
}

#[derive(Deserialize)]
struct Entry {
    id: String,
    role: String,
    variable: String,
    control: String,
    treatment: String,
    min_tasks: u32,
    state: String,
    decision: Option<String>,
    decided_by: Option<String>,
    reason: Option<String>,
    control_arm: ArmView,
    treatment_arm: ArmView,
    comparison: Option<ComparisonView>,
}

#[derive(Deserialize)]
struct List {
    experiments: Vec<Entry>,
}

#[derive(Deserialize)]
struct Decided {
    experiment: Entry,
    config_diff: Option<String>,
}

fn percent(permille: u64) -> String {
    format!("{}.{}%", permille / 10, permille % 10)
}

fn arm_lines(name: &str, value: &str, arm: &ArmView) -> Vec<String> {
    let cost = known_cost(arm.cost_micro_usd, arm.cost_unknown_turns);
    let per_verified = arm
        .cost_per_verified_micro_usd
        .map_or_else(|| "unknown".to_owned(), dollars);
    let per_task = arm.cost_per_task.as_ref().map_or_else(
        || "unknown".to_owned(),
        |spread| {
            format!(
                "{} / {} / {}",
                dollars(spread.min),
                dollars(spread.median),
                dollars(spread.max)
            )
        },
    );
    let mut tokens = format!(
        "{} in, {} out, {} cache read, {} cache write",
        tokens_text(arm.input_tokens),
        tokens_text(arm.output_tokens),
        tokens_text(arm.cache_read_tokens),
        tokens_text(arm.cache_write_tokens)
    );
    if arm.tokens_unknown_turns > 0 {
        tokens.push_str(&format!(
            ", and {} turns of unknown tokens",
            arm.tokens_unknown_turns
        ));
    }
    let mut lines = vec![
        format!(
            "  {name} ({}): {} tasks, {} verified · {} turns, {} failed, {} interrupted",
            escape_control(value),
            arm.tasks,
            arm.verified,
            arm.turns,
            arm.failed_turns,
            arm.interrupted_turns
        ),
        format!(
            "    cost {cost} · per verified task {per_verified} · per task min / median / max {per_task}"
        ),
        format!("    tokens {tokens}"),
        format!(
            "    {} extra proposal versions, {} failed check runs, {} change requests",
            arm.extra_versions, arm.failed_check_runs, arm.request_changes
        ),
    ];
    if arm.outside_turns > 0 {
        lines.push(format!(
            "    not counted above: {} turns on other tasks or on no task, cost {}",
            arm.outside_turns,
            known_cost(arm.outside_cost_micro_usd, arm.outside_cost_unknown_turns)
        ));
    }
    lines
}

/// A cost sum that names the turns it lacks.
fn known_cost(micro_usd: u64, unknown_turns: u64) -> String {
    let mut cost = dollars(micro_usd);
    if unknown_turns > 0 {
        cost.push_str(&format!(" and {unknown_turns} turns of unknown cost"));
    }
    cost
}

fn entry_lines(entry: &Entry) -> Vec<String> {
    let mut lines = vec![format!(
        "{} · {} · {}: control {}, treatment {} · {} · compared from {} tasks per arm",
        entry.id,
        entry.role,
        entry.variable,
        escape_control(&entry.control),
        escape_control(&entry.treatment),
        entry.state,
        entry.min_tasks
    )];
    lines.extend(arm_lines("control", &entry.control, &entry.control_arm));
    lines.extend(arm_lines(
        "treatment",
        &entry.treatment,
        &entry.treatment_arm,
    ));
    lines.push(match &entry.comparison {
        None => format!(
            "  no comparison until both arms have {} tasks",
            entry.min_tasks
        ),
        Some(comparison) => {
            let ratio = |value: Option<u64>| value.map_or_else(|| "unknown".to_owned(), percent);
            format!(
                "  treatment against control: verified {} against {} · cost per verified task {} · median cost per task {}",
                percent(comparison.treatment_verified_permille),
                percent(comparison.control_verified_permille),
                ratio(comparison.cost_per_verified_permille),
                ratio(comparison.median_cost_per_task_permille)
            )
        }
    });
    if let (Some(decision), Some(by)) = (&entry.decision, &entry.decided_by) {
        lines.push(format!(
            "  decided: {decision} by {} · {}",
            escape_control(by),
            escape_control(entry.reason.as_deref().unwrap_or_default())
        ));
    }
    lines
}

fn decided_lines(decided: Decided) -> Result<Vec<String>, RemoteError> {
    let mut lines = entry_lines(&decided.experiment);
    if let Some(diff) = decided.config_diff {
        lines.push(
            "Apply this change to .fold/config.toml yourself; fold does not write it:".to_owned(),
        );
        lines.extend(diff.lines().map(escape_control));
    }
    Ok(lines)
}

impl ExperimentArgs {
    pub(crate) fn project(&self) -> Option<&std::path::Path> {
        self.options.project.as_deref()
    }

    pub(crate) fn run(&self, out: &mut impl Write) -> Result<(), RemoteError> {
        match &self.command {
            ExperimentCommand::Start {
                role,
                variable,
                control,
                treatment,
                min_tasks,
            } => {
                let role = match role {
                    RoleArg::TaskWorker => "task_worker",
                    RoleArg::Reviewer => "reviewer",
                };
                let variable = match variable {
                    VariableArg::Advisor => "advisor",
                    VariableArg::Effort => "effort",
                    VariableArg::CacheTtl => "cache_ttl",
                };
                let body = json!({
                    "role": role, "variable": variable, "control": control,
                    "treatment": treatment, "min_tasks": min_tasks,
                });
                self.options
                    .request("experiments", Some(&body), out, |entry: Entry| {
                        Ok(entry_lines(&entry))
                    })
            }
            ExperimentCommand::Show { experiment: None } => {
                self.options
                    .request("experiments", None, out, |list: List| {
                        if list.experiments.is_empty() {
                            return Ok(vec!["no experiments in this project".to_owned()]);
                        }
                        Ok(list.experiments.iter().flat_map(entry_lines).collect())
                    })
            }
            ExperimentCommand::Show {
                experiment: Some(experiment),
            } => self.options.request(
                &format!("experiments/{experiment}"),
                None,
                out,
                |entry: Entry| Ok(entry_lines(&entry)),
            ),
            ExperimentCommand::Decide {
                experiment,
                decision,
                reason,
            } => {
                let decision = match decision {
                    DecisionArg::Adopt => "adopt",
                    DecisionArg::Reject => "reject",
                };
                self.options.request(
                    &format!("experiments/{experiment}/decision"),
                    Some(&json!({"decision": decision, "reason": reason})),
                    out,
                    decided_lines,
                )
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn arm(tasks: u64, cost: u64, unknown: u64) -> serde_json::Value {
        json!({
            "tasks": tasks, "verified": tasks, "turns": 4, "failed_turns": 1, "interrupted_turns": 0,
            "cost_micro_usd": cost, "cost_unknown_turns": unknown,
            "cost_per_verified_micro_usd": if unknown == 0 { Some(cost / tasks) } else { None },
            "cost_per_task": null, "input_tokens": 1200, "output_tokens": 30,
            "cache_read_tokens": 0, "cache_write_tokens": 0, "tokens_unknown_turns": 0,
            "first_request_tokens": null, "extra_versions": 1, "failed_check_runs": 0,
            "request_changes": 2, "time_to_integration_ms": null,
            "outside_turns": 0, "outside_cost_micro_usd": 0, "outside_cost_unknown_turns": 0,
        })
    }

    #[test]
    fn adoption_prints_the_diff_for_the_human_to_apply_and_unknown_cost_stays_unknown() {
        let mut outside = arm(2, 2_000_000, 0);
        outside["outside_turns"] = json!(3);
        outside["outside_cost_micro_usd"] = json!(500_000);
        outside["outside_cost_unknown_turns"] = json!(1);
        let decided: Decided = serde_json::from_value(json!({
            "experiment": {
                "id": "X-3", "role": "task_worker", "variable": "effort", "control": "high",
                "treatment": "medium", "min_tasks": 2, "state": "decided", "decision": "adopt",
                "decided_by": "ana", "reason": "cheaper", "started_by": "ana", "started_at": 1,
                "ended_at": 2, "control_arm": arm(2, 4_000_000, 1), "treatment_arm": outside,
                "comparison": {
                    "control_verified_permille": 1000, "treatment_verified_permille": 500,
                    "cost_per_verified_permille": null, "median_cost_per_task_permille": null,
                },
            },
            "config_diff": " [roles.task_worker]\n-effort = \"high\"\n+effort = \"medium\"\n",
        }))
        .unwrap();
        let lines = decided_lines(decided).unwrap();
        assert!(
            lines[0].starts_with(
                "X-3 · task_worker · effort: control high, treatment medium · decided"
            )
        );
        assert!(lines.iter().any(|line| {
            line.contains("cost $4.00 and 1 turns of unknown cost · per verified task unknown")
        }));
        assert!(lines.iter().any(|line| {
            line.contains("verified 50.0% against 100.0% · cost per verified task unknown")
        }));
        assert!(
            lines
                .iter()
                .any(|line| line == "  decided: adopt by ana · cheaper")
        );
        // Only the arm whose launches worked outside its tasks says so, with what that cost.
        let outside: Vec<_> = lines
            .iter()
            .filter(|line| line.contains("not counted above"))
            .collect();
        assert_eq!(
            outside,
            [
                "    not counted above: 3 turns on other tasks or on no task, cost $0.50 and 1 turns of unknown cost"
            ]
        );
        let tail: Vec<_> = lines.iter().rev().take(4).rev().cloned().collect();
        assert_eq!(
            tail,
            [
                "Apply this change to .fold/config.toml yourself; fold does not write it:",
                " [roles.task_worker]",
                "-effort = \"high\"",
                "+effort = \"medium\"",
            ]
        );
    }
}
