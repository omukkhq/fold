import { describe, expect, it } from "vitest";
import { ApiError } from "@/api/errors";
import type { ProposalList } from "@/api/proposals";
import { proposalSummary } from "@/test/proposals";
import { filterProposals } from "./filters";
import {
  listScope,
  mergePages,
  olderCursor,
  olderFailure,
  showLoadMore,
  waitingFromFirstPage,
} from "./pages";

type Row = ProposalList["proposals"][number];

function row(id: string, updatedAt: number, fields: Partial<Row> = {}): Row {
  return {
    ...proposalSummary(id, { updated_at: updatedAt, ...fields }),
    conflicted_reason: null,
    lane: null,
    queue: null,
    waits_for: null,
  };
}

function page(
  rows: Row[],
  waiting: string[] = [],
  next?: string | null,
): ProposalList {
  return {
    proposals: rows,
    waiting_for_you: waiting,
    ...(next === undefined ? {} : { next_cursor: next }),
  };
}

describe("mergePages", () => {
  it("appends the next page", () => {
    const merged = mergePages([
      page([row("P-9", 90), row("P-8", 80)], [], "P-8"),
      page([row("P-3", 30), row("P-2", 20)]),
    ]);
    expect(merged.map((p) => p.id)).toEqual(["P-9", "P-8", "P-3", "P-2"]);
  });

  it("keeps each id once, and the later read replaces the earlier row", () => {
    const merged = mergePages([
      page([row("P-5", 50, { title: "old" })], [], "P-5"),
      page([row("P-5", 60, { title: "new" }), row("P-4", 40)]),
    ]);
    expect(merged.map((p) => p.id)).toEqual(["P-5", "P-4"]);
    expect(merged[0]?.title).toBe("new");
  });

  it("sorts by number when a later page holds a higher number than the page before", () => {
    // An ended page is sorted by number but cut by end time, so the second page can hold a higher number.
    const merged = mergePages([
      page([row("P-12", 120), row("P-7", 70)], [], "P-7"),
      page([row("P-30", 100), row("P-2", 10)]),
    ]);
    expect(merged.map((p) => p.id)).toEqual(["P-30", "P-12", "P-7", "P-2"]);
  });

  it("gives the same order whatever the page order, so the screen's stable sort by time breaks ties by number", () => {
    const a = mergePages([page([row("P-4", 5), row("P-10", 5)])]);
    const b = mergePages([
      page([row("P-10", 5)], [], "P-10"),
      page([row("P-4", 5)]),
    ]);
    expect(a.map((p) => p.id)).toEqual(["P-10", "P-4"]);
    expect(b.map((p) => p.id)).toEqual(["P-10", "P-4"]);
  });

  it("keeps the screen's order after the merge: the proposal updated last first, a later page's higher number included", () => {
    const merged = mergePages([
      page([row("P-12", 120), row("P-7", 70)], [], "P-7"),
      page([row("P-30", 100), row("P-2", 10)]),
    ]);
    const shown = filterProposals(merged, {});
    expect(shown.map((p) => p.id)).toEqual(["P-12", "P-30", "P-7", "P-2"]);
  });

  it("is empty without pages", () => {
    expect(mergePages([])).toEqual([]);
  });
});

describe("waitingFromFirstPage", () => {
  it("takes the first page's list, whatever a later page says", () => {
    expect(
      waitingFromFirstPage([
        page([row("P-9", 90)], ["P-9"], "P-9"),
        page([row("P-1", 10)], []),
      ]),
    ).toEqual(["P-9"]);
  });

  it("is empty before the first page", () => {
    expect(waitingFromFirstPage([])).toEqual([]);
  });
});

describe("load-more", () => {
  const first = page([row("P-9", 90)], [], "P-9");
  const last = page([row("P-1", 10)]);

  it("reads the cursor of the last page read", () => {
    expect(olderCursor([first])).toBe("P-9");
    expect(olderCursor([first, last])).toBeNull();
    expect(olderCursor([page([], [], null)])).toBeNull();
    expect(olderCursor([])).toBeNull();
  });

  it("shows for the ended states while a cursor stands, and hides on the last page", () => {
    expect(showLoadMore([first], "integrated")).toBe(true);
    expect(showLoadMore([first], "closed")).toBe(true);
    expect(showLoadMore([first, last], "integrated")).toBe(false);
  });

  it("never shows for the open state, which the first page holds in full", () => {
    expect(showLoadMore([first], "open")).toBe(false);
  });

  it("says what the rows are while older ones wait", () => {
    expect(listScope([first], "closed")).toBe(
      "Older proposals are not loaded.",
    );
    expect(listScope([first, last], "closed")).toBeNull();
    expect(listScope([first], "open")).toBeNull();
  });
});

describe("olderFailure", () => {
  it("chooses the words by the error code, not by the message", () => {
    const unknown = olderFailure(new ApiError("invalid_id", "same text"));
    const refused = olderFailure(new ApiError("invalid_request", "same text"));
    const other = olderFailure(new ApiError("internal_error", "same text"));
    expect(new Set([unknown, refused, other]).size).toBe(3);
    expect(unknown).toContain("does not know");
    expect(refused).toContain("refused");
    expect(olderFailure(new Error("invalid_id"))).toBe(other);
  });
});
