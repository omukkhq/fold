import { isApiError } from "@/api/errors";
import type { Revision } from "@/api/repository";

/** Which revision the screen shows: one the listing holds, the newest when the address names none, or one the listing did not reach and that is read on its own. */
export type RevisionPick =
  | { kind: "listed"; id: string }
  | { kind: "unlisted"; id: string }
  | { kind: "newest" };

/**
 * An address that names no revision opens the newest one; `held` is the revision the screen showed before, which stays shown after that, so a new revision in main does not move the screen. A held revision that the listing no longer reaches is read on its own.
 */
export function pickRevision(
  listed: readonly Revision[],
  requested: string | undefined,
  held: string | null = null,
): RevisionPick {
  const id = requested ?? held;
  if (id === null) return { kind: "newest" };
  return listed.some((r) => r.id === id)
    ? { kind: "listed", id }
    : { kind: "unlisted", id };
}

/** The newest revision of main when the screen holds an older one it chose itself by default, so it says a newer one exists; an address that names a revision gets no note. */
export function newerRevision(
  requested: string | undefined,
  shown: string,
  newest: string,
): string | null {
  return requested === undefined && shown !== newest ? newest : null;
}

/** The address of the Repository screen at `revision`, in the view that is open. */
export function revisionHref(
  slug: string,
  revision: string,
  view: "files" | "history",
): string {
  const base = `/p/${encodeURIComponent(slug)}/repository?revision=${encodeURIComponent(revision)}`;
  return view === "history" ? `${base}&view=history` : base;
}

/** A malformed id names no revision either, so it reads as missing rather than as a daemon failure. */
export function isMissingRevision(error: unknown): boolean {
  return (
    isApiError(error, "revision_not_found") || isApiError(error, "invalid_id")
  );
}
