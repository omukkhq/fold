import { queryOptions } from "@tanstack/react-query";
import { keys } from "./keys";
import { getWorkspaceTree, listWaitingChanges } from "./workspaces";
import {
  getChangedSharedFiles,
  getFolderComparison,
  getFolderFileDiff,
} from "./folderDiff";
import {
  getFile,
  getRepository,
  getRevision,
  getRevisionPaths,
  getShared,
  getTree,
  listRevisions,
} from "./repository";

export const repositoryQuery = (slug: string) =>
  queryOptions({
    queryKey: [...keys.repository(slug), "state"] as const,
    queryFn: ({ signal }) => getRepository(slug, signal),
  });

export const sharedQuery = (slug: string) =>
  queryOptions({
    queryKey: keys.shared(slug),
    queryFn: ({ signal }) => getShared(slug, signal),
  });

export const folderDiffQuery = (slug: string) =>
  queryOptions({
    queryKey: keys.folderDiff(slug),
    queryFn: ({ signal }) => getFolderComparison(slug, signal),
  });

export const folderFileDiffQuery = (slug: string, path: string) =>
  queryOptions({
    queryKey: keys.folderFileDiff(slug, path),
    queryFn: ({ signal }) => getFolderFileDiff(slug, path, signal),
  });

export const sharedChangesQuery = (slug: string) =>
  queryOptions({
    queryKey: keys.sharedChanges(slug),
    queryFn: ({ signal }) => getChangedSharedFiles(slug, signal),
  });

export const revisionsQuery = (slug: string) =>
  queryOptions({
    queryKey: [...keys.repository(slug), "revisions"] as const,
    queryFn: ({ signal }) => listRevisions(slug, signal),
  });

export const revisionQuery = (slug: string, revision: string) =>
  queryOptions({
    queryKey: [...keys.repository(slug), "revision", revision] as const,
    queryFn: ({ signal }) => getRevision(slug, revision, signal),
  });

export const treeQuery = (slug: string, revision: string, dir: string) =>
  queryOptions({
    queryKey: keys.revisionTree(slug, revision, dir),
    queryFn: ({ signal }) => getTree(slug, revision, dir, signal),
    staleTime: Infinity,
  });

export const pathsQuery = (slug: string, revision: string) =>
  queryOptions({
    queryKey: keys.revisionPaths(slug, revision),
    queryFn: ({ signal }) => getRevisionPaths(slug, revision, signal),
    staleTime: Infinity,
  });

export const fileQuery = (slug: string, revision: string, path: string) =>
  queryOptions({
    queryKey: keys.revisionFile(slug, revision, path),
    queryFn: ({ signal }) => getFile(slug, revision, path, signal),
    staleTime: Infinity,
  });

export const waitingChangesQuery = (slug: string) =>
  queryOptions({
    queryKey: keys.waitingChanges(slug),
    queryFn: ({ signal }) => listWaitingChanges(slug, signal),
  });

export const workspaceTreeQuery = (
  slug: string,
  workspace: string,
  dir: string,
) =>
  queryOptions({
    queryKey: [...keys.workspace(slug, workspace), "tree", dir] as const,
    queryFn: ({ signal }) => getWorkspaceTree(slug, workspace, dir, signal),
  });
