import { infiniteQueryOptions, queryOptions } from "@tanstack/react-query";
import { api } from "./client";
import { keys } from "./keys";
import { unwrap } from "./result";
import type { components } from "./schema";

type Schemas = components["schemas"];
export type PlanSummary = Schemas["PlanCandidateSummary"];
export type PlanCandidate = Schemas["PlanCandidateView"];
export type PlanDecision = Schemas["PlanDecisionBody"];
type PlanPage = Schemas["PlanCandidatePage"];

function planPage(
  slug: string,
  pending: boolean,
  after: string | null,
  signal: AbortSignal,
) {
  return unwrap<PlanPage>(
    api.GET("/api/v1/projects/{slug}/main/plans", {
      signal,
      params: {
        path: { slug },
        query: {
          pending_only: pending,
          after: after ?? undefined,
          limit: pending ? 100 : undefined,
        },
      },
    }),
  );
}

/** Inbox and Messages count all outstanding decisions, never just the first page. */
export const pendingPlansQuery = (slug: string) =>
  queryOptions({
    queryKey: [...keys.planCandidates(slug), "pending"],
    queryFn: async ({ signal }) => {
      let page = await planPage(slug, true, null, signal);
      const plans = page.plans;
      while (page.next !== null) {
        page = await planPage(slug, true, page.next, signal);
        plans.push(...page.plans);
      }
      return plans;
    },
    staleTime: Infinity,
  });

export const allPlansQuery = (slug: string) =>
  infiniteQueryOptions({
    queryKey: [...keys.planCandidates(slug), "all"],
    queryFn: ({ pageParam, signal }) =>
      planPage(slug, false, pageParam, signal),
    initialPageParam: null as string | null,
    getNextPageParam: (page: PlanPage) => page.next,
    staleTime: Infinity,
  });

/** The tasks are frozen, but latest_version and the receipt can change. */
export const planCandidateQuery = (
  slug: string,
  name: string,
  version: number,
) =>
  queryOptions({
    queryKey: [...keys.planCandidates(slug), "version", name, version],
    queryFn: ({ signal }) =>
      unwrap<PlanCandidate>(
        api.GET(
          "/api/v1/projects/{slug}/main/plans/{name}/versions/{version}",
          {
            signal,
            params: { path: { slug, name, version } },
          },
        ),
      ),
    staleTime: Infinity,
  });

export const milestonePlansQuery = (slug: string, id: string) =>
  queryOptions({
    queryKey: [...keys.planCandidates(slug), "milestone", id],
    queryFn: ({ signal }) =>
      unwrap<Schemas["MilestonePlansView"]>(
        api.GET("/api/v1/projects/{slug}/milestones/{id}/plans", {
          signal,
          params: { path: { slug, id } },
        }),
      ),
    staleTime: Infinity,
  });

export function decidePlan(
  slug: string,
  name: string,
  version: number,
  body: PlanDecision,
) {
  return unwrap<PlanCandidate>(
    api.POST(
      "/api/v1/projects/{slug}/main/plans/{name}/versions/{version}/decision",
      { params: { path: { slug, name, version } }, body },
    ),
  );
}
