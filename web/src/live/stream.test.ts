import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";
import { nextDelay } from "./backoff";
import type { EventEnvelope } from "./envelope";
import { ApiError } from "../api/errors";
import {
  DEAD_AFTER_MS,
  startStream,
  type StreamHandle,
  type Transport,
} from "./stream";

beforeEach(() => {
  vi.useFakeTimers();
});
afterEach(() => {
  vi.useRealTimers();
});

const frame = (seq: number, type = "task.created") =>
  `id: ${String(seq)}\ndata: ${JSON.stringify({
    kind: "event",
    seq,
    type,
    actor: "frontend/ui",
    task: "T-1",
    proposal: null,
    workspace: null,
    revision: null,
    data: {},
    created_at: 1_760_000_000_000,
  })}\n\n`;
/** A `workspace_changed` frame has no `seq` and no `id` line, because the daemon never stores it. */
const live = () =>
  `data: ${JSON.stringify({
    kind: "workspace_changed",
    workspace: "ws-1",
    task: "T-1",
    worker: "frontend/ui",
    base: "r1",
    files: [],
    summary: "no changes",
    last_activity_at: 1_760_000_000_000,
    checkpoints: [],
    proposal: null,
    stalled: false,
    edits_after_version: null,
    check_run: null,
  })}\n\n`;
/** An `agent_presence_changed` frame is live too: no `seq`, no `id` line. */
const presence = () =>
  `data: ${JSON.stringify({
    kind: "agent_presence_changed",
    agent: "frontend",
    presence: "idle",
  })}\n\n`;
/** A `worker_output` frame is live as well. */
const step = () =>
  `data: ${JSON.stringify({
    kind: "worker_output",
    agent: "web-worker",
    step: "tool_use",
    tool: "Bash",
    text_length: null,
  })}\n\n`;
/** A `message_pushed` frame is live as well. */
const pushed = () =>
  `data: ${JSON.stringify({
    kind: "message_pushed",
    message: "m-210",
    thread: "m-208",
    agent: "backend",
  })}\n\n`;
/** A `checks_output` frame is live as well. */
const output = () =>
  `data: ${JSON.stringify({
    kind: "checks_output",
    run: "cr-4",
    position: 0,
    name: "test",
    setup: false,
    log_bytes: 12,
    running: true,
  })}\n\n`;
/** A `direct_change_queue_changed` frame is live as well. */
const queued = () =>
  `data: ${JSON.stringify({
    kind: "direct_change_queue_changed",
    changeset: "C-40",
  })}\n\n`;
/** A `needs_you_changed` frame is live as well. */
const waited = () =>
  `data: ${JSON.stringify({ kind: "needs_you_changed", project: "demo" })}\n\n`;
const snap = (seq: number) =>
  `data: ${JSON.stringify({ kind: "snapshot", seq, workspaces: [] })}\n\n`;
const label = (e: EventEnvelope) => {
  if (e.kind === "workspace_changed") {
    return "live";
  }
  if (e.kind === "agent_presence_changed") {
    return `presence ${e.agent} ${e.presence}`;
  }
  if (e.kind === "worker_output") {
    return `step ${e.agent} ${e.step}`;
  }
  if (e.kind === "message_pushed") {
    return `pushed ${e.message} ${e.agent}`;
  }
  if (e.kind === "checks_output") {
    return `output ${e.run} ${String(e.log_bytes)}`;
  }
  if (e.kind === "direct_change_queue_changed") {
    return `queued ${e.changeset}`;
  }
  if (e.kind === "worker_queue_changed") {
    return `start queue ${String(e.count)}`;
  }
  if (e.kind === "needs_you_changed") {
    return `needs you ${e.project}`;
  }
  return `event ${String(e.seq)}`;
};

/** An in-memory connection the test feeds by hand. */
class Pipe {
  private queue: string[] = [];
  private waiting: ((r: IteratorResult<string>) => void) | null = null;
  private failure: ((e: Error) => void) | null = null;
  closed = false;

  push(chunk: string): void {
    if (this.waiting) {
      const resolve = this.waiting;
      this.waiting = null;
      this.failure = null;
      resolve({ done: false, value: chunk });
    } else {
      this.queue.push(chunk);
    }
  }

  end(): void {
    this.closed = true;
    this.waiting?.({ done: true, value: undefined });
    this.waiting = null;
  }

