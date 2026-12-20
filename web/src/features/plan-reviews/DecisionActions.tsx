import {
  useIsMutating,
  useMutation,
  useQuery,
  useQueryClient,
} from "@tanstack/react-query";
import { useState, type ReactNode } from "react";
import { apiErrorCode } from "@/api/errors";
import { goalQuery } from "@/api/goals";
import { keys } from "@/api/keys";
import {
  decidePlan,
  milestonePlansQuery,
  pendingPlansQuery,
  planCandidateQuery,
  type PlanDecision,
  type PlanSummary,
} from "@/api/planCandidates";
import { sessionQuery } from "@/api/queries";
import { Button } from "@/components/button/Button";
import { Textarea } from "@/components/form/controls";
import { FailurePanel } from "@/components/states/FailurePanel";
import { failureText } from "@/format/failure";
import { PersonName } from "@/people/PersonName";
import { humanActor } from "@/people/names";
import { scopeText } from "./PlanRows";

function refusal(error: unknown) {
  switch (apiErrorCode(error)) {
    case "plan_version_stale":
      return "This preview is out of date. Review the current plan or ask main to prepare a new version.";
    case "plan_decision_conflict":
      return "This version was already decided. Check the recorded decision.";
    case "milestone_blocked":
      return "The milestone is blocked: a prerequisite milestone is not verified, or the goal version is achieved. Check the goal before publishing.";
    case "goal_not_approved":
      return "The goal version in this plan is not active. Ask main to revise the plan.";
    case null:
    case "daemon_unavailable":
      return "The response was lost. Check the recorded decision before trying again.";
    default:
      return failureText(error);
  }
}

interface DecisionProps {
  slug: string;
  plan: PlanSummary;
  human: string;
  disabled: boolean;
}

export function DecisionActions(props: DecisionProps) {
  const { scope } = props.plan;
  return scope ? (
    <ScopedDecision {...props} scope={scope} />
  ) : (
    <DecisionForm {...props} publishDisabled={false} />
  );
}

/** Another plan can advance this milestone while this candidate remains its own latest version. */
function ScopedDecision({
  scope,
  ...props
}: DecisionProps & { scope: NonNullable<PlanSummary["scope"]> }) {
  const goal = useQuery(goalQuery(props.slug, scope.goal));
  const milestone = useQuery(milestonePlansQuery(props.slug, scope.milestone));
  const active = goal.data?.summary.review.active_version;
  const revision = milestone.data?.revision;
  const checking = goal.isFetching || milestone.isFetching;
  const failed = goal.isError || milestone.isError;
  const mismatch =
    active !== scope.goal_version || revision !== scope.expected_plan_revision;
  return (
    <DecisionForm {...props} publishDisabled={checking || failed || mismatch}>
      {failed ? (
        <FailurePanel
          title="Cannot verify the current goal and milestone"
          text="Refresh their status before publishing. You can still request changes."
          code={apiErrorCode(goal.error ?? milestone.error)}
          action={
            <Button
              onClick={() => {
                if (goal.isError) void goal.refetch();
                if (milestone.isError) void milestone.refetch();
              }}
            >
              Retry
            </Button>
          }
        />
      ) : checking || active === undefined || revision === undefined ? (
        <p role="status">Checking the active goal and milestone revision…</p>
      ) : mismatch ? (
        <div role="status" className="rounded-m bg-warn-soft p-12 text-14">
          {active !== scope.goal_version ? (
            <p>
              {scope.goal}{" "}
              {active === null
                ? "has no active version"
                : `is active at v${String(active)}`}
              . This plan requires v{scope.goal_version}.
            </p>
          ) : null}
          {revision !== scope.expected_plan_revision ? (
            <p>
              {scope.milestone} is at revision {revision}. This plan was
              prepared against revision {scope.expected_plan_revision}.
            </p>
          ) : null}
          Request changes so main can prepare an updated plan.
        </div>
      ) : null}
    </DecisionForm>
  );
}

