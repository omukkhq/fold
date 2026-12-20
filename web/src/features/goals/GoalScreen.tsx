import * as RadixTabs from "@radix-ui/react-tabs";
import { useQuery, type UseQueryResult } from "@tanstack/react-query";
import { ArrowLeft } from "lucide-react";
import { useMemo, useState } from "react";
import { isApiError } from "@/api/errors";
import {
  goalQuery,
  goalProgressQuery,
  type GoalProgress,
  milestoneQuery,
  type GoalDraft,
  type GoalVersion,
} from "@/api/goals";
import { sessionQuery } from "@/api/queries";
import { HrefLink } from "@/app/HrefLink";
import { MissingPanel } from "@/app/MissingPanel";
import { Button } from "@/components/button/Button";
import { Card } from "@/components/card/Card";
import { TAB_BY_STATE, TAB_LIST } from "@/components/overlay/tabStyles";
import { Id } from "@/components/id/Id";
import { Skeleton } from "@/components/states/Skeleton";
import { formatDateTime } from "@/format/time";
import { cn } from "@/lib/cn";
import { focusRing } from "@/lib/focus";
import { MentionText } from "@/mentions/MentionText";
import { PersonName } from "@/people/PersonName";
import { goalPath, projectPath } from "@/routes/paths";
import { GoalCostSection } from "../cost/GoalCostSection";
import { MilestonePlans } from "../plan-reviews/MilestonePlans";
import { AdoptionDialog } from "./AdoptionDialog";
import { GoalActions } from "./GoalActions";
import { GoalControls } from "./GoalControls";
import { GoalDiff } from "./GoalDiff";
import { GoalEditor } from "./GoalEditor";
import { GoalHistory, Replans } from "./GoalHistory";
import {
  CriterionProof,
  MilestoneStatus,
  ProgressSummary,
} from "./Verification";
import { GoalLoadState, PAGE, TITLE, versionLabel } from "./presentation";
import { planningLabel, usageLines } from "./progress";
import { GOAL_TAB_LABEL, GOAL_TABS, goalTabPath, type GoalTab } from "./tabs";
import { TransferDialog } from "./TransferDialog";
import { Link } from "@tanstack/react-router";

const LINK = cn(
  "inline-flex items-center gap-6 rounded-s text-14 text-accent hover:underline max-sm:min-h-44",
  focusRing,
);
const SECTION = "font-title text-18 font-semibold";
const NOTE = "text-14 text-text-2";
const PROOF = { check: "Check", flow: "Flow", human: "Human" };

interface Detail {
  slug: string;
  value: GoalVersion;
}

interface ExactProgress {
  data: GoalProgress;
  criteria: Map<string, GoalProgress["criteria"][number]>;
  milestones: Map<string, GoalProgress["milestones"][number]>;
}

function BoardLink({
  slug,
  value,
  milestone,
}: Detail & { milestone?: string }) {
  const { goal, version } = value.summary;
  return (
    <Link
      className={LINK}
      to="/p/$slug/board"
      params={{ slug }}
      search={{ goal, goalVersion: version, milestone }}
      aria-label={`Open filtered board for ${goal} v${String(version)}${milestone ? ` · ${milestone}` : ""}`}
    >
      Open filtered board
    </Link>
  );
}

/** Only the goal overview may show active totals beside a replacement draft. */
function useProgress(
  slug: string,
  { summary }: GoalVersion,
  subject: "goal" | "milestone",
) {
  const { goal, version, review } = summary;
  const approved = review.decision === "approve";
  const overview =
    !approved && subject === "goal" ? review.active_version : null;
  const read = useQuery({
    ...goalProgressQuery(slug, goal, overview ?? version),
    enabled: approved || overview !== null,
  });
  const data = approved ? read.data : undefined;
  const exact = useMemo(() => {
    if (!data) return;
    const index: ExactProgress = {
      data,
      criteria: new Map(),
      milestones: new Map(),
    };
    for (const row of data.criteria) index.criteria.set(row.key, row);
    for (const row of data.milestones) index.milestones.set(row.key, row);
    return index;
  }, [data]);
  return { read, exact };
}

function ActiveVersion({ slug, value }: Detail) {
  const { goal, version, review } = value.summary;
  if (review.active_version === version) return null;
  if (review.active_version === null)
    return <p className={NOTE}>No active version yet.</p>;
  return (
    <HrefLink
      className={cn(LINK, "self-start font-semibold")}
      href={goalPath(slug, goal, review.active_version)}
    >
      Active v{review.active_version}
    </HrefLink>
  );
}

