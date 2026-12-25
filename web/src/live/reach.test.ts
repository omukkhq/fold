import {
  QueryClient,
  QueryObserver,
  type QueryKey,
} from "@tanstack/react-query";
import { beforeEach, describe, expect, it, vi } from "vitest";
import { keys } from "../api/keys";
import { applyEvent, patchMessageCount, patchTurn } from "./apply";
import { isEventEnvelope, type EventEnvelope } from "./envelope";
import { CONFIRM_MS, GATHER_MS } from "./readLimit";

const slug = "demo";

function frame(value: Record<string, unknown>): EventEnvelope {
  if (!isEventEnvelope(value)) {
    throw new Error(`not a frame: ${JSON.stringify(value)}`);
  }
  return value;
}

function ev(type: string, extra: Record<string, unknown> = {}): EventEnvelope {
  return frame({
    kind: "event",
    seq: 1,
    type,
    actor: "fold",
    task: null,
    proposal: null,
    workspace: null,
    revision: null,
    data: {},
    created_at: 1_760_000_000_000,
    ...extra,
  });
}

function turn(agent: string, step: string): EventEnvelope {
  return frame({
    kind: "worker_output",
    agent,
    step,
    tool: null,
    text_length: null,
  });
}

function sent(
  actor: string,
  recipients: string[],
  extra: Record<string, unknown> = {},
  links: Record<string, unknown> = {},
): EventEnvelope {
  return ev("message.sent", {
    actor,
    ...links,
    data: {
      message: "m-9",
      thread: "m-9",
      reply_to: null,
      recipients,
      ...extra,
    },
  });
}

const process = (state: string, last_error: string | null = null) => ({
  state,
  last_error,
  model_unreachable: false,
  waits_for: null,
});

const AGENTS = [
  { name: "main", presence: "active", process: null },
  { name: "web-lead", presence: "active", process: process("idle") },
  { name: "web-1", presence: "active", process: process("working") },
  { name: "web-2", presence: "offline", process: process("stopped") },
  {
    name: "web-3",
    presence: "offline",
    process: process("stopped", "spend limit reached"),
  },
];

const item = (extra: Record<string, unknown>) => ({
  kind: "question",
  agent: null,
  agents: [],
  request: null,
  ...extra,
});

const NEEDS = keys.needsYou(slug);
const BOARD = keys.board(slug);
const PROPOSALS = keys.proposalList(slug);
const WORKERS = keys.workers(slug);
const AREAS = keys.areas(slug);
const BAR = keys.agentBar(slug);
const READERS = keys.taskReaders(slug, "T-1");
const MAIN = keys.mainStatus(slug);
const MINE = keys.messages(slug);
const SHARED = keys.mainThreads(slug);
const THREAD = keys.messagesThread(slug, "m-2");
const TASK = keys.task(slug, "T-1");
const OTHER_TASK = keys.task(slug, "T-2");
const TASK_THREADS = keys.taskMessages(slug, "T-1");
const PROPOSAL_THREADS = keys.proposalThreads(slug, "P-1");
const PROPOSAL = keys.proposal(slug, "P-1");
const COMMENTS = keys.proposalComments(slug, "P-1");

let client: QueryClient;

const threads = (...ids: string[]) => ({
  more: false,
  items: ids.map((id) => ({ id, messages: [] })),
});

beforeEach(() => {
  client = new QueryClient();
  const answers: [QueryKey, unknown][] = [
    [NEEDS, { items: [item({ message: "m-1", agent: "web-lead" })] }],
    [
      BOARD,
      {
        columns: [
          {
            status: "todo",
            total: 2,
            cards: [
              { task: "T-1", kind: "proposal", status: "todo", messages: 3 },
              { task: "T-2", kind: "human", status: "todo", messages: 0 },
            ],
          },
          { status: "in_progress", total: 0, cards: [] },
        ],
      },
    ],
    [PROPOSALS, { pages: [] }],
    [WORKERS, { workers: [] }],
    [AREAS, { areas: [] }],
    [BAR, AGENTS],
    [READERS, { readers: [] }],
    [MAIN, { agent: "main", state: "running", reason: null, pending: 0 }],
    [MINE, threads("m-1")],
    [SHARED, threads("m-5")],
    [THREAD, { id: "m-2", messages: [] }],
    [TASK, { task: "T-1" }],
    [OTHER_TASK, { task: "T-2" }],
    [TASK_THREADS, threads("m-1")],
    [PROPOSAL_THREADS, threads("m-3")],
    [PROPOSAL, { summary: {} }],
    [COMMENTS, []],
  ];
  for (const [key, answer] of answers) client.setQueryData(key, answer);
});

