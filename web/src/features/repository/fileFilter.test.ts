import { describe, expect, it } from "vitest";
import {
  buildIndex,
  filterPhase,
  matchIndex,
  MAX_SHOWN,
  moveSelection,
  pathSegments,
} from "./fileFilter";

const matchPaths = <T extends { path: string }>(
  entries: readonly T[],
  query: string,
) => matchIndex(buildIndex(entries), query);
const files = (...paths: string[]) => paths.map((path) => ({ path }));
const found = (paths: string[], query: string) =>
  matchPaths(files(...paths), query).matches.map((m) => m.entry.path);

describe("matchPaths", () => {
  it("ignores case in the query and in the path", () => {
    expect(found(["src/ReadMe.md", "src/main.rs"], "readme")).toEqual([
      "src/ReadMe.md",
    ]);
    expect(found(["src/readme.md"], "README")).toEqual(["src/readme.md"]);
  });

  it("matches nothing for an empty query or one of white space", () => {
    expect(matchPaths(files("a.ts"), "")).toEqual({ matches: [], total: 0 });
    expect(matchPaths(files("a.ts"), "  \t")).toEqual({
      matches: [],
      total: 0,
    });
  });

  it("drops the white space around the query but keeps a space inside it", () => {
    expect(found(["docs/a b.md", "docs/ab.md"], "  a b ")).toEqual([
      "docs/a b.md",
    ]);
  });

  it("matches nothing when the characters do not occur in order", () => {
    expect(found(["src/main.rs"], "nam")).toEqual([]);
    expect(found([], "a")).toEqual([]);
  });

  it("ranks a file name match before a match in the folders", () => {
    expect(
      found(
        ["tests/parse/a.rs", "src/parse.rs", "deep/er/parse_t.rs"],
        "parse",
      ),
    ).toEqual(["src/parse.rs", "deep/er/parse_t.rs", "tests/parse/a.rs"]);
  });

  it("ranks a run in the file name before scattered characters of it", () => {
    expect(found(["x/m_a_i_n.rs", "xxxxxxxx/main.rs"], "main")).toEqual([
      "xxxxxxxx/main.rs",
      "x/m_a_i_n.rs",
    ]);
  });

  it("ranks a run in the path before scattered characters across it", () => {
    expect(found(["a/b/xyz/q.rs", "ax/by/zq.rs"], "xyz")).toEqual([
      "a/b/xyz/q.rs",
      "ax/by/zq.rs",
    ]);
  });

  it("puts the shorter path first on a tie, then the order of the list", () => {
    expect(
      found(
        ["lib/long/dir/util.ts", "b/util.ts", "a/util.ts", "util.ts"],
        "util",
      ),
    ).toEqual(["util.ts", "b/util.ts", "a/util.ts", "lib/long/dir/util.ts"]);
  });

  it("matches non-ASCII paths and folds their case", () => {
    expect(found(["docs/Überblick.md", "docs/other.md"], "über")).toEqual([
      "docs/Überblick.md",
    ]);
    expect(found(["doc/日本語/メモ.txt"], "メモ")).toEqual([
      "doc/日本語/メモ.txt",
    ]);
    expect(found(["café.md"], "café")).toEqual(["café.md"]);
  });

  it("finds a decomposed path by a composed or a decomposed query and marks the whole character", () => {
    const decomposed = "cafe\u0301.md";
    for (const query of ["caf\u00e9", "cafe\u0301"]) {
      const [match] = matchPaths(files(decomposed), query).matches;
      expect(match?.entry.path).toBe(decomposed);
      expect(match?.ranges).toEqual([{ start: 0, end: 5 }]);
    }
    const [composed] = matchPaths(files("caf\u00e9.md"), "cafe\u0301").matches;
    expect(composed?.ranges).toEqual([{ start: 0, end: 4 }]);
  });

  it("finds a path whose capital letter lowercases to two characters", () => {
    const [match] = matchPaths(files("docs/\u0130stanbul.md"), "ist").matches;
    expect(match?.entry.path).toBe("docs/\u0130stanbul.md");
    expect(match?.ranges).toEqual([{ start: 5, end: 8 }]);
  });

  it("folds the query a character at a time, as it folds the paths", () => {
    // Lowercased as a whole word, a final capital sigma becomes "ς", but a path folds it alone to "σ".
    expect(found(["docs/ΟΔΟΣ.md"], "ΟΔΟΣ")).toEqual(["docs/ΟΔΟΣ.md"]);
  });

  it("keeps a character outside the basic plane whole in a range", () => {
    const [match] = matchPaths(files("a/😀b.txt"), "b").matches;
    expect(match?.ranges).toEqual([{ start: 4, end: 5 }]);
    const [emoji] = matchPaths(files("a/😀b.txt"), "😀").matches;
    expect(emoji?.ranges).toEqual([{ start: 2, end: 4 }]);
  });

  it("gives the matched ranges, joining touching characters", () => {
    expect(matchPaths(files("src/main.rs"), "main").matches[0]?.ranges).toEqual(
      [{ start: 4, end: 8 }],
    );
    expect(matchPaths(files("src/main.rs"), "mrs").matches[0]?.ranges).toEqual([
      { start: 4, end: 5 },
      { start: 9, end: 11 },
    ]);
    expect(
      matchPaths(files("src/ma/x.rs"), "src/m").matches[0]?.ranges,
    ).toEqual([{ start: 0, end: 5 }]);
  });

  it("finds a run that starts after a false start", () => {
    expect(found(["aaab.txt"], "aab")).toEqual(["aaab.txt"]);
  });

  it("cuts the list at the shown limit and counts all matches", () => {
    const many = Array.from(
      { length: MAX_SHOWN + 5 },
      (_, i) => `f${String(i)}.ts`,
    );
    const result = matchPaths(files(...many), "f");
    expect(result.matches).toHaveLength(MAX_SHOWN);
    expect(result.total).toBe(MAX_SHOWN + 5);
  });

  it("keeps the entry it was given", () => {
    const entry = { path: "a.ts", kind: "file" };
    expect(matchPaths([entry], "a").matches[0]?.entry).toBe(entry);
  });
});

