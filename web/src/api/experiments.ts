import { queryOptions } from "@tanstack/react-query";
import { api } from "./client";
import { keys } from "./keys";
import { unwrap } from "./result";
import type { components } from "./schema";

type Schemas = components["schemas"];

export type Experiment = Schemas["ExperimentEntry"];
export type ExperimentArm = Schemas["ExperimentArmView"];
export type ExperimentList = Schemas["ExperimentList"];

/** Every experiment of the project with each arm's numbers, newest first. */
export function getExperiments(
  slug: string,
  signal?: AbortSignal,
): Promise<ExperimentList> {
  return unwrap(
    api.GET("/api/v1/projects/{slug}/experiments", {
      signal,
      params: { path: { slug } },
    }),
  );
}

/** The end of a worker's turn and the experiment events read it again. */
export const experimentsQuery = (slug: string) =>
  queryOptions({
    queryKey: keys.experiments(slug),
    queryFn: ({ signal }) => getExperiments(slug, signal),
    staleTime: Infinity,
  });
