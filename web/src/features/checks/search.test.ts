import { describe, expect, it } from "vitest";
import {
  activeFilters,
  isNarrowed,
  parseChecksSearch,
  searchTarget,
} from "./search";

describe("parseChecksSearch", () => {
  it("keeps known values and canonical ids in one order", () => {
    expect(
      parseChecksSearch({
        actor: " human:ana ",
        base: "r374",
        changeset: "C-824",
        purpose: "integrate_direct",
        stage: "integration",
        state: "failed",
      }),
    ).toStrictEqual({
      state: "failed",
      stage: "integration",
      purpose: "integrate_direct",
      changeset: "C-824",
      base: "r374",
      actor: "human:ana",
    });
  });

  it("drops unknown values, malformed ids, ids of another kind and an empty actor", () => {
    expect(
      parseChecksSearch({
        state: "queued",
        stage: 3,
        purpose: "deploy",
        task: "T-0",
        proposal: "T-4",
        changeset: "c824",
        batch: "rb-",
        base: "main",
        actor: "  ",
      }),
    ).toStrictEqual({});
  });
});

describe("searchTarget", () => {
  it("opens the run page for a run id", () => {
    expect(searchTarget("demo", {}, "cr-12")).toEqual({
      kind: "run",
      href: "/p/demo/runs/cr-12",
    });
    expect(searchTarget("demo", {}, " #CR12 ")).toEqual({
      kind: "run",
      href: "/p/demo/runs/cr-12",
    });
  });

  it("replaces the subject filter and keeps the others", () => {
    expect(
      searchTarget(
        "demo",
        { state: "failed", task: "T-3", base: "r9" },
        "c824",
      ),
    ).toEqual({
      kind: "filter",
      search: { state: "failed", changeset: "C-824", base: "r9" },
    });
    expect(searchTarget("demo", {}, "P-358")).toEqual({
      kind: "filter",
      search: { proposal: "P-358" },
    });
    expect(searchTarget("demo", {}, "rb-2")).toEqual({
      kind: "filter",
      search: { batch: "rb-2" },
    });
    expect(searchTarget("demo", {}, "T-7")).toEqual({
      kind: "filter",
      search: { task: "T-7" },
    });
  });

  it("sets the base for a revision and keeps the subject", () => {
    expect(searchTarget("demo", { task: "T-3" }, "r374")).toEqual({
      kind: "filter",
      search: { task: "T-3", base: "r374" },
    });
  });

  it("does nothing for text that names no id the list takes", () => {
    expect(searchTarget("demo", {}, "")).toEqual({ kind: "none" });
    expect(searchTarget("demo", {}, "build")).toEqual({ kind: "none" });
    expect(searchTarget("demo", {}, "m-12")).toEqual({ kind: "none" });
  });
});

describe("activeFilters", () => {
  it("lists each filter with its label and the address without it", () => {
    const search = {
      actor: "fold",
      state: "running" as const,
      stage: "proposal" as const,
      purpose: "review_fix" as const,
      batch: "rb-2",
      base: "r3",
    };
    expect(
      activeFilters(search).map(({ key, label, without }) => [
        key,
        label,
        Object.keys(without).length,
      ]),
    ).toEqual([
      ["state", "Running", 5],
      ["stage", "Proposal checks", 5],
      ["purpose", "Review fix", 5],
      ["batch", "rb-2", 5],
      ["base", "Base r3", 5],
      ["actor", "Started by fold", 5],
    ]);
    expect(activeFilters({ task: "T-1" })[0]?.without).toStrictEqual({});
  });

  it("is empty with no filter", () => {
    expect(activeFilters({})).toEqual([]);
    expect(isNarrowed({})).toBe(false);
    expect(isNarrowed({ proposal: "P-1" })).toBe(true);
  });
});
