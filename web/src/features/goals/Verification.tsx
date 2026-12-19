import { useQuery, type UseQueryResult } from "@tanstack/react-query";
import { useState } from "react";
import {
  goalProgressQuery,
  type GoalDraft,
  type GoalProgress,
} from "@/api/goals";
import { Button } from "@/components/button/Button";
import { Id } from "@/components/id/Id";
import { formatDateTime } from "@/format/time";
import { cn } from "@/lib/cn";
import { PersonName } from "@/people/PersonName";
import { goalPath, idHref } from "@/routes/paths";
import {
  canReportRegression,
  EvidenceDialog,
  LABEL,
  type EvidenceChoice,
} from "./EvidenceDialog";
import { obligationOf, obligationText } from "./obligations";
import { GoalLoadState } from "./presentation";
import { workLine } from "./progress";

type Criterion = GoalProgress["criteria"][number];
type Evidence = Criterion["history"][number];

const STATUS: Record<string, string> = {
  in_progress: "In progress",
  needs_verification: "Needs verification",
  verified: "Verified",
  regressed: "Regressed",
  inactive: "Inactive",
  blocked: "Blocked",
  needs_plan: "Needs a plan",
  working: "Working",
  verifying: "Verifying",
  passed: "Passed",
  failed: "Failed",
  missing: "Missing proof",
  stale: "Stale proof · retest needed",
  invalidated: "Invalidated",
};

function State({ value }: { value: string }) {
  return (
    <strong
      className={cn(
        "font-semibold text-text",
        (value === "passed" || value === "verified") && "text-ok",
        (value === "failed" ||
          value === "regressed" ||
          value === "invalidated") &&
          "text-bad",
      )}
    >
      {STATUS[value] ?? value}
    </strong>
  );
}

export function ActiveProgress({
  slug,
  goal,
  version,
}: {
  slug: string;
  goal: string;
  version: number;
}) {
  const read = useQuery(goalProgressQuery(slug, goal, version));
  return <ProgressSummary slug={slug} read={read} />;
}

export function ProgressSummary({
  slug,
  read,
}: {
  slug: string;
  read: UseQueryResult<GoalProgress>;
}) {
  if (!read.isEnabled) return null;
  const data = read.data;
  return (
    <section
      aria-label="Goal verification"
      className="flex flex-col gap-6 text-14"
    >
      <GoalLoadState read={read} />
      {read.isPending && <p role="status">Loading verification…</p>}
      {data && (
        <>
          <div className="flex flex-wrap items-baseline gap-x-12 gap-y-4">
            <Id href={goalPath(slug, data.goal, data.version)}>
              {data.goal} v{data.version}
            </Id>
            <span>
              Health: <State value={data.health} />
            </span>
            <span>
              {data.verified} of {data.required} required criteria verified
            </span>
          </div>
          {data.achieved_revision && (
            <p className="text-text-2">
              Achieved at{" "}
              <Id href={idHref(slug, "revision", data.achieved_revision)}>
                {data.achieved_revision}
              </Id>
              {data.achieved_at !== null && (
                <> · {formatDateTime(data.achieved_at)}</>
              )}
            </p>
          )}
          {data.next && (
            <p>
              <strong className="font-semibold">Next action:</strong>{" "}
              {data.next}
            </p>
          )}
        </>
      )}
    </section>
  );
}

export function MilestoneStatus({
  slug,
  milestone,
  required,
  verified,
}: {
  slug: string;
  milestone: GoalProgress["milestones"][number];
  required: number;
  verified: number;
}) {
  const work = workLine(milestone.work);
  return (
    <>
      <div className="flex flex-wrap gap-x-8">
        <State value={milestone.state} />
        {required > 0 && (
          <span>
            {verified} of {required} required milestone criteria verified
          </span>
        )}
        {milestone.missing.length > 0 && (
          <span>Missing: {milestone.missing.join(", ")}</span>
        )}
      </div>
      <div
        role="group"
        aria-label={`Owned tasks for ${milestone.id}`}
        className="flex flex-wrap items-center gap-x-8"
      >
        {milestone.tasks.length ? "Owned tasks:" : "No owned tasks"}
        {milestone.tasks.map((task) => (
          <Id
            key={task}
            href={idHref(slug, "task", task)}
            className="inline-flex items-center max-sm:min-h-44"
          >
            {task}
          </Id>
        ))}
      </div>
      {work && <p className="tabular-nums">{work}</p>}
    </>
  );
}

