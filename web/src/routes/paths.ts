import type { IdKind } from "@/format/ids";

/** `/p/<slug>` followed by the segments, each one encoded as a single path segment. */
export function projectPath(slug: string, ...segments: string[]): string {
  return `/p/${[slug, ...segments].map(encodeURIComponent).join("/")}`;
}

/** The path with its query string, or the path alone when the query is empty. */
export function withQuery(
  path: string,
  query: URLSearchParams | Record<string, string>,
): string {
  const text = new URLSearchParams(query).toString();
  return text === "" ? path : `${path}?${text}`;
}

/** A decision opens only the version named by its link. */
export function planReviewPath(slug: string, name: string, version: number) {
  return projectPath(slug, "plan-reviews", name, String(version));
}

/** The view of a published plan, which lists the tasks it created. */
export function planPath(slug: string, name: string): string {
  return projectPath(slug, "plans", name);
}

/** Pin a milestone to the version that defined its prerequisites, even if a later draft removes it. */
export function goalPath(
  slug: string,
  goal: string,
  version?: number,
  milestone?: string,
): string {
  const path = projectPath(slug, "goals", goal);
  if (version === undefined) return path;
  const query = new URLSearchParams({ version: String(version) });
  if (milestone !== undefined) query.set("milestone", milestone);
  return withQuery(path, query);
}

/** The screen of a public id; a changeset, a checkpoint and a workspace open as the diff of that state against its base, which the diff screen resolves from `to` alone. */
export function idHref(slug: string, kind: IdKind, id: string): string {
  switch (kind) {
    case "goal":
      return goalPath(slug, id);
    case "milestone":
      return projectPath(slug, "milestones", id);
    case "task":
      return projectPath(slug, "t", id);
    case "proposal":
      return projectPath(slug, "proposals", id);
    case "request":
      return projectPath(slug, "requests", id);
    case "revision":
      return withQuery(projectPath(slug, "repository"), { revision: id });
    case "message":
      return withQuery(projectPath(slug, "messages"), { thread: id });
    case "checkrun":
      return projectPath(slug, "runs", id);
    case "batch":
      return projectPath(slug, "batches", id);
    case "question":
      return withQuery(projectPath(slug, "agents"), { question: id });
    case "changeset":
    case "workspace":
    case "checkpoint":
      return withQuery(projectPath(slug, "diff"), { to: id });
  }
}
