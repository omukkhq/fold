import { api } from "./client";
import { unwrap } from "./result";
import type { components } from "./schema";

export type ConflictReport = components["schemas"]["ProjectConflictReport"];
export type LivePair = components["schemas"]["LivePairView"];
export type PathConflicts = components["schemas"]["PathConflictsView"];

/** The project's conflict report from stored ids and paths. Rejects with `project_not_found` or `project_unavailable`. */
export async function getConflictReport(
  slug: string,
  signal?: AbortSignal,
): Promise<ConflictReport> {
  return unwrap(
    api.GET("/api/v1/projects/{slug}/conflicts", {
      signal,
      params: { path: { slug } },
    }),
  );
}
