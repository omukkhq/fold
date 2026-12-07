import type { CheckResult, CheckRun } from "@/api/proposals";

/** A run as the Checks view lists it, with the version it checked. */
export interface RunItem {
  run: CheckRun;
  /** The version whose proposal read listed the run; an integration run names its own. Null for a run read alone that names no version: the run of main's direct change, or a proposal-stage run on the screen of one check run. */
  version: number | null;
}

function isDirect(run: CheckRun): boolean {
  return run.purpose === "integrate_direct";
}

function runNumber(id: string): number {
  return Number(id.slice(id.indexOf("-") + 1));
}

/** Every run of every version once, newest first. */
export function allRuns(
  byVersion: ReadonlyMap<number, readonly CheckRun[]>,
): RunItem[] {
  const seen = new Map<string, RunItem>();
  for (const [version, runs] of byVersion) {
    for (const run of runs) {
      if (!seen.has(run.id)) {
        seen.set(run.id, { run, version: run.version ?? version });
      }
    }
  }
  return [...seen.values()].sort(
    (a, b) =>
      b.run.created_at - a.run.created_at ||
      runNumber(b.run.id) - runNumber(a.run.id),
  );
}

/** `v4 proposal checks`, `v4 integration checks on r52`, `batch rb-2 integration checks on r52`, or `direct change integration checks on r52`; a run without a version reads `proposal checks` or `integration checks on r52`. A batch's run checked every member together and is stored on the last of them, so on another member's page its version would name the wrong proposal. */
export function runTitle(item: RunItem): string {
  if (isDirect(item.run)) {
    return `direct change integration checks on ${item.run.base}`;
  }
  const version = item.version === null ? null : `v${String(item.version)}`;
  if (item.run.stage !== "integration") {
    return version === null ? "proposal checks" : `${version} proposal checks`;
  }
  const who = item.run.batch === null ? version : `batch ${item.run.batch}`;
  const on = `integration checks on ${item.run.base}`;
  return who === null ? on : `${who} ${on}`;
}

/** `run cr-4 on v4, base r52` beside a step's outcome; a run without a version, such as the run of a direct change, reads `run cr-4, base r52`. */
export function runDetail(item: RunItem): string {
  const { id, base } = item.run;
  return item.version === null
    ? `run ${id}, base ${base}`
    : `run ${id} on v${String(item.version)}, base ${base}`;
}

export interface StepRef {
  run: string;
  step: string;
}

/** Whether a command ran and did not pass. */
export function broke(result: CheckResult): boolean {
  return result.outcome === "failed" || result.outcome === "timed_out";
}

/** One command of a run as the tab lists it; `result` is null while it runs. */
export interface Step {
  name: string;
  result: CheckResult | null;
}

/** The commands of a run in run order: the ones with a result, then the one that runs. */
export function runSteps(run: CheckRun): Step[] {
  const steps: Step[] = run.results.map((result) => ({
    name: result.name,
    result,
  }));
  const running = run.state === "running" ? run.running : null;
  if (running && !steps.some((step) => step.name === running.name)) {
    steps.push({ name: running.name, result: null });
  }
  return steps;
}

/** Each run still running as its own read has it, which follows its commands; the proposal reads learn of a run only when it starts and ends. */
export function withLiveRuns(
  items: readonly RunItem[],
  reads: ReadonlyMap<string, CheckRun>,
): RunItem[] {
  return items.map((item) => {
    const read =
      item.run.state === "running" ? reads.get(item.run.id) : undefined;
    return read ? { ...item, run: read } : item;
  });
}

/** The step a run opens at: the one that broke, else the one that runs, else its first. A running run between two commands stays at the one that just ended. */
export function openingStep(run: CheckRun): StepRef | null {
  const steps = runSteps(run);
  const step =
    steps.find((s) => s.result !== null && broke(s.result)) ??
    steps.find((s) => s.result === null) ??
    (run.state === "running" ? steps.at(-1) : steps[0]);
  return step ? { run: run.id, step: step.name } : null;
}

/** The newest run that still runs; `items` is newest first. */
export function runningItem(items: readonly RunItem[]): RunItem | undefined {
  return items.find((item) => item.run.state === "running");
}

/**
 * The step the tab shows: the one the address names when its run has it, the opening step of the run the address names, else the opening step of the newest run in progress (none while it has no command yet), else the failed step of the newest failed run when no passed run is newer than it, else the opening step of the newest run.
 */
export function chosenStep(
  items: readonly RunItem[],
  search: { run?: string; step?: string },
): StepRef | null {
  const named = items.find((item) => item.run.id === search.run)?.run;
  if (named) {
    const step = runSteps(named).find((s) => s.name === search.step);
    return step ? { run: named.id, step: step.name } : openingStep(named);
  }
  const running = runningItem(items)?.run;
  if (running) return openingStep(running);
  const failedAt = items.findIndex((item) => item.run.results.some(broke));
  const passedAt = items.findIndex((item) => item.run.state === "passed");
  const failed = failedAt !== -1 && (passedAt === -1 || failedAt < passedAt);
  const opened = failed ? items[failedAt] : items[0];
  return opened ? openingStep(opened.run) : null;
}

/** The run whose wait the log area shows when `chosenStep` opens no step: the run the address names while it runs, else, without a named run, the newest run in progress. */
export function waitingItem(
  items: readonly RunItem[],
  search: { run?: string },
): RunItem | undefined {
  const named = items.find((item) => item.run.id === search.run);
  if (named) return named.run.state === "running" ? named : undefined;
  return runningItem(items);
}

/** One numbered line of a stored log, marked when it reads as an error. */
export interface LogLine {
  n: number;
  text: string;
  error: boolean;
}

const ERROR_WORDS =
  /\b(error|errors|failed|failure|fail|panicked|fatal|exception|traceback)\b|^\s*(✕|✗|×)|\bERR_/i;
const NO_ERRORS = /\b(0|no) (errors?|failed|failures?)\b/i;

/** Whether a log line reads as an error; a count of none, such as `0 failed`, does not. */
export function isErrorLine(text: string): boolean {
  return ERROR_WORDS.test(text) && !NO_ERRORS.test(text);
}

/** The stored log as numbered lines; a trailing line break adds no line. */
export function logLines(log: string): LogLine[] {
  const body = log.replace(/\n+$/, "");
  if (body === "") return [];
  return body
    .split("\n")
    .map((text, index) => ({ n: index + 1, text, error: isErrorLine(text) }));
}

/** The number of the first error line, or null. */
export function firstError(lines: readonly LogLine[]): number | null {
  return lines.find((line) => line.error)?.n ?? null;
}

/** `11 ms` under a second, else `83.2 s`; the step rows use it. */
export function formatStepDuration(ms: number): string {
  return ms < 1000 ? `${String(ms)} ms` : `${(ms / 1000).toFixed(1)} s`;
}

/** A step's short note in the run list: `1.2 s`, `exit 2 · 1.3 s`, `not run`. */
export function stepMeta(result: CheckResult): string {
  switch (result.outcome) {
    case "passed":
      return formatStepDuration(result.duration_ms);
    case "failed":
      return result.exit_code === null
        ? formatStepDuration(result.duration_ms)
        : `exit ${String(result.exit_code)} · ${formatStepDuration(result.duration_ms)}`;
    case "timed_out":
      return `timed out · ${formatStepDuration(result.duration_ms)}`;
    case "skipped":
      return "skipped";
    case "not_run":
      return "not run";
  }
}