function References({ slug, evidence }: { slug: string; evidence: Evidence }) {
  const { revision, check, task, origin, regression, invalidates } = evidence;
  return (
    <>
      <Id href={idHref(slug, "revision", revision)}>{revision}</Id>
      {task && <Id href={idHref(slug, "task", task)}>{task}</Id>}
      {check && <Id href={idHref(slug, "checkrun", check)}>{check}</Id>}
      {origin && (
        <span className="min-w-0 wrap-anywhere">Flow origin: {origin}</span>
      )}
      {regression && (
        <span>
          Corrective request:{" "}
          <Id href={idHref(slug, "request", regression)}>{regression}</Id>
        </span>
      )}
      {invalidates !== null && <span>Invalidates #{invalidates}</span>}
      {!check && !origin && !regression && invalidates === null && (
        <span>Human attestation</span>
      )}
    </>
  );
}

export function CriterionProof({
  slug,
  item,
  row,
  progress,
  read,
  human,
  active,
}: {
  slug: string;
  item: GoalDraft["criteria"][number];
  row: Criterion;
  progress: GoalProgress;
  read: UseQueryResult<GoalProgress>;
  human?: string | null;
  active: boolean;
}) {
  const [inspect, setInspect] = useState(false);
  const [choice, setChoice] = useState<EvidenceChoice>();
  const latest = row.history[0];
  const obligation = obligationOf(progress, item.key);
  const current = active && progress.active;
  const inspectLabel = inspect ? "Hide proof" : "Inspect proof";
  function action(kind: EvidenceChoice["kind"]) {
    return (
      <Button
        size="sm"
        className="max-sm:min-h-44"
        aria-label={`${LABEL[kind]} for ${item.key}`}
        disabled={read.isFetching || read.isError}
        onClick={() => {
          setChoice({ kind, head: progress.head, scope: row.scope, latest });
        }}
      >
        {LABEL[kind]}
      </Button>
    );
  }
  return (
    <div className="flex flex-col gap-6 text-14">
      <div
        role="group"
        aria-label={`Proof status for ${item.key}`}
        className="flex flex-wrap items-baseline gap-x-10 gap-y-4 text-text-2"
      >
        <span>
          Current verdict: <State value={row.state} />
        </span>
        {latest && !inspect && (
          <>
            <span>
              Latest record by <PersonName name={latest.actor} />
            </span>
            <References slug={slug} evidence={latest} />
          </>
        )}
        {current && !row.ready && <span>Waiting for required work.</span>}
        {obligation && <span>{obligationText(obligation)}</span>}
      </div>
      <div className="flex flex-wrap gap-6">
        {latest && (
          <Button
            size="sm"
            className="max-sm:min-h-44"
            aria-label={`${inspectLabel} for ${item.key}`}
            aria-expanded={inspect}
            onClick={() => {
              setInspect(!inspect);
            }}
          >
            {inspectLabel}
          </Button>
        )}
        {current && human && (
          <>
            {row.ready && action(item.proof)}
            {canReportRegression(row) && action("regression")}
            {latest && latest.invalidates === null && action("invalidate")}
          </>
        )}
      </div>
      {inspect && (
        <ol
          aria-label={`Proof for ${item.key}`}
          className="flex flex-col gap-8"
        >
          {row.history.map((entry) => (
            <li
              key={entry.number}
              className="flex flex-col gap-4 rounded-m bg-sunken p-12"
            >
              <div className="flex flex-wrap items-baseline gap-x-10 gap-y-4">
                <strong className="font-semibold">
                  #{entry.number} ·{" "}
                  {entry.invalidates !== null
                    ? "Invalidation"
                    : entry.regression
                      ? "Regression"
                      : entry.passed
                        ? "Passed"
                        : "Failed"}
                </strong>
                <PersonName name={entry.actor} />
                <span className="text-text-2">
                  {formatDateTime(entry.created_at)}
                </span>
                {entry.used_for_achievement && (
                  <span>Used for achievement</span>
                )}
              </div>
              <div className="flex flex-wrap gap-x-10 text-text-2">
                <References slug={slug} evidence={entry} />
              </div>
              <p className="whitespace-pre-wrap">{entry.note}</p>
            </li>
          ))}
        </ol>
      )}
      {choice && human && (
        <EvidenceDialog
          slug={slug}
          human={human}
          item={item}
          choice={choice}
          progress={progress}
          row={row}
          active={current}
          read={read}
          close={() => {
            setChoice(undefined);
          }}
        />
      )}
    </div>
  );
}
