import type {
  AdoptionGroup,
  AdoptionPreview,
  AdoptionTask,
  AdoptTasks,
} from "@/api/goals";
import { apiErrorCode, ApiError } from "@/api/errors";
import { failureText } from "@/format/failure";
import { costText } from "@/features/workers/team";
import { unconfirmed } from "./draft";

export const MAX_REASON = 2000;

/** A task joins only while no milestone owns it and no archive closed it; any status may join, also a task of a stand-alone plan. */
export function adoptable(task: AdoptionTask): boolean {
  return !task.owned && !task.archived;
}

function number(id: string): number {
  return Number(id.slice(id.indexOf("-") + 1));
}

/** The selection in task number order, so the preview and the adoption name the same tasks in the same order. */
export function ordered(selection: Iterable<string>): string[] {
  return Array.from(new Set(selection)).sort((a, b) => number(a) - number(b));
}

/** The selection with `task` added or taken out. */
export function toggled(selection: string[], task: string): string[] {
  return selection.includes(task)
    ? selection.filter((id) => id !== task)
    : ordered([...selection, task]);
}

/** The selected tasks that the current preview still offers: a task that a milestone took meanwhile leaves the groups, and so the selection, where no box could take it out. */
export function offered(
  selection: string[],
  all: AdoptionPreview | undefined,
): string[] {
  if (!all) return selection;
  const open = new Set(all.groups.flatMap((group) => group.tasks));
  return selection.filter((task) => open.has(task));
}

/** A group is checked when each of its tasks is selected, mixed when only some are. */
export function groupState(
  group: AdoptionGroup,
  selection: string[],
): "all" | "some" | "none" {
  const chosen = group.tasks.filter((task) => selection.includes(task)).length;
  if (chosen === 0) return "none";
  return chosen === group.tasks.length ? "all" : "some";
}

/** Selects every task of the group, or takes them all out when each is selected. */
export function toggledGroup(
  selection: string[],
  group: AdoptionGroup,
): string[] {
  return groupState(group, selection) === "all"
    ? selection.filter((task) => !group.tasks.includes(task))
    : ordered([...selection, ...group.tasks]);
}

/** What a person should know about a task before it joins, in the order the dialog shows it. */
export function taskNotes(task: AdoptionTask): string[] {
  const notes: string[] = [];
  if (task.milestone) notes.push(`Belongs to ${task.milestone}`);
  if (task.archived) notes.push("Archived");
  if (task.live_claim) notes.push("Claimed; the claim stays");
  if (task.open_proposal) notes.push("Open proposal");
  if (task.parent) notes.push(`Under ${task.parent}`);
  if (task.unowned_cost_micro_usd > 0)
    notes.push(
      `${costText(task.unowned_cost_micro_usd)} so far keeps no owner; the goal counts it as unattributed`,
    );
  return notes;
}

/** Why the reason cannot be sent, or null when it can. */
export function reasonProblem(reason: string): string | null {
  const text = reason.trim();
  if (!text) return "Say why these tasks serve the milestone.";
  if (Array.from(text).length > MAX_REASON)
    return `Use at most ${MAX_REASON.toLocaleString("en-US")} characters.`;
  return null;
}

/** The selection's preview fits the adoption only while it lists exactly the selected tasks, each of which can join. */
export function readyToAdopt(
  preview: AdoptionPreview | undefined,
  selection: string[],
): boolean {
  if (!preview || selection.length === 0) return false;
  const listed = preview.tasks.map((task) => task.id);
  return (
    listed.length === selection.length &&
    listed.every((id, index) => id === selection[index]) &&
    preview.tasks.every(adoptable)
  );
}

/** The adoption of exactly the tasks the person saw, with the digest that names them. */
export function adoptionBody(
  preview: AdoptionPreview,
  reason: string,
  human: string,
  requestKey: string,
): AdoptTasks {
  return {
    tasks: preview.tasks.map((task) => task.id),
    expected_plan_revision: preview.revision,
    preview_digest: preview.digest,
    reason: reason.trim(),
    request_key: requestKey,
    expected_human: human,
  };
}

/** An answer that says the preview no longer holds, so the dialog reads it again before the person can adopt. */
export function needsNewPreview(error: unknown): boolean {
  const code = apiErrorCode(error);
  return code === "adoption_conflict" || code === "plan_version_stale";
}

/** The text of a failed adoption: retry an unconfirmed one with the same request, read a new preview when the tasks or the revision changed, choose a milestone that fits the tasks' needs, sign in again for a changed session. */
export function adoptionFailure(error: unknown): string {
  if (unconfirmed(error))
    return "No confirmation arrived. Retry the identical request to find out whether the tasks were adopted.";
  switch (apiErrorCode(error)) {
    case "adoption_conflict":
      return "A task belongs to a milestone or changed after the preview. Review the new preview and choose again.";
    case "plan_version_stale":
      return "The milestone's plan changed. Review the new preview and choose again.";
    case "dependency_cycle":
      return "A task needs work of a later milestone, or work of an earlier milestone needs it. Choose a milestone that fits its needs, or change the dependency on the board.";
    case "milestone_blocked":
      return "This milestone takes no more work: the goal has a newer version or is achieved. Open the goal again.";
    case "auth_required":
      return "Sign in again as the person who opened the preview, then try again.";
    case "plan_request_conflict":
      return "This request was already used for a different adoption. Close the dialog and start again.";
  }
  if (error instanceof ApiError && error.message) return error.message;
  return failureText(error);
}
