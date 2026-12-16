import {
  useIsMutating,
  useMutation,
  useQuery,
  useQueryClient,
  type UseQueryResult,
} from "@tanstack/react-query";
import { useState } from "react";
import { ApiError, apiErrorCode } from "@/api/errors";
import {
  reviewGoal,
  type DecideGoal,
  type GoalVersion,
  type SubmitGoal,
} from "@/api/goals";
import { keys } from "@/api/keys";
import { sessionQuery } from "@/api/queries";
import { HrefLink } from "@/app/HrefLink";
import { Button } from "@/components/button/Button";
import { Card } from "@/components/card/Card";
import { Textarea } from "@/components/form/controls";
import { Dialog } from "@/components/overlay/Dialog";
import { dialogActions } from "@/components/overlay/dialogStyles";
import { FailurePanel } from "@/components/states/FailurePanel";
import { failureText } from "@/format/failure";
import { cn } from "@/lib/cn";
import { focusRing } from "@/lib/focus";
import { PersonName } from "@/people/PersonName";
import { humanActor } from "@/people/names";
import { goalPath } from "@/routes/paths";
import { rememberGoal } from "./cache";
import { goalRequestKey, unconfirmed } from "./draft";
import { GoalLoadState } from "./presentation";

interface Props {
  slug: string;
  value: GoalVersion;
  latest?: number;
  failedRead?: UseQueryResult<GoalVersion>;
  refreshing: boolean;
}

type Action = "submit" | DecideGoal["action"];
interface Choice {
  action: Action;
  summary: GoalVersion["summary"];
}

const LABEL = {
  submit: "Submit for approval",
  approve: "Approve goal",
  return: "Return for changes",
};

const DESCRIPTION = {
  submit:
    "Submit this exact version for human review. Further edits will need a new version.",
  approve:
    "This version becomes active. Each milestone plan still needs separate approval. No tasks will be created.",
  return:
    "Explain what needs to change. A revision will need a new decision. Any active version stays in effect.",
};

/** A live update can replace the goal behind the dialog, never the subject of the decision. */
function Confirm({
  slug,
  choice,
  human,
  changed,
  failedRead,
  refreshing,
  close,
}: {
  slug: string;
  choice: Choice;
  human: string;
  changed: boolean;
  failedRead?: UseQueryResult<GoalVersion>;
  refreshing: boolean;
  close: () => void;
}) {
  const client = useQueryClient();
  const [reason, setReason] = useState("");
  const {
    action,
    summary: { goal, version, outcome },
  } = choice;
  const mutationKey = keys.goalVersion(slug, goal, version);
  const write = useMutation({
    mutationKey,
    networkMode: "always",
    retry: false,
    mutationFn: (body: SubmitGoal | DecideGoal) =>
      reviewGoal(slug, goal, version, body),
    onSuccess: (saved) => {
      rememberGoal(client, slug, saved);
    },
    onError: (error) => {
      const code = apiErrorCode(error);
      if (code === "auth_required") {
        void client.invalidateQueries({ queryKey: keys.session() });
      } else if (code === "goal_version_stale" || code === "goal_not_pending") {
        void client.invalidateQueries({ queryKey: keys.goal(slug, goal) });
        void client.invalidateQueries({
          queryKey: keys.goalVersions(slug, goal),
        });
        void client.invalidateQueries({ queryKey: keys.goals(slug) });
      }
    },
  });
  const code = apiErrorCode(write.error);
  const uncertain = write.isError && unconfirmed(write.error);
  const stale =
    !uncertain &&
    !write.isPending &&
    (changed || code === "goal_version_stale" || code === "goal_not_pending");
  const missing = action === "return" && !reason.trim();
  function confirm() {
    if (
      write.isPending ||
      client.isMutating({ mutationKey }) ||
      failedRead ||
      refreshing ||
      stale ||
      missing ||
      client.getQueryData(sessionQuery().queryKey)?.human !== human
    )
      return;
    if (write.isError && uncertain) {
      write.mutate(write.variables, { onSuccess: close });
      return;
    }
    const request = { request_key: goalRequestKey(), expected_human: human };
    const body =
      action === "submit"
        ? request
        : { ...request, action, reason: reason.trim() || null };
    write.mutate(body, { onSuccess: close });
  }
  return (
    <Dialog
      open
      onOpenChange={(open) => {
        if (!open && !write.isPending) close();
      }}
      title={`${LABEL[action]} · ${goal} v${String(version)}`}
      description={DESCRIPTION[action]}
      footer={
        <div className={dialogActions}>
          <Button disabled={write.isPending} onClick={close}>
            {stale ? "Dismiss" : "Cancel"}
          </Button>
          {!stale && (
            <Button
              variant="primary"
              pending={write.isPending}
              pendingLabel="Saving…"
              disabled={missing || refreshing || !!failedRead}
              onClick={confirm}
            >
              {uncertain
                ? "Retry with same request"
                : `${LABEL[action]} · v${String(version)}`}
            </Button>
          )}
        </div>
      }
    >
      <p className="font-semibold whitespace-pre-wrap wrap-anywhere">
        {outcome}
      </p>
      <p className="text-14 text-text-2">
        Acting as <PersonName name={humanActor(human)} />
      </p>
      {action !== "submit" && (
        <Textarea
          label={
            action === "return" ? "Reason for return" : "Reason (optional)"
          }
          required={action === "return"}
          value={reason}
          onChange={(event) => {
            setReason(event.target.value);
          }}
          disabled={write.isPending || uncertain || stale}
        />
      )}
      {!stale && failedRead && <GoalLoadState read={failedRead} />}
      {stale ? (
        <div role="alert" className="rounded-m bg-warn-soft p-12 text-14">
          This version is no longer waiting for this action.{" "}
          <HrefLink
            href={goalPath(slug, goal)}
            onClick={close}
            className={cn("text-accent underline", focusRing)}
          >
            Review the latest version
          </HrefLink>
        </div>
      ) : write.isError ? (
        <FailurePanel
          title={
            uncertain ? "Action not confirmed" : "Could not save this action"
          }
          code={code}
          text={
            uncertain
              ? "No confirmation arrived. Retry the identical request to recover the result."
              : write.error instanceof ApiError && write.error.message
                ? write.error.message
                : failureText(write.error)
          }
        />
      ) : null}
    </Dialog>
  );
}

