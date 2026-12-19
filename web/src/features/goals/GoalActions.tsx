import {
  useIsMutating,
  useMutation,
  useQuery,
  useQueryClient,
  type UseQueryResult,
} from "@tanstack/react-query";
import { useState } from "react";
import { ApiError, apiErrorCode } from "@/api/errors";
import { changeDelegation, reviewGoal, type GoalVersion } from "@/api/goals";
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
import { formatDateTime } from "@/format/time";
import { cn } from "@/lib/cn";
import { focusRing } from "@/lib/focus";
import { PersonName } from "@/people/PersonName";
import { humanActor } from "@/people/names";
import { goalPath } from "@/routes/paths";
import { rememberGoal } from "./cache";
import {
  STANDING,
  canGrant,
  canWithdraw,
  decisionBody,
  decisionChoices,
  grantBody,
  termLines,
  type GoalChoice,
} from "./delegation";
import { goalRequestKey, unconfirmed } from "./draft";
import { GoalLoadState } from "./presentation";

interface Props {
  slug: string;
  value: GoalVersion;
  latest?: number;
  failedRead?: UseQueryResult<GoalVersion>;
  refreshing: boolean;
  /** The review of the version on the overview, or its delegation on the delegation tab. */
  part: "review" | "delegation";
}

type Action = "submit" | GoalChoice | "grant" | "withdraw";
interface Choice {
  action: Action;
  value: GoalVersion;
}

const LABEL: Record<Action, string> = {
  submit: "Submit for approval",
  approve: "Approve goal",
  approve_with_delegation: "Approve goal and delegation",
  approve_without_delegation: "Approve goal, plan by plan",
  return: "Return for changes",
  grant: "Grant delegation",
  withdraw: "Withdraw delegation",
};

const DESCRIPTION: Record<Action, string> = {
  submit:
    "Submit this exact version for human review. Further edits will need a new version.",
  approve:
    "This version becomes active. Each milestone plan still needs separate approval. No tasks will be created.",
  approve_with_delegation:
    "This version becomes active and you grant the terms below. Main then publishes the plans and changes they cover without asking you. Anything outside them still needs a decision. No tasks will be created now.",
  approve_without_delegation:
    "This version becomes active without its delegation. Each milestone plan still needs separate approval. No tasks will be created.",
  return:
    "Explain what needs to change. A revision will need a new decision. Any active version stays in effect.",
  grant:
    "You grant the terms below for this active version. Main then publishes the plans and changes they cover without asking you. Anything outside them still needs a decision. No tasks will be created now.",
  withdraw:
    "Main stops publishing under these terms, and each further plan needs a decision. Existing tasks, claims and plans stay as they are. A withdrawn delegation does not come back.",
};

const STALE_CODES = new Set([
  "goal_version_stale",
  "goal_not_pending",
  "goal_not_approved",
  "delegation_inactive",
]);

