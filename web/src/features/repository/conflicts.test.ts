import { describe, expect, it } from "vitest";
import type { ConflictReport, LivePair } from "@/api/conflicts";
import {
  conflictTotals,
  duration,
  hasConflicts,
  moveText,
  pathCounts,
  sharedPaths,
  sideIds,
  waitText,
} from "./conflicts";

function report(extra: Partial<ConflictReport> = {}): ConflictReport {
  return {
    conflicts: 0,
    proposals: 0,
    touched: 0,
    paths: [],
    conflict_only_versions: 0,
    wait_ms: null,
    live: [],
    more_live: 0,
    ...extra,
  };
}

const pair: LivePair = {
  first: { task: "T-1", proposal: "P-2", workspace: null },
  second: { task: "T-3", proposal: null, workspace: "ws-4" },
  paths: [
    ["web/a.ts", "web"],
    ["web/b.ts", "web/b.ts"],
  ],
  more_paths: 0,
};

describe("the conflict report", () => {
  it("shows only with a conflicted file or a live pair", () => {
    expect(hasConflicts(undefined)).toBe(false);
    expect(hasConflicts(report({ conflicts: 2 }))).toBe(false);
    expect(
      hasConflicts(
        report({
          paths: [
            { path: "a", conflicts: 1, proposals: 1, touched: 1, clean: 0 },
          ],
        }),
      ),
    ).toBe(true);
    expect(hasConflicts(report({ live: [pair] }))).toBe(true);
  });

  it("counts conflicts against the proposals that changed files", () => {
    expect(
      conflictTotals(report({ conflicts: 3, proposals: 2, touched: 9 })),
    ).toBe(
      "3 conflicted integrations in 2 of 9 proposals with recorded changes.",
    );
    expect(
      conflictTotals(report({ conflicts: 1, proposals: 1, touched: 1 })),
    ).toBe(
      "1 conflicted integration in 1 of 1 proposal with recorded changes.",
    );
    expect(
      pathCounts({
        path: "a",
        conflicts: 2,
        proposals: 1,
        touched: 4,
        clean: 3,
      }),
    ).toBe(
      "2 conflicts in 1 proposal; 3 of 4 proposals that changed it had none",
    );
  });

  it("names the wait and the versions that only moved onto a newer main", () => {
    expect(waitText(report())).toBe("No proposal has integrated yet.");
    expect(waitText(report({ wait_ms: 12_000_000 }))).toBe(
      "A proposal takes 3h 20m from claim to integration, the median.",
    );
    expect(moveText(report())).toBeNull();
    expect(moveText(report({ conflict_only_versions: 2 }))).toBe(
      "2 versions only moved a reviewed change onto a newer main.",
    );
    expect(duration(59_000)).toBe("0m");
    expect(duration(3_600_000)).toBe("1h 0m");
    expect(duration(90_000_000)).toBe("1d 1h");
  });

  it("names each side by its ids and a shared path once", () => {
    expect(sideIds(pair.first)).toEqual(["T-1", "P-2"]);
    expect(sideIds(pair.second)).toEqual(["T-3", "ws-4"]);
    expect(sharedPaths(pair)).toEqual([["web/a.ts", "web"], ["web/b.ts"]]);
  });
});
