import type { GoalCost, ProjectCost, TaskCost, TokenCounts } from "@/api/cost";
import type { ProjectOverview, ProjectSummary } from "@/api/projects";
import type { WorkerRole } from "@/api/workers";
import {
  addDays,
  dayText,
  hourOfDay,
  hourText,
  localDayStart,
  weekdayText,
} from "@/format/days";
import { costText } from "@/features/workers/team";
import {
  type Coverage,
  projectCoverage,
  reportCount,
  type Usage,
  usageBy,
  usageOf,
} from "./measurements";

export { costText };

/** The ranges of the cost view, as the URL names them. */
export type CostRange = "today" | "week" | "all";

export const COST_RANGES: readonly { value: CostRange; label: string }[] = [
  { value: "today", label: "Today" },
  { value: "week", label: "Last 7 days" },
  { value: "all", label: "All time" },
];

export function isCostRange(value: unknown): value is CostRange {
  return value === "today" || value === "week" || value === "all";
}

/** The start of the range in UTC milliseconds: the viewer's local midnight today, local midnight six days ago, or `null` for all time. */
export function rangeSince(range: CostRange, now: number): number | null {
  switch (range) {
    case "today":
      return localDayStart(now);
    case "week":
      return addDays(localDayStart(now), -6);
    default:
      return null;
  }
}

function plural(count: number, noun: string): string {
  return `${String(count)} ${noun}${count === 1 ? "" : "s"}`;
}

/** `40%` of `total`; nothing spent is 0%. */
export function shareText(part: number, total: number): string {
  if (total === 0) return "0%";
  return `${String(Math.round((part / total) * 100))}%`;
}

/** `980`, `64.5k`, `1.2M`, `2.01B` or `1.25T` tokens: thousands and millions with one decimal, billions and trillions with two. A count that rounds up to 1000 of a unit shows in the next unit, so no text reads `1000.0M`. */
export function tokensText(count: number): string {
  // A count that is not a number, such as one a reply left out, cannot become a BigInt.
  if (!Number.isFinite(count) || count < 1000) return String(count);
  // Whole-number arithmetic, as the CLI's, so a count on a rounding edge gives the same text in both.
  const total = BigInt(Math.round(count));
  const rounded = (unit: bigint, parts: bigint) =>
    (total * parts + unit / 2n) / unit;
  const text = (value: bigint, parts: bigint, suffix: string) => {
    const decimals = String(value % parts).padStart(parts === 10n ? 1 : 2, "0");
    return `${String(value / parts)}.${decimals}${suffix}`;
  };
  const thousands = rounded(1_000n, 10n);
  if (thousands < 10_000n) return text(thousands, 10n, "k");
  const millions = rounded(1_000_000n, 10n);
  if (millions < 10_000n) return text(millions, 10n, "M");
  const billions = rounded(1_000_000_000n, 100n);
  if (billions < 100_000n) return text(billions, 100n, "B");
  return text(rounded(1_000_000_000_000n, 100n), 100n, "T");
}

function reportedCost(value: number): string {
  return value > 0 && value < 10_000 ? "<$0.01" : costText(value);
}

/** No work, no report and a report of zero are three different states. */
export function measuredCost(
  value: number,
  usage: Coverage | undefined,
): string {
  if (!usage) return NO_VALUE;
  if (usage.costReports === 0) return "Unavailable";
  const amount = reportedCost(value);
  return usage.costReports < usage.turns + usage.interrupted
    ? `${amount} (partial)`
    : amount;
}

export function measuredTokens(
  value: number,
  usage: Coverage | undefined,
): string {
  if (!usage || usage.tokenReports === 0) return "Unavailable";
  const amount = tokensText(value);
  return usage.tokenReports < usage.turns ? `${amount} (partial)` : amount;
}

/** The requests of the workers' own models, partial when some turns did not report them; unavailable, never 0, when no turn did. */
export function modelCallsText(
  usage: Pick<Usage, "modelCalls" | "callReports" | "turns">,
): string {
  if (usage.callReports === 0) return "Unavailable";
  const amount = usage.modelCalls.toLocaleString("en-US");
  return usage.callReports < usage.turns ? `${amount} (partial)` : amount;
}

