import {
  Activity,
  Archive,
  ArchiveRestore,
  Bell,
  BellOff,
  Bookmark,
  Bot,
  Check,
  CircleCheck,
  CircleDot,
  ClipboardCheck,
  FilePen,
  GitCommitHorizontal,
  GitMerge,
  GitPullRequest,
  Hand,
  Link2,
  ListChecks,
  MessageSquare,
  Milestone,
  Pause,
  Pencil,
  Hourglass,
  Play,
  RotateCcw,
  Tag,
  Trash2,
  TriangleAlert,
  Undo2,
  Upload,
  Wrench,
  X,
  type LucideIcon,
} from "lucide-react";
import type { DurableEvent } from "../../api/events";
import { atName, isHumanName } from "../../people/names";
import { codeData } from "../../format/codeText";
import { COLUMNS } from "../board/columns";
import { limitWords } from "../../live/turnWaits";

type EventType = DurableEvent["type"];

/** A stored event whose type may be one this build does not know. */
export type AnyEvent = Omit<DurableEvent, "type"> & { type: string };

export interface EventLine {
  icon: LucideIcon;
  /** The sentence after the actor. A command stands between backticks, and the event's data is escaped so that it never reads as a mark. */
  text: string;
  /** Integrations, approvals and main moves read in the full text colour. */
  emphasis: boolean;
}

interface Look {
  icon: LucideIcon;
  emphasis: boolean;
}

interface Spec {
  icon: LucideIcon;
  text: (event: DurableEvent) => string;
  emphasis?: boolean;
  /** Replaces `icon` and `emphasis` for a type whose look depends on its data. */
  look?: (event: DurableEvent) => Look;
}

/** A string of the event's data, escaped for a line that marks its commands. */
function text(value: unknown): string | null {
  return typeof value === "string" && value !== "" ? codeData(value) : null;
}

/** A daemon text of the event's data that marks its commands between backticks itself, as it is. */
function marked(value: unknown): string | null {
  return typeof value === "string" && value !== "" ? value : null;
}

function count(value: unknown): number | null {
  return typeof value === "number" ? value : null;
}

/** The paths an event lists, joined, with the number the event left out; null when it lists none. */
function heldText(listed: unknown, total: unknown): string | null {
  const paths = Array.isArray(listed)
    ? listed
        .filter((path): path is string => typeof path === "string")
        .map(codeData)
    : [];
  if (paths.length === 0) {
    return null;
  }
  const more = (count(total) ?? paths.length) - paths.length;
  return more > 0
    ? `${paths.join(", ")} and ${String(more)} more`
    : paths.join(", ");
}

function on(event: DurableEvent): string {
  return event.task === null ? "" : ` on ${event.task}`;
}

function proposalOf(event: DurableEvent): string {
  return event.proposal ?? "a proposal";
}

function taskOf(event: DurableEvent): string {
  return event.task ?? "a task";
}

function workspaceOf(event: DurableEvent): string {
  return event.workspace ?? "a workspace";
}

function subjectOf(
  event: DurableEvent,
  kind: "goal" | "plan" | "request",
): string {
  const subject = text(event.data[kind]) ?? `a ${kind}`;
  const version = count(event.data.version);
  return version === null ? subject : `${subject} v${String(version)}`;
}

function requestOf(event: DurableEvent): string {
  return subjectOf(event, "request");
}

function batchOf(event: DurableEvent): string {
  return text(event.data.batch) ?? "a review batch";
}

/** A queued integration is of one proposal or of a review batch. */
function queuedOf(event: DurableEvent): string {
  return text(event.data.batch) ?? proposalOf(event);
}

/** How a batch's integration ended, with each member it published as `P-3 as r18`. */
function batchIntegratedText(event: DurableEvent): string {
  const batch = batchOf(event);
  const list: unknown[] = Array.isArray(event.data.members)
    ? event.data.members
    : [];
  const members = list.flatMap((member) => {
    if (typeof member !== "object" || member === null) return [];
    const record = member as Record<string, unknown>;
    const proposal = text(record.proposal);
    const revision = text(record.revision);
    if (proposal === null) return [];
    return [revision === null ? proposal : `${proposal} as ${revision}`];
  });
  const published = members.join(", ");
  switch (text(event.data.outcome)) {
    case "together":
      return members.length === 0
        ? `integrated ${batch}`
        : `integrated ${batch} together: ${published}`;
    case "one_at_a_time":
      return members.length === 0
        ? `the checks of ${batch} failed together, and no member integrated on its own`
        : `the checks of ${batch} failed together, so its members integrated one at a time: ${published}`;
    default:
      return `${batch} had no member to integrate together`;
  }
}

/** The line of an ended check run. A failed run of a serial lane member says which lane moved and who fixes it, since the proposal is not a merge conflict. */
function checksFinishedText(event: DurableEvent): string {
  const state = text(event.data.state);
  const lane = text(event.data.lane);
  if (lane !== null && state === "failed") {
    const fixer = text(event.data.fixer);
    const who = fixer === null ? "a reviewer" : atName(fixer);
    return `integration checks of ${event.proposal ?? taskOf(event)} failed after lane ${lane} moved; ${who} fixes it`;
  }
  const ended = `ended the checks of ${taskOf(event)}`;
  return state === null ? ended : `${ended}: ${state.replaceAll("_", " ")}`;
}

function planOf(event: DurableEvent): string {
  return text(event.data.plan) ?? "a review plan";
}

function idsOf(value: unknown): string[] {
  const list: unknown[] = Array.isArray(value) ? value : [];
  return list.flatMap((item) => text(item) ?? []);
}

function planCreatedText(event: DurableEvent): string {
  const awaited = idsOf(event.data.awaited);
  return awaited.length === 0
    ? `made ${planOf(event)}`
    : `made ${planOf(event)}, waiting for ${awaited.join(", ")}`;
}

function planLeftText(event: DurableEvent): string {
  const reason = text(event.data.reason);
  const left = `${taskOf(event)} left ${planOf(event)}`;
  return reason === null ? left : `${left}: ${reason.replaceAll("_", " ")}`;
}

function planStartedText(event: DurableEvent): string {
  const batch = text(event.data.batch);
  return batch === null
    ? `started ${planOf(event)} for one reviewer`
    : `started ${planOf(event)} as ${batch}`;
}

