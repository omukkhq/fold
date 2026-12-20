import type { QueryClient, QueryKey } from "@tanstack/react-query";
import { MAIN_CHANGE } from "../api/diff";
import type { DurableEvent } from "../api/events";
import { keys } from "../api/keys";
import { refreshCheckRun } from "./checkOutput";
import { withEvent } from "./eventList";
import { deliveryReads, invalidateMissedReads } from "./missedFrames";
import { invalidateLive } from "./readLimit";
import {
  isRecord,
  liveWorkspaceOf,
  type EventEnvelope,
  type LiveWorkspace,
  type PresenceChanged,
  type StoredEvent,
  type WorkerOutput,
} from "./envelope";

const DOMAINS = new Set([
  "agent",
  "area",
  "worker",
  "workers",
  "session",
  "goal",
  "experiment",
  "team_mode",
  "knowledge",
  "plan",
  "milestone",
  "task",
  "label",
  "dependency",
  "checklist",
  "claim",
  "workspace",
  "checkpoint",
  "changeset",
  "proposal",
  "review",
  "integration",
  "flow_test",
  "main",
  "remote",
  "git",
  "message",
  "request",
  "project",
  "human_change",
  "stash",
  "checks",
  "notify",
  "folder",
  "shared",
  "setup",
]);

export function domainOf(type: string): string | null {
  const dot = type.indexOf(".");
  if (dot <= 0) {
    return null;
  }
  const domain = type.slice(0, dot);
  return DOMAINS.has(domain) ? domain : null;
}

interface CardPatch {
  status?: string;
  blocked?: boolean;
  /** The unfinished prerequisites at the moment the flag changed. */
  blocked_by?: string[];
}

/** The part of the board cache the patch rules read: columns by `status`, each with its cards and the count of every task of the status. */
interface BoardShape {
  columns: {
    status: string;
    cards: Record<string, unknown>[];
    total?: number;
  }[];
}

function isBoard(value: unknown): value is BoardShape {
  return (
    isRecord(value) &&
    Array.isArray(value.columns) &&
    value.columns.every(
      (column) =>
        isRecord(column) &&
        typeof column.status === "string" &&
        Array.isArray(column.cards) &&
        column.cards.every(isRecord),
    )
  );
}

/** Returns the board with the card patched and moved to the column of its new status, or null when the cache cannot place it. */
export function patchBoard(
  board: unknown,
  task: string,
  patch: CardPatch,
): BoardShape | null {
  if (!isBoard(board)) {
    return null;
  }
  const source = board.columns.find((column) =>
    column.cards.some((card) => card.task === task),
  );
  const card = source?.cards.find((c) => c.task === task);
  if (!source || !card) {
    return null;
  }
  const target =
    patch.status === undefined
      ? source
      : board.columns.find((column) => column.status === patch.status);
  if (!target) {
    return null;
  }
  const patched = { ...card, ...patch };
  const moved = target !== source;
  return {
    ...board,
    columns: board.columns.map((column) => {
      const cards = column.cards.filter((c) => c.task !== task);
      const next =
        column === target
          ? { ...column, cards: [...cards, patched] }
          : { ...column, cards };
      if (moved && typeof column.total === "number") {
        if (column === source) {
          return { ...next, total: column.total - 1 };
        }
        if (column === target) {
          return { ...next, total: column.total + 1 };
        }
      }
      return next;
    }),
  };
}

function isTaskIds(value: unknown): value is string[] {
  return Array.isArray(value) && value.every((v) => typeof v === "string");
}

function patchRecord(value: unknown, patch: CardPatch): unknown {
  return isRecord(value) ? { ...value, ...patch } : value;
}

/** Each record of `list` that names `task` takes the new status; null when none does. */
function withStatus(
  list: unknown,
  task: string,
  status: string,
): unknown[] | null {
  if (!Array.isArray(list)) {
    return null;
  }
  const records: unknown[] = list;
  const names = (v: unknown) => isRecord(v) && v.task === task;
  if (!records.some(names)) {
    return null;
  }
  return records.map((v) => (isRecord(v) && names(v) ? { ...v, status } : v));
}

