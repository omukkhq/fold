import {
  useMutation,
  useQueryClient,
  type UseQueryResult,
} from "@tanstack/react-query";
import { useState } from "react";
import { ApiError, apiErrorCode } from "@/api/errors";
import {
  linkGoalEvidence,
  type GoalDraft,
  type GoalProgress,
  type LinkGoalEvidence,
} from "@/api/goals";
import { keys } from "@/api/keys";
import { sessionQuery } from "@/api/queries";
import { Button } from "@/components/button/Button";
import { Select, Textarea, TextField } from "@/components/form/controls";
import { Id } from "@/components/id/Id";
import { Dialog } from "@/components/overlay/Dialog";
import { dialogActions } from "@/components/overlay/dialogStyles";
import { FailurePanel } from "@/components/states/FailurePanel";
import { failureText } from "@/format/failure";
import { parseTypedId, parseTypedTaskId } from "@/format/ids";
import { PersonName } from "@/people/PersonName";
import { humanActor } from "@/people/names";
import { idHref } from "@/routes/paths";
import { goalRequestKey, unconfirmed } from "./draft";
import { GoalLoadState } from "./presentation";

export const LABEL = {
  human: "Record attestation",
  check: "Link check",
  flow: "Link flow test",
  regression: "Report regression",
  invalidate: "Invalidate evidence",
};

const DESCRIPTION = {
  human:
    "Record what you verified yourself on this exact revision. This is not an automated result.",
  check:
    "Link a passed integration check. Confirm the run actually proves this criterion for its target.",
  flow: "Use the origin from the feature’s recorded flow test. Confirm the result applies to this criterion and target.",
  regression:
    "Link a corrective request for a new failure on this revision. Earlier success stays in the history.",
  invalidate:
    "Withdraw the latest evidence link without deleting it. To correct it, link fresh evidence.",
};

type Criterion = GoalProgress["criteria"][number];

export function canReportRegression(row: Criterion) {
  return (
    row.state !== "regressed" &&
    (row.state === "passed" ||
      row.history.some((entry) => entry.used_for_achievement))
  );
}

export interface EvidenceChoice {
  kind: keyof typeof LABEL;
  head: string;
  scope: string;
  latest?: Criterion["history"][number];
}