function batchCreatedText(event: DurableEvent): string {
  const members: unknown[] = Array.isArray(event.data.members)
    ? event.data.members
    : [];
  return members.length === 0
    ? `started ${batchOf(event)}`
    : `batched ${String(members.length)} proposals for review as ${batchOf(event)}`;
}

function approvedText(event: DurableEvent): string {
  const list: unknown[] = Array.isArray(event.data.tasks)
    ? event.data.tasks
    : [];
  const tasks = list.flatMap((task) => text(task) ?? []);
  const request = text(event.data.request) ?? "a request";
  return tasks.length === 0
    ? `approved ${request}`
    : `approved ${request} as ${tasks.join(", ")}`;
}

/** ` with batch rb-3` for an integration that a review batch's members made together, else nothing. */
function withBatch(event: DurableEvent): string {
  const batch = text(event.data.batch);
  return batch === null ? "" : ` with batch ${batch}`;
}

/** A direct change of the main agent says so, because the user's word in the conversation approved it instead of a review. */
function integrationText(event: DurableEvent): string {
  const done =
    event.revision === null
      ? `integration succeeded${withBatch(event)}`
      : `integration succeeded${withBatch(event)} as ${event.revision}`;
  if (text(event.data.kind) !== "direct") {
    return done;
  }
  const changeset = text(event.data.changeset);
  const change =
    changeset === null ? "a direct change" : `direct change ${changeset}`;
  return event.revision === null
    ? `integrated ${change} with the user's OK`
    : `integrated ${change} with the user's OK as ${event.revision}`;
}

/** A worker's agent name. */
/** What fold saw of a stalled worker, and whom it told. */
function stalledText(e: DurableEvent): string {
  const who = workerOf(e);
  const minutes = count(e.data.minutes);
  const time = minutes === null ? "" : ` for ${String(minutes)} min`;
  let saw: string;
  switch (e.data.reason) {
    case "long_call":
      saw =
        e.data.call === "command"
          ? `a command of ${who} that has run${time}`
          : `a call of ${who} that has run${time}`;
      break;
    case "stopped":
      saw = `${who} stopped without a report`;
      break;
    case "failed":
      saw = `${who} failed without a report`;
      break;
    default:
      saw = `no activity from ${who}${time}`;
  }
  const told = Array.isArray(e.data.told)
    ? e.data.told.filter((name): name is string => typeof name === "string")
    : [];
  return told.length === 0
    ? `saw ${saw}; no agent can act, so it waits for a person`
    : `saw ${saw} and told ${told.join(", ")}`;
}

function workerOf(event: DurableEvent): string {
  return text(event.data.agent) ?? "a worker";
}

function bindRefusedText(event: DurableEvent): string {
  const agent = text(event.data.agent);
  const worker = text(event.data.worker);
  const from =
    worker === null ? "a worker's process" : `a process of ${worker}`;
  return agent === null
    ? `refused a session from ${from}`
    : `refused a session as ${agent} from ${from}`;
}

/** Stored events keep the role value they were written with, and `task_coder` there is the task worker role. */
const STORED_ROLES: ReadonlyMap<string, string> = new Map([
  ["task_coder", "task_worker"],
]);

/** A role with spaces, such as `task worker`. */
function roleText(role: string): string {
  return (STORED_ROLES.get(role) ?? role).replaceAll("_", " ");
}

/** The worker a queued start is for: the name its starter gave, else its role. */
function queuedWorkerOf(event: DurableEvent): string {
  const name = text(event.data.name);
  if (name !== null) {
    return name;
  }
  const role = text(event.data.role);
  return role === null ? "a worker" : `a ${roleText(role)}`;
}

function startQueuedText(event: DurableEvent): string {
  const position = count(event.data.position);
  const where = position === null ? "" : ` at place ${String(position)}`;
  return `queued the start of ${queuedWorkerOf(event)}${where}`;
}

const QUEUE_DROP_REASONS: ReadonlyMap<string, string> = new Map([
  ["task_claimed", "another worker claimed its task"],
  ["task_done", "its task is Done"],
  ["task_archived", "its task was archived"],
  ["proposal_ended", "its proposal ended"],
  ["cancelled", "its start no longer applies"],
]);

function queuedStartDroppedText(event: DurableEvent): string {
  const reason = text(event.data.reason);
  const why = reason === null ? undefined : QUEUE_DROP_REASONS.get(reason);
  const tail = why === undefined ? "" : `: ${why}`;
  return `dropped the queued start of ${queuedWorkerOf(event)}${tail}`;
}

function startedText(event: DurableEvent): string {
  const worker = workerOf(event);
  if (event.data.resumed === true) {
    return `resumed ${worker}`;
  }
  const role = text(event.data.role);
  return role === null
    ? `started ${worker}`
    : `started ${worker} as ${roleText(role)}`;
}

/** A task worker handed its proposal again, or a reviewer a new version of a proposal it reviews: `resumed` is false when its session was gone and it started in a new one. */
function resumedText(event: DurableEvent): string {
  const worker = workerOf(event);
  if (event.data.reason === "session_lost") {
    return `restarted ${worker} in a new session`;
  }
  if (event.data.reason === "new_version") {
    const version = count(event.data.version);
    const which =
      version === null
        ? `a new version of ${proposalOf(event)}`
        : `v${String(version)} of ${proposalOf(event)}`;
    return event.data.resumed === false
      ? `restarted ${worker} in a new session to review ${which}`
      : `resumed ${worker} to review ${which}`;
  }
  if (event.data.reason === "sent_back") {
    return `resumed ${worker} for the send-back of ${taskOf(event)}`;
  }
  const proposal = proposalOf(event);
  const why =
    event.data.reason === "conflict"
      ? `the conflict on ${proposal}`
      : event.data.reason === "checks"
        ? event.data.stage === "proposal"
          ? `the failed checks of ${taskOf(event)}`
          : `the failed integration checks of ${proposal}`
        : `changes to ${proposal}`;
  return event.data.resumed === false
    ? `restarted ${worker} in a new session for ${why}`
    : `resumed ${worker} for ${why}`;
}

/** The number of files a stash event names, as words. */
function filesText(event: DurableEvent): string {
  const files = count(event.data.file_count);
  if (files === null) {
    return "changes";
  }
  return files === 1 ? "1 file" : `${String(files)} files`;
}

/** `1 file` or `3 files` of a count, `the files` without one. */
function filesOf(value: unknown): string {
  const files = count(value);
  if (files === null) return "the files";
  return files === 1 ? "1 file" : `${String(files)} files`;
}

