import type { WorkerRole } from "@/api/workers";
import { type CostRange, isCostRange } from "@/features/cost/cost";

const QUESTION = /^pq-[1-9][0-9]{0,9}$/;
const BATCH = /^rb-[1-9][0-9]{0,9}$/;
const GOAL = /^G-[1-9][0-9]{0,9}$/;
const TASK = /^T-[1-9][0-9]{0,9}$/;
/** A name the URL can hold for an agent, an area, a model or an account: printable, without spaces at its ends, and short. */
const NAME = /^[^\s\p{Cc}](?:[^\p{Cc}]{0,198}[^\s\p{Cc}])?$/u;

const ROLES: readonly WorkerRole[] = [
  "main",
  "area_lead",
  "review_lead",
  "task_worker",
  "reviewer",
];

export interface AgentsSearch {
  /** The permission question the side panel shows, such as `pq-3`. */
  question?: string;
  /** The Cost tab; the Team tab without it. */
  tab?: "cost";
  /** The range of the Cost tab; all time without it. */
  range?: CostRange;
  /** Team: only this agent. */
  agent?: string;
  /** Team: only the agents whose latest launch ran on this account; Cost: only its turns. */
  account?: string;
  /** Team: only the agents that wait. */
  waiting?: true;
  /** Cost: only the turns of this role. */
  role?: WorkerRole;
  /** Cost: only the turns of this area. */
  area?: string;
  /** Cost: only the turns of this model. */
  model?: string;
  /** Cost: only the turns attributed to this goal, such as `G-7`. */
  goal?: string;
  /** Cost: only the turns of this task, such as `T-12`. */
  task?: string;
}

function name(value: unknown): string | undefined {
  return typeof value === "string" && NAME.test(value) ? value : undefined;
}

function isRole(value: unknown): value is WorkerRole {
  return ROLES.some((role) => role === value);
}

/** Keeps a well-formed question, goal and task id, the Cost tab, a known range, a known role, the Waiting-only switch and bounded names; the URL is user input. */
export function parseAgentsSearch(raw: Record<string, unknown>): AgentsSearch {
  const search: AgentsSearch = {};
  const { question, tab, range, waiting, role, goal, task } = raw;
  if (typeof question === "string" && QUESTION.test(question)) {
    search.question = question;
  }
  if (tab === "cost") {
    search.tab = tab;
  }
  if (isCostRange(range) && range !== "all") {
    search.range = range;
  }
  if (waiting === true || waiting === "true") {
    search.waiting = true;
  }
  if (isRole(role)) {
    search.role = role;
  }
  if (typeof goal === "string" && GOAL.test(goal)) {
    search.goal = goal;
  }
  if (typeof task === "string" && TASK.test(task)) {
    search.task = task;
  }
  for (const key of ["agent", "account", "area", "model"] as const) {
    const value = name(raw[key]);
    if (value !== undefined) search[key] = value;
  }
  return search;
}

/** The filters of the Team tab. */
export interface TeamFilter {
  agent?: string;
  account?: string;
  waiting?: true;
}

export function teamFilter(search: AgentsSearch): TeamFilter {
  const { agent, account, waiting } = search;
  return {
    ...(agent === undefined ? {} : { agent }),
    ...(account === undefined ? {} : { account }),
    ...(waiting === undefined ? {} : { waiting }),
  };
}

/** The filters of the Cost tab. */
export interface CostFilter {
  role?: WorkerRole;
  area?: string;
  model?: string;
  account?: string;
  goal?: string;
  task?: string;
}

export function costFilter(search: AgentsSearch): CostFilter {
  const { role, area, model, account, goal, task } = search;
  return {
    ...(role === undefined ? {} : { role }),
    ...(area === undefined ? {} : { area }),
    ...(model === undefined ? {} : { model }),
    ...(account === undefined ? {} : { account }),
    ...(goal === undefined ? {} : { goal }),
    ...(task === undefined ? {} : { task }),
  };
}

/** The Cost tab's search: its range and its filters, without the Team tab's. */
export function costSearch(
  search: AgentsSearch,
  filter: CostFilter,
): AgentsSearch {
  return {
    tab: "cost",
    ...(search.range === undefined ? {} : { range: search.range }),
    ...filter,
  };
}

/** The Team tab's search: its filters and the open question, without the Cost tab's. */
export function teamSearch(
  search: AgentsSearch,
  filter: TeamFilter,
): AgentsSearch {
  return {
    ...(search.question === undefined ? {} : { question: search.question }),
    ...filter,
  };
}

export function isBatchId(id: string): boolean {
  return BATCH.test(id);
}
