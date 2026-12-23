import { infiniteQueryOptions, queryOptions } from "@tanstack/react-query";
import { api } from "./client";
import { keys } from "./keys";
import { unwrap } from "./result";
import type { components, paths } from "./schema";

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
export type AdoptionPreview = Schemas["AdoptionPreviewView"];
export type AdoptionTask = Schemas["AdoptionTaskView"];
export type AdoptionGroup = Schemas["AdoptionGroupView"];
export type TaskOwnership = Schemas["TaskOwnershipView"];
export type TransferTask = Schemas["TransferTaskBody"];
type TaskTransfer = Schemas["TaskTransferView"];
export type AdoptTasks = Schemas["AdoptTasksBody"];
type PlanCandidate = Schemas["PlanCandidateView"];
export type GoalLifecycle = Schemas["GoalLifecycleView"];
export type GoalImpact = Schemas["GoalImpactView"];
export type GoalControlOutcome = Schemas["GoalControlOutcome"];
export type GoalControlBody = Schemas["GoalControlBody"];
export type CancelGoalBody = Schemas["CancelGoalBody"];
type GoalPage = Schemas["GoalPageView"];
export type GoalHistory = Schemas["GoalHistoryView"];
export type GoalHistoryEntry = Schemas["GoalHistoryEntry"];
export type MilestoneReplans = Schemas["MilestoneReplansView"];
export type Replan = Schemas["ReplanView"];

/** Which goals a list holds; the daemon applies it, so a page never shows a tab empty while a match waits on a later page. */
export type GoalListFilter = NonNullable<
  NonNullable<
    paths["/api/v1/projects/{slug}/goals"]["get"]["parameters"]["query"]
  >["filter"]
>;

/** Under the goal list prefix, so every goal event reads each filter again. */
export const goalsQuery = (slug: string, filter: GoalListFilter = "all") =>
  infiniteQueryOptions({
    queryKey: [...keys.goals(slug), filter],
    queryFn: ({ pageParam, signal }) =>
      unwrap<GoalPage>(
        api.GET("/api/v1/projects/{slug}/goals", {
          signal,
          params: {
            path: { slug },
            query: {
              after: pageParam ?? undefined,
              filter: filter === "all" ? undefined : filter,
            },
          },
        }),
      ),
    initialPageParam: null as string | null,
    getNextPageParam: (page: GoalPage) => page.next,
    staleTime: Infinity,
  });

/** Whether a person approved a version of any goal of the project, read as one goal, outside the cache so the answer is never older than the read. */
export async function hasApprovedGoal(slug: string): Promise<boolean> {
  const page = await unwrap<GoalPage>(
    api.GET("/api/v1/projects/{slug}/goals", {
      params: { path: { slug }, query: { filter: "approved", limit: 1 } },
    }),
  );
  return page.goals.length > 0;
}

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

/** The adoption preview of a milestone: every task that can join, or with `tasks` exactly those, with the digest an adoption of them returns. A dialog reads it when it opens and again for each selection; the stream does not cover it. */
export const adoptionPreviewQuery = (
  slug: string,
  goal: string,
  milestone: string,
  tasks?: string[],
) =>
  queryOptions({
    queryKey: keys.adoptionPreview(
      slug,
      goal,
      milestone,
      tasks?.join(",") ?? "",
    ),
    queryFn: ({ signal }) =>
      unwrap<AdoptionPreview>(
        api.GET("/api/v1/projects/{slug}/goals/{goal}/adoption-preview", {
          signal,
          params: {
            path: { slug, goal },
            query: { milestone, tasks: tasks?.join(",") },
          },
        }),
      ),
    staleTime: 0,
  });

/** Adopts exactly the tasks of a preview as the signed-in person. */
export function adoptTasks(
  slug: string,
  milestone: string,
  body: AdoptTasks,
): Promise<PlanCandidate> {
  return unwrap(
    api.POST("/api/v1/projects/{slug}/milestones/{id}/adoptions", {
      params: { path: { slug, id: milestone } },
      body,
    }),
  );
}

/** Which milestone owns a task now, under the task's key, so the event of a move reads it again. */
export const taskOwnershipQuery = (slug: string, task: string) =>
  queryOptions({
    queryKey: keys.taskOwnership(slug, task),
    queryFn: ({ signal }) =>
      unwrap<TaskOwnership>(
        api.GET("/api/v1/projects/{slug}/tasks/{task}/ownership", {
          signal,
          params: { path: { slug, task } },
        }),
      ),
  });

export function transferTask(
  slug: string,
  milestone: string,
  body: TransferTask,
): Promise<TaskTransfer> {
  return unwrap(
    api.POST("/api/v1/projects/{slug}/milestones/{id}/transfers", {
      params: { path: { slug, id: milestone } },
      body,
    }),
  );
}

/** What a cancellation would leave for a person, with the digest the cancellation confirms; always read fresh. */
export const goalCancelPreviewQuery = (slug: string, goal: string) =>
  queryOptions({
    queryKey: keys.goalCancelPreview(slug, goal),
    queryFn: ({ signal }) =>
      unwrap<GoalImpact>(
        api.GET("/api/v1/projects/{slug}/goals/{goal}/cancel-preview", {
          signal,
          params: { path: { slug, goal } },
        }),
      ),
    staleTime: 0,
  });

export function pauseGoal(
  slug: string,
  goal: string,
  body: GoalControlBody,
): Promise<GoalControlOutcome> {
  return unwrap(
    api.POST("/api/v1/projects/{slug}/goals/{goal}/pause", {
      params: { path: { slug, goal } },
      body,
    }),
  );
}

export function resumeGoal(
  slug: string,
  goal: string,
  body: GoalControlBody,
): Promise<GoalControlOutcome> {
  return unwrap(
    api.POST("/api/v1/projects/{slug}/goals/{goal}/resume", {
      params: { path: { slug, goal } },
      body,
    }),
  );
}

export function cancelGoal(
  slug: string,
  goal: string,
  body: CancelGoalBody,
): Promise<GoalControlOutcome> {
  return unwrap(
    api.POST("/api/v1/projects/{slug}/goals/{goal}/cancel", {
      params: { path: { slug, goal } },
      body,
    }),
  );
}

/** A goal's history in time order: versions, reviews, delegation grants and withdrawals, plan publications and returns, achievements and regressions. */
export const goalHistoryQuery = (slug: string, goal: string) =>
  infiniteQueryOptions({
    queryKey: keys.goalHistory(slug, goal),
    queryFn: ({ pageParam, signal }) =>
      unwrap<GoalHistory>(
        api.GET("/api/v1/projects/{slug}/goals/{goal}/history", {
          signal,
          params: {
            path: { slug, goal },
            query: { after: pageParam ?? undefined },
          },
        }),
      ),
    initialPageParam: null as number | null,
    getNextPageParam: (page: GoalHistory) => page.next,
    staleTime: Infinity,
  });

/** The published revisions of a milestone, under the plan candidates so every plan and milestone event reads them again. */
export const milestoneReplansQuery = (slug: string, id: string) =>
  queryOptions({
    queryKey: [...keys.planCandidates(slug), "replans", id],
    queryFn: ({ signal }) =>
      unwrap<MilestoneReplans>(
        api.GET("/api/v1/projects/{slug}/milestones/{id}/replans", {
          signal,
          params: { path: { slug, id } },
        }),
      ),
    staleTime: Infinity,
  });
