import { describe, expect, it } from "vitest";
import type { ProjectSummary } from "@/api/projects";
import {
  goalCost,
  helper,
  measurement,
  projectCost,
  taskCost,
  tokens,
} from "@/test/cost";
import {
  coverageText,
  loginLabel,
  reworkLabel,
  usageOf,
  usageRows,
} from "./measurements";
import {
  chartAxis,
  allProjectsCost,
  areaRows,
  attributionText,
  fixesText,
  goalCostSummary,
  barLabel,
  helperText,
  measuredCost,
  measuredTokens,
  modelCallsText,
  showsAdvisor,
  costChart,
  costTiles,
  tileHoverText,
  isCostRange,
  isEmptyCost,
  modelRows,
  projectCostLines,
  rangeSince,
  roleRowName,
  roleRows,
  shareText,
  showsTick,
  taskCostSection,
  taskRows,
  tokensCard,
  tokensText,
  workerRows,
} from "./cost";

const NOW = new Date(2026, 9, 21, 15, 30).getTime();
const TODAY = new Date(2026, 9, 21).getTime();

describe("ranges", () => {
  it("start at the viewer's midnight, six days back, or never", () => {
    expect(rangeSince("today", NOW)).toBe(TODAY);
    expect(rangeSince("week", NOW)).toBe(new Date(2026, 9, 15).getTime());
    expect(rangeSince("all", NOW)).toBeNull();
    expect(isCostRange("week")).toBe(true);
    expect(isCostRange("month")).toBe(false);
  });

  it("round a share to a whole percent", () => {
    expect(shareText(1, 3)).toBe("33%");
    expect(shareText(5, 0)).toBe("0%");
  });
});

describe("costTiles", () => {
  it("sums the reviews of the review lead and the reviewers and names the first turn", () => {
    expect(costTiles(projectCost(TODAY))).toEqual([
      {
        label: "Total",
        amount: "$10.00",
        detail: "since Oct 19 · 40 turns",
        tokens: ["2.0M tokens", "160.0k output"],
      },
      {
        label: "Task workers",
        amount: "$6.00",
        detail: "60% · 2 workers",
        tokens: ["1.2M tokens", "96.0k output"],
      },
      {
        label: "Reviews",
        amount: "$2.00",
        detail: "20% · 2 workers",
        tokens: ["400.0k tokens", "32.0k output"],
      },
      {
        label: "Leads",
        amount: "$2.00",
        detail: "20% · 1 worker",
        tokens: ["400.0k tokens", "32.0k output"],
      },
    ]);
    const [total] = costTiles(projectCost(TODAY));
    expect(total && tileHoverText(total)).toBe("2.0M tokens · 160.0k output");
  });

  it("counts the supervised main agent among the leads", () => {
    const view = projectCost(TODAY);
    const withMain = projectCost(TODAY, {
      by_role: [
        ...view.by_role,
        {
          role: "main",
          cost_micro_usd: 1_000_000,
          tokens: tokens(200_000),
          turns: 3,
          workers: 1,
        },
      ],
    });
    expect(costTiles(withMain)[3]).toMatchObject({
      label: "Leads",
      amount: "$3.00",
      detail: "30% · 2 workers",
    });
    expect(roleRowName("main")).toBe("Main agent");
  });

  it("says when there is no turn", () => {
    const empty = projectCost(TODAY, {
      first_turn_at: null,
      measurements: [],
      total: { cost_micro_usd: 0, tokens: tokens(0), turns: 0, workers: 0 },
    });
    expect(costTiles(empty)[0]?.detail).toBe("no turns yet");
    expect(isEmptyCost(empty)).toBe(true);
    expect(isEmptyCost(projectCost(TODAY))).toBe(false);
  });
});

