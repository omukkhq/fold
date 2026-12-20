import {
  useMutation,
  useQuery,
  useQueryClient,
  type UseQueryResult,
} from "@tanstack/react-query";
import { useState } from "react";
import { ApiError, apiErrorCode } from "@/api/errors";
import {
  cancelGoal,
  goalCancelPreviewQuery,
  pauseGoal,
  resumeGoal,
  type GoalProgress,
} from "@/api/goals";
import { keys } from "@/api/keys";
import { sessionQuery } from "@/api/queries";
import { Button } from "@/components/button/Button";
import { Card } from "@/components/card/Card";
import { Textarea } from "@/components/form/controls";
import { Dialog } from "@/components/overlay/Dialog";
import { dialogActions } from "@/components/overlay/dialogStyles";
import { FailurePanel } from "@/components/states/FailurePanel";
import { failureText } from "@/format/failure";
import { formatDateTime } from "@/format/time";
import { cn } from "@/lib/cn";
import { PersonName } from "@/people/PersonName";
import { humanActor } from "@/people/names";
import { goalRequestKey, unconfirmed } from "./draft";
import {
  CONTROL_DESCRIPTION,
  CONTROL_LABEL,
  CONTROL_STALE_CODES,
  MAX_CONTROL_REASON,
  cancelBody,
  controlActions,
  controlBody,
  controlDone,
  impactLines,
  lifecycleLine,
  reasonProblem,
  type ControlAction,
} from "./goalControl";
import { GoalLoadState } from "./presentation";

const NOTE = "text-14 text-text-2";

function Impact({ slug, goal }: { slug: string; goal: string }) {
  const read = useQuery(goalCancelPreviewQuery(slug, goal));
  if (!read.data) return <GoalLoadState read={read} />;
  return (
    <dl className="grid grid-cols-[auto_minmax(0,1fr)] gap-x-12 gap-y-4 rounded-m bg-sunken p-12 text-14">
      {impactLines(read.data).map((line) => (
        <div key={line.name} className="contents">
          <dt className="text-text-2">{line.name}</dt>
          <dd className="tabular-nums wrap-anywhere">{line.value}</dd>
        </div>
      ))}
    </dl>
  );
}

/** The person confirms one control of the goal on screen; a cancellation confirms the impact it shows by its digest. */
function Confirm({
  slug,
  goal,
  action,
  human,
  close,
}: {
  slug: string;
  goal: string;
  action: ControlAction;
  human: string;
  close: () => void;
}) {
  const client = useQueryClient();
  const [reason, setReason] = useState("");
  const preview = useQuery({
    ...goalCancelPreviewQuery(slug, goal),
    enabled: action === "cancel",
  });
  const write = useMutation({
    mutationKey: [...keys.goal(slug, goal), "control"],
    networkMode: "always",
    retry: false,
    mutationFn: (request: { request_key: string; expected_human: string }) => {
      if (action === "cancel") {
        const digest = preview.data?.digest;
        if (!digest)
          throw new Error("The impact of the cancellation is not loaded.");
        return cancelGoal(slug, goal, cancelBody(reason, request, digest));
      }
      const body = controlBody(reason, request);
      return action === "pause"
        ? pauseGoal(slug, goal, body)
        : resumeGoal(slug, goal, body);
    },
    onSettled: () => {
      void client.invalidateQueries({
        queryKey: keys.goalProgress(slug, goal),
      });
      void client.invalidateQueries({ queryKey: keys.goal(slug, goal) });
      void client.invalidateQueries({ queryKey: keys.goals(slug) });
    },
    onError: (error) => {
      if (apiErrorCode(error) === "auth_required") {
        void client.invalidateQueries({ queryKey: keys.session() });
      }
    },
  });
  const code = apiErrorCode(write.error);
  const uncertain = write.isError && unconfirmed(write.error);
  const stale = !uncertain && code !== null && CONTROL_STALE_CODES.has(code);
  const problem = reasonProblem(reason);
  const waiting = action === "cancel" && !preview.data?.digest;
  function confirm() {
    if (write.isPending || problem || waiting || stale) return;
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
      title={`${CONTROL_LABEL[action]} · ${goal}`}
      description={CONTROL_DESCRIPTION[action]}
      footer={
        <div className={dialogActions}>
          <Button disabled={write.isPending} onClick={close}>
            {stale ? "Dismiss" : "Keep as is"}
          </Button>
          {!stale && (
            <Button
              variant="primary"
              pending={write.isPending}
              pendingLabel="Saving…"
              disabled={!!problem || waiting}
              onClick={confirm}
            >
              {uncertain ? "Retry with same request" : CONTROL_LABEL[action]}
            </Button>
          )}
        </div>
      }
    >
      <p className="text-14 text-text-2">
        Acting as <PersonName name={humanActor(human)} />
      </p>
      {action === "cancel" && <Impact slug={slug} goal={goal} />}
      <Textarea
        label="Reason"
        required
        maxLength={MAX_CONTROL_REASON}
        value={reason}
        onChange={(event) => {
          setReason(event.target.value);
        }}
        disabled={write.isPending || uncertain || stale}
      />
      {stale ? (
        <div role="alert" className="rounded-m bg-warn-soft p-12 text-14">
          {code === "goal_version_stale"
            ? "The impact changed since you read it. Close this and read it again."
            : "The goal changed since you read it. Close this and read it again."}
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

/** The goal's place in its life and a person's pause, resume and cancel, for the active version. */
export function GoalControls({
  slug,
  read,
  plain = false,
}: {
  slug: string;
  read: UseQueryResult<GoalProgress>;
  /** Without its own card, for a goal's card in the list. */
  plain?: boolean;
}) {
  const human = useQuery(sessionQuery()).data?.human;
  const [action, setAction] = useState<ControlAction>();
  const data = read.data;
  if (!data) return null;
  const { lifecycle } = data;
  const line = lifecycleLine(lifecycle);
  const done = controlDone(lifecycle);
  const actions = human ? controlActions(data) : [];
  const Frame = plain ? "div" : Card;
  const Heading = plain ? "h3" : "h2";
  return (
    <Frame className={cn(plain && "flex flex-col gap-8")}>
      <Heading className="font-title text-16 font-semibold">
        <span className={cn(line.attention && "rounded-s bg-warn-soft px-4")}>
          {line.state}
        </span>
        {lifecycle.since !== null && (
          <span className={cn(NOTE, "font-normal")}>
            {" "}
            since {formatDateTime(lifecycle.since)}
          </span>
        )}
      </Heading>
      <p className={NOTE}>{line.next}</p>
      {done && lifecycle.control.by && lifecycle.control.at !== null && (
        <p className={NOTE}>
          {done} by <PersonName name={lifecycle.control.by} /> ·{" "}
          {formatDateTime(lifecycle.control.at)}
        </p>
      )}
      {lifecycle.control.reason && (
        <p className="whitespace-pre-wrap wrap-anywhere">
          {lifecycle.control.reason}
        </p>
      )}
      {actions.length > 0 && (
        <div className="flex flex-wrap gap-8">
          {actions.map((choice) => (
            <Button
              key={choice}
              disabled={read.isFetching}
              onClick={() => {
                setAction(choice);
              }}
            >
              {CONTROL_LABEL[choice]}
            </Button>
          ))}
        </div>
      )}
      {action && human && (
        <Confirm
          key={action}
          slug={slug}
          goal={data.goal}
          action={action}
          human={human}
          close={() => {
            setAction(undefined);
          }}
        />
      )}
    </Frame>
  );
}
