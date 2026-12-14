import { api } from "./client";
import { unwrap } from "./result";
import { readPages, type Pages } from "./pages";
import type { components } from "./schema";

type Schemas = components["schemas"];

export type Revision = Schemas["RevisionView"];
/** A revision with its commit message and the files it changed against its parent. */
export type RevisionDetail = Schemas["RevisionDetailView"];
export type TreeEntry = Schemas["TreeEntryView"];
export type RevisionPath = Schemas["RevisionPathView"];
export type FileView = Schemas["FileContentView"];
export type RepositoryState = Schemas["RepositoryView"];
export type SharedState = Schemas["SharedView"];

const PAGE_SIZE = 200;

/** Main's head, the path of its read-only copy, and the newest revisions. */
export async function getRepository(
  slug: string,
  signal?: AbortSignal,
): Promise<RepositoryState> {
  return unwrap(
    api.GET("/api/v1/projects/{slug}/repository", {
      signal,
      params: { path: { slug } },
    }),
  );
}
/** The ignored paths every workspace links to, read-only, and the ignored paths no worker sees, by name. */
export async function getShared(
  slug: string,
  signal?: AbortSignal,
): Promise<SharedState> {
  return unwrap(
    api.GET("/api/v1/projects/{slug}/shared", {
      signal,
      params: { path: { slug } },
    }),
  );
}

/** A named human ends every Needs you item of shared files that changed during a worker's tool call, once they checked the files. */
export async function dismissSharedChanges(
  slug: string,
): Promise<Schemas["SharedChangesDismissed"]> {
  return unwrap(
    api.POST("/api/v1/projects/{slug}/shared/dismiss", {
      params: { path: { slug } },
    }),
  );
}
const MAX_PAGES = 5;

/** The main revisions, newest first, in at most `MAX_PAGES` pages of `PAGE_SIZE`; `more` says that older revisions were left out. */
export async function listRevisions(
  slug: string,
  signal?: AbortSignal,
): Promise<Pages<Revision>> {
  return readPages(async (before) => {
    const page = await unwrap(
      api.GET("/api/v1/projects/{slug}/revisions", {
        signal,
        params: { path: { slug }, query: { before, limit: PAGE_SIZE } },
      }),
    );
    return { items: page.revisions, next: page.before };
  }, MAX_PAGES);
}

/** One revision by its id, whether or not the listing reached it, with its commit message and changed files. Rejects with `revision_not_found` for a revision the project does not have. */
export async function getRevision(
  slug: string,
  revision: string,
  signal?: AbortSignal,
): Promise<RevisionDetail> {
  return unwrap(
    api.GET("/api/v1/projects/{slug}/revisions/{r}", {
      signal,
      params: { path: { slug, r: revision } },
    }),
  );
}

/** The entries of one directory (`""` is the root) in name order. Rejects with `revision_not_found` for a revision the project does not have. */
export async function getTree(
  slug: string,
  revision: string,
  dir: string,
  signal?: AbortSignal,
): Promise<TreeEntry[]> {
  const { entries } = await unwrap(
    api.GET("/api/v1/projects/{slug}/revisions/{r}/tree", {
      signal,
      params: { path: { slug, r: revision }, query: { path: dir } },
    }),
  );
  return entries;
}

/** One file. A binary or too-large file carries its size and hash and no text. */
export async function getFile(
  slug: string,
  revision: string,
  path: string,
  signal?: AbortSignal,
): Promise<FileView> {
  return unwrap(
    api.GET("/api/v1/projects/{slug}/revisions/{r}/file", {
      signal,
      params: { path: { slug, r: revision }, query: { path } },
    }),
  );
}

/** Every file and symlink path of a revision in path order, in one request. Rejects with `revision_not_found` for a revision the project does not have. */
export async function getRevisionPaths(
  slug: string,
  revision: string,
  signal?: AbortSignal,
): Promise<RevisionPath[]> {
  const { paths } = await unwrap(
    api.GET("/api/v1/projects/{slug}/revisions/{r}/paths", {
      signal,
      params: { path: { slug, r: revision } },
    }),
  );
  return paths;
}
