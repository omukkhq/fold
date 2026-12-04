import type { ComparedFile, FileWarning } from "@/api/diff";
import { listedFiles, shownEntry } from "@/features/diff/layout";

/** The part of the browser's storage the viewed marks use; null where the browser gives none. */
export interface MarkStore {
  getItem: (key: string) => string | null;
  setItem: (key: string, value: string) => void;
}

/** One set of marks per proposal, which the full change and each change since an earlier version share. */
export function viewedKey(slug: string, id: string): string {
  return `fold.viewed.${slug}.${id}`;
}

/** What the browser keeps under `key`; null when it keeps nothing, refuses to read it or holds no JSON. */
function readJson(store: MarkStore | null, key: string): unknown {
  try {
    const raw = store?.getItem(key) ?? null;
    return raw === null ? null : JSON.parse(raw);
  } catch {
    return null;
  }
}

/** Keeps the marks when the browser lets it; a refused write keeps them only on screen. */
function writeJson(store: MarkStore | null, key: string, value: unknown): void {
  try {
    store?.setItem(key, JSON.stringify(value));
  } catch {
    // The marks stay on screen until the page closes.
  }
}

/** The viewed paths, empty when the browser keeps none or refuses to read them. */
export function readViewed(store: MarkStore | null, key: string): Set<string> {
  const parsed = readJson(store, key);
  return new Set(
    Array.isArray(parsed)
      ? parsed.filter((p): p is string => typeof p === "string")
      : [],
  );
}

export function writeViewed(
  store: MarkStore | null,
  key: string,
  viewed: ReadonlySet<string>,
): void {
  writeJson(store, key, [...viewed].sort());
}

/** Each path of a proposal with the versions it was viewed on. */
export type VersionMarks = ReadonlyMap<string, readonly number[]>;

function isVersion(value: unknown): value is number {
  return typeof value === "number" && Number.isInteger(value) && value >= 1;
}

export function readMarks(store: MarkStore | null, key: string): VersionMarks {
  const parsed = readJson(store, key);
  if (typeof parsed !== "object" || parsed === null || Array.isArray(parsed)) {
    return new Map();
  }
  return new Map(
    Object.entries(parsed).flatMap(([path, value]: [string, unknown]) => {
      const versions = Array.isArray(value) ? value.filter(isVersion) : [];
      return versions.length > 0 ? [[path, versions] as const] : [];
    }),
  );
}

export function writeMarks(
  store: MarkStore | null,
  key: string,
  marks: VersionMarks,
): void {
  writeJson(store, key, Object.fromEntries(marks));
}

/** The paths a comparison of two versions lists as not the same file in both. */
export type SinceChanges = ReadonlyMap<string, "changed" | "deleted">;

/** A mode change alone keeps the content; the old path of a rename is gone. */
export function sinceChanges(files: readonly ComparedFile[]): SinceChanges {
  const changes = new Map<string, "changed" | "deleted">();
  for (const file of files) {
    const from = file.previous_path;
    if (from !== null && !changes.has(from)) changes.set(from, "deleted");
    if (from === null && file.old_hash === file.new_hash) continue;
    changes.set(file.path, file.change === "deleted" ? "deleted" : "changed");
  }
  return changes;
}

/** The earlier versions whose comparison with `version` the marks need; a mark naming a version the proposal does not have needs none. */
export function comparedFrom(
  marks: VersionMarks,
  version: number,
  versions: readonly number[],
): number[] {
  const from = [...marks.values()].map((marked) =>
    Math.max(...marked.filter((v) => v <= version)),
  );
  return [...new Set(from)]
    .filter((v) => v < version && versions.includes(v))
    .sort((a, b) => a - b);
}

/** The newest mark of `path` up to `version` with what happened to the file after it; null without such a mark, or while its comparison has not arrived. A mark never carries to an earlier version. */
function standing(
  marks: VersionMarks,
  version: number,
  since: ReadonlyMap<number, SinceChanges>,
  path: string,
): { at: number; change: "none" | "changed" | "deleted" } | null {
  const at = Math.max(...(marks.get(path) ?? []).filter((v) => v <= version));
  if (at === version) return { at, change: "none" };
  const changes = since.get(at);
  return changes === undefined
    ? null
    : { at, change: changes.get(path) ?? "none" };
}

/** The marks a change shows: the files viewed, and each file that changed after the version it was viewed on, with that version. */
export interface ShownMarks {
  viewed: ReadonlySet<string>;
  changedSince: ReadonlyMap<string, number>;
}

/** How one change reads and keeps its viewed marks; `M` is what the browser stores. */
export interface MarkBook<M> {
  key: string;
  read: (store: MarkStore | null, key: string) => M;
  write: (store: MarkStore | null, key: string, marks: M) => void;
  /** The marks without those the change drops; the same marks when it drops none. */
  settle: (marks: M) => M;
  shown: (marks: M) => ShownMarks;
  /** The marks with `path` viewed or not; the same marks when nothing changes. */
  set: (marks: M, path: string, viewed: boolean) => M;
}

