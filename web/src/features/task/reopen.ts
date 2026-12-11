import { ApiError, apiErrorCode, apiErrorReason } from "@/api/errors";
import type { TaskDetail, TaskReopen } from "@/api/tasks";
import { failureText } from "@/format/failure";
import { formatSince } from "@/format/time";
import { actorSegment, seg, type Segment } from "@/people/segments";
import { describeError } from "./errors";

/** The form fields a refusal of the reopen can mark. */
export type ReopenField = "defect" | "how_found" | "evidence" | "description";

export interface ReopenRefusal {
  /** The field that shows the text; null for a banner. */
  field: ReopenField | null;
  text: string;
}

/** The daemon decides who may reopen a Done task; the web asks for the reason only of a task that an agent works on, which a human task never needs. */
export function asksReason(
  task: Pick<TaskDetail, "can_reopen" | "kind">,
): boolean {
  return task.can_reopen && task.kind !== "human";
}

const MISSING: Record<Exclude<ReopenField, "description">, string> = {
  defect: "Say what was wrong with the integrated work.",
  how_found: "Say how the defect was found.",
  evidence: "Give the evidence, such as a failing test.",
};

function isReasonPart(
  part: unknown,
): part is Exclude<ReopenField, "description"> {
  return part === "defect" || part === "how_found" || part === "evidence";
}

function detail(error: unknown, key: string): string | null {
  const value = error instanceof ApiError ? error.details[key] : undefined;
  return typeof value === "string" ? value : null;
}

/** The sentence for a `task_closed` refusal of a reopen, by its `details.reason`; null for another code or reason. */
export function closedText(error: unknown): string | null {
  if (apiErrorCode(error) !== "task_closed") {
    return null;
  }
  switch (apiErrorReason(error)) {
    case "done_parent":
      return `This task is a checklist item of ${detail(error, "parent") ?? "a task"}, which is Done, so it cannot be reopened.`;
    case "completed_by_children":
      return "Every task linked to this task is Done, so fold keeps it Done. It cannot be reopened.";
    case "archived":
      return "The task is archived and takes no more changes.";
    default:
      return null;
  }
}

/** How a refused reopen of a code task shows: the field that `details.part` or the rule names, or a banner. Every row branches on `code`, never on the message. */
export function reopenRefusal(error: unknown): ReopenRefusal {
  switch (apiErrorCode(error)) {
    case "task_reopen_reason_missing": {
      const part = detail(error, "part");
      return isReasonPart(part)
        ? { field: part, text: MISSING[part] }
        : {
            field: null,
            text: "Give the defect, how it was found and the evidence.",
          };
    }
    case "task_reopen_description_unchanged":
      return {
        field: "description",
        text: "The description is the same outside its Decisions section. Correct the Scope or Acceptance text that the defect shows.",
      };
    case "task_reopen_decision_missing":
      return {
        field: "description",
        text: "Add a new line under Decisions with its date, By and Source.",
      };
    case "task_not_done":
      return {
        field: null,
        text: "The task is not Done, so there is nothing to reopen.",
      };
    case "invalid_request":
      if (apiErrorReason(error) === "fields_for_human_task") {
        return {
          field: null,
          text: "A task that a person does takes no reason. Reopen it without one.",
        };
      }
  }
  return {
    field: null,
    text: closedText(error) ?? describeError(error)?.text ?? failureText(error),
  };
}

/** The refusal's text for one field, or undefined when it belongs elsewhere. */
export function reopenFieldError(
  error: unknown,
  field: ReopenField,
): string | undefined {
  if (error === null) {
    return undefined;
  }
  const refusal = reopenRefusal(error);
  return refusal.field === field ? refusal.text : undefined;
}

/** The refusal's text when no field shows it. */
export function reopenBannerText(error: unknown): string | null {
  if (error === null) {
    return null;
  }
  const refusal = reopenRefusal(error);
  return refusal.field === null ? refusal.text : null;
}

export interface ReopenEntry {
  key: string;
  /** `Reopened by @main · 2 min ago`. */
  head: Segment[];
  /** The reason of a code-task reopen; empty for the reopen of a human task. */
  reasons: { label: string; text: string }[];
}

/** The reopens of the task as the daemon lists them, newest first: who and when, and the reason where the reopen carried one. */
export function reopenEntries(
  reopens: readonly TaskReopen[],
  now: number,
): ReopenEntry[] {
  return reopens.map((reopen, index) => ({
    key: `${String(reopen.at)}-${String(index)}`,
    head: seg`Reopened by ${actorSegment(reopen.by)} · ${formatSince(now, reopen.at)}`,
    reasons: [
      { label: "Defect", text: reopen.defect },
      { label: "How it was found", text: reopen.how_found },
      { label: "Evidence", text: reopen.evidence },
    ].flatMap(({ label, text }) => (text === null ? [] : [{ label, text }])),
  }));
}
