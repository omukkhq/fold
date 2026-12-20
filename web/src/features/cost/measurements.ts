import type { ProjectCost } from "@/api/cost";
import { detailHref } from "@/features/proposals/view";
import { goalPath, idHref } from "@/routes/paths";

type Measurement = ProjectCost["measurements"][number];

export interface Helper {
  calls: number;
  /** `null` once a measured row saw calls without their tokens, such as a subagent's. */
  tokens: number | null;
  reports: number;
  /** Turns whose runtime or launch rules the helper out. */
  notApplicable: number;
  /** The helper's own dollars; `null` once a measured row's dollars are not separable from its other models. */
  cost: number | null;
  /** Calls by model, an unnamed model under `""`; `null` once a measured row did not name its calls. */
  models: Map<string, number> | null;
}

function emptyHelper(): Helper {
  return {
    calls: 0,
    tokens: 0,
    reports: 0,
    notApplicable: 0,
    cost: 0,
    models: new Map(),
  };
}

function sumOrNull(sum: number | null, part: number | null): number | null {
  return sum === null || part === null ? null : sum + part;
}

/** Adds one measurement's helper report: not applicable and unavailable rows add no report, so the helper's coverage counts only measured turns. */
function addHelper(sum: Helper, helper: Measurement["advisor"], turns: number) {
  switch (helper.status) {
    case "not_applicable":
      sum.notApplicable += turns;
      return;
    case "unavailable":
      return;
    case "measured":
      break;
  }
  sum.reports += helper.reports;
  sum.calls += helper.calls;
  sum.tokens = sumOrNull(sum.tokens, helper.tokens?.total ?? null);
  sum.cost = sumOrNull(sum.cost, helper.cost_micro_usd);
  if (helper.models === null) {
    sum.models = null;
  } else if (sum.models) {
    for (const row of helper.models) {
      const key = row.model ?? "";
      sum.models.set(key, (sum.models.get(key) ?? 0) + row.calls);
    }
  }
}

export interface Coverage {
  turns: number;
  interrupted: number;
  costReports: number;
  tokenReports: number;
}

export interface Usage extends Coverage {
  cost: number;
  tokens: number;
  /** The requests of the workers' own models in the `callReports` turns that reported them. */
  modelCalls: number;
  callReports: number;
  advisor: Helper;
  subagent: Helper;
}

function emptyUsage(): Usage {
  return {
    turns: 0,
    interrupted: 0,
    cost: 0,
    costReports: 0,
    tokens: 0,
    tokenReports: 0,
    modelCalls: 0,
    callReports: 0,
    advisor: emptyHelper(),
    subagent: emptyHelper(),
  };
}

const HELPERS = ["advisor", "subagent"] as const;

function addCoverage(usage: Coverage, row: Measurement) {
  usage.turns += row.turns;
  usage.interrupted += row.interrupted;
  usage.costReports += row.cost_reports;
  usage.tokenReports += row.token_reports;
}

function record(map: Map<string, Coverage>, key: string, row: Measurement) {
  let coverage = map.get(key);
  if (!coverage) {
    coverage = { turns: 0, interrupted: 0, costReports: 0, tokenReports: 0 };
    map.set(key, coverage);
  }
  addCoverage(coverage, row);
}

export interface ProjectCoverage {
  total: Usage;
  roles: Map<string, Coverage>;
  workers: Map<string, Coverage>;
  areas: Map<string, Coverage>;
  models: Map<string, Coverage>;
  tasks: Map<string, Coverage>;
  builds: Map<string, Coverage>;
  reviews: Map<string, Coverage>;
}

/** The daemon already supplies each table's amounts. Index only report counts for the same keys, without rescanning all turns for each table. */
export function projectCoverage(rows: readonly Measurement[]): ProjectCoverage {
  const total = emptyUsage();
  const roles = new Map<string, Coverage>();
  const workers = new Map<string, Coverage>();
  const areas = new Map<string, Coverage>();
  const models = new Map<string, Coverage>();
  const tasks = new Map<string, Coverage>();
  const builds = new Map<string, Coverage>();
  const reviews = new Map<string, Coverage>();
  for (const row of rows) {
    add(total, row);
    record(roles, row.role, row);
    record(workers, row.worker, row);
    record(areas, row.area ?? "", row);
    record(models, row.model ?? "", row);
    if (row.task !== null) {
      record(tasks, row.task, row);
      record(row.part === "review" ? reviews : builds, row.task, row);
    }
  }
  return { total, roles, workers, areas, models, tasks, builds, reviews };
}

/** Each measurement owns its turns. Helper usage describes them, never an extra charge or extra tokens for the executor. */
function add(usage: Usage, row: Measurement) {
  addCoverage(usage, row);
  usage.cost += row.cost_micro_usd ?? 0;
  usage.tokens += row.tokens.total;
  usage.modelCalls += row.model_calls ?? 0;
  usage.callReports += row.call_reports;
  for (const key of HELPERS) addHelper(usage[key], row[key], row.turns);
}

