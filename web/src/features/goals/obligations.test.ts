import { describe, expect, it } from "vitest";
import type { GoalProgress } from "@/api/goals";
import { obligationOf, obligationText, type Obligation } from "./obligations";

function obligation(overrides: Partial<Obligation> = {}): Obligation {
  return {
    criterion: "C1",
    responsible: "main",
    target: "",
    cause: "plan_published",
    milestone: "MS-2",
    status: "open",
    evidence: null,
    created_at: 0,
    ...overrides,
  };
}

describe("obligations", () => {
  it("names the status, the responsible actor and the plan that opened the job", () => {
    expect(obligationText(obligation())).toBe(
      "Verification job: Open · main links a check run or a flow test · opened by the plan of MS-2",
    );
  });

  it("names the evidence and the target, and a job opened when its proof became due", () => {
    expect(
      obligationText(
        obligation({
          responsible: "human",
          cause: "proof_due",
          milestone: null,
          status: "satisfied",
          evidence: 3,
          target: "the sync screen",
        }),
      ),
    ).toBe(
      "Verification job: Satisfied · a person attests · opened when its proof became due · evidence #3 · target: the sync screen",
    );
  });

  it("keeps an unknown status or actor as the daemon wrote it", () => {
    expect(
      obligationText(obligation({ status: "withdrawn", responsible: "x" })),
    ).toBe("Verification job: Withdrawn · x · opened by the plan of MS-2");
    expect(obligationText(obligation({ status: "later" }))).toContain(
      "Verification job: later",
    );
  });

  it("finds the job of a criterion", () => {
    const progress = {
      obligations: [obligation(), obligation({ criterion: "C2" })],
    } as GoalProgress;
    expect(obligationOf(progress, "C2")?.criterion).toBe("C2");
    expect(obligationOf(progress, "C3")).toBeUndefined();
  });
});