/** Another task read names the task in its dependency edges and linked checklist items, each with the task's status. */
export function patchNamedStatus(
  read: unknown,
  task: string,
  status: string,
): unknown {
  if (!isRecord(read)) {
    return read;
  }
  const next: Record<string, unknown> = { ...read };
  let changed = false;
  const dependencies = withStatus(read.dependencies, task, status);
  if (dependencies !== null) {
    next.dependencies = dependencies;
    changed = true;
  }
  if (Array.isArray(read.checklists)) {
    next.checklists = read.checklists.map((checklist: unknown) => {
      if (!isRecord(checklist)) {
        return checklist;
      }
      const items = withStatus(checklist.items, task, status);
      if (items === null) {
        return checklist;
      }
      changed = true;
      return { ...checklist, items };
    });
  }
  return changed ? next : read;
}

function patchOtherReads(
  queryClient: QueryClient,
  slug: string,
  task: string,
  status: string,
): void {
  for (const query of queryClient
    .getQueryCache()
    .findAll({ queryKey: [slug, "task"] })) {
    if (query.queryKey[2] === task || query.state.data === undefined) {
      continue;
    }
    const next = patchNamedStatus(query.state.data, task, status);
    if (next !== query.state.data) {
      queryClient.setQueryData(query.queryKey, next);
    }
  }
}

function patchTask(
  queryClient: QueryClient,
  slug: string,
  event: StoredEvent,
  patch: CardPatch,
): void {
  if (event.task === null) {
    return;
  }
  const boardKey = keys.board(slug);
  const board = queryClient.getQueryState(boardKey);
  if (board !== undefined) {
    const next = patchBoard(board.data, event.task, patch);
    if (next) queryClient.setQueryData(boardKey, next);
    // A status patch clears the cache's stale flag but cannot supply work published during a gap or while the board was closed.
    if (!next || board.isInvalidated || board.fetchStatus === "fetching") {
      invalidateLive(queryClient, { queryKey: boardKey, exact: true });
    }
  }
  // A status or block frame has no ownership or Done-window boundary. Never patch a scoped board from the project board.
  const scopes = { queryKey: keys.boardScopes(slug), exact: false };
  if (queryClient.getQueryCache().find(scopes)) {
    invalidateLive(queryClient, scopes);
  }
  // A task read has no `blocked_by`: it lists the edges with their statuses.
  const taskPatch: CardPatch = {};
  if (patch.status !== undefined) taskPatch.status = patch.status;
  if (patch.blocked !== undefined) taskPatch.blocked = patch.blocked;
  queryClient.setQueryData(keys.task(slug, event.task), (old: unknown) =>
    patchRecord(old, taskPatch),
  );
  const { task } = event;
  queryClient.setQueryData(keys.taskList(slug), (old: unknown) =>
    Array.isArray(old)
      ? old.map((row: unknown) =>
          isRecord(row) && row.task === task
            ? patchRecord(row, taskPatch)
            : row,
        )
      : old,
  );
  if (patch.status !== undefined) {
    patchOtherReads(queryClient, slug, task, patch.status);
  }
}

const DIFF_KEYS = new Set(["comparison", "file-diff"]);

/** A comparison or file diff reads a moving state when a side names a workspace, which reads its working files, or `main-change`, which follows what the main workspace records. */
function invalidateDiffsOf(
  queryClient: QueryClient,
  slug: string,
  side: string,
): void {
  invalidateLive(queryClient, {
    predicate: ({ queryKey }) =>
      queryKey[0] === slug &&
      typeof queryKey[1] === "string" &&
      DIFF_KEYS.has(queryKey[1]) &&
      (queryKey[2] === side || queryKey[3] === side),
  });
}

function endedWorkspaces(queryClient: QueryClient, slug: string): string[] {
  const ended = queryClient.getQueryData(keys.endedWorkspaces(slug));
  return Array.isArray(ended)
    ? ended.filter((id): id is string => typeof id === "string")
    : [];
}

/** The watcher can publish a change after the commit that ended the workspace; the snapshot after that knows the workspace is gone. */
function markEnded(
  queryClient: QueryClient,
  slug: string,
  workspace: string,
): void {
  const ended = endedWorkspaces(queryClient, slug);
  if (!ended.includes(workspace)) {
    queryClient.setQueryData(keys.endedWorkspaces(slug), [...ended, workspace]);
  }
}