function Terms({ value }: { value: GoalVersion }) {
  const terms = value.draft.delegation;
  if (!terms || !value.delegation) return null;
  return (
    <dl className="grid grid-cols-[auto_minmax(0,1fr)] gap-x-12 gap-y-4 rounded-m bg-sunken p-12 text-14">
      {termLines(terms, formatDateTime).map((line) => (
        <div key={line.name} className="contents">
          <dt className="text-text-2">{line.name}</dt>
          <dd className="wrap-anywhere">{line.value}</dd>
        </div>
      ))}
      <div className="contents">
        <dt className="text-text-2">Digest</dt>
        <dd className="tabular-nums wrap-anywhere">
          {value.delegation.digest}
        </dd>
      </div>
    </dl>
  );
}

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
  const { action, value } = choice;
  const { goal, version, outcome } = value.summary;
  const mutationKey = keys.goalVersion(slug, goal, version);
  const write = useMutation({
    mutationKey,
    networkMode: "always",
    retry: false,
    mutationFn: (request: { request_key: string; expected_human: string }) =>
      action === "grant"
        ? changeDelegation(
            slug,
            goal,
            version,
            grantBody(value, request.expected_human),
          )
        : action === "withdraw"
          ? changeDelegation(slug, goal, version, {
              action: "revoke",
              reason: reason.trim(),
              expected_human: request.expected_human,
            })
          : reviewGoal(
              slug,
              goal,
              version,
              action === "submit"
                ? request
                : decisionBody(action, value, request, reason),
            ),
    onSuccess: (saved) => {
      rememberGoal(client, slug, saved);
    },
    onError: (error) => {
      const code = apiErrorCode(error);
      if (code === "auth_required") {
        void client.invalidateQueries({ queryKey: keys.session() });
      } else if (code !== null && STALE_CODES.has(code)) {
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
    (changed || (code !== null && STALE_CODES.has(code)));
  const missing =
    (action === "return" || action === "withdraw") && !reason.trim();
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
    write.mutate(
      { request_key: goalRequestKey(), expected_human: human },
      { onSuccess: close },
    );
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
      {(action === "approve_with_delegation" ||
        action === "grant" ||
        action === "withdraw") && <Terms value={value} />}
      {action !== "submit" && action !== "grant" && (
        <Textarea
          label={
            action === "return"
              ? "Reason for return"
              : action === "withdraw"
                ? "Reason for withdrawal"
                : "Reason (optional)"
          }
          required={action === "return" || action === "withdraw"}
          maxLength={action === "withdraw" ? 1000 : undefined}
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
          {action === "withdraw"
            ? "This delegation no longer holds."
            : action === "grant"
              ? "These terms can no longer be granted."
              : "This version is no longer waiting for this action."}{" "}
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
  part,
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
  const grant = canGrant(value);
  const withdraw = canWithdraw(value);
  const choose = (action: Action) => {
    setChoice({ value, action });
  };
  return (
    <>
      {part === "review" && eligible && (
        <Card>
          <h2 className="font-title text-16 font-semibold">
            {submitted ? "Review" : "Submit"} {summary.goal} v{version}
          </h2>
          {submitted ? (
            <>
              <p className="text-14 text-text-2">
                {!value.delegation
                  ? "Approval activates this goal only. It does not publish tasks or approve any plan."
                  : value.delegation.standing === "proposed"
                    ? "This version proposes a delegation. Approve it with its delegation to grant the terms, or plan by plan to decide each plan yourself."
                    : `Its delegation is ${STANDING[value.delegation.standing].toLowerCase()} and can no longer be granted. Approval activates it plan by plan.`}
              </p>
              <div className="flex flex-wrap gap-8">
                {decisionChoices(value).map((action, i) => (
                  <Button
                    key={action}
                    variant={i === 0 ? "primary" : undefined}
                    disabled={disabled}
                    onClick={() => {
                      choose(action);
                    }}
                  >
                    {action === "return"
                      ? `Return v${String(version)} for changes`
                      : action === "approve"
                        ? `Approve goal v${String(version)}`
                        : LABEL[action]}
                  </Button>
                ))}
              </div>
            </>
          ) : complete ? (
            <Button
              className="self-start"
              variant="primary"
              disabled={disabled}
              onClick={() => {
                choose("submit");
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
      {part === "delegation" && value.delegation && (
        <Card>
          <h2 className="font-title text-16 font-semibold">
            Delegation of {summary.goal} v{version}
          </h2>
          <p className="text-14 text-text-2">
            {STANDING[value.delegation.standing]}
            {withdraw &&
              ". Main publishes the plans and changes these terms cover without asking you."}
            {grant &&
              ". You approved this version plan by plan. Grant the terms to let main publish the plans and changes they cover without asking you."}
          </p>
          <Terms value={value} />
          {grant && (
            <Button
              className="self-start"
              variant="primary"
              disabled={disabled}
              onClick={() => {
                choose("grant");
              }}
            >
              {LABEL.grant}
            </Button>
          )}
          {withdraw && (
            <Button
              className="self-start"
              disabled={disabled}
              onClick={() => {
                choose("withdraw");
              }}
            >
              {LABEL.withdraw}
            </Button>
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
            choice.action === "withdraw"
              ? !withdraw
              : choice.action === "grant"
                ? !grant ||
                  value.delegation?.digest !== choice.value.delegation?.digest
                : !eligible ||
                  version !== choice.value.summary.version ||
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
