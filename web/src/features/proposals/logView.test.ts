import { describe, expect, it } from "vitest";
import type { CheckLogLines } from "@/api/checkLog";
import { checkResult } from "@/test/proposals";
import {
  endLog,
  isLogView,
  joinPages,
  noLines,
  parseRange,
  parseSearch,
  readSummary,
  runningLog,
  RUNNING_LOG_LIMIT,
  startRead,
} from "./logView";

function page(
  numbers: number[],
  fields: Partial<CheckLogLines> = {},
): CheckLogLines {
  return {
    name: "test",
    position: 0,
    setup: false,
    lines: numbers.map((number) => ({
      number,
      text: `line ${String(number)}`,
    })),
    matches: null,
    more: false,
    total_lines: 500,
    whole: true,
    ...fields,
  };
}

describe("log views", () => {
  it("knows its views", () => {
    expect(isLogView("search")).toBe(true);
    expect(isLogView("middle")).toBe(false);
  });

  it("reads the start from line 1", () => {
    expect(startRead("web")).toEqual({
      check: "web",
      from: 1,
      to: null,
      pattern: null,
    });
  });
});

describe("the end of a log", () => {
  it("numbers a whole stored log and says nothing", () => {
    const end = endLog(checkResult("web", { log: "a\nerror: b\n" }));
    expect(end).toEqual({
      lines: [
        { n: 1, text: "a", error: false },
        { n: 2, text: "error: b", error: true },
      ],
      numbered: true,
      note: null,
    });
  });

  it("gives no line numbers to the end of a longer log", () => {
    const end = endLog(checkResult("web", { log: "b\n", truncated: true }));
    expect(end.numbered).toBe(false);
    expect(end.note).toBe("This is only the end of a long log.");
  });

  it("does the same for the output of a running command over the limit", () => {
    const running = { name: "web", position: 1, setup: false, log: "x\n" };
    expect(
      runningLog({ ...running, log_bytes: RUNNING_LOG_LIMIT }),
    ).toMatchObject({ numbered: true, note: null });
    expect(
      runningLog({ ...running, log_bytes: RUNNING_LOG_LIMIT + 1 }),
    ).toMatchObject({
      numbered: false,
      note: "This is only the end of the output so far.",
    });
    expect(runningLog({ ...running, log: "", log_bytes: 0 }).lines).toEqual([]);
  });
});

describe("parseRange", () => {
  it("reads from line 1 on when both are empty", () => {
    expect(parseRange("web", "", " ")).toEqual({
      read: { check: "web", from: 1, to: null, pattern: null },
    });
  });

  it("reads the typed range, one line included", () => {
    expect(parseRange("web", " 40 ", "40")).toEqual({
      read: { check: "web", from: 40, to: 40, pattern: null },
    });
  });

  it("refuses line 0, words, fractions and too large numbers", () => {
    for (const bad of ["0", "-1", "ten", "1.5", "1e3", "9".repeat(30)]) {
      expect(parseRange("web", bad, "")).toEqual({
        errors: { from: "Give a whole number from 1." },
      });
      expect(parseRange("web", "", bad)).toEqual({
        errors: { to: "Give a whole number from 1." },
      });
    }
  });

  it("refuses a last line before the first", () => {
    expect(parseRange("web", "9", "8")).toEqual({
      errors: { to: "The last line comes before the first line." },
    });
  });

  it("names both wrong fields", () => {
    const input = parseRange("web", "x", "y");
    expect(input).toHaveProperty("errors.from");
    expect(input).toHaveProperty("errors.to");
  });
});

describe("parseSearch", () => {
  it("searches the whole log for the text as typed", () => {
    expect(parseSearch("web", " a b ")).toEqual({
      read: { check: "web", from: 1, to: null, pattern: " a b " },
    });
  });

  it("refuses an empty text and counts characters, not code units", () => {
    expect(parseSearch("web", "")).toEqual({
      error: "Give a text to search for.",
    });
    expect(parseSearch("web", "𝄞".repeat(200))).toHaveProperty("read");
    expect(parseSearch("web", "𝄞".repeat(201))).toEqual({
      error: "Give at most 200 characters.",
    });
  });
});

describe("joined pages", () => {
  it("keeps the line numbers, marks errors and takes the first page's counts", () => {
    const joined = joinPages([
      page([1, 2], { matches: 3 }),
      page([9], {
        matches: 1,
        lines: [{ number: 9, text: "fatal: no" }],
      }),
    ]);
    expect(joined.lines.map((l) => [l.n, l.error])).toEqual([
      [1, false],
      [2, false],
      [9, true],
    ]);
    expect(joined).toMatchObject({ total: 500, matches: 3, whole: true });
  });

  it("is not whole when one page came from the stored end", () => {
    expect(joinPages([page([1]), page([2], { whole: false })]).whole).toBe(
      false,
    );
    expect(joinPages([])).toEqual({
      lines: [],
      total: 0,
      matches: null,
      whole: true,
    });
  });

  it("says which lines it shows", () => {
    expect(readSummary(joinPages([page([201, 202])]))).toBe(
      "Lines 201–202 of 500",
    );
    expect(readSummary(joinPages([page([4], { matches: 1 })]))).toBe(
      "1 matching line",
    );
    expect(readSummary(joinPages([page([4, 8], { matches: 2 })]))).toBe(
      "2 matching lines",
    );
    expect(readSummary(joinPages([page([4], { matches: 240 })]))).toBe(
      "1 of 240 matching lines",
    );
    expect(readSummary(joinPages([]))).toBe("Lines 0–0 of 0");
  });

  it("says why there is no line", () => {
    expect(noLines(joinPages([page([], { total_lines: 0 })])).title).toBe(
      "No output",
    );
    expect(noLines(joinPages([page([], { matches: 0 })])).title).toBe(
      "No match",
    );
    expect(noLines(joinPages([page([], { total_lines: 1 })]))).toEqual({
      title: "No lines there",
      text: "The log has 1 line.",
    });
  });
});
