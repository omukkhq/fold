import { describe, expect, it } from "vitest";
import {
  escalationText,
  exposureLines,
  kindLabel,
  operationText,
  routeChip,
  splitMappings,
} from "./amendments";

const scope = {
  goal: "G-7",
  goal_version: 1,
  milestone: "MS-2",
  expected_plan_revision: 1,
};

function decision(action: "delegated" | "approve_and_publish") {
  return {
    action,
    actor: "main",
    at: 1,
    reason: "fits",
    delegation_digest: action === "delegated" ? "d".repeat(64) : null,
    tasks: [
      { key: "api", id: "T-8" },
      { key: "ui", id: "T-9" },
    ],
  };
}

describe("routeChip", () => {
  it("names the goal version of a delegated revision and no person", () => {
    expect(
      routeChip({
        route: "delegated",
        scope,
        decision: decision("delegated"),
        version: 1,
        latest_version: 1,
      }),
    ).toEqual({ label: "Delegated under G-7 v1", tone: "ok" });
  });

  it("marks only a revision that waits for a person in gold", () => {
    const waiting = {
      route: "human" as const,
      scope,
      decision: null,
      version: 2,
      latest_version: 2,
    };
    expect(routeChip(waiting)).toEqual({
      label: "Waits for a person",
      tone: "warn",
    });
    expect(routeChip({ ...waiting, latest_version: 3 })).toEqual({
      label: "Replaced by a newer version",
      tone: "neutral",
    });
    expect(
      routeChip({ ...waiting, decision: decision("approve_and_publish") }),
    ).toEqual({ label: "Decided by a person", tone: "neutral" });
    expect(routeChip({ ...waiting, route: "terminal" })?.label).toBe(
      "User's words in the terminal",
    );
  });

  it("gives a stand-alone plan no route", () => {
    expect(
      routeChip({
        route: "human",
        scope: null,
        decision: null,
        version: 1,
        latest_version: 1,
      }),
    ).toBeNull();
  });
});

describe("operationText", () => {
  it("says each operation in the words of the plan", () => {
    expect(kindLabel("amendment")).toBe("Amendment");
    expect(
      operationText({ op: "split", task: "T-4", into: ["api", "ui"] }),
    ).toBe("Split T-4 into api, ui");
    expect(operationText({ op: "order", task: "T-5", after: "T-4" })).toBe(
      "T-5 waits for T-4",
    );
    expect(
      operationText({ op: "add_prerequisite", task: "T-5", needs: "schema" }),
    ).toBe("T-5 needs schema");
    expect(
      operationText({
        op: "retry",
        task: "fix",
        criterion: "sync",
        evidence: 3,
        feature: null,
      }),
    ).toBe("Retry evidence 3 of sync with fix");
    expect(
      operationText({
        op: "retry",
        task: "fix",
        criterion: null,
        evidence: null,
        feature: "T-2",
      }),
    ).toBe("Retry the flow test of T-2 with fix");
    expect(
      operationText({
        op: "retry",
        task: "fix",
        criterion: "sync",
        evidence: null,
        feature: null,
      }),
    ).toBe("Retry a failure with fix");
    expect(operationText({ op: "adopt", task: "T-9" })).toBe("Adopt T-9");
  });
});

describe("splitMappings", () => {
  const operations = [
    { op: "split" as const, task: "T-4", into: ["api", "ui"] },
    { op: "order" as const, task: "T-5", after: "T-4" },
  ];

  it("maps each child to the task it became once published", () => {
    expect(
      splitMappings({ operations, decision: decision("delegated") }),
    ).toEqual([
      {
        source: "T-4",
        children: [
          { key: "api", id: "T-8" },
          { key: "ui", id: "T-9" },
        ],
      },
    ]);
  });

  it("keeps the keys of a staged split without ids", () => {
    expect(splitMappings({ operations, decision: null })).toEqual([
      {
        source: "T-4",
        children: [
          { key: "api", id: null },
          { key: "ui", id: null },
        ],
      },
    ]);
  });
});

describe("escalationText", () => {
  it("names the reason and what is at fault", () => {
    expect(
      escalationText({
        reason: "area_not_permitted",
        operation: null,
        task: "ui",
      }),
    ).toBe("The task is outside the delegated areas (ui)");
    expect(
      escalationText({ reason: "retry_limit", operation: 2, task: null }),
    ).toBe(
      "The delegation allows no more retries of this failure (operation 2)",
    );
    expect(
      escalationText({
        reason: "additional_plan",
        operation: null,
        task: null,
      }),
    ).toBe("The delegation publishes only the first plan of a milestone");
    expect(
      escalationText({
        reason: "parent_not_permitted",
        operation: null,
        task: "cache",
      }),
    ).toBe(
      "A new task goes under an existing task that no split or retry names (cache)",
    );
    expect(
      escalationText({ reason: "goal_paused", operation: null, task: null }),
    ).toBe(
      "A person paused the goal, so the delegation publishes nothing until a person decides",
    );
    expect(
      escalationText({ reason: "new_rule", operation: null, task: null }),
    ).toBe("new rule");
  });
});

describe("exposureLines", () => {
  it("names each provider, payer, spending and external resource a revision brings in", () => {
    expect(
      exposureLines({
        providers: ["openai-codex"],
        payers: ["work"],
        spend_micro_usd: 2_500_000,
        external_resources: ["hosted queue", "bucket"],
      }),
    ).toEqual([
      "Providers: openai-codex",
      "Payers: work",
      "Spending: $2.50",
      "External resources: hosted queue, bucket",
    ]);
    expect(
      exposureLines({
        providers: [],
        payers: [],
        spend_micro_usd: null,
        external_resources: [],
      }),
    ).toEqual([]);
  });

  it("explains a boundary escalation", () => {
    expect(
      escalationText({
        reason: "provider_not_permitted",
        operation: null,
        task: null,
      }),
    ).toBe("The change names a provider the delegation does not list");
    expect(
      escalationText({ reason: "spend_ceiling", operation: null, task: null }),
    ).toBe("The declared spending goes past the delegation's spending ceiling");
  });
});
