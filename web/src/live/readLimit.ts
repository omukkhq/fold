import type {
  InvalidateQueryFilters,
  QueryClient,
} from "@tanstack/react-query";

/** The shortest time between two read starts of one query. */
export const READ_WINDOW_MS = 500;

/** What the caller does next for a query: start its read now, call `due` at `at`, or nothing. */
export type ReadStep =
  | { kind: "start" }
  | { kind: "wait"; at: number }
  | { kind: "none" };

interface KeyState {
  /** A read that this rule started has not ended. */
  reading: boolean;
  /** A frame came during the read or the window, so one more read follows. */
  queued: boolean;
  /** A `wait` step is out, and its `due` call has not come. */
  waiting: boolean;
  startedAt: number;
}

const START: ReadStep = { kind: "start" };
const NONE: ReadStep = { kind: "none" };

/**
 * The read rule for each query key: at most one read in flight and one queued, and at most one read start in each window. A frame during a read or a window queues exactly one more read, which starts when both have ended, so the last read always starts after the last frame. Time is an input, so every step can be tested without timers.
 */
export class ReadLimits {
  private readonly keys = new Map<string, KeyState>();

  constructor(private readonly windowMs: number = READ_WINDOW_MS) {}

  /** A frame made the query's data stale. */
  frame(key: string, now: number): ReadStep {
    const state = this.keys.get(key);
    if (state === undefined) {
      return this.begin(key, now);
    }
    // A key without a read and without a wait is never kept: `ended` and `due` delete it.
    state.queued = true;
    return NONE;
  }

  /** The read that the last `start` step began has ended, with data or an error. */
  ended(key: string, now: number): ReadStep {
    const state = this.keys.get(key);
    if (state === undefined) {
      return NONE;
    }
    state.reading = false;
    const windowEnd = state.startedAt + this.windowMs;
    if (now < windowEnd) {
      state.waiting = true;
      return { kind: "wait", at: windowEnd };
    }
    return this.settle(key, state, now);
  }

  /** The time of the last `wait` step has come. */
  due(key: string, now: number): ReadStep {
    const state = this.keys.get(key);
    if (state === undefined || !state.waiting) {
      return NONE;
    }
    state.waiting = false;
    return this.settle(key, state, now);
  }

  /** How many keys have a read, a wait or a queued read. */
  get size(): number {
    return this.keys.size;
  }

  private settle(key: string, state: KeyState, now: number): ReadStep {
    if (state.queued) {
      return this.begin(key, now);
    }
    this.keys.delete(key);
    return NONE;
  }

  private begin(key: string, now: number): ReadStep {
    this.keys.set(key, {
      reading: true,
      queued: false,
      waiting: false,
      startedAt: now,
    });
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

/** Runs the reads of one query client under `ReadLimits`. */
class LiveReads {
  private readonly limits = new ReadLimits();

  constructor(
    private readonly queryClient: QueryClient,
    private readonly clock: ReadClock,
  ) {}

  frame(hash: string): void {
    this.run(hash, this.limits.frame(hash, this.clock.now()));
  }

  private run(hash: string, step: ReadStep): void {
    if (step.kind === "start") {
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
   * Reads the query again if a screen still observes it. A read that another caller started before the frame is cancelled first, so the read shows the state after the frame: a refetch cancels a running read that has data, and a first load is cancelled here, as a refetch would join it.
   */
  private async read(hash: string): Promise<void> {
    const query = this.queryClient.getQueryCache().get(hash);
    if (query === undefined) {
      return;
    }
    const filters = { queryKey: query.queryKey, exact: true } as const;
    if (
      query.state.fetchStatus === "fetching" &&
      query.state.data === undefined
    ) {
      await this.queryClient.cancelQueries(filters);
    }
    await this.queryClient.refetchQueries({ ...filters, type: "active" });
  }
}

const liveReads = new WeakMap<QueryClient, LiveReads>();

/** Gives the query client its own live reads with `clock`; a test calls it before the first frame. */
export function setReadClock(queryClient: QueryClient, clock: ReadClock): void {
  liveReads.set(queryClient, new LiveReads(queryClient, clock));
}

function liveReadsOf(queryClient: QueryClient): LiveReads {
  let reads = liveReads.get(queryClient);
  if (reads === undefined) {
    reads = new LiveReads(queryClient, browserClock);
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
): void {
  void queryClient.invalidateQueries({ ...filters, refetchType: "none" });
  const reads = liveReadsOf(queryClient);
  for (const query of queryClient
    .getQueryCache()
    .findAll({ ...filters, type: "active" })) {
    reads.frame(query.queryHash);
  }
}