/** The scope pins both the eligible work and the last evidence record reviewed. */
export function EvidenceDialog({
  slug,
  human,
  item,
  choice,
  progress,
  row,
  active,
  read,
  close,
}: {
  slug: string;
  human: string;
  item: GoalDraft["criteria"][number];
  choice: EvidenceChoice;
  progress: GoalProgress;
  row: Criterion;
  active: boolean;
  read: UseQueryResult<GoalProgress>;
  close: () => void;
}) {
  const { kind, head, latest } = choice;
  const { goal, version } = progress;
  const [note, setNote] = useState("");
  const [task, setTask] = useState("");
  const [reference, setReference] = useState("");
  const [verdict, setVerdict] = useState("");
  const client = useQueryClient();
  const mutationKey = keys.goalProgress(slug, goal, version);
  const write = useMutation({
    mutationKey,
    networkMode: "always",
    retry: false,
    mutationFn: (body: LinkGoalEvidence) =>
      linkGoalEvidence(slug, goal, item.key, body),
    onSuccess: () => {
      // A receipt can predate a newer correction or a change to the work.
      void client.invalidateQueries({ queryKey: mutationKey });
    },
    onError: (error) => {
      const code = apiErrorCode(error);
      if (code === "auth_required") {
        void client.invalidateQueries({ queryKey: keys.session() });
      } else if (
        code === "goal_not_approved" ||
        code === "goal_version_stale"
      ) {
        void client.invalidateQueries({ queryKey: keys.goal(slug, goal) });
        void client.invalidateQueries({
          queryKey: keys.goalVersions(slug, goal),
        });
        void client.invalidateQueries({ queryKey: keys.milestones(slug) });
        void client.invalidateQueries({ queryKey: keys.goals(slug) });
        void client.invalidateQueries({
          queryKey: keys.goalProgress(slug, goal),
        });
      } else if (
        code === "goal_evidence_stale" ||
        code === "goal_evidence_blocked"
      ) {
        void client.invalidateQueries({ queryKey: mutationKey });
      }
    },
  });
  const code = apiErrorCode(write.error);
  const uncertain = write.isError && unconfirmed(write.error);
  const revisionBound = kind === "human" || kind === "regression";
  const automated = kind === "check" || kind === "flow";
  const stale =
    !uncertain &&
    !write.isPending &&
    (!active ||
      (revisionBound && head !== progress.head) ||
      choice.scope !== row.scope ||
      (kind === "regression"
        ? !canReportRegression(row)
        : kind !== "invalidate" && !row.ready) ||
      code === "goal_not_approved" ||
      code === "goal_version_stale" ||
      code === "goal_evidence_stale" ||
      code === "goal_evidence_blocked");
  const locked = write.isPending || uncertain || stale;
  const justification = note.trim();
  const tooLong =
    justification.length > 2000 ||
    (justification.length > 1000 && Array.from(justification).length > 1000);
  const taskId = automated ? parseTypedTaskId(task) : null;
  const id =
    kind === "check" || kind === "regression" ? parseTypedId(reference) : null;
  const missing =
    !justification ||
    tooLong ||
    (automated && !taskId) ||
    (kind === "human" && !verdict) ||
    (kind === "flow" && !reference.trim()) ||
    (kind === "check" && id?.kind !== "checkrun") ||
    (kind === "regression" && id?.kind !== "request");
  const disabled =
    !uncertain && (read.isFetching || read.isError || stale || missing);

  function confirm() {
    const session = client.getQueryData(sessionQuery().queryKey);
    if (
      disabled ||
      write.isPending ||
      client.isMutating({ mutationKey }) ||
      !session?.authenticated ||
      session.human !== human
    )
      return;
    if (write.isError && uncertain) {
      // Only replay the original scope. A receipt can outlive a correction.
      write.mutate(write.variables, { onSuccess: close });
      return;
    }
    const source =
      kind === "check"
        ? { task: taskId, check: id?.text }
        : kind === "flow"
          ? { task: taskId, origin: reference.trim() }
          : kind === "human"
            ? { revision: head, passed: verdict === "pass" }
            : kind === "regression"
              ? { revision: head, regression: id?.text }
              : { invalidate: latest?.number };
    write.mutate(
      {
        expected_goal_version: version,
        expected_scope: choice.scope,
        expected_human: human,
        request_key: goalRequestKey(),
        note: justification,
        ...source,
      },
      { onSuccess: close },
    );
  }

  return (
    <Dialog
      open
      onOpenChange={(open) => {
        if (!open && !write.isPending) close();
      }}
      title={`${LABEL[kind]} · ${goal} v${String(version)} · ${item.key}`}
      description={DESCRIPTION[kind]}
      footer={
        <div className={dialogActions}>
          <Button disabled={write.isPending} onClick={close}>
            {stale ? "Dismiss" : "Cancel"}
          </Button>
          {!stale && (
            <Button
              variant="primary"
              disabled={disabled}
              pending={write.isPending}
              pendingLabel="Saving evidence…"
              onClick={confirm}
            >
              {uncertain ? "Retry with same request" : LABEL[kind]}
            </Button>
          )}
        </div>
      }
    >
      <div className="space-y-4 whitespace-pre-wrap wrap-anywhere">
        <p className="font-semibold">{item.expect}</p>
        {item.target && <p>Target: {item.target}</p>}
        <p className="text-14 text-text-2">
          Acting as <PersonName name={humanActor(human)} />
        </p>
        {revisionBound && (
          <p>
            Revision:{" "}
            <Id
              href={idHref(slug, "revision", head)}
              target="_blank"
              rel="noopener"
            >
              {head}
            </Id>
          </p>
        )}
        {kind === "invalidate" && latest && (
          <p>
            Evidence #{latest.number} · <PersonName name={latest.actor} /> ·{" "}
            {latest.revision}: {latest.note}
          </p>
        )}
      </div>
      {kind === "human" && (
        <Select
          label="Result"
          required
          disabled={locked}
          value={verdict}
          onChange={(event) => {
            setVerdict(event.target.value);
          }}
        >
          <option value="">Choose a result</option>
          <option value="pass">Passed</option>
          <option value="fail">Failed</option>
        </Select>
      )}
      {automated && (
        <TextField
          label="Task ID"
          hint="The task this result belongs to, e.g. T-42."
          error={task.trim() && !taskId ? "Enter a task ID." : undefined}
          required
          disabled={locked}
          value={task}
          onChange={(event) => {
            setTask(event.target.value);
          }}
        />
      )}
      {(automated || kind === "regression") && (
        <TextField
          label={
            kind === "check"
              ? "Check run ID"
              : kind === "flow"
                ? "Flow origin"
                : "Corrective request ID"
          }
          hint={
            kind === "check"
              ? "For example, cr-12."
              : kind === "flow"
                ? "Copy the exact origin from the task history."
                : "For example, RQ-9."
          }
          error={
            !reference.trim()
              ? undefined
              : kind === "check" && id?.kind !== "checkrun"
                ? "Enter a check run ID."
                : kind === "regression" && id?.kind !== "request"
                  ? "Enter a request ID."
                  : undefined
          }
          required
          disabled={locked}
          value={reference}
          onChange={(event) => {
            setReference(event.target.value);
          }}
        />
      )}
      <Textarea
        label="Justification"
        hint="Explain your decision for this criterion in 1–1,000 characters."
        error={tooLong ? "Use at most 1,000 characters." : undefined}
        required
        disabled={locked}
        value={note}
        onChange={(event) => {
          setNote(event.target.value);
        }}
      />
      {!uncertain && <GoalLoadState read={read} />}
      {stale && (
        <p role="alert" className="rounded-m bg-warn-soft p-12 text-14">
          This evidence can no longer be submitted as entered. Review the
          current work and evidence, then start again.
        </p>
      )}
      {write.isError && (
        <FailurePanel
          title={
            uncertain ? "Evidence not confirmed" : "Could not save evidence"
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
      )}
    </Dialog>
  );
}
