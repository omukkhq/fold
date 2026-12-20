import type { ConnectionUsageList, ProjectCost } from "@/api/cost";
import type { WorkerRole } from "@/api/workers";
import { costText, measuredCost, roleRowName, tokensText } from "./cost";
import { loginLabel, reportCount, type Usage } from "./measurements";

/** A value no report gave: never a zero. */
export const UNKNOWN = "Unknown";

export interface SummaryTile {
  label: string;
  amount: string;
  detail: string;
}

function plural(count: number, noun: string): string {
  return `${String(count)} ${noun}${count === 1 ? "" : "s"}`;
}

/**
 * The three amounts a reader checks before any total: what the provider charged, which fold never receives; the API-price estimate of the reported turns; and how many turns gave no report, so a missing report never reads as zero.
 */
export function summaryTiles(usage: Usage): SummaryTile[] {
  const expected = usage.turns + usage.interrupted;
  const noCost = expected - usage.costReports;
  const noTokens = usage.turns - usage.tokenReports;
  return [
    {
      label: "Reported charges",
      amount: "Not reported",
      detail: "fold receives no invoice or billed amount",
    },
    {
      label: "Equivalent API cost",
      amount: measuredCost(usage.cost, usage),
      detail: `Estimate at API prices · ${reportCount(usage.costReports, expected)} turns reported`,
    },
    {
      label: "Missing usage",
      amount: noCost === 0 && noTokens === 0 ? "None" : plural(noCost, "turn"),
      detail: `without a cost report · ${String(noTokens)} without a token report`,
    },
  ];
}

/** The Tokens card's note: each total counts every kind of token. */
export const INCLUSIVE_TOKENS =
  "Totals are inclusive: they count input, output, cache writes and cache reads.";

export interface ContextRow {
  role: WorkerRole;
  name: string;
  turns: string;
  /** The context of each session's first request: median · P90 · peak. */
  first: string;
  /** The largest context of each session: median · P90 · peak. */
  peak: string;
  /** The cache writes by lifetime. */
  cache: string;
  /** How many turns reported their requests and their cache lifetimes. */
  coverage: string;
}

type RoleContext = ProjectCost["context"][number];

function spread(value: RoleContext["first"], reports: number): string {
  if (value === null || reports === 0) return UNKNOWN;
  return `${tokensText(value.median)} · ${tokensText(value.p90)} · ${tokensText(value.max)}`;
}

/** Each role's context: first and peak sizes, and its cache writes by lifetime. A role without a report shows Unknown, never 0, as an omp turn or a turn recorded before fold measured context. */
export function contextRows(context: readonly RoleContext[]): ContextRow[] {
  return context.map((entry) => ({
    role: entry.role,
    name: roleRowName(entry.role),
    turns: String(entry.turns),
    first: spread(entry.first, entry.context_reports),
    peak: spread(entry.peak, entry.context_reports),
    cache:
      entry.cache_reports === 0
        ? UNKNOWN
        : `1h ${tokensText(entry.cache_write_1h)} · 5m ${tokensText(entry.cache_write_5m)}`,
    coverage: `Context: ${reportCount(entry.context_reports, entry.turns)} · Cache: ${reportCount(entry.cache_reports, entry.turns)}`,
  }));
}

export interface LoginUsageRow {
  key: string;
  login: string;
  /** The login's cost across the daemon's projects. */
  all: string;
  projects: string;
  /** This project's share. */
  here: string;
  turns: string;
  tokens: string;
}

type Connection = ConnectionUsageList["connections"][number];

function amountText(cost: number, reported: boolean): string {
  return reported ? costText(cost) : UNKNOWN;
}

/**
 * Each host login's usage: across the projects of the daemon, and this project's share. A turn counts for the login its launch ran on, never for a later selection. With `account`, only that account's logins. An unknown cost stays Unknown.
 */
export function loginUsageRows(
  list: ConnectionUsageList,
  slug: string,
  account?: string,
): LoginUsageRow[] {
  return list.connections
    .filter((entry) => account === undefined || entry.account === account)
    .map((entry: Connection) => {
      const share = entry.projects.find((project) => project.slug === slug);
      return {
        key: `${entry.account}:${String(entry.account_added_at)}:${entry.runtime}:${entry.provider ?? ""}`,
        login: loginLabel(entry),
        all: amountText(entry.cost_micro_usd, entry.cost_reported),
        projects: plural(entry.projects.length, "project"),
        here:
          share === undefined
            ? "None"
            : amountText(share.cost_micro_usd, share.cost_reported),
        turns: String(share?.turns ?? 0),
        tokens: tokensText(share?.tokens.total ?? 0),
      };
    });
}

/** The projects whose turns the login totals leave out, by slug; null when every project counts. */
export function notCountedText(list: ConnectionUsageList): string | null {
  if (list.not_counted.length === 0) return null;
  return `Not counted, because fold has them closed or could not read them: ${list.not_counted.join(", ")}.`;
}
