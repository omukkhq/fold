import type { ProjectCost, TaskCost, TokenCounts } from "@/api/cost";

const HOUR = 60 * 60 * 1000;

/** Tokens that add up to `total`, a multiple of 100: 80% cache reads, 10% cache writes, 8% output and 2% input. */
export function tokens(total: number): TokenCounts {
  const part = total / 100;
  return {
    cache_read: part * 80,
    cache_write: part * 10,
    output: part * 8,
    input: part * 2,
    total,
  };
}

type Measurement = ProjectCost["measurements"][number];

export function measurement(over: Partial<Measurement> = {}): Measurement {
  const turns = over.turns ?? 1;
  return {
    worker: "web-worker",
    role: "task_worker",
    area: "web",
    part: over.role === "reviewer" ? "review" : "build",
    runtime: "claude",
    model: "claude-sonnet-5",
    task: "T-12",
    proposal: null,
    proposal_version: null,
    goal: "G-2",
    goal_version: 3,
    milestone: "MS-5",
    phase: "build",
    turns,
    interrupted: 0,
    cost_micro_usd: 0,
    cost_reports: over.cost_micro_usd === null ? 0 : turns,
    tokens: tokens(0),
    token_reports: turns,
    advisor: null,
    subagent: null,
    ...over,
  };
}

function build() {
  return measurement({
    turns: 14,
    cost_micro_usd: 4_000_000,
    tokens: tokens(800_000),
  });
}

function review(cost: number, total: number) {
  return measurement({
    worker: "reviewer-1",
    role: "reviewer",
    runtime: "omp",
    area: null,
    model: null,
    proposal: "P-3",
    proposal_version: 2,
    phase: "review",
    turns: 6,
    cost_micro_usd: cost,
    tokens: tokens(total),
  });
}

/** A week of turns: a lead, two task workers on T-12 and T-3, a reviewer of T-12 and the review lead. `today` is the viewer's local midnight. */
export function projectCost(
  today: number,
  over: Partial<ProjectCost> = {},
): ProjectCost {
  return {
    since: null,
    total: {
      cost_micro_usd: 10_000_000,
      tokens: tokens(2_000_000),
      turns: 40,
      workers: 5,
    },
    first_turn_at: today - 2 * 24 * HOUR + 9 * HOUR,
    measurements: [
      build(),
      review(1_500_000, 300_000),
      measurement({
        worker: "web-worker-2",
        task: "T-3",
        milestone: "MS-6",
        phase: "rework",
        proposal: "P-7",
        proposal_version: 1,
        turns: 6,
        cost_micro_usd: 2_000_000,
        tokens: tokens(400_000),
      }),
      measurement({
        worker: "web-lead",
        role: "area_lead",
        task: null,
        goal: null,
        goal_version: null,
        milestone: null,
        phase: "shared",
        turns: 10,
        cost_micro_usd: 2_000_000,
        tokens: tokens(400_000),
      }),
      measurement({
        worker: "review-lead",
        role: "review_lead",
        area: null,
        model: null,
        runtime: null,
        task: null,
        goal: null,
        goal_version: null,
        milestone: null,
        phase: "unknown",
        turns: 4,
        cost_micro_usd: 500_000,
        tokens: tokens(100_000),
      }),
    ],
    by_role: [
      {
        role: "area_lead",
        cost_micro_usd: 2_000_000,
        tokens: tokens(400_000),
        turns: 10,
        workers: 1,
      },
      {
        role: "review_lead",
        cost_micro_usd: 500_000,
        tokens: tokens(100_000),
        turns: 4,
        workers: 1,
      },
      {
        role: "task_worker",
        cost_micro_usd: 6_000_000,
        tokens: tokens(1_200_000),
        turns: 20,
        workers: 2,
      },
      {
        role: "reviewer",
        cost_micro_usd: 1_500_000,
        tokens: tokens(300_000),
        turns: 6,
        workers: 1,
      },
    ],
    by_area: [
      {
        area: "web",
        cost_micro_usd: 8_000_000,
        tokens: tokens(1_600_000),
        turns: 30,
        workers: 3,
      },
      {
        area: null,
        cost_micro_usd: 2_000_000,
        tokens: tokens(400_000),
        turns: 10,
        workers: 2,
      },
    ],
    by_model: [
      {
        model: "claude-sonnet-5",
        cost_micro_usd: 8_000_000,
        tokens: tokens(1_600_000),
        turns: 30,
        workers: 3,
      },
      {
        model: null,
        cost_micro_usd: 2_000_000,
        tokens: tokens(400_000),
        turns: 10,
        workers: 2,
      },
    ],
    workers: [
      {
        name: "web-worker",
        role: "task_worker",
        area: "web",
        state: "stopped",
        model: "claude-sonnet-5",
        turns: 14,
        cost_micro_usd: 4_000_000,
        tokens: tokens(800_000),
      },
      {
        name: "reviewer-1",
        role: "reviewer",
        area: null,
        state: "idle",
        model: null,
        turns: 6,
        cost_micro_usd: 1_500_000,
        tokens: tokens(300_000),
      },
    ],
    tasks: [
      {
        task: "T-12",
        title: "Add the login form",
        area: "web",
        build_micro_usd: 4_000_000,
        review_micro_usd: 1_500_000,
        total_micro_usd: 5_500_000,
        tokens: tokens(1_100_000),
        turns: 20,
      },
      {
        task: "T-3",
        title: "Fix the header",
        area: null,
        build_micro_usd: 2_000_000,
        review_micro_usd: 0,
        total_micro_usd: 2_000_000,
        tokens: tokens(400_000),
        turns: 6,
      },
    ],
    slots: [
      {
        start: today + 9 * HOUR,
        role: "task_worker",
        cost_micro_usd: 1_000_000,
        tokens: 200_000,
      },
      {
        start: today + 9 * HOUR + 15 * 60 * 1000,
        role: "reviewer",
        cost_micro_usd: 500_000,
        tokens: 100_000,
      },
      {
        start: today + 14 * HOUR,
        role: "area_lead",
        cost_micro_usd: 250_000,
        tokens: 50_000,
      },
      {
        start: today - 2 * 24 * HOUR + 9 * HOUR,
        role: "task_worker",
        cost_micro_usd: 3_000_000,
        tokens: 600_000,
      },
    ],
    slot_minutes: 15,
    ...over,
  };
}

export function taskCost(over: Partial<TaskCost> = {}): TaskCost {
  return {
    task: "T-12",
    build_micro_usd: 4_000_000,
    review_micro_usd: 1_000_000,
    total_micro_usd: 5_000_000,
    measurements: [build(), review(1_000_000, 200_000)],
    tokens: tokens(1_000_000),
    turns: 20,
    workers: [
      {
        name: "web-worker",
        role: "task_worker",
        part: "build",
        model: "claude-sonnet-5",
        proposals: [],
        turns: 14,
        cost_micro_usd: 4_000_000,
        tokens: tokens(800_000),
      },
      {
        name: "reviewer-1",
        role: "reviewer",
        part: "review",
        model: null,
        proposals: ["P-3", "P-4"],
        turns: 6,
        cost_micro_usd: 1_000_000,
        tokens: tokens(200_000),
      },
    ],
    ...over,
  };
}
