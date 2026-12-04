import { Check, RotateCcw, UserRound } from "lucide-react";
import { useRef, useState } from "react";
import { completeTask, type TaskDetail } from "@/api/tasks";
import { Button } from "@/components/button/Button";
import { humanWork } from "./humanTask";
import { WriteError } from "./parts";
import { canReopen, REOPEN } from "./statusActions";
import { StatusActionDialog } from "./StatusActionDialog";
import { useTaskWrite } from "./useTaskWrite";

/** The Done and Reopen controls of a human task: a person does the work outside fold, and a human marks it Done here or reopens it. */
export function HumanWork({ slug, task }: { slug: string; task: TaskDetail }) {
  const done = useTaskWrite(slug, task.task, () =>
    completeTask(slug, task.task),
  );
  const [reopening, setReopening] = useState(false);
  const reopenButton = useRef<HTMLButtonElement>(null);
  const work = humanWork(task);
  if (work === null) {
    return null;
  }
  const showButton = work.state === "open" || work.state === "waits";
  return (
    <section
      aria-label="Human task"
      className="flex flex-col gap-12 rounded-m bg-bg px-16 py-14"
    >
      <h2 className="flex items-center gap-8 font-title text-16 font-semibold text-text">
        <UserRound aria-hidden="true" size={16} className="text-text-2" />
        Human task
      </h2>
      <p className="max-w-measure leading-normal text-text-2">{work.note}</p>
      {showButton ? (
        <div className="flex items-center gap-10">
          <Button
            variant="primary"
            icon={<Check aria-hidden="true" size={16} />}
            disabled={!work.canMarkDone}
            pending={done.isPending}
            pendingLabel="Marking Done…"
            onClick={() => {
              done.mutate(undefined);
            }}
          >
            Mark Done
          </Button>
          {work.waitsFor.length > 0 ? (
            <span className="text-13 text-text-2">
              Waits for {work.waitsFor.join(", ")}
            </span>
          ) : null}
        </div>
      ) : null}
      {canReopen(task) ? (
        <Button
          ref={reopenButton}
          className="self-start"
          icon={<RotateCcw aria-hidden="true" size={16} />}
          onClick={() => {
            setReopening(true);
          }}
        >
          Reopen
        </Button>
      ) : null}
      <WriteError error={done.error} />
      <StatusActionDialog
        slug={slug}
        task={task.task}
        action={REOPEN}
        open={reopening}
        onClose={() => {
          setReopening(false);
        }}
        opener={reopenButton}
      />
    </section>
  );
}
