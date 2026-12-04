import type { Revision } from "@/api/repository";
import { projectPath, withQuery } from "@/routes/paths";
import { revisionTitle } from "./describe";
import { filesPanes } from "./layout";

/** The kind chips of the History list; `all` also holds the genesis, which no other chip names. */
export type HistoryKind = "all" | "proposal" | "direct" | "record" | "pull";

export const HISTORY_KINDS: readonly { kind: HistoryKind; label: string }[] = [
  { kind: "all", label: "All" },
  { kind: "proposal", label: "Proposals" },
  { kind: "direct", label: "Direct changes" },
  { kind: "record", label: "Folder records" },
  { kind: "pull", label: "Pulls" },
];

/** The filters of the History list. They live above the screen, so a revision pick keeps them. */
export interface HistoryFilter {
  kind: HistoryKind;
  text: string;
}

export const NO_FILTER: HistoryFilter = { kind: "all", text: "" };

function ofKind(revision: Revision, kind: HistoryKind): boolean {
  return kind === "all" || revision.origin === kind;
}

/** Whether the text, trimmed and in any case, is in the revision's id, the title its row shows, its task, its proposal or its author. */
export function matchesText(revision: Revision, text: string): boolean {
  const wanted = text.trim().toLowerCase();
  if (wanted === "") return true;
  return [
    revision.id,
    revisionTitle(revision),
    revision.task,
    revision.proposal,
    revision.author,
  ].some((field) => field?.toLowerCase().includes(wanted) === true);
}

/** The revisions each chip lists under the text filter, so a chip's count is the number of rows it shows. */
export function kindCounts(
  revisions: readonly Revision[],
  text: string,
): Record<HistoryKind, number> {
  const counts: Record<HistoryKind, number> = {
    all: 0,
    proposal: 0,
    direct: 0,
    record: 0,
    pull: 0,
  };
  for (const revision of revisions) {
    if (!matchesText(revision, text)) continue;
    for (const { kind } of HISTORY_KINDS) {
      if (ofKind(revision, kind)) counts[kind] += 1;
    }
  }
  return counts;
}

export function filterRevisions(
  revisions: readonly Revision[],
  filter: HistoryFilter,
): Revision[] {
  return revisions.filter(
    (revision) =>
      ofKind(revision, filter.kind) && matchesText(revision, filter.text),
  );
}

/** The revisions just after and just before the shown one in main's history, whatever the filters hide. Older is the parent, so it works past the end of the listing; newer is the listed revision whose parent is the shown one, null at the head. */
export function neighbours(
  revisions: readonly Revision[],
  shown: Pick<Revision, "id" | "parent">,
): { newer: string | null; older: string | null } {
  return {
    newer: revisions.find((r) => r.parent === shown.id)?.id ?? null,
    older: shown.parent,
  };
}

/** Why Newer is off for a revision that is not the head: no listed revision names it as its parent, because the listing stops before it. Null when Newer works or the revision is the head. */
export function newerNote(
  revisions: readonly Revision[],
  shown: string,
  newer: string | null,
): string | null {
  if (newer !== null || revisions[0]?.id === shown) {
    return null;
  }
  return `Newer is off: ${shown} is older than every listed revision. Pick a newer one in the list.`;
}

/** A line under what the revision is that the board cannot say: a direct change has no proposal and no review there. */
export function boardNote(revision: Pick<Revision, "origin">): string | null {
  return revision.origin === "direct"
    ? "It has no proposal and no review on the board."
    : null;
}

/** The address of a revision in the History view; it names the revision, so it keeps showing it after main moves. */
export function historyHref(slug: string, revision: string): string {
  return withQuery(projectPath(slug, "repository"), {
    revision,
    view: "history",
  });
}

/** `3 files changed · +12 −4` over the changed files; a side without lines is left out. */
export function totalsText(totals: {
  files: number;
  added_lines: number;
  removed_lines: number;
}): string {
  const files =
    totals.files === 1
      ? "1 file changed"
      : `${String(totals.files)} files changed`;
  const lines = [
    totals.added_lines > 0 ? `+${String(totals.added_lines)}` : null,
    totals.removed_lines > 0 ? `−${String(totals.removed_lines)}` : null,
  ].filter((part) => part !== null);
  return lines.length === 0 ? files : `${files} · ${lines.join(" ")}`;
}

/** Which panes of the History view are on the screen. Wide, the list and the change sit side by side. On a phone one shows at a time: the change once the address names a revision, with a button that brings the list back, and the list before that. */
export function historyPanes(
  phone: boolean,
  addressed: boolean,
  listAsked: boolean,
): { list: boolean; change: boolean; listButton: boolean } {
  const panes = filesPanes(phone, !phone || addressed, listAsked);
  return {
    list: panes.tree,
    change: panes.file,
    listButton: panes.treeButton,
  };
}

/** A press of Newer or Older and the revision it goes to, which the route remembers because the pick mounts the screen again. */
export interface HistoryStep {
  to: string;
  pressed: "newer" | "older";
}

/** The step button that takes focus once `shown` loads: the one pressed, else the other when the pressed one is off at the end of the history; null without a press to `shown` or with no other revision. */
export function stepFocus(
  step: HistoryStep | null,
  shown: string,
  next: { newer: string | null; older: string | null },
): "newer" | "older" | null {
  if (step?.to !== shown) return null;
  const other = step.pressed === "newer" ? "older" : "newer";
  if (next[step.pressed] !== null) return step.pressed;
  return next[other] === null ? null : other;
}