/** `claude-opus-5-5 ×2, unnamed model ×1`: the calls by model, the most first. */
function modelsText(models: Map<string, number>): string {
  return Array.from(models)
    .sort(([a, x], [b, y]) => y - x || a.localeCompare(b))
    .map(([model, calls]) => `${model || "unnamed model"} ×${String(calls)}`)
    .join(", ");
}

/** Whether the cost view names the advisor: only when stored turns made advisor calls. fold gives no worker an advisor and records no advisor call for a new turn, so only stored turns that hold advisor calls show it, to explain their part of the cost. */
export function showsAdvisor(usage: Pick<Usage, "advisor">): boolean {
  return usage.advisor.calls > 0;
}

/** A helper's line: none when every turn's runtime or launch runs without it, unavailable without a measured turn, else its calls, tokens, models, own cost and coverage. Unknown tokens and dollars read as unknown, never as zero. */
export function helperText(
  helper: Usage["advisor"],
  turns: number,
  noun: "call" | "request" = "call",
): string {
  const applicable = turns - helper.notApplicable;
  if (turns > 0 && applicable <= 0) return "None";
  if (helper.reports === 0) return "Breakdown unavailable";
  const parts = [
    plural(helper.calls, noun),
    helper.tokens === null
      ? "tokens unknown"
      : `${tokensText(helper.tokens)} tokens`,
  ];
  if (helper.calls > 0) {
    if (helper.models === null) parts.push("models unknown");
    else if (helper.models.size > 0) parts.push(modelsText(helper.models));
    parts.push(
      helper.cost === null
        ? "cost not separable"
        : `${reportedCost(helper.cost)} own cost`,
    );
  }
  parts.push(`${reportCount(helper.reports, applicable)} reports`);
  return parts.join(" · ");
}

function tokensLine(tokens: TokenCounts, usage: Coverage): string[] {
  if (usage.tokenReports === 0) return ["Tokens unavailable"];
  return [
    `${measuredTokens(tokens.total, usage)} tokens`,
    `${tokensText(tokens.output)} output`,
  ];
}

const NO_TOKENS: TokenCounts = {
  input: 0,
  output: 0,
  cache_read: 0,
  cache_write: 0,
  total: 0,
};

function addTokens(a: TokenCounts, b: TokenCounts): TokenCounts {
  return {
    input: a.input + b.input,
    output: a.output + b.output,
    cache_read: a.cache_read + b.cache_read,
    cache_write: a.cache_write + b.cache_write,
    total: a.total + b.total,
  };
}

/** The part of `max` a bar fills, from 0 to 1. */
function fraction(part: number, max: number): number {
  return max === 0 ? 0 : part / max;
}

export interface CostTile {
  label: string;
  amount: string;
  detail: string;
  /** Its tokens and their output, such as `1.2M tokens` and `98.0k output`. */
  tokens: string[];
}

/** The tile's hover text: its token counts, which the Tokens card splits further. */
export function tileHoverText(tile: CostTile): string {
  return tile.tokens.join(" · ");
}

/** The four totals: everything, then the task workers, the reviews (the review lead and the reviewers) and the leads (the area leads and the supervised main agent), each with its share and its workers. */
export function costTiles(
  view: ProjectCost,
  coverage = projectCoverage(view.measurements),
): CostTile[] {
  const total = view.total.cost_micro_usd;
  const usage = coverage.total;
  const showShare = usage.costReports === usage.turns + usage.interrupted;
  const part = (label: string, roles: readonly WorkerRole[]): CostTile => {
    let cost = 0;
    let workers = 0;
    let tokens = NO_TOKENS;
    const reports = {
      turns: 0,
      interrupted: 0,
      costReports: 0,
      tokenReports: 0,
    };
    for (const entry of view.by_role) {
      if (!roles.includes(entry.role)) continue;
      cost += entry.cost_micro_usd;
      workers += entry.workers;
      tokens = addTokens(tokens, entry.tokens);
      const role = coverage.roles.get(entry.role);
      if (role) {
        reports.turns += role.turns;
        reports.interrupted += role.interrupted;
        reports.costReports += role.costReports;
        reports.tokenReports += role.tokenReports;
      }
    }
    const share = showShare ? `${shareText(cost, total)} · ` : "";
    return {
      label,
      amount: workers === 0 ? NO_VALUE : measuredCost(cost, reports),
      detail: `${share}${plural(workers, "worker")}`,
      tokens: tokensLine(tokens, reports),
    };
  };
  return [
    {
      label: "Total",
      amount: measuredCost(total, usage),
      detail:
        view.first_turn_at === null
          ? "no turns yet"
          : `since ${dayText(view.first_turn_at)} · ${plural(view.total.turns, "turn")}`,
      tokens: tokensLine(view.total.tokens, usage),
    },
    part("Task workers", ["task_worker"]),
    part("Reviews", ["review_lead", "reviewer"]),
    part("Leads", ["area_lead", "main"]),
  ];
}

