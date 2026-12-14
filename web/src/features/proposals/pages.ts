import { apiErrorCode } from "@/api/errors";
import type {
  ListedProposal,
  ProposalList,
  ProposalState,
} from "@/api/proposals";

function idNumber(id: string): number {
  return Number(id.slice(id.lastIndexOf("-") + 1));
}

/** The rows of every page read so far, each proposal once: a row that comes again replaces the earlier one, because the later read is the newer one. A later page can hold higher numbers than the page before, so the rows are sorted by number here, never left in page order; the screen's own order (the proposal updated last first) is a stable sort over this one, so rows of the same time keep the higher number first. */
export function mergePages(pages: readonly ProposalList[]): ListedProposal[] {
  const byId = new Map<string, ListedProposal>();
  for (const page of pages) {
    for (const proposal of page.proposals) byId.set(proposal.id, proposal);
  }
  return [...byId.values()].sort((a, b) => idNumber(b.id) - idNumber(a.id));
}

/** The proposals that wait for the signed-in human come from the first page: it names them over all open proposals, and a later page names none. */
export function waitingFromFirstPage(pages: readonly ProposalList[]): string[] {
  return pages[0]?.waiting_for_you ?? [];
}

/** The `cursor` of the next read, or null when the last page read has none. */
export function olderCursor(pages: readonly ProposalList[]): string | null {
  return pages.at(-1)?.next_cursor ?? null;
}

/** The first page holds every open proposal, so the Open state is complete without a load; the other states show only the ended proposals read so far. */
export function showLoadMore(
  pages: readonly ProposalList[],
  state: ProposalState,
): boolean {
  return state !== "open" && olderCursor(pages) !== null;
}

/** What the list says it holds, so a reader never takes the rows read for all proposals of the project. */
export function listScope(
  pages: readonly ProposalList[],
  state: ProposalState,
): string | null {
  if (state === "open" || olderCursor(pages) === null) return null;
  return "Older proposals are not loaded.";
}

/** The words of a failed read of an older page, chosen by the error code, never by its message. */
export function olderFailure(error: unknown): string {
  switch (apiErrorCode(error)) {
    case "invalid_id":
      return "The daemon does not know the proposal where the older page starts. Reload the list.";
    case "invalid_request":
      return "The daemon refused to read the older page. Reload the list.";
    default:
      return "The older proposals could not be read. Try again.";
  }
}
