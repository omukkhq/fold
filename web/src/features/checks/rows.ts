import type { ListedCheckRun, QueuedCheckRun } from "@/api/checkRuns";
import type { CheckRun } from "@/api/proposals";
import { formatSince } from "@/format/time";
import type { IdKind } from "@/format/ids";
import { seg, type Segments } from "@/people/segments";
import { runDuration } from "../proposals/checkRunTime";
import { runReasonLine } from "../proposals/checkRuns";
import { estimateText, ordinal } from "../proposals/queueWait";
import { PURPOSE_LABELS, STAGE_LABELS } from "./search";

/** A piece of a subject line: words, or a public id that links to its page. */
export type SubjectPart = string | { id: string; kind: IdKind };

/** The ids that say what a run, a queued integration or a run page checked. */
export interface SubjectFields {
  batch?: string | null;
  changeset?: string | null;
  proposal?: string | null;
  version: number | null;
  task?: string | null;
}

/**
 * `batch rb-2`, `C-824 direct change`, `P-358 v1 · T-367` or `T-367`. A batch comes first: its run is stored on its last member, so the member's proposal would name the wrong subject. A run of `run_checks` has only its task.
 */
export function subjectParts(fields: SubjectFields): SubjectPart[] {
  if (fields.batch != null) {
    return ["batch ", { id: fields.batch, kind: "batch" }];
  }
  if (fields.changeset != null) {
    return [{ id: fields.changeset, kind: "changeset" }, " direct change"];
  }
  const task: SubjectPart[] =
    fields.task == null ? [] : [{ id: fields.task, kind: "task" }];
  if (fields.proposal == null) return task;
  const proposal: SubjectPart[] = [
    { id: fields.proposal, kind: "proposal" },
    ...(fields.version === null ? [] : [` v${String(fields.version)}`]),
  ];
  return task.length === 0 ? proposal : [...proposal, " · ", ...task];
}

/** The subject as plain text, for a title that has no text of its own. */
export function subjectText(parts: readonly SubjectPart[]): string {
  return parts
    .map((part) => (typeof part === "string" ? part : part.id))
    .join("");
}

/** The bold line of a row: what the run checked, by its title, else by its task's title, else by its ids. */
export function rowTitle(
  row: Pick<ListedCheckRun, "title" | "task_title"> & SubjectFields,
): string {
  return row.title ?? row.task_title ?? subjectText(subjectParts(row));
}

/** `Integration checks · Direct change`. */
export function kindText(
  run: Pick<ListedCheckRun, "stage" | "purpose">,
): string {
  return `${STAGE_LABELS[run.stage]} · ${PURPOSE_LABELS[run.purpose]}`;
}

/** The line under a run that ended without a pass: the failed checks by name, then why it ended. Null for a run that passed or still runs. */
export function runNote(run: ListedCheckRun): Segments | null {
  const reason = runReasonLine(run);
  const failed =
    run.failed_checks.length === 0
      ? null
      : `Failed: ${run.failed_checks.join(", ")}`;
  if (failed === null) return reason;
  return reason === null ? [failed] : seg`${failed} · ${reason}`;
}

/** How long the run took, or how long it has run so far while it runs. Null for a run that ended with no end time. */
export function durationText(
  run: Pick<CheckRun, "state" | "created_at" | "finished_at">,
  now: number,
): string | null {
  if (run.finished_at !== null) {
    return runDuration(run.finished_at - run.created_at);
  }
  return run.state === "running" ? runDuration(now - run.created_at) : null;
}

/** True while a row's duration counts with the clock. */
export function hasRunning(runs: readonly Pick<CheckRun, "state">[]): boolean {
  return runs.some((run) => run.state === "running");
}

const QUEUE_LABELS: Record<QueuedCheckRun["queue"], string> = {
  direct: "direct change queue",
  manual: "integration requests",
  automatic: "automatic integration queue",
};

/** `2nd in the automatic integration queue`. */
export function queuePlace(row: QueuedCheckRun): string {
  return `${ordinal(row.position)} in the ${QUEUE_LABELS[row.queue]}`;
}

/** Why the integration has no run yet, with the id it waits for: `Starts next`, `Waits for run cr-9`, `Waits behind P-2`, or main's invalid checks file. */
export function queueWaitParts(row: QueuedCheckRun): SubjectPart[] {
  switch (row.wait) {
    case "next":
      return ["Starts next"];
    case "behind_run":
      return row.behind_run === null
        ? ["Waits for the integration run that goes now"]
        : ["Waits for run ", { id: row.behind_run, kind: "checkrun" }];
    case "behind_queue":
      return row.ahead === null
        ? ["Waits for its turn"]
        : ["Waits behind ", { id: row.ahead, kind: aheadKind(row.ahead) }];
    case "main_checks_invalid":
      return ["Waits for a valid fold-checks.toml on main"];
  }
}

function aheadKind(id: string): IdKind {
  return id.startsWith("rb-") ? "batch" : "proposal";
}

/** `requested 3 min ago`, `starts in about 10 min` or `starts any moment`, for a manual request and an automatic turn with an estimate; empty otherwise. */
export function queueTimes(row: QueuedCheckRun, now: number): string[] {
  const requested =
    row.requested_at === null
      ? ""
      : `requested ${formatSince(now, row.requested_at)}`;
  return [requested, estimateText(row.estimated_start, now)].filter(
    (text) => text !== "",
  );
}

/** A queued row's key: its subject, which has one row. */
export function queuedKey(row: QueuedCheckRun): string {
  return row.batch ?? row.changeset ?? row.proposal ?? row.task ?? "";
}
