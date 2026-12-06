import { describe, expect, it } from "vitest";
import type { Revision } from "@/api/repository";
import {
  boardNote,
  filterRevisions,
  historyHref,
  historyPanes,
  kindCounts,
  matchesText,
  neighbours,
  newerNote,
  NO_FILTER,
  stepFocus,
  totalsText,
} from "./history";

function revision(number: number, fields: Partial<Revision> = {}): Revision {
  return {
    id: `r${String(number)}`,
    created_at: 0,
    origin: "proposal",
    author: "web-worker-3",
    parent: number > 1 ? `r${String(number - 1)}` : null,
    proposal: `P-${String(number)}`,
    pull: null,
    task: `T-${String(number)}`,
    title: `Change ${String(number)}`,
    tree: "t",
    batch: null,
    commit: null,
    ...fields,
  };
}

const NOT_PROPOSAL = { proposal: null, task: null };

// Newest first, as the listing gives them.
const HISTORY = [
  revision(7, {
    origin: "direct",
    author: "main",
    title: "Fix the build",
    ...NOT_PROPOSAL,
  }),
  revision(6, {
    origin: "pull",
    pull: "9f2c1ab0",
    author: "tanim",
    title: null,
    ...NOT_PROPOSAL,
  }),
  revision(5, {
    origin: "record",
    author: "tanim",
    title: null,
    ...NOT_PROPOSAL,
  }),
  revision(4, {
    origin: "record",
    author: "fold",
    title: "Stop tracking the skills",
    ...NOT_PROPOSAL,
  }),
  revision(3, { title: "Add the board" }),
  revision(2, { title: "Add the Repository tab" }),
  revision(1, {
    origin: "initial",
    author: null,
    title: null,
    ...NOT_PROPOSAL,
  }),
];

describe("kindCounts", () => {
  it("counts each chip's rows, with the genesis only under All and fold's own record under Folder records", () => {
    expect(kindCounts(HISTORY, "")).toEqual({
      all: 7,
      proposal: 2,
      direct: 1,
      record: 2,
      pull: 1,
    });
  });

  it("counts only the revisions the text filter keeps", () => {
    expect(kindCounts(HISTORY, "add the")).toEqual({
      all: 2,
      proposal: 2,
      direct: 0,
      record: 0,
      pull: 0,
    });
  });

  it("counts nothing in an empty history", () => {
    expect(kindCounts([], "")).toEqual({
      all: 0,
      proposal: 0,
      direct: 0,
      record: 0,
      pull: 0,
    });
  });
});

describe("matchesText", () => {
  it("finds the title the row shows, also when the revision has no title of its own", () => {
    const ids = (text: string) =>
      HISTORY.filter((r) => matchesText(r, text)).map((r) => r.id);
    expect(ids("genesis")).toEqual(["r1"]);
    expect(ids("pull of the remote")).toEqual(["r6"]);
    expect(ids("changes of the project folder")).toEqual(["r5"]);
  });

  it("finds the task, the proposal, the agent and the id, in any case and without the spaces around it", () => {
    expect(matchesText(HISTORY[4] as Revision, " t-3 ")).toBe(true);
    expect(matchesText(HISTORY[4] as Revision, "p-3")).toBe(true);
    expect(matchesText(HISTORY[0] as Revision, "MAIN")).toBe(true);
    expect(matchesText(HISTORY[0] as Revision, "r7")).toBe(true);
    expect(matchesText(HISTORY[0] as Revision, "tanim")).toBe(false);
  });

  it("keeps every revision for an empty or blank text", () => {
    expect(HISTORY.every((r) => matchesText(r, "  "))).toBe(true);
  });
});

describe("filterRevisions", () => {
  it("keeps everything with no filter", () => {
    expect(filterRevisions(HISTORY, NO_FILTER)).toHaveLength(7);
  });

  it("keeps the revisions of one kind that match the text", () => {
    expect(
      filterRevisions(HISTORY, { kind: "record", text: "" }).map((r) => r.id),
    ).toEqual(["r5", "r4"]);
    expect(
      filterRevisions(HISTORY, { kind: "record", text: "skills" }).map(
        (r) => r.id,
      ),
    ).toEqual(["r4"]);
    expect(filterRevisions(HISTORY, { kind: "pull", text: "board" })).toEqual(
      [],
    );
  });
});

