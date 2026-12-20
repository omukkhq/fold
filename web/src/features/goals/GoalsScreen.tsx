import * as RadixTabs from "@radix-ui/react-tabs";
import { useInfiniteQuery, useQuery } from "@tanstack/react-query";
import { ChevronRight, Target } from "lucide-react";
import { goalProgressQuery, goalsQuery, type GoalVersion } from "@/api/goals";
import { HrefLink } from "@/app/HrefLink";
import { Button } from "@/components/button/Button";
import { Id } from "@/components/id/Id";
import { EmptyPanel } from "@/components/states/EmptyPanel";
import { Skeleton } from "@/components/states/Skeleton";
import { formatDateTime } from "@/format/time";
import { cn } from "@/lib/cn";
import { focusRing } from "@/lib/focus";
import { PersonName } from "@/people/PersonName";
import { goalPath, projectPath } from "@/routes/paths";
import { GoalEditor } from "./GoalEditor";
import { TAB_BY_STATE, TAB_LIST } from "@/components/overlay/tabStyles";
import { goalCardLinks } from "./card";
import { GoalControls } from "./GoalControls";
import { ProgressSummary } from "./Verification";
import {
  GOAL_LIST_EMPTY,
  GOAL_LIST_TAB_LABEL,
  GOAL_LIST_TABS,
  type GoalListTab,
} from "./listTabs";
import { GoalLoadState, PAGE, TITLE, versionLabel } from "./presentation";

const ACTION = cn(
  "inline-flex items-center rounded-s text-14 font-semibold text-accent hover:underline max-sm:min-h-44",
  focusRing,
);

/** The card of a goal with an active version: its verification, its place in its life with a person's pause, resume and cancel, and its shortcuts, all from one read of the active version's progress. */
function ActiveGoal({
  slug,
  item,
  version,
}: {
  slug: string;
  item: GoalVersion["summary"];
  version: number;
}) {
  const read = useQuery(goalProgressQuery(slug, item.goal, version));
  const links = goalCardLinks(slug, item, read.data);
  return (
    <>
      <ProgressSummary slug={slug} read={read} />
      <GoalControls slug={slug} read={read} plain />
      {links.length ? (
        <nav
          aria-label={`Shortcuts for ${item.goal}`}
          className="flex flex-wrap gap-x-16 gap-y-4"
        >
          {links.map((link) => (
            <HrefLink
              key={link.label}
              href={link.href}
              aria-label={link.name}
              className={ACTION}
            >
              {link.label}
            </HrefLink>
          ))}
        </nav>
      ) : null}
    </>
  );
}

export function GoalsScreen({
  slug,
  tab = "active",
  onTab,
}: {
  slug: string;
  /** The list's filter tab; Active when the address names none. */
  tab?: GoalListTab;
  onTab?: (tab: GoalListTab) => void;
}) {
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
        <div className="flex flex-wrap items-center gap-12">
          <HrefLink
            href={projectPath(slug, "plan-reviews")}
            className={cn(
              "rounded-s text-14 text-accent hover:underline",
              focusRing,
            )}
          >
            Plan reviews
          </HrefLink>
          <GoalEditor slug={slug} />
        </div>
      </header>
      <RadixTabs.Root
        value={tab}
        onValueChange={(next) => {
          const chosen = GOAL_LIST_TABS.find((item) => item === next);
          if (chosen) onTab?.(chosen);
        }}
        className="flex flex-col gap-16"
      >
        <RadixTabs.List
          aria-label="Goals by state"
          className={cn(TAB_LIST, "flex-wrap gap-x-22 gap-y-0")}
        >
          {GOAL_LIST_TABS.map((item) => (
            <RadixTabs.Trigger
              key={item}
              value={item}
              className={cn(TAB_BY_STATE, focusRing, "max-sm:min-h-44")}
            >
              {GOAL_LIST_TAB_LABEL[item]}
            </RadixTabs.Trigger>
          ))}
        </RadixTabs.List>
        {GOAL_LIST_TABS.map((item) => (
          <RadixTabs.Content
            key={item}
            value={item}
            className={cn("flex flex-col gap-8", focusRing)}
          >
            <GoalList slug={slug} filter={item} />
          </RadixTabs.Content>
        ))}
      </RadixTabs.Root>
    </div>
  );
}

/** One filter's goals, page by page. */
function GoalList({ slug, filter }: { slug: string; filter: GoalListTab }) {
  const list = useInfiniteQuery(goalsQuery(slug, filter));
  return (
    <>
      {list.isPending ? <Skeleton /> : null}
      <GoalLoadState read={list} />
      {list.data?.pages[0]?.goals.length === 0 ? (
        <EmptyPanel title={GOAL_LIST_EMPTY[filter].title} icon={Target}>
          {GOAL_LIST_EMPTY[filter].text}
        </EmptyPanel>
      ) : list.data ? (
        <ul className="flex flex-col gap-8">
          {list.data.pages.map((page) =>
            page.goals.map((item) => (
              <li key={item.goal} className="rounded-m bg-surface">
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
                      <span>{versionLabel(item, item.version)}</span>
                      {item.review.active_version !== null &&
                        item.review.active_version !== item.version && (
                          <span className="font-semibold text-ok">
                            Active v{item.review.active_version}
                          </span>
                        )}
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
                <div className="flex flex-col gap-8 px-16 pb-16 text-14 wrap-anywhere">
                  {item.review.active_version !== null ? (
                    <ActiveGoal
                      slug={slug}
                      item={item}
                      version={item.review.active_version}
                    />
                  ) : (
                    <p className="text-text-2">
                      Next action:{" "}
                      {item.review.decision === "return"
                        ? "Revise the returned draft."
                        : item.review.submitted_at === null
                          ? "Complete the draft and submit it for approval."
                          : "Review the submitted goal."}
                    </p>
                  )}
                </div>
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
    </>
  );
}
