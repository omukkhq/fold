import { useQuery } from "@tanstack/react-query";
import { ListTodo } from "lucide-react";
import { taskPlansQuery } from "@/api/plans";
import { taskListQuery } from "@/api/tasks";
import { HrefLink } from "@/app/HrefLink";
import { MissingPanel } from "@/app/MissingPanel";
import { Id } from "@/components/id/Id";
import { EmptyPanel } from "@/components/states/EmptyPanel";
import { ErrorBanner } from "@/components/states/ErrorBanner";
import { Skeleton } from "@/components/states/Skeleton";
import { Markdown } from "@/components/text/Markdown";
import { taskPath } from "@/features/board/card";
import { failureText } from "@/format/failure";
import { cn } from "@/lib/cn";
import { focusRing } from "@/lib/focus";
import { planText, planView, type PlanTaskRow } from "./plan";
import { PlanApproval } from "./PlanApproval";

function TaskRow({ slug, row }: { slug: string; row: PlanTaskRow }) {
  const { status } = row;
  return (
    <li>
      <HrefLink
        href={taskPath(slug, row.task)}
        className={cn(
          "flex flex-wrap items-baseline justify-between gap-x-16 gap-y-2 rounded-m bg-surface px-16 py-10 hover:bg-fill",
          focusRing,
        )}
      >
        <span className="min-w-0 wrap-anywhere text-text">
          <Id className="text-text-2">{row.task}</Id> {row.title}
        </span>
        {status === null ? null : status === "archived" ? (
          <span className="text-13 text-text-2">Archived</span>
        ) : (
          <span className="flex items-center gap-6 text-13 text-text-2">
            <span
              aria-hidden="true"
              className={cn("size-8 shrink-0 rounded-full", status.dot)}
            />
            {status.text}
          </span>
        )}
      </HrefLink>
    </li>
  );
}

/** A published plan: its summary, its approval and the tasks it created, each a link to the task. */
export function PlanScreen({ slug, name }: { slug: string; name: string }) {
  const plans = useQuery(taskPlansQuery(slug));
  const tasks = useQuery(taskListQuery(slug));
  const view = planView(plans, tasks, name);
  const retry = () => {
    void plans.refetch();
    void tasks.refetch();
  };
  if (view.kind === "missing") {
    return <MissingPanel slug={slug} missing={{ kind: "plan", name }} />;
  }
  const banner =
    view.kind === "loading" || view.failure === null ? null : (
      <ErrorBanner
        title="The plan could not load."
        message={failureText(view.failure)}
        onRetry={retry}
      />
    );
  if (view.kind !== "loaded") {
    return (
      <>
        {banner}
        {view.kind === "loading" ? (
          <div className="flex flex-col gap-12 px-16 pt-20 pb-24 md:px-28">
            <Skeleton />
            <Skeleton />
          </div>
        ) : null}
      </>
    );
  }
  const { plan, rows } = view;
  const summary = planText(plan.summary);
  return (
    <>
      {banner}
      <div className="flex min-w-0 flex-col gap-24 px-16 pt-16 pb-24 md:px-28 md:pt-20 md:pb-32">
        <header className="flex flex-col gap-10">
          <h1 className="font-title text-24 leading-tight font-semibold wrap-anywhere text-text md:text-28">
            Plan {plan.name}
          </h1>
          {summary === null ? null : (
            <Markdown mentions={{ slug }}>{summary}</Markdown>
          )}
          <PlanApproval plan={plan} />
        </header>
        <section aria-label="Tasks" className="flex flex-col gap-10">
          <h2 className="font-title text-18 leading-tight font-semibold text-text">
            Tasks
          </h2>
          {rows.length === 0 ? (
            <EmptyPanel icon={ListTodo} title="No tasks left">
              Every task this plan created has been deleted.
            </EmptyPanel>
          ) : (
            <ol className="flex flex-col gap-4">
              {rows.map((row) => (
                <TaskRow key={row.task} slug={slug} row={row} />
              ))}
            </ol>
          )}
        </section>
      </div>
    </>
  );
}
