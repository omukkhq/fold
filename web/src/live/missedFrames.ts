import {
  matchQuery,
  type QueryClient,
  type QueryFilters,
} from "@tanstack/react-query";
import { keys } from "../api/keys";
import { isRecord, type EventEnvelope } from "./envelope";
import { invalidateLive } from "./readLimit";

/** The kinds of frame that are not stored, so a reconnect does not replay them. */
type LiveOnlyKind = Exclude<EventEnvelope["kind"], "event" | "snapshot">;

/**
 * The reads behind the delivery lines of the Messages screen, which a `message_pushed` frame leaves stale: the chat list and `thread` read on its own, or every thread without one. The chat list can hold any thread. Its filter is exact because its key is the prefix of every other messages read.
 */
export function deliveryReads(slug: string, thread?: string): QueryFilters[] {
  return [
    { queryKey: keys.messages(slug), exact: true },
    { queryKey: keys.mainThreads(slug) },
    {
      queryKey:
        thread === undefined
          ? keys.messagesThreads(slug)
          : keys.messagesThread(slug, thread),
    },
  ];
}

/**
 * For each live-only frame kind, the reads of a project that stay stale when a frame is lost, because no stored event reports the same change. A kind that the schema gains fails the type check until it names its reads here.
 */
const MISSED_READS: Record<LiveOnlyKind, (slug: string) => QueryFilters[]> = {
  // A stall that starts or ends. The snapshot itself replaces the live states and reads the diffs and trees of each live workspace again.
  workspace_changed: (slug) => [
    { queryKey: keys.needsYou(slug) },
    { queryKey: keys.board(slug) },
    { queryKey: keys.agents(slug) },
  ],
  agent_presence_changed: (slug) => [{ queryKey: keys.agents(slug) }],
  // A turn's start and end. A worker's latest step has no read: it shows only while the workers read calls the worker working, and its next frame replaces it. The host's list of projects shows costs only on the projects page, which reads it each time it opens.
  worker_output: (slug) => [
    { queryKey: keys.mainStatus(slug) },
    { queryKey: keys.agents(slug) },
    { queryKey: keys.workers(slug) },
    { queryKey: keys.needsYou(slug) },
    { queryKey: keys.cost(slug) },
  ],
  message_pushed: (slug) => deliveryReads(slug),
  // A run that ended has a stored event, so only a running one can miss output.
  checks_output: (slug) => [
    {
      queryKey: keys.checkRuns(slug),
      predicate: ({ state }) =>
        isRecord(state.data) && state.data.state === "running",
    },
  ],
  direct_change_queue_changed: (slug) => [
    { queryKey: keys.waitingChanges(slug) },
    { queryKey: keys.checkRunLists(slug) },
  ],
  worker_queue_changed: (slug) => [{ queryKey: keys.workers(slug) }],
  needs_you_changed: (slug) => [{ queryKey: keys.needsYou(slug) }],
};

/** Reads again, once each, every cached read of the project that a live-only frame lost with a closed stream can have left stale. */
export function invalidateMissedReads(
  queryClient: QueryClient,
  slug: string,
): void {
  const reads = Object.values(MISSED_READS).flatMap((of) => of(slug));
  invalidateLive(queryClient, {
    predicate: (query) => reads.some((read) => matchQuery(read, query)),
  });
}
