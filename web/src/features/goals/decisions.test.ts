import { describe, expect, it } from "vitest";
import type { GoalVersion } from "@/api/goals";
import { goalDecisionLines } from "./decisions";

function summary(
  goal: string,
  version: number,
  review: Partial<GoalVersion["summary"]["review"]>,
): GoalVersion["summary"] {
  return {
    goal,
    version,
    outcome: `Outcome of ${goal}`,
    owner: "human:ana",
    created_by: "main",
    created_at: 1,
    review: {
      active_version: null,
      submitted_by: null,
      submitted_at: null,
      decision: null,
      decided_by: null,
      decided_at: null,
      reason: null,
      ...review,
    },
  };
}

describe("goalDecisionLines", () => {
  it("keeps only submitted versions no person decided, oldest first, linked to the exact version", () => {
    const lines = goalDecisionLines("demo", [
      summary("G-1", 1, {}),
      summary("G-2", 3, { submitted_at: 30, submitted_by: "main" }),
      summary("G-3", 1, { submitted_at: 10, decision: "return" }),
      summary("G-4", 2, {
        submitted_at: 20,
        submitted_by: "human:ana",
        active_version: 1,
      }),
    ]);
    expect(lines).toEqual([
      {
        key: "G-4:2",
        title: "Approve G-4 v2",
        outcome: "Outcome of G-4",
        href: "/p/demo/goals/G-4?version=2",
        since: 20,
        submittedBy: "human:ana",
        replaces: 1,
      },
      {
        key: "G-2:3",
        title: "Approve G-2 v3",
        outcome: "Outcome of G-2",
        href: "/p/demo/goals/G-2?version=3",
        since: 30,
        submittedBy: "main",
        replaces: null,
      },
    ]);
  });
});
