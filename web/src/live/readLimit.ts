import type {
  InvalidateQueryFilters,
  Query,
  QueryClient,
  QueryKey,
} from "@tanstack/react-query";
import { keys } from "../api/keys";

/** The shortest time between two read starts of one query. */
export const READ_WINDOW_MS = 500;

/** The window of the reads the daemon works hardest for, which most events of a busy project make stale. */
export const HEAVY_READ_WINDOW_MS = 2_000;

/** A frame's read starts this much later, too short to see: the events of one commit arrive as separate frames within a few milliseconds, and one read that starts after them all answers them all. */
export const GATHER_MS = 25;

/** The longest a read waits that only confirms what a frame already changed in the cache. */
export const CONFIRM_MS = 10_000;

const HEAVY_READS = new Set<unknown>(
  [
    keys.needsYou(""),
    keys.board(""),
    keys.proposals(""),
    keys.proposalPages(""),
    keys.tasks(""),
    keys.agents(""),
    keys.workers(""),
  ].map((key) => key[1]),
);

/** The window of the query's reads. */
export function readWindow(queryKey: QueryKey): number {
  return HEAVY_READS.has(queryKey[1]) ? HEAVY_READ_WINDOW_MS : READ_WINDOW_MS;
}

/** What the caller does next for a query: start its read now, call `due` at `at`, or nothing. */
export type ReadStep =
  | { kind: "start" }
  | { kind: "wait"; at: number }
  | { kind: "none" };

interface KeyState {
  /** A read that this rule started has not ended. */
  reading: boolean;
  /** The time from which the read that the frames asked for may start; null when no frame waits for a read. */
  wanted: number | null;
  /** A frame that waits for a read changed something that the cache does not show. */
  unshown: boolean;
  /** The time of the earliest `wait` step that is out; null once a `due` call came. */
  waiting: number | null;
  /** The end of the window of the newest read. */
  windowEnd: number;
  windowMs: number;
}

const START: ReadStep = { kind: "start" };
const NONE: ReadStep = { kind: "none" };

/** How soon the read of a frame may start and how long the window of that read is. */
export interface FrameTiming {
  delayMs?: number;
  windowMs?: number;
  /** The cache shows what the frame changed. */
  shown?: boolean;
}

/**
 * The read rule for each query key: at most one read in flight and one queued, and at most one read start in each window. A frame during a read or a window queues exactly one more read, which starts when both have ended, so the last read always starts after the last frame. A frame can let its read wait; the earliest time that any waiting frame asks for counts. Time is an input, so every step can be tested without timers.
 */
export class ReadLimits {
  private readonly keys = new Map<string, KeyState>();

  constructor(private readonly windowMs: number = READ_WINDOW_MS) {}

  /** A frame made the query's data stale. */
  frame(key: string, now: number, timing: FrameTiming = {}): ReadStep {
    const { delayMs = 0, windowMs = this.windowMs, shown = false } = timing;
    let state = this.keys.get(key);
    if (state === undefined) {
      state = {
        reading: false,
        wanted: null,
        unshown: false,
        waiting: null,
        windowEnd: now,
        windowMs,
      };
      this.keys.set(key, state);
    }
    const wanted = now + delayMs;
    state.wanted =
      state.wanted === null ? wanted : Math.min(state.wanted, wanted);
    state.unshown ||= !shown;
    return this.next(key, state, now);
  }

  /** The read that the last `start` step began has ended, with data or an error. */
  ended(key: string, now: number): ReadStep {
    const state = this.keys.get(key);
    if (state === undefined) {
      return NONE;
    }
    state.reading = false;
    return this.next(key, state, now);
  }

  /** The timer of a `wait` step fired. It can fire a moment early, and then the answer is another `wait`. */
  due(key: string, now: number): ReadStep {
    const state = this.keys.get(key);
    if (state === undefined) {
      return NONE;
    }
    state.waiting = null;
    return this.next(key, state, now);
  }

  /** Whether the cached answer may miss a frame: a read of the key goes, or a frame that the cache does not show waits for one. */
  pending(key: string): boolean {
    const state = this.keys.get(key);
    return state !== undefined && (state.reading || state.unshown);
  }