export function usageOf(rows: readonly Measurement[]): Usage {
  const usage = emptyUsage();
  for (const row of rows) add(usage, row);
  return usage;
}

export function usageBy<K>(
  rows: readonly Measurement[],
  keyOf: (row: Measurement) => K,
): Map<K, Usage> {
  const groups = new Map<K, Usage>();
  for (const row of rows) {
    const key = keyOf(row);
    let usage = groups.get(key);
    if (!usage) {
      usage = emptyUsage();
      groups.set(key, usage);
    }
    add(usage, row);
  }
  return groups;
}

export const GROUPS = [
  "Runtime",
  "Account",
  "Phase",
  "Rework",
  "Goal",
  "Milestone",
  "Proposal",
] as const;
export type Group = (typeof GROUPS)[number];

const PHASES: Record<Measurement["phase"], string> = {
  build: "Build",
  review: "Review",
  rework: "Rework",
  shared: "Shared",
  unknown: "Unknown phase",
};

const CAUSES: Record<
  NonNullable<Measurement["rework_cause"]> | "none",
  string
> = {
  changes: "Rework · review asked for changes",
  checks: "Rework · checks failed",
  both: "Rework · changes and checks",
  none: "Rework · cause not recorded",
};

const REVIEWS: Record<
  NonNullable<Measurement["review_kind"]> | "none",
  string
> = {
  initial: "Review · first version",
  revision: "Review · later version",
  conflict_only: "Review · conflict only",
  none: "Review · version not recorded",
};

/** The rework group splits rework by its cause at turn start and review by the version it reviewed; other phases keep their own label. */
export function reworkLabel(row: Measurement): string {
  switch (row.phase) {
    case "rework":
      return CAUSES[row.rework_cause ?? "none"];
    case "review":
      return REVIEWS[row.review_kind ?? "none"];
    default:
      return PHASES[row.phase];
  }
}

/** The login that ran a measurement's turns, as its launch recorded it: the account and the harness, with the provider of an omp login, such as `work-a · omp on openai-codex`. An account that was removed and added again under the same name is another login, so its time of adding tells the two apart. */
export function loginLabel(
  row: Pick<Measurement, "account" | "account_added_at" | "provider"> & {
    runtime: Measurement["runtime"];
  },
): string {
  if (row.account === null) return "No recorded login";
  const harness =
    row.runtime === "omp"
      ? `omp on ${row.provider ?? "an unknown provider"}`
      : "Claude Code";
  const added =
    row.account_added_at === null
      ? ""
      : ` (added ${new Date(row.account_added_at).toISOString().slice(0, 16).replace("T", " ")} UTC)`;
  return `${row.account}${added} · ${harness}`;
}

/** A goal and a milestone each span goal versions, so the work of every version adds into one row. A milestone row links to the milestone, which opens the last goal version that holds it. */
export function usageRows(
  slug: string,
  rows: readonly Measurement[],
  group: Group,
) {
  const links = new Map<string, string>();
  const groups = usageBy(rows, (row) => {
    switch (group) {
      case "Runtime":
        if (row.runtime === null) return "Unknown runtime";
        return row.runtime === "claude" ? "Claude Code" : "omp";
      case "Account":
        return loginLabel(row);
      case "Phase":
        return PHASES[row.phase];
      case "Rework":
        return reworkLabel(row);
      case "Proposal": {
        const { proposal, proposal_version: version } = row;
        if (proposal === null) return "No proposal recorded";
        if (version === null) return `${proposal} · Unknown version`;
        const label = `${proposal} v${String(version)} · ${PHASES[row.phase]}`;
        if (!links.has(label)) {
          links.set(label, detailHref(slug, proposal, { version }));
        }
        return label;
      }
      case "Goal":
      case "Milestone": {
        const { goal, milestone } = row;
        if (goal === null) {
          return row.phase === "shared" ? "Shared" : "Unattributed";
        }
        if (group === "Goal") {
          if (!links.has(goal)) links.set(goal, goalPath(slug, goal));
          return goal;
        }
        if (milestone === null) return "Unattributed";
        const label = `${goal} · ${milestone}`;
        if (!links.has(label)) {
          links.set(label, idHref(slug, "milestone", milestone));
        }
        return label;
      }
    }
  });
  return Array.from(groups, ([label, usage]) => ({
    label,
    href: links.get(label),
    usage,
  })).sort((a, b) => b.usage.cost - a.usage.cost);
}

export function reportCount(reports: number, expected: number): string {
  return `${String(reports)} of ${String(expected)}`;
}

export function coverageText(usage: Usage): string {
  const cost = reportCount(usage.costReports, usage.turns + usage.interrupted);
  const tokens = reportCount(usage.tokenReports, usage.turns);
  return `Cost reports: ${cost} · Token reports: ${tokens}`;
}
