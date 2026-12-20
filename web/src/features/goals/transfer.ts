import type { TaskOwnership, TransferTask } from "@/api/goals";
import { ApiError, apiErrorCode } from "@/api/errors";
import { failureText } from "@/format/failure";
import { unconfirmed } from "./draft";

export const MAX_TRANSFER_REASON = 1000;

const TASK = /^#?T-([1-9][0-9]{0,9})$/i;

/** The task id a person typed, such as `T-4`, `t-4` or `#T-4`, as the daemon writes it; null when it names no task. */
export function taskId(text: string): string | null {
  const found = TASK.exec(text.trim());
  return found ? `T-${found[1] ?? ""}` : null;
}

/** Whether the task can move to `milestone` as far as its owner tells: another milestone owns it. The daemon decides the rest, such as a done task or a cancelled goal. */
export type Movable =
  | { kind: "movable"; from: string; goal: string | null }
  | { kind: "unowned" }
  | { kind: "here" };

export function movable(ownership: TaskOwnership, milestone: string): Movable {
  if (ownership.milestone === null) return { kind: "unowned" };
  if (ownership.milestone === milestone) return { kind: "here" };
  return { kind: "movable", from: ownership.milestone, goal: ownership.goal };
}

/** What the dialog says about the task's owner before the move. */
export function ownerText(task: string, state: Movable, milestone: string) {
  switch (state.kind) {
    case "unowned":
      return `No milestone owns ${task}. Adopt it into ${milestone} instead.`;
    case "here":
      return `${task} belongs to ${milestone} already.`;
    case "movable":
      return state.goal
        ? `${task} belongs to ${state.from} of ${state.goal} now. It moves to ${milestone}.`
        : `${task} belongs to ${state.from} now. It moves to ${milestone}.`;
  }
}

/** Why the reason cannot be sent, or null when it can. */
export function transferReasonProblem(reason: string): string | null {
  const text = reason.trim();
  if (!text) return "Say why the task belongs to this milestone.";
  if (Array.from(text).length > MAX_TRANSFER_REASON)
    return `Use at most ${MAX_TRANSFER_REASON.toLocaleString("en-US")} characters.`;
  return null;
}

/** The move can be sent once the owner read for this task shows another milestone and the reason is valid. */
export function readyToTransfer(
  task: string | null,
  ownership: TaskOwnership | undefined,
  milestone: string,
  reason: string,
): boolean {
  return (
    task !== null &&
    ownership?.task === task &&
    movable(ownership, milestone).kind === "movable" &&
    transferReasonProblem(reason) === null
  );
}

export function transferBody(
  task: string,
  reason: string,
  human: string,
  requestKey: string,
): TransferTask {
  return {
    task,
    reason: reason.trim(),
    request_key: requestKey,
    expected_human: human,
  };
}

function detailReason(error: unknown): unknown {
  return error instanceof ApiError ? error.details.reason : undefined;
}

/** The text of a failed move, chosen by the code and its `details.reason`. */
export function transferFailure(error: unknown): string {
  if (unconfirmed(error))
    return "No confirmation arrived. Retry the identical request to find out whether the task moved.";
  switch (apiErrorCode(error)) {
    case "task_closed":
      return "The task is done or archived, so it stays with its milestone. Reopen a done task first; for an archived task, create a new task for the work that is still wanted.";
    case "task_not_found":
      return "No task has this id. Check the id on the board.";
    case "invalid_request":
      if (detailReason(error) === "not_owned")
        return "No milestone owns this task. Adopt it into this milestone instead.";
      if (detailReason(error) === "same_milestone")
        return "The task belongs to this milestone already.";
      break;
    case "goal_cancelled":
      return "This milestone's goal is cancelled. Move the task to a milestone of another goal.";
    case "goal_not_approved":
      return "This milestone's goal has no approved version. Move tasks only into an approved goal.";
    case "milestone_blocked":
      return detailReason(error) === "goal_achieved"
        ? "This goal version is achieved and takes no more work."
        : "This milestone is outside its goal's active version. Open the goal again.";
    case "dependency_cycle":
      return "The task's needs would reverse the milestone order. Choose a milestone that fits its needs, or change the dependency on the board.";
    case "goal_request_conflict":
      return "This request was already used for a different move. Close the dialog and start again.";
    case "auth_required":
      return "Sign in again as the person who opened the dialog, then try again.";
    case "human_required":
      return "Only a signed-in person can move a task.";
  }
  if (error instanceof ApiError && error.message) return error.message;
  return failureText(error);
}