describe("costChart", () => {
  it("draws today's 24 hours with the role split of each", () => {
    const chart = costChart(projectCost(TODAY), "today", NOW);
    expect(chart.title).toBe("Cost by hour");
    expect(chart.bars).toHaveLength(24);
    const nine = chart.bars[9];
    expect(nine?.cost).toBe(1_500_000);
    expect(nine?.tokens).toBe(300_000);
    expect(nine?.roles).toEqual([
      { role: "task_worker", cost: 1_000_000, tokens: 200_000 },
      { role: "reviewer", cost: 500_000, tokens: 100_000 },
    ]);
    expect(nine?.height).toBe(0.75);
    expect(chart.axis.ticks.map((tick) => tick.label)).toEqual([
      "$0.00",
      "$0.50",
      "$1.00",
      "$1.50",
      "$2.00",
    ]);
    expect(nine?.tick).toBe("09");
    expect(nine?.narrowTick).toBe("09");
    expect(nine?.title).toBe("09:00 today");
    expect(chart.bars[14]?.height).toBeCloseTo(0.125);
    expect(chart.bars[0]?.cost).toBe(0);
    if (nine) {
      expect(barLabel(nine, usageOf(projectCost(TODAY).measurements))).toBe(
        "09:00 today: $1.50 · 300.0k tokens",
      );
    }
  });

  it("measures the bars by tokens when asked", () => {
    const view = projectCost(TODAY, {
      slots: [
        {
          start: TODAY + 9 * 60 * 60 * 1000,
          role: "task_worker",
          cost_micro_usd: 1_000_000,
          tokens: 100,
        },
        {
          start: TODAY + 10 * 60 * 60 * 1000,
          role: "reviewer",
          cost_micro_usd: 100,
          tokens: 400,
        },
      ],
    });
    const chart = costChart(view, "today", NOW, "tokens");
    expect(chart.title).toBe("Tokens by hour");
    expect(chart.bars[9]?.height).toBe(0.25);
    expect(chart.bars[10]?.height).toBe(1);
    expect(chart.axis.top).toBe(400);
    expect(costChart(view, "today", NOW).bars[9]?.height).toBe(1);
  });

  it("rounds the value axis up to steps of 1, 2, 2.5 or 5", () => {
    expect(chartAxis(0, "cost")).toEqual({
      top: 0,
      ticks: [{ label: "$0.00", at: 0 }],
    });
    expect(chartAxis(1_650_000, "cost").top).toBe(2_000_000);
    expect(chartAxis(900_000, "cost").top).toBe(1_000_000);
    expect(chartAxis(3_000_000, "cost").top).toBe(4_000_000);
    expect(chartAxis(4_100_000, "cost").top).toBe(8_000_000);
    expect(chartAxis(9_000_000, "cost").top).toBe(10_000_000);
    // A cent is the smallest step the cost labels tell apart.
    expect(chartAxis(1_234, "cost").ticks.map((tick) => tick.label)).toEqual([
      "$0.00",
      "$0.01",
      "$0.02",
      "$0.03",
      "$0.04",
    ]);
    expect(chartAxis(3, "tokens").top).toBe(4);
    expect(chartAxis(648_000, "tokens").ticks.at(-1)).toEqual({
      label: "800.0k",
      at: 1,
    });
    // A step of 2.5 stays only where every tick's label names its value exactly.
    expect(
      chartAxis(9_000_000, "cost").ticks.map((tick) => tick.label),
    ).toEqual(["$0.00", "$2.50", "$5.00", "$7.50", "$10.00"]);
    expect(chartAxis(90_000, "cost").ticks.map((tick) => tick.label)).toEqual([
      "$0.00",
      "$0.05",
      "$0.10",
      "$0.15",
      "$0.20",
    ]);
    expect(chartAxis(9, "tokens").ticks.map((tick) => tick.label)).toEqual([
      "0",
      "5",
      "10",
      "15",
      "20",
    ]);
    expect(chartAxis(90, "tokens").ticks.map((tick) => tick.label)).toEqual([
      "0",
      "25",
      "50",
      "75",
      "100",
    ]);
    expect(chartAxis(9_000, "tokens").ticks.at(1)?.label).toBe("2.5k");
    expect(chartAxis(9_000_000, "tokens").ticks.at(1)?.label).toBe("2.5M");
  });

  it("draws the last seven days by weekday", () => {
    const chart = costChart(projectCost(TODAY), "week", NOW);
    expect(chart.title).toBe("Cost by day");
    expect(chart.bars.map((bar) => bar.tick)).toEqual([
      "Thu",
      "Fri",
      "Sat",
      "Sun",
      "Mon",
      "Tue",
      "Wed",
    ]);
    expect(chart.bars.map((bar) => bar.cost)).toEqual([
      0, 0, 0, 0, 3_000_000, 0, 1_750_000,
    ]);
    expect(chart.bars[6]?.title).toBe("Wed Oct 21");
  });

  it("adds the hour slots of a long range into their days", () => {
    const chart = costChart(
      projectCost(TODAY, {
        slot_minutes: 60,
        slots: [
          {
            start: TODAY + 23 * 60 * 60 * 1000,
            role: "task_worker",
            cost_micro_usd: 700_000,
            tokens: 0,
          },
          {
            start: TODAY - 60 * 60 * 1000,
            role: "reviewer",
            cost_micro_usd: 300_000,
            tokens: 0,
          },
        ],
      }),
      "all",
      NOW,
    );
    expect(chart.bars.slice(-2).map((bar) => bar.cost)).toEqual([
      300_000, 700_000,
    ]);
  });

  it("draws all time from the first turn's day, by week when it is long", () => {
    const chart = costChart(projectCost(TODAY), "all", NOW);
    expect(chart.bars.map((bar) => bar.tick)).toEqual([
      "Oct 15",
      "Oct 16",
      "Oct 17",
      "Oct 18",
      "Oct 19",
      "Oct 20",
      "Oct 21",
    ]);
    expect(chart.bars.map((bar) => bar.narrowTick)).toEqual([
      "15",
      "16",
      "17",
      "18",
      "19",
      "20",
      "21",
    ]);
    const long = costChart(
      projectCost(TODAY, {
        first_turn_at: new Date(2026, 3, 1, 12).getTime(),
        slots: [
          {
            start: new Date(2026, 3, 2).getTime(),
            role: "area_lead",
            cost_micro_usd: 7,
            tokens: 0,
          },
        ],
      }),
      "all",
      NOW,
    );
    expect(long.title).toBe("Cost by week");
    expect(long.bars[0]?.title).toBe("Week of Apr 1");
    expect(long.bars[0]?.cost).toBe(7);
    const none = costChart(
      projectCost(TODAY, { first_turn_at: null, slots: [] }),
      "all",
      NOW,
    );
    expect(none.bars).toHaveLength(7);
    expect(none.bars.every((bar) => bar.height === 0)).toBe(true);
  });

  it("prints every third hour, each weekday and about eight ticks of a long range", () => {
    expect([0, 1, 3].map((index) => showsTick(index, 24))).toEqual([
      true,
      false,
      true,
    ]);
    expect(showsTick(5, 7)).toBe(true);
    expect([0, 3, 4].map((index) => showsTick(index, 30))).toEqual([
      true,
      false,
      true,
    ]);
  });
});

