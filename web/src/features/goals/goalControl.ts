import type {
  CancelGoalBody,
  GoalControlBody,
  GoalImpact,
  GoalLifecycle,
  GoalProgress,
} from "@/api/goals";

export type ControlAction = "pause" | "resume" | "cancel";

/** The longest reason the daemon keeps, in characters. */
export const MAX_CONTROL_REASON = 1000;

export const CONTROL_LABEL: Record<ControlAction, string> = {
  pause: "Pause goal",
  resume: "Resume goal",
  cancel: "Cancel goal",
};

export const CONTROL_DESCRIPTION: Record<ControlAction, string> = {
  pause:
    "fold starts, restarts and claims none of this goal's work until you resume it, and main's delegated plans of it wait for your decision in Plan reviews. Its task workers stop and keep their claims, files and sessions; other work can take their places. Running checks, reviews and integrations go on, and so does the work of other goals.",
  resume:
    "The task workers that the pause stopped go back into the start queue in their old order and run again in their own sessions when places are free. Its claims get a full lease and its queued starts are served.",
  cancel:
    "The goal's task workers stop, its queued starts drop, and no plan, amendment or evidence of it is written. Its open tasks become normal tasks: finish, archive or adopt them into another goal. Its proposals, claims and workspaces below stay for you to dispose of through their own commands. A cancellation is final.",
};

const STATE: Record<GoalLifecycle["state"], string> = {
  draft: "Draft",
  awaiting_approval: "Awaiting approval",
  superseded: "Replaced by a newer version",
  active: "Active",
  waiting: "Waiting for a plan decision",
  paused: "Paused",
  verifying: "Verifying",
  achieved: "Achieved",
  follow_up: "Follow-up",
  cancelled: "Cancelled",
};

const NEXT: Record<GoalLifecycle["next_actor"], string> = {
  person: "a person",
  main: "main",
  workers: "the workers",
  nobody: "nobody",
};

/** The states that wait for a person, which the page marks with the attention tone. */
const FOR_A_PERSON = new Set<GoalLifecycle["state"]>(["paused", "waiting"]);

export interface LifecycleLine {
  state: string;
  next: string;
  /** True when the goal waits for a person. */
  attention: boolean;
}

export function lifecycleLine(lifecycle: GoalLifecycle): LifecycleLine {
  return {
    state: STATE[lifecycle.state],
    next: `Next: ${NEXT[lifecycle.next_actor]}`,
    attention:
      FOR_A_PERSON.has(lifecycle.state) || lifecycle.next_actor === "person",
  };
}

/** The control actions a person can take on the version on screen: only the active version of a goal that is not achieved, cancelled or in follow-up. */
export function controlActions(progress: GoalProgress): ControlAction[] {
  if (!progress.active) return [];
  const { state, control } = progress.lifecycle;
  if (state === "achieved" || state === "follow_up") return [];
  switch (control.control) {
    case "runs":
      return ["pause", "cancel"];
    case "paused":
      return ["resume", "cancel"];
    case "cancelled":
      return [];
  }
}

/** The person's latest control, such as `paused by ana`; null for a goal no person controlled. */
export function controlDone(lifecycle: GoalLifecycle): string | null {
  const { action } = lifecycle.control;
  switch (action) {
    case "pause":
      return "Paused";
    case "resume":
      return "Resumed";
    case "cancel":
      return "Cancelled";
    default:
      return null;
  }
}

export function reasonProblem(reason: string): string | null {
  const text = reason.trim();
  if (!text) return "Say why.";
  // The daemon counts code points, as Array.from does.
  if (Array.from(reason).length > MAX_CONTROL_REASON)
    return `Use at most ${String(MAX_CONTROL_REASON)} characters.`;
  return null;
}

export function controlBody(
  reason: string,
  request: { request_key: string; expected_human: string },
): GoalControlBody {
  return { ...request, reason: reason.trim() };
}

export function cancelBody(
  reason: string,
  request: { request_key: string; expected_human: string },
  digest: string,
): CancelGoalBody {
  return { ...controlBody(reason, request), preview_digest: digest };
}

export interface ImpactLine {
  name: string;
  value: string;
}

/** The impact of a cancellation, one line per list, `None` for an empty one. */
export function impactLines(impact: GoalImpact): ImpactLine[] {
  const list = (items: string[]) => (items.length ? items.join(", ") : "None");
  return [
    { name: "Tasks", value: list(impact.tasks) },
    { name: "Open proposals", value: list(impact.proposals) },
    {
      name: "Claims",
      value: list(impact.claims.map((c) => `${c.task} by ${c.holder}`)),
    },
    {
      name: "Queued starts",
      value: list(impact.queued_starts.map((s) => s.tasks.join(" "))),
    },
    {
      name: "Workspaces",
      value: list(impact.workspaces.map((w) => `${w.workspace} of ${w.task}`)),
    },
    { name: "Task workers", value: list(impact.workers) },
    { name: "Needed by other work", value: list(impact.needed_by) },
  ];
}

/** Codes after which the goal on screen is out of date: read it again rather than retry. */
export const CONTROL_STALE_CODES = new Set([
  "goal_version_stale",
  "goal_cancelled",
  "goal_not_approved",
]);
