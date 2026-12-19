import { useMutation, useQueryClient } from "@tanstack/react-query";
import { useState } from "react";
import { keys } from "@/api/keys";
import { applyRoleSettings } from "@/api/workers";
import { Button } from "@/components/button/Button";
import { Dialog } from "@/components/overlay/Dialog";
import { settingsFailure } from "../settings/agentModel";
import { ErrorNote } from "./parts";
import type { TeamRow } from "./team";

/** The parent keys the dialog to one assignment session and destination. */
export function RoleHandoff({
  slug,
  name,
  assignment,
  handoff,
  canWrite,
}: {
  slug: string;
  name: string;
  assignment: string | null;
  handoff: NonNullable<TeamRow["handoff"]>;
  canWrite: boolean;
}) {
  const [open, setOpen] = useState(false);
  const client = useQueryClient();
  const move = useMutation({
    mutationFn: () => applyRoleSettings(slug, name, handoff.body),
    onSuccess: () => {
      setOpen(false);
    },
    onSettled: () =>
      Promise.all([
        client.invalidateQueries({ queryKey: keys.workers(slug) }),
        client.invalidateQueries({ queryKey: keys.needsYou(slug) }),
        client.invalidateQueries({ queryKey: keys.workerQuestions(slug) }),
        client.invalidateQueries({ queryKey: keys.agents(slug) }),
      ]),
  });
  return (
    <div className="mx-16 mb-10 flex flex-wrap items-center gap-8 text-14 wrap-anywhere text-text-2">
      <span>Now: {handoff.source}</span>
      <span>Saved role: {handoff.destination}</span>
      {handoff.blocked ? <span>{handoff.blocked}</span> : null}
      {canWrite && (!handoff.blocked || open) ? (
        <Dialog
          open={open}
          onOpenChange={(next) => {
            if (move.isPending) return;
            move.reset();
            setOpen(next);
          }}
          trigger={
            <Button
              size="sm"
              className="h-auto max-w-full whitespace-normal"
              disabled={move.isPending || move.isSuccess}
            >
              Continue with current role settings
            </Button>
          }
          title={`Move @${name} to the saved role settings?`}
          description={
            handoff.atRest
              ? "The assignment has no process. Fold keeps it stopped and uses these settings when a person resumes it, in a fresh session when the runtime or login changes. Fold keeps its work and messages."
              : "This starts a fresh session for the same assignment. Fold keeps its work and messages. Private provider conversations are not transferred."
          }
          footer={
            <div className="flex flex-wrap justify-end gap-8">
              <Button
                disabled={move.isPending}
                onClick={() => {
                  setOpen(false);
                }}
              >
                Cancel
              </Button>
              <Button
                variant="primary"
                disabled={!!handoff.blocked}
                pending={move.isPending}
                pendingLabel="Moving assignment…"
                onClick={() => {
                  move.mutate();
                }}
              >
                Confirm handoff
              </Button>
            </div>
          }
        >
          <p className="max-w-measure text-15 wrap-anywhere text-text">
            {handoff.atRest ? "Pin" : "Send"} the assignment
            {assignment ? ` (${assignment})` : ""} and its current fold context
            {handoff.atRest ? " for its next start on " : " to "}
            {handoff.destination}.
          </p>
          <dl className="grid grid-cols-[auto_1fr] gap-x-8 gap-y-2 text-14 wrap-anywhere">
            <dt className="text-text-2">From</dt>
            <dd className="text-text">{handoff.source}</dd>
            <dt className="text-text-2">To</dt>
            <dd className="text-text">{handoff.destination}</dd>
          </dl>
          {handoff.blocked ? (
            <p role="status" className="text-14 text-warn">
              {handoff.blocked}
            </p>
          ) : null}
          {move.isError ? (
            <ErrorNote failure={settingsFailure(move.error)} />
          ) : null}
        </Dialog>
      ) : null}
      {move.isSuccess ? (
        <span role="status">
          {handoff.atRest
            ? "Settings pinned. They apply when the assignment resumes."
            : "Handoff accepted. Check the next launch."}
        </span>
      ) : null}
    </div>
  );
}
