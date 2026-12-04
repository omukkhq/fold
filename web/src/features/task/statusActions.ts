import { ApiError, apiErrorCode, apiErrorReason } from "@/api/errors";
import { backToTodo, reopenTask, type TaskDetail } from "@/api/tasks";
import { failureText } from "@/format/failure";
import { describeError } from "./errors";
import { leadCheck } from "./leadCheck";

/** Whether the daemon accepts Back to To-do: a worker holds the claim, the task is neither Done nor archived, and no report waits for a lead check. */
export function canSendBack(
  task: Pick<
    TaskDetail,
    "claims" | "status" | "archived_at" | "kind" | "reports"
  >,
): boolean {
  return (
    task.claims.length > 0 &&
    task.status !== "done" &&
    task.archived_at === null &&
    leadCheck(task)?.state !== "waiting"
  );
}

/** Whether the daemon accepts Reopen: a Done human task that is not archived and is not a linked checklist item of a Done task. */
export function canReopen(
  task: Pick<TaskDetail, "kind" | "status" | "archived_at" | "dependencies">,
): boolean {
  return (
    task.kind === "human" &&
    task.status === "done" &&
    task.archived_at === null &&
    !task.dependencies.some(
      (edge) =>
        edge.direction === "needed_by" &&
        edge.origin === "checklist" &&
        edge.status === "done",
    )
  );
}

/** One of the two writes that take a task's status back, with the words of its confirm dialog. */
export interface StatusAction {
  write: (slug: string, task: string) => Promise<void>;
  title: (task: string) => string;
  description: string;
  confirm: string;
  pending: string;
  variant: "primary" | "danger";
  failureTitle: string;
  /** The sentence for a refused write, by its code and `details.reason`. */
  refusal: (error: unknown) => string;
}

function sharedRefusal(error: unknown): string {
  return describeError(error)?.text ?? failureText(error);
}

export const BACK_TO_TODO: StatusAction = {
  write: backToTodo,
  title: (task) => `Send ${task} back to To-do?`,
  description:
    "fold stops the claim holder's running task worker and releases the claim. It closes an open proposal and removes the workspace, after a final checkpoint of the files that it did not record.",
  confirm: "Send back to To-do",
  pending: "Sending back to To-do…",
  variant: "danger",
  failureTitle: "fold could not send the task back.",
  refusal: (error) => {
    if (apiErrorCode(error) === "not_claimed") {
      return "Nobody holds the task now, so there is no work to send back.";
    }
    if (
      apiErrorCode(error) === "invalid_request" &&
      apiErrorReason(error) === "reported"
    ) {
      return "A report waits for a lead check. Complete the task or send the report back first.";
    }
    return sharedRefusal(error);
  },
};

function doneParent(error: unknown): string {
  const parent = error instanceof ApiError ? error.details.parent : undefined;
  return typeof parent === "string" ? parent : "a task";
}

export const REOPEN: StatusAction = {
  write: reopenTask,
  title: (task) => `Reopen ${task}?`,
  description:
    "The task leaves Done and its completion is reversed. The tasks that need it wait for it again.",
  confirm: "Reopen task",
  pending: "Reopening task…",
  variant: "primary",
  failureTitle: "fold could not reopen the task.",
  refusal: (error) => {
    switch (apiErrorCode(error)) {
      case "task_kind_mismatch":
        return "Only a task that a person does can be reopened.";
      case "task_not_done":
        return "The task is not Done, so there is nothing to reopen.";
    }
    if (
      apiErrorCode(error) === "task_closed" &&
      apiErrorReason(error) === "done_parent"
    ) {
      return `This task is a checklist item of ${doneParent(error)}, which is Done, so it cannot be reopened.`;
    }
    return sharedRefusal(error);
  },
};