describe("breakdowns", () => {
  it("lists roles with a turn, the most expensive first", () => {
    const base = projectCost(TODAY);
    const view = {
      ...base,
      measurements: base.measurements.filter(
        (row) => row.role !== "review_lead",
      ),
      by_role: base.by_role.map((entry) =>
        entry.role === "review_lead"
          ? { ...entry, turns: 0, cost_micro_usd: 0 }
          : entry,
      ),
    };
    expect(roleRows(view)).toEqual([
      {
        key: "task_worker",
        name: "Task workers",
        count: "2 workers",
        amount: "$6.00",
        fill: 1,
      },
      {
        key: "area_lead",
        name: "Area leads",
        count: "1 worker",
        amount: "$2.00",
        fill: 2 / 6,
      },
      {
        key: "reviewer",
        name: "Reviewers",
        count: "1 worker",
        amount: "$1.50",
        fill: 1.5 / 6,
      },
    ]);
  });

  it("puts the reviews in one row of every area and names an unknown model", () => {
    expect(areaRows(projectCost(TODAY)).map((row) => row.name)).toEqual([
      "web",
      "Review and main agents (all areas)",
    ]);
    expect(modelRows(projectCost(TODAY))).toEqual([
      {
        key: "claude-sonnet-5",
        name: "claude-sonnet-5",
        count: "30 turns",
        amount: "$8.00",
        fill: 1,
      },
      {
        key: "",
        name: "Unknown model",
        count: "10 turns",
        amount: "$2.00",
        fill: 2 / 8,
      },
    ]);
    expect(areaRows(projectCost(TODAY, { by_area: [] }))).toEqual([]);
  });

  it("lists the tasks with a dash for no review and counts the rest", () => {
    const { rows, more } = taskRows(projectCost(TODAY), 1);
    expect(rows).toEqual([
      {
        task: "T-12",
        title: "Add the login form",
        area: "web",
        build: "$4.00",
        review: "$1.50",
        total: "$5.50",
        tokens: "1.1M",
      },
    ]);
    expect(more).toBe(1);
    const all = taskRows(projectCost(TODAY), null);
    expect(all.more).toBe(0);
    expect(all.rows[1]).toMatchObject({ area: "—", review: "—" });
  });

  it("keeps stopped workers and marks them", () => {
    expect(workerRows(projectCost(TODAY))).toEqual([
      {
        name: "web-worker",
        role: "Task worker",
        area: "web",
        model: "claude-sonnet-5",
        turns: "14",
        cost: "$4.00",
        tokens: "800.0k",
        output: "64.0k",
        ended: true,
      },
      {
        name: "reviewer-1",
        role: "Reviewer",
        area: "—",
        model: "—",
        turns: "6",
        cost: "$1.50",
        tokens: "300.0k",
        output: "24.0k",
        ended: false,
      },
    ]);
  });
});

