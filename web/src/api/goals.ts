import { infiniteQueryOptions, queryOptions } from "@tanstack/react-query";
import { api } from "./client";
import { keys } from "./keys";
import { unwrap } from "./result";
import type { components } from "./schema";

type Schemas = components["schemas"];
export type GoalDraft = Schemas["GoalDraftBody"];
export type DraftGoal = Schemas["DraftGoalBody"];
export type SubmitGoal = Schemas["SubmitGoalBody"];
export type DecideGoal = Schemas["DecideGoalBody"];
export type GoalVersion = Schemas["GoalVersionView"];
export type GoalProgress = Schemas["GoalProgress"];
export type LinkGoalEvidence = Schemas["LinkGoalEvidenceBody"];
export type Delegation = Schemas["DelegationBody"];
export type DelegationOperation = Schemas["DelegatedOpBody"];
export type DelegationTaskKind = Schemas["DelegatedKindBody"];
export type DelegationStanding = Schemas["DelegationStanding"];
export type ChangeDelegation = Schemas["GoalDelegationBody"];
type GoalPage = Schemas["GoalPageView"];

export const goalsQuery = (slug: string) =>
  infiniteQueryOptions({
    queryKey: keys.goals(slug),
    queryFn: ({ pageParam, signal }) =>
      unwrap<GoalPage>(
        api.GET("/api/v1/projects/{slug}/goals", {
          signal,
          params: { path: { slug }, query: { after: pageParam ?? undefined } },
        }),
      ),
    initialPageParam: null as string | null,
    getNextPageParam: (page: GoalPage) => page.next,
    staleTime: Infinity,
  });

export const goalQuery = (slug: string, goal: string, version?: number) =>
  queryOptions({
    queryKey:
      version === undefined
        ? keys.goal(slug, goal)
        : keys.goalVersion(slug, goal, version),
    queryFn: ({ signal }) =>
      unwrap<GoalVersion>(
        api.GET("/api/v1/projects/{slug}/goals/{goal}", {
          signal,
          params: { path: { slug, goal }, query: { version } },
        }),
      ),
    staleTime: Infinity,
  });

/** Always inspect the version on screen, even if a replacement draft exists. */
export const goalProgressQuery = (
  slug: string,
  goal: string,
  version: number,
) =>
  queryOptions({
    queryKey: keys.goalProgress(slug, goal, version),
    queryFn: ({ signal }) =>
      unwrap<GoalProgress>(
        api.GET("/api/v1/projects/{slug}/goals/{goal}/progress", {
          signal,
          params: { path: { slug, goal }, query: { version } },
        }),
      ),
    staleTime: Infinity,
  });

export function linkGoalEvidence(
  slug: string,
  goal: string,
  key: string,
  body: LinkGoalEvidence,
): Promise<GoalProgress> {
  return unwrap(
    api.POST("/api/v1/projects/{slug}/goals/{goal}/criteria/{key}/evidence", {
      params: { path: { slug, goal, key } },
      body,
    }),
  );
}

/** The last version containing the milestone, not necessarily its goal's latest version. */
export const milestoneQuery = (slug: string, id: string) =>
  queryOptions({
    queryKey: keys.milestone(slug, id),
    queryFn: ({ signal }) =>
      unwrap<GoalVersion>(
        api.GET("/api/v1/projects/{slug}/milestones/{id}", {
          signal,
          params: { path: { slug, id } },
        }),
      ),
    staleTime: Infinity,
  });

export function draftGoal(
  slug: string,
  goal: string | undefined,
  body: DraftGoal,
): Promise<GoalVersion> {
  return goal === undefined
    ? unwrap(
        api.POST("/api/v1/projects/{slug}/goals", {
          params: { path: { slug } },
          body,
        }),
      )
    : unwrap(
        api.POST("/api/v1/projects/{slug}/goals/{goal}/versions", {
          params: { path: { slug, goal } },
          body,
        }),
      );
}

export function reviewGoal(
  slug: string,
  goal: string,
  version: number,
  body: SubmitGoal | DecideGoal,
): Promise<GoalVersion> {
  const params = { path: { slug, goal, version } };
  return "action" in body
    ? unwrap(
        api.POST(
          "/api/v1/projects/{slug}/goals/{goal}/versions/{version}/decision",
          {
            params,
            body,
          },
        ),
      )
    : unwrap(
        api.POST(
          "/api/v1/projects/{slug}/goals/{goal}/versions/{version}/submit",
          {
            params,
            body,
          },
        ),
      );
}

/** Grants or withdraws the delegation of the active approved version. */
export function changeDelegation(
  slug: string,
  goal: string,
  version: number,
  body: ChangeDelegation,
): Promise<GoalVersion> {
  return unwrap(
    api.POST(
      "/api/v1/projects/{slug}/goals/{goal}/versions/{version}/delegation",
      { params: { path: { slug, goal, version } }, body },
    ),
  );
}