  fail(): void {
    this.failure?.(new Error("reset"));
    this.waiting = null;
  }

  iterable(): AsyncIterable<string> {
    return {
      [Symbol.asyncIterator]: () => ({
        next: () => {
          const chunk = this.queue.shift();
          if (chunk !== undefined) {
            return Promise.resolve({ done: false, value: chunk });
          }
          if (this.closed) {
            return Promise.resolve({ done: true, value: undefined });
          }
          return new Promise<IteratorResult<string>>((resolve, reject) => {
            this.waiting = resolve;
            this.failure = reject;
          });
        },
      }),
    };
  }
}

function harness(opts: { failOpens?: number; failWith?: Error } = {}) {
  const pipes: Pipe[] = [];
  const cursors: (number | null)[] = [];
  const log: string[] = [];
  const events: EventEnvelope[] = [];
  const delays: number[] = [];
  let failOpens = opts.failOpens ?? 0;
  const transport: Transport = (last) => {
    cursors.push(last);
    if (failOpens > 0) {
      failOpens -= 1;
      return Promise.reject(opts.failWith ?? new Error("refused"));
    }
    const pipe = new Pipe();
    pipes.push(pipe);
    return Promise.resolve(pipe.iterable());
  };
  const handle: StreamHandle = startStream({
    transport,
    random: () => 0,
    handlers: {
      onOpen: () => log.push("open"),
      onEvent: (e) => {
        events.push(e);
        log.push(label(e));
      },
      onDrop: (delayMs) => {
        log.push("drop");
        delays.push(delayMs);
      },
      onResync: () => log.push("resync"),
      onAuthRequired: () => log.push("auth required"),
      onProjectGone: () => log.push("project gone"),
    },
  });
  return { pipes, cursors, log, events, delays, handle };
}