  /** Forgets the frames that wait for a read of the key; the caller keeps them. */
  forget(key: string): void {
    this.keys.delete(key);
  }

  /** How many keys have a read, a wait or a queued read. */
  get size(): number {
    return this.keys.size;
  }

  private next(key: string, state: KeyState, now: number): ReadStep {
    if (state.reading) {
      return NONE;
    }
    const at = Math.max(state.windowEnd, state.wanted ?? 0);
    if (now < at) {
      if (state.waiting !== null && state.waiting <= at) {
        return NONE;
      }
      state.waiting = at;
      return { kind: "wait", at };
    }
    if (state.wanted === null) {
      this.keys.delete(key);
      return NONE;
    }
    state.reading = true;
    state.wanted = null;
    state.unshown = false;
    state.windowEnd = now + state.windowMs;
    return START;
  }
}

/** The clock and the timer of the live reads; a test passes its own. */
export interface ReadClock {
  now: () => number;
  after: (ms: number, run: () => void) => void;
}

const browserClock: ReadClock = {
  now: () => Date.now(),
  after: (ms, run) => {
    setTimeout(run, ms);
  },
};

/** Whether the page shows. */
export interface PageView {
  visible: () => boolean;
  /** Calls `listener` whenever the page is shown or hidden. */
  onChange: (listener: () => void) => void;
}

const browserPage: PageView = {
  visible: () =>
    typeof document === "undefined" || document.visibilityState !== "hidden",
  onChange: (listener) => {
    if (typeof document !== "undefined") {
      document.addEventListener("visibilitychange", listener);
    }
  },
};

export interface LiveFrameOptions {
  /** The cache already shows what the frame changed, so the read that confirms it may wait. */
  confirm?: boolean;
  /** A hidden page reads too, because more than the page's own screen uses the answer. */
  whileHidden?: boolean;
}

/** Runs the reads of one query client under `ReadLimits`. A hidden page starts none: it keeps the queries that frames made stale and reads each once when it shows again. */
class LiveReads {
  private readonly limits = new ReadLimits();
  private readonly held = new Set<string>();
  /** The queries whose next read a hidden page starts too. */
  private readonly unheld = new Set<string>();

  constructor(
    private readonly queryClient: QueryClient,
    private readonly clock: ReadClock,
    private readonly page: PageView,
  ) {
    page.onChange(() => {
      if (page.visible()) {
        this.release();
      }
    });
  }

  frame(query: Query, options: LiveFrameOptions): void {
    const hash = query.queryHash;
    if (!this.page.visible()) {
      if (options.whileHidden !== true) {
        this.held.add(hash);
        return;
      }
      this.unheld.add(hash);
    }
    // An answer on its way replaces what the frame put into the cache and can be older than the frame.
    const shown =
      options.confirm === true && query.state.fetchStatus === "idle";
    this.run(
      hash,
      this.limits.frame(hash, this.clock.now(), {
        delayMs: shown ? CONFIRM_MS : GATHER_MS,
        shown,
        windowMs: readWindow(query.queryKey),
      }),
    );
  }

  pending(hash: string): boolean {
    return this.held.has(hash) || this.limits.pending(hash);
  }

  private release(): void {
    const hashes = [...this.held];
    this.held.clear();
    for (const hash of hashes) {
      const query = this.queryClient.getQueryCache().get(hash);
      if (query !== undefined) {
        this.frame(query, {});
      }
    }
  }

  private run(hash: string, step: ReadStep): void {
    if (step.kind === "start") {
      if (!this.page.visible() && !this.unheld.has(hash)) {
        this.limits.forget(hash);
        this.held.add(hash);
        return;
      }
      this.unheld.delete(hash);
      // The read starts after every frame the page kept for this query.
      this.held.delete(hash);
      void this.read(hash).then(() => {
        this.run(hash, this.limits.ended(hash, this.clock.now()));
      });
    } else if (step.kind === "wait") {
      this.clock.after(Math.max(0, step.at - this.clock.now()), () => {
        this.run(hash, this.limits.due(hash, this.clock.now()));
      });
    }
  }

