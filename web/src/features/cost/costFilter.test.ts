import { describe, expect, it } from "vitest";
import { measurement, projectCost, tokens } from "@/test/cost";
import {
  chartFollowsFilter,
  contextFollowsFilter,
  costFilterOptions,
  filteredCost,
  filterNote,
  filterText,
  goalCostHref,
  isFilteredCost,
  reviewerFixes,
} from "./costFilter";

const today = 1_760_000_000_000;

function context(role: "task_worker" | "reviewer") {
  return {
    role,
    turns: 4,
    context_reports: 4,
    cache_reports: 4,
    cache_write_1h: 10,
    cache_write_5m: 20,
    first: { median: 1, p90: 2, max: 3 },
    peak: { median: 4, p90: 5, max: 6 },
  };
}

describe("cost filters", () => {
  const view = projectCost(today, {
    context: [context("task_worker"), context("reviewer")],
  });

  it("leaves the view as it is without a filter, and its measurements add up to its total", () => {
    expect(isFilteredCost({})).toBe(false);
    expect(filteredCost(view, {})).toBe(view);
    const sum = view.measurements.reduce(
      (total, row) => total + (row.cost_micro_usd ?? 0),
      0,
    );
    expect(sum).toBe(view.total.cost_micro_usd);
  });

  it("sums only the role's turns into every table, keeps its slots and its context", () => {
    const only = filteredCost(view, { role: "task_worker" });
    expect(only.total).toEqual({
      cost_micro_usd: 6_000_000,
      tokens: tokens(1_200_000),
      turns: 20,
      workers: 2,
    });
    expect(only.by_role.map((entry) => entry.cost_micro_usd)).toEqual([
      0, 0, 6_000_000, 0,
    ]);
    expect(only.by_area).toEqual([
      {
        area: "web",
        cost_micro_usd: 6_000_000,
        tokens: tokens(1_200_000),
        turns: 20,
        workers: 2,
      },
    ]);
    expect(only.by_model.map((entry) => entry.model)).toEqual([
      "claude-sonnet-5",
    ]);
    expect(only.workers.map((worker) => worker.name)).toEqual(["web-worker"]);
    expect(only.tasks).toEqual([
      {
        ...view.tasks[0],
        build_micro_usd: 4_000_000,
        review_micro_usd: 0,
        total_micro_usd: 4_000_000,
        tokens: tokens(800_000),
        turns: 14,
      },
      {
        ...view.tasks[1],
        build_micro_usd: 2_000_000,
        review_micro_usd: 0,
        total_micro_usd: 2_000_000,
        tokens: tokens(400_000),
        turns: 6,
      },
    ]);
    expect(only.attribution.owned).toEqual([
      {
        goal: "G-2",
        goal_version: 3,
        milestone: "MS-5",
        amount: {
          cost_micro_usd: 4_000_000,
          tokens: tokens(800_000),
          turns: 14,
          workers: 1,
        },
      },
      {
        goal: "G-2",
        goal_version: 3,
        milestone: "MS-6",
        amount: {
          cost_micro_usd: 2_000_000,
          tokens: tokens(400_000),
          turns: 6,
          workers: 1,
        },
      },
    ]);
    expect(only.attribution.shared.turns).toBe(0);
    expect(only.slots.map((slot) => slot.role)).toEqual([
      "task_worker",
      "task_worker",
    ]);
    expect(only.context.map((entry) => entry.role)).toEqual(["task_worker"]);
    expect(only.measurements).toHaveLength(2);
  });

  it("splits shared and unattributed work, and drops the slots for a filter the chart cannot follow", () => {
    const web = filteredCost(view, { area: "web" });
    expect(web.total.cost_micro_usd).toBe(8_000_000);
    expect(web.attribution.shared.cost_micro_usd).toBe(2_000_000);
    expect(web.slots).toEqual([]);
    expect(web.context).toHaveLength(2);
    const lead = filteredCost(view, {
      model: "claude-sonnet-5",
      role: "review_lead",
    });
    expect(lead.total.turns).toBe(0);
    expect(lead.tasks).toEqual([]);
    const unknown = filteredCost(view, { role: "review_lead" });
    expect(unknown.attribution.unattributed.cost_micro_usd).toBe(500_000);
  });

  it("keeps only the turns of the account their launch ran on, an unknown cost adding nothing", () => {
    const mixed = projectCost(today, {
      measurements: [
        measurement({ account: "work-a", cost_micro_usd: 3, worker: "a" }),
        measurement({ account: "work-b", cost_micro_usd: 5, worker: "b" }),
        measurement({ account: "work-a", cost_micro_usd: null, worker: "c" }),
      ],
    });
    const only = filteredCost(mixed, { account: "work-a" });
    expect(only.total.cost_micro_usd).toBe(3);
    expect(only.total.workers).toBe(2);
    expect(only.measurements.map((row) => row.worker)).toEqual(["a", "c"]);
  });

  it("keeps only the turns of a goal or of a task", () => {
    const goal = filteredCost(view, { goal: "G-2" });
    expect(goal.measurements.every((row) => row.goal === "G-2")).toBe(true);
    expect(goal.attribution.unattributed.turns).toBe(0);
    expect(goal.attribution.shared.turns).toBe(0);
    expect(goal.slots).toEqual([]);
    const shared = projectCost(today, {
      measurements: [
        measurement({ goal: "G-2", phase: "build", worker: "a" }),
        measurement({ goal: "G-2", phase: "shared", worker: "b" }),
      ],
    });
    expect(
      filteredCost(shared, { goal: "G-2" }).measurements.map(
        (row) => row.worker,
      ),
    ).toEqual(["a"]);
    const task = filteredCost(view, { task: "T-3" });
    expect(task.tasks.map((entry) => entry.task)).toEqual(["T-3"]);
    expect(task.measurements.every((row) => row.task === "T-3")).toBe(true);
    expect(task.total.turns).toBe(
      task.measurements.reduce((sum, row) => sum + row.turns, 0),
    );
  });

  it("leaves out the reviewer fix count, a count of the whole range, while a filter is set", () => {
    expect(reviewerFixes(view, {})).toBe(view.rework.reviewer_fix_versions);
    expect(reviewerFixes(view, { role: "reviewer" })).toBeUndefined();
  });

  it("offers the values the turns name and keeps a chosen one that no turn names", () => {
    expect(costFilterOptions(view.measurements, {})).toEqual({
      roles: ["area_lead", "review_lead", "task_worker", "reviewer"],
      areas: ["web"],
      models: ["claude-sonnet-5"],
      accounts: ["default"],
      goals: ["G-2"],
      tasks: [
        { value: "T-3", label: "T-3" },
        { value: "T-12", label: "T-12" },
      ],
    });
    expect(
      costFilterOptions(
        view.measurements,
        {
          role: "main",
          area: "api",
          model: "opus",
          account: "work-z",
          goal: "G-10",
          task: "T-40",
        },
        [{ task: "T-12", title: "Sign in" }],
      ),
    ).toEqual({
      roles: ["main", "area_lead", "review_lead", "task_worker", "reviewer"],
      areas: ["api", "web"],
      models: ["claude-sonnet-5", "opus"],
      accounts: ["default", "work-z"],
      goals: ["G-2", "G-10"],
      tasks: [
        { value: "T-3", label: "T-3" },
        { value: "T-12", label: "T-12 · Sign in" },
        { value: "T-40", label: "T-40" },
      ],
    });
  });

  it("names the filters in force and what follows them", () => {
    expect(filterText({})).toBe("");
    expect(
      filterText({
        role: "reviewer",
        area: "web",
        model: "opus",
        account: "work-a",
      }),
    ).toBe("Role: Reviewers · Area: web · Model: opus · Account: work-a");
    expect(filterText({ goal: "G-2", task: "T-12" })).toBe(
      "Goal: G-2 · Task: T-12",
    );
    expect(filterNote({ area: "web" })).toBe(
      "Filtered by Area: web. Totals, breakdowns, tasks and workers count only the matching turns. Usage by login follows only the account filter, and experiments follow none.",
    );
    expect(filterNote({ goal: "G-2" })).toContain(
      "The goal filter counts only the turns that a milestone of G-2 owns. The goal page also counts its tasks without a recorded owner.",
    );
    expect(chartFollowsFilter({ goal: "G-2" })).toBe(false);
    expect(chartFollowsFilter({ task: "T-12" })).toBe(false);
    expect(isFilteredCost({ task: "T-12" })).toBe(true);
    expect(chartFollowsFilter({ role: "reviewer" })).toBe(true);
    expect(chartFollowsFilter({ account: "work-a" })).toBe(false);
    expect(contextFollowsFilter({ model: "opus" })).toBe(false);
    expect(isFilteredCost({ model: "opus" })).toBe(true);
  });
});

describe("goalCostHref", () => {
  it("opens Agents → Cost filtered to the goal", () => {
    expect(goalCostHref("demo", "G-7")).toBe(
      "/p/demo/agents?tab=cost&goal=G-7",
    );
  });
});