const ROLE_ROWS: Record<WorkerRole, string> = {
  area_lead: "Area leads",
  review_lead: "Review lead",
  task_worker: "Task workers",
  reviewer: "Reviewers",
  main: "Main agent",
};

/** Every role a turn can have, in the order the chart's tooltip lists them. */
export const CHART_ROLES: readonly WorkerRole[] = [
  "task_worker",
  "reviewer",
  "review_lead",
  "area_lead",
  "main",
];

export function roleRowName(role: WorkerRole): string {
  return ROLE_ROWS[role];
}

/** What the chart's bars measure. */
export type ChartMeasure = "cost" | "tokens";

export const CHART_MEASURES: readonly { value: ChartMeasure; label: string }[] =
  [
    { value: "cost", label: "Cost" },
    { value: "tokens", label: "Tokens" },
  ];

export interface CostBar {
  /** The start of the bar's hour or day, in UTC milliseconds. */
  start: number;
  /** The short tick under the bar. */
  tick: string;
  /** The tick on a phone, where a day is its number alone. */
  narrowTick: string;
  /** The bar's hour or day in words, for its tooltip. */
  title: string;
  cost: number;
  tokens: number;
  /** Each role with a turn in the bar, in [`CHART_ROLES`] order. */
  roles: { role: WorkerRole; cost: number; tokens: number }[];
  /** The part of the tallest bar of the measure this one fills, from 0 to 1. */
  height: number;
}

/** Slots have no report counts of their own. Never claim that a zero in a partially covered range is a measured zero. */
export function barAmounts(
  part: Pick<CostBar, "cost" | "tokens">,
  usage: Usage,
): string {
  const cost =
    part.cost === 0 && usage.costReports < usage.turns + usage.interrupted
      ? "No reported cost"
      : reportedCost(part.cost);
  const tokens =
    part.tokens === 0 &&
    (usage.tokenReports === 0 || usage.tokenReports < usage.turns)
      ? "No reported tokens"
      : `${tokensText(part.tokens)} tokens`;
  return `${cost} · ${tokens}`;
}

export function barLabel(bar: CostBar, usage: Usage): string {
  return `${bar.title}: ${barAmounts(bar, usage)}`;
}

export interface CostChart {
  title: string;
  bars: CostBar[];
  /** The value axis the bars stand on; each bar's height is a part of its top. */
  axis: ChartAxis;
}

export interface AxisTick {
  label: string;
  /** Where the tick sits, from 0 at the base to 1 at the top. */
  at: number;
}

export interface ChartAxis {
  top: number;
  ticks: AxisTick[];
}

/** The steps between the base of the value axis and its top. */
const AXIS_STEPS = 4;

/** The smallest step each measure labels apart: a cent, which is 10,000 millionths of a dollar, or one token. */
const MIN_STEP: Record<ChartMeasure, number> = { cost: 10_000, tokens: 1 };

/** The amount a label of `value` shows exactly: cents for a cost; one token below a thousand, a tenth of a thousand below a million, and a tenth of a million above. */
function labelResolution(value: number, measure: ChartMeasure): number {
  if (measure === "cost") return MIN_STEP.cost;
  if (value < 1000) return 1;
  if (value < 1_000_000) return 100;
  return 100_000;
}

/** Whether every tick of a step of `step` has a label that names its value exactly, so `$0.025` never reads `$0.03`. */
function labelsExactly(step: number, measure: ChartMeasure): boolean {
  return Array.from(
    { length: AXIS_STEPS + 1 },
    (_, index) => step * index,
  ).every((value) => Number.isInteger(value / labelResolution(value, measure)));
}