function Actions({
  slug,
  value,
  latest,
  failedRead,
  refreshing,
  human,
}: Props & { human: string }) {
  const [choice, setChoice] = useState<Choice>();
  const { summary, draft } = value;
  const { version, review } = summary;
  const eligible = version === latest && !review.decision;
  const pending =
    useIsMutating({
      mutationKey: keys.goalVersion(slug, summary.goal, version),
    }) > 0;
  const disabled = refreshing || pending || !!failedRead;
  const submitted = review.submitted_at !== null;
  const complete =
    draft.milestones.length > 0 && draft.criteria.some((item) => item.required);
  return (
    <>
      {eligible && (
        <Card>
          <h2 className="font-title text-16 font-semibold">
            {submitted ? "Review" : "Submit"} {summary.goal} v{version}
          </h2>
          {submitted ? (
            <>
              <p className="text-14 text-text-2">
                Approval activates this goal only. It does not publish tasks or
                approve any plan.
              </p>
              <div className="flex flex-wrap gap-8">
                <Button
                  variant="primary"
                  disabled={disabled}
                  onClick={() => {
                    setChoice({ summary, action: "approve" });
                  }}
                >
                  Approve goal v{version}
                </Button>
                <Button
                  disabled={disabled}
                  onClick={() => {
                    setChoice({ summary, action: "return" });
                  }}
                >
                  Return v{version} for changes
                </Button>
              </div>
            </>
          ) : complete ? (
            <Button
              className="self-start"
              variant="primary"
              disabled={disabled}
              onClick={() => {
                setChoice({ summary, action: "submit" });
              }}
            >
              Submit v{version} for approval
            </Button>
          ) : (
            <p className="text-14 text-text-2">
              Before submitting, add at least one required criterion and one
              milestone.
            </p>
          )}
        </Card>
      )}
      {choice && (
        <Confirm
          slug={slug}
          human={human}
          choice={choice}
          failedRead={failedRead}
          refreshing={refreshing}
          changed={
            !eligible ||
            version !== choice.summary.version ||
            submitted !== (choice.action !== "submit")
          }
          close={() => {
            setChoice(undefined);
          }}
        />
      )}
    </>
  );
}

export function GoalActions(props: Props) {
  const human = useQuery(sessionQuery()).data?.human;
  return human ? <Actions {...props} key={human} human={human} /> : null;
}