const isStale = (key: QueryKey) => client.getQueryState(key)?.isInvalidated;

interface Rule {
  /** What the answers of the left reads hold, or the daemon's rule for them. */
  because: string;
  events: EventEnvelope[];
  left: QueryKey[];
  read?: QueryKey[];
}

const RULES: Rule[] = [
  {
    because:
      "only a message from an agent to a human opens an ask, and only a human's reply or an answer ends it",
    events: [
      sent("web-lead", ["web-1"], {}, { task: "T-1" }),
      sent("fold", ["web-lead", "web-1"], {}, { task: "T-1" }),
    ],
    left: [NEEDS, MAIN, MINE, SHARED, THREAD, OTHER_TASK, PROPOSAL_THREADS],
    read: [TASK, TASK_THREADS],
  },
  {
    because: "a card counts the messages that name its task",
    events: [sent("web-lead", ["web-1"])],
    left: [BOARD, NEEDS, TASK, TASK_THREADS],
  },
  {
    because:
      "an acknowledgement changes only the delivery lines of the threads",
    events: [ev("message.acknowledged", { data: { ids: ["m-1"] } })],
    left: [NEEDS, BOARD, MAIN, TASK],
    read: [MINE, SHARED, THREAD],
  },
  {
    because:
      "Needs you, a card, a list row and a wait carry the title and the labels of a task, never these fields",
    events: [
      ev("task.updated", {
        task: "T-1",
        data: {
          fields: ["description", "model", "expected_paths"],
          labels_added: [],
        },
      }),
    ],
    left: [NEEDS, BOARD, OTHER_TASK, READERS, PROPOSALS],
    read: [TASK],
  },
  {
    because:
      "a worker process carries no check run, and a run that makes no version of a proposal changes no list row and no integration",
    events: [
      ev("checks.started", {
        task: "T-1",
        workspace: "ws-1",
        data: { run: "cr-1", stage: "proposal", purpose: "check" },
      }),
      ev("checks.finished", {
        task: "T-1",
        workspace: "ws-1",
        data: { run: "cr-1", stage: "proposal", purpose: "create_proposal" },
      }),
    ],
    left: [WORKERS, NEEDS, PROPOSALS, READERS],
    read: [BOARD, BAR, TASK],
  },
  {
    because: "an integration runs in fold's folder and in no agent's workspace",
    events: [
      ev("checks.finished", {
        task: "T-1",
        proposal: "P-1",
        data: { run: "cr-1", stage: "integration", purpose: "integrate" },
      }),
    ],
    left: [WORKERS, BAR, COMMENTS],
    read: [NEEDS, BOARD, PROPOSALS, PROPOSAL],
  },
  {
    because: "a registration adds a name and no process, area or start",
    events: [
      ev("worker.registered", { data: { agent: "web-9", worker: "web-9" } }),
    ],
    left: [NEEDS, WORKERS, AREAS, MAIN, TASK],
    read: [BAR],
  },
  {
    because:
      "an agent's entry names no route, and Needs you names no item of the worker",
    events: [ev("worker.route_bound", { data: { agent: "web-1" } })],
    left: [NEEDS, BAR, AREAS, MAIN, TASK],
    read: [WORKERS],
  },
  {
    because: "a start that waits in the queue has no process",
    events: [
      ev("worker.start_queued", {
        data: { role: "reviewer", tasks: [], proposals: ["P-1"] },
      }),
    ],
    left: [NEEDS, BAR, AREAS, MAIN],
    read: [WORKERS, TASK],
  },
  {
    because:
      "while the process of an agent runs, it speaks for its requests and takes its messages, and the status of main names main alone",
    events: [
      ev("session.started", { data: { agent: "web-1" } }),
      ev("session.ended", { data: { agent: "web-1" } }),
    ],
    left: [NEEDS, MAIN, READERS, WORKERS],
  },
  {
    because: "Needs you lists a request only while a draft of it waits",
    events: [
      ev("request.created", { data: { request: "RQ-1" } }),
      ev("request.claimed", { data: { request: "RQ-1", worker: "web-lead" } }),
    ],
    left: [NEEDS],
  },
  {
    because: "no proposal read carries the Git commit of a revision",
    events: [ev("git.committed", { revision: "r2", data: { commit: "9f2c" } })],
    left: [PROPOSALS, PROPOSAL],
    read: [TASK],
  },
  {
    because:
      "a turn that ends well ends only the items of its own worker, and changes no area and no reader",
    events: [turn("web-1", "init"), turn("web-1", "result")],
    left: [NEEDS, MAIN, AREAS, READERS],
    read: [WORKERS],
  },
];

