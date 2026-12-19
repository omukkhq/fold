import type { ConflictReport, LivePair, PathConflicts } from "@/api/conflicts";

function counted(count: number, one: string, many: string): string {
  return `${String(count)} ${count === 1 ? one : many}`;
}

/** The report has something to show: a file that conflicted at integration, or live tasks that touch the same paths. */
export function hasConflicts(report: ConflictReport | undefined): boolean {
  return (
    report !== undefined && (report.paths.length > 0 || report.live.length > 0)
  );
}

/** How often integrations conflicted, against the proposals that recorded changed files. */
export function conflictTotals(report: ConflictReport): string {
  return `${counted(report.conflicts, "conflicted integration", "conflicted integrations")} in ${String(report.proposals)} of ${counted(report.touched, "proposal", "proposals")} with recorded changes.`;
}

/** `3h 20m`: minutes under an hour, hours and minutes under a day, else days and hours. */
export function duration(ms: number): string {
  const minutes = Math.floor(ms / 60_000);
  if (minutes < 60) {
    return `${String(minutes)}m`;
  }
  if (minutes < 1440) {
    return `${String(Math.floor(minutes / 60))}h ${String(minutes % 60)}m`;
  }
  return `${String(Math.floor(minutes / 1440))}d ${String(Math.floor((minutes % 1440) / 60))}h`;
}

/** What waiting for work on the same paths has cost, or that nothing has integrated yet. */
export function waitText(report: ConflictReport): string {
  return report.wait_ms === null
    ? "No proposal has integrated yet."
    : `A proposal takes ${duration(report.wait_ms)} from claim to integration, the median.`;
}

/** The versions that only moved a reviewed change onto a newer main, which a reviewer reviewed again; null when there are none. */
export function moveText(report: ConflictReport): string | null {
  return report.conflict_only_versions === 0
    ? null
    : `${counted(report.conflict_only_versions, "version", "versions")} only moved a reviewed change onto a newer main.`;
}

/** One conflicted file's counts, with how often it changed without a conflict. */
export function pathCounts(path: PathConflicts): string {
  return `${counted(path.conflicts, "conflict", "conflicts")} in ${counted(path.proposals, "proposal", "proposals")}; ${String(path.clean)} of ${counted(path.touched, "proposal", "proposals")} that changed it had none`;
}

/** The ids of one side of a live pair, in the order task, proposal, workspace. */
export function sideIds(side: LivePair["first"]): string[] {
  return [side.task, side.proposal, side.workspace].filter(
    (id): id is string => id !== null,
  );
}

/** A shared path once when both sides name it, else both. */
export function sharedPaths(pair: LivePair): string[][] {
  return pair.paths.map((shared) =>
    shared.filter((path, index) => shared.indexOf(path) === index),
  );
}
