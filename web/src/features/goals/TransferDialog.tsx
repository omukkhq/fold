import { useMutation, useQuery, useQueryClient } from "@tanstack/react-query";
import { useState } from "react";
import { apiErrorCode } from "@/api/errors";
import {
  taskOwnershipQuery,
  transferTask,
  type TransferTask,
} from "@/api/goals";
import { keys } from "@/api/keys";
import { sessionQuery } from "@/api/queries";
import { Button } from "@/components/button/Button";
import { TextField, Textarea } from "@/components/form/controls";
import { Dialog } from "@/components/overlay/Dialog";
import { dialogActions } from "@/components/overlay/dialogStyles";
import { FailurePanel } from "@/components/states/FailurePanel";
import { failureText } from "@/format/failure";
import { PersonName } from "@/people/PersonName";
import { humanActor } from "@/people/names";
import { goalRequestKey, unconfirmed } from "./draft";
import {
  movable,
  ownerText,
  readyToTransfer,
  taskId,
  transferBody,
  transferFailure,
  transferReasonProblem,
} from "./transfer";

/** A person moves an open task that another milestone owns to this milestone of the active version, after reading its current owner. */
export function TransferDialog({
  slug,
  milestone,
  human,
  close,
}: {
  slug: string;
  milestone: string;
  human: string;
  close: () => void;
}) {
  const [text, setText] = useState("");
  const [reason, setReason] = useState("");
  const client = useQueryClient();
  const task = taskId(text);
  const owner = useQuery({
    ...taskOwnershipQuery(slug, task ?? ""),
    enabled: task !== null,
  });
  const mutationKey = [slug, "task-transfer", milestone];
  const write = useMutation({
    mutationKey,
    networkMode: "always",
    retry: false,
    mutationFn: (body: TransferTask) => transferTask(slug, milestone, body),
    onSuccess: (_, body) => {
      void client.invalidateQueries({ queryKey: [slug, "goal-progress"] });
      void client.invalidateQueries({
        queryKey: keys.taskOwnership(slug, body.task),
      });
    },
    onError: (error) => {
      if (apiErrorCode(error) === "auth_required")
        void client.invalidateQueries({ queryKey: keys.session() });
    },
  });
  const uncertain = write.isError && unconfirmed(write.error);
  const problem = transferReasonProblem(reason);
  const ownership = task !== null ? owner.data : undefined;
  const ready =
    readyToTransfer(task, ownership, milestone, reason) && !owner.isFetching;
  const locked = write.isPending || uncertain;

  function confirm() {
    const session = client.getQueryData(sessionQuery().queryKey);
    if (
      write.isPending ||
      !session?.authenticated ||
      session.human !== human ||
      client.isMutating({ mutationKey })
    )
      return;
    if (uncertain) {
      write.mutate(write.variables, { onSuccess: close });
      return;
    }
    if (!task || !ready) return;
    write.mutate(transferBody(task, reason, human, goalRequestKey()), {
      onSuccess: close,
    });
  }

  return (
    <Dialog
      open
      onOpenChange={(open) => {
        if (!open && !write.isPending) close();
      }}
      title={`Move a task to ${milestone}`}
      description="Move an open task from the milestone that owns it to this one. Its status, claims, workspaces and proposals stay as they are, and its earlier turns keep the owner they were recorded with."
      footer={
        <div className={dialogActions}>
          <Button disabled={write.isPending} onClick={close}>
            Cancel
          </Button>
          <Button
            variant="primary"
            disabled={!uncertain && !ready}
            pending={write.isPending}
            pendingLabel="Moving task…"
            onClick={confirm}
          >
            {uncertain
              ? "Retry with same request"
              : `Move ${task ?? "task"} here`}
          </Button>
        </div>
      }
    >
      <p className="text-14 text-text-2">
        Acting as <PersonName name={humanActor(human)} />
      </p>
      <TextField
        label="Task"
        hint="The id of an open task that another milestone owns, such as T-4."
        error={
          text.trim() && !task ? "Write a task id, such as T-4." : undefined
        }
        required
        disabled={locked}
        value={text}
        onChange={(event) => {
          write.reset();
          setText(event.target.value);
        }}
      />
      <div aria-live="polite">
        {task && owner.isFetching && (
          <p role="status" className="text-14 text-text-2">
            Reading the owner of {task}…
          </p>
        )}
        {task && owner.error && (
          <FailurePanel
            title={`Could not read the owner of ${task}`}
            code={apiErrorCode(owner.error)}
            text={failureText(owner.error)}
          />
        )}
        {task && ownership && !owner.isFetching && (
          <p className="text-14">
            {ownerText(task, movable(ownership, milestone), milestone)}
          </p>
        )}
      </div>
      <Textarea
        label="Reason"
        hint="Why the task belongs to this milestone, in 1–1,000 characters."
        error={reason.trim() && problem ? problem : undefined}
        required
        disabled={locked}
        value={reason}
        onChange={(event) => {
          setReason(event.target.value);
        }}
      />
      {write.isError && (
        <FailurePanel
          title={uncertain ? "Move not confirmed" : "Could not move the task"}
          code={apiErrorCode(write.error)}
          text={transferFailure(write.error)}
        />
      )}
    </Dialog>
  );
}
