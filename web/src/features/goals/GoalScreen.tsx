import { useQuery, type UseQueryResult } from "@tanstack/react-query";
import { ArrowLeft } from "lucide-react";
import { isApiError } from "@/api/errors";
import {
  goalQuery,
  milestoneQuery,
  type GoalDraft,
  type GoalVersion,
} from "@/api/goals";
import { HrefLink } from "@/app/HrefLink";
import { MissingPanel } from "@/app/MissingPanel";
import { Card } from "@/components/card/Card";
import { Id } from "@/components/id/Id";
import { Skeleton } from "@/components/states/Skeleton";
import { formatDateTime } from "@/format/time";
import { cn } from "@/lib/cn";
import { focusRing } from "@/lib/focus";
import { MentionText } from "@/mentions/MentionText";
import { PersonName } from "@/people/PersonName";
import { goalPath, projectPath } from "@/routes/paths";
import { GoalEditor } from "./GoalEditor";
import { GoalLoadState, PAGE, TITLE } from "./presentation";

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

function History({ slug, value, pinned }: Detail & { pinned: boolean }) {
  const { goal, version } = value.summary;
  // Numbered versions are consecutive. Keep a bounded window even for a long history.
  const latest = useQuery({ ...goalQuery(slug, goal), enabled: pinned });
  const last = Math.max(version, latest.data?.summary.version ?? version);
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
      {pinned ? (
        <HrefLink href={goalPath(slug, goal)} className={LINK}>
          Latest draft
        </HrefLink>
      ) : null}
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

function Criteria({ criteria }: { criteria: GoalDraft["criteria"] }) {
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
              {group.map((item) => (
                <li key={item.key}>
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
                </li>
              ))}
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
}: Detail & { item: GoalDraft["milestones"][number] }) {
  const { summary, milestone_ids } = value;
  return (
    <div className="flex flex-col gap-4 text-14 text-text-2">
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
  const item = draft.milestones.find((row) => milestone_ids[row.key] === id);
  if (!item)
    return <MissingPanel slug={slug} missing={{ kind: "milestone", id }} />;
  const selected = new Set(item.criteria);
  return (
    <>
      <HrefLink
        className={cn(LINK, "self-start")}
        href={goalPath(slug, summary.goal, summary.version)}
      >
        <ArrowLeft size={14} aria-hidden="true" /> Back to {summary.goal} v
        {summary.version}
      </HrefLink>
      <header className="flex flex-col gap-6">
        <div className={NOTE}>
          Milestone{" "}
          <Id href={goalPath(slug, summary.goal, summary.version, id)}>{id}</Id>{" "}
          · {item.key} · Draft v{summary.version}
        </div>
        <h1 className={cn(TITLE, "whitespace-pre-wrap")}>{item.outcome}</h1>
        <p>Goal: {summary.outcome}</p>
      </header>
      <Card>
        <MilestoneInfo slug={slug} value={value} item={item} />
      </Card>
      <Criteria
        criteria={draft.criteria.filter((criterion) =>
          selected.has(criterion.key),
        )}
      />
      <HrefLink
        className={cn(LINK, "self-start")}
        href={goalPath(slug, summary.goal)}
      >
        Latest draft of {summary.goal}
      </HrefLink>
    </>
  );
}

function Goal({ slug, value, pinned }: Detail & { pinned: boolean }) {
  const { draft, summary, milestone_ids } = value;
  return (
    <>
      <div className="flex flex-wrap items-center justify-between gap-8">
        <HrefLink href={projectPath(slug, "goals")} className={LINK}>
          <ArrowLeft size={14} aria-hidden="true" /> All goals
        </HrefLink>
        {!pinned ? <GoalEditor slug={slug} latest={value} /> : null}
      </div>
      <header className="flex flex-col gap-6">
        <p className={NOTE}>
          <Id>{summary.goal}</Id> · Draft v{summary.version} · Plan by plan
        </p>
        <h1 className={cn(TITLE, "whitespace-pre-wrap")}>{draft.outcome}</h1>
        <p className={NOTE}>
          Owner: <PersonName name={summary.owner} /> · Saved by{" "}
          <PersonName name={summary.created_by} /> ·{" "}
          {formatDateTime(summary.created_at)}
        </p>
        {draft.rationale && <MentionText slug={slug} text={draft.rationale} />}
      </header>
      <History slug={slug} value={value} pinned={pinned} />
      <Card className="grid gap-16 md:grid-cols-2">
        <Boundary title="Constraints" items={draft.constraints} />
        <Boundary title="Exclusions" items={draft.exclusions} />
      </Card>
      <Criteria criteria={draft.criteria} />
      <section className="flex flex-col gap-8">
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
              <MilestoneInfo slug={slug} value={value} item={item} />
            </Card>
          );
        })}
      </section>
    </>
  );
}

function Read({
  slug,
  read,
  goal,
  version,
  milestone,
}: {
  slug: string;
  read: UseQueryResult<GoalVersion>;
  goal?: string;
  version?: number;
  milestone?: string;
}) {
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
          <Goal slug={slug} value={read.data} pinned={version !== undefined} />
        )
      ) : null}
    </div>
  );
}

export function GoalScreen(props: {
  slug: string;
  goal: string;
  version?: number;
  milestone?: string;
}) {
  const read = useQuery(goalQuery(props.slug, props.goal, props.version));
  return <Read {...props} read={read} />;
}

export function MilestoneScreen({ slug, id }: { slug: string; id: string }) {
  const read = useQuery(milestoneQuery(slug, id));
  return <Read slug={slug} read={read} milestone={id} />;
}
