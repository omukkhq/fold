import { queryOptions } from "@tanstack/react-query";
import { api } from "./client";
import { keys } from "./keys";
import { unwrap } from "./result";
import type { components } from "./schema";

type Schemas = components["schemas"];

export type ProjectCost = Schemas["ProjectCostView"];
export type TaskCost = Schemas["TaskCostView"];
export type GoalCost = Schemas["GoalCostView"];
export type TaskWorkerCost = Schemas["TaskWorkerCost"];
export type CostSlot = Schemas["CostSlot"];
export type WorkerCost = Schemas["WorkerCost"];
export type TokenCounts = Schemas["TokenCounts"];

/** What the project's supervised workers cost since `since` (UTC milliseconds), or in all with `null`. */
export function getProjectCost(
  slug: string,
  since: number | null,
  signal?: AbortSignal,
): Promise<ProjectCost> {
  return unwrap(
    api.GET("/api/v1/projects/{slug}/cost", {
      signal,
      params: {
        path: { slug },
        query: since === null ? {} : { since },
      },
    }),
  );
}

/** What one task cost, per worker that built it or reviewed one of its proposals. Rejects with `task_not_found`. */
export function getTaskCost(
  slug: string,
  task: string,
  signal?: AbortSignal,
): Promise<TaskCost> {
  return unwrap(
    api.GET("/api/v1/projects/{slug}/cost/tasks/{id}", {
      signal,
      params: { path: { slug, id: task } },
    }),
  );
}

export type ConnectionUsageList = Schemas["ConnectionUsageList"];

/** The usage of each host login across the projects of the daemon since `since` (UTC milliseconds), or in all with `null`. */
export function getConnectionUsage(
  since: number | null,
  signal?: AbortSignal,
): Promise<ConnectionUsageList> {
  return unwrap(
    api.GET("/api/v1/connections/usage", {
      signal,
      params: { query: since === null ? {} : { since } },
    }),
  );
}

/** The login usage of one range of a project's Cost tab. */
export const connectionUsageQuery = (
  slug: string,
  range: string,
  since: number | null,
) =>
  queryOptions({
    queryKey: keys.connectionUsage(slug, range, since),
    queryFn: ({ signal }) => getConnectionUsage(since, signal),
    staleTime: Infinity,
  });

/** The cost of one range of the cost view; `since` is the range's start, which the caller reads from the viewer's clock. The end of a worker's turn refreshes it. */
export const projectCostQuery = (
  slug: string,
  range: string,
  since: number | null,
) =>
  queryOptions({
    queryKey: keys.projectCost(slug, range, since),
    queryFn: ({ signal }) => getProjectCost(slug, since, signal),
    staleTime: Infinity,
  });

export const taskCostQuery = (slug: string, task: string) =>
  queryOptions({
    queryKey: keys.taskCost(slug, task),
    queryFn: ({ signal }) => getTaskCost(slug, task, signal),
    staleTime: Infinity,
  });

/** What the work on one goal cost: its own turns and those of its tasks without a recorded owner. Rejects with `not_found`. */
export function getGoalCost(
  slug: string,
  goal: string,
  signal?: AbortSignal,
): Promise<GoalCost> {
  return unwrap(
    api.GET("/api/v1/projects/{slug}/goals/{goal}/cost", {
      signal,
      params: { path: { slug, goal } },
    }),
  );
}

export const goalCostQuery = (slug: string, goal: string) =>
  queryOptions({
    queryKey: keys.goalCost(slug, goal),
    queryFn: ({ signal }) => getGoalCost(slug, goal, signal),
    staleTime: Infinity,
  });
