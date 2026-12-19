import { describe, expect, it } from "vitest";
import type { Delegation, GoalProgress, GoalVersion } from "@/api/goals";
import {
  criteriaLine,
  planningLabel,
  usageLines,
  workLine,
} from "./progress";

const terms: Delegation = {
  operations: ["publish", "retry"],
  areas: ["web"],
  kinds: ["proposal"],
  models: [],
  human_review_areas: [],
  allow_main_approves: false,
  limits: { max_tasks_per_revision: 5, max_revisions: 3, max_retries: 2 },
};

const none = { todo: 0, in_progress: 0, review: 0, done: 0, blocked: 0 };

function delegation(
  usage: Omit<
    NonNullable<GoalProgress["delegation"]>["usage"],
    "spend_micro_usd"
  >,
): NonNullable<GoalProgress["delegation"]> {
  return {
    state: {
      standing: "granted",
      digest: "d".repeat(64),
      expires_at: null,
      granted_by: "ana",
      granted_at: 1,
      revoked_by: null,
      revoked_at: null,
      revoke_reason: null,
    },
    terms,
    usage: { ...usage, spend_micro_usd: 0 },
  };
}

function version(standing?: "proposed" | "revoked"): GoalVersion {
  return {
    summary: {
      goal: "G-1",
      version: 1,
      outcome: "Save offline",
      owner: "human:ana",
      created_by: "human:ana",
      created_at: 0,
      review: {
        active_version: 1,
        submitted_by: "human:ana",
        submitted_at: 1,
        decision: "approve",
        decided_by: "ana",
        decided_at: 2,
        reason: null,
      },
    },
    draft: {
      outcome: "Save offline",
      rationale: "",
      constraints: [],
      exclusions: [],
      criteria: [],
      milestones: [],
      ...(standing ? { delegation: terms } : {}),
    },
    milestone_ids: {},
    planning: standing ? "bounded" : "plan_by_plan",
    delegation: standing
      ? {
          standing,
          digest: "d".repeat(64),
          expires_at: null,
          granted_by: null,
          granted_at: null,
          revoked_by: null,
          revoked_at: null,
          revoke_reason: null,
        }
      : null,
  };
}

describe("milestone work", () => {
  it("lists each column with tasks in board order and leaves empty ones out", () => {
    expect(
      workLine({ todo: 2, in_progress: 1, review: 0, done: 3, blocked: 1 }),
    ).toBe("Tasks: 1 in backlog · 2 to do · 1 in progress · 3 done");
    expect(workLine({ ...none, review: 4 })).toBe("Tasks: 4 in review");
  });

  it("shows nothing, not a zero share, while no task counts", () => {
    expect(workLine(none)).toBeNull();
  });
});

describe("planning label", () => {
  it("names plan by plan without terms and the standing of proposed terms", () => {
    expect(planningLabel(version())).toBe("Plan by plan");
    expect(planningLabel(version("proposed"))).toBe(
      "Delegation proposed, not granted",
    );
    expect(planningLabel(version("revoked"))).toBe("Delegation withdrawn");
  });
});

describe("delegation usage", () => {
  it("compares revisions and each failure's retries with the limits", () => {
    expect(
      usageLines(
        delegation({
          revisions: 2,
          retries: [
            { criterion: "saved", feature: null, count: 1 },
            { criterion: null, feature: "T-4", count: 2 },
          ],
        }),
      ),
    ).toEqual([
      "Revisions published under the delegation: 2 of 3",
      "Retries of saved: 1 of 2",
      "Retries of T-4: 2 of 2",
    ]);
  });

  it("shows unused terms as zero revisions and no retry line", () => {
    expect(usageLines(delegation({ revisions: 0, retries: [] }))).toEqual([
      "Revisions published under the delegation: 0 of 3",
    ]);
  });

  it("still names a retry whose failure the answer leaves out", () => {
    expect(
      usageLines(
        delegation({
          revisions: 1,
          retries: [{ criterion: null, feature: null, count: 1 }],
        }),
      ).at(-1),
    ).toBe("Retries of a failure: 1 of 2");
  });
});

describe("criteriaLine", () => {
  type Row = GoalProgress["criteria"][number];
  const row = (key: string, required: boolean, state: string): Row => ({
    key,
    required,
    state,
    proof: "check",
    ready: true,
    scope: "",
    history: [],
  });

  it("says a version without criteria has none, never zero of zero", () => {
    expect(criteriaLine({ required: 0, verified: 0, criteria: [] })).toBe(
      "No criteria defined",
    );
  });

  it("counts the verified required criteria over the required ones", () => {
    expect(
      criteriaLine({
        required: 2,
        verified: 1,
        criteria: [row("a", true, "passed"), row("b", true, "missing")],
      }),
    ).toBe("1 of 2 required criteria verified");
  });

  it("counts optional criteria apart from the outcome", () => {
    expect(
      criteriaLine({
        required: 1,
        verified: 0,
        criteria: [
          row("a", true, "stale"),
          row("b", false, "passed"),
          row("c", false, "failed"),
        ],
      }),
    ).toBe("0 of 1 required criteria verified · 1 of 2 optional verified");
  });

  it("names a version with only optional criteria", () => {
    expect(
      criteriaLine({
        required: 0,
        verified: 0,
        criteria: [row("b", false, "missing")],
      }),
    ).toBe("No required criteria · 0 of 1 optional verified");
  });
});
