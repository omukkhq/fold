import type {
  CheckResult,
  CheckRun,
  CheckRunReason,
  ProposalSummary,
} from "@/api/proposals";
import { actorSegment, seg, type Segments } from "@/people/segments";

const REASONS: Record<CheckRunReason, string> = {
  check_failed: "a required check failed",
  setup_failed: "the setup failed, so no check ran",
  checks_file_invalid: "fold-checks.toml is not valid",
  files_changed: "a check changed recorded files",
  workspace_changed: "the workspace changed during the run",
  refused: "the checks passed, but the command was refused by then",
  daemon_stopped: "the daemon stopped during the run",
  superseded: "the integration started again on a newer state",
  fold_failed:
    "fold could not run the checks; the version keeps its place, so integrate again once the fault is fixed",
  killed: "a check was killed: out of memory or by a signal",
  no_build_slot:
    "No build slot was free on the machine for too long; the code was not at fault.",
  cancelled: "fold stopped the run because someone cancelled it.",
};

/** The sentence for why a run failed or stopped. */
export function reasonText(reason: CheckRunReason): string {
  return REASONS[reason];
}

function cancelLine(by: string, cause: CheckRun["cancel_cause"]): Segments {
  const actor = actorSegment(by);
  if (cause?.kind === "worker_stop" && cause.worker !== null) {
    return seg`Cancelled by the stop of ${actorSegment(cause.worker)} by ${actor}`;
  }
  if (cause?.kind === "project_pause") {
    return seg`Cancelled by the pause of the project by ${actor}`;
  }
  return seg`Cancelled by ${actor}`;
}

/** The line under a run header that says why it ended. A cancelled run whose canceller the daemon names says who cancelled it, and names the worker's stop or the project's pause when that cancelled the run; every other run gives the sentence for the reason. Null for a run with no reason. */
export function runReasonLine(
  run: Pick<CheckRun, "reason" | "cancelled_by" | "cancel_cause">,
): Segments | null {
  if (run.reason === null) return null;
  if (run.reason === "cancelled" && run.cancelled_by) {
    return cancelLine(run.cancelled_by, run.cancel_cause);
  }
  return [reasonText(run.reason)];
}

/** The line under a run header while the running run waits for a slot of the machine's build gate; its timeout starts once it has one. Null while it does not wait or has ended. */
export function waitLine(run: CheckRun): string | null {
  if (run.state !== "running") return null;
  if (run.waiting_for_build_slot_since == null) return null;
  return "Waits for a free build slot on the machine.";
}

/** The line in the log area of a running run that waits before a command starts: for a free build slot, or for free memory. Null while it waits for neither, or once it ended. */
export function startWaitLine(run: CheckRun): string | null {
  if (run.state !== "running") return null;
  if (run.waiting_for_memory_since != null) {
    return "Waits for free memory on the machine before its commands start.";
  }
  return waitLine(run);
}

function seconds(ms: number): string {
  return ms < 1000 ? `${String(ms)} ms` : `${(ms / 1000).toFixed(1)} s`;
}

/** What one command did, in a short line. */
export function outcomeText(result: CheckResult): string {
  const optional = result.required ? "" : " · not required";
  switch (result.outcome) {
    case "passed":
      return `passed · ${seconds(result.duration_ms)}${optional}`;
    case "failed":
      return result.exit_code === null
        ? `failed · ${seconds(result.duration_ms)}${optional}`
        : `failed · exit ${String(result.exit_code)} · ${seconds(result.duration_ms)}${optional}`;
    case "timed_out":
      return `timed out · ${seconds(result.duration_ms)}${optional}`;
    case "skipped":
      return `skipped: no changed file matches its pattern${optional}`;
    case "not_run":
      return "not run: the setup failed";
  }
}

/** The result of `name` in a run read with its logs. */
export function resultOf(
  run: CheckRun | undefined,
  name: string,
): CheckResult | undefined {
  return run?.results.find((result) => result.name === name);
}

/** Why Integrate waits while the human's own integration is queued. */
export const QUEUED_BLOCK = "This integration is already queued.";

/** What the screen says while an integration of the current version waits in the daemon's queue for its checks, whoever asked for it. Null otherwise; the event stream reads the proposal again when the request ends. */
export function queuedNote(summary: ProposalSummary): string | null {
  if (
    !summary.integration_queued ||
    summary.state !== "open" ||
    summary.checks_failed
  ) {
    return null;
  }
  return "Queued: fold runs the integration checks on the merge with main, then integrates when they pass.";
}

/** What the screen says when the integration checks of the current version failed, so the proposal waits for its author. */
export function checksFailedNote(summary: ProposalSummary): string | null {
  if (summary.state !== "open" || !summary.checks_failed) return null;
  return `The integration checks of v${String(summary.current_version)} failed on the merge with main. The author sends a new version.`;
}