describe("tokens", () => {
  it("read as thousands, millions, billions and trillions, and a rounded count moves up a unit", () => {
    expect(tokensText(0)).toBe("0");
    expect(tokensText(999)).toBe("999");
    expect(tokensText(1_000)).toBe("1.0k");
    expect(tokensText(64_546)).toBe("64.5k");
    expect(tokensText(999_949)).toBe("999.9k");
    expect(tokensText(999_950)).toBe("1.0M");
    expect(tokensText(12_345_678)).toBe("12.3M");
    expect(tokensText(999_949_999)).toBe("999.9M");
    expect(tokensText(999_950_000)).toBe("1.00B");
    expect(tokensText(2_015_700_000)).toBe("2.02B");
    expect(tokensText(2_014_900_000)).toBe("2.01B");
    expect(tokensText(999_994_999_999)).toBe("999.99B");
    expect(tokensText(999_995_000_000)).toBe("1.00T");
    expect(tokensText(1_250_000_000_000)).toBe("1.25T");
    expect(tokensText(12_345_000_000_000)).toBe("12.35T");
    expect(tokensText(64_546.4)).toBe("64.5k");
    expect(tokensText(Number.NaN)).toBe("NaN");
  });

  it("split into their four parts and the share the prompt cache held", () => {
    expect(tokensCard(projectCost(TODAY))).toEqual({
      total: "2.0M",
      parts: [
        { key: "cache_read", label: "Cache read", amount: "1.6M", fill: 0.8 },
        {
          key: "cache_write",
          label: "Cache write",
          amount: "200.0k",
          fill: 0.1,
        },
        { key: "output", label: "Output", amount: "160.0k", fill: 0.08 },
        { key: "input", label: "Input", amount: "40.0k", fill: 0.02 },
      ],
      cacheLine: "87% of the input came from the prompt cache",
    });
    const none = tokensCard(
      projectCost(TODAY, {
        total: { cost_micro_usd: 0, tokens: tokens(0), turns: 0, workers: 0 },
      }),
    );
    expect(none.parts.every((part) => part.fill === 0)).toBe(true);
    expect(none.cacheLine).toBeNull();
  });
});

describe("taskCostSection", () => {
  it("splits build and review and says what each worker did", () => {
    expect(taskCostSection(taskCost())).toEqual({
      total: "$5.00",
      tokens: "1.0M tokens · 800.0k from the cache · 80.0k output",
      buildPart: 0.8,
      build: "$4.00",
      review: "$1.00",
      rows: [
        {
          name: "web-worker",
          line: "task worker · claude-sonnet-5 · 14 turns · built the task",
          amount: "$4.00",
          tokens: "800.0k tokens",
        },
        {
          name: "reviewer-1",
          line: "reviewer · unknown model · 6 turns · reviewed P-3, P-4",
          amount: "$1.00",
          tokens: "200.0k tokens",
        },
      ],
    });
    const free = taskCostSection(
      taskCost({
        build_micro_usd: 0,
        review_micro_usd: 0,
        total_micro_usd: 0,
        turns: 1,
        tokens: tokens(0),
        measurements: [
          measurement({
            worker: "reviewer-2",
            role: "reviewer",
            phase: "review",
          }),
        ],
        workers: [
          {
            name: "reviewer-2",
            role: "reviewer",
            part: "review",
            model: "opus",
            proposals: [],
            turns: 1,
            cost_micro_usd: 0,
            tokens: tokens(0),
          },
        ],
      }),
    );
    expect(free.buildPart).toBeNull();
    expect(free.review).toBe("$0.00");
    expect(free.build).toBe("—");
    expect(free.rows[0]?.line).toBe("reviewer · opus · 1 turn · reviewed");
  });
});

