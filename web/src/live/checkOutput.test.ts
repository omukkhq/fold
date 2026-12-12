import { QueryClient, QueryObserver } from "@tanstack/react-query";
import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";
import { keys } from "../api/keys";
import {
  browserEnv,
  LIVE_LOG_INTERVAL_MS,
  refreshCheckRun,
  refreshCheckRunNow,
  watchLiveLog,
  type LiveLogEnv,
} from "./checkOutput";
import { isEventEnvelope, type ChecksOutput } from "./envelope";

const slug = "demo";
const key = keys.checkRun(slug, "cr-4");

function frame(fields: Record<string, unknown> = {}): ChecksOutput {
  const value = {
    kind: "checks_output",
    run: "cr-4",
    position: 1,
    name: "test",
    setup: false,
    log_bytes: 12,
    running: true,
    ...fields,
  };
  if (!isEventEnvelope(value)) {
    throw new Error("not a checks_output frame");
  }
  return value;
}

/** A clock, a tab and a timer that only the test moves. */
function manual() {
  let time = 1_000_000;
  let shown = true;
  const listeners = new Set<() => void>();
  const timers: { at: number; run: () => void }[] = [];
  const env: LiveLogEnv = {
    now: () => time,
    visible: () => shown,
    onVisibility: (listener) => {
      listeners.add(listener);
      return () => {
        listeners.delete(listener);
      };
    },
    after: (run, ms) => {
      const timer = { at: time + ms, run };
      timers.push(timer);
      return () => {
        timers.splice(timers.indexOf(timer), 1);
      };
    },
  };
  return {
    env,
    armed: () => timers.length,
    advance(ms: number) {
      const end = time + ms;
      for (;;) {
        const next = timers
          .filter((timer) => timer.at <= end)
          .sort((a, b) => a.at - b.at)[0];
        if (!next) break;
        timers.splice(timers.indexOf(next), 1);
        time = next.at;
        next.run();
      }
      time = end;
    },
    visibility(visible: boolean) {
      shown = visible;
      for (const listener of [...listeners]) listener();
    },
    listening: () => listeners.size,
  };
}

const output = (bytes: number) => ({
  running: { position: 1, log_bytes: bytes },
});

let client: QueryClient;

beforeEach(() => {
  client = new QueryClient();
});

/** An observed read of the run whose every fetch waits until the test answers it. */
function observe() {
  const answers: ((bytes: number) => void)[] = [];
  let signals = 0;
  let aborted = 0;
  const observer = new QueryObserver(client, {
    queryKey: key,
    queryFn: ({ signal }) => {
      signals += 1;
      signal.addEventListener("abort", () => {
        aborted += 1;
      });
      return new Promise<ReturnType<typeof output>>((resolve) => {
        answers.push((bytes) => {
          resolve(output(bytes));
        });
      });
    },
    staleTime: Infinity,
  });
  const stop = observer.subscribe(() => {});
  return {
    reads: () => signals,
    aborted: () => aborted,
    async answer(bytes: number) {
      await vi.waitFor(() => {
        expect(answers.length).toBeGreaterThan(0);
      });
      answers.shift()?.(bytes);
    },
    /** Answers every read that is under way or asked for next. */
    async settled(bytes: number) {
      await this.answer(bytes);
      await idle();
    },
    stop,
  };
}

const held = () =>
  client.getQueryData<ReturnType<typeof output>>(key)?.running.log_bytes;
const idle = () =>
  vi.waitFor(() => {
    expect(client.isFetching()).toBe(0);
  });

/** The first read of a run, answered, so that later reads are the ones a notice asks for. */
async function loaded() {
  const read = observe();
  await read.settled(1);
  return read;
}

