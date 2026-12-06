import type { ProposalDetail } from "@/api/proposals";
import { pinKey, pinnedKey, type Pin } from "@/lib/pin";
import type { DetailSearch, DetailTab, DetailView } from "./view";

/** The scope of the pin: one proposal of one project, so another proposal starts again. */
export function pinScope(slug: string, id: string): string {
  return `${slug}/${id}`;
}

/** The version the Changes tab held when the address named none; null on any other tab, which shows no diff, so a later visit starts at the current version. */
export function heldVersion(
  pin: Pin | null,
  scope: string,
  tab: DetailTab,
): number | null {
  if (tab !== "changes") return null;
  const key = pinnedKey(pin, scope);
  return key === null ? null : Number(key);
}

/** The pin after the screen showed `view`: only a Changes tab whose address names no version holds the version it showed. */
export function nextPin(
  pin: Pin | null,
  scope: string,
  tab: DetailTab,
  search: DetailSearch,
  view: DetailView,
): Pin | null {
  const shown =
    tab === "changes" && search.version === undefined
      ? String(view.version)
      : null;
  return pinKey(pin, scope, shown);
}

/** The current version when the Changes tab keeps an older one it chose by default, so a note says a newer one exists; an address that names a version gets no note. */
export function newerVersion(
  proposal: ProposalDetail,
  search: DetailSearch,
  view: DetailView,
): number | null {
  const current = proposal.summary.current_version;
  return search.version === undefined && view.version < current
    ? current
    : null;
}

/** What a write on an older version needs: the reason and the way to the current version. */
export interface OlderVersionBlock {
  text: string;
  link: { label: string; search: DetailSearch };
}

/** Why `what` cannot go on the shown version, or null when it is the current one. fold takes a comment or an edit only on the current version, and this text never sends it to another version without saying so. */
export function olderVersionBlock(
  proposal: ProposalDetail,
  view: Pick<DetailView, "version">,
  what: "comment" | "edit",
  path: string | null,
): OlderVersionBlock | null {
  const current = proposal.summary.current_version;
  if (view.version === current) return null;
  const v = `v${String(current)}`;
  return {
    text:
      what === "comment"
        ? `This is v${String(view.version)}. Comments go on the current version, ${v}.`
        : `This is v${String(view.version)}. An edit goes on the current version, ${v}.`,
    link: {
      label: `Open ${v}`,
      search: {
        tab: "changes",
        version: current,
        ...(path === null ? {} : { path }),
      },
    },
  };
}

/** The text of a comment box with the lines it was typed on (`key`: proposal, file, side and lines), kept when the box goes away. */
export interface CommentDraft {
  key: string;
  body: string;
}

/** The text a comment box on `key` starts with: the draft only when it was typed on the same lines, so it never starts a box on other lines, another file or another proposal. */
export function draftBody(draft: CommentDraft | null, key: string): string {
  return draft?.key === key ? draft.body : "";
}

/** The same reason for a box that already holds the person's text. */
export function keptText(block: OlderVersionBlock): string {
  return `${block.text} Your text stays here.`;
}
