import { useQuery } from "@tanstack/react-query";
import { RefreshCw } from "lucide-react";
import { goalCostQuery } from "@/api/cost";
import { apiErrorCode } from "@/api/errors";
import { Button } from "@/components/button/Button";
import { Card } from "@/components/card/Card";
import { Id } from "@/components/id/Id";
import { EmptyPanel } from "@/components/states/EmptyPanel";
import { FailurePanel } from "@/components/states/FailurePanel";
import { Skeleton } from "@/components/states/Skeleton";
import { taskPath } from "@/features/board/card";
import { cn } from "@/lib/cn";
import { focusRing } from "@/lib/focus";
import { HrefLink } from "@/app/HrefLink";
import { goalCostSummary } from "./cost";
import { goalCostHref } from "./costFilter";
import { usageOf } from "./measurements";
import { UsageBreakdown } from "./UsageBreakdown";

/** What the work on a goal cost, across its versions: its own turns and those of its tasks without a recorded owner. Live: the end of a worker's turn reads it again. */
export function GoalCostSection({
  slug,
  goal,
}: {
  slug: string;
  goal: string;
}) {
  const query = useQuery(goalCostQuery(slug, goal));
  const view = query.data;
  const usage = view ? usageOf(view.measurements) : null;
  const summary = view && usage ? goalCostSummary(view, usage) : null;
  return (
    <section aria-label="Goal cost" className="flex flex-col gap-8">
      <div className="flex flex-wrap items-baseline justify-between gap-8">
        <h2 className="font-title text-18 font-semibold">Cost</h2>
        <HrefLink
          href={goalCostHref(slug, goal)}
          className={cn(
            "inline-flex items-center rounded-s text-14 text-accent hover:underline max-sm:min-h-44",
            focusRing,
          )}
        >
          Over time in Agents → Cost
        </HrefLink>
      </div>
      {query.isError ? (
        <FailurePanel
          title="Could not load the goal's cost"
          text="The daemon answered with an error. Nothing is lost; try again."
          code={apiErrorCode(query.error)}
          action={
            <Button
              icon={<RefreshCw aria-hidden="true" size={16} />}
              onClick={() => void query.refetch()}
            >
              Try again
            </Button>
          }
        />
      ) : !view || !usage || !summary ? (
        <Skeleton />
      ) : summary.empty ? (
        <EmptyPanel title="No cost yet">
          No worker that fold runs has worked on this goal yet.
        </EmptyPanel>
      ) : (
        <Card className="flex flex-col gap-10">
          <p className="flex flex-wrap items-baseline gap-x-12 gap-y-2 tabular-nums">
            <strong className="text-15 font-semibold text-text">
              {summary.total}
            </strong>
            <span className="text-13 text-text-2">
              Owned {summary.owned} · Unattributed {summary.unattributed}
            </span>
          </p>
          <p className="text-13 text-text-2 tabular-nums">{summary.rework}</p>
          {summary.unattributedTasks.length > 0 ? (
            <div className="flex flex-col gap-4">
              <p className="text-13 text-text-2">
                Tasks of this goal whose turns have no recorded owner:
              </p>
              <ul className="flex flex-col gap-4">
                {summary.unattributedTasks.map((row) => (
                  <li
                    key={row.task}
                    className="flex items-baseline justify-between gap-12 text-13"
                  >
                    <span className="min-w-0 wrap-anywhere">
                      <Id href={taskPath(slug, row.task)}>{row.task}</Id>{" "}
                      {row.title}
                    </span>
                    <span className="text-text tabular-nums">{row.amount}</span>
                  </li>
                ))}
              </ul>
            </div>
          ) : null}
          <details className="min-w-0">
            <summary
              className={cn(
                "cursor-pointer rounded-s text-13 font-medium text-accent",
                focusRing,
              )}
            >
              Usage breakdown
            </summary>
            <UsageBreakdown
              slug={slug}
              measurements={view.measurements}
              total={usage}
              reviewerFixes={view.rework.reviewer_fix_versions}
            />
          </details>
        </Card>
      )}
    </section>
  );
}