describe("neighbours", () => {
  it("has no newer revision at the head and the parent as the older one", () => {
    expect(neighbours(HISTORY, HISTORY[0] as Revision)).toEqual({
      newer: null,
      older: "r6",
    });
  });

  it("has both in the middle, whatever a filter hides", () => {
    expect(neighbours(HISTORY, revision(4))).toEqual({
      newer: "r5",
      older: "r3",
    });
  });

  it("has no older revision at r1", () => {
    expect(neighbours(HISTORY, HISTORY[6] as Revision)).toEqual({
      newer: "r2",
      older: null,
    });
  });

  it("reaches past the oldest listed revision through its parent", () => {
    const listed = HISTORY.slice(0, 3);
    expect(neighbours(listed, revision(5))).toEqual({
      newer: "r6",
      older: "r4",
    });
    expect(neighbours(listed, revision(4))).toEqual({
      newer: "r5",
      older: "r3",
    });
  });

  it("has no newer revision for one the listing did not reach", () => {
    expect(neighbours(HISTORY.slice(0, 2), revision(3))).toEqual({
      newer: null,
      older: "r2",
    });
  });
});

describe("newerNote", () => {
  it("says why Newer is off for a revision the listing did not reach", () => {
    expect(newerNote(HISTORY.slice(0, 2), "r3", null)).toBe(
      "Newer is off: r3 is older than every listed revision. Pick a newer one in the list.",
    );
  });

  it("says nothing at the head or while Newer works", () => {
    expect(newerNote(HISTORY, "r7", null)).toBeNull();
    expect(newerNote(HISTORY, "r3", "r4")).toBeNull();
  });
});

describe("boardNote", () => {
  it("says that a direct change has no proposal and no review", () => {
    expect(boardNote({ origin: "direct" })).toBe(
      "It has no proposal and no review on the board.",
    );
  });

  it("says nothing for any other kind", () => {
    for (const origin of ["proposal", "pull", "record", "initial"] as const) {
      expect(boardNote({ origin })).toBeNull();
    }
  });
});

describe("historyHref", () => {
  it("names the revision and the History view", () => {
    expect(historyHref("my demo", "r12")).toBe(
      "/p/my%20demo/repository?revision=r12&view=history",
    );
  });
});

describe("totalsText", () => {
  it("gives the files and the lines of each side", () => {
    expect(totalsText({ files: 3, added_lines: 12, removed_lines: 4 })).toBe(
      "3 files changed · +12 −4",
    );
  });

  it("leaves out a side without lines, and both for a binary change", () => {
    expect(totalsText({ files: 1, added_lines: 5, removed_lines: 0 })).toBe(
      "1 file changed · +5",
    );
    expect(totalsText({ files: 2, added_lines: 0, removed_lines: 7 })).toBe(
      "2 files changed · −7",
    );
    expect(totalsText({ files: 1, added_lines: 0, removed_lines: 0 })).toBe(
      "1 file changed",
    );
  });
});

describe("historyPanes", () => {
  it("shows the list and the change side by side when wide, also with no revision in the address", () => {
    expect(historyPanes(false, false, false)).toEqual({
      list: true,
      change: true,
      listButton: false,
    });
  });

  it("shows the list on a phone until the address names a revision", () => {
    expect(historyPanes(true, false, false)).toEqual({
      list: true,
      change: false,
      listButton: false,
    });
  });

  it("shows the change with a button to the list on a phone, and the list once it is asked for", () => {
    expect(historyPanes(true, true, false)).toEqual({
      list: false,
      change: true,
      listButton: true,
    });
    expect(historyPanes(true, true, true)).toEqual({
      list: true,
      change: false,
      listButton: false,
    });
  });
});

describe("stepFocus", () => {
  const both = { newer: "r3", older: "r1" };

  it("gives no button without a press, or for a press to another revision", () => {
    expect(stepFocus(null, "r2", both)).toBeNull();
    expect(stepFocus({ to: "r1", pressed: "older" }, "r2", both)).toBeNull();
  });

  it("gives the pressed button while it still works", () => {
    expect(stepFocus({ to: "r2", pressed: "older" }, "r2", both)).toBe("older");
    expect(stepFocus({ to: "r2", pressed: "newer" }, "r2", both)).toBe("newer");
  });

  it("gives the other button at the end of the history", () => {
    expect(
      stepFocus({ to: "r1", pressed: "older" }, "r1", {
        newer: "r2",
        older: null,
      }),
    ).toBe("newer");
    expect(
      stepFocus({ to: "r7", pressed: "newer" }, "r7", {
        newer: null,
        older: "r6",
      }),
    ).toBe("older");
  });

  it("gives no button when the history has one revision", () => {
    expect(
      stepFocus({ to: "r1", pressed: "older" }, "r1", {
        newer: null,
        older: null,
      }),
    ).toBeNull();
  });
});