/** A value axis of round steps (1, 2, 2.5 or 5 times a power of ten, each tick labelled exactly) whose top is at or above `max`; an empty chart has its base only. */
export function chartAxis(max: number, measure: ChartMeasure): ChartAxis {
  const label = (value: number) =>
    measure === "cost" ? costText(value) : tokensText(value);
  if (max <= 0) {
    return { top: 0, ticks: [{ label: label(0), at: 0 }] };
  }
  const raw = max / AXIS_STEPS;
  const power = 10 ** Math.floor(Math.log10(raw));
  const round = [1, 2, 2.5, 5]
    .map((factor) => factor * power)
    .filter((candidate) => labelsExactly(candidate, measure));
  const step = Math.max(
    round.find((candidate) => candidate >= raw) ?? 10 * power,
    MIN_STEP[measure],
  );
  return {
    top: step * AXIS_STEPS,
    ticks: Array.from({ length: AXIS_STEPS + 1 }, (_, index) => ({
      label: label(step * index),
      at: index / AXIS_STEPS,
    })),
  };
}

/** The most days a chart draws a bar for each; a longer range draws a bar for each week. */
const MAX_DAY_BARS = 92;

/** The starts of the chart's bars: the hours of today, the seven days of the week, or every day (or week) from the first turn to today, and at least the last seven days. */
function binStarts(
  range: CostRange,
  now: number,
  first: number | null,
): { starts: number[]; unit: "hour" | "day" | "week" } {
  const today = localDayStart(now);
  if (range === "today") {
    return {
      starts: Array.from({ length: 24 }, (_, hour) => hourOfDay(today, hour)),
      unit: "hour",
    };
  }
  const week = addDays(today, -6);
  const firstDay =
    range === "week" || first === null
      ? week
      : Math.min(localDayStart(first), week);
  const days: number[] = [];
  for (let day = firstDay; day <= today; day = addDays(day, 1)) {
    days.push(day);
  }
  if (days.length <= MAX_DAY_BARS) {
    return { starts: days, unit: "day" };
  }
  return {
    starts: days.filter((_, index) => index % 7 === 0),
    unit: "week",
  };
}

interface Sum {
  cost: number;
  tokens: number;
}

/** The cost or the tokens by hour (today) or by day, split by role, in the viewer's own hours and days. A slot belongs to the last bar that starts at or before it. */
export function costChart(
  view: ProjectCost,
  range: CostRange,
  now: number,
  measure: ChartMeasure = "cost",
): CostChart {
  const { starts, unit } = binStarts(range, now, view.first_turn_at);
  const sums = starts.map(() => new Map<WorkerRole, Sum>());
  for (const slot of view.slots) {
    let index = -1;
    for (let at = 0; at < starts.length; at += 1) {
      if ((starts[at] ?? Infinity) <= slot.start) index = at;
    }
    const bin = sums[index];
    if (bin) {
      const known = bin.get(slot.role) ?? { cost: 0, tokens: 0 };
      bin.set(slot.role, {
        cost: known.cost + slot.cost_micro_usd,
        tokens: known.tokens + slot.tokens,
      });
    }
  }
  const totals = sums.map((bin) =>
    [...bin.values()].reduce(
      (sum, part) => ({
        cost: sum.cost + part.cost,
        tokens: sum.tokens + part.tokens,
      }),
      { cost: 0, tokens: 0 },
    ),
  );
  const axis = chartAxis(
    Math.max(0, ...totals.map((total) => total[measure])),
    measure,
  );
  const bars = starts.map((start, index) => {
    const bin = sums[index] ?? new Map<WorkerRole, Sum>();
    const total = totals[index] ?? { cost: 0, tokens: 0 };
    return {
      start,
      tick:
        unit === "hour"
          ? hourText(start).slice(0, 2)
          : unit === "day" && range === "week"
            ? weekdayText(start)
            : dayText(start),
      narrowTick:
        unit === "hour"
          ? hourText(start).slice(0, 2)
          : unit === "day" && range === "week"
            ? weekdayText(start)
            : String(new Date(start).getDate()),
      title:
        unit === "hour"
          ? `${hourText(start)} today`
          : unit === "week"
            ? `Week of ${dayText(start)}`
            : `${weekdayText(start)} ${dayText(start)}`,
      cost: total.cost,
      tokens: total.tokens,
      roles: CHART_ROLES.flatMap((role) => {
        const part = bin.get(role);
        return part ? [{ role, cost: part.cost, tokens: part.tokens }] : [];
      }),
      height: fraction(total[measure], axis.top),
    };
  });
  const what = measure === "cost" ? "Cost" : "Tokens";
  return {
    title: `${what} by ${unit}`,
    bars,
    axis,
  };
}