function applyWorkspaceChanged(
  queryClient: QueryClient,
  slug: string,
  live: LiveWorkspace,
): void {
  if (endedWorkspaces(queryClient, slug).includes(live.workspace)) {
    return;
  }
  const before = queryClient.getQueryData<LiveWorkspace>(
    keys.workspaceLive(slug, live.workspace),
  );
  queryClient.setQueryData(keys.workspaceLive(slug, live.workspace), live);
  // A stall that starts or stops waiting for a person changes Needs you, the board's attention and the agents' counts without a stored event.
  if (before !== undefined && before.stalled !== live.stalled) {
    invalidateLive(queryClient, { queryKey: keys.needsYou(slug) });
    invalidateLive(queryClient, { queryKey: keys.board(slug) });
    invalidateLive(queryClient, { queryKey: keys.agents(slug) });
  } else if (
    before !== undefined &&
    live.stalled &&
    before.activity?.state !== live.activity?.state
  ) {
    // Needs you words a waiting stall in what fold saw, such as a silence that became a failure.
    invalidateLive(queryClient, { queryKey: keys.needsYou(slug) });
  }
  invalidateDiffsOf(queryClient, slug, live.workspace);
  invalidateLive(queryClient, {
    queryKey: keys.workspaceTrees(slug, live.workspace),
  });
}

/** The snapshot replaces every live state, so a workspace that ended while the client was away disappears. The diffs of each live workspace are read again for the changes the client missed, as is every read that a missed live-only frame leaves stale. */
function applySnapshot(
  queryClient: QueryClient,
  slug: string,
  workspaces: LiveWorkspace[],
): void {
  queryClient.removeQueries({
    queryKey: keys.endedWorkspaces(slug),
    exact: true,
  });
  invalidateMissedReads(queryClient, slug);
  const present = new Set(workspaces.map((w) => w.workspace));
  for (const query of queryClient
    .getQueryCache()
    .findAll({ queryKey: keys.workspaceLiveAll(slug) })) {
    const id = query.queryKey[2];
    if (typeof id === "string" && !present.has(id)) {
      queryClient.removeQueries({ queryKey: query.queryKey, exact: true });
    }
  }
  for (const workspace of workspaces) {
    queryClient.setQueryData(
      keys.workspaceLive(slug, workspace.workspace),
      workspace,
    );
    invalidateDiffsOf(queryClient, slug, workspace.workspace);
    invalidateLive(queryClient, {
      queryKey: keys.workspaceTrees(slug, workspace.workspace),
    });
  }
}

/** A request event and a request-linked message name the request in `data.request`: request events carry no task or proposal id. */
function requestOf(event: StoredEvent): string | null {
  const request = event.data.request;
  return typeof request === "string" ? request : null;
}

/** The ids of the tasks `request.approved` created. */
function createdTasks(event: StoredEvent): string[] {
  const tasks = event.data.tasks;
  return isTaskIds(tasks) ? tasks : [];
}

/** The version of a proposal that an event names in `data.version`, such as the version a check run checked or a review reviewed. */
function versionKeys(slug: string, event: StoredEvent): QueryKey[] {
  const version = event.data.version;
  return event.proposal !== null &&
    typeof version === "number" &&
    Number.isInteger(version) &&
    version >= 1
    ? [keys.proposalVersion(slug, event.proposal, version)]
    : [];
}

/** Task events also cover plans published without staging a candidate. */
const PLAN_CHANGES: ReadonlySet<string> = new Set([
  "task.created",
  "task.deleted",
]);

/** The events that add a proposal to the integration queue or take it out, or that change what a proposal in it waits for. */
const QUEUE_MOVES: ReadonlySet<string> = new Set([
  "proposal.version_added",
  "proposal.human_edited",
  "proposal.review_again_requested",
  "proposal.reviewer_fixed",
  "proposal.closed",
  "proposal.integrated",
  "review.submitted",
]);

/**
 * An approved proposal's place in the integration queue and the reason it waits depend on every other proposal and on the review batches, so an event that moves one of them changes the queue text of every proposal page, every list row and every board card, which shows the queue of its proposal, and the queued rows of the check run list.
 */
function queueKeys(slug: string): QueryKey[] {
  return [
    keys.proposals(slug),
    keys.proposalPages(slug),
    keys.board(slug),
    keys.checkRunLists(slug),
  ];
}

