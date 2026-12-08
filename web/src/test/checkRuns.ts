import type { ListedCheckRun, QueuedCheckRun } from "@/api/checkRuns";

/** The fixture epoch in UTC milliseconds. */
export const RUN_T0 = 1_760_000_000_000;

/** A passed proposal-stage run of `T-3`, started `id` seconds after the fixture epoch. */
export function listedRun(
  id: number,
  fields: Partial<ListedCheckRun> = {},
): ListedCheckRun {
  return {
    id: `cr-${String(id)}`,
    stage: "proposal",
    purpose: "create_proposal",
    state: "passed",
    reason: null,
    title: "Add the Checks tab",
    started_by: "web-worker-51",
    base: "r7",
    created_at: RUN_T0 + id * 1_000,
    finished_at: RUN_T0 + id * 1_000 + 500,
    task: "T-3",
    task_title: "A Checks tab",
    proposal: null,
    version: null,
    changeset: null,
    batch: null,
    failed_checks: [],
    cancelled_by: null,
    cancel_cause: null,
    ...fields,
  };
}

/** An approved proposal that waits next in the automatic queue. */
export function queuedRun(
  fields: Partial<QueuedCheckRun> = {},
): QueuedCheckRun {
  return {
    queue: "automatic",
    title: "Add the Checks tab",
    started_by: "fold",
    requested_at: null,
    task: "T-3",
    task_title: "A Checks tab",
    proposal: "P-4",
    version: 2,
    changeset: null,
    batch: null,
    position: 1,
    wait: "next",
    behind_run: null,
    ahead: null,
    estimated_start: null,
    ...fields,
  };
}
