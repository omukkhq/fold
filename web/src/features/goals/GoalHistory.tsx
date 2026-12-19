import { useInfiniteQuery, useQuery } from "@tanstack/react-query";
import {
  goalHistoryQuery,
  milestoneReplansQuery,
  type GoalVersion,
} from "@/api/goals";
import { HrefLink } from "@/app/HrefLink";
import { Button } from "@/components/button/Button";
import { Card } from "@/components/card/Card";
import { Id } from "@/components/id/Id";
import { Skeleton } from "@/components/states/Skeleton";
import { formatDateTime } from "@/format/time";
import { cn } from "@/lib/cn";
import { focusRing } from "@/lib/focus";
import { PersonName } from "@/people/PersonName";
import { historyLines, replanLine } from "./history";
import { GoalLoadState } from "./presentation";

const SECTION = "font-title text-18 font-semibold";
const NOTE = "text-14 text-text-2";
const LINK = cn(
  "inline-flex items-center rounded-s text-14 text-accent hover:underline max-sm:min-h-44",
  focusRing,
);

/** What happened to the goal across its versions, oldest first, each line linked to the exact version, plan, revision or request it names. */
export function GoalHistory({ slug, goal }: { slug: string; goal: string }) {
  const read = useInfiniteQuery(goalHistoryQuery(slug, goal));
  const entries = read.data?.pages.flatMap((page) => page.entries) ?? [];
  const lines = historyLines(slug, goal, entries);
  return (
    <section aria-label="Goal history" className="flex flex-col gap-8">
      <h2 className={SECTION}>What happened</h2>
      {read.isPending ? <Skeleton /> : null}
      <GoalLoadState read={read} />
      {read.data && !lines.length ? (
        <p className={NOTE}>Nothing is recorded for this goal yet.</p>
      ) : null}
      {lines.length ? (
        <ol className="flex flex-col gap-10">
          {lines.map((line) => (
            <li key={line.key} className="flex flex-col gap-2 text-14">
              <span className="font-semibold">{line.text}</span>
              <span className="text-text-2">
                {line.actor ? <PersonName name={line.actor} /> : "fold"} ·{" "}
                {formatDateTime(line.at)}
              </span>
              {line.reason ? (
                <p className="whitespace-pre-wrap wrap-anywhere">
                  {line.reason}
                </p>
              ) : null}
              <span className="flex flex-wrap gap-x-10">
                {line.links.map((link) => (
                  <Id
                    key={link.href}
                    href={link.href}
                    className="inline-flex items-center max-sm:min-h-44"
                  >
                    {link.label}
                  </Id>
                ))}
              </span>
            </li>
          ))}
        </ol>
      ) : null}
      {read.hasNextPage ? (
        <Button
          className="self-start"
          disabled={read.isFetching}
          pending={read.isFetchingNextPage}
          pendingLabel="Loading history…"
          onClick={() => void read.fetchNextPage()}
        >
          More history
        </Button>
      ) : null}
    </section>
  );
}

function MilestoneReplans({ slug, id }: { slug: string; id: string }) {
  const read = useQuery(milestoneReplansQuery(slug, id));
  const data = read.data;
  return (
    <Card>
      <h3 className="font-title text-16 font-semibold">
        <Id>{id}</Id>
        {data
          ? data.revision > 0
            ? ` · revision ${String(data.revision)}`
            : " · no published plan"
          : null}
      </h3>
      {read.isPending ? <Skeleton /> : null}
      <GoalLoadState read={read} />
      {data?.replans.length ? (
        <ol className="flex flex-col gap-8">
          {data.replans.map((replan) => {
            const line = replanLine(slug, replan);
            return (
              <li key={line.revision} className="flex flex-col gap-2 text-14">
                <HrefLink href={line.href} className={LINK}>
                  {line.text}
                </HrefLink>
                {line.route || line.decider ? (
                  <span className="text-text-2">
                    {line.route}
                    {line.route && line.decider ? " · " : null}
                    {line.decider ? <PersonName name={line.decider} /> : null}
                    {line.at !== null ? ` · ${formatDateTime(line.at)}` : null}
                  </span>
                ) : null}
                {line.reason ? (
                  <p className="whitespace-pre-wrap wrap-anywhere">
                    {line.reason}
                  </p>
                ) : null}
              </li>
            );
          })}
        </ol>
      ) : null}
    </Card>
  );
}

/** The published revisions of each milestone of the version, so a replan shows what changed the milestone's work and who decided it. */
export function Replans({ slug, value }: { slug: string; value: GoalVersion }) {
  const ids = value.draft.milestones.flatMap((item) => {
    const id = value.milestone_ids[item.key];
    return id === undefined ? [] : [id];
  });
  return (
    <section aria-label="Milestone revisions" className="flex flex-col gap-8">
      <h2 className={SECTION}>Milestone revisions</h2>
      {!ids.length ? <p className={NOTE}>No milestones defined</p> : null}
      {ids.map((id) => (
        <MilestoneReplans key={id} slug={slug} id={id} />
      ))}
    </section>
  );
}
