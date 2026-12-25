import { QueryClient, QueryObserver } from "@tanstack/react-query";
import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";
import {
  CONFIRM_MS,
  GATHER_MS,
  HEAVY_READ_WINDOW_MS,
  READ_WINDOW_MS,
  ReadLimits,
  invalidateLive,
  patchLive,
  readWindow,
  setReadClock,
  settledData,
  type PageView,
  type ReadClock,
} from "./readLimit";

describe("ReadLimits", () => {
  it("starts the first read at once and deletes an idle key after its window", () => {
    const limits = new ReadLimits(500);
    expect(limits.frame("a", 0)).toEqual({ kind: "start" });
    expect(limits.ended("a", 100)).toEqual({ kind: "wait", at: 500 });
    expect(limits.due("a", 500)).toEqual({ kind: "none" });
    expect(limits.size).toBe(0);
    expect(limits.frame("a", 600)).toEqual({ kind: "start" });
  });

  it("queues one read for any number of frames during a read", () => {
    const limits = new ReadLimits(500);
    limits.frame("a", 0);
    for (let at = 1; at < 50; at += 1) {
      expect(limits.frame("a", at)).toEqual({ kind: "none" });
    }
    expect(limits.ended("a", 100)).toEqual({ kind: "wait", at: 500 });
    expect(limits.due("a", 500)).toEqual({ kind: "start" });
    expect(limits.ended("a", 520)).toEqual({ kind: "wait", at: 1000 });
    expect(limits.due("a", 1000)).toEqual({ kind: "none" });
  });

  it("starts the queued read when a long read ends after its window", () => {
    const limits = new ReadLimits(500);
    limits.frame("a", 0);
    limits.frame("a", 10);
    expect(limits.ended("a", 2000)).toEqual({ kind: "start" });
    expect(limits.ended("a", 4000)).toEqual({ kind: "none" });
    expect(limits.size).toBe(0);
  });

  it("queues a frame that comes in the window after a read", () => {
    const limits = new ReadLimits(500);
    limits.frame("a", 0);
    limits.ended("a", 50);
    expect(limits.frame("a", 60)).toEqual({ kind: "none" });
    expect(limits.due("a", 500)).toEqual({ kind: "start" });
  });

  it("keeps the keys apart", () => {
    const limits = new ReadLimits(500);
    expect(limits.frame("a", 0)).toEqual({ kind: "start" });
    expect(limits.frame("b", 1)).toEqual({ kind: "start" });
    expect(limits.size).toBe(2);
  });

  it("ignores an end or a due time of a key it does not hold", () => {
    const limits = new ReadLimits(500);
    expect(limits.ended("a", 0)).toEqual({ kind: "none" });
    expect(limits.due("a", 0)).toEqual({ kind: "none" });
    limits.frame("a", 0);
    expect(limits.due("a", 10)).toEqual({ kind: "none" });
  });

  it("waits again when a timer fires early, so no frame loses its read", () => {
    const limits = new ReadLimits(500);
    expect(limits.frame("a", 0, { delayMs: 25 })).toEqual({
      kind: "wait",
      at: 25,
    });
    expect(limits.due("a", 24)).toEqual({ kind: "wait", at: 25 });
    expect(limits.due("a", 25)).toEqual({ kind: "start" });
  });

  it("starts at the earliest time that a waiting frame asks for, and once", () => {
    const limits = new ReadLimits(500);
    expect(limits.frame("a", 0, { delayMs: 10_000, shown: true })).toEqual({
      kind: "wait",
      at: 10_000,
    });
    expect(limits.pending("a")).toBe(false);
    expect(limits.frame("a", 1_000, { delayMs: 25 })).toEqual({
      kind: "wait",
      at: 1_025,
    });
    expect(limits.pending("a")).toBe(true);
    expect(limits.due("a", 1_025)).toEqual({ kind: "start" });
    expect(limits.ended("a", 2_000)).toEqual({ kind: "none" });
    expect(limits.due("a", 10_000)).toEqual({ kind: "none" });
  });

  it("uses a window of 500 ms by default", () => {
    const limits = new ReadLimits();
    limits.frame("a", 0);
    expect(limits.ended("a", 0)).toEqual({
      kind: "wait",
      at: READ_WINDOW_MS,
    });
  });
});

const KEY = ["demo", "needs-you"] as const;

interface Read {
  startedAt: number;
  signal: AbortSignal;
  finish: () => void;
}

/** A page that the test shows and hides. */
function page(): PageView & { show: (visible: boolean) => void } {
  let shown = true;
  const listeners: (() => void)[] = [];
  return {
    visible: () => shown,
    onChange: (listener) => {
      listeners.push(listener);
    },
    show: (visible) => {
      shown = visible;
      for (const listener of listeners) listener();
    },
  };
}

