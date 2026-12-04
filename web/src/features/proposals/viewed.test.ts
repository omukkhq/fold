import { describe, expect, it } from "vitest";
import { comparedFile } from "@/test/diff";
import {
  comparedFrom,
  readMarks,
  readViewed,
  selectFile,
  showFile,
  shownPath,
  sinceChanges,
  toggleViewed,
  versionBook,
  viewedKey,
  viewedText,
  writeMarks,
  writeViewed,
  type MarkStore,
  type SinceChanges,
  type VersionMarks,
} from "./viewed";

function memory(): MarkStore & { data: Map<string, string> } {
  const data = new Map<string, string>();
  return {
    data,
    getItem: (key) => data.get(key) ?? null,
    setItem: (key, value) => {
      data.set(key, value);
    },
  };
}

const refusing: MarkStore = {
  getItem: () => {
    throw new Error("blocked");
  },
  setItem: () => {
    throw new Error("blocked");
  },
};

describe("viewed marks", () => {
  it("keeps one set for each proposal", () => {
    expect(viewedKey("demo", "P-4")).toBe("fold.viewed.demo.P-4");
  });

  it("writes and reads the viewed paths", () => {
    const store = memory();
    writeViewed(store, "k", new Set(["b.ts", "a.ts"]));
    expect(store.data.get("k")).toBe('["a.ts","b.ts"]');
    expect(readViewed(store, "k")).toEqual(new Set(["a.ts", "b.ts"]));
  });

  it("reads nothing from a missing, broken or refusing store", () => {
    const store = memory();
    expect(readViewed(store, "k")).toEqual(new Set());
    store.data.set("k", "{");
    expect(readViewed(store, "k")).toEqual(new Set());
    store.data.set("k", '{"a":1}');
    expect(readViewed(store, "k")).toEqual(new Set());
    store.data.set("k", '["a.ts", 3]');
    expect(readViewed(store, "k")).toEqual(new Set(["a.ts"]));
    expect(readViewed(null, "k")).toEqual(new Set());
    expect(readViewed(refusing, "k")).toEqual(new Set());
    expect(() => {
      writeViewed(refusing, "k", new Set(["a.ts"]));
    }).not.toThrow();
  });

  it("toggles a path and counts the listed files", () => {
    const viewed = toggleViewed(new Set(["a.ts"]), "b.ts");
    expect(viewed).toEqual(new Set(["a.ts", "b.ts"]));
    expect(toggleViewed(viewed, "a.ts")).toEqual(new Set(["b.ts"]));
    expect(viewedText(viewed, ["a.ts", "c.ts"])).toBe("1 of 2 viewed");
  });
});

describe("opening a file marks it viewed", () => {
  const none = { opened: null, viewed: new Set<string>() };

  it("marks the first file shown and each file the screen shows after it", () => {
    const a = showFile(none, "a.ts");
    expect(a).toEqual({ opened: "a.ts", viewed: new Set(["a.ts"]) });
    const b = showFile(a, "b.ts");
    expect(b).toEqual({ opened: "b.ts", viewed: new Set(["a.ts", "b.ts"]) });
    expect(showFile(none, null)).toBe(none);
  });

  it("keeps an unchecked file unviewed while it stays open, and marks it when it opens again", () => {
    const open = showFile(none, "a.ts");
    const unchecked = { ...open, viewed: toggleViewed(open.viewed, "a.ts") };
    expect(showFile(unchecked, "a.ts")).toBe(unchecked);
    const away = showFile(unchecked, "b.ts");
    expect(away.viewed).toEqual(new Set(["b.ts"]));
    expect(showFile(away, "a.ts").viewed).toEqual(new Set(["a.ts", "b.ts"]));
  });

  it("forgets the open file when the screen shows none, so the file marks when it comes back", () => {
    const open = showFile(none, "a.ts");
    const unchecked = { ...open, viewed: new Set<string>() };
    const gone = showFile(unchecked, null);
    expect(gone).toEqual({ opened: null, viewed: new Set() });
    expect(showFile(gone, "a.ts").viewed).toEqual(new Set(["a.ts"]));
  });

  it("keeps the marks of a file already viewed when it opens", () => {
    const marks = { opened: null, viewed: new Set(["a.ts"]) };
    const open = showFile(marks, "a.ts");
    expect(open.viewed).toBe(marks.viewed);
    expect(open.opened).toBe("a.ts");
  });

  it("marks the open file again when the reader selects it, and another file only once it is shown", () => {
    const open = showFile(none, "a.ts");
    expect(selectFile(open, "a.ts")).toBe(open);
    const unchecked = { ...open, viewed: new Set<string>() };
    expect(selectFile(unchecked, "a.ts")).toEqual(open);
    const leaving = selectFile(unchecked, "b.ts");
    expect(leaving).toBe(unchecked);
    expect(showFile(leaving, "a.ts")).toBe(unchecked);
    expect(selectFile(unchecked, null)).toBe(unchecked);
  });
});

describe("the file whose diff the panel shows", () => {
  const a = comparedFile("src/a.ts", "modified");
  const b = comparedFile("src/b.ts", "added");

  it("is the selected file, or the first listed one", () => {
    const comparison = { files: [b, a], warnings: [] };
    expect(shownPath(comparison, "src/b.ts")).toBe("src/b.ts");
    expect(shownPath(comparison, undefined)).toBe("src/a.ts");
    expect(shownPath(comparison, "src/gone.ts")).toBe("src/a.ts");
  });

  it("is none when the panel shows a warning or nothing", () => {
    const unstable = { path: "src/a.ts", reason: "unstable" as const };
    expect(shownPath({ files: [a], warnings: [unstable] }, "src/a.ts")).toBe(
      null,
    );
    expect(shownPath({ files: [], warnings: [unstable] }, undefined)).toBe(
      null,
    );
    expect(shownPath({ files: [], warnings: [] }, undefined)).toBe(null);
  });
});

