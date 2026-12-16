import { useInfiniteQuery } from "@tanstack/react-query";
import { ChevronRight, Target } from "lucide-react";
import { goalsQuery } from "@/api/goals";
import { HrefLink } from "@/app/HrefLink";
import { Button } from "@/components/button/Button";
import { Id } from "@/components/id/Id";
import { EmptyPanel } from "@/components/states/EmptyPanel";
import { Skeleton } from "@/components/states/Skeleton";
import { formatDateTime } from "@/format/time";
import { cn } from "@/lib/cn";
import { focusRing } from "@/lib/focus";
import { PersonName } from "@/people/PersonName";
import { goalPath } from "@/routes/paths";
import { GoalEditor } from "./GoalEditor";
import { GoalLoadState, PAGE, TITLE } from "./presentation";

export function GoalsScreen({ slug }: { slug: string }) {
  const list = useInfiniteQuery(goalsQuery(slug));
  return (
    <div className={PAGE}>
      <header className="flex flex-wrap items-end justify-between gap-12">
        <div className="flex flex-col gap-4">
          <h1 className={TITLE}>Goals</h1>
          <p className="max-w-measure text-15 text-text-2">
            Draft outcomes, boundaries and how to verify them. Drafts do not
            create tasks.
          </p>
        </div>
        <GoalEditor slug={slug} />
      </header>
      {list.isPending ? <Skeleton /> : null}
      <GoalLoadState read={list} />
      {list.data?.pages[0]?.goals.length === 0 ? (
        <EmptyPanel title="No goals yet" icon={Target}>
          Choose New goal to describe a result. You can also keep working
          directly on the board.
        </EmptyPanel>
      ) : list.data ? (
        <ul className="flex flex-col gap-8">
          {list.data.pages.map((page) =>
            page.goals.map((item) => (
              <li key={item.goal}>
                <HrefLink
                  href={goalPath(slug, item.goal)}
                  className={cn(
                    "flex items-center gap-12 rounded-m bg-surface p-16 hover:bg-sunken",
                    focusRing,
                  )}
                >
                  <div className="flex min-w-0 flex-1 flex-col gap-6">
                    <h2 className="line-clamp-3 text-16 font-semibold wrap-anywhere">
                      {item.outcome}
                    </h2>
                    <div className="flex flex-wrap gap-x-12 gap-y-4 text-14 wrap-anywhere text-text-2">
                      <Id className="text-accent">{item.goal}</Id>
                      <span>Draft v{item.version}</span>
                      <span>
                        Owner: <PersonName name={item.owner} />
                      </span>
                      <span>{formatDateTime(item.created_at)}</span>
                    </div>
                  </div>
                  <ChevronRight
                    className="shrink-0 text-text-2"
                    size={16}
                    aria-hidden="true"
                  />
                </HrefLink>
              </li>
            )),
          )}
        </ul>
      ) : null}
      {list.hasNextPage ? (
        <Button
          className="self-center"
          disabled={list.isFetching}
          pending={list.isFetchingNextPage}
          pendingLabel="Loading goals…"
          onClick={() => void list.fetchNextPage()}
        >
          More goals
        </Button>
      ) : null}
    </div>
  );
}