/** The domains whose events can change the read of a task they do not name: what it waits for, since when and its place in a queue, and `held_by` of every task that waits on a held one. Every task read is refreshed for them. */
const WAIT_DOMAINS: ReadonlySet<string> = new Set([
  "task",
  "dependency",
  "claim",
  "proposal",
  "review",
  "integration",
  "message",
  "worker",
  "workers",
]);

/** The events that end an agent requester's worker or session. Once it has ended, the main agent and any human decide its request, so `can_decide` of each request and the `request_draft` items of Needs you change without an event that names the request. */
const REQUESTER_ENDS: ReadonlySet<string> = new Set([
  "worker.stopped",
  "worker.failed",
  "session.ended",
]);

function requesterEndKeys(slug: string): QueryKey[] {
  return [keys.requestAll(slug), keys.requests(slug), keys.needsYou(slug)];
}

/** Drafts move the latest goal and milestone links. Approval changes active_version on every version, including earlier decisions. */
function goalReads(
  slug: string,
  goal?: unknown,
  draftOnly = false,
): QueryKey[] {
  const reads: QueryKey[] = [
    keys.goals(slug),
    keys.milestones(slug),
    typeof goal === "string"
      ? keys.goalHistory(slug, goal)
      : [slug, "goal-history"],
    typeof goal === "string" ? keys.goal(slug, goal) : [slug, "goal"],
    typeof goal === "string"
      ? keys.goalProgress(slug, goal)
      : [slug, "goal-progress"],
  ];
  if (!draftOnly) {
    reads.push(
      typeof goal === "string"
        ? keys.goalVersions(slug, goal)
        : [slug, "goal-version"],
      keys.planCandidates(slug),
    );
  }
  return reads;
}

