import { describe, expect, it } from "vitest";
import type { GoalHistoryEntry, Replan } from "@/api/goals";
import type { PlanSummary } from "@/api/planCandidates";
import { historyLines, replanLine } from "./history";

function entry(
  kind: GoalHistoryEntry["kind"],
  fields: Partial<GoalHistoryEntry> = {},
): GoalHistoryEntry {
  return {
    kind,
    at: 1700000000000,
    actor: "human:ana",
    version: 2,
    criterion: null,
    digest: null,
    plan: null,
    reason: null,
    request: null,
    revision: null,
    transfer: null,
    ...fields,
  };
}

const lineOf = (e: GoalHistoryEntry) => historyLines("demo", "G-7", [e])[0];

describe("historyLines", () => {
  it.each([
    ["version", "Version v2 saved"],
    ["submitted", "v2 submitted for approval"],
    ["approved", "v2 approved"],
    ["returned", "v2 returned for changes"],
    ["delegation_granted", "Delegation of v2 granted"],
    ["delegation_revoked", "Delegation of v2 withdrawn"],
    ["achieved", "Goal achieved under v2"],
    ["regression", "Regression reported"],
    ["plan_published", "A plan was published"],
    ["plan_returned", "A plan was returned for changes"],
    ["task_transferred", "A task was moved to another milestone"],
  ] as const)("names a %s entry", (kind, text) => {
    expect(lineOf(entry(kind))?.text).toBe(text);
  });

  it("names a person's move of a task with its milestones and reason, and links the task and both milestones", () => {
    const line = lineOf(
      entry("task_transferred", {
        reason: "The cache belongs to the sync work.",
        transfer: { task: "T-2", from: "MS-1", to: "MS-2" },
      }),
    );
    expect(line?.text).toBe("T-2 moved from MS-1 to MS-2");
    expect(line?.actor).toBe("human:ana");
    expect(line?.reason).toBe("The cache belongs to the sync work.");
    expect(line?.links).toEqual([
      { label: "G-7 v2", href: "/p/demo/goals/G-7?version=2" },
      { label: "T-2", href: "/p/demo/t/T-2" },
      { label: "MS-1", href: "/p/demo/milestones/MS-1" },
      { label: "MS-2", href: "/p/demo/milestones/MS-2" },
    ]);
  });

  it("links every entry to the exact goal version it belongs to", () => {
    expect(lineOf(entry("approved"))?.links).toEqual([
      { label: "G-7 v2", href: "/p/demo/goals/G-7?version=2" },
    ]);
  });

  it("names a publication's plan, milestone, revision and route, and links the exact plan version", () => {
    const line = lineOf(
      entry("plan_published", {
        actor: "main",
        plan: {
          kind: "amendment",
          name: "sync",
          version: 3,
          milestone: "MS-2",
          revision: 4,
          route: "delegated",
        },
      }),
    );
    expect(line?.text).toBe(
      "Amendment sync v3 published for MS-2 as revision 4 under the goal's delegation",
    );
    expect(line?.links[1]).toEqual({
      label: "sync v3",
      href: "/p/demo/plan-reviews/sync/3",
    });
  });

  it("names a returned plan without a revision", () => {
    const line = lineOf(
      entry("plan_returned", {
        reason: "Split the sync",
        plan: {
          kind: "plan",
          name: "sync",
          version: 1,
          milestone: "MS-2",
          revision: null,
          route: null,
        },
      }),
    );
    expect(line?.text).toBe("Plan sync v1 for MS-2 returned for changes");
    expect(line?.reason).toBe("Split the sync");
  });

  it("links a regression's revision and corrective request", () => {
    const line = lineOf(
      entry("regression", {
        actor: null,
        criterion: "C2",
        revision: "r12",
        request: "RQ-3",
      }),
    );
    expect(line?.text).toBe("Regression of C2 reported");
    expect(line?.actor).toBeNull();
    expect(line?.links.slice(1)).toEqual([
      { label: "r12", href: "/p/demo/repository?revision=r12" },
      { label: "RQ-3", href: "/p/demo/requests/RQ-3" },
    ]);
  });

  it("keeps entries of the same time and kind apart", () => {
    const lines = historyLines("demo", "G-7", [
      entry("version"),
      entry("version"),
    ]);
    expect(new Set(lines.map((line) => line.key)).size).toBe(2);
  });
});

describe("replanLine", () => {
  const plan: PlanSummary = {
    name: "sync",
    version: 2,
    latest_version: 2,
    summary: "Resume on reconnect",
    author: "main",
    created_at: 1,
    source_draft: null,
    thread: null,
    review_all: false,
    decision: {
      action: "delegated",
      actor: "main",
      at: 1700000009000,
      delegation_digest: "d".repeat(64),
      reason: "Fits the granted terms",
      tasks: [],
    },
    kind: "amendment",
    reason: null,
    criteria: [],
    operations: [],
    route: "delegated",
    exposure: {
      providers: [],
      payers: [],
      spend_micro_usd: null,
      external_resources: [],
    },
    scope: {
      goal: "G-7",
      goal_version: 1,
      milestone: "MS-2",
      expected_plan_revision: 1,
    },
  };

  it("names the revision, the change, its route and its decider", () => {
    const replan: Replan = { revision: 2, plan };
    expect(replanLine("demo", replan)).toEqual({
      revision: 2,
      text: "Revision 2 · Amendment sync v2",
      route: "Delegated under G-7 v1",
      reason: "Fits the granted terms",
      href: "/p/demo/plan-reviews/sync/2",
      decider: "main",
      at: 1700000009000,
    });
  });

  it("prefers the change's own reason", () => {
    const line = replanLine("demo", {
      revision: 1,
      plan: {
        ...plan,
        kind: "plan",
        reason: "Split the store",
        decision: null,
      },
    });
    expect(line.reason).toBe("Split the store");
    expect(line.decider).toBeNull();
    expect(line.at).toBeNull();
  });
});
