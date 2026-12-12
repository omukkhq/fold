import { zodResolver } from "@hookform/resolvers/zod";
import { RotateCcw } from "lucide-react";
import { useId, useRef, useState, type RefObject } from "react";
import { useForm } from "react-hook-form";
import { reopenTask, type TaskDetail } from "@/api/tasks";
import { Button } from "@/components/button/Button";
import { Textarea } from "@/components/form/controls";
import { Dialog } from "@/components/overlay/Dialog";
import { ActorText } from "@/people/ActorText";
import { SectionHead, submit } from "./parts";
import {
  asksReason,
  reopenBannerText,
  reopenEntries,
  reopenFieldError,
} from "./reopen";
import { reopenSchema, type ReopenForm } from "./schemas";
import { useTaskWrite } from "./useTaskWrite";

const DECISIONS_HINT =
  "The whole corrected description. Fix the Scope or Acceptance text, and add a line under Decisions: - <date, UTC>: <decision>. By: <who>. Source: <where>.";

function ReopenDialog({
  slug,
  task,
  open,
  onClose,
  opener,
}: {
  slug: string;
  task: TaskDetail;
  open: boolean;
  onClose: () => void;
  opener: RefObject<HTMLButtonElement | null>;
}) {
  const formId = useId();
  const write = useTaskWrite(slug, task.task, (values: ReopenForm) =>
    reopenTask(slug, task.task, values),
  );
  const form = useForm<ReopenForm>({
    resolver: zodResolver(reopenSchema),
    defaultValues: {
      defect: "",
      how_found: "",
      evidence: "",
      description: task.description,
    },
  });
  const close = () => {
    write.reset();
    form.reset();
    onClose();
  };
  const field = (name: keyof ReopenForm) =>
    form.formState.errors[name]?.message ?? reopenFieldError(write.error, name);
  const banner = reopenBannerText(write.error);
  return (
    <Dialog
      wide
      open={open}
      onOpenChange={(next) => {
        if (!next && !write.isPending) close();
      }}
      onCloseAutoFocus={(event) => {
        if (opener.current) {
          event.preventDefault();
          opener.current.focus();
        }
      }}
      title={`Reopen ${task.task}?`}
      description="The task leaves Done and its completion is reversed. Say what was wrong and correct the description; the new reason stays in the task's history."
      footer={
        <div className="flex justify-end gap-8">
          <Button variant="ghost" disabled={write.isPending} onClick={close}>
            Cancel
          </Button>
          <Button
            type="submit"
            form={formId}
            variant="primary"
            pending={write.isPending}
            pendingLabel="Reopening task…"
          >
            Reopen task
          </Button>
        </div>
      }
    >
      <form
        id={formId}
        noValidate
        className="flex flex-col gap-12"
        onSubmit={submit(
          form.handleSubmit((values) => {
            write.mutate(values, { onSuccess: close });
          }),
        )}
      >
        <Textarea
          label="Defect"
          hint="What was wrong with the integrated work."
          rows={3}
          disabled={write.isPending}
          error={field("defect")}
          {...form.register("defect")}
        />
        <Textarea
          label="How it was found"
          rows={3}
          disabled={write.isPending}
          error={field("how_found")}
          {...form.register("how_found")}
        />
        <Textarea
          label="Evidence"
          hint="A failing test, a log line or a command and its output."
          rows={3}
          disabled={write.isPending}
          error={field("evidence")}
          {...form.register("evidence")}
        />
        <Textarea
          label="Description"
          hint={DECISIONS_HINT}
          rows={14}
          disabled={write.isPending}
          error={field("description")}
          {...form.register("description")}
        />
        {banner === null ? null : (
          <p role="alert" className="text-14 font-medium text-bad">
            {banner}
          </p>
        )}
      </form>
    </Dialog>
  );
}

/** The reopen of a Done code task with its reason, and the list of every reopen of the task with the reason each one carried. */
export function ReopenSection({
  slug,
  task,
  now,
}: {
  slug: string;
  task: TaskDetail;
  now: number;
}) {
  const [open, setOpen] = useState(false);
  // Each opening mounts a new form, so it starts from the description the task has then, not the one of the first render.
  const [opening, setOpening] = useState(0);
  const opener = useRef<HTMLButtonElement>(null);
  const entries = reopenEntries(task.reopens, now);
  const asks = asksReason(task);
  return (
    <>
      {asks || entries.length > 0 ? (
        <section aria-label="Reopens" className="flex flex-col gap-10">
          <SectionHead title="Reopens">
            <span className="flex-1" />
            {asks ? (
              <Button
                ref={opener}
                icon={<RotateCcw aria-hidden="true" size={16} />}
                onClick={() => {
                  setOpening((count) => count + 1);
                  setOpen(true);
                }}
              >
                Reopen
              </Button>
            ) : null}
          </SectionHead>
          {entries.length === 0 ? null : (
            <ol className="flex flex-col gap-14">
              {entries.map((entry) => (
                <li key={entry.key} className="flex flex-col gap-6">
                  <p className="text-14 text-text-2">
                    <ActorText segments={entry.head} />
                  </p>
                  {entry.reasons.length === 0 ? null : (
                    <dl className="flex flex-col gap-6">
                      {entry.reasons.map(({ label, text }) => (
                        <div key={label} className="flex flex-col gap-2">
                          <dt className="font-title text-13 font-semibold text-text-2">
                            {label}
                          </dt>
                          <dd className="max-w-measure text-15 leading-normal whitespace-pre-wrap text-text">
                            {text}
                          </dd>
                        </div>
                      ))}
                    </dl>
                  )}
                </li>
              ))}
            </ol>
          )}
        </section>
      ) : null}
      <ReopenDialog
        key={opening}
        slug={slug}
        task={task}
        open={open}
        onClose={() => {
          setOpen(false);
        }}
        opener={opener}
      />
    </>
  );
}
