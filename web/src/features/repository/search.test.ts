import { describe, expect, it } from "vitest";
import {
  folderAt,
  isRepositoryView,
  parentDirs,
  parentOf,
  parseRepositorySearch,
  pathSearch,
  revisionSearch,
  viewOf,
  viewSearch,
} from "./search";

describe("parseRepositorySearch", () => {
  it("keeps a revision id", () => {
    expect(parseRepositorySearch({ revision: "r17" })).toEqual({
      revision: "r17",
    });
  });

  it("keeps the genesis r0", () => {
    expect(parseRepositorySearch({ revision: "r0" })).toEqual({
      revision: "r0",
    });
  });

  it("ignores anything else", () => {
    for (const revision of [
      "T-4",
      "r00",
      "r04",
      "r1 ",
      "main",
      "",
      17,
      null,
      ["r1"],
    ]) {
      expect(parseRepositorySearch({ revision })).toEqual({});
    }
    expect(parseRepositorySearch({})).toEqual({});
  });
});

describe("path", () => {
  it("keeps a clean relative path beside the revision", () => {
    expect(
      parseRepositorySearch({ revision: "r2", path: "web/src/a.ts" }),
    ).toEqual({
      revision: "r2",
      path: "web/src/a.ts",
    });
  });

  it("ignores a path that climbs, starts at the root or is not text", () => {
    for (const path of ["../x", "/etc/passwd", "a//b", "a/./b", "", 3]) {
      expect(parseRepositorySearch({ path })).toEqual({});
    }
  });

  it("keeps a line beside a path, as a number or its text, and drops any other", () => {
    expect(parseRepositorySearch({ path: "a.ts", line: 12 })).toEqual({
      path: "a.ts",
      line: 12,
    });
    expect(parseRepositorySearch({ path: "a.ts", line: "7" })).toEqual({
      path: "a.ts",
      line: 7,
    });
    for (const line of [0, -3, 1.5, "07", "x", "", null, 1e12]) {
      expect(parseRepositorySearch({ path: "a.ts", line })).toEqual({
        path: "a.ts",
      });
    }
    expect(parseRepositorySearch({ line: 4 })).toEqual({});
  });

  it("lists the directories above a path", () => {
    expect(parentDirs("web/src/a.ts")).toEqual(["web", "web/src"]);
    expect(parentDirs("README.md")).toEqual([]);
  });
});

describe("parentOf", () => {
  it("names the directory that holds a path", () => {
    expect(parentOf("web/src/board.ts")).toBe("web/src");
    expect(parentOf("web")).toBe("");
  });
});

describe("folderAt", () => {
  const entries = [
    { path: "web/src", kind: "directory" },
    { path: "web/app.ts", kind: "file" },
  ];

  it("tells a folder from a file and an unlisted path", () => {
    expect(folderAt(entries, "web/src")).toBe(true);
    expect(folderAt(entries, "web/app.ts")).toBe(false);
    expect(folderAt(entries, "web/gone")).toBeNull();
  });
});

describe("the view", () => {
  it("keeps only history, so an older link opens the files", () => {
    expect(parseRepositorySearch({ view: "history" })).toEqual({
      view: "history",
    });
    for (const view of ["files", "History", "", 1, null]) {
      expect(parseRepositorySearch({ view })).toEqual({});
    }
    expect(viewOf({})).toBe("files");
    expect(viewOf({ view: "history" })).toBe("history");
  });

  it("names the two tabs and nothing else", () => {
    expect(isRepositoryView("files")).toBe(true);
    expect(isRepositoryView("history")).toBe(true);
    expect(isRepositoryView("changes")).toBe(false);
  });

  it("keeps the revision and the open file at its line across a tab switch", () => {
    const open = { revision: "r4", path: "a/b.ts", line: 12 };
    expect(viewSearch(open, "history")).toEqual({ ...open, view: "history" });
    expect(viewSearch({ ...open, view: "history" }, "files")).toEqual(open);
  });

  it("keeps the view and drops the open file on a revision pick", () => {
    expect(
      revisionSearch(
        { revision: "r4", path: "a/b.ts", line: 12, view: "history" },
        "r2",
      ),
    ).toEqual({ revision: "r2", view: "history" });
    expect(revisionSearch({ path: "a/b.ts" }, "r2")).toEqual({
      revision: "r2",
    });
  });
});

describe("pathSearch", () => {
  it("sets the path, drops the line and keeps the revision and the view", () => {
    expect(
      pathSearch(
        { revision: "r3", path: "a.md", line: 4, view: "history" },
        "b/c.rs",
      ),
    ).toEqual({ revision: "r3", path: "b/c.rs", view: "history" });
  });

  it("works on an empty search", () => {
    expect(pathSearch({}, "a.md")).toEqual({ path: "a.md" });
  });
});