/** Which ticks the chart prints: every third hour, every day of a week, and about eight ticks of a longer range. */
export function showsTick(index: number, count: number): boolean {
  if (count <= 7) return true;
  if (count === 24) return index % 3 === 0;
  return index % Math.ceil(count / 8) === 0;
}

export interface BreakdownRow {
  key: string;
  name: string;
  count: string;
  amount: string;
  /** The part of the largest row this one fills, from 0 to 1. */
  fill: number;
}

function rows<T extends { cost_micro_usd: number }>(
  entries: readonly T[],
  reports: Map<string, Coverage>,
  describe: (entry: T) => { key: string; name: string; count: string },
): BreakdownRow[] {
  const max = Math.max(0, ...entries.map((entry) => entry.cost_micro_usd));
  return entries.map((entry) => {
    const row = describe(entry);
    return {
      ...row,
      amount: measuredCost(entry.cost_micro_usd, reports.get(row.key)),
      fill: fraction(entry.cost_micro_usd, max),
    };
  });
}

/** A role can have only interruptions, which still count towards cost. */
export function roleRows(
  view: ProjectCost,
  reports = projectCoverage(view.measurements).roles,
): BreakdownRow[] {
  return rows(
    view.by_role
      .filter((entry) => reports.has(entry.role))
      .sort((a, b) => b.cost_micro_usd - a.cost_micro_usd),
    reports,
    (entry) => ({
      key: entry.role,
      name: roleRowName(entry.role),
      count: plural(entry.workers, "worker"),
    }),
  );
}

export function areaRows(
  view: ProjectCost,
  reports = projectCoverage(view.measurements).areas,
): BreakdownRow[] {
  return rows(view.by_area, reports, (entry) => ({
    key: entry.area ?? "",
    name: entry.area ?? "Review and main agents (all areas)",
    count: plural(entry.workers, "worker"),
  }));
}

export function modelRows(
  view: ProjectCost,
  reports = projectCoverage(view.measurements).models,
): BreakdownRow[] {
  return rows(view.by_model, reports, (entry) => ({
    key: entry.model ?? "",
    name: entry.model ?? "Unknown model",
    count: plural(entry.turns, "turn"),
  }));
}

/** A cell without a value. */
export const NO_VALUE = "—";

export interface TaskRow {
  task: string;
  title: string;
  area: string;
  build: string;
  review: string;
  total: string;
  tokens: string;
}

/** Each amount takes the report counts of the same part of the task that the daemon summed it from. */
export function taskRows(
  view: ProjectCost,
  limit: number | null,
  { tasks: totals, builds, reviews } = projectCoverage(view.measurements),
): { rows: TaskRow[]; more: number } {
  const shown = limit === null ? view.tasks : view.tasks.slice(0, limit);
  return {
    rows: shown.map((task) => ({
      task: task.task,
      title: task.title,
      area: task.area ?? NO_VALUE,
      build: measuredCost(task.build_micro_usd, builds.get(task.task)),
      review: measuredCost(task.review_micro_usd, reviews.get(task.task)),
      total: measuredCost(task.total_micro_usd, totals.get(task.task)),
      tokens: measuredTokens(task.tokens.total, totals.get(task.task)),
    })),
    more: view.tasks.length - shown.length,
  };
}

export interface WorkerRow {
  name: string;
  role: string;
  area: string;
  model: string;
  turns: string;
  cost: string;
  tokens: string;
  output: string;
  /** The worker has no process now, but its turns stay counted. */
  ended: boolean;
}

const ONE_ROLE: Record<WorkerRole, string> = {
  area_lead: "Area lead",
  review_lead: "Review lead",
  task_worker: "Task worker",
  reviewer: "Reviewer",
  main: "Main agent",
};

