import {
  matchQuery,
  type Query,
  type QueryClient,
  type QueryFilters,
} from "@tanstack/react-query";
import { keys } from "../api/keys";
import { isRecord, type StoredEvent } from "./envelope";
import { isSettled, settledData } from "./readLimit";

const HUMAN_PREFIX = "human:";

/** The names in `data.recipients` of a sent message, or null when the event carries none. */
function recipientsOf(event: StoredEvent): string[] | null {
  const names = event.data.recipients;
  return Array.isArray(names) && names.every((n) => typeof n === "string")
    ? names
    : null;
}

/** Whether a message event can open or end an ask to a human. A message between agents never does, and an acknowledgement changes no ask. */
export function touchesHumanAsk(event: StoredEvent): boolean {
  if (event.type === "message.acknowledged") {
    return false;
  }
  if (event.type !== "message.sent") {
    return true;
  }
  const recipients = recipientsOf(event);
  return (
    recipients === null ||
    event.actor.startsWith(HUMAN_PREFIX) ||
    event.data.answered !== undefined ||
    recipients.some((name) => name.startsWith(HUMAN_PREFIX))
  );
}

/** What a message event tells of the thread reads it can change. */
interface ThreadChange {
  /** The thread's first message. */
  thread: string;
  /** The change can bring a thread into the list of the signed-in human's threads. */
  human: boolean;
  /** The change can bring a thread into the list of the conversations with main. */
  main: boolean;
  task: string | null;
  proposal: string | null;
}

function threadChangeOf(event: StoredEvent): ThreadChange | null {
  const { thread } = event.data;
  return event.type === "message.sent" && typeof thread === "string"
    ? {
        thread,
        human: touchesHumanAsk(event),
        main: event.data.main_conversation === true,
        task: event.task,
        proposal: event.proposal,
      }
    : null;
}

/** Whether an answer holds a thread. One of another shape proves nothing, so it counts as one that does. */
function mayHoldThread(read: unknown, thread: string): boolean {
  if (!isRecord(read)) {
    return true;
  }
  return Array.isArray(read.items)
    ? read.items.some((item) => !isRecord(item) || item.id === thread)
    : typeof read.id !== "string" || read.id === thread;
}

/** Whether a thread read can show the change: its answer holds the thread, the change can bring the thread into it, or the cache does not prove what it holds. */
function showsChange(
  queryClient: QueryClient,
  slug: string,
  query: Query,
  change: ThreadChange,
): boolean {
  const data = query.state.data;
  if (
    !isSettled(queryClient, query) ||
    mayHoldThread(data, change.thread) ||
    // The list ends at its page limit, so an old thread can come back into it.
    (isRecord(data) && Array.isArray(data.items) && data.more !== false)
  ) {
    return true;
  }
  const matches = (filters: QueryFilters) => matchQuery(filters, query);
  return (
    (change.human && matches({ queryKey: keys.messages(slug), exact: true })) ||
    (change.task !== null &&
      matches({ queryKey: keys.taskMessages(slug, change.task) })) ||
    (change.main && matches({ queryKey: keys.mainThreads(slug) })) ||
    (change.proposal !== null &&
      matches({ queryKey: keys.proposalThreads(slug, change.proposal) }))
  );
}

/** The thread reads a message event changes. main's own status is no thread read; `changesMain` decides it. */
export function threadReads(
  queryClient: QueryClient,
  slug: string,
  event: StoredEvent,
): QueryFilters {
  const change = threadChangeOf(event);
  return {
    queryKey: keys.messages(slug),
    predicate: (query) =>
      !matchQuery({ queryKey: keys.mainStatus(slug) }, query) &&
      (change === null || showsChange(queryClient, slug, query, change)),
  };
}

/** The thread reads whose delivery lines a push in `thread` changes. A push never brings a thread into a list. */
export function pushedReads(
  queryClient: QueryClient,
  reads: readonly QueryFilters[],
  thread: string,
): QueryFilters {
  return {
    predicate: (query) =>
      reads.some((read) => matchQuery(read, query)) &&
      (!isSettled(queryClient, query) ||
        mayHoldThread(query.state.data, thread)),
  };
}

/** Whether an event of `agent` can change the status of main, which reads the row, the sessions and the messages of the main agent alone. */
export function changesMain(
  queryClient: QueryClient,
  slug: string,
  agent: unknown,
): boolean {
  const status = settledData(queryClient, keys.mainStatus(slug));
  return (
    typeof agent !== "string" ||
    !isRecord(status) ||
    typeof status.agent !== "string" ||
    status.agent === agent.split("/")[0]
  );
}

