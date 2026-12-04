import { parseId } from "../../format/ids";
import { isCleanPath } from "../../mentions/parse";

export interface RepositorySearch {
  /** The revision to open, for example `r17`. */
  revision?: string;
  /** A file to open, as an `@` mention names it, for example `web/src/board.ts`. */
  path?: string;
  /** The 1-based line of `path` to select and show, such as the first line a request was made on. */
  line?: number;
  /** The view under the header; absent for Files, so every older link opens the files. */
  view?: "history";
}

/** The two views of the repository screen, as the tabs name them. */
export type RepositoryView = "files" | "history";

export function isRepositoryView(value: string): value is RepositoryView {
  return value === "files" || value === "history";
}

/** The view a search opens. */
export function viewOf(search: RepositorySearch): RepositoryView {
  return search.view ?? "files";
}

/** The search after a tab switch: the revision and the open file at its line stay, so switching back finds them again. */
export function viewSearch(
  search: RepositorySearch,
  view: RepositoryView,
): RepositorySearch {
  const rest: RepositorySearch = { ...search };
  delete rest.view;
  return view === "history" ? { ...rest, view } : rest;
}

/** The search after a revision pick: the view stays, and the open file and line go, because the file may not exist at that revision. */
export function revisionSearch(
  search: RepositorySearch,
  revision: string,
): RepositorySearch {
  return search.view === undefined
    ? { revision }
    : { revision, view: search.view };
}

/** The search after a file is opened by its path: the revision and the view stay, and the line goes, because it named a line of the file that was open. */
export function pathSearch(
  search: RepositorySearch,
  path: string,
): RepositorySearch {
  const rest: RepositorySearch = { ...search, path };
  delete rest.line;
  return rest;
}

/** Keeps `revision` only when it is exactly one revision id, `path` only when it is relative and normalised, `line` only as a positive whole number beside a path, and `view` only as `history`; any other value is ignored. */
export function parseRepositorySearch(
  search: Record<string, unknown>,
): RepositorySearch {
  const { revision, path } = search;
  const cleanPath = typeof path === "string" && isCleanPath(path) ? path : null;
  const line = cleanPath === null ? null : lineNumber(search.line);
  return {
    ...(typeof revision === "string" && parseId(revision)?.kind === "revision"
      ? { revision }
      : {}),
    ...(cleanPath === null ? {} : { path: cleanPath }),
    ...(line === null ? {} : { line }),
    ...(search.view === "history" ? { view: "history" as const } : {}),
  };
}

/** The router reads `line=12` as the number 12; a hand-written address may still hold it as text. */
function lineNumber(value: unknown): number | null {
  const text =
    typeof value === "number"
      ? String(value)
      : typeof value === "string"
        ? value
        : "";
  return /^[1-9]\d{0,8}$/.test(text) ? Number(text) : null;
}

/** The directory that holds a path, `""` for the root. */
export function parentOf(path: string): string {
  return path.split("/").slice(0, -1).join("/");
}

/** Whether a mentioned path is a folder, from the entries of its parent directory; null when the parent does not list it. */
export function folderAt(
  entries: readonly { path: string; kind: string }[],
  path: string,
): boolean | null {
  const found = entries.find((entry) => entry.path === path);
  return found ? found.kind === "directory" : null;
}

/** The directories above a path, outermost first, which the tree opens to show it. */
export function parentDirs(path: string): string[] {
  const parts = path.split("/").slice(0, -1);
  return parts.map((_, i) => parts.slice(0, i + 1).join("/"));
}