function invalidationKeys(
  slug: string,
  type: string,
  domain: string,
  event: StoredEvent,
): QueryKey[] {
  const { task, proposal, workspace } = event;
  const taskKey = task === null ? [] : [keys.task(slug, task)];
  const proposalKey = proposal === null ? [] : [keys.proposal(slug, proposal)];
  const workspaceKey =
    workspace === null ? [] : [keys.workspace(slug, workspace)];
  const board = keys.board(slug);
  const repository = keys.repository(slug);
  const request = requestOf(event);
  const requestKey = request === null ? [] : [keys.request(slug, request)];

  switch (domain) {
    case "goal":
      // A submission, a decision, a newer version and a pause, resume or cancellation each start or end a goal item of Needs you; a cancellation also releases the goal's tasks, so the board shows them without its goal.
      return [
        ...goalReads(slug, event.data.goal, type === "goal.drafted"),
        keys.needsYou(slug),
        ...(type === "goal.cancelled" ? [board, keys.taskList(slug)] : []),
      ];
    case "plan":
    case "milestone":
      return [
        ...(domain === "milestone" ? [[slug, "goal-progress"]] : []),
        [slug, "goal-history"],
        keys.planCandidates(slug),
        keys.needsYou(slug),
        ...(type === "milestone.plan_published" ||
        (type === "plan.decided" && event.data.action === "approve_and_publish")
          ? [board, keys.taskList(slug), keys.taskPlans(slug)]
          : []),
        ...(type === "milestone.task_transferred"
          ? [board, keys.taskList(slug), keys.milestones(slug), ...taskKey]
          : []),
      ];
    case "agent":
    case "session":
      return [
        keys.mainStatus(slug),
        keys.agents(slug),
        ...(REQUESTER_ENDS.has(type) ? requesterEndKeys(slug) : []),
      ];
    case "worker":
      return [
        keys.mainStatus(slug),
        keys.agents(slug),
        keys.workers(slug),
        keys.workerQuestions(slug),
        keys.needsYou(slug),
        ...(REQUESTER_ENDS.has(type) ? requesterEndKeys(slug) : []),
      ];
    case "area":
      return [keys.workers(slug)];
    case "experiment":
      return [keys.experiments(slug)];
    case "team_mode":
      return [keys.workers(slug)];
    case "knowledge":
      // Needs you lists the proposed rules that no person decided yet.
      return type === "knowledge.switched"
        ? [keys.knowledge(slug), keys.workers(slug)]
        : [keys.knowledge(slug), keys.needsYou(slug)];
    case "workers":
      // The usage-limit and refused-login items of Needs you offer a switch to every account but the project's.
      return [keys.workers(slug), keys.needsYou(slug)];
    case "label":
      return [board, keys.labels(slug), ...taskKey];
    case "task": {
      // Needs you lists human tasks in To do and tasks on hold, which any task event can add or remove; the human review mark also decides which proposals wait for the human. A change of the labels can move the task to another area, whose lead reads its feedback.
      const readers = task === null ? [] : [keys.taskReaders(slug, task)];
      const lists = [
        keys.taskList(slug),
        ...([
          "task.completed",
          "task.status_changed",
          "task.reopened",
          "task.archived",
          "task.deleted",
        ].includes(type) ||
        (type === "task.updated" &&
          Array.isArray(event.data.fields) &&
          event.data.fields.includes("feature"))
          ? [[slug, "goal-progress"]]
          : []),
        ...(PLAN_CHANGES.has(type) ? [keys.taskPlans(slug)] : []),
      ];
      return type === "task.human_review_set" ||
        type === "task.human_review_cleared"
        ? [
            board,
            ...taskKey,
            ...readers,
            ...lists,
            keys.needsYou(slug),
            keys.proposals(slug),
            keys.proposalPages(slug),
          ]
        : [
            board,
            ...taskKey,
            ...readers,
            ...lists,
            keys.needsYou(slug),
            // The work that waits for main titles each task workspace by its task.
            ...(type === "task.updated" ? [keys.waitingChanges(slug)] : []),
            // The conflict report compares the expected paths of the tasks with a claim.
            ...(type === "task.updated" &&
            Array.isArray(event.data.fields) &&
            event.data.fields.includes("expected_paths")
              ? [keys.conflicts(slug)]
              : []),
          ];
    }
    case "dependency":
    case "checklist":
      return [board, ...taskKey];
    case "flow_test":
      return [board, ...taskKey, [slug, "goal-progress"]];
    case "claim":
      // A review claim names its proposal, whose list row and page say whether a reviewer holds it. A stale claim that waits for a person is an item of Needs you. The conflict report pairs the tasks with an implementation claim.
      return [
        board,
        keys.workspaces(slug),
        keys.agents(slug),
        keys.needsYou(slug),
        keys.conflicts(slug),
        ...taskKey,
        ...workspaceKey,
        ...(proposal === null ? [] : [keys.proposals(slug), ...proposalKey]),
      ];
    case "workspace":
      // A card names its task's live workspace, which opens, closes and moves with these events. A sync records the workspace's conflicts, which the conflict report reads.
      return [
        keys.workspaces(slug),
        ...workspaceKey,
        ...taskKey,
        board,
        keys.conflicts(slug),
      ];
    case "checkpoint":
    case "changeset":
      return [keys.workspaces(slug), ...workspaceKey, ...taskKey];
    case "proposal":
      return [
        keys.proposals(slug),
        ...proposalKey,
        ...(QUEUE_MOVES.has(type) ? queueKeys(slug) : []),
        board,
        ...taskKey,
        keys.reviewBatches(slug),
        keys.needsYou(slug),
        // The conflict report reads the changed files of every version and the integrations.
        keys.conflicts(slug),
        ...(type === "proposal.integrated" ? [repository] : []),
      ];
    case "review":
      // A review plan changes the waiting state of each of its proposals and of their board cards; its events name only one of them, or none.
      if (type.startsWith("review.plan_")) {
        return [
          keys.proposals(slug),
          keys.proposalPages(slug),
          board,
          ...taskKey,
        ];
      }
      // A ready batch takes its turn in the integration queue before the single proposals do.
      return type.startsWith("review.batch_")
        ? [
            keys.reviewBatches(slug),
            keys.workers(slug),
            ...proposalKey,
            ...queueKeys(slug),
          ]
        : [
            keys.proposals(slug),
            ...proposalKey,
            ...(QUEUE_MOVES.has(type) ? queueKeys(slug) : []),
            board,
            ...taskKey,
            keys.reviewBatches(slug),
            keys.needsYou(slug),
          ];
    case "checks": {
      const run = typeof event.data.run === "string" ? event.data.run : null;
      // A review batch's integration run shows on every member's page, but its events name only the member that stores it.
      const pages =
        event.data.stage === "integration"
          ? [keys.proposalPages(slug)]
          : proposalKey;
      // The batch screen holds a member's integration while its update or a reviewer's fix runs the checks of its next version.
      const nextVersion =
        event.data.purpose === "update_proposal" ||
        event.data.purpose === "review_fix";
      // The agents and the workers name the run that goes in each worker's workspace.
      return [
        keys.proposals(slug),
        ...pages,
        ...taskKey,
        board,
        keys.agents(slug),
        keys.workers(slug),
        // A blocked integration run opens an `integration_blocked` item, and a clean of the check folder or a new run ends it.
        keys.needsYou(slug),
        ...(run === null ? [] : [keys.checkRun(slug, run)]),
        // A run that starts takes the place of its queued row in the run list.
        keys.checkRunLists(slug),
        ...(nextVersion ? [keys.reviewBatches(slug)] : []),
        // The "Not in main yet" group shows main's direct change as integrating or as failed from the runs of this purpose.
        ...(event.data.purpose === "integrate_direct"
          ? [keys.waitingChanges(slug)]
          : []),
      ];
    }
    case "integration":
      // A queued, unqueued, held or ended integration moves every proposal behind it; a pull names no proposal and no batch.
      return [
        board,
        ...(proposal === null && typeof event.data.batch !== "string"
          ? []
          : queueKeys(slug)),
        ...(proposal === null ? [] : [keys.proposals(slug), ...proposalKey]),
        ...taskKey,
        repository,
        // A batch's queued integration and each member's integration change what the batch screen says about its integration.
        ...(typeof event.data.batch === "string"
          ? [keys.reviewBatches(slug)]
          : []),
        // Needs you lists main's invalid checks file from the first integration it holds.
        ...(event.type === "integration.held" ? [keys.needsYou(slug)] : []),
        // The run list's queued rows include main's direct change, whose integration names no proposal and no batch.
        keys.checkRunLists(slug),
        keys.conflicts(slug),
      ];
    case "main":
      // Needs you lists main's invalid checks file only while main stays on the revision that holds the integrations. A batch's merged change is built on main's head, and a direct change that main now holds no longer waits.
      return [
        [slug, "goal-progress"],
        repository,
        board,
        keys.needsYou(slug),
        keys.reviewBatches(slug),
        keys.waitingChanges(slug),
        // A queued integration waits for a valid checks file on main's head.
        keys.checkRunLists(slug),
      ];
    case "remote":
      return [repository, keys.git(slug)];
    case "human_change":
      // Needs you lists a conflicted human change until an integration brings it onto main or a newer one replaces it.
      return [
        repository,
        board,
        keys.git(slug),
        keys.project(slug),
        keys.needsYou(slug),
      ];
    case "git":
      // `git.committed` names the revision whose commit the revision, proposal and task reads show; Needs you lists a Git branch that fold did not move and a project folder that waits on the human's changes.
      return type === "git.committed"
        ? [repository, keys.git(slug), keys.proposals(slug), keys.tasks(slug)]
        : type === "git.head_moved" ||
            type === "git.uncommitted_changes" ||
            type === "git.attention_cleared"
          ? [
              repository,
              keys.git(slug),
              keys.project(slug),
              keys.needsYou(slug),
            ]
          : [repository, keys.git(slug), keys.project(slug)];
    case "stash":
      // Needs you lists an unstash whose conflict markers wait in the project folder.
      return [
        repository,
        keys.git(slug),
        keys.project(slug),
        keys.needsYou(slug),
        keys.stash(slug),
      ];
    case "folder":
      // Needs you lists the files a worker changed in the project folder until each is settled.
      return [repository, keys.project(slug), keys.needsYou(slug)];
    case "shared":
      // Needs you lists the shared files that changed while a worker worked until a human dismisses them, and the repository screen names the shared paths, which `shared.paths_changed` changes.
      return [keys.needsYou(slug), keys.shared(slug)];
    case "project":
      return [
        keys.project(slug),
        keys.workers(slug),
        keys.agents(slug),
        keys.mainStatus(slug),
      ];
    // A failed setup preflight of main opens its Needs you item, and a pass or a human's override ends it and lets the queued task worker starts run.
    case "setup":
      return [keys.needsYou(slug), keys.workers(slug)];
    // A host target's change reaches every open project. The notify key is the prefix of each target's send log, and fold turning a target off or on opens or ends its Needs you item.
    case "notify":
      return [keys.notify(slug), keys.needsYou(slug)];
    case "request":
      return type === "request.approved"
        ? [
            keys.requests(slug),
            ...requestKey,
            board,
            ...createdTasks(event).map((t) => keys.task(slug, t)),
            keys.needsYou(slug),
          ]
        : [keys.requests(slug), ...requestKey, keys.needsYou(slug)];
    default:
      // A message to a human can open an ask, and a reply or a closure ends one, so the linked task's question attention changes with it.
      return [
        keys.messages(slug),
        board,
        ...taskKey,
        ...requestKey,
        keys.needsYou(slug),
      ];
  }
}