/** The marks of a change that has no versions: the paths viewed. */
export function pathBook(key: string): MarkBook<ReadonlySet<string>> {
  return {
    key,
    read: readViewed,
    write: writeViewed,
    settle: (marks) => marks,
    shown: (marks) => ({ viewed: marks, changedSince: new Map() }),
    set: (marks, path, viewed) =>
      marks.has(path) === viewed ? marks : toggleViewed(marks, path),
  };
}

/** The marks of a proposal as `version` shows them; `since` holds, by earlier version N, what changed from vN to `version`. A file the version deleted loses its earlier marks. Unchecking a file forgets every mark that could carry to `version`. */
export function versionBook(
  key: string,
  version: number,
  since: ReadonlyMap<number, SinceChanges>,
): MarkBook<VersionMarks> {
  const forget = (marks: VersionMarks, paths: readonly string[]) => {
    const marked = paths.filter((path) =>
      marks.get(path)?.some((v) => v <= version),
    );
    if (marked.length === 0) return marks;
    const next = new Map(marks);
    for (const path of marked) {
      const later = (next.get(path) ?? []).filter((v) => v > version);
      if (later.length > 0) next.set(path, later);
      else next.delete(path);
    }
    return next;
  };
  return {
    key,
    read: readMarks,
    write: writeMarks,
    settle: (marks) =>
      forget(
        marks,
        [...marks.keys()].filter(
          (path) => standing(marks, version, since, path)?.change === "deleted",
        ),
      ),
    shown: (marks) => {
      const viewed = new Set<string>();
      const changedSince = new Map<string, number>();
      for (const path of marks.keys()) {
        const found = standing(marks, version, since, path);
        if (found?.change === "none") viewed.add(path);
        if (found?.change === "changed") changedSince.set(path, found.at);
      }
      return { viewed, changedSince };
    },
    set: (marks, path, viewed) => {
      if (!viewed) return forget(marks, [path]);
      if (standing(marks, version, since, path)?.change === "none") {
        return marks;
      }
      return new Map(marks).set(path, [...(marks.get(path) ?? []), version]);
    },
  };
}

export function toggleViewed(
  viewed: ReadonlySet<string>,
  path: string,
): Set<string> {
  const next = new Set(viewed);
  if (next.has(path)) next.delete(path);
  else next.add(path);
  return next;
}

/** The file whose diff the panel shows for `selectedPath`; null when it shows a warning, which has no viewed mark, or nothing. */
export function shownPath(
  comparison: {
    files: readonly ComparedFile[];
    warnings: readonly FileWarning[];
  },
  selectedPath: string | undefined,
): string | null {
  const shown = shownEntry(
    listedFiles(comparison.files),
    comparison.warnings,
    selectedPath,
  );
  return shown?.kind === "file" ? shown.file.path : null;
}

/** The viewed marks with the file last opened. */
export interface OpenMarks {
  opened: string | null;
  viewed: ReadonlySet<string>;
}

function markOpened(marks: OpenMarks, path: string): OpenMarks {
  if (marks.opened === path && marks.viewed.has(path)) return marks;
  const viewed = marks.viewed.has(path)
    ? marks.viewed
    : new Set([...marks.viewed, path]);
  return { opened: path, viewed };
}

/** Opening a file marks it viewed. The shown file opens only when it changes, so a re-render, a live update or a refetch keeps a file the reader unchecked unviewed. The same marks come back when nothing changes. */
export function showFile(marks: OpenMarks, shown: string | null): OpenMarks {
  if (shown === marks.opened) return marks;
  if (shown === null) return { ...marks, opened: null };
  return markOpened(marks, shown);
}

/** A reader who selects the open file again opens it again. Another file is marked only once the screen shows it, so a render before the address moves never marks the file the reader left; null selects a file without a viewed mark. */
export function selectFile(marks: OpenMarks, path: string | null): OpenMarks {
  return path !== null && path === marks.opened
    ? markOpened(marks, path)
    : marks;
}

/** The file last opened, with the marks as the browser stores them. */
export interface Reading<M> {
  opened: string | null;
  marks: M;
}

/** Runs `showFile` or `selectFile` on the marks the change shows and keeps the file it marked. The same reading comes back when nothing changes. */
export function openIn<M>(
  book: MarkBook<M>,
  reading: Reading<M>,
  open: (marks: OpenMarks) => OpenMarks,
): Reading<M> {
  const before = {
    opened: reading.opened,
    viewed: book.shown(reading.marks).viewed,
  };
  const after = open(before);
  if (after === before) return reading;
  const marks =
    after.opened !== null && after.viewed !== before.viewed
      ? book.set(reading.marks, after.opened, true)
      : reading.marks;
  return { opened: after.opened, marks };
}

/** `2 of 33 viewed`, counting only the files the change lists. */
export function viewedText(
  viewed: ReadonlySet<string>,
  paths: readonly string[],
): string {
  const n = paths.filter((p) => viewed.has(p)).length;
  return `${String(n)} of ${String(paths.length)} viewed`;
}
