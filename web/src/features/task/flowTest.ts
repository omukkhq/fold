import { ApiError, apiErrorCode, apiErrorReason } from "@/api/errors";
import type { components } from "@/api/schema";
import type { TaskDetail } from "@/api/tasks";
import type { ChipTone } from "@/components/badge/chips";
import { failureText } from "@/format/failure";
import { formatSince } from "@/format/time";

type Schemas = components["schemas"];

export type FlowTestState = Schemas["FlowTestState"];
type FlowTestResult = Schemas["FlowTestResult"];

/** The evidence of a flow test is 1 to this many characters after trim. */
export const EVIDENCE_MAX = 20000;

export interface FlowTestLabel {
  tone: ChipTone;
  text: string;
}

const LABELS: Record<FlowTestState, FlowTestLabel> = {
  ready: { tone: "warn", text: "Ready to test" },
  failed: { tone: "bad", text: "Flow test failed" },
  passed: { tone: "ok", text: "Flow test passed" },
};

/**
 * The label of the daemon's `flow_test_state`; null when the field is absent. A Done task waits for no test, so `ready`
 * shows nothing there, and gold stays with `ready` alone: `failed` and `passed` keep their label on a Done task.
 */
export function flowTestLabel(
  state: FlowTestState | undefined,
  status: string,
): FlowTestLabel | null {
  if (state === undefined || (state === "ready" && status === "done")) {
    return null;
  }
  return LABELS[state];
}

/** The daemon supplies a state when every linked child is Done. A retest need not reopen the parent. */
export function canRecordFlowTest(
  task: Pick<TaskDetail, "feature" | "archived_at" | "flow_test_state">,
): boolean {
  return (
    task.feature === true &&
    task.archived_at === null &&
    task.flow_test_state !== undefined
  );
}

export interface EvidenceCheck {
  valid: boolean;
  /** Characters after trim. */
  count: number;
  /** The sentence for an evidence that is too long; an empty evidence is not an error until it is sent. */
  error: string | null;
}

/** The daemon counts characters after trim: 1 to `EVIDENCE_MAX`. */
export function checkEvidence(evidence: string): EvidenceCheck {
  const count = Array.from(evidence.trim()).length;
  const tooLong = count > EVIDENCE_MAX;
  return {
    valid: count > 0 && !tooLong,
    count,
    error: tooLong
      ? `The evidence has ${String(count)} characters. Keep it to ${String(EVIDENCE_MAX)} or fewer.`
      : null,
  };
}

/** The text sent to the daemon, without the blank edges. */
export function trimmedEvidence(evidence: string): string {
  return evidence.trim();
}

export type FlowTestRow = Schemas["TaskFlowTest"] & {
  key: string;
  label: FlowTestLabel;
  since: string;
};

const RESULT_LABELS: Record<FlowTestResult, FlowTestLabel> = {
  passed: { tone: "ok", text: "Passed" },
  failed: { tone: "bad", text: "Failed" },
};

/** The flow tests as the daemon lists them, newest first. */
export function flowTestRows(
  tests: TaskDetail["flow_tests"],
  now: number,
): FlowTestRow[] {
  return (tests ?? []).map((test, index) => ({
    ...test,
    key: test.origin ?? `${String(test.at)}-${String(index)}`,
    label: RESULT_LABELS[test.result],
    since: formatSince(now, test.at),
  }));
}

export interface FlowTestView {
  label: FlowTestLabel | null;
  rows: FlowTestRow[];
  canRecord: boolean;
  retest: boolean;
}

/** What the task view shows about flow tests; null for a task that has no feature mark, no state and no test. */
export function flowTestView(
  task: Pick<
    TaskDetail,
    "feature" | "status" | "archived_at" | "flow_test_state" | "flow_tests"
  >,
  now: number,
): FlowTestView | null {
  const rows = flowTestRows(task.flow_tests, now);
  const canRecord = canRecordFlowTest(task);
  const label = flowTestLabel(task.flow_test_state, task.status);
  if (!task.feature && label === null && rows.length === 0) {
    return null;
  }
  const retest = task.status === "done" || rows.length > 0;
  return { label, rows, canRecord, retest };
}

export interface FlowTestRefusal {
  text: string;
  /** Keep the notes for reference, but do not submit this origin again. */
  retest: boolean;
  /** The daemon's next step, `error.details.hint`; null without one. */
  hint: string | null;
}

const INVALID_REQUEST: Record<string, string> = {
  evidence_empty: "Write what you ran and saw. The evidence cannot be empty.",
};

const REQUIRES_RETEST: Record<string, true> = {
  flow_origin_invalid: true,
  flow_origin_stale: true,
  flow_origin_conflict: true,
  feature_children_not_done: true,
  task_not_feature_parent: true,
  task_closed: true,
};

/** The sentence and the hint of a refused record, by `code` and `details.reason`; never by the message. */
export function flowTestRefusal(error: unknown): FlowTestRefusal {
  const hint =
    error instanceof ApiError && typeof error.details.hint === "string"
      ? error.details.hint
      : null;
  const code = apiErrorCode(error);
  return {
    text: refusalText(error, code),
    retest: code !== null && Object.hasOwn(REQUIRES_RETEST, code),
    hint,
  };
}

function refusalText(error: unknown, code: string | null): string {
  const reason = apiErrorReason(error);
  switch (code) {
    case "flow_origin_invalid":
      return "This test start is not valid for this person, project and task. Start a new test.";
    case "flow_origin_stale":
      if (reason === "newer_test") {
        return "A newer test already has a result. Retest before recording another result.";
      }
      if (reason === "children_changed") {
        return "Child work changed after this test started. Retest the feature with those changes.";
      }
      return "This test no longer applies. Start a new test and check the revision it shows.";
    case "flow_origin_conflict":
      return "This test already has a different result. Check the history and start a new test.";
    case "task_not_feature_parent":
      return "This task is not a feature parent, so it takes no flow test.";
    case "feature_children_not_done":
      return "A child of this feature is not Done. Start a new test when every child is Done.";
    case "task_closed":
      return reason === "archived"
        ? "The task is archived and takes no flow test."
        : "The task is closed and takes no flow test.";
    case "invalid_request":
      if (reason === "evidence_too_long") {
        const max =
          error instanceof ApiError &&
          typeof error.details.max_chars === "number"
            ? error.details.max_chars
            : EVIDENCE_MAX;
        return `The evidence is too long. Keep it to ${String(max)} characters or fewer.`;
      }
      return (
        (reason === null ? undefined : INVALID_REQUEST[reason]) ??
        failureText(error)
      );
    default:
      return failureText(error);
  }
}