export function workerRows(
  view: ProjectCost,
  workers = projectCoverage(view.measurements).workers,
): WorkerRow[] {
  return view.workers.map((worker) => ({
    name: worker.name,
    role: ONE_ROLE[worker.role],
    area: worker.area ?? NO_VALUE,
    model: worker.model ?? NO_VALUE,
    turns: String(worker.turns),
    cost: measuredCost(worker.cost_micro_usd, workers.get(worker.name)),
    tokens: measuredTokens(worker.tokens.total, workers.get(worker.name)),
    output: measuredTokens(worker.tokens.output, workers.get(worker.name)),
    ended: worker.state === "stopped" || worker.state === "failed",
  }));
}

/** The view has no turn in its range. */
export function isEmptyCost(view: ProjectCost): boolean {
  return view.measurements.length === 0;
}

export interface TokenPart {
  key: "cache_read" | "cache_write" | "output" | "input";
  label: string;
  amount: string;
  /** The part of all the tokens this one is, from 0 to 1. */
  fill: number;
}

export interface TokensCard {
  total: string;
  /** Cache reads, cache writes, output and input, in the order the bar draws them. */
  parts: TokenPart[];
  /** How much of the input the prompt cache held, such as `92% of the input came from the prompt cache`; `null` while no token is counted, when the card shows its empty state. */
  cacheLine: string | null;
}

/** The tokens of the range: the total, its four parts and how much of the input came from the prompt cache. The input is everything the model read: the cache reads and writes and the input the cache did not hold. */
export function tokensCard(
  view: ProjectCost,
  usage = usageOf(view.measurements),
): TokensCard {
  const tokens = view.total.tokens;
  const part = (
    key: TokenPart["key"],
    label: string,
    count: number,
  ): TokenPart => ({
    key,
    label,
    amount: tokensText(count),
    fill: fraction(count, tokens.total),
  });
  const read = tokens.cache_read + tokens.cache_write + tokens.input;
  return {
    total: measuredTokens(tokens.total, usage),
    parts: [
      part("cache_read", "Cache read", tokens.cache_read),
      part("cache_write", "Cache write", tokens.cache_write),
      part("output", "Output", tokens.output),
      part("input", "Input", tokens.input),
    ],
    cacheLine:
      usage.tokenReports === 0 || read === 0
        ? null
        : `${shareText(tokens.cache_read, read)} of the input came from the prompt cache`,
  };
}

export interface TaskCostSection {
  total: string;
  /** `1.2M tokens · 1.0M from the cache · 98.0k output`. */
  tokens: string;
  /** A cost share is only meaningful for a complete, positive total. */
  buildPart: number | null;
  build: string;
  review: string;
  rows: { name: string; line: string; amount: string; tokens: string }[];
}

/** The task screen's cost section: the total, the build and review parts and one row per worker, with what it did. */
export function taskCostSection(
  cost: TaskCost,
  usage = usageOf(cost.measurements),
): TaskCostSection {
  const workers = usageBy(
    cost.measurements,
    (row) => `${row.worker}:${row.part}`,
  );
  const parts = usageBy(cost.measurements, (row) => row.part);
  return {
    total: measuredCost(cost.total_micro_usd, usage),
    tokens:
      usage.tokenReports === 0
        ? "Tokens unavailable"
        : `${measuredTokens(cost.tokens.total, usage)} tokens · ${tokensText(cost.tokens.cache_read)} from the cache · ${tokensText(cost.tokens.output)} output`,
    buildPart:
      cost.total_micro_usd > 0 &&
      usage.costReports === usage.turns + usage.interrupted
        ? fraction(cost.build_micro_usd, cost.total_micro_usd)
        : null,
    build: measuredCost(cost.build_micro_usd, parts.get("build")),
    review: measuredCost(cost.review_micro_usd, parts.get("review")),
    rows: cost.workers.map((worker) => {
      const reports = workers.get(`${worker.name}:${worker.part}`);
      const did =
        worker.part === "build"
          ? "built the task"
          : worker.proposals.length > 0
            ? `reviewed ${worker.proposals.join(", ")}`
            : "reviewed";
      return {
        name: worker.name,
        line: [
          ONE_ROLE[worker.role].toLowerCase(),
          worker.model ?? "unknown model",
          plural(worker.turns, "turn"),
          did,
        ].join(" · "),
        amount: measuredCost(worker.cost_micro_usd, reports),
        tokens: reports?.tokenReports
          ? `${measuredTokens(worker.tokens.total, reports)} tokens`
          : "Tokens unavailable",
      };
    }),
  };
}