/** Returns the agent list with the named agent's presence replaced, or null when the cache is not a list of named records or does not hold the agent. */
export function patchPresence(
  agents: unknown,
  frame: Pick<PresenceChanged, "agent" | "presence">,
): unknown[] | null {
  if (!Array.isArray(agents) || !agents.every(isRecord)) {
    return null;
  }
  if (!agents.some((agent) => agent.name === frame.agent)) {
    return null;
  }
  return agents.map((agent) =>
    agent.name === frame.agent ? { ...agent, presence: frame.presence } : agent,
  );
}

/** The agent lists under the agents prefix take the new presence in place; a list that cannot take it, such as one that does not hold the agent yet, is refetched. Caches without presence records, such as a task's feedback readers, are left alone. */
function applyPresence(
  queryClient: QueryClient,
  slug: string,
  frame: PresenceChanged,
): void {
  for (const query of queryClient
    .getQueryCache()
    .findAll({ queryKey: keys.agents(slug) })) {
    const data = query.state.data;
    if (!Array.isArray(data)) {
      continue;
    }
    const next = patchPresence(data, frame);
    if (next) {
      queryClient.setQueryData(query.queryKey, next);
    } else {
      invalidateLive(queryClient, {
        queryKey: query.queryKey,
        exact: true,
      });
    }
  }
}