describe("the read of a running log", () => {
  it("reads at the first notice, then once at the end of the interval for the notices between", async () => {
    const clock = manual();
    const read = await loaded();
    watchLiveLog(client, slug, "cr-4", true, clock.env);
    refreshCheckRun(client, slug, frame({ log_bytes: 10 }), clock.env);
    await read.settled(10);
    expect(read.reads()).toBe(2);
    clock.advance(1_000);
    for (const bytes of [20, 30, 40]) {
      refreshCheckRun(client, slug, frame({ log_bytes: bytes }), clock.env);
    }
    expect(read.reads()).toBe(2);
    expect(clock.armed()).toBe(1);
    clock.advance(LIVE_LOG_INTERVAL_MS - 1_001);
    expect(read.reads()).toBe(2);
    clock.advance(1);
    await read.settled(40);
    expect(read.reads()).toBe(3);
    expect(held()).toBe(40);
    expect(clock.armed()).toBe(0);
    clock.advance(10 * LIVE_LOG_INTERVAL_MS);
    expect(read.reads()).toBe(3);
    read.stop();
  });

  it("reads at once for a notice that comes after the interval", async () => {
    const clock = manual();
    const read = await loaded();
    watchLiveLog(client, slug, "cr-4", true, clock.env);
    refreshCheckRun(client, slug, frame({ log_bytes: 10 }), clock.env);
    await read.settled(10);
    clock.advance(LIVE_LOG_INTERVAL_MS);
    refreshCheckRun(client, slug, frame({ log_bytes: 20 }), clock.env);
    await read.settled(20);
    expect(read.reads()).toBe(3);
    expect(clock.armed()).toBe(0);
    read.stop();
  });

  it("reads nothing while the tab is hidden and once when it is visible again", async () => {
    const clock = manual();
    const read = await loaded();
    watchLiveLog(client, slug, "cr-4", true, clock.env);
    clock.visibility(false);
    refreshCheckRun(client, slug, frame({ log_bytes: 10 }), clock.env);
    refreshCheckRun(client, slug, frame({ log_bytes: 20 }), clock.env);
    clock.advance(10 * LIVE_LOG_INTERVAL_MS);
    expect(read.reads()).toBe(1);
    expect(clock.armed()).toBe(0);
    clock.visibility(true);
    await read.settled(20);
    expect(read.reads()).toBe(2);
    clock.visibility(false);
    clock.visibility(true);
    expect(read.reads()).toBe(2);
    read.stop();
  });

  it("checks the tab again when the interval ends", async () => {
    const clock = manual();
    const read = await loaded();
    watchLiveLog(client, slug, "cr-4", true, clock.env);
    refreshCheckRun(client, slug, frame({ log_bytes: 10 }), clock.env);
    await read.settled(10);
    clock.advance(1_000);
    refreshCheckRun(client, slug, frame({ log_bytes: 20 }), clock.env);
    expect(clock.armed()).toBe(1);
    clock.visibility(false);
    expect(clock.armed()).toBe(0);
    clock.advance(10 * LIVE_LOG_INTERVAL_MS);
    expect(read.reads()).toBe(2);
    clock.visibility(true);
    await read.settled(20);
    expect(read.reads()).toBe(3);
    read.stop();
  });

  it("reads nothing while no log follows the end, and once when one does", async () => {
    const clock = manual();
    const read = await loaded();
    const release = watchLiveLog(client, slug, "cr-4", false, clock.env);
    refreshCheckRun(client, slug, frame({ log_bytes: 10 }), clock.env);
    clock.advance(10 * LIVE_LOG_INTERVAL_MS);
    expect(read.reads()).toBe(1);
    release();
    watchLiveLog(client, slug, "cr-4", true, clock.env);
    await read.settled(10);
    expect(read.reads()).toBe(2);
    read.stop();
  });

  it("reads once for a notice that came while no log was on screen", async () => {
    const clock = manual();
    const read = await loaded();
    refreshCheckRun(client, slug, frame({ log_bytes: 10 }), clock.env);
    expect(read.reads()).toBe(1);
    watchLiveLog(client, slug, "cr-4", true, clock.env);
    await read.settled(10);
    expect(read.reads()).toBe(2);
    read.stop();
  });

  it("asks for no read when a log that follows leaves, and drops the read that waited", async () => {
    const clock = manual();
    const read = await loaded();
    const release = watchLiveLog(client, slug, "cr-4", true, clock.env);
    refreshCheckRun(client, slug, frame({ log_bytes: 10 }), clock.env);
    await read.settled(10);
    clock.advance(1_000);
    refreshCheckRun(client, slug, frame({ log_bytes: 20 }), clock.env);
    expect(clock.armed()).toBe(1);
    release();
    expect(clock.armed()).toBe(0);
    expect(clock.listening()).toBe(0);
    clock.advance(10 * LIVE_LOG_INTERVAL_MS);
    expect(read.reads()).toBe(2);
    read.stop();
  });

  it("follows while any of two logs of the run follows", async () => {
    const clock = manual();
    const read = await loaded();
    watchLiveLog(client, slug, "cr-4", false, clock.env);
    const second = watchLiveLog(client, slug, "cr-4", true, clock.env);
    refreshCheckRun(client, slug, frame({ log_bytes: 10 }), clock.env);
    await read.settled(10);
    expect(read.reads()).toBe(2);
    second();
    refreshCheckRun(client, slug, frame({ log_bytes: 20 }), clock.env);
    clock.advance(10 * LIVE_LOG_INTERVAL_MS);
    expect(read.reads()).toBe(2);
    read.stop();
  });

  it("reads at once for the end of a command, whatever else holds, and drops the read that waited", async () => {
    const clock = manual();
    const read = await loaded();
    watchLiveLog(client, slug, "cr-4", true, clock.env);
    refreshCheckRun(client, slug, frame({ log_bytes: 10 }), clock.env);
    await read.settled(10);
    clock.advance(1_000);
    refreshCheckRun(client, slug, frame({ log_bytes: 20 }), clock.env);
    expect(clock.armed()).toBe(1);
    clock.visibility(false);
    refreshCheckRun(client, slug, frame({ running: false }), clock.env);
    await read.settled(30);
    expect(read.reads()).toBe(3);
    expect(clock.armed()).toBe(0);
    clock.visibility(true);
    expect(read.reads()).toBe(3);
    read.stop();
  });

  it("reads at once for the end of a command that no log watches", async () => {
    const clock = manual();
    const read = await loaded();
    refreshCheckRun(client, slug, frame({ running: false }), clock.env);
    await read.settled(5);
    expect(read.reads()).toBe(2);
    read.stop();
  });

  it("reads at once on demand, and the next notice waits for the interval after it", async () => {
    const clock = manual();
    const read = await loaded();
    watchLiveLog(client, slug, "cr-4", false, clock.env);
    refreshCheckRunNow(client, slug, "cr-4", clock.env);
    await read.settled(10);
    expect(read.reads()).toBe(2);
    refreshCheckRunNow(client, slug, "cr-4", clock.env);
    await read.settled(11);
    expect(read.reads()).toBe(3);
    watchLiveLog(client, slug, "cr-4", true, clock.env);
    clock.advance(2_000);
    refreshCheckRun(client, slug, frame({ log_bytes: 50 }), clock.env);
    expect(read.reads()).toBe(3);
    clock.advance(LIVE_LOG_INTERVAL_MS - 2_000);
    await read.settled(50);
    expect(read.reads()).toBe(4);
    read.stop();
  });

  it("reads nothing when no screen reads the run", () => {
    const clock = manual();
    watchLiveLog(client, slug, "cr-4", true, clock.env);
    refreshCheckRun(client, slug, frame(), clock.env);
    expect(client.getQueryCache().getAll()).toEqual([]);
  });

  it("reads nothing when the cache already holds the output", async () => {
    const clock = manual();
    const read = observe();
    await read.settled(12);
    watchLiveLog(client, slug, "cr-4", true, clock.env);
    refreshCheckRun(client, slug, frame(), clock.env);
    refreshCheckRun(client, slug, frame({ log_bytes: 3 }), clock.env);
    expect(read.reads()).toBe(1);
    expect(clock.armed()).toBe(0);
    read.stop();
  });

  it("reads again for another command", async () => {
    const clock = manual();
    const read = observe();
    await read.settled(12);
    watchLiveLog(client, slug, "cr-4", true, clock.env);
    refreshCheckRun(client, slug, frame({ position: 2 }), clock.env);
    await read.settled(12);
    expect(read.reads()).toBe(2);
    read.stop();
  });

  it("reads only the run's own cache", async () => {
    const clock = manual();
    const invalidated: string[] = [];
    const original = client.invalidateQueries.bind(client);
    client.invalidateQueries = (filters, options) => {
      invalidated.push(JSON.stringify(filters?.queryKey));
      return original(filters, options);
    };
    const read = await loaded();
    invalidated.length = 0;
    watchLiveLog(client, slug, "cr-4", true, clock.env);
    refreshCheckRun(client, slug, frame({ log_bytes: 10 }), clock.env);
    await read.settled(10);
    expect(invalidated).toEqual([JSON.stringify(key)]);
    read.stop();
  });

  it("lets a slow read end and follows the reads asked for meanwhile with one more", async () => {
    const clock = manual();
    const read = await loaded();
    watchLiveLog(client, slug, "cr-4", true, clock.env);
    refreshCheckRun(client, slug, frame({ log_bytes: 10 }), clock.env);
    expect(read.reads()).toBe(2);
    refreshCheckRunNow(client, slug, "cr-4", clock.env);
    refreshCheckRunNow(client, slug, "cr-4", clock.env);
    await read.answer(10);
    await read.answer(30);
    await idle();
    expect(read.reads()).toBe(3);
    expect(read.aborted()).toBe(0);
    expect(held()).toBe(30);
    clock.advance(LIVE_LOG_INTERVAL_MS);
    refreshCheckRun(client, slug, frame({ log_bytes: 40 }), clock.env);
    await read.settled(40);
    expect(read.reads()).toBe(4);
    read.stop();
  });

  it("follows a read that was under way before the notice", async () => {
    const clock = manual();
    const read = observe();
    watchLiveLog(client, slug, "cr-4", true, clock.env);
    refreshCheckRun(client, slug, frame(), clock.env);
    await read.answer(5);
    await read.answer(12);
    await idle();
    expect(read.reads()).toBe(2);
    expect(held()).toBe(12);
    read.stop();
  });

  it("lets go of a run whose screen closed while its read was under way", async () => {
    const clock = manual();
    let answer: (bytes: number) => void = () => {};
    const stop = new QueryObserver(client, {
      queryKey: key,
      queryFn: () =>
        new Promise<ReturnType<typeof output>>((resolve) => {
          answer = (bytes) => {
            resolve(output(bytes));
          };
        }),
      staleTime: Infinity,
    }).subscribe(() => {});
    stop();
    expect(client.isFetching()).toBe(1);
    watchLiveLog(client, slug, "cr-4", true, clock.env);
    refreshCheckRun(client, slug, frame(), clock.env);
    // A loop that waits only for itself never lets a timer run.
    await new Promise((resolve) => {
      setTimeout(resolve, 0);
    });
    answer(12);
    await idle();
    expect(held()).toBe(12);
  });
});