/** The kinds whose `actions` offer the host's other accounts, which an answered turn of any worker can make usable again. */
const ACCOUNT_KINDS: ReadonlySet<unknown> = new Set([
  "usage_limit",
  "login_refused",
]);

const ENDED: ReadonlySet<unknown> = new Set(["stopped", "failed"]);

/** Whether fold runs a process of `agent` now. Its sessions then decide nothing that a screen shows: the process tells its state, it speaks for its requests, and it takes its messages. */
export function runsProcess(
  queryClient: QueryClient,
  slug: string,
  agent: unknown,
): boolean {
  const process = cachedProcess(queryClient, slug, agent);
  return isRecord(process) && !ENDED.has(process.state);
}

/** The process of an agent in the top bar's list, null for an agent that fold does not run, or undefined when the cache does not prove it. */
function cachedProcess(
  queryClient: QueryClient,
  slug: string,
  agent: unknown,
): unknown {
  const agents = settledData(queryClient, keys.agentBar(slug));
  if (!Array.isArray(agents) || typeof agent !== "string") {
    return undefined;
  }
  const known: unknown = agents.find(
    (entry) => isRecord(entry) && entry.name === agent.split("/")[0],
  );
  return isRecord(known) && (known.process === null || isRecord(known.process))
    ? known.process
    : undefined;
}

/** Whether Needs you can hold an item about the worker of `agent`. An event that only ends or rewords such items leaves an answer without one as it is. */
export function needsYouNamesWorker(
  queryClient: QueryClient,
  slug: string,
  agent: unknown,
): boolean {
  const items = needsYouItems(queryClient, slug);
  return (
    items === null ||
    typeof agent !== "string" ||
    items.some(
      (item) =>
        !isRecord(item) ||
        ACCOUNT_KINDS.has(item.kind) ||
        item.agent === agent ||
        (Array.isArray(item.agents) && item.agents.includes(agent)),
    )
  );
}

/** Whether Needs you can hold an integration that fold's own step blocks. */
export function needsYouHoldsBlocked(
  queryClient: QueryClient,
  slug: string,
): boolean {
  const items = needsYouItems(queryClient, slug);
  return (
    items === null ||
    items.some((item) => !isRecord(item) || item.kind === "integration_blocked")
  );
}

export function needsYouNamesRequest(
  queryClient: QueryClient,
  slug: string,
  request: string | null,
): boolean {
  const items = needsYouItems(queryClient, slug);
  return (
    items === null ||
    request === null ||
    items.some((item) => !isRecord(item) || item.request === request)
  );
}

function needsYouItems(
  queryClient: QueryClient,
  slug: string,
): unknown[] | null {
  const read = settledData(queryClient, keys.needsYou(slug));
  return isRecord(read) && Array.isArray(read.items) ? read.items : null;
}

/**
 * Whether a sent message can wait for a worker that ended after a spend limit or a full context, which Needs you then lists. Such a process keeps its last error, and fold's own messages never wait for one. An agent that the top bar's list leaves out has ended too.
 */
export function mayWaitForStopped(
  queryClient: QueryClient,
  slug: string,
  event: StoredEvent,
): boolean {
  if (event.type !== "message.sent" || event.actor === "fold") {
    return false;
  }
  const recipients = recipientsOf(event);
  return (
    recipients === null ||
    recipients
      .filter((name) => !name.startsWith(HUMAN_PREFIX))
      .map((name) => cachedProcess(queryClient, slug, name))
      .some(
        (process) =>
          process === undefined ||
          (isRecord(process) &&
            ENDED.has(process.state) &&
            process.last_error !== null),
      )
  );
}

/** The fields of a task that only its own page shows: no card, list, wait or Needs you item carries them. */
const PAGE_FIELDS: ReadonlySet<unknown> = new Set([
  "description",
  "model",
  "expected_paths",
]);

export function changesOnlyTaskPage(event: StoredEvent): boolean {
  const { fields } = event.data;
  return (
    event.type === "task.updated" &&
    Array.isArray(fields) &&
    fields.length > 0 &&
    fields.every((field) => PAGE_FIELDS.has(field))
  );
}

/** A check run that a worker started by itself, or for a proposal that does not exist yet. Only the task that it checks and the worker's workspace show it. */
export function isWorkersOwnRun(event: StoredEvent): boolean {
  return (
    event.data.stage === "proposal" &&
    (event.data.purpose === "check" || event.data.purpose === "create_proposal")
  );
}
