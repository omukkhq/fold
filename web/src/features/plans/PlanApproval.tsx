import type { TaskPlan } from "@/api/plans";
import { textFlow } from "@/components/text/textFlow";
import { cn } from "@/lib/cn";
import { ActorText } from "@/people/ActorText";
import { planText, publishedLine } from "./plan";

/** Who published the plan and when, and the words the user approved it with. */
export function PlanApproval({ plan }: { plan: TaskPlan }) {
  const approval = planText(plan.approval);
  return (
    <>
      <p className="text-13 text-text-2">
        <ActorText segments={publishedLine(plan)} />
      </p>
      {approval === null ? null : (
        <p className={cn("text-14 text-text", textFlow("prose"))}>
          The user approved it: &quot;{approval}&quot;
        </p>
      )}
    </>
  );
}
