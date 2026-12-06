import type { TaskPlan } from "@/api/plans";
import type { TaskSummary } from "@/api/tasks";
import { statusLook, type StatusLook } from "@/features/task/text";
import { formatDateTime } from "@/format/time";
import { actorSegment, seg, type Segments } from "@/people/segments";

/** `Published Dec 3, 2026, 14:12:31 by @main`. The plan is published once the user approved it, so this is the time of the approval too. */
export function publishedLine(
  plan: Pick<TaskPlan, "author" | "published_at">,
): Segments {
  return seg`Published ${formatDateTime(plan.published_at)} by ${actorSegment(plan.author)}`;
}

/** A text of the plan as written, or null when it is empty, so no label stands before nothing. */
export function planText(text: string): string | null {
  const trimmed = text.trim();
  return trimmed === "" ? null : trimmed;
}

/** What a task shows of the plan it came from: nothing until the daemon names one, and nothing for a task without a plan. */
export type TaskPlanView =
  | { kind: "none" }
  | { kind: "failed" }
  | { kind: "plan"; plan: TaskPlan };

export function taskPlanView(
  data: TaskPlan | null | undefined,
  error: Error | null,
): TaskPlanView {
  if (data !== undefined) {
    return data === null ? { kind: "none" } : { kind: "plan", plan: data };
  }
  return error === null ? { kind: "none" } : { kind: "failed" };
}

export interface PlanTaskRow {
  task: string;
  /** The task's title; for a task off the task list, its key in the plan. */
  title: string;
  /** Null while the task list that may hold the task is being read. */
  status: StatusLook | "archived" | null;
}

/** The plan's tasks in the order the plan created them. The task list holds every task that is not archived, and a plan leaves out its deleted tasks, so a task the list lacks is archived. */
export function planTaskRows(
  plan: Pick<TaskPlan, "tasks">,
  tasks: readonly TaskSummary[],
  reading: boolean,
): PlanTaskRow[] {
  const listed = new Map(tasks.map((task) => [task.task, task]));
  return plan.tasks.map(({ id, key }) => {
    const found = listed.get(id);
    if (found === undefined) {
      return { task: id, title: key, status: reading ? null : "archived" };
    }
    return { task: id, title: found.title, status: statusLook(found.status) };
  });
}

/** The parts of a query's state that the plan view decides on. */
export interface Read<T> {
  data: T | undefined;
  error: Error | null;
  isFetching: boolean;
}

export type PlanView =
  | { kind: "loading" }
  | { kind: "failed"; failure: Error }
  | { kind: "missing" }
  | {
      kind: "loaded";
      plan: TaskPlan;
      rows: PlanTaskRow[];
      /** The error of a read again that failed; what the daemon sent last stays on screen. */
      failure: Error | null;
    };

/** The plan view reads the list of plans and the list of tasks. A name the cached plans lack counts as missing only once no newer list is on its way. */
export function planView(
  plans: Read<readonly TaskPlan[]>,
  tasks: Read<readonly TaskSummary[]>,
  name: string,
): PlanView {
  const plan = plans.data?.find((found) => found.name === name);
  const failure = plans.error ?? tasks.error;
  if (
    plans.data !== undefined &&
    plan === undefined &&
    plans.error === null &&
    !plans.isFetching
  ) {
    return { kind: "missing" };
  }
  if (plan === undefined || tasks.data === undefined) {
    return failure === null ? { kind: "loading" } : { kind: "failed", failure };
  }
  return {
    kind: "loaded",
    plan,
    rows: planTaskRows(plan, tasks.data, tasks.isFetching),
    failure,
  };
}
