import { queryOptions } from "@tanstack/react-query";
import { api } from "./client";
import { keys } from "./keys";
import { unwrap } from "./result";
import type { components } from "./schema";

export type TaskPlan = components["schemas"]["TaskPlanRecord"];

/** The published plans, oldest first. */
export async function listTaskPlans(slug: string): Promise<TaskPlan[]> {
  const { plans } = await unwrap(
    api.GET("/api/v1/projects/{slug}/task-plans", {
      params: { path: { slug } },
    }),
  );
  return plans;
}

/** The published plan the task came from; null for a task that no plan created. */
export async function getPlanOfTask(
  slug: string,
  task: string,
): Promise<TaskPlan | null> {
  const { plan } = await unwrap(
    api.GET("/api/v1/projects/{slug}/tasks/{id}/plan", {
      params: { path: { slug, id: task } },
    }),
  );
  return plan;
}

/** The event stream keeps the plans fresh, so a cached answer never goes stale by time. */
export const taskPlansQuery = (slug: string) =>
  queryOptions({
    queryKey: keys.taskPlans(slug),
    queryFn: () => listTaskPlans(slug),
    staleTime: Infinity,
  });

export const planOfTaskQuery = (slug: string, task: string) =>
  queryOptions({
    queryKey: keys.taskPlan(slug, task),
    queryFn: () => getPlanOfTask(slug, task),
    staleTime: Infinity,
  });