describe("startStream", () => {
  it("opens with no cursor, reports open on the first frame and applies events in order", async () => {
    const h = harness();
    await vi.advanceTimersByTimeAsync(0);
    expect(h.cursors).toEqual([null]);
    h.pipes[0]?.push(frame(1) + frame(2));
    await vi.advanceTimersByTimeAsync(0);
    expect(h.log).toEqual(["open", "event 1", "event 2"]);
    h.handle.stop();
  });

  it("reconnects with the last applied seq and applies no event twice", async () => {
    const h = harness();
    await vi.advanceTimersByTimeAsync(0);
    h.pipes[0]?.push(frame(4) + frame(5) + frame(5) + frame(3));
    await vi.advanceTimersByTimeAsync(0);
    h.pipes[0]?.fail();
    await vi.advanceTimersByTimeAsync(0);
    expect(h.log.at(-1)).toBe("drop");
    await vi.advanceTimersByTimeAsync(nextDelay(0, () => 0));
    expect(h.cursors).toEqual([null, 5]);
    h.pipes[1]?.push(frame(5) + frame(6));
    await vi.advanceTimersByTimeAsync(0);
    expect(h.events.map(label)).toEqual(["event 4", "event 5", "event 6"]);
    expect(h.log).toEqual([
      "open",
      "event 4",
      "event 5",
      "drop",
      "open",
      "event 6",
    ]);
    h.handle.stop();
  });

  it("reports each backoff delay with the drop, and retry starts the next attempt at once", async () => {
    const h = harness({ failOpens: 3 });
    await vi.advanceTimersByTimeAsync(0);
    expect(h.delays).toEqual([nextDelay(0, () => 0)]);
    await vi.advanceTimersByTimeAsync(nextDelay(0, () => 0));
    expect(h.delays).toEqual([nextDelay(0, () => 0), nextDelay(1, () => 0)]);
    h.handle.retry();
    await vi.advanceTimersByTimeAsync(0);
    expect(h.cursors).toHaveLength(3);
    expect(h.delays.at(-1)).toBe(nextDelay(2, () => 0));
    h.handle.retry();
    await vi.advanceTimersByTimeAsync(0);
    h.pipes[0]?.push(frame(1));
    await vi.advanceTimersByTimeAsync(0);
    expect(h.log.at(-1)).toBe("event 1");
    h.handle.retry();
    await vi.advanceTimersByTimeAsync(0);
    expect(h.cursors).toHaveLength(4);
    h.handle.stop();
  });

  it("reconnects when the server ends the stream", async () => {
    const h = harness();
    await vi.advanceTimersByTimeAsync(0);
    h.pipes[0]?.push(frame(1));
    h.pipes[0]?.end();
    await vi.advanceTimersByTimeAsync(1000);
    expect(h.cursors).toEqual([null, 1]);
    h.handle.stop();
  });

  it("treats 45 seconds of silence as a dead connection", async () => {
    const h = harness();
    await vi.advanceTimersByTimeAsync(0);
    h.pipes[0]?.push(": keep-alive\n\n");
    await vi.advanceTimersByTimeAsync(DEAD_AFTER_MS - 1);
    expect(h.log).toEqual(["open"]);
    await vi.advanceTimersByTimeAsync(1);
    expect(h.log).toEqual(["open", "drop"]);
    await vi.advanceTimersByTimeAsync(1000);
    expect(h.cursors).toHaveLength(2);
    h.handle.stop();
  });

  it("keeps a connection alive while keep-alive comments arrive", async () => {
    const h = harness();
    await vi.advanceTimersByTimeAsync(0);
    for (let i = 0; i < 6; i += 1) {
      h.pipes[0]?.push(": keep-alive\n\n");
      await vi.advanceTimersByTimeAsync(15_000);
    }
    expect(h.log).toEqual(["open"]);
    h.handle.stop();
  });

  it("backs off after failed opens and resets after a healthy connection", async () => {
    const h = harness({ failOpens: 2 });
    await vi.advanceTimersByTimeAsync(0);
    expect(h.cursors).toHaveLength(1);
    await vi.advanceTimersByTimeAsync(499);
    expect(h.cursors).toHaveLength(1);
    await vi.advanceTimersByTimeAsync(1);
    expect(h.cursors).toHaveLength(2);
    await vi.advanceTimersByTimeAsync(999);
    expect(h.cursors).toHaveLength(2);
    await vi.advanceTimersByTimeAsync(1);
    expect(h.cursors).toHaveLength(3);
    h.pipes[0]?.push(frame(1));
    h.pipes[0]?.end();
    await vi.advanceTimersByTimeAsync(499);
    expect(h.cursors).toHaveLength(3);
    await vi.advanceTimersByTimeAsync(1);
    expect(h.cursors).toHaveLength(4);
    h.handle.stop();
  });

  it("applies a snapshot every time and ignores garbage frames", async () => {
    const h = harness();
    await vi.advanceTimersByTimeAsync(0);
    h.pipes[0]?.push(
      'data: not json\n\ndata: {"seq":1}\n\ndata: {"seq":2,"type":"task.created"}\n\n',
    );
    h.pipes[0]?.push(frame(3) + snap(3) + snap(3));
    await vi.advanceTimersByTimeAsync(0);
    expect(h.events.map((e) => (e.kind === "event" ? e.type : e.kind))).toEqual(
      ["task.created", "snapshot", "snapshot"],
    );
    h.pipes[0]?.end();
    await vi.advanceTimersByTimeAsync(1000);
    expect(h.cursors.at(-1)).toBe(3);
    h.handle.stop();
  });

  it("stops during a connection and during the wait, and opens nothing more", async () => {
    const h = harness();
    await vi.advanceTimersByTimeAsync(0);
    h.pipes[0]?.push(frame(1));
    await vi.advanceTimersByTimeAsync(0);
    h.handle.stop();
    await vi.advanceTimersByTimeAsync(60_000);
    expect(h.cursors).toHaveLength(1);
    expect(h.log).toEqual(["open", "event 1"]);

    const w = harness();
    await vi.advanceTimersByTimeAsync(0);
    w.pipes[0]?.end();
    await vi.advanceTimersByTimeAsync(0);
    w.handle.stop();
    await vi.advanceTimersByTimeAsync(60_000);
    expect(w.cursors).toHaveLength(1);
  });

  it("gives up waiting on a transport that never answers", async () => {
    const cursors: (number | null)[] = [];
    const drops: string[] = [];
    const handle = startStream({
      transport: (last) => {
        cursors.push(last);
        return new Promise<AsyncIterable<string>>(() => undefined);
      },
      random: () => 0,
      handlers: {
        onOpen: () => undefined,
        onEvent: () => undefined,
        onDrop: () => drops.push("drop"),
        onResync: () => undefined,
      },
    });
    await vi.advanceTimersByTimeAsync(DEAD_AFTER_MS);
    expect(drops).toEqual(["drop"]);
    handle.stop();
  });

  it("uses Math.random for jitter by default", async () => {
    const handle = startStream({
      transport: () => Promise.reject(new Error("no")),
      handlers: {
        onOpen: () => undefined,
        onEvent: () => undefined,
        onDrop: () => undefined,
        onResync: () => undefined,
      },
    });
    await vi.advanceTimersByTimeAsync(0);
    handle.stop();
  });

  it("delivers every workspace_changed frame, which has no seq and never moves the cursor", async () => {
    const h = harness();
    await vi.advanceTimersByTimeAsync(0);
    h.pipes[0]?.push(live());
    await vi.advanceTimersByTimeAsync(0);
    h.pipes[0]?.end();
    await vi.advanceTimersByTimeAsync(1000);
    expect(h.cursors).toEqual([null, null]);
    h.pipes[1]?.push(frame(4) + live() + live() + frame(5));
    await vi.advanceTimersByTimeAsync(0);
    expect(h.log).toEqual([
      "open",
      "live",
      "drop",
      "open",
      "event 4",
      "live",
      "live",
      "event 5",
    ]);
    h.pipes[1]?.end();
    await vi.advanceTimersByTimeAsync(1000);
    expect(h.cursors).toEqual([null, null, 5]);
    h.handle.stop();
  });

  it("delivers every agent_presence_changed frame without moving the cursor", async () => {
    const h = harness();
    await vi.advanceTimersByTimeAsync(0);
    h.pipes[0]?.push(frame(4) + presence() + frame(5) + presence());
    await vi.advanceTimersByTimeAsync(0);
    expect(h.log).toEqual([
      "open",
      "event 4",
      "presence frontend idle",
      "event 5",
      "presence frontend idle",
    ]);
    h.pipes[0]?.end();
    await vi.advanceTimersByTimeAsync(1000);
    expect(h.cursors).toEqual([null, 5]);
    h.handle.stop();
  });

  it("delivers every worker_output frame without moving the cursor", async () => {
    const h = harness();
    await vi.advanceTimersByTimeAsync(0);
    h.pipes[0]?.push(frame(4) + step() + frame(5));
    await vi.advanceTimersByTimeAsync(0);
    expect(h.log).toEqual([
      "open",
      "event 4",
      "step web-worker tool_use",
      "event 5",
    ]);
    h.pipes[0]?.end();
    await vi.advanceTimersByTimeAsync(1000);
    expect(h.cursors).toEqual([null, 5]);
    h.handle.stop();
  });

  it("delivers a message_pushed frame without moving the cursor", async () => {
    const h = harness();
    await vi.advanceTimersByTimeAsync(0);
    h.pipes[0]?.push(frame(4) + pushed() + frame(5));
    await vi.advanceTimersByTimeAsync(0);
    expect(h.log).toEqual([
      "open",
      "event 4",
      "pushed m-210 backend",
      "event 5",
    ]);
    h.pipes[0]?.end();
    await vi.advanceTimersByTimeAsync(1000);
    expect(h.cursors).toEqual([null, 5]);
    h.handle.stop();
  });

  it("delivers a checks_output frame without moving the cursor", async () => {
    const h = harness();
    await vi.advanceTimersByTimeAsync(0);
    h.pipes[0]?.push(frame(4) + output() + frame(5));
    await vi.advanceTimersByTimeAsync(0);
    expect(h.log).toEqual(["open", "event 4", "output cr-4 12", "event 5"]);
    h.pipes[0]?.end();
    await vi.advanceTimersByTimeAsync(1000);
    expect(h.cursors).toEqual([null, 5]);
    h.handle.stop();
  });

  it("delivers a direct_change_queue_changed frame without moving the cursor", async () => {
    const h = harness();
    await vi.advanceTimersByTimeAsync(0);
    h.pipes[0]?.push(frame(4) + queued() + frame(5) + queued());
    await vi.advanceTimersByTimeAsync(0);
    expect(h.log).toEqual([
      "open",
      "event 4",
      "queued C-40",
      "event 5",
      "queued C-40",
    ]);
    h.pipes[0]?.end();
    await vi.advanceTimersByTimeAsync(1000);
    expect(h.cursors).toEqual([null, 5]);
    h.handle.stop();
  });

  it("delivers a needs_you_changed frame without moving the cursor", async () => {
    const h = harness();
    await vi.advanceTimersByTimeAsync(0);
    h.pipes[0]?.push(frame(4) + waited() + frame(5) + waited());
    await vi.advanceTimersByTimeAsync(0);
    expect(h.log).toEqual([
      "open",
      "event 4",
      "needs you demo",
      "event 5",
      "needs you demo",
    ]);
    h.pipes[0]?.end();
    await vi.advanceTimersByTimeAsync(1000);
    expect(h.cursors).toEqual([null, 5]);
    h.handle.stop();
  });

  it("asks for a resync when a stored seq is skipped, then applies the event", async () => {
    const h = harness();
    await vi.advanceTimersByTimeAsync(0);
    h.pipes[0]?.push(frame(1) + frame(2) + frame(5) + frame(6));
    await vi.advanceTimersByTimeAsync(0);
    expect(h.log).toEqual([
      "open",
      "event 1",
      "event 2",
      "resync",
      "event 5",
      "event 6",
    ]);
    h.handle.stop();
  });

  it("measures a gap from the cursor a snapshot set", async () => {
    const h = harness();
    await vi.advanceTimersByTimeAsync(0);
    h.pipes[0]?.push(snap(7) + frame(8) + frame(10));
    await vi.advanceTimersByTimeAsync(0);
    expect(h.log).toEqual(["open", "event 7", "event 8", "resync", "event 10"]);
    h.handle.stop();
  });

  it("drops the cursor and asks for a resync when the daemon refuses it", async () => {
    const h = harness({
      failOpens: 1,
      failWith: new ApiError("invalid_last_event_id", "unknown seq"),
    });
    await vi.advanceTimersByTimeAsync(0);
    expect(h.log).toEqual(["resync", "drop"]);
    await vi.advanceTimersByTimeAsync(1000);
    expect(h.cursors).toEqual([null, null]);
    h.handle.stop();
  });

  it("stops for good and asks for sign-in when the daemon answers auth_required", async () => {
    const h = harness({
      failOpens: 5,
      failWith: new ApiError("auth_required", "signed out"),
    });
    await vi.advanceTimersByTimeAsync(0);
    expect(h.log).toEqual(["auth required"]);
    await vi.advanceTimersByTimeAsync(60_000);
    h.handle.retry();
    await vi.advanceTimersByTimeAsync(0);
    expect(h.cursors).toEqual([null]);
    expect(h.log).toEqual(["auth required"]);
  });

  it("stops for good when the daemon answers project_not_found", async () => {
    const h = harness({
      failOpens: 5,
      failWith: new ApiError("project_not_found", "removed"),
    });
    await vi.advanceTimersByTimeAsync(0);
    expect(h.log).toEqual(["project gone"]);
    await vi.advanceTimersByTimeAsync(60_000);
    h.handle.retry();
    await vi.advanceTimersByTimeAsync(0);
    expect(h.cursors).toEqual([null]);
    expect(h.log).toEqual(["project gone"]);
  });

  it("stops quietly on auth_required without a sign-in handler", async () => {
    const transport: Transport = () =>
      Promise.reject(new ApiError("auth_required", "signed out"));
    const opens = vi.fn(transport);
    const onDrop = vi.fn();
    startStream({
      transport: opens,
      handlers: {
        onOpen: () => undefined,
        onEvent: () => undefined,
        onDrop,
        onResync: () => undefined,
      },
    });
    await vi.advanceTimersByTimeAsync(60_000);
    expect(opens).toHaveBeenCalledOnce();
    expect(onDrop).not.toHaveBeenCalled();
  });

  it("keeps the cursor and asks for no resync when an open fails for any other reason", async () => {
    const h = harness({
      failOpens: 1,
      failWith: new ApiError("project_unavailable", "down"),
    });
    await vi.advanceTimersByTimeAsync(0);
    expect(h.log).toEqual(["drop"]);
    h.handle.stop();
  });

  it("applies nothing from a chunk that settles as the stream stops", async () => {
    const h = harness();
    await vi.advanceTimersByTimeAsync(0);
    h.pipes[0]?.push(frame(1));
    await vi.advanceTimersByTimeAsync(0);
    h.pipes[0]?.push(frame(2));
    h.handle.stop();
    await vi.advanceTimersByTimeAsync(0);
    expect(h.log).toEqual(["open", "event 1"]);
  });
});
