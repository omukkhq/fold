import {
  QueryClient,
  QueryObserver,
  type QueryKey,
} from "@tanstack/react-query";
import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";
import { keys } from "../api/keys";
import { applyEvent } from "./apply";
import { isEventEnvelope, isRecord, type EventEnvelope } from "./envelope";
import { setReadClock } from "./readLimit";
import recorded from "./recorded/task.json";

const slug = "demo";
/** How long the daemon takes to answer a read. */
const READ_MS = 100;
/** The time after which a screen shows a change that a frame does not carry: a window, then a read. */
const SHOWN_MS = 2_500;
/** The time after which each read has confirmed what the frames put into the cache. */
const CONFIRMED_MS = 10_500;

interface Timed {
  at: number;
  frame: EventEnvelope;
}

const IDS = /\b(T|P|ws|C|ck|cr|m|i)-(\d+)\b/g;
const WORKERS = /\b(frontend-worker|reviewer)-(\d+)\b/g;

/** The frames of the `n`th task: the same course with ids and workers of its own. */
function taskFrames(n: number, startAt: number): Timed[] {
  const rows: unknown = JSON.parse(
    JSON.stringify(recorded)
      .replaceAll(
        IDS,
        (_, kind: string, id: string) =>
          `${kind}-${String(Number(id) + n * 100)}`,
      )
      .replaceAll(
        WORKERS,
        (_, name: string, id: string) => `${name}-${String(Number(id) + n)}`,
      ),
  );
  if (!Array.isArray(rows)) throw new Error("not a recorded task");
  return rows.map((row: unknown) => {
    if (!Array.isArray(row) || typeof row[0] !== "number") {
      throw new Error("not a recorded frame");
    }
    const at = startAt + row[0];
    const body: unknown = row[1];
    const frame: unknown = isRecord(body)
      ? body.kind === "event"
        ? { ...body, seq: 0, created_at: at }
        : body
      : null;
    if (!isEventEnvelope(frame)) throw new Error("not a frame");
    return { at, frame };
  });
}

/** Tasks that start one after the other and overlap, as a project's agents work, in the daemon's order. */
function day(tasks: number, everyMs: number): Timed[] {
  return Array.from({ length: tasks }, (_, n) => taskFrames(n, n * everyMs))
    .flat()
    .sort((a, b) => a.at - b.at)
    .map(({ at, frame }, index) => ({
      at,
      frame: frame.kind === "event" ? { ...frame, seq: index + 1 } : frame,
    }));
}

interface Task {
  status: string;
  title: string;
  messages: number;
  proposal: { id: string; version: number; state: string } | null;
  run: string | null;
}

const STATUSES = ["backlog", "todo", "in_progress", "review", "done"];

/** What the daemon would answer to the reads of the heavy keys, from the same events. */
class Daemon {
  private readonly tasks = new Map<string, Task>();
  private readonly processes = new Map<string, string>();
  private readonly sessions = new Set<string>();
  private readonly runs = new Map<string, string>();
  private readonly asks = new Map<string, string>();
  private readonly reviews = new Set<string>();
  private readonly threads = new Map<
    string,
    { human: boolean; messages: string[] }
  >();
  private turns = 0;