const STREAM_ONLY = new Set<unknown>([
  keys.workspaceLiveAll("")[1],
  keys.endedWorkspaces("")[1],
  keys.workerSteps("")[1],
  keys.revisionTree("", "", "")[1],
  keys.revisionFile("", "", "")[1],
]);

/** Refetches observed project reads after a gap, except stream-only state and immutable revision files and trees. */
export function invalidateProject(
  queryClient: QueryClient,
  slug: string,
): void {
  invalidateLive(queryClient, {
    queryKey: [slug],
    predicate: (query) => !STREAM_ONLY.has(query.queryKey[1]),
  });
}

/** The latest step of each worker, by agent name, as the live `worker.output` frames report it. */
export type WorkerSteps = Readonly<
  Record<string, Pick<WorkerOutput, "step" | "tool">>
>;

function applyWorkerOutput(
  queryClient: QueryClient,
  slug: string,
  frame: WorkerOutput,
): void {
  queryClient.setQueryData<WorkerSteps>(keys.workerSteps(slug), (old) => ({
    ...old,
    [frame.agent]: { step: frame.step, tool: frame.tool },
  }));
  // A turn's start and end move the worker between working and idle without a stored event, so the agents and the workers are read again then.
  if (TURN_STEPS.has(frame.step)) {
    invalidateLive(queryClient, { queryKey: keys.mainStatus(slug) });
    invalidateLive(queryClient, { queryKey: keys.agents(slug) });
    invalidateLive(queryClient, { queryKey: keys.workers(slug) });
  }
  // A turn's end changes the item of a worker that could not reach the model without a stored event: a turn that reaches the model ends it, and a failed one changes its error. The daemon stores the turn's cost before it sends the frame, so the costs are read again too.
  if (frame.step === "result" || frame.step === "result_error") {
    invalidateLive(queryClient, { queryKey: keys.needsYou(slug) });
    invalidateLive(queryClient, { queryKey: keys.cost(slug) });
    invalidateLive(queryClient, { queryKey: keys.projects() });
  }
}

/** The steps that start or end a worker's turn. */
const TURN_STEPS: ReadonlySet<string> = new Set([
  "init",
  "result",
  "result_error",
]);

