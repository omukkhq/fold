import type { QueryClient, QueryKey } from "@tanstack/react-query";
import { keys } from "../api/keys";
import type { CheckRun } from "../api/proposals";
import type { ChecksOutput } from "./envelope";

/** The longest a log that follows its notices goes between two reads of a run. */
export const LIVE_LOG_INTERVAL_MS = 5000;

/** The time, the visibility of the tab and the one timer that the read decision needs, so a test drives all three. */
export interface LiveLogEnv {
  now: () => number;
  visible: () => boolean;
  /** Calls `listener` whenever the tab is shown or hidden; returns the stop. */
  onVisibility: (listener: () => void) => () => void;
  /** Calls `run` once after `ms`; returns the cancel. */
  after: (run: () => void, ms: number) => () => void;
}

export const browserEnv: LiveLogEnv = {
  now: () => Date.now(),
  visible: () =>
    typeof document === "undefined" || document.visibilityState !== "hidden",
  onVisibility: (listener) => {
    if (typeof document === "undefined") return () => {};
    document.addEventListener("visibilitychange", listener);
    return () => {
      document.removeEventListener("visibilitychange", listener);
    };
  },
  after: (run, ms) => {
    const timer = setTimeout(run, ms);
    return () => {
      clearTimeout(timer);
    };
  },
};

/** The runs being read, each true once a later read is asked for while one is under way. */
const reading = new WeakMap<QueryClient, Map<string, boolean>>();

/** What one run's log asks of the reads: who watches it, when it was read last and whether a notice still waits for a read. */
interface Gate {
  queryKey: QueryKey;
  /** Each log of the run on screen, with whether it follows the end. */
  watchers: Set<{ following: boolean }>;
  lastRead: number | null;
  stale: boolean;
  cancel: (() => void) | null;
}

const gates = new WeakMap<QueryClient, Map<string, Gate>>();

function gateOf(queryClient: QueryClient, queryKey: QueryKey): Gate {
  const all = gates.get(queryClient) ?? new Map<string, Gate>();
  gates.set(queryClient, all);
  const id = JSON.stringify(queryKey);
  const known = all.get(id);
  if (known) return known;
  const gate: Gate = {
    queryKey,
    watchers: new Set(),
    lastRead: null,
    stale: false,
    cancel: null,
  };
  all.set(id, gate);
  return gate;
}

/** Whether the cached run already holds the output that a notice of a running command reports. The notice of a command's end never counts: the cache must take the command's result. */
function holds(run: CheckRun | undefined, frame: ChecksOutput): boolean {
  const running = run?.running;
  return (
    frame.running &&
    running?.position === frame.position &&
    running.log_bytes >= frame.log_bytes
  );
}

/**
 * Reads a check run again. One read of a run goes at a time. Reads asked for meanwhile ask for one more read after it, so a slow read is neither cut off nor piled up, and the newest output is always read.
 */
async function readRun(
  queryClient: QueryClient,
  queryKey: QueryKey,
): Promise<void> {
  const runs = reading.get(queryClient) ?? new Map<string, boolean>();
  reading.set(queryClient, runs);
  const id = JSON.stringify(queryKey);
  if (runs.has(id)) {
    runs.set(id, true);
    return;
  }
  const filters = { queryKey, exact: true };
  let again = true;
  while (again) {
    runs.set(id, false);
    // A read already on its way may be older than the notice, so it is joined and followed by one more. Only a read that a screen observes is joined: the invalidation does not wait for any other, so counting it would repeat this loop without end.
    const joined = queryClient.isFetching({ ...filters, type: "active" }) > 0;
    await queryClient.invalidateQueries(filters, { cancelRefetch: false });
    again = joined || runs.get(id) === true;
  }
  runs.delete(id);
}

function stopTimer(gate: Gate): void {
  gate.cancel?.();
  gate.cancel = null;
}

function readNow(queryClient: QueryClient, gate: Gate, env: LiveLogEnv): void {
  stopTimer(gate);
  gate.stale = false;
  gate.lastRead = env.now();
  void readRun(queryClient, gate.queryKey);
}

/**
 * Reads the run for the notices that wait, when a log of it is on screen, the tab is visible and a log follows the end. A read less than the interval after the last one waits for the end of the interval, where one read answers every notice that came meanwhile. The timer is armed only for a notice that waits, so nothing reads without a notice.
 */
function settle(queryClient: QueryClient, gate: Gate, env: LiveLogEnv): void {
  if (!gate.stale) return;
  const following = [...gate.watchers].some((watcher) => watcher.following);
  if (!env.visible() || !following) {
    stopTimer(gate);
    return;
  }
  const wait =
    gate.lastRead === null
      ? 0
      : gate.lastRead + LIVE_LOG_INTERVAL_MS - env.now();
  if (wait <= 0) {
    readNow(queryClient, gate, env);
    return;
  }
  gate.cancel ??= env.after(() => {
    gate.cancel = null;
    settle(queryClient, gate, env);
  }, wait);
}

/**
 * Handles a `checks_output` frame, which carries the size of the output and not its text.
 * The notice of a command's end reads at once. The notice of a running command's output reads only as `settle` allows; until then the run keeps its cached output.
 */
export function refreshCheckRun(
  queryClient: QueryClient,
  slug: string,
  frame: ChecksOutput,
  env: LiveLogEnv = browserEnv,
): void {
  const queryKey = keys.checkRun(slug, frame.run);
  if (holds(queryClient.getQueryData<CheckRun>(queryKey), frame)) return;
  const gate = gateOf(queryClient, queryKey);
  if (!frame.running) {
    readNow(queryClient, gate, env);
    return;
  }
  gate.stale = true;
  settle(queryClient, gate, env);
}

/** Reads the run once, now: the reader asked for it. */
export function refreshCheckRunNow(
  queryClient: QueryClient,
  slug: string,
  run: string,
  env: LiveLogEnv = browserEnv,
): void {
  readNow(queryClient, gateOf(queryClient, keys.checkRun(slug, run)), env);
}

/**
 * Registers the log of a run that is on screen, with whether it follows the end, and returns the release.
 * A notice that waited while no log was on screen, or the tab was hidden, or no log followed, is read once as soon as a log follows on a visible tab.
 */
export function watchLiveLog(
  queryClient: QueryClient,
  slug: string,
  run: string,
  following: boolean,
  env: LiveLogEnv = browserEnv,
): () => void {
  const gate = gateOf(queryClient, keys.checkRun(slug, run));
  const watcher = { following };
  gate.watchers.add(watcher);
  const stopWatching = env.onVisibility(() => {
    settle(queryClient, gate, env);
  });
  settle(queryClient, gate, env);
  return () => {
    stopWatching();
    gate.watchers.delete(watcher);
    settle(queryClient, gate, env);
  };
}