  /**
   * Reads the query again if a screen still observes it, else marks it stale for the screen that opens next, once a read that was in flight at the frame has ended and cleared the mark. A read that another caller started before the frame is cancelled first, so the read shows the state after the frame: a refetch cancels a running read that has data, and a first load is cancelled here, as a refetch would join it.
   */
  private async read(hash: string): Promise<void> {
    const query = this.queryClient.getQueryCache().get(hash);
    if (query === undefined) {
      return;
    }
    const filters = { queryKey: query.queryKey, exact: true } as const;
    if (!query.isActive() && query.state.fetchStatus !== "idle") {
      await query.promise?.catch(() => undefined);
    }
    if (!query.isActive()) {
      await this.queryClient.invalidateQueries({
        ...filters,
        refetchType: "none",
      });
      return;
    }
    if (
      query.state.fetchStatus === "fetching" &&
      query.state.data === undefined
    ) {
      await this.queryClient.cancelQueries(filters);
    }
    await this.queryClient.refetchQueries(filters);
  }
}

const liveReads = new WeakMap<QueryClient, LiveReads>();

/** Gives the query client its own live reads with `clock` and `page`; a test calls it before the first frame. */
export function setReadClock(
  queryClient: QueryClient,
  clock: ReadClock,
  page: PageView = browserPage,
): void {
  liveReads.set(queryClient, new LiveReads(queryClient, clock, page));
}

function liveReadsOf(queryClient: QueryClient): LiveReads {
  let reads = liveReads.get(queryClient);
  if (reads === undefined) {
    reads = new LiveReads(queryClient, browserClock, browserPage);
    liveReads.set(queryClient, reads);
  }
  return reads;
}

/**
 * The one way a live frame makes reads stale. Every matching query is marked stale at once, so a screen that opens later reads it; each query that a screen observes is read again under `ReadLimits`.
 */
export function invalidateLive(
  queryClient: QueryClient,
  filters: InvalidateQueryFilters,
  options: LiveFrameOptions = {},
): void {
  // An observed answer that shows the change is still the newest state; one without an observer has no read that confirms it.
  void queryClient.invalidateQueries({
    ...filters,
    ...(options.confirm === true ? { type: "inactive" } : {}),
    refetchType: "none",
  });
  const reads = liveReadsOf(queryClient);
  for (const query of queryClient.getQueryCache().findAll(filters)) {
    // A load without an observer is one that a route starts before its screen mounts.
    if (query.isActive() || query.state.fetchStatus !== "idle") {
      reads.frame(query, options);
    }
  }
}

/** The cached answer of a query when it holds every frame so far that made it stale: it is not marked stale and no read of it goes or waits. Undefined for any other query, whose cache proves nothing. */
export function settledData(
  queryClient: QueryClient,
  queryKey: QueryKey,
): unknown {
  const query = queryClient.getQueryCache().find({ queryKey, exact: true });
  return query !== undefined && isSettled(queryClient, query)
    ? query.state.data
    : undefined;
}

export function isSettled(queryClient: QueryClient, query: Query): boolean {
  return (
    query.state.data !== undefined &&
    !query.state.isInvalidated &&
    query.state.fetchStatus === "idle" &&
    !liveReadsOf(queryClient).pending(query.queryHash)
  );
}

/** Puts what a frame carries into a cached answer. An answer that was marked stale stays marked, because the frame holds only its own change. */
export function patchLive(
  queryClient: QueryClient,
  queryKey: QueryKey,
  patch: (data: unknown) => unknown,
): void {
  const state = queryClient.getQueryState(queryKey);
  if (state?.data === undefined) {
    return;
  }
  const next = patch(state.data);
  if (next === state.data) {
    return;
  }
  const stale = state.isInvalidated;
  queryClient.setQueryData(queryKey, next);
  if (stale) {
    void queryClient.invalidateQueries({
      queryKey,
      exact: true,
      refetchType: "none",
    });
  }
}
