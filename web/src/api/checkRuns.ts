import { api } from "./client";
import { unwrap } from "./result";
import type { components, operations } from "./schema";

type Schemas = components["schemas"];

/** One page of the project's check runs, with the waiting integrations on the first page. */
export type CheckRunList = Schemas["CheckRunList"];
export type ListedCheckRun = Schemas["ListedCheckRun"];
export type QueuedCheckRun = Schemas["QueuedCheckRun"];
export type CheckStage = Schemas["CheckStage"];
export type CheckPurpose = Schemas["CheckPurpose"];

/** The filters of the list; `before` and `limit` are the cursor's, so a filter set names one list. */
export type CheckRunFilters = Omit<
  NonNullable<operations["list_check_runs"]["parameters"]["query"]>,
  "before" | "limit"
>;

/** One page of runs older than `before`, newest first; the first page, without `before`, also carries the queued integrations. Rejects with `invalid_id` or `invalid_request` for a filter the daemon cannot read. */
export async function listCheckRuns(
  slug: string,
  filters: CheckRunFilters,
  before: string | null,
  signal?: AbortSignal,
): Promise<CheckRunList> {
  return unwrap(
    api.GET("/api/v1/projects/{slug}/check-runs", {
      signal,
      params: {
        path: { slug },
        query: before === null ? filters : { ...filters, before },
      },
    }),
  );
}
