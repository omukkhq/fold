import { useQuery } from "@tanstack/react-query";
import { RefreshCw } from "lucide-react";
import { planOfTaskQuery } from "@/api/plans";
import { HrefLink } from "@/app/HrefLink";
import { Markdown } from "@/components/text/Markdown";
import { SideGroup, SmallAction } from "@/features/task/parts";
import { cn } from "@/lib/cn";
import { focusRing } from "@/lib/focus";
import { planPath } from "@/routes/paths";
import { planText, taskPlanView } from "./plan";
import { PlanApproval } from "./PlanApproval";

/** The plan that created the task, in the task's side panel. A task without a plan draws nothing. */
export function TaskPlanGroup({ slug, task }: { slug: string; task: string }) {
  const query = useQuery(planOfTaskQuery(slug, task));
  const view = taskPlanView(query.data, query.error);
  if (view.kind === "none") {
    return null;
  }
  if (view.kind === "failed") {
    return (
      <SideGroup title="Plan">
        <p role="alert">The plan could not load.</p>
        <SmallAction
          icon={RefreshCw}
          className="self-start"
          pending={query.isFetching}
          pendingLabel="Reading the plan…"
          onClick={() => {
            void query.refetch();
          }}
        >
          Retry
        </SmallAction>
      </SideGroup>
    );
  }
  const { plan } = view;
  const summary = planText(plan.summary);
  return (
    <SideGroup title="Plan" stacked>
      <HrefLink
        href={planPath(slug, plan.name)}
        className={cn(
          "self-start rounded-s font-semibold wrap-anywhere text-accent hover:underline",
          focusRing,
        )}
      >
        {plan.name}
      </HrefLink>
      {summary === null ? null : (
        <Markdown mentions={{ slug }} size={14} clamp={3}>
          {summary}
        </Markdown>
      )}
      <PlanApproval plan={plan} />
    </SideGroup>
  );
}
