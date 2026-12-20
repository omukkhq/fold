import type { GoalCost, ProjectCost, TaskCost, TokenCounts } from "@/api/cost";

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
type HelperReport = Measurement["advisor"];

/** A helper report with no calls: measured zero, unavailable or not applicable. */
export function helper(
  status: HelperReport["status"],
  over: Partial<HelperReport> = {},
): HelperReport {
  const measured = status === "measured";
  return {
    status,
    reports: 0,
    calls: 0,
    tokens: measured ? tokens(0) : null,
    models: measured ? [] : null,
    cost_micro_usd: measured ? 0 : null,
    ...over,
  };
}

export function measurement(over: Partial<Measurement> = {}): Measurement {
  const turns = over.turns ?? 1;
  return {
    worker: "web-worker",
    role: "task_worker",
    area: "web",
    part: over.role === "reviewer" ? "review" : "build",
    runtime: "claude",
    account: "default",
    account_added_at: null,
    provider: "anthropic",
    model: "claude-sonnet-5",
    launch_model: null,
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
    model_calls: null,
    call_reports: 0,
    advisor: helper("unavailable"),
    subagent: helper("unavailable"),
    rework_cause: null,
    review_kind: null,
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
    review_kind: "revision",
    advisor: helper("not_applicable"),
    subagent: helper("not_applicable"),
    turns: 6,
    cost_micro_usd: cost,
    tokens: tokens(total),
  });
}

export function amount(
  cost: number,
  total: number,
  turns: number,
  workers = 1,
) {
  return { cost_micro_usd: cost, tokens: tokens(total), turns, workers };
}

/** The rework view of task work: nothing in every part unless `over` says so. */
export function reworkView(
  over: Partial<ProjectCost["rework"]> = {},
): ProjectCost["rework"] {
  const none = amount(0, 0, 0, 0);
  return {
    build: none,
    rework: { changes: none, checks: none, both: none, unknown: none },
    review: {
      initial: none,
      revision: none,
      conflict_only: none,
      unknown: none,
    },
    reviewer_fix_versions: 0,
    tasks: [],
    ...over,
  };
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
    attribution: {
      owned: [
        {
          goal: "G-2",
          goal_version: 3,
          milestone: "MS-5",
          amount: amount(5_500_000, 1_100_000, 20, 2),
        },
        {
          goal: "G-2",
          goal_version: 3,
          milestone: "MS-6",
          amount: amount(2_000_000, 400_000, 6),
        },
      ],
      shared: amount(2_000_000, 400_000, 10),
      unattributed: amount(500_000, 100_000, 4),
    },
    rework: reworkView({
      build: amount(4_000_000, 800_000, 14),
      rework: {
        ...reworkView().rework,
        changes: amount(2_000_000, 400_000, 6),
      },
      review: {
        ...reworkView().review,
        revision: amount(1_500_000, 300_000, 6),
      },
      reviewer_fix_versions: 1,
    }),
    measurements: [
      build(),
      review(1_500_000, 300_000),
      measurement({
        worker: "web-worker-2",
        task: "T-3",
        milestone: "MS-6",
        phase: "rework",
        rework_cause: "changes",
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
    context: [],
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

/** G-2's work: a build and a review it owns, and a turn of T-9 without a recorded owner. */
export function goalCost(over: Partial<GoalCost> = {}): GoalCost {
  return {
    goal: "G-2",
    first_turn_at: null,
    last_turn_at: null,
    total: amount(6_000_000, 1_200_000, 21, 3),
    owned_total: amount(5_500_000, 1_100_000, 20, 2),
    owned: [
      {
        goal_version: 3,
        milestone: "MS-5",
        phase: "build",
        amount: amount(4_000_000, 800_000, 14),
      },
      {
        goal_version: 3,
        milestone: "MS-5",
        phase: "review",
        amount: amount(1_500_000, 300_000, 6),
      },
    ],
    unattributed_total: amount(500_000, 100_000, 1),
    unattributed: [
      { task: "T-9", title: "Old work", amount: amount(500_000, 100_000, 1) },
    ],
    rework: reworkView({
      build: amount(4_000_000, 800_000, 14),
      rework: {
        ...reworkView().rework,
        checks: amount(1_200_000, 200_000, 2),
      },
      reviewer_fix_versions: 2,
    }),
    measurements: [
      build(),
      review(1_500_000, 300_000),
      measurement({
        task: "T-9",
        goal: null,
        goal_version: null,
        milestone: null,
        phase: "unknown",
        cost_micro_usd: 500_000,
        tokens: tokens(100_000),
      }),
    ],
    ...over,
  };
}
