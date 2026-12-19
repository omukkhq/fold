import { describe, expect, it, vi } from "vitest";
import {
  formatAge,
  formatAsOf,
  formatAsOfMinute,
  formatClock,
  formatDateTime,
  formatQuiet,
  formatSince,
  formatTimeZone,
} from "./time";

const NOW = 1_800_000_000_000;
const SEC = 1000;
const MIN = 60 * SEC;
const HOUR = 60 * MIN;
const DAY = 24 * HOUR;

describe("formatSince", () => {
  it.each([
    [0, "0 s ago"],
    [59 * SEC + 999, "59 s ago"],
    [MIN, "1 min ago"],
    [2 * MIN, "2 min ago"],
    [HOUR - 1, "59 min ago"],
    [HOUR, "1 h ago"],
    [DAY - 1, "23 h ago"],
    [DAY, "1 d ago"],
    [3 * DAY + HOUR, "3 d ago"],
  ])("renders %i ms as %s", (elapsed, text) => {
    expect(formatSince(NOW, NOW - elapsed)).toBe(text);
  });

  it("treats a time ahead of now as zero seconds", () => {
    expect(formatSince(NOW, NOW + 5 * SEC)).toBe("0 s ago");
  });
});

describe("formatAge", () => {
  it("is the span alone", () => {
    expect(formatAge(NOW, NOW - 3 * MIN)).toBe("3 min");
    expect(formatAge(NOW, NOW + SEC)).toBe("0 s");
  });
});

describe("formatQuiet", () => {
  it.each([
    [30 * SEC, "no edits for 30 s"],
    [7 * MIN, "no edits for 7 min"],
    [HOUR - 1, "no edits for 59 min"],
    [HOUR, "no edits for 1 h"],
    [DAY - 1, "no edits for 23 h"],
    [DAY, "no edits for 1 d"],
  ])("renders %i ms as %s", (elapsed, text) => {
    expect(formatQuiet(NOW, NOW - elapsed)).toBe(text);
  });
});

describe("formatAsOf", () => {
  it("shows only the clock on the same local day", () => {
    const now = new Date(2026, 9, 15, 14, 20, 0).getTime();
    const at = new Date(2026, 9, 15, 14, 12, 31).getTime();
    expect(formatAsOf(now, at)).toBe("14:12:31");
  });

  it("pads single digits", () => {
    const now = new Date(2026, 9, 15, 14, 20, 0).getTime();
    const at = new Date(2026, 9, 15, 9, 5, 7).getTime();
    expect(formatAsOf(now, at)).toBe("09:05:07");
  });

  it("adds the date on another day", () => {
    const now = new Date(2026, 9, 15, 0, 1, 0).getTime();
    const at = new Date(2026, 9, 14, 23, 59, 59).getTime();
    expect(formatAsOf(now, at)).toBe("Oct 14, 23:59:59");
  });
});

describe("formatAsOfMinute", () => {
  it("shows hours and minutes on the same local day", () => {
    const now = new Date(2026, 9, 15, 14, 20, 0).getTime();
    const at = new Date(2026, 9, 15, 9, 5, 31).getTime();
    expect(formatAsOfMinute(now, at)).toBe("09:05");
  });

  it("adds the date on another day", () => {
    const now = new Date(2026, 9, 15, 0, 1, 0).getTime();
    const at = new Date(2026, 9, 14, 23, 59, 59).getTime();
    expect(formatAsOfMinute(now, at)).toBe("Oct 14, 23:59");
  });
});

describe("formatTimeZone", () => {
  it("names the browser's short time zone at the instant", () => {
    const expected = new Intl.DateTimeFormat(undefined, {
      timeZoneName: "short",
    })
      .formatToParts(NOW)
      .find((part) => part.type === "timeZoneName")?.value;
    expect(expected).toBeTruthy();
    expect(formatTimeZone(NOW)).toBe(expected);
  });

  it("says local time when the browser names no zone", () => {
    const parts = vi
      .spyOn(Intl.DateTimeFormat.prototype, "formatToParts")
      .mockReturnValue([{ type: "literal", value: "" }]);
    try {
      expect(formatTimeZone(NOW)).toBe("local time");
    } finally {
      parts.mockRestore();
    }
  });
});

describe("formatClock", () => {
  it("prints the local hour and minute without the day", () => {
    expect(formatClock(new Date(2026, 0, 2, 7, 5, 59).getTime())).toBe("07:05");
    expect(formatClock(new Date(2025, 11, 31, 23, 59).getTime())).toBe("23:59");
  });
});

describe("formatDateTime", () => {
  it("prints the date, year and local time to the second", () => {
    expect(formatDateTime(new Date(2026, 9, 4, 7, 5, 9).getTime())).toBe(
      "Oct 4, 2026, 07:05:09",
    );
  });
});