function fixed(line: string): (event: DurableEvent) => string {
  return () => line;
}

function versioned(event: DurableEvent): string {
  const version = count(event.data.version);
  return version === null
    ? proposalOf(event)
    : `${proposalOf(event)} v${String(version)}`;
}

function verdictText(event: DurableEvent): string {
  const proposal = versioned(event);
  switch (text(event.data.verdict)) {
    case "approve":
      return `approved ${proposal}`;
    case "request_changes":
      return `requested changes on ${proposal}`;
    case "reject":
      return `rejected ${proposal}`;
    default:
      return `commented on ${proposal}`;
  }
}

/** Only an approval reads in the full text colour; a refusal and a comment keep the muted line. */
function verdictLook(event: DurableEvent): Look {
  switch (text(event.data.verdict)) {
    case "approve":
      return { icon: Check, emphasis: true };
    case "request_changes":
    case "reject":
      return { icon: X, emphasis: false };
    default:
      return { icon: MessageSquare, emphasis: false };
  }
}

/** A move to an earlier board column reads "back to", the way a task returns from Review to In progress. */
function statusText(event: DurableEvent): string {
  const order = (value: unknown) =>
    COLUMNS.findIndex((column) => column.status === value);
  const to = order(event.data.to);
  const column = COLUMNS[to];
  if (column === undefined) {
    return `${taskOf(event)} changed status`;
  }
  const verb = order(event.data.from) > to ? "back to" : "moved to";
  return `${taskOf(event)} ${verb} ${column.name}`;
}

function isReview(event: DurableEvent): boolean {
  return text(event.data.kind) === "review";
}

