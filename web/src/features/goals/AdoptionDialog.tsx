import { useMutation, useQuery, useQueryClient } from "@tanstack/react-query";
import { useState } from "react";
import { apiErrorCode } from "@/api/errors";
import {
  adoptTasks,
  adoptionPreviewQuery,
  type AdoptionPreview,
  type AdoptTasks,
} from "@/api/goals";
import { keys } from "@/api/keys";
import { sessionQuery } from "@/api/queries";
import { Chip } from "@/components/badge/Chip";
import { Button } from "@/components/button/Button";
import { Checkbox, Textarea } from "@/components/form/controls";
import { Id } from "@/components/id/Id";
import { Dialog } from "@/components/overlay/Dialog";
import { dialogActions } from "@/components/overlay/dialogStyles";
import { FailurePanel } from "@/components/states/FailurePanel";
import { failureText } from "@/format/failure";
import { PersonName } from "@/people/PersonName";
import { humanActor } from "@/people/names";
import {
  adoptable,
  adoptionBody,
  adoptionFailure,
  groupState,
  needsNewPreview,
  offered,
  readyToAdopt,
  reasonProblem,
  taskNotes,
  toggled,
  toggledGroup,
} from "./adoption";
import { goalRequestKey, unconfirmed } from "./draft";

/** A person chooses existing tasks for a milestone of the active version and adopts exactly what the preview of that choice shows. */
export function AdoptionDialog({
  slug,
  goal,
  milestone,
  human,
  close,
}: {
  slug: string;
  goal: string;
  milestone: string;
  human: string;
  close: () => void;
}) {
  const [chosenTasks, setSelection] = useState<string[]>([]);
  const [reason, setReason] = useState("");
  const client = useQueryClient();
  const all = useQuery(adoptionPreviewQuery(slug, goal, milestone));
  const selection = offered(chosenTasks, all.data);
  const chosen = useQuery({
    ...adoptionPreviewQuery(slug, goal, milestone, selection),
    enabled: selection.length > 0,
  });
  const prefix = keys.adoptionPreview(slug, goal, milestone, "").slice(0, 4);
  const write = useMutation({
    mutationKey: prefix,
    networkMode: "always",
    retry: false,
    mutationFn: (body: AdoptTasks) => adoptTasks(slug, milestone, body),
    onSuccess: () => {
      void client.invalidateQueries({ queryKey: keys.planCandidates(slug) });
      void client.invalidateQueries({
        queryKey: keys.goalProgress(slug, goal),
      });
    },
    onError: (error) => {
      if (apiErrorCode(error) === "auth_required")
        void client.invalidateQueries({ queryKey: keys.session() });
      if (needsNewPreview(error))
        void client.invalidateQueries({ queryKey: prefix });
    },
  });
  const uncertain = write.isError && unconfirmed(write.error);
  const preview: AdoptionPreview | undefined = chosen.data;
  const problem = reasonProblem(reason);
  const ready =
    readyToAdopt(preview, selection) && !chosen.isFetching && problem === null;
  const locked = write.isPending || uncertain;

  function confirm() {
    const session = client.getQueryData(sessionQuery().queryKey);
    if (
      write.isPending ||
      !session?.authenticated ||
      session.human !== human ||
      client.isMutating({ mutationKey: prefix })
    )
      return;
    if (uncertain) {
      write.mutate(write.variables, { onSuccess: close });
      return;
    }
    if (!preview || !ready) return;
    write.mutate(adoptionBody(preview, reason, human, goalRequestKey()), {
      onSuccess: close,
    });
  }

  const choose = (next: string[]) => {
    write.reset();
    setSelection(next);
  };

  return (
    <Dialog
      open
      wide
      onOpenChange={(open) => {
        if (!open && !write.isPending) close();
      }}
      title={`Adopt tasks · ${goal} · ${milestone}`}
      description="Make existing tasks this milestone's own. Their status, claims, proposals and history stay as they are, and their earlier turns keep no owner: the goal's cost counts them as unattributed."
      footer={
        <div className={dialogActions}>
          <Button disabled={write.isPending} onClick={close}>
            Cancel
          </Button>
          <Button
            variant="primary"
            disabled={!uncertain && !ready}
            pending={write.isPending}
            pendingLabel="Adopting tasks…"
            onClick={confirm}
          >
            {uncertain
              ? "Retry with same request"
              : `Adopt ${String(selection.length)} ${selection.length === 1 ? "task" : "tasks"}`}
          </Button>
        </div>
      }
    >
      <p className="text-14 text-text-2">
        Acting as <PersonName name={humanActor(human)} />
      </p>
      {all.isPending && (
        <p role="status" className="text-14 text-text-2">
          Reading the tasks that can join…
        </p>
      )}
      {all.error && (
        <FailurePanel
          title="Could not read the preview"
          code={apiErrorCode(all.error)}
          text={failureText(all.error)}
        />
      )}
      {all.data && !all.data.groups.length && (
        <p className="text-14 text-text-2">
          Every task belongs to a milestone already or is archived.
        </p>
      )}
      {all.data && all.data.groups.length > 0 && (
        <ul className="flex flex-col gap-12">
          {all.data.groups.map((group) => {
            const state = groupState(group, selection);
            const tasks = all.data.tasks.filter((task) =>
              group.tasks.includes(task.id),
            );
            return (
              <li
                key={group.tasks[0]}
                className="flex flex-col gap-6 rounded-m bg-surface p-12"
              >
                <div className="flex flex-wrap items-center gap-8">
                  <Checkbox
                    label={
                      group.anchor
                        ? `All under ${group.anchor}`
                        : `All ${String(group.tasks.length)}`
                    }
                    checked={state === "all"}
                    disabled={locked}
                    onCheckedChange={() => {
                      choose(toggledGroup(selection, group));
                    }}
                  />
                  {group.mixed_areas && <Chip tone="warn">Mixed areas</Chip>}
                  {group.open_proposals.length > 0 && (
                    <Chip>Open proposals</Chip>
                  )}
                </div>
                <ul className="flex flex-col gap-4 pl-24">
                  {tasks.map((task) => (
                    <li key={task.id} className="flex flex-col gap-2">
                      <Checkbox
                        label={`${task.id} ${task.title}`}
                        checked={selection.includes(task.id)}
                        disabled={locked || !adoptable(task)}
                        onCheckedChange={() => {
                          choose(toggled(selection, task.id));
                        }}
                      />
                      <span className="pl-24 text-14 text-text-2">
                        {[
                          task.status,
                          task.area ?? "No area",
                          ...taskNotes(task),
                        ].join(" · ")}
                      </span>
                    </li>
                  ))}
                </ul>
              </li>
            );
          })}
        </ul>
      )}
      {selection.length > 0 && (
        <section className="flex flex-col gap-6" aria-live="polite">
          <h3 className="font-semibold">
            Joins <Id>{milestone}</Id>
            {preview ? ` at plan revision ${String(preview.revision + 1)}` : ""}
          </h3>
          {chosen.isFetching && (
            <p role="status" className="text-14 text-text-2">
              Reading the chosen tasks…
            </p>
          )}
          {preview?.tasks.map((task) => (
            <p key={task.id} className="text-14">
              <Id>{task.id}</Id> {task.title} ·{" "}
              {[task.status, ...taskNotes(task)].join(" · ")}
            </p>
          ))}
        </section>
      )}
      <Textarea
        label="Reason"
        hint="Why these tasks serve the milestone, in 1–2,000 characters."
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
          title={uncertain ? "Adoption not confirmed" : "Could not adopt"}
          code={apiErrorCode(write.error)}
          text={adoptionFailure(write.error)}
        />
      )}
    </Dialog>
  );
}