/** A query client with one observed query whose reads the test ends, under a clock on vitest's fake timers. */
function observed(readMs: number | null, view = page()) {
  const client = new QueryClient();
  const clock: ReadClock = {
    now: () => Date.now(),
    after: (ms, run) => {
      setTimeout(run, ms);
    },
  };
  setReadClock(client, clock, view);
  const reads: Read[] = [];
  const observer = new QueryObserver(client, {
    queryKey: KEY,
    staleTime: Infinity,
    queryFn: ({ signal }) =>
      new Promise<number>((resolve) => {
        const finish = () => {
          resolve(reads.length);
        };
        reads.push({ startedAt: Date.now(), signal, finish });
        if (readMs !== null) {
          setTimeout(finish, readMs);
        }
      }),
  });
  const unsubscribe = observer.subscribe(() => undefined);
  return { client, reads, unsubscribe };
}

describe("invalidateLive", () => {
  beforeEach(() => {
    vi.useFakeTimers({ now: 0 });
  });
  afterEach(() => {
    vi.useRealTimers();
  });

  it("gives 100 frames of one key in one second at most 3 reads, the last after the last frame", async () => {
    const { client, reads, unsubscribe } = observed(40);
    await vi.advanceTimersByTimeAsync(100);
    const firstLoad = reads.length;
    let lastFrame = 0;
    for (let i = 0; i < 100; i += 1) {
      lastFrame = Date.now();
      invalidateLive(client, { queryKey: KEY });
      await vi.advanceTimersByTimeAsync(10);
    }
    await vi.advanceTimersByTimeAsync(5000);
    const live = reads.slice(firstLoad);
    expect(live.length).toBeGreaterThan(0);
    expect(live.length).toBeLessThanOrEqual(3);
    expect(live.at(-1)?.startedAt).toBeGreaterThan(lastFrame);
    unsubscribe();
  });

  it("gives a frame during a read exactly one more read after it", async () => {
    const { client, reads, unsubscribe } = observed(null);
    reads[0]?.finish();
    await vi.advanceTimersByTimeAsync(1000);
    invalidateLive(client, { queryKey: KEY });
    await vi.advanceTimersByTimeAsync(GATHER_MS);
    expect(reads).toHaveLength(2);
    await vi.advanceTimersByTimeAsync(100);
    const frameAt = Date.now();
    invalidateLive(client, { queryKey: KEY });
    invalidateLive(client, { queryKey: KEY });
    expect(reads).toHaveLength(2);
    expect(reads[1]?.signal.aborted).toBe(false);
    reads[1]?.finish();
    await vi.advanceTimersByTimeAsync(HEAVY_READ_WINDOW_MS);
    expect(reads).toHaveLength(3);
    expect(reads[2]?.startedAt).toBeGreaterThan(frameAt);
    reads[2]?.finish();
    await vi.advanceTimersByTimeAsync(5000);
    expect(reads).toHaveLength(3);
    unsubscribe();
  });

  it("cancels a first load that started before the frame and reads again", async () => {
    const { client, reads, unsubscribe } = observed(null);
    expect(reads).toHaveLength(1);
    invalidateLive(client, { queryKey: KEY });
    await vi.advanceTimersByTimeAsync(GATHER_MS);
    expect(reads[0]?.signal.aborted).toBe(true);
    expect(reads).toHaveLength(2);
    reads[1]?.finish();
    await vi.advanceTimersByTimeAsync(0);
    expect(client.getQueryData(KEY)).toBe(2);
    unsubscribe();
  });

  it("cancels a read with data that another caller started before the frame", async () => {
    const { client, reads, unsubscribe } = observed(null);
    reads[0]?.finish();
    await vi.advanceTimersByTimeAsync(0);
    void client.refetchQueries({ queryKey: KEY });
    expect(reads).toHaveLength(2);
    invalidateLive(client, { queryKey: KEY });
    await vi.advanceTimersByTimeAsync(GATHER_MS);
    expect(reads[1]?.signal.aborted).toBe(true);
    expect(reads).toHaveLength(3);
    unsubscribe();
  });

  it("only marks a query that no screen observes, and reads it when a screen opens", async () => {
    const client = new QueryClient();
    const queryFn = vi.fn(() => Promise.resolve(1));
    await client.query({ queryKey: KEY, queryFn });
    expect(queryFn).toHaveBeenCalledTimes(1);
    invalidateLive(client, { queryKey: KEY });
    await vi.advanceTimersByTimeAsync(1000);
    expect(queryFn).toHaveBeenCalledTimes(1);
    expect(client.getQueryState(KEY)?.isInvalidated).toBe(true);
  });

  it("reads nothing for a query that the screen left before its queued read", async () => {
    const { client, reads, unsubscribe } = observed(10);
    await vi.advanceTimersByTimeAsync(1000);
    invalidateLive(client, { queryKey: KEY });
    await vi.advanceTimersByTimeAsync(GATHER_MS);
    invalidateLive(client, { queryKey: KEY });
    await vi.advanceTimersByTimeAsync(20);
    unsubscribe();
    client.removeQueries({ queryKey: KEY });
    await vi.advanceTimersByTimeAsync(5000);
    expect(reads).toHaveLength(2);
  });

  it("limits each matched query of a prefix on its own", async () => {
    const client = new QueryClient();
    const calls: string[] = [];
    const unsubscribes = (["a", "b"] as const).map((name) =>
      new QueryObserver(client, {
        queryKey: ["demo", "agents", name],
        staleTime: Infinity,
        queryFn: () => {
          calls.push(name);
          return Promise.resolve(calls.length);
        },
      }).subscribe(() => undefined),
    );
    await vi.advanceTimersByTimeAsync(1000);
    calls.length = 0;
    invalidateLive(client, { queryKey: ["demo", "agents"] });
    await vi.advanceTimersByTimeAsync(GATHER_MS);
    invalidateLive(client, { queryKey: ["demo", "agents"] });
    await vi.advanceTimersByTimeAsync(5000);
    expect(calls.sort()).toEqual(["a", "a", "b", "b"]);
    for (const unsubscribe of unsubscribes) unsubscribe();
  });

  it("runs on the browser clock when no test clock is set", async () => {
    const client = new QueryClient();
    const queryFn = vi.fn(() => Promise.resolve(1));
    const unsubscribe = new QueryObserver(client, {
      queryKey: KEY,
      staleTime: Infinity,
      queryFn,
    }).subscribe(() => undefined);
    await vi.advanceTimersByTimeAsync(1000);
    invalidateLive(client, { queryKey: KEY });
    await vi.advanceTimersByTimeAsync(100);
    expect(queryFn).toHaveBeenCalledTimes(2);
    invalidateLive(client, { queryKey: KEY });
    await vi.advanceTimersByTimeAsync(HEAVY_READ_WINDOW_MS);
    expect(queryFn).toHaveBeenCalledTimes(3);
    unsubscribe();
  });

  it("answers the frames of one commit with one read that starts after them all", async () => {
    const { client, reads, unsubscribe } = observed(10);
    await vi.advanceTimersByTimeAsync(1000);
    for (let i = 0; i < 5; i += 1) {
      invalidateLive(client, { queryKey: KEY });
      await vi.advanceTimersByTimeAsync(3);
    }
    await vi.advanceTimersByTimeAsync(10_000);
    expect(reads).toHaveLength(2);
    unsubscribe();
  });

  it("gives the heavy reads the long window and every other read the short one", () => {
    expect(readWindow(["demo", "needs-you"])).toBe(HEAVY_READ_WINDOW_MS);
    expect(readWindow(["demo", "agents", "bar"])).toBe(HEAVY_READ_WINDOW_MS);
    expect(readWindow(["demo", "messages"])).toBe(READ_WINDOW_MS);
  });

  it("marks the query stale when the screen left before its queued read and a read in flight cleared the mark", async () => {
    const { client, reads, unsubscribe } = observed(null);
    reads[0]?.finish();
    await vi.advanceTimersByTimeAsync(1000);
    invalidateLive(client, { queryKey: KEY });
    await vi.advanceTimersByTimeAsync(GATHER_MS);
    invalidateLive(client, { queryKey: KEY });
    reads[1]?.finish();
    await vi.advanceTimersByTimeAsync(0);
    unsubscribe();
    expect(client.getQueryState(KEY)?.isInvalidated).toBe(false);
    await vi.advanceTimersByTimeAsync(HEAVY_READ_WINDOW_MS);
    expect(reads).toHaveLength(2);
    expect(client.getQueryState(KEY)?.isInvalidated).toBe(true);
  });

  it("marks a load stale that a route started before its screen and a frame overtook", async () => {
    const client = new QueryClient();
    let finish: () => void = () => undefined;
    const load = client.query({
      queryKey: KEY,
      queryFn: () =>
        new Promise<number>((resolve) => {
          finish = () => {
            resolve(1);
          };
        }),
    });
    await vi.advanceTimersByTimeAsync(0);
    invalidateLive(client, { queryKey: KEY });
    await vi.advanceTimersByTimeAsync(100);
    finish();
    await load;
    await vi.advanceTimersByTimeAsync(0);
    expect(client.getQueryData(KEY)).toBe(1);
    expect(client.getQueryState(KEY)?.isInvalidated).toBe(true);
  });
});