describe("what an event leaves as it is", () => {
  for (const { because, events, left, read = [] } of RULES) {
    for (const event of events) {
      const name =
        event.kind === "event"
          ? `${event.type} by ${event.actor}`
          : `${event.kind} ${event.kind === "worker_output" ? event.step : ""}`;
      it(`${name}: ${because}`, () => {
        applyEvent(client, slug, event);
        expect(left.filter(isStale)).toEqual([]);
        expect(read.filter((key) => !isStale(key))).toEqual([]);
      });
    }
  }
});

describe("what an event still reaches", () => {
  it.each([
    ["a message to a human", sent("web-1", ["human:ana"], {}, { task: "T-1" })],
    ["a human's message", sent("human:ana", ["web-1"], {}, { task: "T-1" })],
    [
      "an answer that main relays",
      sent("main", ["web-1"], { answered: ["m-1"] }, { task: "T-1" }),
    ],
    [
      "a sent message that names no recipients",
      ev("message.sent", { task: "T-1" }),
    ],
    ["a closed ask", ev("message.ask_closed", { task: "T-1" })],
    ["a reopened ask", ev("message.ask_reopened", { task: "T-1" })],
  ])(
    "%s changes Needs you, the board, each task's wait and the list",
    (_, event) => {
      applyEvent(client, slug, event);
      expect(
        [NEEDS, BOARD, TASK, OTHER_TASK, MINE].filter((key) => !isStale(key)),
      ).toEqual([]);
    },
  );

  it("a message in a listed thread changes each read that holds the thread, and no other", () => {
    applyEvent(client, slug, sent("web-1", ["web-lead"], { thread: "m-1" }));
    expect([MINE, TASK_THREADS].map(isStale)).toEqual([true, true]);
    expect([SHARED, THREAD, PROPOSAL_THREADS].map(isStale)).toEqual([
      false,
      false,
      false,
    ]);
  });

  it("a message that links a proposal brings its thread into the proposal's list", () => {
    applyEvent(
      client,
      slug,
      sent("web-1", ["web-lead"], {}, { proposal: "P-1" }),
    );
    expect(isStale(PROPOSAL_THREADS)).toBe(true);
  });

  it("a message of the conversation with main changes the shared list and main's status", () => {
    applyEvent(
      client,
      slug,
      sent("human:ana", ["main"], { main_conversation: true }),
    );
    expect([SHARED, MAIN].map(isStale)).toEqual([true, true]);
  });

  it("main's own message can answer a direct one, so its status is read", () => {
    applyEvent(client, slug, sent("main", ["web-lead"]));
    expect(isStale(MAIN)).toBe(true);
  });

  it("a list that stopped at its page limit is read for every message", () => {
    client.setQueryData(MINE, { ...threads("m-1"), more: true });
    applyEvent(client, slug, sent("web-1", ["web-lead"]));
    expect(isStale(MINE)).toBe(true);
  });

  it.each([
    ["ended after an error", "web-3", true],
    ["left the list of the top bar", "web-8", true],
    ["ended well", "web-2", false],
    ["runs", "web-1", false],
  ])(
    "a message to a worker that %s: Needs you is read %#",
    (_, recipient, read) => {
      applyEvent(client, slug, sent("web-lead", [recipient]));
      expect(isStale(NEEDS)).toBe(read);
    },
  );

  it("a message counts once on the card of its task, and a read confirms it", () => {
    applyEvent(client, slug, sent("web-lead", ["web-1"], {}, { task: "T-1" }));
    const board = client.getQueryData<{
      columns: { cards: { messages: number }[] }[];
    }>(BOARD);
    expect(board?.columns[0]?.cards.map((card) => card.messages)).toEqual([
      4, 0,
    ]);
    // Nothing observes the board here, so the screen that opens next confirms it.
    expect(isStale(BOARD)).toBe(true);
  });

  it.each(["agent", "agents"])(
    "a turn that ends well ends an item that names the worker in `%s`",
    (field) => {
      client.setQueryData(NEEDS, {
        items: [
          item({
            kind: "worker_model_unreachable",
            [field]: field === "agent" ? "web-1" : ["web-1"],
          }),
        ],
      });
      applyEvent(client, slug, turn("web-1", "result"));
      expect(isStale(NEEDS)).toBe(true);
    },
  );

  it("a turn that ends well can make another account usable for a waiting worker", () => {
    client.setQueryData(NEEDS, {
      items: [item({ kind: "usage_limit", agents: ["web-lead"] })],
    });
    applyEvent(client, slug, turn("web-1", "result"));
    expect(isStale(NEEDS)).toBe(true);
  });

  it("a failed turn can start an item", () => {
    applyEvent(client, slug, turn("web-1", "result_error"));
    expect(isStale(NEEDS)).toBe(true);
  });

  it("a stale Needs you proves nothing, so the next event is read too", () => {
    applyEvent(client, slug, turn("web-1", "result_error"));
    applyEvent(client, slug, turn("web-1", "result"));
    expect(isStale(NEEDS)).toBe(true);
  });

  it("the end of a session whose process ended can leave requests and messages to others", () => {
    client.setQueryData(keys.requests(slug), []);
    applyEvent(client, slug, ev("session.ended", { data: { agent: "web-2" } }));
    expect([NEEDS, keys.requests(slug)].map(isStale)).toEqual([true, true]);
  });

  it.each([
    ["main", "whose session tells its state, soon", true],
    ["web-1", "whose running process tells its state, later", false],
  ])("the end of a session of %s, %s", async (agent, _, soon) => {
    vi.useFakeTimers();
    const queryFn = vi.fn(() => Promise.resolve(AGENTS));
    const stop = new QueryObserver(client, {
      queryKey: BAR,
      staleTime: Infinity,
      queryFn,
    }).subscribe(() => undefined);
    applyEvent(client, slug, ev("session.ended", { data: { agent } }));
    await vi.advanceTimersByTimeAsync(GATHER_MS);
    expect(queryFn).toHaveBeenCalledTimes(soon ? 1 : 0);
    await vi.advanceTimersByTimeAsync(CONFIRM_MS);
    expect(queryFn).toHaveBeenCalledTimes(1);
    stop();
    vi.useRealTimers();
  });

  it("a new session ends the item of its worker", () => {
    applyEvent(
      client,
      slug,
      ev("session.started", { data: { agent: "web-lead" } }),
    );
    expect(isStale(NEEDS)).toBe(true);
  });

  it("a claim can name the request of an item anew", () => {
    client.setQueryData(NEEDS, {
      items: [item({ kind: "request_draft", request: "RQ-1" })],
    });
    applyEvent(
      client,
      slug,
      ev("request.claimed", { data: { request: "RQ-1", worker: "web-lead" } }),
    );
    expect(isStale(NEEDS)).toBe(true);
  });

  it("a session and a turn of main change its status", () => {
    applyEvent(client, slug, turn("main", "init"));
    expect(isStale(MAIN)).toBe(true);
  });

  it("the first start of a lead gives its area a lead", () => {
    applyEvent(
      client,
      slug,
      ev("worker.started", { data: { agent: "web-9", role: "area_lead" } }),
    );
    expect([AREAS, WORKERS, BAR, NEEDS].map(isStale)).toEqual([
      true,
      true,
      true,
      true,
    ]);
  });

  it("a conflict with main takes a proposal from the ones that wait for a person", () => {
    applyEvent(
      client,
      slug,
      ev("integration.conflicted", { task: "T-1", proposal: "P-1" }),
    );
    expect(isStale(NEEDS)).toBe(true);
  });

  it("the end of a review batch ends its blocked integration", () => {
    applyEvent(client, slug, ev("review.batch_closed"));
    expect(isStale(NEEDS)).toBe(true);
  });

  it("the run of a next version hides the block of a batch, and its end can show it again", () => {
    const run = {
      task: "T-1",
      proposal: "P-1",
      workspace: "ws-1",
      data: { run: "cr-1", stage: "proposal", purpose: "review_fix" },
    };
    applyEvent(client, slug, ev("checks.started", run));
    expect([NEEDS, PROPOSALS].map(isStale)).toEqual([false, true]);
    client.setQueryData(NEEDS, {
      items: [item({ kind: "integration_blocked", proposal: "P-1" })],
    });
    applyEvent(client, slug, ev("checks.started", run));
    expect(isStale(NEEDS)).toBe(true);
    client.setQueryData(NEEDS, { items: [] });
    applyEvent(client, slug, ev("checks.finished", run));
    expect(isStale(NEEDS)).toBe(true);
  });

  it.each([
    ["T-2", "a human task", true],
    ["T-7", "a task that no cached board holds", true],
    ["T-1", "a task that an agent does", false],
  ])("a move of %s, %s, into or out of To do", (task, _, read) => {
    applyEvent(
      client,
      slug,
      ev("task.status_changed", {
        task,
        data: { from: "todo", to: "in_progress" },
      }),
    );
    expect(isStale(NEEDS)).toBe(read);
  });
});

