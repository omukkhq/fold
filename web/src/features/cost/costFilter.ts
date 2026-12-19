import type { ProjectCost, TokenCounts } from "@/api/cost";
import type { WorkerRole } from "@/api/workers";
import type { CostFilter } from "@/features/workers/search";
import { roleRowName } from "./cost";

type Measurement = ProjectCost["measurements"][number];
type Amount = ProjectCost["total"];

export type { CostFilter };

/** Whether a filter of the Cost tab is set. */
export function isFilteredCost(filter: CostFilter): boolean {
  return (
    filter.role !== undefined ||
    filter.area !== undefined ||
    filter.model !== undefined ||
    filter.account !== undefined
  );
}

/** The cost by time splits only by role, so a filter of an area, a model or an account leaves it without a matching series. */
export function chartFollowsFilter(filter: CostFilter): boolean {
  return (
    filter.area === undefined &&
    filter.model === undefined &&
    filter.account === undefined
  );
}

/** The context of a role's turns cannot be split by area, model or account. */
export function contextFollowsFilter(filter: CostFilter): boolean {
  return chartFollowsFilter(filter);
}

function matches(row: Measurement, filter: CostFilter): boolean {
  return (
    (filter.role === undefined || row.role === filter.role) &&
    (filter.area === undefined || row.area === filter.area) &&
    (filter.model === undefined || row.model === filter.model) &&
    (filter.account === undefined || row.account === filter.account)
  );
}

export interface CostFilterOptions {
  roles: WorkerRole[];
  areas: string[];
  models: string[];
  accounts: string[];
}

function sorted(values: Iterable<string | null>, chosen?: string): string[] {
  const set = new Set<string>();
  for (const value of values) if (value !== null) set.add(value);
  if (chosen !== undefined) set.add(chosen);
  return Array.from(set).sort((a, b) => a.localeCompare(b));
}

const ROLE_ORDER: readonly WorkerRole[] = [
  "main",
  "area_lead",
  "review_lead",
  "task_worker",
  "reviewer",
];

/** The values each filter can choose: those the range's turns name, and the chosen one even when no turn names it, so the control still shows it. */
export function costFilterOptions(
  rows: readonly Measurement[],
  filter: CostFilter,
): CostFilterOptions {
  const roles = new Set<WorkerRole>(rows.map((row) => row.role));
  if (filter.role !== undefined) roles.add(filter.role);
  return {
    roles: ROLE_ORDER.filter((role) => roles.has(role)),
    areas: sorted(
      rows.map((row) => row.area),
      filter.area,
    ),
    models: sorted(
      rows.map((row) => row.model),
      filter.model,
    ),
    accounts: sorted(
      rows.map((row) => row.account),
      filter.account,
    ),
  };
}

/** `Role: Reviewers · Account: work-a`: the filters in force, in words. */
export function filterText(filter: CostFilter): string {
  return [
    ...(filter.role === undefined ? [] : [`Role: ${roleRowName(filter.role)}`]),
    ...(filter.area === undefined ? [] : [`Area: ${filter.area}`]),
    ...(filter.model === undefined ? [] : [`Model: ${filter.model}`]),
    ...(filter.account === undefined ? [] : [`Account: ${filter.account}`]),
  ].join(" · ");
}

const NO_TOKENS: TokenCounts = {
  cache_read: 0,
  cache_write: 0,
  input: 0,
  output: 0,
  total: 0,
};

function addTokens(a: TokenCounts, b: TokenCounts): TokenCounts {
  return {
    cache_read: a.cache_read + b.cache_read,
    cache_write: a.cache_write + b.cache_write,
    input: a.input + b.input,
    output: a.output + b.output,
    total: a.total + b.total,
  };
}

/** The amount of some turns; an unreported cost adds nothing, as the daemon's totals add only the known ones. */
function amountOf(rows: readonly Measurement[]): Amount {
  let cost = 0;
  let tokens = NO_TOKENS;
  let turns = 0;
  const workers = new Set<string>();
  for (const row of rows) {
    cost += row.cost_micro_usd ?? 0;
    tokens = addTokens(tokens, row.tokens);
    turns += row.turns;
    workers.add(row.worker);
  }
  return { cost_micro_usd: cost, tokens, turns, workers: workers.size };
}