function Versions({ slug, value, latest }: Detail & { latest?: number }) {
  const { goal, version } = value.summary;
  // Numbered versions are consecutive. Keep a bounded window even for a long history.
  const last = Math.max(version, latest ?? version);
  const first = Math.max(1, Math.min(last - 8, version - 4));
  const end = Math.min(last, first + 8);
  function link(n: number) {
    return (
      <Id
        key={n}
        href={goalPath(slug, goal, n)}
        aria-current={n === version ? "page" : undefined}
        className="inline-flex min-h-32 items-center rounded-s px-8 aria-[current=page]:bg-accent-soft max-sm:min-h-44"
      >
        v{n}
      </Id>
    );
  }
  return (
    <nav
      aria-label="Version history"
      className="flex flex-wrap items-center gap-6 text-14"
    >
      <span className="mr-6 font-semibold">Version history</span>
      {first > 1 ? <>{link(1)} …</> : null}
      {Array.from({ length: end - first + 1 }, (_, index) =>
        link(first + index),
      )}
      {last > end ? <>… {link(last)}</> : null}
    </nav>
  );
}

function Boundary({ title, items }: { title: string; items: string[] }) {
  return (
    <div className="min-w-0">
      <h2 className={SECTION}>{title}</h2>
      {items.length ? (
        <ul className="list-disc space-y-4 pl-18">
          {items.map((item, index) => (
            <li key={index} className="whitespace-pre-wrap">
              {item}
            </li>
          ))}
        </ul>
      ) : (
        <p className={NOTE}>None specified</p>
      )}
    </div>
  );
}

function Criteria({
  slug,
  criteria,
  progress,
  read,
  active,
}: {
  slug: string;
  criteria: GoalDraft["criteria"];
  progress?: ExactProgress;
  read: UseQueryResult<GoalProgress>;
  active: boolean;
}) {
  const session = useQuery({ ...sessionQuery(), enabled: !!progress }).data;
  const human = session?.authenticated ? session.human : null;
  return (
    <section className="flex flex-col gap-8">
      <h2 className={SECTION}>Success criteria</h2>
      {!criteria.length ? <p className={NOTE}>No criteria defined</p> : null}
      {[true, false].map((required) => {
        const group = criteria.filter((item) => item.required === required);
        if (!group.length) return null;
        return (
          <Card key={String(required)}>
            <h3 className="font-title text-16 font-semibold">
              {required ? "Required" : "Optional"}
            </h3>
            <ul className="flex flex-col gap-12">
              {group.map((item) => {
                const row = progress?.criteria.get(item.key);
                return (
                  <li key={item.key} className="flex flex-col gap-6">
                    <div className="flex flex-wrap items-baseline gap-x-10 text-14">
                      <strong className="font-semibold">{item.key}</strong>
                      <span className="text-text-2">
                        Proof: {PROOF[item.proof]}
                      </span>
                      {item.target && (
                        <span className="whitespace-pre-wrap text-text-2">
                          Target: {item.target}
                        </span>
                      )}
                    </div>
                    <p className="whitespace-pre-wrap">{item.expect}</p>
                    {row && progress && (
                      <CriterionProof
                        key={`${slug}:${progress.data.goal}:${String(progress.data.version)}:${human ?? ""}`}
                        slug={slug}
                        item={item}
                        row={row}
                        progress={progress.data}
                        read={read}
                        human={human}
                        active={active}
                      />
                    )}
                  </li>
                );
              })}
            </ul>
          </Card>
        );
      })}
    </section>
  );
}

