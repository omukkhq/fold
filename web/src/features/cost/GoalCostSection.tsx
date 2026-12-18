import { useQuery } from "@tanstack/react-query";
import { goalCostQuery } from "@/api/cost";
import { Card } from "@/components/card/Card";
import { Id } from "@/components/id/Id";
import { taskPath } from "@/features/board/card";
import { cn } from "@/lib/cn";
import { focusRing } from "@/lib/focus";
import { goalCostSummary } from "./cost";
import { usageOf } from "./measurements";
import { UsageBreakdown } from "./UsageBreakdown";

const NOTE = "text-14 text-text-2";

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
      <h2 className="font-title text-18 font-semibold">Cost</h2>
      {query.isError ? (
        <p className={NOTE}>fold could not read the goal's cost.</p>
      ) : !view || !usage || !summary ? (
        <p className={NOTE}>Loading the cost…</p>
      ) : summary.empty ? (
        <p className={NOTE}>
          No worker that fold runs has worked on this goal yet.
        </p>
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