describe("patchTurn", () => {
  const states = (agents: unknown) =>
    Array.isArray(agents)
      ? agents.map(
          (agent: { process: { state: string } | null }) =>
            agent.process?.state ?? null,
        )
      : agents;

  it("moves only the worker of the turn, and a good end clears its error", () => {
    const failed = [
      { name: "web-1", process: process("working", "overloaded") },
      { name: "web-2", process: process("idle") },
    ];
    expect(patchTurn(failed, { agent: "web-1", step: "result" })).toEqual([
      { name: "web-1", process: process("idle") },
      { name: "web-2", process: process("idle") },
    ]);
    expect(states(patchTurn(failed, { agent: "web-2", step: "init" }))).toEqual(
      ["working", "working"],
    );
  });

  it("leaves to a read what the frame does not tell", () => {
    const of = (state: string) => [{ name: "web-1", process: process(state) }];
    expect(
      patchTurn(of("working"), { agent: "web-1", step: "result_error" }),
    ).toBeNull();
    expect(
      patchTurn(of("stopped"), { agent: "web-1", step: "result" }),
    ).toBeNull();
    expect(
      patchTurn(of("working"), { agent: "web-9", step: "init" }),
    ).toBeNull();
    expect(patchTurn({ readers: [] }, { agent: "web-1", step: "init" })).toBe(
      null,
    );
  });
});

describe("patchMessageCount", () => {
  it("leaves an answer without the card as it is", () => {
    const board = { columns: [{ status: "todo", cards: [{ task: "T-1" }] }] };
    expect(patchMessageCount(board, "T-1")).toBe(board);
    expect(patchMessageCount(board, "T-2")).toBe(board);
    expect(patchMessageCount(undefined, "T-1")).toBeUndefined();
  });
});
