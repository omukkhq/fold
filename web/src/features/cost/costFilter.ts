import type { ProjectCost, TokenCounts } from "@/api/cost";
import type { WorkerRole } from "@/api/workers";
import type { CostFilter } from "@/features/workers/search";
import { projectPath, withQuery } from "@/routes/paths";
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
    filter.account !== undefined ||
    filter.goal !== undefined ||
    filter.task !== undefined
  );
}

/** The cost by time splits only by role, so any other filter leaves it without a matching series. */
export function chartFollowsFilter(filter: CostFilter): boolean {
  return (
    filter.area === undefined &&
    filter.model === undefined &&
    filter.account === undefined &&
    filter.goal === undefined &&
    filter.task === undefined
  );
}

/** The context of a role's turns splits by nothing but the role. */
export function contextFollowsFilter(filter: CostFilter): boolean {
  return chartFollowsFilter(filter);
}

function matches(row: Measurement, filter: CostFilter): boolean {
  return (
    (filter.role === undefined || row.role === filter.role) &&
    (filter.area === undefined || row.area === filter.area) &&
    (filter.model === undefined || row.model === filter.model) &&
    (filter.account === undefined || row.account === filter.account) &&
    // A shared turn names no owner, as in the goal's own cost.
    (filter.goal === undefined ||
      (row.goal === filter.goal && row.phase !== "shared")) &&
    (filter.task === undefined || row.task === filter.task)
  );
}

export interface CostFilterOptions {
  roles: WorkerRole[];
  areas: string[];
  models: string[];
  accounts: string[];
  goals: string[];
  /** The tasks by id, each with its title when the range names one. */
  tasks: { value: string; label: string }[];
}

function sorted(values: Iterable<string | null>, chosen?: string): string[] {
  const set = new Set<string>();
  for (const value of values) if (value !== null) set.add(value);
  if (chosen !== undefined) set.add(chosen);
  // Numeric, so `T-3` comes before `T-12`.
  return Array.from(set).sort((a, b) =>
    a.localeCompare(b, undefined, { numeric: true }),
  );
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
  tasks: readonly { task: string; title: string }[] = [],
): CostFilterOptions {
  const titles = new Map(tasks.map((entry) => [entry.task, entry.title]));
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
    goals: sorted(
      rows.map((row) => row.goal),
      filter.goal,
    ),
    tasks: sorted(
      rows.map((row) => row.task),
      filter.task,
    ).map((task) => {
      const title = titles.get(task);
      return { value: task, label: title ? `${task} · ${title}` : task };
    }),
  };
}

/** `Role: Reviewers · Account: work-a`: the filters in force, in words. */
export function filterText(filter: CostFilter): string {
  return [
    ...(filter.role === undefined ? [] : [`Role: ${roleRowName(filter.role)}`]),
    ...(filter.area === undefined ? [] : [`Area: ${filter.area}`]),
    ...(filter.model === undefined ? [] : [`Model: ${filter.model}`]),
    ...(filter.account === undefined ? [] : [`Account: ${filter.account}`]),
    ...(filter.goal === undefined ? [] : [`Goal: ${filter.goal}`]),
    ...(filter.task === undefined ? [] : [`Task: ${filter.task}`]),
  ].join(" · ");
}

/** What a filter covers: the totals, breakdowns, tasks and workers count only the matching turns, while Usage by login follows only the account filter and the experiments none. A turn names its goal only through the milestone that owns it, so the goal's tasks without a recorded owner, which the goal's own cost counts, stay out. */
export function filterNote(filter: CostFilter): string {
  const goal =
    filter.goal === undefined
      ? ""
      : ` The goal filter counts only the turns that a milestone of ${filter.goal} owns. The goal page also counts its tasks without a recorded owner.`;
  return `Filtered by ${filterText(filter)}. Totals, breakdowns, tasks and workers count only the matching turns.${goal} Usage by login follows only the account filter, and experiments follow none.`;
}

/** The reviewer fix versions are a count of the whole range, not of turns, so a filtered view leaves them out. */
export function reviewerFixes(
  view: ProjectCost,
  filter: CostFilter,
): number | undefined {
  return isFilteredCost(filter) ? undefined : view.rework.reviewer_fix_versions;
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
 * The cost view of only the turns the filter keeps, summed from the same per-turn measurements that the daemon's totals come from, so a filtered view is one calculation with the whole view. The chart's slots and the context follow only a role filter, since neither splits further; the rework view stays the range's. Without a filter, the view as it is.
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

/** Agents → Cost filtered to one goal's turns, where its spending sits beside the project's over a range. The goal's own Cost tab stays the place for its whole accounting: what it owns, what its tasks spent without an owner, and its rework. */
export function goalCostHref(slug: string, goal: string): string {
  return withQuery(projectPath(slug, "agents"), { tab: "cost", goal });
}