function DecisionForm({
  slug,
  plan,
  human,
  disabled,
  publishDisabled,
  children,
}: DecisionProps & { publishDisabled: boolean; children?: ReactNode }) {
  const { name, version } = plan;
  const client = useQueryClient();
  const [reason, setReason] = useState("");
  const { queryKey } = planCandidateQuery(slug, name, version);
  const busy = useIsMutating({ mutationKey: queryKey }) > 0;
  const decision = useMutation({
    mutationKey: queryKey,
    networkMode: "always",
    retry: false,
    mutationFn: (body: PlanDecision) => decidePlan(slug, name, version, body),
    onSuccess: async (receipt) => {
      // A GET started before the decision cannot overwrite the committed receipt.
      await client.cancelQueries({ queryKey, exact: true });
      client.setQueryData(queryKey, (current) =>
        current &&
        current.summary.latest_version > receipt.summary.latest_version
          ? {
              ...receipt,
              summary: {
                ...receipt.summary,
                latest_version: current.summary.latest_version,
              },
            }
          : receipt,
      );
      // An unavailable follow-up read should not leave a committed decision in Needs you.
      client.setQueryData(pendingPlansQuery(slug).queryKey, (plans) =>
        plans?.filter((item) => item.name !== name || item.version !== version),
      );
      if (receipt.summary.decision?.action === "approve_and_publish") {
        for (const key of [
          keys.board(slug),
          keys.taskList(slug),
          keys.taskPlans(slug),
          keys.tasks(slug),
        ]) {
          void client.invalidateQueries({ queryKey: key });
        }
      }
      void client.invalidateQueries({ queryKey: keys.messages(slug) });
    },
    onError: (error) => {
      if (apiErrorCode(error) === "auth_required") {
        void client.invalidateQueries({ queryKey: keys.session() });
      }
      if (plan.scope && apiErrorCode(error) === "goal_not_approved") {
        void client.invalidateQueries({
          queryKey: keys.goal(slug, plan.scope.goal),
        });
      }
    },
    // Also reconcile an ambiguous response, another person's decision or a stale version; never repeat the write.
    onSettled: () =>
      client.invalidateQueries({ queryKey: keys.planCandidates(slug) }),
  });
  const code = apiErrorCode(decision.error);
  const conflict =
    code === "plan_version_stale" || code === "plan_decision_conflict";
  const locked = disabled || busy || decision.isPending;
  const submit = (action: PlanDecision["action"]) => {
    const cached = client.getQueryData(queryKey)?.summary;
    const identity = client.getQueryData(sessionQuery().queryKey);
    if (
      locked ||
      (action === "approve_and_publish" && (publishDisabled || conflict)) ||
      client.isMutating({ mutationKey: queryKey }) ||
      !identity?.authenticated ||
      identity.human !== human ||
      cached !== plan ||
      cached.decision ||
      cached.latest_version !== version
    )
      return;
    decision.mutate({
      action,
      expected_human: human,
      ...(action === "request_changes" ? { reason: reason.trim() } : {}),
    });
  };
  return (
    <section className="flex flex-col gap-12 rounded-m bg-surface p-16">
      <Textarea
        label="Reason for requesting changes"
        rows={2}
        disabled={locked}
        value={reason}
        onChange={(event) => {
          setReason(event.target.value);
        }}
      />
      {decision.isError ? (
        <FailurePanel
          title="Decision not confirmed"
          text={refusal(decision.error)}
          code={code}
        />
      ) : null}
      {children}
      <div className="flex flex-col gap-4">
        <strong>
          {name} v{version} · {scopeText(plan)}
        </strong>
        <p className="text-14 text-text-2">
          Acting as <PersonName name={humanActor(human)} /> in {slug}. Approval
          publishes these tasks immediately. Requesting changes publishes
          nothing.
        </p>
      </div>
      <div className="flex flex-wrap gap-8">
        <Button
          className="max-sm:min-h-44 max-sm:w-full"
          disabled={locked || !reason.trim()}
          pending={
            decision.isPending &&
            decision.variables.action === "request_changes"
          }
          pendingLabel="Requesting changes…"
          onClick={() => {
            submit("request_changes");
          }}
        >
          Request changes
        </Button>
        <Button
          variant="primary"
          className="max-sm:min-h-44 max-sm:w-full"
          disabled={locked || conflict || publishDisabled}
          pending={
            decision.isPending &&
            decision.variables.action === "approve_and_publish"
          }
          pendingLabel="Publishing…"
          onClick={() => {
            submit("approve_and_publish");
          }}
        >
          Approve and publish v{version}
        </Button>
      </div>
    </section>
  );
}
