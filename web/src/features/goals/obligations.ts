import type { GoalProgress } from "@/api/goals";

export type Obligation = GoalProgress["obligations"][number];

const STATUS: Record<string, string> = {
  open: "Open",
  satisfied: "Satisfied",
  withdrawn: "Withdrawn",
};

const RESPONSIBLE: Record<string, string> = {
  main: "main links a check run or a flow test",
  human: "a person attests",
};

/** The verification job of one criterion, if it has one. */
export function obligationOf(
  progress: GoalProgress,
  criterion: string,
): Obligation | undefined {
  return progress.obligations.find((item) => item.criterion === criterion);
}

/** One line that says where the job stands, who acts and why it opened. Only evidence satisfies a job, so the line names the evidence when it has one. */
export function obligationText(obligation: Obligation): string {
  const parts = [
    `Verification job: ${STATUS[obligation.status] ?? obligation.status}`,
    RESPONSIBLE[obligation.responsible] ?? obligation.responsible,
    obligation.cause === "plan_published" && obligation.milestone
      ? `opened by the plan of ${obligation.milestone}`
      : "opened when its proof became due",
  ];
  if (obligation.evidence !== null) {
    parts.push(`evidence #${String(obligation.evidence)}`);
  }
  if (obligation.target) parts.push(`target: ${obligation.target}`);
  return parts.join(" · ");
}