function MilestoneInfo({
  slug,
  value,
  item,
  progress,
}: Detail & {
  item: GoalDraft["milestones"][number];
  progress?: ExactProgress;
}) {
  const { summary, milestone_ids } = value;
  const milestone = progress?.milestones.get(item.key);
  let required = 0;
  let verified = 0;
  if (progress) {
    for (const key of item.criteria) {
      const row = progress.criteria.get(key);
      if (!row?.required) continue;
      required++;
      if (row.state === "passed") verified++;
    }
  }
  return (
    <div className="flex flex-col gap-4 text-14 text-text-2">
      {milestone && (
        <MilestoneStatus
          slug={slug}
          milestone={milestone}
          required={required}
          verified={verified}
        />
      )}
      <p>Criteria: {item.criteria.join(", ") || "None"}</p>
      <div className="flex flex-wrap items-center gap-x-8">
        Prerequisites:{" "}
        {!item.needs.length
          ? "None"
          : item.needs.map((key) => {
              const id = milestone_ids[key];
              return (
                <HrefLink
                  key={key}
                  href={goalPath(slug, summary.goal, summary.version, id)}
                  className={LINK}
                >
                  <Id>{id}</Id> {key}
                </HrefLink>
              );
            })}
      </div>
    </div>
  );
}

function Milestone({ slug, value, id }: Detail & { id: string }) {
  const { summary, draft, milestone_ids } = value;
  const progress = useProgress(slug, value, "milestone");
  const item = draft.milestones.find((row) => milestone_ids[row.key] === id);
  if (!item)
    return <MissingPanel slug={slug} missing={{ kind: "milestone", id }} />;
  const selected = new Set(item.criteria);
  return (
    <>
      <div className="flex flex-wrap items-center justify-between gap-8">
        <HrefLink
          className={LINK}
          href={goalTabPath(slug, summary.goal, "milestones", summary.version)}
        >
          <ArrowLeft size={14} aria-hidden="true" /> Back to {summary.goal} v
          {summary.version}
        </HrefLink>
        <BoardLink slug={slug} value={value} milestone={id} />
      </div>
      <header className="flex flex-col gap-6">
        <div className={NOTE}>
          Milestone{" "}
          <Id href={goalPath(slug, summary.goal, summary.version, id)}>{id}</Id>{" "}
          · {item.key} · {versionLabel(summary)}
        </div>
        <h1 className={cn(TITLE, "whitespace-pre-wrap")}>{item.outcome}</h1>
        <p>Goal: {summary.outcome}</p>
        <ActiveVersion slug={slug} value={value} />
      </header>
      {progress.read.isEnabled ? (
        <ProgressSummary slug={slug} read={progress.read} />
      ) : (
        <p className={NOTE}>
          This version has no owned tasks or proof. It has not been approved.
        </p>
      )}
      <Card>
        <MilestoneInfo
          slug={slug}
          value={value}
          item={item}
          progress={progress.exact}
        />
      </Card>
      <Criteria
        slug={slug}
        progress={progress.exact}
        read={progress.read}
        active={summary.review.active_version === summary.version}
        criteria={draft.criteria.filter((criterion) =>
          selected.has(criterion.key),
        )}
      />
      <MilestonePlans slug={slug} id={id} />
      {summary.review.active_version === summary.version && (
        <Adoption slug={slug} goal={summary.goal} milestone={id} />
      )}
      <HrefLink
        className={cn(LINK, "self-start")}
        href={goalPath(slug, summary.goal)}
      >
        Latest version of {summary.goal}
      </HrefLink>
    </>
  );
}

/** A signed-in person can make existing tasks the milestone's own, or move a task here from another milestone; main can only stage an adoption for them. */
function Adoption({
  slug,
  goal,
  milestone,
}: {
  slug: string;
  goal: string;
  milestone: string;
}) {
  const session = useQuery(sessionQuery()).data;
  const human = session?.authenticated ? session.human : null;
  const [open, setOpen] = useState(false);
  const [moving, setMoving] = useState(false);
  if (!human) return null;
  return (
    <section className="flex flex-col items-start gap-8">
      <h2 className={SECTION}>Existing tasks</h2>
      <p className={NOTE}>
        Tasks made before this goal can join this milestone, and an open task of
        another milestone can move here. Nothing changes in their work.
      </p>
      <div className="flex flex-wrap gap-8">
        <Button
          onClick={() => {
            setOpen(true);
          }}
        >
          Preview adoption
        </Button>
        <Button
          onClick={() => {
            setMoving(true);
          }}
        >
          Move a task here
        </Button>
      </div>
      {moving && (
        <TransferDialog
          key={human}
          slug={slug}
          milestone={milestone}
          human={human}
          close={() => {
            setMoving(false);
          }}
        />
      )}
      {open && (
        <AdoptionDialog
          key={human}
          slug={slug}
          goal={goal}
          milestone={milestone}
          human={human}
          close={() => {
            setOpen(false);
          }}
        />
      )}
    </section>
  );
}

