import type { NeedsYouItem } from "@/api/workers";

/** The folder a failed cleanup ran in: a workspace, fold's check folder of main, or a name the daemon may add later. */
export type CleanupFolder =
  | { kind: "workspace"; id: string }
  | { kind: "checks" }
  | { kind: "other"; name: string };

/** What the line of a failed cleanup shows under its words. */
export interface CleanupView {
  /** True when the cleanup ran out of time; false for a cleanup that failed, and for an item that names no code. */
  timedOut: boolean;
  /** Null when the item names no folder. */
  folder: CleanupFolder | null;
  /** The end of the cleanup's log; null when the daemon has no output to show. */
  log: string | null;
  /** The files the cleanup is set in, as the daemon lists them. */
  paths: readonly string[];
  /** What the person does, ending with `fld gc`, with commands between backticks; null when the daemon gives none. */
  reason: string | null;
}

const WORKSPACE_ID = /^ws-\d+$/;

export function cleanupFolder(
  folder: string | null | undefined,
): CleanupFolder | null {
  const name = folder?.trim() ?? "";
  if (name === "") return null;
  if (name === "checks") return { kind: "checks" };
  return WORKSPACE_ID.test(name)
    ? { kind: "workspace", id: name }
    : { kind: "other", name };
}

/** The words of the line. A cleanup that did not finish may leave services running, which is why it waits for a person. */
export function cleanupHeadline(timedOut: boolean): string {
  return timedOut
    ? "A cleanup ran out of time. Services may still run"
    : "A cleanup failed. Services may still run";
}

/** The label before the folder in the detail. */
export function cleanupFolderLabel(folder: CleanupFolder): string {
  switch (folder.kind) {
    case "workspace":
      return "Workspace";
    case "checks":
      return "Check folder of main";
    case "other":
      return "Folder";
  }
}

export function cleanupView(
  item: Pick<NeedsYouItem, "code" | "folder" | "log" | "paths" | "reason">,
): CleanupView {
  const log = item.log ?? "";
  const reason = item.reason?.trim() ?? "";
  return {
    timedOut: item.code === "workspace_cleanup_timed_out",
    folder: cleanupFolder(item.folder),
    log: log.trim() === "" ? null : log,
    paths: item.paths,
    reason: reason === "" ? null : reason,
  };
}