describe("pathSegments", () => {
  it("splits a path into marked and plain runs that join back to the path", () => {
    const path = "src/main.rs";
    const segments = pathSegments(path, [
      { start: 4, end: 5 },
      { start: 9, end: 11 },
    ]);
    expect(segments).toEqual([
      { start: 0, text: "src/", marked: false },
      { start: 4, text: "m", marked: true },
      { start: 5, text: "ain.", marked: false },
      { start: 9, text: "rs", marked: true },
    ]);
    expect(segments.map((s) => s.text).join("")).toBe(path);
  });

  it("gives one plain run without ranges and a marked run to the very start", () => {
    expect(pathSegments("a.ts", [])).toEqual([
      { start: 0, text: "a.ts", marked: false },
    ]);
    expect(pathSegments("a.ts", [{ start: 0, end: 1 }])).toEqual([
      { start: 0, text: "a", marked: true },
      { start: 1, text: ".ts", marked: false },
    ]);
  });
});

describe("filterPhase", () => {
  const base = { query: "a", pending: false, failed: false, matched: 2 };
  it("is idle without a query, whatever the list does", () => {
    expect(filterPhase({ ...base, query: " ", pending: true })).toBe("idle");
  });
  it("tells loading, error, empty and results apart", () => {
    expect(filterPhase({ ...base, pending: true })).toBe("loading");
    expect(filterPhase({ ...base, failed: true })).toBe("error");
    expect(filterPhase({ ...base, matched: 0 })).toBe("empty");
    expect(filterPhase(base)).toBe("results");
  });
});

describe("moveSelection", () => {
  it("moves with the arrows and wraps at both ends", () => {
    expect(moveSelection("ArrowDown", 0, 3)).toBe(1);
    expect(moveSelection("ArrowDown", 2, 3)).toBe(0);
    expect(moveSelection("ArrowUp", 1, 3)).toBe(0);
    expect(moveSelection("ArrowUp", 0, 3)).toBe(2);
  });
  it("leaves the selection for other keys and for an empty list", () => {
    expect(moveSelection("a", 1, 3)).toBeNull();
    expect(moveSelection("ArrowDown", 0, 0)).toBeNull();
  });
});
