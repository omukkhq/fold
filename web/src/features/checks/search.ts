import type {
  CheckPurpose,
  CheckRunFilters,
  CheckStage,
} from "@/api/checkRuns";
import type { CheckRunState } from "@/api/proposals";
import { parseId, parseTypedId, type IdKind } from "@/format/ids";
import { idHref } from "@/routes/paths";

/** The Checks list's address: the filters the daemon applies, each one a query parameter of `GET check-runs`. */
export type ChecksSearch = CheckRunFilters;

export const STATES: readonly CheckRunState[] = [
  "running",
  "passed",
  "failed",
  "stopped",
];

export const STAGES: readonly CheckStage[] = ["proposal", "integration"];

export const PURPOSES: readonly CheckPurpose[] = [
  "check",
  "create_proposal",
  "update_proposal",
  "review_fix",
  "integrate",
  "integrate_direct",
];

export const STATE_LABELS: Record<CheckRunState, string> = {
  running: "Running",
  passed: "Passed",
  failed: "Failed",
  stopped: "Stopped",
};

export const STAGE_LABELS: Record<CheckStage, string> = {
  proposal: "Proposal checks",
  integration: "Integration checks",
};

export const PURPOSE_LABELS: Record<CheckPurpose, string> = {
  check: "Checks of a workspace",
  create_proposal: "New proposal",
  update_proposal: "New version",
  review_fix: "Review fix",
  integrate: "Integration",
  integrate_direct: "Direct change",
};

/** The id filters, each with the kind of id it takes. */
const ID_FILTERS = [
  ["task", "task"],
  ["proposal", "proposal"],
  ["changeset", "changeset"],
  ["batch", "batch"],
  ["base", "revision"],
] as const satisfies readonly (readonly [keyof ChecksSearch, IdKind])[];

type IdFilter = (typeof ID_FILTERS)[number][0];

/** The id filters that name what a run checked; a new one replaces the others, so the box looks for one subject at a time. */
const SUBJECT_FILTERS: readonly IdFilter[] = [
  "task",
  "proposal",
  "changeset",
  "batch",
];

function oneOf<T extends string>(
  values: readonly T[],
  value: unknown,
): T | undefined {
  return values.find((candidate) => candidate === value);
}

function idOf(kind: IdKind, value: unknown): string | undefined {
  if (typeof value !== "string") return undefined;
  const id = parseId(value);
  return id?.kind === kind ? id.text : undefined;
}

/** Unknown values and malformed ids are dropped, so an old or edited address still opens the list and never sends the daemon a filter it refuses. The keys come in one order, so one filter set is one cache entry. */
export function parseChecksSearch(
  search: Record<string, unknown>,
): ChecksSearch {
  const state = oneOf(STATES, search.state);
  const stage = oneOf(STAGES, search.stage);
  const purpose = oneOf(PURPOSES, search.purpose);
  const actor =
    typeof search.actor === "string" ? search.actor.trim() : undefined;
  const out: ChecksSearch = {
    ...(state === undefined ? {} : { state }),
    ...(stage === undefined ? {} : { stage }),
    ...(purpose === undefined ? {} : { purpose }),
  };
  for (const [key, kind] of ID_FILTERS) {
    const id = idOf(kind, search[key]);
    if (id !== undefined) out[key] = id;
  }
  if (actor) out.actor = actor;
  return out;
}

/** What the search box does with the text a person typed: open a run, set an id filter, or nothing for text that names no id it takes. */
export type SearchTarget =
  | { kind: "run"; href: string }
  | { kind: "filter"; search: ChecksSearch }
  | { kind: "none" };

/** A run id opens the run's page, since the list has no run filter; a task, proposal, changeset or batch id replaces the subject filter, and a revision sets the base. The state, stage, purpose and actor filters stay. */
export function searchTarget(
  slug: string,
  search: ChecksSearch,
  text: string,
): SearchTarget {
  const id = parseTypedId(text);
  if (id === null) return { kind: "none" };
  if (id.kind === "checkrun") {
    return { kind: "run", href: idHref(slug, "checkrun", id.text) };
  }
  const filter = ID_FILTERS.find(([, kind]) => kind === id.kind)?.[0];
  if (filter === undefined) return { kind: "none" };
  const cleared =
    filter === "base"
      ? {}
      : Object.fromEntries(SUBJECT_FILTERS.map((key) => [key, undefined]));
  return {
    kind: "filter",
    search: parseChecksSearch({ ...search, ...cleared, [filter]: id.text }),
  };
}

/** A filter of the address, with its text and the address that drops it. */
export interface ActiveFilter {
  key: keyof ChecksSearch;
  label: string;
  without: ChecksSearch;
}

/** The order of the filter chips: the kind of run first, then what it checked, then where and by whom. */
const FILTER_KEYS: readonly (keyof ChecksSearch)[] = [
  "state",
  "stage",
  "purpose",
  "task",
  "proposal",
  "changeset",
  "batch",
  "base",
  "actor",
];

/** Every filter of the address, each with the address that removes it. */
export function activeFilters(search: ChecksSearch): ActiveFilter[] {
  const parsed = parseChecksSearch(search);
  const labels: Partial<Record<keyof ChecksSearch, string>> = {
    state: parsed.state && STATE_LABELS[parsed.state],
    stage: parsed.stage && STAGE_LABELS[parsed.stage],
    purpose: parsed.purpose && PURPOSE_LABELS[parsed.purpose],
    task: parsed.task,
    proposal: parsed.proposal,
    changeset: parsed.changeset,
    batch: parsed.batch,
    base: parsed.base && `Base ${parsed.base}`,
    actor: parsed.actor && `Started by ${parsed.actor}`,
  };
  return FILTER_KEYS.flatMap((key) => {
    const label = labels[key];
    return label === undefined
      ? []
      : [
          {
            key,
            label,
            without: parseChecksSearch({ ...parsed, [key]: undefined }),
          },
        ];
  });
}

export function isNarrowed(search: ChecksSearch): boolean {
  return Object.keys(parseChecksSearch(search)).length > 0;
}
