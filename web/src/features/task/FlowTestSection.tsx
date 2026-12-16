import { useMutation, useQuery, useQueryClient } from "@tanstack/react-query";
import { CircleCheck, CircleX, ClipboardCheck, Copy } from "lucide-react";
import { useState } from "react";
import { apiErrorCode } from "@/api/errors";
import { keys } from "@/api/keys";
import { sessionQuery } from "@/api/queries";
import {
  recordFlowTest,
  startFlowTest,
  type RecordFlowTestBody,
  type TaskDetail,
} from "@/api/tasks";
import { Chip } from "@/components/badge/Chip";
import { Button } from "@/components/button/Button";
import { CopyButton } from "@/components/button/CopyButton";
import { Textarea } from "@/components/form/controls";
import { Id } from "@/components/id/Id";
import { FailurePanel } from "@/components/states/FailurePanel";
import { PersonName } from "@/people/PersonName";
import { humanActor } from "@/people/names";
import {
  checkEvidence,
  EVIDENCE_MAX,
  flowTestRefusal,
  flowTestView,
  trimmedEvidence,
} from "./flowTest";

interface TestProps {
  slug: string;
  task: string;
  canRecord: boolean;
  retest: boolean;
}

function HumanTest(props: TestProps) {
  const { data } = useQuery(sessionQuery());
  if (!data?.authenticated || !data.human) return null;
  // A test, its pending writes and unrecorded notes belong to one person on one feature.
  return (
    <RecordForm
      key={JSON.stringify([props.slug, props.task, data.human])}
      {...props}
      human={data.human}
    />
  );
}

function RecordForm({
  slug,
  task,
  human,
  canRecord,
  retest,
}: TestProps & { human: string }) {
  const client = useQueryClient();
  const [evidence, setEvidence] = useState("");
  const [previous, setPrevious] = useState<{
    revision: string;
    evidence: string;
  }>();
  const onError = (error: unknown) => {
    const code = apiErrorCode(error);
    if (code === "auth_required" || code === "flow_origin_invalid") {
      void client.invalidateQueries({ queryKey: keys.session() });
    }
  };
  const start = useMutation({
    networkMode: "always",
    mutationFn: () => startFlowTest(slug, task, human),
    onError,
  });
  const write = useMutation({
    networkMode: "always",
    mutationFn: (body: RecordFlowTestBody) => recordFlowTest(slug, task, body),
    onError,
    // A competing result or a lost response can change the history too.
    onSettled: () =>
      Promise.all([
        client.invalidateQueries({ queryKey: keys.task(slug, task) }),
        client.invalidateQueries({ queryKey: keys.board(slug) }),
      ]),
  });
  const test = start.data;
  const check = checkEvidence(evidence);
  const locked = !canRecord || write.isPending || start.isPending;
  const canWrite = () => {
    const session = client.getQueryData(sessionQuery().queryKey);
    return !locked && session?.authenticated && session.human === human;
  };
  const send = (passed: boolean) => {
    if (!test || !check.valid || !canWrite()) return;
    write.mutate(
      { origin: test.origin, passed, evidence: trimmedEvidence(evidence) },
      {
        onSuccess: () => {
          start.reset();
          setPrevious(undefined);
          setEvidence("");
        },
        onError: (error) => {
          if (!flowTestRefusal(error).retest) return;
          setPrevious({ revision: test.revision, evidence });
          setEvidence("");
          start.reset();
        },
      },
    );
  };
  const error = start.error ?? write.error;
  const refusal = error === null ? null : flowTestRefusal(error);
  if (!canRecord && !test && !previous && !error && !start.isPending)
    return null;
  return (
    <div className="flex flex-col gap-10">
      <p className="text-14 text-text-2">
        Testing as <PersonName name={humanActor(human)} /> in {slug}. You run
        the test yourself. fold records your result.
      </p>
      {refusal && (
        <FailurePanel
          title={
            start.isError
              ? "fold could not start the flow test."
              : "Flow test result not confirmed."
          }
          text={refusal.text}
          hint={refusal.hint}
          code={apiErrorCode(error)}
        />
      )}
      {previous && (
        <div className="flex flex-col gap-4 rounded-m bg-surface px-14 py-10">
          <p className="text-13 font-medium text-text-2">
            Unrecorded notes from <Id>{previous.revision}</Id> · For reference
            only
          </p>
          <p className="max-w-measure text-14 wrap-anywhere whitespace-pre-wrap text-text">
            {previous.evidence}
          </p>
        </div>
      )}
      {!test ? (
        <Button
          className="self-start"
          variant="primary"
          pending={start.isPending}
          pendingLabel="Starting test…"
          disabled={locked}
          onClick={() => {
            if (!canWrite()) return;
            write.reset();
            start.mutate();
          }}
        >
          {previous
            ? "Start new test"
            : retest || write.isSuccess
              ? "Retest"
              : "Start test"}
        </Button>
      ) : (
        <>
          <p role="status" className="text-15 font-semibold text-text">
            Test revision <Id>{test.revision}</Id> before recording a result.
          </p>
          <Textarea
            label="Evidence"
            hint={`What you ran and saw on ${test.revision}, 1 to ${String(EVIDENCE_MAX)} characters. ${String(check.count)} now.`}
            error={check.error ?? undefined}
            value={evidence}
            disabled={locked}
            onChange={(event) => {
              setEvidence(event.target.value);
            }}
          />
          <div className="flex flex-wrap items-center gap-10">
            <Button
              variant="primary"
              icon={<CircleCheck aria-hidden="true" size={16} />}
              disabled={locked || !check.valid}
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
              disabled={locked || !check.valid}
              pending={write.isPending && !write.variables.passed}
              pendingLabel="Recording…"
              onClick={() => {
                send(false);
              }}
            >
              Record failed
            </Button>
          </div>
        </>
      )}
    </div>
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
      {task.feature && task.archived_at === null && !view.canRecord && (
        <p className="text-14 text-text-2">
          A flow test needs linked child tasks. Wait until every child is Done.
        </p>
      )}
      {view.canRecord && task.status === "done" && (
        <p className="text-14 text-text-2">
          A retest does not reopen this Done task.
        </p>
      )}
      {task.feature && (
        <HumanTest
          slug={slug}
          task={task.task}
          canRecord={view.canRecord}
          retest={view.retest}
        />
      )}
      {view.rows.length === 0 ? null : (
        <ul aria-label="Flow test history" className="flex flex-col gap-10">
          {view.rows.map((row) => (
            <li key={row.key} className="flex flex-col gap-4">
              <p className="flex flex-wrap items-center gap-x-8 text-13 text-text-2">
                <Chip tone={row.current ? row.label.tone : "neutral"}>
                  {row.label.text}
                </Chip>
                <span>{row.current ? "Current result" : "Past result"}</span>
                {row.revision === null ? (
                  <span>Revision not recorded</span>
                ) : (
                  <Id>{row.revision}</Id>
                )}
                <PersonName name={row.by} />
                <span>{row.since}</span>
              </p>
              {row.origin && (
                <div className="flex flex-wrap items-center gap-x-8 text-13 text-text-2">
                  <span className="wrap-anywhere">Origin: {row.origin}</span>
                  <CopyButton
                    text={row.origin}
                    icon={<Copy size={14} aria-hidden="true" />}
                  >
                    Copy origin
                  </CopyButton>
                </div>
              )}
              <p className="max-w-measure text-14 leading-normal wrap-anywhere whitespace-pre-wrap text-text">
                {row.evidence}
              </p>
            </li>
          ))}
        </ul>
      )}
    </section>
  );
}
