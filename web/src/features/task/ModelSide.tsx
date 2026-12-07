import { zodResolver } from "@hookform/resolvers/zod";
import { Pencil, Plus } from "lucide-react";
import { useState } from "react";
import { useForm } from "react-hook-form";
import { setModel, type TaskDetail } from "@/api/tasks";
import { Chip } from "@/components/badge/Chip";
import { Button } from "@/components/button/Button";
import { TextField } from "@/components/form/controls";
import { Popover } from "@/components/overlay/Popover";
import {
  describeModelError,
  MODEL_HINT,
  modelChange,
  modelSchema,
  type ModelForm,
} from "./model";
import { SideGroup, SmallAction, submit, WriteError } from "./parts";
import { useTaskWrite } from "./useTaskWrite";

function ModelPanel({
  slug,
  task,
  onDone,
}: {
  slug: string;
  task: TaskDetail;
  onDone: () => void;
}) {
  const current = task.model ?? null;
  const write = useTaskWrite(
    slug,
    task.task,
    (change: NonNullable<ReturnType<typeof modelChange>>) =>
      setModel(slug, task.task, change),
  );
  const form = useForm<ModelForm>({
    resolver: zodResolver(modelSchema),
    defaultValues: { model: current ?? "" },
  });
  const send = (raw: string) => {
    const change = modelChange(raw, current);
    if (change === null) {
      onDone();
      return;
    }
    write.mutate(change, { onSuccess: onDone });
  };
  return (
    <form
      aria-label="Set the model"
      className="flex w-search flex-col gap-8"
      onSubmit={submit(
        form.handleSubmit((values) => {
          send(values.model);
        }),
      )}
    >
      <TextField
        label="Model"
        hint={MODEL_HINT}
        placeholder="opus"
        autoFocus
        autoCapitalize="none"
        spellCheck={false}
        disabled={write.isPending}
        error={form.formState.errors.model?.message}
        {...form.register("model")}
      />
      <WriteError error={write.error} describe={describeModelError} />
      <div className="flex gap-8">
        <Button
          type="submit"
          variant="primary"
          pending={write.isPending}
          pendingLabel="Saving model…"
        >
          Save model
        </Button>
        {current === null ? null : (
          <Button
            disabled={write.isPending}
            onClick={() => {
              send("");
            }}
          >
            Clear model
          </Button>
        )}
      </div>
    </form>
  );
}

/** The model of the task's task worker. A task without a model shows only the control that sets one. */
export function ModelSide({ slug, task }: { slug: string; task: TaskDetail }) {
  const [open, setOpen] = useState(false);
  const model = task.model ?? null;
  const control = (
    <Popover
      align="end"
      open={open}
      onOpenChange={setOpen}
      trigger={
        <SmallAction icon={model === null ? Plus : Pencil}>
          {model === null ? "Set model" : "Change"}
        </SmallAction>
      }
    >
      {open ? (
        <ModelPanel
          slug={slug}
          task={task}
          onDone={() => {
            setOpen(false);
          }}
        />
      ) : null}
    </Popover>
  );
  if (model === null) {
    return <div className="flex">{control}</div>;
  }
  return (
    <SideGroup title="Model" action={control}>
      <span>
        <Chip>{model}</Chip>
      </span>
    </SideGroup>
  );
}
