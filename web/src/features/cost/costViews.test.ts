import { describe, expect, it } from "vitest";
import type { ConnectionUsageList } from "@/api/cost";
import { measurement, tokens } from "@/test/cost";
import {
  contextRows,
  loginUsageRows,
  notCountedText,
  summaryTiles,
  UNKNOWN,
} from "./costViews";
import { usageOf } from "./measurements";

describe("summaryTiles", () => {
  it("says charges are not reported, estimates the reported turns and counts the missing ones", () => {
    const usage = usageOf([
      measurement({ turns: 3, cost_micro_usd: 2_000_000 }),
      measurement({ turns: 2, cost_micro_usd: null, token_reports: 0 }),
    ]);
    expect(summaryTiles(usage)).toEqual([
      {
        label: "Reported charges",
        amount: "Not reported",
        detail: "fold receives no invoice or billed amount",
      },
      {
        label: "Equivalent API cost",
        amount: "$2.00 (partial)",
        detail: "Estimate at API prices · 3 of 5 turns reported",
      },
      {
        label: "Missing usage",
        amount: "2 turns",
        detail: "without a cost report · 2 without a token report",
      },
    ]);
  });

  it("shows no missing usage when every turn reported, and an unavailable estimate without a report", () => {
    const full = summaryTiles(usageOf([measurement({ cost_micro_usd: 0 })]));
    expect(full[1]?.amount).toBe("$0.00");
    expect(full[2]?.amount).toBe("None");
    const none = summaryTiles(
      usageOf([measurement({ turns: 1, cost_micro_usd: null })]),
    );
    expect(none[1]?.amount).toBe("Unavailable");
    expect(none[2]?.amount).toBe("1 turn");
  });
});

describe("contextRows", () => {
  it("shows each role's first and peak context and its cache lifetimes, Unknown without a report, never 0", () => {
    expect(
      contextRows([
        {
          role: "task_worker",
          turns: 10,
          context_reports: 8,
          cache_reports: 6,
          cache_write_1h: 120_000,
          cache_write_5m: 0,
          first: { median: 20_000, p90: 31_000, max: 40_000 },
          peak: { median: 90_000, p90: 150_000, max: 180_000 },
        },
        {
          role: "reviewer",
          turns: 4,
          context_reports: 0,
          cache_reports: 0,
          cache_write_1h: 0,
          cache_write_5m: 0,
          first: null,
          peak: null,
        },
      ]),
    ).toEqual([
      {
        role: "task_worker",
        name: "Task workers",
        turns: "10",
        first: "20.0k · 31.0k · 40.0k",
        peak: "90.0k · 150.0k · 180.0k",
        cache: "1h 120.0k · 5m 0",
        coverage: "Context: 8 of 10 · Cache: 6 of 10",
      },
      {
        role: "reviewer",
        name: "Reviewers",
        turns: "4",
        first: UNKNOWN,
        peak: UNKNOWN,
        cache: UNKNOWN,
        coverage: "Context: 0 of 4 · Cache: 0 of 4",
      },
    ]);
  });
});

describe("loginUsageRows", () => {
  const list: ConnectionUsageList = {
    since: null,
    not_counted: [],
    connections: [
      {
        account: "work-a",
        account_added_at: null,
        runtime: "claude",
        provider: "anthropic",
        cost_micro_usd: 3_000_000,
        cost_reported: true,
        tokens: tokens(500_000),
        turns: 9,
        workers: 3,
        projects: [
          {
            slug: "demo",
            name: "Demo",
            cost_micro_usd: 2_000_000,
            cost_reported: true,
            tokens: tokens(300_000),
            turns: 6,
            workers: 2,
          },
          {
            slug: "other",
            name: "Other",
            cost_micro_usd: 1_000_000,
            cost_reported: true,
            tokens: tokens(200_000),
            turns: 3,
            workers: 1,
          },
        ],
      },
      {
        account: "gpt-1",
        account_added_at: Date.UTC(2026, 11, 1, 9, 30),
        runtime: "omp",
        provider: "openai-codex",
        cost_micro_usd: 0,
        cost_reported: false,
        tokens: tokens(100_000),
        turns: 2,
        workers: 1,
        projects: [
          {
            slug: "demo",
            name: "Demo",
            cost_micro_usd: 0,
            cost_reported: false,
            tokens: tokens(100_000),
            turns: 2,
            workers: 1,
          },
        ],
      },
      {
        account: "work-b",
        account_added_at: null,
        runtime: "claude",
        provider: "anthropic",
        cost_micro_usd: 500_000,
        cost_reported: true,
        tokens: tokens(100_000),
        turns: 1,
        workers: 1,
        projects: [
          {
            slug: "other",
            name: "Other",
            cost_micro_usd: 500_000,
            cost_reported: true,
            tokens: tokens(100_000),
            turns: 1,
            workers: 1,
          },
        ],
      },
    ],
  };

  it("shows each login's total across projects and this project's share, an unknown cost as Unknown", () => {
    expect(loginUsageRows(list, "demo")).toEqual([
      {
        key: "work-a:null:claude:anthropic",
        login: "work-a · Claude Code",
        all: "$3.00",
        projects: "2 projects",
        here: "$2.00",
        turns: "6",
        tokens: "300.0k",
      },
      {
        key: `gpt-1:${String(Date.UTC(2026, 11, 1, 9, 30))}:omp:openai-codex`,
        login: "gpt-1 (added 2026-12-01 09:30 UTC) · omp on openai-codex",
        all: UNKNOWN,
        projects: "1 project",
        here: UNKNOWN,
        turns: "2",
        tokens: "100.0k",
      },
      {
        key: "work-b:null:claude:anthropic",
        login: "work-b · Claude Code",
        all: "$0.50",
        projects: "1 project",
        here: "None",
        turns: "0",
        tokens: "0",
      },
    ]);
  });

  it("keeps only the logins of a filtered account, and names the projects it does not count", () => {
    expect(
      loginUsageRows(list, "demo", "work-b").map((row) => row.key),
    ).toEqual(["work-b:null:claude:anthropic"]);
    expect(notCountedText(list)).toBeNull();
    expect(notCountedText({ ...list, not_counted: ["old", "away"] })).toBe(
      "Not counted, because fold has them closed or could not read them: old, away.",
    );
  });
});