describe("the browser's clock", () => {
  afterEach(() => {
    vi.useRealTimers();
    vi.unstubAllGlobals();
  });

  it("reads the time, runs a timer once and cancels it", () => {
    vi.useFakeTimers();
    vi.setSystemTime(5_000);
    expect(browserEnv.now()).toBe(5_000);
    const run = vi.fn();
    browserEnv.after(run, 100);
    vi.advanceTimersByTime(99);
    expect(run).not.toHaveBeenCalled();
    vi.advanceTimersByTime(1);
    expect(run).toHaveBeenCalledOnce();
    const never = vi.fn();
    browserEnv.after(never, 100)();
    vi.advanceTimersByTime(1_000);
    expect(never).not.toHaveBeenCalled();
  });

  it("follows the visibility of the document", () => {
    const listeners = new Set<() => void>();
    const document = {
      visibilityState: "visible",
      addEventListener: (_type: string, listener: () => void) => {
        listeners.add(listener);
      },
      removeEventListener: (_type: string, listener: () => void) => {
        listeners.delete(listener);
      },
    };
    vi.stubGlobal("document", document);
    expect(browserEnv.visible()).toBe(true);
    document.visibilityState = "hidden";
    expect(browserEnv.visible()).toBe(false);
    const listener = vi.fn();
    const stop = browserEnv.onVisibility(listener);
    expect(listeners.size).toBe(1);
    stop();
    expect(listeners.size).toBe(0);
  });

  it("counts as visible without a document", () => {
    expect(browserEnv.visible()).toBe(true);
    const stop = browserEnv.onVisibility(() => {});
    expect(() => {
      stop();
    }).not.toThrow();
  });
});