describe("reported usage", () => {
  it("counts interruptions only for cost and keeps nested tokens out of totals", () => {
    const usage = usageOf([
      measurement({
        turns: 2,
        interrupted: 1,
        cost_micro_usd: 400_000,
        cost_reports: 2,
        tokens: tokens(100),
        token_reports: 1,
        advisor: helper("measured", {
          reports: 1,
          calls: 1,
          tokens: tokens(200),
          models: [{ model: "claude-opus-5-5", calls: 1, tokens: null }],
          cost_micro_usd: 130_000,
        }),
        subagent: helper("measured", { reports: 2 }),
      }),
    ]);
    expect(coverageText(usage)).toBe(
      "Cost reports: 2 of 3 · Token reports: 1 of 2",
    );
    expect(measuredCost(usage.cost, usage)).toBe("$0.40 (partial)");
    expect(measuredTokens(usage.tokens, usage)).toBe("100 (partial)");
    expect(helperText(usage.advisor, usage.turns)).toBe(
      "1 call · 200 tokens · claude-opus-5-5 ×1 · $0.13 own cost · 1 of 2 reports",
    );
    expect(helperText(usage.subagent, usage.turns, "request")).toBe(
      "0 requests · 0 tokens · 2 of 2 reports",
    );
  });

  it("adds up the model calls of the turns that reported them, and none is unavailable, not 0", () => {
    const usage = usageOf([
      measurement({ turns: 3, model_calls: 7, call_reports: 3 }),
      measurement({ turns: 2, model_calls: 1_200, call_reports: 1 }),
      measurement({ turns: 1 }),
    ]);
    expect(usage.modelCalls).toBe(1_207);
    expect(usage.callReports).toBe(4);
    expect(modelCallsText(usage)).toBe("1,207 (partial)");
    expect(
      modelCallsText(
        usageOf([measurement({ turns: 2, model_calls: 5, call_reports: 2 })]),
      ),
    ).toBe("5");
    expect(modelCallsText(usageOf([measurement({ turns: 2 })]))).toBe(
      "Unavailable",
    );
  });

  it("names the advisor only when stored turns made advisor calls", () => {
    const ruledOut = measurement({
      turns: 2,
      advisor: helper("not_applicable"),
    });
    expect(showsAdvisor(usageOf([ruledOut]))).toBe(false);
    expect(
      showsAdvisor(
        usageOf([measurement({ advisor: helper("measured", { reports: 1 }) })]),
      ),
    ).toBe(false);
    expect(
      showsAdvisor(
        usageOf([
          ruledOut,
          measurement({
            advisor: helper("measured", { reports: 1, calls: 1 }),
          }),
        ]),
      ),
    ).toBe(true);
  });

  it("tells a ruled-out helper from a missing report and keeps unknown parts unknown", () => {
    const omp = usageOf([
      measurement({
        runtime: "omp",
        turns: 3,
        advisor: helper("not_applicable"),
        subagent: helper("not_applicable"),
      }),
    ]);
    expect(helperText(omp.advisor, omp.turns)).toBe("None");
    expect(helperText(omp.subagent, omp.turns, "request")).toBe("None");
    const mixed = usageOf([
      measurement({ turns: 2, advisor: helper("not_applicable") }),
      measurement({
        turns: 3,
        advisor: helper("measured", {
          reports: 1,
          calls: 2,
          tokens: tokens(100),
          models: null,
          cost_micro_usd: null,
        }),
        subagent: helper("measured", {
          reports: 3,
          calls: 3,
          tokens: null,
          models: [
            { model: "claude-haiku-5-5", calls: 1, tokens: null },
            { model: null, calls: 2, tokens: null },
          ],
          cost_micro_usd: null,
        }),
      }),
      measurement({ turns: 1 }),
    ]);
    expect(helperText(mixed.advisor, mixed.turns)).toBe(
      "2 calls · 100 tokens · models unknown · cost not separable · 1 of 4 reports",
    );
    expect(helperText(mixed.subagent, mixed.turns, "request")).toBe(
      "3 requests · tokens unknown · unnamed model ×2, claude-haiku-5-5 ×1 · cost not separable · 3 of 6 reports",
    );
    const none = usageOf([measurement({ turns: 2 })]);
    expect(helperText(none.advisor, none.turns)).toBe("Breakdown unavailable");
    expect(helperText(none.advisor, 0)).toBe("Breakdown unavailable");
  });

  it("keeps a charged interruption visible even without a completed turn", () => {
    const interrupted = measurement({
      turns: 0,
      interrupted: 1,
      cost_reports: 1,
      cost_micro_usd: 300,
    });
    const view = projectCost(TODAY, {
      total: { cost_micro_usd: 300, tokens: tokens(0), turns: 0, workers: 1 },
      measurements: [interrupted],
    });
    expect(isEmptyCost(view)).toBe(false);
    expect(costTiles(view)[0]?.amount).toBe("<$0.01");
    expect(tokensCard(view).total).toBe("Unavailable");
  });

  it("marks missing reviews without turning a measured zero build into missing data", () => {
    const base = projectCost(TODAY);
    const view = projectCost(TODAY, {
      tasks: base.tasks.map((task) => ({
        ...task,
        build_micro_usd: 0,
        review_micro_usd: 0,
        total_micro_usd: 0,
        tokens: tokens(0),
      })),
      measurements: [
        measurement({ phase: "rework", proposal: "P-3", proposal_version: 1 }),
        measurement({
          role: "reviewer",
          worker: "reviewer-1",
          phase: "review",
          proposal: "P-3",
          proposal_version: 2,
          cost_micro_usd: null,
          token_reports: 0,
        }),
      ],
    });
    expect(taskRows(view, 1).rows[0]).toMatchObject({
      build: "$0.00",
      review: "Unavailable",
      total: "$0.00 (partial)",
      tokens: "0 (partial)",
    });
    expect(workerRows(view)[1]).toMatchObject({
      cost: "Unavailable",
      tokens: "Unavailable",
      output: "Unavailable",
    });
    expect(costTiles(view)[2]?.detail).not.toContain("%");
    const bar = costChart(view, "today", NOW).bars[0];
    if (!bar) throw new Error("Missing first hour");
    expect(barLabel(bar, usageOf(view.measurements))).toContain(
      "No reported cost · No reported tokens",
    );
  });

  it("takes each task amount's report counts from the same part the daemon summed it from", () => {
    const section = taskCostSection(
      taskCost({
        review_micro_usd: 0,
        total_micro_usd: 4_000_000,
        measurements: [
          measurement({ turns: 14, cost_micro_usd: 4_000_000 }),
          measurement({
            worker: "web-worker",
            part: "review",
            proposal: "P-3",
            cost_micro_usd: null,
          }),
        ],
        workers: [
          {
            name: "web-worker",
            role: "task_worker",
            part: "build",
            model: "claude-sonnet-5",
            proposals: [],
            turns: 14,
            cost_micro_usd: 4_000_000,
            tokens: tokens(0),
          },
          {
            name: "web-worker",
            role: "task_worker",
            part: "review",
            model: "claude-sonnet-5",
            proposals: ["P-3"],
            turns: 1,
            cost_micro_usd: 0,
            tokens: tokens(0),
          },
        ],
      }),
    );
    expect(section.build).toBe("$4.00");
    expect(section.review).toBe("Unavailable");
    expect(section.total).toBe("$4.00 (partial)");
    expect(section.rows.map((row) => row.amount)).toEqual([
      "$4.00",
      "Unavailable",
    ]);
    const view = projectCost(TODAY, {
      measurements: [
        measurement({ cost_micro_usd: 4_000_000 }),
        measurement({ part: "review", proposal: "P-3", cost_micro_usd: null }),
      ],
    });
    expect(taskRows(view, 1).rows[0]).toMatchObject({
      build: "$4.00",
      review: "Unavailable",
    });
  });

  it("adds the goal versions of a goal and a milestone into one row and counts each turn once per grouping", () => {
    const entries = [
      measurement({ goal_version: 2, cost_micro_usd: 700_000 }),
      measurement({ goal_version: 3, cost_micro_usd: 300_000 }),
      measurement({ milestone: "MS-6", cost_micro_usd: 100_000 }),
    ];
    expect(usageRows("demo", entries, "Goal")).toMatchObject([
      { label: "G-2", usage: { cost: 1_100_000 } },
    ]);
    expect(usageRows("demo", entries, "Milestone")).toMatchObject([
      {
        label: "G-2 · MS-5",
        href: "/p/demo/milestones/MS-5",
        usage: { cost: 1_000_000, turns: 2 },
      },
      {
        label: "G-2 · MS-6",
        href: "/p/demo/milestones/MS-6",
        usage: { cost: 100_000, turns: 1 },
      },
    ]);
    const { measurements } = projectCost(TODAY);
    expect(usageRows("demo", measurements, "Goal")).toMatchObject([
      { label: "G-2", usage: { cost: 7_500_000 } },
      { label: "Shared", usage: { cost: 2_000_000 } },
      { label: "Unattributed", usage: { cost: 500_000 } },
    ]);
    expect(
      usageRows("demo", measurements, "Phase").map((row) => row.label),
    ).toEqual(["Build", "Rework", "Shared", "Review", "Unknown phase"]);
  });

  it("splits usage by the login that ran it, never by the current selection", () => {
    const DAY = 24 * 60 * 60 * 1000;
    const added = Date.UTC(2026, 9, 1);
    const rows = [
      measurement({ cost_micro_usd: 1_000_000 }),
      measurement({
        cost_micro_usd: 3_000_000,
        account: "work-a",
        account_added_at: added,
      }),
      measurement({
        cost_micro_usd: 500_000,
        runtime: "omp",
        model: "openai-codex/gpt-6.4",
        account: "work-a",
        account_added_at: added,
        provider: "openai-codex",
      }),
      measurement({
        cost_micro_usd: 2_000_000,
        account: "work-a",
        account_added_at: added + DAY,
      }),
      measurement({
        cost_micro_usd: 100_000,
        runtime: null,
        account: null,
        account_added_at: null,
        provider: null,
      }),
    ];
    expect(
      usageRows("demo", rows, "Account").map((row) => [
        row.label,
        row.usage.cost,
      ]),
    ).toEqual([
      ["work-a (added 2026-10-01 00:00 UTC) · Claude Code", 3_000_000],
      ["work-a (added 2026-10-02 00:00 UTC) · Claude Code", 2_000_000],
      ["default · Claude Code", 1_000_000],
      ["work-a (added 2026-10-01 00:00 UTC) · omp on openai-codex", 500_000],
      ["No recorded login", 100_000],
    ]);
    expect(
      loginLabel(
        measurement({ runtime: "omp", account: "default", provider: null }),
      ),
    ).toBe("default · omp on an unknown provider");
  });
});

