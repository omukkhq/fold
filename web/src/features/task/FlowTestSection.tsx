import { CircleCheck, CircleX, ClipboardCheck } from "lucide-react";
import { useState } from "react";
import { apiErrorCode } from "@/api/errors";
import { recordFlowTest, type TaskDetail } from "@/api/tasks";
import { Chip } from "@/components/badge/Chip";
import { Button } from "@/components/button/Button";
import { Textarea } from "@/components/form/controls";
import { PersonName } from "@/people/PersonName";
import { FailurePanel } from "@/components/states/FailurePanel";
import {
  checkEvidence,
  EVIDENCE_MAX,
  flowTestRefusal,
  flowTestView,
  trimmedEvidence,
} from "./flowTest";
import { useTaskWrite } from "./useTaskWrite";

function RecordForm({ slug, task }: { slug: string; task: string }) {
  const [evidence, setEvidence] = useState("");
  const write = useTaskWrite(
    slug,
    task,
    (vars: { passed: boolean; evidence: string }) =>
      recordFlowTest(slug, task, vars),
  );
  const check = checkEvidence(evidence);
  const send = (passed: boolean) => {
    write.mutate(
      { passed, evidence: trimmedEvidence(evidence) },
      {
        onSuccess: () => {
          setEvidence("");
        },
      },
    );
  };
  const refusal = write.isError ? flowTestRefusal(write.error) : null;
  return (
    <form
      className="flex flex-col gap-10"
      onSubmit={(event) => {
        event.preventDefault();
      }}
    >
      <Textarea
        label="Evidence"
        hint={`What you ran and saw on the newest main, 1 to ${String(EVIDENCE_MAX)} characters. ${String(check.count)} now.`}
        error={check.error ?? undefined}
        value={evidence}
        disabled={write.isPending}
        onChange={(event) => {
          setEvidence(event.target.value);
        }}
      />
      <div className="flex flex-wrap items-center gap-10">
        <Button
          variant="primary"
          icon={<CircleCheck aria-hidden="true" size={16} />}
          disabled={!check.valid}
          pending={write.isPending && write.variables.passed}
          pendingLabel="Recording…"
          onClick={() => {
            send(true);
          }}
        >
          Record passed
        </Button>
        <Button
          icon={<CircleX aria-hidden="true" size={16} />}
          disabled={!check.valid}
          pending={write.isPending && !write.variables.passed}
          pendingLabel="Recording…"
          onClick={() => {
            send(false);
          }}
        >
          Record failed
        </Button>
      </div>
      {refusal === null ? null : (
        <FailurePanel
          title="fold could not record the flow test."
          text={refusal.text}
          hint={refusal.hint}
          code={apiErrorCode(write.error)}
        />
      )}
    </form>
  );
}

/** The flow test state of a feature parent, its tests newest first and, for a human, the form that records a result. */
export function FlowTestSection({
  slug,
  task,
  now,
}: {
  slug: string;
  task: TaskDetail;
  now: number;
}) {
  const view = flowTestView(task, now);
  if (view === null) {
    return null;
  }
  return (
    <section
      aria-label="Flow test"
      className="flex flex-col gap-12 rounded-m bg-bg px-16 py-14"
    >
      <h2 className="flex flex-wrap items-center gap-8 font-title text-16 font-semibold text-text">
        <ClipboardCheck aria-hidden="true" size={16} className="text-text-2" />
        Flow test
        {view.label === null ? null : (
          <Chip tone={view.label.tone}>{view.label.text}</Chip>
        )}
      </h2>
      {view.rows.length === 0 ? null : (
        <ul className="flex flex-col gap-10">
          {view.rows.map((row) => (
            <li key={row.key} className="flex flex-col gap-4">
              <p className="flex flex-wrap items-center gap-x-8 text-13 text-text-2">
                <Chip tone={row.label.tone}>{row.label.text}</Chip>
                <PersonName name={row.by} />
                <span>{row.since}</span>
              </p>
              <p className="max-w-measure text-14 leading-normal wrap-anywhere whitespace-pre-wrap text-text">
                {row.evidence}
              </p>
            </li>
          ))}
        </ul>
      )}
      {view.canRecord ? <RecordForm slug={slug} task={task.task} /> : null}
    </section>
  );
}
