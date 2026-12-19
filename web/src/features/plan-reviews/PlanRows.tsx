import type { UseQueryResult } from "@tanstack/react-query";
import { ChevronRight } from "lucide-react";
import { apiErrorCode } from "@/api/errors";
import type { PlanSummary } from "@/api/planCandidates";
import { HrefLink } from "@/app/HrefLink";
import { Chip } from "@/components/badge/Chip";
import { Button } from "@/components/button/Button";
import { IdLink } from "@/components/id/IdLink";
import { FailurePanel } from "@/components/states/FailurePanel";
import { Skeleton } from "@/components/states/Skeleton";
import { failureText } from "@/format/failure";
import { formatDateTime } from "@/format/time";
import { cn } from "@/lib/cn";
import { focusRing } from "@/lib/focus";
import { PersonName } from "@/people/PersonName";
import { idHref, planReviewPath } from "@/routes/paths";

export function PlanLoadState({
  read,
}: {
  read: Pick<UseQueryResult, "data" | "error" | "isPending" | "refetch">;
}) {
  if (read.isPending) return <Skeleton />;
  if (!read.error) return null;
  return (
    <FailurePanel
      title={
        read.data
          ? "Refresh failed. Showing the last saved plans."
          : "Could not load plan data"
      }
      text={failureText(read.error)}
      code={apiErrorCode(read.error)}
      action={<Button onClick={() => void read.refetch()}>Retry</Button>}
    />
  );
}

export function scopeText({ scope }: PlanSummary) {
  return scope
    ? `${scope.goal} v${String(scope.goal_version)} · ${scope.milestone} · based on revision ${String(scope.expected_plan_revision)}`
    : "No milestone";
}

export function planStatus(plan: PlanSummary) {
  switch (plan.decision?.action) {
    case "approve_and_publish":
      return "Published";
    case "terminal_consent":
      return "Published with terminal consent";
    case "delegated":
      return "Published under the goal's delegation";
    case "request_changes":
      return "Changes requested";
    default:
      return plan.version === plan.latest_version
        ? "Awaiting approval"
        : "Superseded";
  }
}

/** The detail and discussion are separate destinations, both pinned to this row. */
export function PlanRows({
  slug,
  plans,
  onOpen,
}: {
  slug: string;
  plans: PlanSummary[];
  onOpen?: () => void;
}) {
  return (
    <ul className="flex flex-col gap-8">
      {plans.map((plan) => (
        <li
          key={`${plan.name}:${String(plan.version)}`}
          className="rounded-m bg-surface text-14 wrap-anywhere text-text"
        >
          <HrefLink
            href={planReviewPath(slug, plan.name, plan.version)}
            onClick={onOpen}
            className={cn(
              "flex items-center gap-8 rounded-m px-10 py-10 hover:bg-sunken",
              focusRing,
            )}
          >
            <div className="flex min-w-0 flex-1 flex-col gap-4">
              <div className="flex flex-wrap items-baseline gap-x-10 gap-y-2">
                <strong>
                  {plan.name} v{plan.version}
                </strong>
                <span className="text-accent">{planStatus(plan)}</span>
                {plan.beyond_delegation ? <Chip>Beyond delegation</Chip> : null}
              </div>
              <span className="line-clamp-3">{plan.summary}</span>
              <span className="text-13 text-text-2">{scopeText(plan)}</span>
              <span className="text-13 text-text-2">
                <PersonName name={plan.author} /> ·{" "}
                {formatDateTime(plan.created_at)}
              </span>
            </div>
            <ChevronRight
              className="shrink-0 text-text-2"
              size={16}
              aria-hidden="true"
            />
          </HrefLink>
          {plan.thread ? (
            <IdLink
              href={idHref(slug, "message", plan.thread)}
              onClick={onOpen}
              className="mx-10 mb-8 inline-flex items-center max-sm:min-h-44"
            >
              Discussion {plan.thread}
            </IdLink>
          ) : null}
        </li>
      ))}
    </ul>
  );
}