  take(frame: EventEnvelope): void {
    if (frame.kind === "worker_output") {
      this.processes.set(
        frame.agent,
        frame.step === "init" ? "working" : "idle",
      );
      this.turns += 1;
      return;
    }
    if (frame.kind !== "event") return;
    const { type, data } = frame;
    const text = (key: string) => String(data[key]);
    const task = this.tasks.get(frame.task ?? "");
    const names = Array.isArray(data.recipients)
      ? data.recipients.map(String)
      : [];
    switch (type) {
      case "task.created":
        this.tasks.set(frame.task ?? "", {
          status: "backlog",
          title: `Title of ${frame.task ?? ""}`,
          messages: 0,
          proposal: null,
          run: null,
        });
        break;
      case "task.status_changed":
        if (task) task.status = text("to");
        break;
      case "worker.started":
        this.processes.set(text("agent"), "starting");
        break;
      case "worker.stopped":
        this.processes.set(text("agent"), "stopped");
        break;
      case "session.started":
        this.sessions.add(text("agent"));
        break;
      case "session.ended":
        this.sessions.delete(text("agent"));
        break;
      case "checks.started":
        if (task) task.run = text("run");
        if (frame.workspace) this.runs.set(frame.workspace, text("run"));
        break;
      case "checks.finished":
        if (task) task.run = null;
        if (frame.workspace) this.runs.delete(frame.workspace);
        break;
      case "proposal.opened":
      case "proposal.reviewer_fixed":
        if (task && frame.proposal) {
          task.proposal = {
            id: frame.proposal,
            version: Number(data.version),
            state: "open",
          };
        }
        break;
      case "review.submitted":
        if (task?.proposal) task.proposal.state = "approved";
        if (frame.proposal) {
          if (frame.actor.startsWith("human:")) {
            this.reviews.delete(frame.proposal);
          } else {
            this.reviews.add(frame.proposal);
          }
        }
        break;
      case "proposal.integrated":
        if (task?.proposal) task.proposal.state = "integrated";
        break;
      case "message.sent": {
        if (task) task.messages += 1;
        const thread = this.threads.get(text("thread")) ?? {
          human: false,
          messages: [],
        };
        const toHuman = names.some((name) => name.startsWith("human:"));
        thread.human ||= toHuman || frame.actor.startsWith("human:");
        thread.messages.push(text("message"));
        this.threads.set(text("thread"), thread);
        if (toHuman) this.asks.set(text("message"), frame.actor);
        if (Array.isArray(data.answered)) {
          for (const ask of data.answered) this.asks.delete(String(ask));
        }
        break;
      }
    }
  }

  answer(key: QueryKey): unknown {
    switch (JSON.stringify(key)) {
      case JSON.stringify(keys.needsYou(slug)):
        return {
          items: [
            ...[...this.asks].map(([message, agent]) => ({
              kind: "question",
              message,
              agent,
              agents: [],
              request: null,
            })),
            ...[...this.reviews].map((proposal) => ({
              kind: "human_review",
              proposal,
              agent: null,
              agents: [],
              request: null,
            })),
          ],
        };
      case JSON.stringify(keys.board(slug)):
        return {
          columns: STATUSES.map((status) => {
            const cards = [...this.tasks]
              .filter(([, task]) => task.status === status)
              .map(([task, card]) => ({ task, kind: "proposal", ...card }));
            return { status, total: cards.length, cards };
          }),
        };
      case JSON.stringify(keys.proposalList(slug)):
        return [...this.tasks.values()].flatMap(({ proposal }) =>
          proposal === null ? [] : [{ ...proposal }],
        );
      case JSON.stringify(keys.workers(slug)):
        return { workers: [...this.processes], turns: this.turns };
      case JSON.stringify(keys.mainStatus(slug)):
        return { agent: "main", state: "running", reason: null, pending: 0 };
      case JSON.stringify(keys.messages(slug)):
        return {
          more: false,
          items: [...this.threads]
            .filter(([, thread]) => thread.human)
            .map(([id, { messages }]) => ({ id, messages: [...messages] })),
        };
      default:
        return [
          ...["main", "frontend-lead", "review-lead"].map((name) => ({
            name,
            presence: "active",
            process: null,
          })),
          ...[...this.processes].map(([name, state]) => ({
            name,
            presence: this.sessions.has(name) ? "active" : "offline",
            process: {
              state,
              last_error: null,
              model_unreachable: false,
              waits_for: null,
            },
          })),
        ];
    }
  }
}

const HEAVY = {
  needsYou: keys.needsYou(slug),
  board: keys.board(slug),
  proposals: keys.proposalList(slug),
  agentBar: keys.agentBar(slug),
  workers: keys.workers(slug),
  messages: keys.messages(slug),
  mainStatus: keys.mainStatus(slug),
} as const;
type Heavy = keyof typeof HEAVY;
const NAMES = Object.keys(HEAVY) as Heavy[];

/** The cards of a column hold no order that a move keeps, so an answer is compared without one. */
function unordered(value: unknown): unknown {
  if (Array.isArray(value)) {
    return value
      .map(unordered)
      .sort((a, b) => JSON.stringify(a).localeCompare(JSON.stringify(b)));
  }
  return isRecord(value)
    ? Object.fromEntries(
        Object.entries(value).map(([key, part]) => [key, unordered(part)]),
      )
    : value;
}