describe("a frame that the cache already shows", () => {
  beforeEach(() => {
    vi.useFakeTimers({ now: 0 });
  });
  afterEach(() => {
    vi.useRealTimers();
  });

  it("is confirmed by one later read and leaves the answer proven until then", async () => {
    const { client, reads, unsubscribe } = observed(10);
    await vi.advanceTimersByTimeAsync(1000);
    patchLive(client, KEY, () => 7);
    invalidateLive(client, { queryKey: KEY }, { confirm: true });
    invalidateLive(client, { queryKey: KEY }, { confirm: true });
    await vi.advanceTimersByTimeAsync(CONFIRM_MS - 1);
    expect(reads).toHaveLength(1);
    expect(settledData(client, KEY)).toBe(7);
    await vi.advanceTimersByTimeAsync(20);
    expect(reads).toHaveLength(2);
    expect(client.getQueryData(KEY)).toBe(2);
    unsubscribe();
  });

  it("is read soon when an older answer is on its way, which replaces it", async () => {
    const { client, reads, unsubscribe } = observed(null);
    reads[0]?.finish();
    await vi.advanceTimersByTimeAsync(1000);
    void client.refetchQueries({ queryKey: KEY });
    patchLive(client, KEY, () => 7);
    invalidateLive(client, { queryKey: KEY }, { confirm: true });
    reads[1]?.finish();
    await vi.advanceTimersByTimeAsync(GATHER_MS);
    expect(reads).toHaveLength(3);
    unsubscribe();
  });

  it("marks an answer without an observer stale, as nothing confirms it", () => {
    const client = new QueryClient();
    client.setQueryData(KEY, 1);
    invalidateLive(client, { queryKey: KEY }, { confirm: true });
    expect(client.getQueryState(KEY)?.isInvalidated).toBe(true);
    patchLive(client, KEY, () => 2);
    expect(client.getQueryData(KEY)).toBe(2);
    expect(client.getQueryState(KEY)?.isInvalidated).toBe(true);
    expect(settledData(client, KEY)).toBeUndefined();
  });

  it("puts nothing into a query that holds no answer", () => {
    const client = new QueryClient();
    patchLive(client, KEY, () => 2);
    expect(client.getQueryState(KEY)).toBeUndefined();
  });
});