/** One entry for every stored event type of the generated schema; the type makes a missing entry a compile error. */
const SPECS: Record<EventType, Spec> = {
  "agent.registered": { icon: Bot, text: fixed("registered as an agent") },
  "worker.registered": { icon: Bot, text: fixed("registered as a worker") },
  "session.started": { icon: Play, text: fixed("started a session") },
  "session.ended": { icon: Play, text: fixed("ended a session") },
  "session.bind_refused": { icon: TriangleAlert, text: bindRefusedText },
  "agent.tag_added": { icon: Tag, text: fixed("added an agent tag") },
  "agent.tag_removed": { icon: Tag, text: fixed("removed an agent tag") },
  "goal.drafted": {
    icon: FilePen,
    text: (e) => `drafted ${subjectOf(e, "goal")}`,
  },
  "goal.submitted": {
    icon: ClipboardCheck,
    text: (e) => `submitted ${subjectOf(e, "goal")} for approval`,
  },
  "goal.decided": {
    icon: ClipboardCheck,
    text: (e) => {
      const goal = subjectOf(e, "goal");
      switch (e.data.action) {
        case "approve":
          return `approved ${goal}`;
        case "return":
          return `returned ${goal} for changes`;
        default:
          return `reviewed ${goal}`;
      }
    },
    look: (e) =>
      e.data.action === "approve"
        ? { icon: Check, emphasis: true }
        : { icon: ClipboardCheck, emphasis: false },
  },
  "goal.delegation_granted": {
    icon: Check,
    text: (e) => `granted the delegation of ${subjectOf(e, "goal")}`,
  },
  "goal.delegation_revoked": {
    icon: X,
    text: (e) => `withdrew the delegation of ${subjectOf(e, "goal")}`,
  },
  "goal.paused": {
    icon: Pause,
    text: (e) => `paused ${subjectOf(e, "goal")}`,
  },
  "goal.resumed": {
    icon: Play,
    text: (e) => `resumed ${subjectOf(e, "goal")}`,
  },
  "goal.cancelled": {
    icon: X,
    text: (e) => `cancelled ${subjectOf(e, "goal")}`,
  },
  "goal.verification_needed": {
    icon: ClipboardCheck,
    text: (e) => `requested verification for ${subjectOf(e, "goal")}`,
  },
  "goal.evidence_linked": {
    icon: ClipboardCheck,
    text: (e) => `recorded evidence for ${subjectOf(e, "goal")}`,
  },
  "goal.achieved": {
    icon: Check,
    text: (e) => `verified ${subjectOf(e, "goal")}`,
  },
  "goal.regression_reported": {
    icon: TriangleAlert,
    text: (e) => `reported a regression in ${subjectOf(e, "goal")}`,
  },
  "milestone.verified": {
    icon: Check,
    text: (e) =>
      `verified ${text(e.data.milestone) ?? "a milestone"} of ${subjectOf(e, "goal")}`,
  },
  "plan.staged": {
    icon: ListChecks,
    text: (e) => `submitted ${subjectOf(e, "plan")} for plan review`,
  },
  "plan.decided": {
    icon: ClipboardCheck,
    text: (e) => {
      const plan = subjectOf(e, "plan");
      switch (e.data.action) {
        case "approve_and_publish":
          return `approved and published ${plan}`;
        case "request_changes":
          return `requested changes to ${plan}`;
        case "terminal_consent":
          return `published ${plan} with terminal consent`;
        case "delegated":
          return `published ${plan} under the goal's delegation`;
        default:
          return `reviewed ${plan}`;
      }
    },
    look: (e) =>
      e.data.action === "approve_and_publish"
        ? { icon: Check, emphasis: true }
        : { icon: ClipboardCheck, emphasis: false },
  },
  "milestone.task_transferred": {
    icon: Milestone,
    text: (e) =>
      `moved ${taskOf(e)} to ${text(e.data.milestone) ?? "a milestone"}`,
  },
  "milestone.plan_published": {
    icon: Milestone,
    text: (e) =>
      `published ${subjectOf(e, "plan")} for ${text(e.data.milestone) ?? "a milestone"}`,
  },
  "task.created": {
    icon: CircleDot,
    text: (e) => `created ${taskOf(e)}`,
  },
  "task.updated": {
    icon: FilePen,
    text: (e) => `updated ${taskOf(e)}`,
  },
  "task.deleted": {
    icon: X,
    text: (e) => `deleted ${taskOf(e)}`,
  },
  "task.archived": {
    icon: X,
    text: (e) => `archived ${taskOf(e)}`,
  },
  "task.completed": {
    icon: CircleCheck,
    text: (e) => `${taskOf(e)} is Done`,
  },
  "task.reopened": {
    icon: Undo2,
    text: (e) => `reopened ${taskOf(e)}`,
  },
  "task.status_changed": { icon: Undo2, text: statusText },
  "task.reported": {
    icon: ClipboardCheck,
    text: (e) => `reported ${taskOf(e)} finished for a lead check`,
  },
  "task.sent_back": {
    icon: Undo2,
    text: (e) => `sent ${taskOf(e)} back to its task worker`,
  },
  "flow_test.recorded": {
    icon: ClipboardCheck,
    text: (e) => {
      if (e.data.result === "passed") {
        return `recorded a passed flow test of ${taskOf(e)}`;
      }
      if (e.data.result === "failed") {
        return `recorded a failed flow test of ${taskOf(e)}`;
      }
      return `recorded a flow test of ${taskOf(e)}`;
    },
  },
  "task.blocked_changed": {
    icon: Hand,
    text: (e) =>
      e.data.blocked === true
        ? `${taskOf(e)} is blocked`
        : `${taskOf(e)} is unblocked`,
  },
  "task.human_review_set": {
    icon: Hand,
    text: (e) => `${taskOf(e)} waits for a human review`,
  },
  "task.human_review_cleared": {
    icon: Check,
    text: (e) => `${taskOf(e)} no longer waits for a human review`,
  },
  "task.hold_set": {
    icon: Hand,
    text: (e) => `put ${taskOf(e)} on hold`,
  },
  "task.hold_cleared": {
    icon: Check,
    text: (e) => `took ${taskOf(e)} off hold`,
  },
  "label.created": { icon: Tag, text: fixed("created a label") },
  "dependency.added": {
    icon: ListChecks,
    text: (e) => {
      const needs = text(e.data.needs);
      return needs === null
        ? `added a dependency${on(e)}`
        : `${taskOf(e)} needs ${needs}`;
    },
  },
  "dependency.removed": {
    icon: ListChecks,
    text: (e) => {
      const needs = text(e.data.needs);
      return needs === null
        ? `removed a dependency${on(e)}`
        : `${taskOf(e)} no longer needs ${needs}`;
    },
  },
  "checklist.created": {
    icon: ListChecks,
    text: (e) => `added a checklist${on(e)}`,
  },
  "checklist.item_added": {
    icon: ListChecks,
    text: (e) => `added a checklist item${on(e)}`,
  },
  "checklist.item_updated": {
    icon: ListChecks,
    text: (e) => `changed a checklist item${on(e)}`,
  },
  "checklist.item_done": {
    icon: Check,
    text: (e) => `finished a checklist item${on(e)}`,
  },
  "checklist.item_removed": {
    icon: ListChecks,
    text: (e) => `removed a checklist item${on(e)}`,
  },
  "claim.acquired": {
    icon: Hand,
    text: (e) =>
      isReview(e)
        ? `claimed the review of ${proposalOf(e)}`
        : `claimed ${taskOf(e)}`,
  },
  "claim.released": {
    icon: Hand,
    text: (e) =>
      isReview(e)
        ? `released the review of ${proposalOf(e)}`
        : `released ${taskOf(e)}`,
  },
  "claim.taken_over": {
    icon: Hand,
    text: (e) =>
      isReview(e)
        ? `took over the review of ${proposalOf(e)}`
        : `took over ${taskOf(e)}`,
  },
  "claim.stale": {
    icon: TriangleAlert,
    text: (e) => `the claim on ${taskOf(e)} is stale`,
  },
  "workspace.created": {
    icon: FilePen,
    text: (e) =>
      isReview(e)
        ? `checked out ${versioned(e)} in ${workspaceOf(e)}`
        : `created ${workspaceOf(e)}${on(e)}`,
  },
  "workspace.adopted": {
    icon: FilePen,
    text: (e) => `adopted ${workspaceOf(e)}${on(e)}`,
  },
  "workspace.abandoned": {
    icon: X,
    text: (e) => `abandoned ${workspaceOf(e)}${on(e)}`,
  },
  "workspace.archived": {
    icon: X,
    text: (e) => `archived ${workspaceOf(e)}${on(e)}`,
  },
  "workspace.synced": {
    icon: FilePen,
    text: (e) => `synced ${workspaceOf(e)} to main`,
  },
  "workspace.missing": {
    icon: TriangleAlert,
    text: (e) => `${workspaceOf(e)} is missing`,
  },
  "workspace.recovered": {
    icon: FilePen,
    text: (e) => `${workspaceOf(e)} is back`,
  },
  "workspace.watch_degraded": {
    icon: TriangleAlert,
    text: (e) => `${workspaceOf(e)} refreshes on a periodic scan`,
  },
  "workspace.watch_restored": {
    icon: FilePen,
    text: (e) => `${workspaceOf(e)} refreshes on file changes again`,
  },
  "checkpoint.recorded": {
    icon: Bookmark,
    text: (e) => {
      const checkpoint = text(e.data.checkpoint) ?? "a checkpoint";
      return text(e.data.kind) === "auto"
        ? `auto checkpoint ${checkpoint}${on(e)}`
        : `recorded ${checkpoint}${on(e)}`;
    },
  },
  "checkpoint.restored": {
    icon: Undo2,
    text: (e) => {
      const checkpoint = text(e.data.checkpoint);
      return `restored ${checkpoint ?? "a checkpoint"} in ${workspaceOf(e)}`;
    },
  },
  "checkpoint.pruned": {
    icon: Bookmark,
    text: (e) => {
      const checkpoint = text(e.data.checkpoint) ?? "a checkpoint";
      return e.workspace === null
        ? `pruned ${checkpoint}`
        : `pruned ${checkpoint} in ${e.workspace}`;
    },
  },
  "changeset.recorded": {
    icon: GitCommitHorizontal,
    text: (e) => {
      const changeset = text(e.data.changeset);
      return `recorded ${changeset ?? "a changeset"}${on(e)}`;
    },
  },
  "proposal.opened": {
    icon: GitPullRequest,
    text: (e) =>
      e.task === null
        ? `opened ${versioned(e)}`
        : `opened ${versioned(e)} for ${e.task}`,
  },
  "proposal.version_added": {
    icon: GitPullRequest,
    text: (e) => {
      const version = count(e.data.version);
      return version === null
        ? `added a version to ${proposalOf(e)}`
        : `added v${String(version)} to ${proposalOf(e)}`;
    },
  },
  "proposal.human_edited": {
    icon: Pencil,
    text: (e) => {
      const version = count(e.data.version);
      return version === null
        ? `edited ${proposalOf(e)}`
        : `edited ${proposalOf(e)} as v${String(version)}`;
    },
  },
  "proposal.reviewer_fixed": {
    icon: Pencil,
    text: (e) => {
      const version = count(e.data.version);
      return version === null
        ? `fixed ${proposalOf(e)} in review`
        : `fixed ${proposalOf(e)} in review as v${String(version)}`;
    },
  },
  "proposal.review_fix_pending": {
    icon: Hourglass,
    text: (e) => {
      const version = count(e.data.version);
      return version === null
        ? `holds a review fix of ${proposalOf(e)} until the author's turn ends`
        : `holds a review fix of v${String(version)} of ${proposalOf(e)} until the author's turn ends`;
    },
  },
  "proposal.review_fix_dropped": {
    icon: Undo2,
    text: (e) => {
      const version = count(e.data.version);
      const fix =
        version === null
          ? `a review fix of ${proposalOf(e)}`
          : `a review fix of v${String(version)} of ${proposalOf(e)}`;
      return e.data.reason === "new_version"
        ? `dropped ${fix}: the author sent a new version first`
        : `dropped ${fix}`;
    },
  },
  "proposal.lane_refresh_ended": {
    icon: Undo2,
    text: (e) => {
      const version = count(e.data.version);
      return version === null
        ? `ended the lane refresh hold of ${proposalOf(e)}`
        : `ended the lane refresh hold of v${String(version)} of ${proposalOf(e)}`;
    },
  },
  "proposal.review_again_requested": {
    icon: RotateCcw,
    text: (e) => {
      const version = count(e.data.version);
      return version === null
        ? `sent ${proposalOf(e)} for review again`
        : `sent v${String(version)} of ${proposalOf(e)} for review again`;
    },
  },
  "proposal.author_changed": {
    icon: GitPullRequest,
    text: (e) => {
      const from = text(e.data.from);
      return from === null
        ? `took over ${proposalOf(e)}`
        : `took over ${proposalOf(e)} from ${from}`;
    },
  },
  "proposal.closed": {
    icon: X,
    text: (e) => `closed ${proposalOf(e)}`,
  },
  "proposal.integrated": {
    icon: GitMerge,
    text: (e) =>
      e.revision === null
        ? `integrated ${proposalOf(e)} into main${withBatch(e)}`
        : `integrated ${proposalOf(e)} into main${withBatch(e)} as ${e.revision}`,
    emphasis: true,
  },
  "review.submitted": { icon: Check, text: verdictText, look: verdictLook },
  "review.comment_added": {
    icon: MessageSquare,
    text: (e) => `commented on ${proposalOf(e)}`,
  },
  "review.batch_created": { icon: ListChecks, text: batchCreatedText },
  "review.scope_chosen": {
    icon: ListChecks,
    text: (e) => {
      const scope = text(e.data.scope);
      const version = count(e.data.version);
      const of =
        version === null
          ? proposalOf(e)
          : `${proposalOf(e)} v${String(version)}`;
      return scope === null
        ? `chose the review scope of ${of}`
        : `chose a ${scope} review of ${of}`;
    },
  },
  "review.batch_submitted": {
    icon: Check,
    text: (e) => `reviewed ${batchOf(e)}`,
  },
  "review.batch_closed": {
    icon: X,
    text: (e) => `closed ${batchOf(e)}`,
  },
  "integration.succeeded": {
    icon: GitMerge,
    text: integrationText,
    emphasis: true,
  },
  "integration.conflicted": {
    icon: TriangleAlert,
    text: (e) => `integration of ${proposalOf(e)} conflicted`,
  },
  "integration.refused": {
    icon: TriangleAlert,
    text: (e) => `integration of ${proposalOf(e)} was refused`,
  },
  "main.advanced": {
    icon: Milestone,
    text: (e) =>
      e.revision === null ? "main advanced" : `main advanced to ${e.revision}`,
    emphasis: true,
  },
  "remote.pushed": { icon: Upload, text: fixed("pushed main to the remote") },
  "remote.push_failed": {
    icon: TriangleAlert,
    text: fixed("push to the remote failed"),
  },
  "remote.pulled": { icon: Upload, text: fixed("pulled from the remote") },
  "remote.pull_conflicted": {
    icon: TriangleAlert,
    text: fixed("pull from the remote conflicted"),
  },
  "git.commit_failed": {
    icon: TriangleAlert,
    text: (e) =>
      e.revision === null
        ? "writing the Git commit failed"
        : `writing the Git commit of ${e.revision} failed`,
  },
  "git.committed": {
    icon: GitCommitHorizontal,
    text: (e) =>
      e.revision === null
        ? "wrote a Git commit"
        : `wrote the Git commit of ${e.revision}`,
  },
  "git.outside_commits": {
    icon: TriangleAlert,
    text: fixed("the Git branch has commits fold did not write"),
  },
  "git.uncommitted_changes": {
    icon: TriangleAlert,
    text: (e) => {
      if (e.data.staged === true) {
        return "the Git index holds a staged change on a file main changed; run `git restore --staged` on it";
      }
      const held = heldText(e.data.held, e.data.held_count);
      return held === null
        ? "the project folder has changes that are not recorded; run `fld record`"
        : `the project folder waits on your changes to ${held} that are not recorded; run \`fld record\`, or take them back`;
    },
  },
  "git.sync_enabled": {
    icon: GitCommitHorizontal,
    text: fixed("turned Git sync on: every revision gets its Git commit"),
  },
  "git.head_moved": {
    icon: TriangleAlert,
    text: (e) => {
      const hint = marked(e.data.hint);
      return hint === null
        ? "the Git branch changed in a way fold did not make; the project folder waits"
        : `the Git branch changed in a way fold did not make; ${hint}`;
    },
  },
  "git.attention_cleared": {
    icon: GitCommitHorizontal,
    text: (e) =>
      e.data.kind === "outside_commits"
        ? "the Git branch has no commits fold did not write"
        : e.data.kind === "head_moved"
          ? "the Git branch is back where fold left it"
          : "the project folder follows main again",
  },
  "message.sent": {
    icon: MessageSquare,
    text: (e) => {
      const message = text(e.data.message);
      return `sent ${message ?? "a message"}${on(e)}`;
    },
  },
  "message.acknowledged": {
    icon: Check,
    text: (e) => {
      const list: unknown[] = Array.isArray(e.data.ids) ? e.data.ids : [];
      const ids = list.flatMap((id) => text(id) ?? []);
      // A human acknowledges by opening or answering a thread, which the Messages screen calls reading it.
      const verb = isHumanName(e.actor) ? "read" : "acknowledged";
      if (ids.length > 1) {
        return `${verb} ${String(ids.length)} messages`;
      }
      return `${verb} ${ids[0] ?? "a message"}`;
    },
  },
  "message.ask_closed": {
    icon: Check,
    text: (e) => {
      const message = text(e.data.message) ?? "an ask";
      return e.data.reason === "dismissed"
        ? `marked ${message} answered`
        : `recorded that ${message} was answered elsewhere`;
    },
  },
  "message.ask_reopened": {
    icon: Undo2,
    text: (e) => `reopened ${text(e.data.message) ?? "an ask"}`,
  },
  "request.created": {
    icon: MessageSquare,
    text: (e) => `created ${requestOf(e)}`,
  },
  "request.claimed": {
    icon: Hand,
    text: (e) =>
      e.data.taken_over === true
        ? `took over ${requestOf(e)}`
        : `claimed ${requestOf(e)}`,
  },
  "request.released": {
    icon: Undo2,
    text: (e) => `released ${requestOf(e)}`,
  },
  "request.draft_submitted": {
    icon: FilePen,
    text: (e) => `drafted ${requestOf(e)}`,
  },
  "request.changes_requested": {
    icon: X,
    text: (e) => `requested changes on ${requestOf(e)}`,
  },
  "request.approved": { icon: Check, text: approvedText, emphasis: true },
  "request.closed": {
    icon: X,
    text: (e) => `closed ${requestOf(e)}`,
  },
  "request.escalated": {
    icon: MessageSquare,
    text: (e) => `escalated ${requestOf(e)}`,
  },
  "area.defined": {
    icon: Tag,
    text: (e) => {
      const area = text(e.data.area) ?? "an area";
      const label = text(e.data.label);
      return label === null
        ? `defined ${area}`
        : `defined ${area} over label ${label}`;
    },
  },
  "area.updated": {
    icon: Tag,
    text: (e) => `changed the profile of ${text(e.data.area) ?? "an area"}`,
  },
  "workers.limits_changed": {
    icon: Bot,
    text: () => "changed the worker limits",
  },
  "project.paused": {
    icon: Pause,
    text: () => "paused every agent of the project",
  },
  "project.resumed": {
    icon: Play,
    text: () => "resumed the agents of the project",
  },
  "worker.started": { icon: Bot, text: startedText },
  "worker.route_bound": {
    icon: Bot,
    text: (event) => {
      const account = text(event.data.account);
      const runtime =
        event.data.runtime === "claude"
          ? "Claude Code"
          : text(event.data.runtime);
      const session =
        event.data.fresh_session === true ? " in a new session" : "";
      const binding = account === null ? "" : ` on ${account}`;
      return `launched ${workerOf(event)} with ${runtime ?? "a runtime"}${binding}${session}`;
    },
  },
  "worker.route_planned": {
    icon: Bot,
    text: (e) =>
      `pinned the current role settings to ${workerOf(e)} for its next start`,
  },
  "worker.stopped": { icon: Bot, text: (e) => `stopped ${workerOf(e)}` },
  "worker.failed": {
    icon: TriangleAlert,
    text: (e) => `${workerOf(e)} failed`,
  },
  "worker.refreshed": {
    icon: Bot,
    text: (e) => {
      if (e.data.requested === true) {
        return `started ${workerOf(e)} again in a new session`;
      }
      if (e.data.reason === "runtime_changed") {
        return `moved ${workerOf(e)} to a new session on its new runtime`;
      }
      return e.data.handoff === true
        ? `gave ${workerOf(e)} a fresh context with its hand-off note`
        : `gave ${workerOf(e)} a fresh context`;
    },
  },
  "worker.resumed": { icon: Bot, text: resumedText },
  "worker.permission_asked": {
    icon: Hand,
    text: (e) => {
      const tool = text(e.data.tool);
      return tool === null
        ? `${workerOf(e)} asked to use a tool`
        : `${workerOf(e)} asked to use ${tool}`;
    },
  },
  "worker.permission_answered": {
    icon: Hand,
    text: (e) => {
      const verb = e.data.behavior === "deny" ? "denied" : "allowed";
      const tool = text(e.data.tool) ?? "a tool";
      return `${verb} ${tool} for ${workerOf(e)}`;
    },
  },
  "human_change.recorded": {
    icon: GitMerge,
    emphasis: true,
    text: (e) =>
      e.revision === null
        ? "recorded a change of the project folder"
        : `recorded a change of the project folder as ${e.revision}`,
  },
  "human_change.conflicted": {
    icon: TriangleAlert,
    text: fixed(
      "recorded a change of the project folder that conflicts with main; main did not move",
    ),
  },
  "human_change.resolved": {
    icon: GitMerge,
    text: (e) =>
      e.revision === null
        ? "resolved the change of the project folder"
        : `resolved the change of the project folder in ${e.revision}`,
  },
  "human_change.withdrawn": {
    icon: Undo2,
    text: (e) => {
      const line =
        "took back the change of the project folder that waited for the main agent";
      const command =
        e.data.reset === true
          ? " with fld reset"
          : e.data.restore === true
            ? " with fld restore"
            : "";
      // Only a reset closes the main agent's merge workspace, and only when the main agent had opened one.
      const closed =
        e.data.workspace_abandoned === true
          ? ", and closed its merge workspace"
          : "";
      return `${line}${command}${closed}`;
    },
  },
  "stash.pushed": {
    icon: Archive,
    text: (e) => `stashed ${filesText(e)} of the project folder`,
  },
  "stash.applied": {
    icon: ArchiveRestore,
    text: (e) => `unstashed ${filesText(e)} into the project folder`,
  },
  "stash.conflicted": {
    icon: TriangleAlert,
    text: (e) => {
      const paths = heldText(e.data.conflicted, e.data.conflicted_count);
      return paths === null
        ? "unstashed changes that conflict with the project folder; the entry stays"
        : `unstashed changes that conflict with the project folder in ${paths}; the entry stays`;
    },
  },
  "stash.dropped": {
    icon: Check,
    text: (e) => {
      // fold drops the entry itself when a Git commit put the markers on main, and names the task that fixes them.
      const task = text(e.data.task);
      return task === null
        ? "fixed the conflict of the unstash; the stash entry is dropped"
        : `recorded the conflict of the unstash on main; ${task} fixes it`;
    },
  },
  "stash.discarded": {
    icon: Trash2,
    text: (e) => {
      const stash = text(e.data.stash);
      if (stash !== null) {
        return `dropped ${stash} with ${filesText(e)} from the stash`;
      }
      const dropped = count(e.data.dropped);
      return dropped === null
        ? "dropped entries of the stash"
        : dropped === 1
          ? "dropped 1 entry of the stash"
          : `dropped ${String(dropped)} entries of the stash`;
    },
  },
  "checks.started": {
    icon: ListChecks,
    text: (e) => `started the checks of ${taskOf(e)}`,
  },
  "checks.finished": {
    icon: ListChecks,
    text: checksFinishedText,
  },
  "checks.flaky": {
    icon: ListChecks,
    text: (e) => `marked failed checks of ${taskOf(e)} as flaky`,
  },
  "checks.repeated_failure": {
    icon: TriangleAlert,
    text: (e) => {
      const times = count(e.data.count);
      const repeat = times === null ? "again" : `${String(times)} times`;
      return `saw the checks of ${taskOf(e)} fail the same way ${repeat} and refuses another run of the same files`;
    },
  },
  "integration.queued": {
    icon: ListChecks,
    text: (e) => `queued the integration of ${queuedOf(e)}`,
  },
  "integration.unqueued": {
    icon: ListChecks,
    text: (e) => `took the integration of ${queuedOf(e)} out of the queue`,
  },
  "integration.held": {
    icon: TriangleAlert,
    text: (e) =>
      e.revision === null
        ? "held the integrations: fold-checks.toml on main is not valid"
        : `held the integrations: fold-checks.toml on ${e.revision} is not valid`,
  },
  "setup.preflight_finished": {
    icon: Wrench,
    text: (e) => {
      const on = e.revision ?? "main";
      return text(e.data.result) === "no_setup"
        ? `found no setup in fold-checks.toml on ${on}`
        : `ran the setup of fold-checks.toml on ${on}: ${text(e.data.result) ?? "ended"}`;
    },
  },
  "setup.preflight_overridden": {
    icon: Wrench,
    text: (e) =>
      `let task workers start despite the failed setup on ${e.revision ?? "main"}`,
  },
  "checks.dir_cleaned": {
    icon: Wrench,
    text: (e) => {
      const unreadable = count(e.data.unreadable) ?? 0;
      const removed = `cleaned the check folder: ${String(count(e.data.count) ?? 0)} removed`;
      return unreadable > 0
        ? `${removed}, ${String(unreadable)} unreadable`
        : removed;
    },
  },
  "worker.model_unreachable": {
    icon: TriangleAlert,
    text: (e) => `${workerOf(e)} cannot reach the model`,
  },
  "worker.stalled": { icon: Hand, text: stalledText },
  "worker.repeating": {
    icon: Hand,
    text: (e) => {
      const tool = text(e.data.tool);
      const call = tool === null ? "a refused call" : `a refused ${tool} call`;
      const times = count(e.data.count);
      const repeat = times === null ? "" : ` ${String(times)} times`;
      return `saw ${workerOf(e)} repeat ${call}${repeat} and told its lead`;
    },
  },
  "claim.needs_person": {
    icon: TriangleAlert,
    text: (e) =>
      isReview(e)
        ? `the stale review claim on ${proposalOf(e)} waits for a person`
        : `the stale claim on ${taskOf(e)} waits for a person`,
  },
  "claim.renewed": {
    icon: Check,
    text: (e) => `${workerOf(e)} renewed its stale claim on ${taskOf(e)}`,
  },
  "worker.parked": {
    icon: Pause,
    text: (e) => `parked ${workerOf(e)} to wait for its go`,
  },
  "worker.start_queued": { icon: ListChecks, text: startQueuedText },
  "worker.queued_start_dropped": { icon: X, text: queuedStartDroppedText },
  "review.plan_created": { icon: Hourglass, text: planCreatedText },
  "review.plan_changed": {
    icon: Hourglass,
    text: (e) => `changed ${planOf(e)}`,
  },
  "review.plan_joined": {
    icon: ListChecks,
    text: (e) => `${proposalOf(e)} joined ${planOf(e)}`,
  },
  "review.plan_left": { icon: X, text: planLeftText },
  "review.plan_wait_ended": {
    icon: Hourglass,
    text: (e) => `the wait of ${planOf(e)} ended`,
  },
  "review.plan_started": { icon: Play, text: planStartedText },
  "review.plan_ended": { icon: X, text: (e) => `ended ${planOf(e)}` },
  "review.batch_integrated": {
    icon: GitMerge,
    text: batchIntegratedText,
    emphasis: true,
  },
  "review.batch_waiting": {
    icon: Hourglass,
    text: (e) => `${batchOf(e)} waits for a verdict on ${proposalOf(e)}`,
  },
  "review.batch_wait_ended": {
    icon: Hourglass,
    text: (e) => {
      const left = idsOf(e.data.left);
      return left.length === 0
        ? `the wait of ${batchOf(e)} ended`
        : `the wait of ${batchOf(e)} ended; ${left.join(", ")} left its turn`;
    },
  },
  "notify.target_changed": {
    icon: Bell,
    text: notifyTargetText,
    look: notifyTargetLook,
  },
  "review.batch_ready": {
    icon: GitMerge,
    text: (e) => {
      const members = idsOf(e.data.members);
      return members.length === 0
        ? `${batchOf(e)} is ready to integrate`
        : `${batchOf(e)} is ready: ${members.join(", ")} integrate together`;
    },
  },
  "folder.agent_changed": {
    icon: Bot,
    text: (e) => {
      const paths = heldText(e.data.paths, e.data.path_count);
      const agents = Array.isArray(e.data.agents)
        ? e.data.agents
            .filter((agent): agent is string => typeof agent === "string")
            .map(codeData)
        : [];
      const who = agents.length === 0 ? "an agent" : agents.join(", ");
      return paths === null
        ? `found files of the project folder that changed while ${who} worked`
        : `found ${paths} of the project folder changed while ${who} worked`;
    },
  },
  "folder.agent_change_cleared": {
    icon: Check,
    text: (e) => {
      const files = filesOf(e.data.path_count);
      switch (e.data.how) {
        case "restored":
          return `put ${files} that an agent changed aside in the stash`;
        case "ignored":
          return `took ${files} that an agent changed as the human's own`;
        case "recorded":
          return `recorded ${files} that an agent changed`;
        default:
          return `saw ${files} that an agent changed hold main's version again`;
      }
    },
  },
  "shared.changed": {
    icon: Link2,
    text: (e) => {
      const paths = heldText(e.data.paths, e.data.path_count);
      const agent =
        typeof e.data.agent === "string" ? codeData(e.data.agent) : "an agent";
      return paths === null
        ? `found shared files that changed while ${agent} worked`
        : `found ${paths} of the shared files changed while ${agent} worked`;
    },
  },
  "shared.changes_dismissed": {
    icon: Check,
    text: () => "dismissed the changes of shared files",
  },
  "shared.paths_changed": {
    icon: Link2,
    text: (e) => {
      const added = heldText(e.data.added, undefined);
      const removed = heldText(e.data.removed, undefined);
      const parts = [
        added === null ? null : `shared ${added} with workers, read-only`,
        removed === null ? null : `stopped sharing ${removed}`,
      ].filter((part): part is string => part !== null);
      return parts.length === 0
        ? "changed the shared paths"
        : parts.join(", and ");
    },
  },
  "shared.file_changed": {
    icon: Link2,
    text: (e) => {
      const path = text(e.data.path);
      return path === null
        ? "changed a shared file"
        : `changed the shared file ${path}`;
    },
  },
  "workers.account_changed": { icon: Bot, text: accountChangedText },
  "workers.roles_changed": {
    icon: Bot,
    text: () => "changed the runtime, model or effort for new assignments",
  },
  "experiment.started": {
    icon: Bot,
    text: (e) => {
      const id = text(e.data.experiment) ?? "an experiment";
      const variable = text(e.data.variable);
      const role = text(e.data.role);
      return variable && role
        ? `started ${id} on the ${variable.replace("_", " ")} of ${role.replace("_", " ")}s`
        : `started ${id}`;
    },
  },
  "experiment.decided": {
    icon: Bot,
    text: (e) => {
      const id = text(e.data.experiment) ?? "an experiment";
      const decision = text(e.data.decision);
      return decision === "adopt"
        ? `decided to adopt the treatment of ${id}`
        : decision === "reject"
          ? `decided to reject the treatment of ${id}`
          : `decided ${id}`;
    },
  },
  "knowledge.recorded": {
    icon: Bot,
    text: (e) => {
      const id = text(e.data.entry);
      const rule = e.data.kind === "rule";
      if (id === null) {
        return rule ? "proposed a project rule" : "recorded an observation";
      }
      return rule
        ? `proposed the project rule ${id}`
        : `recorded the observation ${id}`;
    },
  },
  "knowledge.decided": {
    icon: Bot,
    text: (e) => {
      const id = text(e.data.entry) ?? "an entry";
      const by = text(e.data.superseded_by);
      switch (e.data.action) {
        case "verify":
          return `verified ${id}`;
        case "reject":
          return `rejected ${id}`;
        case "retire":
          return `retired ${id}`;
        case "supersede":
          return by ? `superseded ${id} with ${by}` : `superseded ${id}`;
        default:
          return `decided ${id}`;
      }
    },
  },
  "knowledge.switched": {
    icon: Bot,
    text: (e) =>
      e.data.enabled === true
        ? "turned knowledge on for the agents"
        : "turned knowledge off for the agents",
  },
  "team_mode.changed": {
    icon: Bot,
    text: (e) =>
      e.data.mode === "compact"
        ? "turned on the compact team: the main agent may start task workers"
        : e.data.mode === "standard"
          ? "chose the standard team: area leads start task workers"
          : "changed the team mode",
  },
  "worker.waiting": { icon: Hourglass, text: waitingText },
  "worker.wait_ended": {
    icon: Play,
    text: (e) => `the turn of ${workerOf(e)} waits no more`,
  },
};