/** A malformed patch falls through to the invalidation of its domain. */
function applyStored(
  queryClient: QueryClient,
  slug: string,
  domain: string,
  event: StoredEvent,
): void {
  if (event.type === "task.status_changed") {
    const status = event.data.to;
    if (typeof status === "string") {
      patchTask(queryClient, slug, event, { status });
      return;
    }
  }
  if (event.type === "task.blocked_changed") {
    const { blocked, blocked_by: blockedBy } = event.data;
    if (typeof blocked === "boolean" && isTaskIds(blockedBy)) {
      patchTask(queryClient, slug, event, {
        blocked,
        blocked_by: blockedBy,
      });
      return;
    }
  }
  if (
    (event.type === "workspace.abandoned" ||
      event.type === "workspace.archived") &&
    event.workspace !== null
  ) {
    queryClient.removeQueries({
      queryKey: keys.workspaceLive(slug, event.workspace),
      exact: true,
    });
    markEnded(queryClient, slug, event.workspace);
  }
  // The main workspace belongs to no task, so its records name none.
  if (event.type === "changeset.recorded" && event.task === null) {
    invalidateDiffsOf(queryClient, slug, MAIN_CHANGE);
  }
  for (const queryKey of [
    ...invalidationKeys(slug, event.type, domain, event),
    ...versionKeys(slug, event),
    ...(WAIT_DOMAINS.has(domain) ? [keys.tasks(slug)] : []),
  ]) {
    invalidateLive(queryClient, { queryKey });
  }
}

/**
 * Patches the cache where the event carries the new state and invalidates the keys of its domain otherwise.
 * Every stored event is a row of the activity list, so the activity key is invalidated even for a type this build does not know. A type this build does not know is handled by its domain, and a type of an unknown domain touches nothing else.
 * An integration of kind `pull` carries no proposal or task id, so it touches no proposal key.
 */
export function applyEvent(
  queryClient: QueryClient,
  slug: string,
  event: EventEnvelope,
  cursorless = false,
): void {
  if (event.kind === "snapshot") {
    applySnapshot(queryClient, slug, event.workspaces);
    if (cursorless) {
      // A GET may have completed before this first snapshot, with no replay to bridge the gap.
      for (const queryKey of [...goalReads(slug), keys.messages(slug)]) {
        invalidateLive(queryClient, { queryKey });
      }
    }
    return;
  }
  if (event.kind === "workspace_changed") {
    applyWorkspaceChanged(queryClient, slug, liveWorkspaceOf(event));
    return;
  }
  if (event.kind === "agent_presence_changed") {
    applyPresence(queryClient, slug, event);
    return;
  }
  if (event.kind === "worker_output") {
    applyWorkerOutput(queryClient, slug, event);
    return;
  }
  // Delivery lines read `pushed_at`, which the daemon committed before it sent the frame.
  if (event.kind === "message_pushed") {
    for (const filters of deliveryReads(slug, event.thread)) {
      invalidateLive(queryClient, filters);
    }
    return;
  }
  if (event.kind === "checks_output") {
    refreshCheckRun(queryClient, slug, event);
    return;
  }
  // A submit that enters or leaves the queue changes the state of main's direct change, which the "Not in main yet" group and the queued rows of the run list show.
  if (event.kind === "direct_change_queue_changed") {
    invalidateLive(queryClient, {
      queryKey: keys.waitingChanges(slug),
    });
    invalidateLive(queryClient, {
      queryKey: keys.checkRunLists(slug),
    });
    return;
  }
  // The worker list carries the start queue and the reason each start waits.
  if (event.kind === "worker_queue_changed") {
    invalidateLive(queryClient, { queryKey: keys.workers(slug) });
    return;
  }
  // An item that appears only because time passed has no stored event to refresh Needs you.
  if (event.kind === "needs_you_changed") {
    invalidateLive(queryClient, { queryKey: keys.needsYou(slug) });
    return;
  }
  const durable: DurableEvent = {
    seq: event.seq,
    type: event.type,
    actor: event.actor,
    task: event.task,
    proposal: event.proposal,
    workspace: event.workspace,
    revision: event.revision,
    data: event.data,
    created_at: event.created_at,
  };
  queryClient.setQueryData(keys.events(slug), (old: unknown) =>
    Array.isArray(old) ? withEvent<DurableEvent>(old, durable) : undefined,
  );
  const domain = domainOf(event.type);
  if (domain !== null) {
    applyStored(queryClient, slug, domain, event);
  }
  invalidateLive(queryClient, { queryKey: keys.activity(slug) });
}
