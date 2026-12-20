import type { Experiment, ExperimentArm } from "@/api/experiments";
import { costText } from "@/features/workers/team";
import { tokensText } from "./cost";

/** One arm as the Cost tab shows it. Unknown cost stays unknown: a sum names the turns it lacks, and no ratio is shown while any is missing. */
export interface ArmLine {
  name: string;
  value: string;
  outcome: string;
  cost: string;
  tokens: string;
  retries: string;
  /** The turns the arm's launches ran on another task or on no task, which no number above holds; null when there were none. */
  outside: string | null;
}

/** A thousandth as a percent with one decimal: 853 is 85.3%. */
export function permilleText(permille: number): string {
  return `${(permille / 10).toFixed(1)}%`;
}

function unknownTurns(count: number, what: string): string {
  return count === 0
    ? ""
    : ` and ${String(count)} ${count === 1 ? "turn" : "turns"} of unknown ${what}`;
}

export function armLine(
  name: string,
  value: string,
  arm: ExperimentArm,
): ArmLine {
  const perVerified =
    arm.cost_per_verified_micro_usd === null
      ? "unknown"
      : costText(arm.cost_per_verified_micro_usd);
  const perTask =
    arm.cost_per_task === null
      ? "unknown"
      : `${costText(arm.cost_per_task.min)} / ${costText(arm.cost_per_task.median)} / ${costText(arm.cost_per_task.max)}`;
  return {
    name,
    value,
    outcome: `${String(arm.tasks)} ${arm.tasks === 1 ? "task" : "tasks"}, ${String(arm.verified)} verified · ${String(arm.turns)} turns, ${String(arm.failed_turns)} failed, ${String(arm.interrupted_turns)} interrupted`,
    cost: `${costText(arm.cost_micro_usd)}${unknownTurns(arm.cost_unknown_turns, "cost")} · per verified task ${perVerified} · per task ${perTask}`,
    tokens: `${tokensText(arm.input_tokens)} in · ${tokensText(arm.output_tokens)} out · ${tokensText(arm.cache_read_tokens)} cache read · ${tokensText(arm.cache_write_tokens)} cache write${unknownTurns(arm.tokens_unknown_turns, "tokens")}`,
    retries: `${String(arm.extra_versions)} extra versions · ${String(arm.failed_check_runs)} failed check runs · ${String(arm.request_changes)} change requests`,
    outside:
      arm.outside_turns === 0
        ? null
        : `Not counted above: ${String(arm.outside_turns)} ${arm.outside_turns === 1 ? "turn" : "turns"} on other tasks or on no task, ${costText(arm.outside_cost_micro_usd)}${unknownTurns(arm.outside_cost_unknown_turns, "cost")}`,
  };
}

/** The heading of one experiment: what it varies and where it stands. */
export function experimentTitle(experiment: Experiment): string {
  const role = experiment.role.replace("_", " ");
  const variable = experiment.variable.replace("_", " ");
  return `${variable} of ${role}s: ${experiment.control} against ${experiment.treatment}`;
}

/** The comparison line, or why there is none yet. A decided experiment adds its decision. */
export function experimentSummary(experiment: Experiment): string[] {
  const lines: string[] = [];
  const comparison = experiment.comparison;
  if (comparison === null) {
    lines.push(
      `No comparison until both arms have ${String(experiment.min_tasks)} ${experiment.min_tasks === 1 ? "task" : "tasks"}.`,
    );
  } else {
    const ratio = (value: number | null) =>
      value === null ? "unknown" : permilleText(value);
    lines.push(
      `Treatment against control: verified ${permilleText(comparison.treatment_verified_permille)} against ${permilleText(comparison.control_verified_permille)} · cost per verified task ${ratio(comparison.cost_per_verified_permille)} · median cost per task ${ratio(comparison.median_cost_per_task_permille)}.`,
    );
  }
  if (experiment.decision !== null) {
    lines.push(
      `Decided: ${experiment.decision} by ${experiment.decided_by ?? "a human"}. ${experiment.reason ?? ""}`.trim(),
    );
  }
  return lines;
}