describe("project cost", () => {
  const cost = {
    all_time_micro_usd: 12_340_000,
    today_micro_usd: 1_200_000,
    week_micro_usd: 5_670_000,
    all_time_tokens: 1_234_000,
    all_time_reported: true,
    today_reported: true,
    week_reported: true,
  };
  const project = (all: number | null): ProjectSummary => ({
    slug: "web",
    name: "web",
    root: "/home/ana/web",
    available: all !== null,
    last_used_at: 0,
    removed_at: null,
    folder: "present",
    overview:
      all === null
        ? null
        : {
            counts: { backlog: 0, todo: 0, in_progress: 0, review: 0, done: 0 },
            agents: [],
            head: null,
            last_change_at: null,
            attention: [],
            paused_since: null,
            paused_by: null,
            cost: { ...cost, all_time_micro_usd: all },
          },
  });

  it("shows the total with today and the week under it", () => {
    expect(projectCostLines(project(12_340_000).overview)).toEqual({
      total: "$12.34",
      recent: "today $1.20 · 7 days $5.67",
      tokens: "1.2M tokens",
    });
    expect(projectCostLines(null)).toBeNull();
  });

  it("shows a range whose turns reported no cost as unavailable, not $0.00", () => {
    const unreported = project(0);
    if (unreported.overview === null) throw new Error("expected an overview");
    unreported.overview.cost = {
      ...unreported.overview.cost,
      all_time_reported: false,
      today_micro_usd: 0,
      today_reported: false,
    };
    expect(projectCostLines(unreported.overview)).toEqual({
      total: "Unavailable",
      recent: "today Unavailable · 7 days $5.67",
      tokens: "1.2M tokens",
    });
    expect(allProjectsCost([unreported])).toEqual({
      cost: "Unavailable",
      tokens: "1.2M tokens",
    });
    expect(allProjectsCost([unreported, project(2_500_000)])).toEqual({
      cost: "$2.50 (partial)",
      tokens: "2.5M tokens",
    });
  });

  it("adds up the projects the list could read", () => {
    expect(
      allProjectsCost([project(1_000_000), project(null), project(2_500_000)]),
    ).toEqual({ cost: "$3.50", tokens: "2.5M tokens" });
    expect(allProjectsCost([])).toEqual({ cost: "$0.00", tokens: "0 tokens" });
    expect(allProjectsCost([project(null)])).toEqual({
      cost: "Unavailable",
      tokens: "0 tokens",
    });
  });
});