/** A project card's cost: the total of all time, and today and the last seven days and the tokens of all time under it. An amount whose turns reported no cost is unavailable, never $0.00. */
export function projectCostLines(
  overview: ProjectOverview | null,
): { total: string; recent: string; tokens: string } | null {
  if (overview === null) return null;
  const { cost } = overview;
  const amount = (micro: number, reported: boolean) =>
    reported ? costText(micro) : "Unavailable";
  return {
    total: amount(cost.all_time_micro_usd, cost.all_time_reported),
    recent: `today ${amount(cost.today_micro_usd, cost.today_reported)} · 7 days ${amount(cost.week_micro_usd, cost.week_reported)}`,
    tokens: `${tokensText(cost.all_time_tokens)} tokens`,
  };
}

/** The cost and the tokens of every project whose overview the list read. A project whose turns reported no cost adds nothing; when no listed project's cost is known, as when the list could read none of them, the sum is unavailable. */
export function allProjectsCost(projects: readonly ProjectSummary[]): {
  cost: string;
  tokens: string;
} {
  const read = projects.flatMap((project) =>
    project.overview ? [project.overview.cost] : [],
  );
  const known = read.filter((cost) => cost.all_time_reported);
  const total = known.reduce((sum, cost) => sum + cost.all_time_micro_usd, 0);
  const tokens = read.reduce((sum, cost) => sum + cost.all_time_tokens, 0);
  const partial = known.length < read.length;
  return {
    cost:
      projects.length > 0 && known.length === 0
        ? "Unavailable"
        : partial
          ? `${costText(total)} (partial)`
          : costText(total),
    tokens: `${tokensText(tokens)} tokens`,
  };
}

/** The line that shows the attribution adds up: goals, shared work and unattributed work against the total. Without a cost report the amounts are unknown, not zero. */
export function attributionText(view: ProjectCost, usage: Coverage): string {
  if (usage.costReports === 0) return "Goal attribution unavailable";
  const owned = view.attribution.owned.reduce(
    (sum, row) => sum + row.amount.cost_micro_usd,
    0,
  );
  const { shared, unattributed } = view.attribution;
  const line = `Goals ${costText(owned)} + shared ${costText(shared.cost_micro_usd)} + unattributed ${costText(unattributed.cost_micro_usd)} = ${costText(view.total.cost_micro_usd)}`;
  return usage.costReports < usage.turns + usage.interrupted
    ? `${line} (partial)`
    : line;
}

/** `1 version`: the reviewer fix versions of task work, a count and not a cost. */
export function fixesText(count: number): string {
  return `Reviewer fixes made ${plural(count, "version")}.`;
}

function reworkTotal(split: GoalCost["rework"]["rework"]): number {
  return (
    split.changes.cost_micro_usd +
    split.checks.cost_micro_usd +
    split.both.cost_micro_usd +
    split.unknown.cost_micro_usd
  );
}

/** The goal page's cost section: the total and its parts, the rework share and the goal's tasks without a recorded owner. Unknown stays unknown, never $0. */
export function goalCostSummary(view: GoalCost, usage: Usage) {
  const known = (value: number) =>
    usage.costReports === 0 ? "Unavailable" : reportedCost(value);
  const total = view.total.cost_micro_usd;
  const rework = reworkTotal(view.rework.rework);
  return {
    empty: view.measurements.length === 0,
    total: measuredCost(total, usage),
    owned: known(view.owned_total.cost_micro_usd),
    unattributed: known(view.unattributed_total.cost_micro_usd),
    rework:
      usage.costReports === 0
        ? "Rework unavailable"
        : `Rework ${reportedCost(rework)} · ${shareText(rework, total)} of the goal`,
    unattributedTasks: view.unattributed.map((row) => ({
      task: row.task,
      title: row.title,
      amount: known(row.amount.cost_micro_usd),
    })),
  };
}