describe("viewed marks across the versions of a proposal", () => {
  const NONE = new Map<number, SinceChanges>();
  const book = (version: number, since = NONE) =>
    versionBook("k", version, since);
  const marked = (version: number, ...paths: string[]): VersionMarks =>
    paths.reduce<VersionMarks>(
      (marks, path) => book(version).set(marks, path, true),
      new Map(),
    );
  const since = (
    from: number,
    ...files: Parameters<typeof sinceChanges>[0]
  ): Map<number, SinceChanges> => new Map([[from, sinceChanges(files)]]);

  it("keeps the mark of an unchanged file and gives a changed one the version it was viewed on", () => {
    const marks = marked(1, "same.ts", "changed.ts");
    const v2 = book(2, since(1, comparedFile("changed.ts", "modified")));
    const shown = v2.shown(v2.settle(marks));
    expect(shown.viewed).toEqual(new Set(["same.ts"]));
    expect(shown.changedSince).toEqual(new Map([["changed.ts", 1]]));
    expect(shown.viewed.has("new.ts")).toBe(false);
    expect(shown.changedSince.has("new.ts")).toBe(false);
    expect(v2.settle(marks)).toBe(marks);
  });

  it("drops the mark of a deleted file, and of the old path of a rename", () => {
    const marks = marked(1, "gone.ts", "old.ts", "same.ts");
    const v2 = book(
      2,
      since(
        1,
        comparedFile("gone.ts", "deleted", { new_hash: null }),
        comparedFile("new.ts", "renamed", { previous_path: "old.ts" }),
      ),
    );
    const settled = v2.settle(marks);
    expect([...settled.keys()]).toEqual(["same.ts"]);
    expect(v2.settle(settled)).toBe(settled);
    expect(v2.shown(settled)).toEqual({
      viewed: new Set(["same.ts"]),
      changedSince: new Map(),
    });
  });

  it("keeps the mark of a file whose mode alone changed", () => {
    const hash = "a".repeat(64);
    const v2 = book(
      2,
      since(
        1,
        comparedFile("run.sh", "mode_changed", {
          old_hash: hash,
          new_hash: hash,
        }),
      ),
    );
    expect(v2.shown(marked(1, "run.sh")).viewed).toEqual(new Set(["run.sh"]));
  });

  it("carries a mark made on v1 through v2 and v3 while the file is unchanged", () => {
    const marks = marked(1, "same.ts");
    for (const version of [2, 3]) {
      const shown = book(version, since(1));
      expect(shown.shown(marks).viewed).toEqual(new Set(["same.ts"]));
      expect(shown.set(marks, "same.ts", true)).toBe(marks);
    }
  });

  it("shows no mark until the comparison arrives, and marks a file opened meanwhile", () => {
    const marks = marked(1, "a.ts");
    const pending = book(2);
    expect(pending.shown(marks)).toEqual({
      viewed: new Set(),
      changedSince: new Map(),
    });
    expect(pending.settle(marks)).toBe(marks);
    const opened = pending.set(marks, "a.ts", true);
    expect(opened.get("a.ts")).toEqual([1, 2]);
    expect(pending.shown(opened).viewed).toEqual(new Set(["a.ts"]));
  });

  it("never carries a mark to an earlier version, and keeps it when that version is read", () => {
    const marks = marked(2, "a.ts");
    const v1 = book(1);
    expect(v1.shown(marks).viewed.size).toBe(0);
    const opened = v1.set(marks, "a.ts", true);
    expect(v1.shown(opened).viewed).toEqual(new Set(["a.ts"]));
    expect(book(2).shown(opened).viewed).toEqual(new Set(["a.ts"]));
    expect(v1.set(opened, "a.ts", false).get("a.ts")).toEqual([2]);
  });

  it("forgets every mark up to the shown version when the reader unchecks a file", () => {
    const v2 = book(2, since(1));
    const unchecked = v2.set(marked(1, "a.ts"), "a.ts", false);
    expect(unchecked.size).toBe(0);
    expect(v2.set(unchecked, "a.ts", false)).toBe(unchecked);
  });

  it("asks for the comparison of each earlier version a mark was made on", () => {
    const marks: VersionMarks = new Map([
      ["a.ts", [1]],
      ["b.ts", [1, 2]],
      ["c.ts", [3]],
      ["d.ts", [5]],
      ["e.ts", [1]],
    ]);
    expect(comparedFrom(marks, 3, [1, 2, 3, 5])).toEqual([1, 2]);
    expect(comparedFrom(marks, 3, [2, 3])).toEqual([2]);
    expect(comparedFrom(marks, 1, [1, 2, 3])).toEqual([]);
  });

  it("writes and reads the marks, and reads nothing from the old formats", () => {
    const store = memory();
    const marks = marked(2, "a.ts", "__proto__");
    writeMarks(store, "k", marks);
    expect(readMarks(store, "k")).toEqual(marks);
    for (const stored of ['["a.ts"]', "{", "3", "null", '{"a.ts":"v1"}']) {
      store.data.set("k", stored);
      expect(readMarks(store, "k")).toEqual(new Map());
    }
    store.data.set("k", '{"a.ts":[0,"1",1.5,2]}');
    expect(readMarks(store, "k")).toEqual(new Map([["a.ts", [2]]]));
    expect(readMarks(refusing, "k")).toEqual(new Map());
    expect(readMarks(null, "k")).toEqual(new Map());
  });
});
