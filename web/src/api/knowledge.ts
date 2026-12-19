import { queryOptions } from "@tanstack/react-query";
import { api } from "./client";
import { keys } from "./keys";
import { unwrap } from "./result";
import type { components } from "./schema";

type Schemas = components["schemas"];

export type KnowledgeEntry = Schemas["KnowledgeEntry"];
export type KnowledgeList = Schemas["KnowledgeList"];
export type KnowledgeStatus = Schemas["KnowledgeStatusName"];
export type KnowledgeAction = Schemas["KnowledgeActionName"];
export type KnowledgeDecisionBody = Schemas["KnowledgeDecisionBody"];
export type KnowledgeSwitch = Schemas["KnowledgeSwitchEntry"];
export type KnowledgeCorrectionBody = Schemas["KnowledgeCorrectionBody"];

/** Every entry of the project, newest first, with its origin and decisions. */
export function listKnowledge(
  slug: string,
  signal?: AbortSignal,
): Promise<KnowledgeList> {
  return unwrap(
    api.GET("/api/v1/projects/{slug}/knowledge", {
      signal,
      params: { path: { slug } },
    }),
  );
}

/** A named human's decision; the answer is the entry after it. */
export function decideKnowledge(
  slug: string,
  id: string,
  body: KnowledgeDecisionBody,
): Promise<KnowledgeEntry> {
  return unwrap(
    api.POST("/api/v1/projects/{slug}/knowledge/{id}/decision", {
      params: { path: { slug, id } },
      body,
    }),
  );
}

/** A named human's corrected text of an entry; the answer is the new, verified entry, which supersedes the old one. */
export function correctKnowledge(
  slug: string,
  id: string,
  body: KnowledgeCorrectionBody,
): Promise<KnowledgeEntry> {
  return unwrap(
    api.POST("/api/v1/projects/{slug}/knowledge/{id}/correction", {
      params: { path: { slug, id } },
      body,
    }),
  );
}

/** A named human turns knowledge on or off for the project's agents; the answer is the setting after the choice. */
export function setKnowledgeSwitch(
  slug: string,
  enabled: boolean,
): Promise<KnowledgeSwitch> {
  return unwrap(
    api.PUT("/api/v1/projects/{slug}/knowledge-switch", {
      params: { path: { slug } },
      body: { enabled },
    }),
  );
}

/** The knowledge events read it again. */
export const knowledgeQuery = (slug: string) =>
  queryOptions({
    queryKey: keys.knowledge(slug),
    queryFn: ({ signal }) => listKnowledge(slug, signal),
    staleTime: Infinity,
  });
