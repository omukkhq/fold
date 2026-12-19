import { describe, expect, it } from "vitest";
import type { Experiment, ExperimentArm } from "@/api/experiments";
import {
  armLine,
  experimentSummary,
  experimentTitle,
  permilleText,
} from "./experiments";

function arm(fields: Partial<ExperimentArm> = {}): ExperimentArm {
  return {
    arm: "control",
    tasks: 2,
    verified: 1,
    turns: 5,
    failed_turns: 1,
    interrupted_turns: 0,
    cost_micro_usd: 3_000_000,
    cost_unknown_turns: 0,
    cost_per_verified_micro_usd: 3_000_000,
    cost_per_task: { min: 1_000_000, median: 1_000_000, max: 2_000_000 },
    input_tokens: 1_200,
    output_tokens: 300,
    cache_read_tokens: 64_500,
    cache_write_tokens: 2_000,
    tokens_unknown_turns: 0,
    first_request_tokens: null,
    extra_versions: 1,
    failed_check_runs: 2,
    request_changes: 1,
    time_to_integration_ms: null,
    outside_turns: 0,
    outside_cost_micro_usd: 0,
    outside_cost_unknown_turns: 0,
    ...fields,
  };
}

function experiment(fields: Partial<Experiment> = {}): Experiment {
  return {
    id: "X-3",
    role: "task_worker",
    variable: "cache_ttl",
    control: "5m",
    treatment: "1h",
    min_tasks: 5,
    state: "running",
    decision: null,
    decided_by: null,
    reason: null,
    started_by: "ana",
    started_at: 1,
    ended_at: null,
    control_arm: arm(),
    treatment_arm: arm({ arm: "treatment" }),
    comparison: null,
    ...fields,
  };
}

describe("experiments", () => {
  it("counts failed attempts in the cost and keeps an unknown cost unknown", () => {
    const line = armLine("Control", "5m", arm());
    expect(line.outcome).toBe(
      "2 tasks, 1 verified · 5 turns, 1 failed, 0 interrupted",
    );
    expect(line.cost).toBe(
      "$3.00 · per verified task $3.00 · per task $1.00 / $1.00 / $2.00",
    );
    expect(line.tokens).toBe(
      "1.2k in · 300 out · 64.5k cache read · 2.0k cache write",
    );
    expect(line.retries).toBe(
      "1 extra versions · 2 failed check runs · 1 change requests",
    );
    const unknown = armLine(
      "Treatment",
      "1h",
      arm({
        tasks: 1,
        cost_unknown_turns: 1,
        tokens_unknown_turns: 2,
        cost_per_verified_micro_usd: null,
        cost_per_task: null,
      }),
    );
    expect(unknown.outcome.startsWith("1 task,")).toBe(true);
    expect(unknown.cost).toBe(
      "$3.00 and 1 turn of unknown cost · per verified task unknown · per task unknown",
    );
    expect(unknown.tokens.endsWith("and 2 turns of unknown tokens")).toBe(true);
    expect(line.outside).toBeNull();
  });

  it("names the turns of an arm's launches outside its tasks apart from its numbers", () => {
    const one = armLine(
      "Treatment",
      "1h",
      arm({ outside_turns: 1, outside_cost_micro_usd: 500_000 }),
    );
    expect(one.outside).toBe(
      "Not counted above: 1 turn on other tasks or on no task, $0.50",
    );
    const unknown = armLine(
      "Treatment",
      "1h",
      arm({
        outside_turns: 3,
        outside_cost_micro_usd: 500_000,
        outside_cost_unknown_turns: 2,
      }),
    );
    expect(unknown.outside).toBe(
      "Not counted above: 3 turns on other tasks or on no task, $0.50 and 2 turns of unknown cost",
    );
    expect(unknown.cost.startsWith("$3.00 ·")).toBe(true);
  });

  it("compares only once both arms have the minimum and shows the decision", () => {
    expect(experimentTitle(experiment())).toBe(
      "cache ttl of task workers: 5m against 1h",
    );
    expect(experimentSummary(experiment())).toEqual([
      "No comparison until both arms have 5 tasks.",
    ]);
    expect(experimentSummary(experiment({ min_tasks: 1 }))[0]).toBe(
      "No comparison until both arms have 1 task.",
    );
    const decided = experiment({
      state: "decided",
      decision: "reject",
      decided_by: "ana",
      reason: "no saving",
      comparison: {
        control_verified_permille: 1000,
        treatment_verified_permille: 500,
        cost_per_verified_permille: null,
        median_cost_per_task_permille: 853,
      },
    });
    expect(experimentSummary(decided)).toEqual([
      "Treatment against control: verified 50.0% against 100.0% · cost per verified task unknown · median cost per task 85.3%.",
      "Decided: reject by ana. no saving",
    ]);
    expect(permilleText(1000)).toBe("100.0%");
  });
});