beforeEach(() => {
  vi.useFakeTimers({ now: 1_760_000_000_000 });
});
afterEach(() => {
  vi.useRealTimers();
});

type Counts = Record<Heavy, number>;

const noReads = (): Counts => ({
  needsYou: 0,
  board: 0,
  proposals: 0,
  agentBar: 0,
  workers: 0,
  messages: 0,
  mainStatus: 0,
});

/** Replays the frames to a page that shows every heavy read. It compares each cached answer with the daemon's after each time without a frame that is long enough for every read to have come, and at the end. `hidden` hides the page from the first time to the second one. */
async function replay(
  frames: readonly Timed[],
  hidden?: readonly [number, number],
): Promise<{ reads: Counts; whileHidden: Counts }> {
  const daemon = new Daemon();
  const client = new QueryClient();
  const reads = noReads();
  const whileHidden = noReads();
  let shown = true;
  const listeners: (() => void)[] = [];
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
        listeners.push(listener);
      },
    },
  );
  const stops = NAMES.map((name) =>
    new QueryObserver(client, {
      queryKey: HEAVY[name],
      staleTime: Infinity,
      queryFn: () => {
        reads[name] += 1;
        if (!shown) whileHidden[name] += 1;
        const answer = structuredClone(daemon.answer(HEAVY[name]));
        return new Promise((resolve) => {
          setTimeout(() => {
            resolve(answer);
          }, READ_MS);
        });
      },
    }).subscribe(() => undefined),
  );
  await vi.advanceTimersByTimeAsync(1_000);
  Object.assign(reads, noReads());
  const compare = () => {
    if (!shown) return;
    for (const name of NAMES) {
      expect(unordered(client.getQueryData(HEAVY[name])), name).toEqual(
        unordered(daemon.answer(HEAVY[name])),
      );
    }
  };
  const show = (visible: boolean) => {
    if (shown === visible) return;
    shown = visible;
    for (const listener of listeners) listener();
  };
  let now = 0;
  for (let index = 0; index < frames.length; ) {
    const at = frames[index]?.at ?? now;
    if (at - now > CONFIRMED_MS) {
      await vi.advanceTimersByTimeAsync(SHOWN_MS);
      compare();
      now += SHOWN_MS;
    }
    await vi.advanceTimersByTimeAsync(at - now);
    now = at;
    show(hidden === undefined || at < hidden[0] || at >= hidden[1]);
    // The daemon commits a change before it sends the frames of it.
    const commit = frames.slice(index).filter((frame) => frame.at === at);
    for (const { frame } of commit) daemon.take(frame);
    for (const { frame } of commit) applyEvent(client, slug, frame);
    index += commit.length;
  }
  await vi.advanceTimersByTimeAsync(CONFIRMED_MS);
  compare();
  for (const stop of stops) stop();
  return { reads, whileHidden };
}

describe("a day of recorded tasks", () => {
  const TASKS = 20;
  const FRAMES = day(TASKS, 95_000);

  it("reads each heavy key at most these times for each task and never leaves a screen stale", async () => {
    const { reads } = await replay(FRAMES);
    const most: Counts = {
      needsYou: 14,
      board: 17,
      proposals: 10,
      agentBar: 11,
      workers: 8,
      messages: 3,
      mainStatus: 0,
    };
    for (const name of NAMES) {
      expect(reads[name], name).toBeGreaterThanOrEqual(most[name] > 0 ? 1 : 0);
      expect(reads[name], name).toBeLessThanOrEqual(most[name] * TASKS);
    }
  });

  it("reads only the board for new cards while the page is hidden, and shows the newest state after it", async () => {
    const last = FRAMES.at(-1)?.at ?? 0;
    const { whileHidden } = await replay(FRAMES, [500_000, last - 60_000]);
    expect(whileHidden).toEqual({
      ...noReads(),
      // The list of moves names a card that came while no one looked.
      board: expect.any(Number) as number,
    });
    expect(whileHidden.board).toBeGreaterThan(0);
    expect(whileHidden.board).toBeLessThanOrEqual(TASKS);
  });
});
