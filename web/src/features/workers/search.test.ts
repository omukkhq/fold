import { describe, expect, it } from "vitest";
import {
  costFilter,
  costSearch,
  isBatchId,
  parseAgentsSearch,
  teamFilter,
  teamSearch,
} from "./search";

describe("parseAgentsSearch", () => {
  it("keeps a well-formed question id only", () => {
    expect(parseAgentsSearch({ question: "pq-3" })).toEqual({
      question: "pq-3",
    });
    expect(parseAgentsSearch({ question: "pq-03" })).toEqual({});
    expect(parseAgentsSearch({ question: 3 })).toEqual({});
    expect(parseAgentsSearch({})).toEqual({});
  });

  it("keeps the Cost tab and a range other than all time", () => {
    expect(parseAgentsSearch({ tab: "cost", range: "today" })).toEqual({
      tab: "cost",
      range: "today",
    });
    expect(parseAgentsSearch({ tab: "team", range: "all" })).toEqual({});
    expect(parseAgentsSearch({ tab: "cost", range: "year" })).toEqual({
      tab: "cost",
    });
  });
});

describe("filters", () => {
  it("keeps a known role, the Waiting-only switch and bounded names", () => {
    expect(
      parseAgentsSearch({
        role: "reviewer",
        waiting: true,
        agent: "web-1",
        account: "work-a",
        area: "web",
        model: "openai-codex/gpt-6.3-astra",
      }),
    ).toEqual({
      role: "reviewer",
      waiting: true,
      agent: "web-1",
      account: "work-a",
      area: "web",
      model: "openai-codex/gpt-6.3-astra",
    });
    expect(parseAgentsSearch({ waiting: "true" })).toEqual({ waiting: true });
    expect(
      parseAgentsSearch({
        role: "boss",
        waiting: "yes",
        agent: "",
        account: " work-a",
        area: "a\u0000b",
        model: "m".repeat(201),
      }),
    ).toEqual({});
    expect(parseAgentsSearch({ model: "m".repeat(200), area: 7 })).toEqual({
      model: "m".repeat(200),
    });
  });

  it("keeps a well-formed goal and task id only", () => {
    expect(parseAgentsSearch({ goal: "G-7", task: "T-12" })).toEqual({
      goal: "G-7",
      task: "T-12",
    });
    expect(parseAgentsSearch({ goal: "g-7", task: "T-0" })).toEqual({});
    expect(parseAgentsSearch({ goal: 7, task: "T-12 " })).toEqual({});
  });

  it("splits the filters of each tab and keeps them apart in the other tab's search", () => {
    const search = {
      tab: "cost" as const,
      range: "week" as const,
      question: "pq-3",
      agent: "web-1",
      account: "work-a",
      waiting: true as const,
      role: "reviewer" as const,
      area: "web",
      model: "opus",
      goal: "G-2",
      task: "T-12",
    };
    expect(teamFilter(search)).toEqual({
      agent: "web-1",
      account: "work-a",
      waiting: true,
    });
    expect(teamFilter({})).toEqual({});
    expect(costFilter(search)).toEqual({
      role: "reviewer",
      area: "web",
      model: "opus",
      account: "work-a",
      goal: "G-2",
      task: "T-12",
    });
    expect(costFilter({})).toEqual({});
    expect(costSearch(search, { model: "opus" })).toEqual({
      tab: "cost",
      range: "week",
      model: "opus",
    });
    expect(costSearch({}, {})).toEqual({ tab: "cost" });
    expect(teamSearch(search, { waiting: true })).toEqual({
      question: "pq-3",
      waiting: true,
    });
    expect(teamSearch({}, {})).toEqual({});
  });
});

describe("isBatchId", () => {
  it("accepts rb ids", () => {
    expect(isBatchId("rb-3")).toBe(true);
    expect(isBatchId("rb-0")).toBe(false);
    expect(isBatchId("P-3")).toBe(false);
  });
});
