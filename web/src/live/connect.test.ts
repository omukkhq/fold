import { QueryClient, QueryObserver } from "@tanstack/react-query";
import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";
import { ApiError } from "../api/errors";
import { keys } from "../api/keys";
import { connectProject } from "./connect";
import { setReadClock } from "./readLimit";
import { createLiveStatusStore } from "./status";
import type { Transport } from "./stream";

function workspace(summary: string) {
  return {
    workspace: "ws-1",
    task: "T-1",
    worker: "frontend/ui",
    base: "r1",
    files: [],
    summary,
    last_activity_at: 1_760_000_000_000,
    checkpoints: [],
    proposal: null,
    stalled: false,
    edits_after_version: null,
    check_run: null,
  };
}

function stored(seq: number, type: string): string {
  return `data: ${JSON.stringify({
    kind: "event",
    seq,
    type,
    actor: "frontend/ui",
    task: null,
    proposal: null,
    workspace: null,
    revision: null,
    data: {},
    created_at: 1_760_000_000_000,
  })}\n\n`;
}

beforeEach(() => {
  vi.useFakeTimers();
});
afterEach(() => {
  vi.useRealTimers();
});

describe("connectProject", () => {
  it("applies events to the cache and tracks the connection state", async () => {
    const client = new QueryClient();
    const status = createLiveStatusStore();
    status.set({ state: "reconnecting" });
    let release: () => void = () => undefined;
    const transport: Transport = () =>
      Promise.resolve(
        (async function* () {
          await Promise.resolve();
          yield `data: ${JSON.stringify({ kind: "snapshot", seq: 1, workspaces: [workspace("one")] })}\n\n`;
          yield `data: ${JSON.stringify({ kind: "workspace_changed", ...workspace("two") })}\n\n`;
          await new Promise<void>((resolve) => {
            release = resolve;
          });
        })(),
      );
    expect(status.getSnapshot().state).toBe("reconnecting");
    const handle = connectProject(client, "demo", transport, status, () => 42);
    expect(status.getSnapshot().state).toBe("connecting");
    await vi.advanceTimersByTimeAsync(0);
    expect(status.getSnapshot()).toEqual({
      state: "live",
      lastEventAt: 42,
      stateAsOf: 42,
      retryAt: null,
    });
    expect(client.getQueryData(keys.workspaceLive("demo", "ws-1"))).toEqual(
      workspace("two"),
    );
    release();
    await vi.advanceTimersByTimeAsync(0);
    expect(status.getSnapshot().state).toBe("reconnecting");
    // The first delay after a healthy connection is between half a second and a second.
    const retryAt = status.getSnapshot().retryAt ?? 0;
    expect(retryAt).toBeGreaterThanOrEqual(42 + 500);
    expect(retryAt).toBeLessThanOrEqual(42 + 1000);
    handle.retry();
    await vi.advanceTimersByTimeAsync(0);
    expect(status.getSnapshot()).toMatchObject({
      state: "live",
      retryAt: null,
    });
    handle.stop();
  });

  it("uses the system clock by default", async () => {
    const status = createLiveStatusStore();
    const handle = connectProject(
      new QueryClient(),
      "demo",
      () =>
        Promise.resolve(
          (async function* () {
            await Promise.resolve();
            yield stored(1, "x.y");
          })(),
        ),
      status,
    );
    await vi.advanceTimersByTimeAsync(0);
    expect(status.getSnapshot().lastEventAt).not.toBeNull();
    handle.stop();
  });

  it("keeps no clock tick for a worker step", async () => {
    const status = createLiveStatusStore();
    const handle = connectProject(
      new QueryClient(),
      "demo",
      () =>
        Promise.resolve(
          (async function* () {
            await Promise.resolve();
            yield `data: ${JSON.stringify({ kind: "worker_output", agent: "web-worker", step: "tool_use", tool: "Edit", text_length: null })}\n\n`;
            await new Promise<void>(() => undefined);
          })(),
        ),
      status,
      () => 42,
    );
    await vi.advanceTimersByTimeAsync(0);
    expect(status.getSnapshot()).toMatchObject({
      state: "live",
      lastEventAt: null,
    });
    handle.stop();
  });

  it("marks the stored events before each connection's snapshot as a replay", async () => {
    const seen: [string, boolean][] = [];
    let connection = 0;
    const transport: Transport = () => {
      connection += 1;
      const first = connection === 1;
      return Promise.resolve(
        (async function* () {
          await Promise.resolve();
          yield stored(first ? 1 : 3, "task.created");
          yield `data: ${JSON.stringify({ kind: "snapshot", seq: first ? 1 : 3, workspaces: [] })}\n\n`;
          yield stored(first ? 2 : 4, "task.updated");
          if (!first) {
            await new Promise<void>(() => undefined);
          }
        })(),
      );
    };
    const handle = connectProject(
      new QueryClient(),
      "demo",
      transport,
      createLiveStatusStore(),
      () => 42,
      undefined,
      undefined,
      (event, replay) => {
        seen.push([
          event.kind === "event" ? String(event.seq) : event.kind,
          replay,
        ]);
      },
    );
    await vi.advanceTimersByTimeAsync(0);
    handle.retry();
    await vi.advanceTimersByTimeAsync(0);
    expect(seen).toEqual([
      ["1", true],
      ["snapshot", false],
      ["2", false],
      ["3", true],
      ["snapshot", false],
      ["4", false],
    ]);
    handle.stop();
  });

  it("reads Needs you again after a reconnect that skips no stored event", async () => {
    const client = new QueryClient();
    let connection = 0;
    const transport: Transport = () => {
      connection += 1;
      const first = connection === 1;
      return Promise.resolve(
        (async function* () {
          await Promise.resolve();
          yield `data: ${JSON.stringify({ kind: "snapshot", seq: 1, workspaces: [] })}\n\n`;
          if (!first) {
            await new Promise<void>(() => undefined);
          }
        })(),
      );
    };
    const handle = connectProject(
      client,
      "demo",
      transport,
      createLiveStatusStore(),
    );
    await vi.advanceTimersByTimeAsync(0);
    // Read while the stream is down, when a `needs_you_changed` frame would be lost.
    client.setQueryData(keys.needsYou("demo"), { items: [] });
    client.setQueryData(keys.needsYou("other"), { items: [] });
    handle.retry();
    await vi.advanceTimersByTimeAsync(0);
    expect(connection).toBe(2);
    expect(client.getQueryState(keys.needsYou("demo"))?.isInvalidated).toBe(
      true,
    );
    expect(client.getQueryState(keys.needsYou("other"))?.isInvalidated).toBe(
      false,
    );
    handle.stop();
  });

  it("refreshes goal decisions and plans on a cursorless snapshot or a gap, not after complete replay", async () => {
    const client = new QueryClient();
    const moving = [
      keys.goals("demo"),
      keys.goal("demo", "G-2"),
      keys.goalVersion("demo", "G-2", 1),
      keys.milestone("demo", "MS-4"),
      keys.planCandidates("demo"),
    ];
    const other = [
      keys.goalVersion("other", "G-2", 1),
      keys.planCandidates("other"),
    ];
    for (const [seq, fresh] of [
      [5, true],
      [5, false],
      [6, true],
    ] as const) {
      const transport: Transport = () =>
        Promise.resolve(
          (async function* () {
            await Promise.resolve();
            yield `data: ${JSON.stringify({ kind: "snapshot", seq, workspaces: [] })}\n\n`;
          })(),
        );
      for (const key of [...moving, ...other]) client.setQueryData(key, {});
      const handle = connectProject(
        client,
        "demo",
        transport,
        createLiveStatusStore(),
      );
      await vi.advanceTimersByTimeAsync(0);
      handle.stop();
      for (const key of moving)
        expect(client.getQueryState(key)?.isInvalidated).toBe(fresh);
      for (const key of other)
        expect(client.getQueryState(key)?.isInvalidated).toBe(false);
    }
  });

  it("resumes after the last stored event when the project opens again", async () => {
    const client = new QueryClient();
    const cursors: (number | null)[] = [];
    const transport: Transport = (lastSeq) => {
      cursors.push(lastSeq);
      return Promise.resolve(
        (async function* () {
          await Promise.resolve();
          yield stored(5, "task.created") + stored(6, "task.created");
          await new Promise<void>(() => undefined);
        })(),
      );
    };
    for (const slug of ["demo", "other", "demo"]) {
      const handle = connectProject(
        client,
        slug,
        transport,
        createLiveStatusStore(),
      );
      await vi.advanceTimersByTimeAsync(0);
      handle.stop();
    }
    expect(cursors).toEqual([null, null, 6]);
  });

  it("refetches the project when a stored event is skipped", async () => {
    const client = new QueryClient();
    const prefixes: unknown[] = [];
    const original = client.invalidateQueries.bind(client);
    client.invalidateQueries = (filters, options) => {
      prefixes.push(filters?.queryKey);
      return original(filters, options);
    };
    const handle = connectProject(
      client,
      "demo",
      () =>
        Promise.resolve(
          (async function* () {
            await Promise.resolve();
            yield stored(1, "task.created") + stored(3, "task.created");
            await new Promise<void>(() => undefined);
          })(),
        ),
      createLiveStatusStore(),
    );
    await vi.advanceTimersByTimeAsync(0);
    expect(
      prefixes.filter((key) => JSON.stringify(key) === '["demo"]'),
    ).toHaveLength(1);
    handle.stop();
  });

  it("hands auth_required to the sign-in callback once", async () => {
    const onAuthRequired = vi.fn();
    const handle = connectProject(
      new QueryClient(),
      "demo",
      () => Promise.reject(new ApiError("auth_required", "signed out")),
      createLiveStatusStore(),
      Date.now,
      onAuthRequired,
    );
    await vi.advanceTimersByTimeAsync(60_000);
    expect(onAuthRequired).toHaveBeenCalledOnce();
    handle.stop();
  });

  it("hands project_not_found to the gone callback once", async () => {
    const onProjectGone = vi.fn();
    const handle = connectProject(
      new QueryClient(),
      "demo",
      () => Promise.reject(new ApiError("project_not_found", "removed")),
      createLiveStatusStore(),
      Date.now,
      () => undefined,
      onProjectGone,
    );
    await vi.advanceTimersByTimeAsync(60_000);
    expect(onProjectGone).toHaveBeenCalledOnce();
    handle.stop();
  });

  it("keeps the reads of a reconnect while the page is hidden and starts each once when it shows", async () => {
    const client = new QueryClient();
    let shown = true;
    let changed: () => void = () => undefined;
    setReadClock(
      client,
      {
        now: () => Date.now(),
        after: (ms, run) => {
          setTimeout(run, ms);
        },
      },
      {
        visible: () => shown,
        onChange: (listener) => {
          changed = listener;
        },
      },
    );
    const show = (visible: boolean) => {
      shown = visible;
      changed();
    };
    // The proposals change with a replayed event, Needs you with a live frame that no event replays, and the pages of a requested gap with neither.
    const watched = {
      needsYou: keys.needsYou("demo"),
      proposals: keys.proposalList("demo"),
      labels: keys.labels("demo"),
    };
    const reads: string[] = [];
    const stops = Object.entries(watched).map(([name, queryKey]) =>
      new QueryObserver(client, {
        queryKey,
        staleTime: Infinity,
        queryFn: () => {
          reads.push(name);
          return Promise.resolve(reads.length);
        },
      }).subscribe(() => undefined),
    );
    let drop: () => void = () => undefined;
    let connection = 0;
    const snapshot = (seq: number) =>
      `data: ${JSON.stringify({ kind: "snapshot", seq, workspaces: [] })}\n\n`;
    const transport: Transport = () => {
      connection += 1;
      // The second connection replays event 2. The third one skips event 3, so events are lost.
      const frames = [
        [snapshot(1)],
        [stored(2, "proposal.opened"), snapshot(2)],
        [stored(4, "agent.registered"), snapshot(4)],
      ][connection - 1];
      return Promise.resolve(
        (async function* () {
          await Promise.resolve();
          yield* frames ?? [];
          await new Promise<void>((resolve) => {
            drop = resolve;
          });
        })(),
      );
    };
    const handle = connectProject(
      client,
      "demo",
      transport,
      createLiveStatusStore(),
    );
    await vi.advanceTimersByTimeAsync(5_000);

    show(false);
    reads.length = 0;
    drop();
    await vi.advanceTimersByTimeAsync(5_000);
    expect(connection).toBe(2);
    expect(reads).toEqual([]);
    show(true);
    await vi.advanceTimersByTimeAsync(5_000);
    expect(reads.toSorted()).toEqual(["needsYou", "proposals"]);

    show(false);
    reads.length = 0;
    drop();
    await vi.advanceTimersByTimeAsync(5_000);
    expect(connection).toBe(3);
    expect(reads).toEqual([]);
    show(true);
    await vi.advanceTimersByTimeAsync(5_000);
    expect(reads.toSorted()).toEqual(["labels", "needsYou", "proposals"]);
    for (const stop of stops) stop();
    handle.stop();
  });

  it("ignores project_not_found without a gone callback", async () => {
    const status = createLiveStatusStore();
    const handle = connectProject(
      new QueryClient(),
      "demo",
      () => Promise.reject(new ApiError("project_not_found", "removed")),
      status,
    );
    await vi.advanceTimersByTimeAsync(60_000);
    expect(status.getSnapshot().state).not.toBe("live");
    handle.stop();
  });

  it("ignores auth_required without a sign-in callback", async () => {
    const status = createLiveStatusStore();
    const handle = connectProject(
      new QueryClient(),
      "demo",
      () => Promise.reject(new ApiError("auth_required", "signed out")),
      status,
    );
    await vi.advanceTimersByTimeAsync(60_000);
    expect(status.getSnapshot().state).not.toBe("live");
    handle.stop();
  });
});