describe("attribution and rework", () => {
  it("shows that goals, shared and unattributed work add up to the total", () => {
    const view = projectCost(0);
    const usage = usageOf(view.measurements);
    expect(attributionText(view, usage)).toBe(
      "Goals $7.50 + shared $2.00 + unattributed $0.50 = $10.00",
    );
    const unreported = usageOf(
      view.measurements.map((row) => ({ ...row, cost_reports: 0 })),
    );
    expect(attributionText(view, unreported)).toBe(
      "Goal attribution unavailable",
    );
    const partial = usageOf(
      view.measurements.map((row, index) =>
        index === 0 ? { ...row, cost_reports: 0 } : row,
      ),
    );
    expect(attributionText(view, partial)).toBe(
      "Goals $7.50 + shared $2.00 + unattributed $0.50 = $10.00 (partial)",
    );
  });

  it("splits rework by its cause and review by the version it reviewed", () => {
    const rows = [
      measurement({
        phase: "rework",
        rework_cause: "checks",
        cost_micro_usd: 3,
      }),
      measurement({ phase: "rework", rework_cause: null, cost_micro_usd: 1 }),
      measurement({
        phase: "review",
        review_kind: "conflict_only",
        cost_micro_usd: 2,
      }),
      measurement({ phase: "review", review_kind: null }),
      measurement({ phase: "build", cost_micro_usd: 4 }),
    ];
    expect(rows.map(reworkLabel)).toEqual([
      "Rework · checks failed",
      "Rework · cause not recorded",
      "Review · conflict only",
      "Review · version not recorded",
      "Build",
    ]);
    expect(
      reworkLabel(measurement({ phase: "rework", rework_cause: "both" })),
    ).toBe("Rework · changes and checks");
    expect(
      reworkLabel(measurement({ phase: "review", review_kind: "initial" })),
    ).toBe("Review · first version");
    expect(
      usageRows("demo", rows, "Rework").map((row) => [
        row.label,
        row.usage.cost,
      ]),
    ).toEqual([
      ["Build", 4],
      ["Rework · checks failed", 3],
      ["Review · conflict only", 2],
      ["Rework · cause not recorded", 1],
      ["Review · version not recorded", 0],
    ]);
    expect(fixesText(1)).toBe("Reviewer fixes made 1 version.");
  });

  it("sums a goal's cost and keeps unknown amounts unknown", () => {
    const view = goalCost();
    const summary = goalCostSummary(view, usageOf(view.measurements));
    expect(summary).toEqual({
      empty: false,
      total: "$6.00",
      owned: "$5.50",
      unattributed: "$0.50",
      rework: "Rework $1.20 · 20% of the goal",
      unattributedTasks: [{ task: "T-9", title: "Old work", amount: "$0.50" }],
    });
    const unreported = view.measurements.map((row) => ({
      ...row,
      cost_micro_usd: null,
      cost_reports: 0,
    }));
    const unknown = goalCostSummary(view, usageOf(unreported));
    expect(unknown.total).toBe("Unavailable");
    expect(unknown.owned).toBe("Unavailable");
    expect(unknown.rework).toBe("Rework unavailable");
    expect(unknown.unattributedTasks[0]?.amount).toBe("Unavailable");
    expect(
      goalCostSummary(goalCost({ measurements: [] }), usageOf([])).empty,
    ).toBe(true);
  });
});