function groupBy<K>(
  rows: readonly Measurement[],
  key: (row: Measurement) => K,
): Map<K, Measurement[]> {
  const groups = new Map<K, Measurement[]>();
  for (const row of rows) {
    const value = key(row);
    const group = groups.get(value);
    if (group) group.push(row);
    else groups.set(value, [row]);
  }
  return groups;
}

function byCost<T extends { cost_micro_usd: number }>(a: T, b: T): number {
  return b.cost_micro_usd - a.cost_micro_usd;
}

/**
 * The cost view of only the turns the filter keeps, summed from the same per-turn measurements that the daemon's totals come from, so a filtered view is one calculation with the whole view. The chart's slots stay only for a role filter, and the context only for a role filter, since neither splits further. Without a filter, the view as it is.
 */
export function filteredCost(
  view: ProjectCost,
  filter: CostFilter,
): ProjectCost {
  if (!isFilteredCost(filter)) return view;
  const rows = view.measurements.filter((row) => matches(row, filter));
  const byWorker = groupBy(rows, (row) => row.worker);
  const byTask = groupBy(
    rows.filter((row) => row.task !== null),
    (row) => row.task ?? "",
  );
  const owned = groupBy(
    rows.filter((row) => row.goal !== null && row.phase !== "shared"),
    (row) =>
      `${row.goal ?? ""}\u0000${String(row.goal_version)}\u0000${row.milestone ?? ""}`,
  );
  const chart = chartFollowsFilter(filter);
  return {
    ...view,
    total: amountOf(rows),
    by_role: view.by_role.map((entry) => {
      const { cost_micro_usd, tokens, turns, workers } = amountOf(
        rows.filter((row) => row.role === entry.role),
      );
      return { role: entry.role, cost_micro_usd, tokens, turns, workers };
    }),
    by_area: Array.from(
      groupBy(rows, (row) => row.area),
      ([area, group]) => ({
        area,
        ...amountOf(group),
      }),
    ).sort(byCost),
    by_model: Array.from(
      groupBy(rows, (row) => row.model),
      ([model, group]) => ({ model, ...amountOf(group) }),
    ).sort(byCost),
    workers: view.workers.flatMap((worker) => {
      const group = byWorker.get(worker.name);
      if (!group) return [];
      const { cost_micro_usd, tokens, turns } = amountOf(group);
      return [{ ...worker, cost_micro_usd, tokens, turns }];
    }),
    tasks: view.tasks
      .flatMap((task) => {
        const group = byTask.get(task.task);
        if (!group) return [];
        const { cost_micro_usd, tokens, turns } = amountOf(group);
        const part = (kind: Measurement["part"]) =>
          amountOf(group.filter((row) => row.part === kind)).cost_micro_usd;
        return [
          {
            ...task,
            build_micro_usd: part("build"),
            review_micro_usd: part("review"),
            total_micro_usd: cost_micro_usd,
            tokens,
            turns,
          },
        ];
      })
      .sort((a, b) => b.total_micro_usd - a.total_micro_usd),
    attribution: {
      owned: Array.from(owned.values(), (group) => {
        const [first] = group;
        return {
          goal: first?.goal ?? "",
          goal_version: first?.goal_version ?? 0,
          milestone: first?.milestone ?? "",
          amount: amountOf(group),
        };
      }),
      shared: amountOf(rows.filter((row) => row.phase === "shared")),
      unattributed: amountOf(
        rows.filter((row) => row.goal === null && row.phase !== "shared"),
      ),
    },
    slots: chart
      ? view.slots.filter(
          (slot) => filter.role === undefined || slot.role === filter.role,
        )
      : [],
    context: view.context.filter(
      (entry) => filter.role === undefined || entry.role === filter.role,
    ),
    measurements: rows,
  };
}
