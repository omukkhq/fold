import { api } from "./client";
import { unwrap } from "./result";
import type { components } from "./schema";

type Schemas = components["schemas"];

export type WorkspaceState = Schemas["WorkspaceStateView"];
export type AttentionKind = Schemas["AttentionKind"];
/** The daemon decides attention; the web only shows it. */
export type AttentionItem = Schemas["AttentionItem"];
/** A workspace with its live state when the list was read (null when not attached) and the attention items of its task. */
export type WorkspaceEntry = Schemas["WorkspaceEntryView"];
/** The working changes of an active workspace after a full scan, with its watch mode and the files the scan could not read. */
export type WorkspaceChanges = Schemas["WorkspaceChangesView"];

/** A live workspace with the recorded work main does not hold yet: its changesets newest first and its newest checkpoint. */
export type WaitingWorkspace = Schemas["WaitingWorkspaceView"];

/** The live main workspace first, then the active and missing task workspaces by id, each with the recorded work main does not hold yet. */
export async function listWaitingChanges(
  slug: string,
  signal?: AbortSignal,
): Promise<WaitingWorkspace[]> {
  const { workspaces } = await unwrap(
    api.GET("/api/v1/projects/{slug}/waiting-changes", {
      signal,
      params: { path: { slug } },
    }),
  );
  return workspaces;
}

/** The project's active and missing task workspaces, by id. */
export async function listWorkspaces(
  slug: string,
  signal?: AbortSignal,
): Promise<WorkspaceEntry[]> {
  const { workspaces } = await unwrap(
    api.GET("/api/v1/projects/{slug}/workspaces", {
      signal,
      params: { path: { slug } },
    }),
  );
  return workspaces;
}

/** The entries of one directory (`""` is the root) of an active workspace's working files, in name order. Rejects with `workspace_not_active` for a workspace that is not active. */
export async function getWorkspaceTree(
  slug: string,
  id: string,
  dir: string,
  signal?: AbortSignal,
): Promise<Schemas["WorkspaceTreeEntryView"][]> {
  const { entries } = await unwrap(
    api.GET("/api/v1/projects/{slug}/workspaces/{id}/tree", {
      signal,
      params: { path: { slug, id }, query: { path: dir } },
    }),
  );
  return entries;
}

/** One workspace in any state. Rejects with `workspace_not_found`. */
export async function getWorkspace(
  slug: string,
  id: string,
  signal?: AbortSignal,
): Promise<WorkspaceEntry> {
  return unwrap(
    api.GET("/api/v1/projects/{slug}/workspaces/{id}", {
      signal,
      params: { path: { slug, id } },
    }),
  );
}

/** Rejects with `workspace_not_active` for a missing or closed workspace. */
export async function getWorkspaceChanges(
  slug: string,
  id: string,
): Promise<WorkspaceChanges> {
  return unwrap(
    api.GET("/api/v1/projects/{slug}/workspaces/{id}/changes", {
      params: { path: { slug, id } },
    }),
  );
}