interface TabProps {
  /** The tab on screen; the overview when the address names none. */
  tab?: GoalTab;
  onTab?: (tab: GoalTab) => void;
}

function Goal({
  slug,
  value,
  pinned,
  read,
  tab = "overview",
  onTab,
}: Detail & {
  pinned: boolean;
  read: UseQueryResult<GoalVersion>;
} & TabProps) {
  const { draft, summary, milestone_ids } = value;
  const { goal, version, review } = summary;
  const latest = useQuery({ ...goalQuery(slug, goal), enabled: pinned });
  const last = pinned ? latest.data?.summary.version : version;
  const progress = useProgress(slug, value, "goal");
  const actions = {
    slug,
    value,
    latest: last,
    failedRead: read.isError
      ? read
      : pinned && latest.isError
        ? latest
        : undefined,
    refreshing: read.isFetching || latest.isFetching,
  };
  return (
    <>
      <div className="flex flex-wrap items-center justify-between gap-8">
        <HrefLink href={projectPath(slug, "goals")} className={LINK}>
          <ArrowLeft size={14} aria-hidden="true" /> All goals
        </HrefLink>
        <BoardLink slug={slug} value={value} />
        <HrefLink href={projectPath(slug, "plan-reviews")} className={LINK}>
          Plan reviews
        </HrefLink>
        {!pinned ? <GoalEditor slug={slug} latest={value} /> : null}
      </div>
      <header className="flex flex-col gap-6">
        <p className={NOTE}>
          <Id>{goal}</Id> · {versionLabel(summary, last)} ·{" "}
          {planningLabel(value)}
        </p>
        <h1 className={cn(TITLE, "whitespace-pre-wrap")}>{draft.outcome}</h1>
        <p className={NOTE}>
          Owner: <PersonName name={summary.owner} /> · Saved by{" "}
          <PersonName name={summary.created_by} /> ·{" "}
          {formatDateTime(summary.created_at)}
        </p>
        {review.submitted_by && review.submitted_at !== null && (
          <p className={NOTE}>
            Submitted by <PersonName name={review.submitted_by} /> ·{" "}
            {formatDateTime(review.submitted_at)}
          </p>
        )}
        {review.decided_by && review.decided_at !== null && (
          <p className={NOTE}>
            {review.decision === "approve" ? "Approved" : "Returned"} by{" "}
            <PersonName name={review.decided_by} /> ·{" "}
            {formatDateTime(review.decided_at)}
          </p>
        )}
        {review.reason && (
          <p className="whitespace-pre-wrap">{review.reason}</p>
        )}
        <ActiveVersion slug={slug} value={value} />
        {pinned ? (
          <HrefLink
            href={goalPath(slug, goal)}
            className={cn(LINK, "self-start")}
          >
            Latest version
          </HrefLink>
        ) : null}
        {draft.rationale && <MentionText slug={slug} text={draft.rationale} />}
      </header>
      {pinned && <GoalLoadState read={latest} />}
      {last !== undefined &&
        last > version &&
        review.active_version !== version && (
          <p className={NOTE}>
            This is a past version. Only the latest version can be submitted or
            reviewed.
          </p>
        )}
      <RadixTabs.Root
        value={tab}
        onValueChange={(next) => {
          const chosen = GOAL_TABS.find((item) => item === next);
          if (chosen) onTab?.(chosen);
        }}
        className="flex flex-col gap-16"
      >
        <RadixTabs.List
          aria-label={`${goal} views`}
          className={cn(TAB_LIST, "flex-wrap gap-x-22 gap-y-0")}
        >
          {GOAL_TABS.map((item) => (
            <RadixTabs.Trigger
              key={item}
              value={item}
              className={cn(TAB_BY_STATE, focusRing, "max-sm:min-h-44")}
            >
              {GOAL_TAB_LABEL[item]}
            </RadixTabs.Trigger>
          ))}
        </RadixTabs.List>
        <RadixTabs.Content
          value="overview"
          className={cn("flex flex-col gap-16", focusRing)}
        >
          <ProgressSummary slug={slug} read={progress.read} />
          <GoalControls slug={slug} read={progress.read} />
          <GoalActions {...actions} part="review" />
          {version > 1 && (
            <GoalDiff
              slug={slug}
              value={value}
              key={`${String(version)}:${String(review.submitted_at)}`}
            />
          )}
          <Card className="grid gap-16 md:grid-cols-2">
            <Boundary title="Constraints" items={draft.constraints} />
            <Boundary title="Exclusions" items={draft.exclusions} />
          </Card>
          <Criteria
            slug={slug}
            criteria={draft.criteria}
            progress={progress.exact}
            read={progress.read}
            active={review.active_version === version}
          />
        </RadixTabs.Content>
        <RadixTabs.Content
          value="milestones"
          className={cn("flex flex-col gap-8", focusRing)}
        >
          <h2 className={SECTION}>Milestones</h2>
          {!draft.milestones.length ? (
            <p className={NOTE}>No milestones defined</p>
          ) : null}
          {draft.milestones.map((item) => {
            const id = milestone_ids[item.key];
            return (
              <Card key={item.key}>
                <h3 className="flex flex-wrap items-center gap-x-8">
                  <Id
                    className="inline-flex items-center max-sm:min-h-44"
                    href={goalPath(slug, summary.goal, summary.version, id)}
                  >
                    {id}
                  </Id>
                  <span className={NOTE}>{item.key}</span>
                </h3>
                <p className="whitespace-pre-wrap">{item.outcome}</p>
                <MilestoneInfo
                  slug={slug}
                  value={value}
                  item={item}
                  progress={progress.exact}
                />
                {id !== undefined && (
                  <>
                    <BoardLink slug={slug} value={value} milestone={id} />
                    <MilestonePlans slug={slug} id={id} />
                  </>
                )}
              </Card>
            );
          })}
        </RadixTabs.Content>
        <RadixTabs.Content
          value="history"
          className={cn("flex flex-col gap-16", focusRing)}
        >
          <Versions slug={slug} value={value} latest={last} />
          <GoalHistory slug={slug} goal={goal} />
          <Replans slug={slug} value={value} />
        </RadixTabs.Content>
        <RadixTabs.Content value="cost" className={focusRing}>
          <GoalCostSection slug={slug} goal={goal} />
        </RadixTabs.Content>
        <RadixTabs.Content
          value="delegation"
          className={cn("flex flex-col gap-16", focusRing)}
        >
          {!value.delegation && (
            <p className={NOTE}>
              {goal} v{version} proposes no delegation: each milestone plan
              waits for a person&apos;s decision.
            </p>
          )}
          {progress.exact?.data.delegation && (
            <ul
              aria-label="Delegation usage"
              className="flex flex-col gap-2 text-14 text-text-2 tabular-nums"
            >
              {usageLines(progress.exact.data.delegation).map((line) => (
                <li key={line}>{line}</li>
              ))}
            </ul>
          )}
          <GoalActions {...actions} part="delegation" />
        </RadixTabs.Content>
      </RadixTabs.Root>
    </>
  );
}

