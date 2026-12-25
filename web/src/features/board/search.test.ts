import { describe, expect, it } from "vitest";
import {
  boardSearchSchema,
  cleanSearch,
  isFiltered,
  splitBoardSearch,
  toggleName,
} from "./search";

describe("boardSearchSchema", () => {
  it("reads every filter, with several labels and owners", () => {
    expect(
      boardSearchSchema.parse({
        label: ["ui", "data"],
        owner: ["human", "area:web"],
        blocked: true,
        needs: true,
        q: "login",
      }),
    ).toEqual({
      label: ["ui", "data"],
      owner: ["human", "area:web"],
      blocked: true,
      needs: true,
      q: "login",
    });
  });

  it("preserves a pinned goal and milestone through board and task searches", () => {
    for (const search of [
      { goal: "G-12", milestone: "MS-2", blocked: true },
      { goal: "unassigned", q: "login" },
      { milestone: "MS-10" },
    ]) {
      const parsed = boardSearchSchema.parse(search);
      expect(cleanSearch(parsed)).toEqual(search);
      expect(isFiltered(parsed)).toBe(true);
    }
  });

  it("reads an older link's goal version and drops it, so it filters nothing", () => {
    const old = boardSearchSchema.parse({
      goal: "G-12",
      goalVersion: 3,
      milestone: "MS-2",
    });
    expect(cleanSearch(old)).toEqual({ goal: "G-12", milestone: "MS-2" });
    expect(splitBoardSearch(old).scope).toEqual({
      goal: "G-12",
      milestone: "MS-2",
    });
    const only = boardSearchSchema.parse({ goalVersion: 1 });
    expect(isFiltered(only)).toBe(false);
    expect(splitBoardSearch(only).scope).toBeUndefined();
  });

  it("rejects malformed or wrong-kind ownership filters independently", () => {
    for (const goalVersion of [0, -1, 1.5, 4_294_967_296, "1", true]) {
      const search = boardSearchSchema.parse({
        goal: "MS-1",
        goalVersion,
        milestone: "G-2",
        needs: true,
      });
      expect(cleanSearch(search)).toEqual({ needs: true });
    }
    expect(
      isFiltered(boardSearchSchema.parse({ goal: "G-0", milestone: "MS-01" })),
    ).toBe(false);
  });

  it("leaves an unfiltered board empty", () => {
    expect(boardSearchSchema.parse({})).toEqual({});
  });

  it("reads one bare value as a list of one and leaves out an agent param", () => {
    // The router reads `?label=ui&agent=frontend` as two strings and `?label=2025` as a number.
    expect(boardSearchSchema.parse({ label: "ui", agent: "frontend" })).toEqual(
      { label: ["ui"] },
    );
    expect(boardSearchSchema.parse({ label: 2025 }).label).toEqual(["2025"]);
  });

  it("reads a bare value that the router gives as a number or a boolean as the text of the link", () => {
    expect(boardSearchSchema.parse({ label: true, owner: false })).toEqual({
      label: ["true"],
      owner: ["false"],
    });
    expect(boardSearchSchema.parse({ q: 2025 }).q).toBe("2025");
    expect(boardSearchSchema.parse({ q: true }).q).toBe("true");
    // The router gives `?label=1e3` as 1000 and keeps no trace of the link's text.
    expect(boardSearchSchema.parse({ label: 1e3 }).label).toEqual(["1000"]);
  });

  it("drops a malformed value instead of failing", () => {
    const parsed = boardSearchSchema.parse({
      label: "",
      owner: [3, "", { x: 1 }, "human", "human", "y".repeat(201)],
      blocked: "yes",
      needs: false,
      q: "x".repeat(201),
      other: "kept out",
    });
    expect(parsed).toEqual({
      label: undefined,
      owner: ["3", "human"],
      blocked: undefined,
      needs: undefined,
      q: undefined,
    });
    expect(boardSearchSchema.parse({ label: [] }).label).toBeUndefined();
    expect(boardSearchSchema.parse({ owner: null }).owner).toBeUndefined();
  });

  it("trims names and text", () => {
    expect(boardSearchSchema.parse({ label: ["  ui "] }).label).toEqual(["ui"]);
    expect(boardSearchSchema.parse({ q: " login " }).q).toBe("login");
  });
});

describe("splitBoardSearch", () => {
  it("sends only ownership filters to the daemon and keeps task filters local", () => {
    const filters = {
      owner: ["main"],
      label: ["ui"],
      blocked: true,
      needs: true,
      q: "sync",
    } as const;
    const search = boardSearchSchema.parse(filters);
    expect(splitBoardSearch(search)).toEqual({ scope: undefined, filters });
    expect(
      splitBoardSearch({
        ...search,
        goal: "G-3",
        goalVersion: 1,
        milestone: "MS-2",
      }),
    ).toEqual({
      scope: { goal: "G-3", milestone: "MS-2" },
      filters,
    });
    expect(splitBoardSearch({ goal: "unassigned" }).scope).toEqual({
      goal: "unassigned",
    });
    expect(splitBoardSearch({ milestone: "MS-1" }).scope).toEqual({
      milestone: "MS-1",
    });
  });
});

describe("cleanSearch", () => {
  it("removes unset filters so the URL stays clean", () => {
    expect(
      cleanSearch({
        label: [],
        owner: undefined,
        blocked: undefined,
        needs: undefined,
        q: "  ",
      }),
    ).toEqual({});
  });

  it("keeps set filters and trims the query", () => {
    expect(
      cleanSearch({
        label: ["ui", "data"],
        owner: ["main"],
        blocked: true,
        needs: true,
        q: " login ",
      }),
    ).toEqual({
      label: ["ui", "data"],
      owner: ["main"],
      blocked: true,
      needs: true,
      q: "login",
    });
  });
});

describe("the search text", () => {
  it("keeps the spaces inside, drops those at the ends and is no filter when it is only spaces", () => {
    expect(cleanSearch({ q: "two words " })).toEqual({ q: "two words" });
    expect(boardSearchSchema.parse({ q: "two words " }).q).toBe("two words");
    expect(cleanSearch({ q: "   " })).toEqual({});
    expect(isFiltered({ q: "   " })).toBe(false);
  });
});

describe("toggleName", () => {
  it("ticks an entry, unticks a ticked one and clears an empty list", () => {
    expect(toggleName(undefined, "ui")).toEqual(["ui"]);
    expect(toggleName(["ui"], "data")).toEqual(["ui", "data"]);
    expect(toggleName(["ui", "data"], "ui")).toEqual(["data"]);
    expect(toggleName(["ui"], "ui")).toBeUndefined();
  });
});

describe("isFiltered", () => {
  it("is true only with a set filter", () => {
    expect(isFiltered({})).toBe(false);
    expect(isFiltered({ q: " " })).toBe(false);
    expect(isFiltered({ label: [] })).toBe(false);
    expect(isFiltered({ blocked: true })).toBe(true);
    expect(isFiltered({ owner: ["human"] })).toBe(true);
  });
});