describe("a hidden page", () => {
  beforeEach(() => {
    vi.useFakeTimers({ now: 0 });
  });
  afterEach(() => {
    vi.useRealTimers();
  });

  it("starts no read and reads each stale query once when it shows again", async () => {
    const view = page();
    const { client, reads, unsubscribe } = observed(10, view);
    await vi.advanceTimersByTimeAsync(1000);
    view.show(false);
    for (let i = 0; i < 20; i += 1) {
      invalidateLive(client, { queryKey: KEY });
      await vi.advanceTimersByTimeAsync(5_000);
    }
    expect(reads).toHaveLength(1);
    expect(settledData(client, KEY)).toBeUndefined();
    view.show(true);
    await vi.advanceTimersByTimeAsync(20_000);
    expect(reads).toHaveLength(2);
    expect(client.getQueryState(KEY)?.isInvalidated).toBe(false);
    view.show(false);
    view.show(true);
    await vi.advanceTimersByTimeAsync(20_000);
    expect(reads).toHaveLength(2);
    unsubscribe();
  });

  it("keeps the frame that came during a read until the page shows again", async () => {
    const view = page();
    const { client, reads, unsubscribe } = observed(null, view);
    reads[0]?.finish();
    await vi.advanceTimersByTimeAsync(1000);
    invalidateLive(client, { queryKey: KEY });
    await vi.advanceTimersByTimeAsync(GATHER_MS);
    invalidateLive(client, { queryKey: KEY });
    view.show(false);
    reads[1]?.finish();
    await vi.advanceTimersByTimeAsync(20_000);
    expect(reads).toHaveLength(2);
    view.show(true);
    await vi.advanceTimersByTimeAsync(GATHER_MS);
    expect(reads).toHaveLength(3);
    unsubscribe();
  });

  it("starts a read that more than its own screen uses, which answers the frames it kept too", async () => {
    const view = page();
    const { client, reads, unsubscribe } = observed(10, view);
    await vi.advanceTimersByTimeAsync(1000);
    view.show(false);
    invalidateLive(client, { queryKey: KEY });
    await vi.advanceTimersByTimeAsync(5_000);
    invalidateLive(client, { queryKey: KEY }, { whileHidden: true });
    await vi.advanceTimersByTimeAsync(5_000);
    expect(reads).toHaveLength(2);
    view.show(true);
    await vi.advanceTimersByTimeAsync(5_000);
    expect(reads).toHaveLength(2);
    unsubscribe();
  });
});