function Read({
  slug,
  read,
  goal,
  version,
  milestone,
  tab,
  onTab,
}: {
  slug: string;
  read: UseQueryResult<GoalVersion>;
  goal?: string;
  version?: number;
  milestone?: string;
} & TabProps) {
  if (isApiError(read.error, "not_found")) {
    return (
      <MissingPanel
        slug={slug}
        missing={
          goal
            ? {
                kind: "goal",
                id:
                  version === undefined ? goal : `${goal} v${String(version)}`,
              }
            : { kind: "milestone", id: milestone ?? "" }
        }
      />
    );
  }
  return (
    <div className={PAGE}>
      <GoalLoadState read={read} />
      {read.isPending ? <Skeleton /> : null}
      {read.data ? (
        milestone ? (
          <Milestone slug={slug} value={read.data} id={milestone} />
        ) : (
          <Goal
            slug={slug}
            value={read.data}
            pinned={version !== undefined}
            read={read}
            tab={tab}
            onTab={onTab}
          />
        )
      ) : null}
    </div>
  );
}

export function GoalScreen(
  props: {
    slug: string;
    goal: string;
    version?: number;
    milestone?: string;
  } & TabProps,
) {
  const read = useQuery(goalQuery(props.slug, props.goal, props.version));
  return <Read {...props} read={read} />;
}

export function MilestoneScreen({ slug, id }: { slug: string; id: string }) {
  const read = useQuery(milestoneQuery(slug, id));
  return <Read slug={slug} read={read} milestone={id} />;
}
