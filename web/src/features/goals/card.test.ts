import { describe, expect, it } from "vitest";
import type { GoalProgress, GoalVersion } from "@/api/goals";
import { goalCardLinks } from "./card";

function summary(active: number | null): GoalVersion["summary"] {
  return {
    goal: "G-7",
    version: 2,
    outcome: "Save offline",
    owner: "human:ana",
    created_by: "human:ana",
    created_at: 1,
    review: {
      active_version: active,
      submitted_by: null,
      submitted_at: null,
      decision: active === null ? null : "approve",
      decided_by: null,
      decided_at: null,
      reason: null,
    },
  };
}

function progress(
  standing: "proposed" | "granted" | null,
  active = true,
): Pick<GoalProgress, "active" | "delegation"> {
  return {
    active,
    delegation:
      standing === null
        ? null
        : {
            state: {
              standing,
              digest: "d".repeat(64),
              expires_at: null,
              granted_by: null,
              granted_at: null,
              revoked_by: null,
              revoked_at: null,
              revoke_reason: null,
            },
            terms: {
              operations: ["publish"],
              areas: [],
              kinds: [],
              models: [],
              human_review_areas: [],
              allow_main_approves: false,
              limits: {
                max_tasks_per_revision: 1,
                max_revisions: 1,
                max_retries: 1,
              },
            },
            usage: { revisions: 0, retries: [], spend_micro_usd: 0 },
          },
  };
}

describe("goalCardLinks", () => {
  it("offers nothing for a goal without an active version", () => {
    expect(goalCardLinks("demo", summary(null))).toEqual([]);
  });

  it("filters the board to the active version, which a newer draft does not move", () => {
    expect(goalCardLinks("demo", summary(1), progress(null))).toEqual([
      {
        label: "View board",
        name: "View board for G-7 v1",
        href: "/p/demo/board?goal=G-7&goalVersion=1",
      },
      {
        label: "Cost",
        name: "Cost of G-7",
        href: "/p/demo/goals/G-7?tab=cost",
      },
    ]);
  });

  it("leads to the delegation tab only while proposed terms wait for a grant", () => {
    const grant = (p: Pick<GoalProgress, "active" | "delegation">) =>
      goalCardLinks("demo", summary(1), p).find(
        (link) => link.label === "Grant delegation",
      )?.href;
    expect(grant(progress("proposed"))).toBe(
      "/p/demo/goals/G-7?tab=delegation",
    );
    expect(grant(progress("granted"))).toBeUndefined();
    expect(grant(progress("proposed", false))).toBeUndefined();
  });
});