/** The line of a worker's turn that ended for a cause outside it, which fold runs again. */
function waitingText(e: DurableEvent): string {
  const what =
    e.data.reason === "usage_limit"
      ? `reached the ${limitWords(e.data.limit)}`
      : e.data.reason === "login"
        ? "had its login refused"
        : "could not reach the model";
  return `the turn of ${workerOf(e)} ${what}; fold runs it again`;
}

/** The line of a notice target's change. The data does not tell a person's add from an edit, so a person's line names the state the target is in. */
function notifyTargetText(event: DurableEvent): string {
  const id = text(event.data.target) ?? "";
  const name = text(event.data.name);
  const kind =
    event.data.host === true ? "host notice target" : "notice target";
  const target = [kind, id, name === null ? "" : `“${name}”`]
    .filter((part) => part !== "")
    .join(" ");
  switch (event.data.state) {
    case "removed":
      return `removed ${target}`;
    case "gone":
      return `turned off ${target}: its receiver is gone`;
    case "failing":
      return `turned off ${target} after its sends failed`;
    case "on":
      return event.actor === "fold"
        ? `turned ${target} on again`
        : `changed ${target}; it is on`;
    case "off":
      return `changed ${target}; it is off`;
    default:
      return `changed ${target}`;
  }
}

/** The account change names accounts only; a change that names none chose `default`, Claude Code's own login. */
function accountChangedText(event: DurableEvent): string {
  return `selected the project account ${text(event.data.new) ?? "default"}`;
}

function notifyTargetLook(event: DurableEvent): Look {
  const state = event.data.state;
  return {
    icon: state === "on" ? Bell : BellOff,
    emphasis: false,
  };
}

/** Every stored event type this build writes a line for. */
export const EVENT_TYPES = Object.keys(SPECS) as EventType[];

function isKnown(type: string): type is EventType {
  return Object.hasOwn(SPECS, type);
}

/** A type the daemon added after this build shows its name, because the daemon can be newer than the web build. */
export function eventLine(event: AnyEvent): EventLine {
  const { type } = event;
  if (!isKnown(type)) {
    return { icon: Activity, text: `event ${type}`, emphasis: false };
  }
  const spec = SPECS[type];
  const known = { ...event, type };
  const look = spec.look?.(known) ?? {
    icon: spec.icon,
    emphasis: spec.emphasis ?? false,
  };
  return { ...look, text: spec.text(known) };
}
