import {
  QueryClient,
  QueryObserver,
  type QueryKey,
} from "@tanstack/react-query";
import { beforeEach, describe, expect, it, vi } from "vitest";
import { keys } from "../api/keys";
import {
  messagesQuery,
  proposalThreadsQuery,
  requestQuery,
  requestThreadQuery,
  threadQuery,
} from "../api/queries";
import { taskMessagesQuery } from "../api/tasks";
import {
  applyEvent,
  domainOf,
  invalidateProject,
  patchBoard,
  patchPresence,
  patchNamedStatus,
} from "./apply";
import { watchLiveLog } from "./checkOutput";
import {
  isEventEnvelope,
  type EventEnvelope,
  type LiveWorkspace,
} from "./envelope";

const slug = "demo";

function board() {
  return {
    columns: [
      {
        status: "ready",
        cards: [
          { task: "T-1", kind: "proposal", status: "ready", blocked: false },
        ],
      },
      {
        status: "in_progress",
        cards: [
          {
            task: "T-2",
            kind: "proposal",
            status: "in_progress",
            blocked: false,
          },
        ],
      },
      { status: "done", cards: [] },
    ],
  };
}

let client: QueryClient;
/** A filter without a key, such as a predicate, records `undefined`. */
let invalidated: (string | undefined)[];

beforeEach(() => {
  client = new QueryClient();
  invalidated = [];
  const original = client.invalidateQueries.bind(client);
  client.invalidateQueries = (filters, options) => {
    invalidated.push(JSON.stringify(filters?.queryKey));
    return original(filters, options);
  };
});

const hit = (key: readonly unknown[]) =>
  invalidated.includes(JSON.stringify(key));
/** An invalidated key refreshes every key it is a prefix of. */
const refreshes = (key: readonly unknown[]) =>
  invalidated.some((made) => {
    if (made === undefined) return false;
    const prefix = JSON.parse(made) as unknown[];
    return prefix.every((part, i) => part === key[i]);
  });
it.each([
  "goal.evidence_linked",
  "goal.regression_reported",
  "goal.achieved",
  "milestone.verified",
  "milestone.plan_published",
  "task.reopened",
  "main.advanced",
  "flow_test.recorded",
])(
  "%s refreshes proof and progress without invalidating other projects",
  (type) => {
    applyEvent(client, slug, ev(type, { data: { goal: "G-2", version: 3 } }));
    expect(refreshes(keys.goalProgress(slug, "G-2", 3))).toBe(true);
    expect(refreshes(keys.goalProgress("other", "G-2", 3))).toBe(false);
  },
);

it.each([
  "message.sent",
  "worker.stopped",
  "project.paused",
  "project.resumed",
])("%s refreshes main availability and keeps unsent messages", (type) => {
  applyEvent(client, slug, ev(type));
  expect(refreshes(keys.mainStatus(slug))).toBe(true);
  expect(refreshes(keys.mainDraft(slug, "ana", null))).toBe(false);
});

it("refreshes proof when a feature mark changes on a completed task", () => {
  applyEvent(
    client,
    slug,
    ev("task.updated", { task: "T-1", data: { fields: ["feature"] } }),
  );
  expect(refreshes(keys.goalProgress(slug, "G-1", 1))).toBe(true);
});

/** A stored event is always a new row of the activity list. */
const onlyActivity = [JSON.stringify(keys.activity(slug))];

/** Every frame reaches `applyEvent` through the guard, as it does from the stream. */
function guarded(value: unknown): EventEnvelope {
  if (!isEventEnvelope(value)) {
    throw new Error(`not a frame: ${JSON.stringify(value)}`);
  }
  return value;
}

function ev(type: string, extra: Record<string, unknown> = {}): EventEnvelope {
  return guarded({
    kind: "event",
    seq: 1,
    type,
    actor: "frontend/ui",
    task: null,
    proposal: null,
    workspace: null,
    revision: null,
    data: {},
    created_at: 1_760_000_000_000,
    ...extra,
  });
}

function live(id: string, summary: string): LiveWorkspace {
  return {
    workspace: id,
    task: "T-1",
    worker: "frontend/ui",
    base: "r1",
    files: [
      {
        path: "src/a.ts",
        previous_path: null,
        change: "modified",
        added_lines: 2,
        removed_lines: 0,
        binary: false,
      },
    ],
    summary,
    last_activity_at: 1_760_000_000_000,
    checkpoints: [
      {
        id: "ck-1",
        label: null,
        automatic: true,
        created_at: 1_760_000_000_000,
      },
    ],
    proposal: null,
    stalled: false,
    edits_after_version: null,
    check_run: null,
    activity: null,
  };
}

describe("domainOf", () => {
  it("returns the part before the dot for known domains only", () => {
    expect(domainOf("review.comment_added")).toBe("review");
    expect(domainOf("flow_test.recorded")).toBe("flow_test");
    expect(domainOf("future.thing")).toBeNull();
    expect(domainOf("nodot")).toBeNull();
    expect(domainOf(".x")).toBeNull();
  });
});

describe("patch rules", () => {
  it("refreshes moving draft links without changing history or the board", () => {
    applyEvent(
      client,
      slug,
      ev("goal.drafted", { data: { goal: "G-2", version: 3 } }),
    );
    expect(refreshes(keys.goals(slug))).toBe(true);
    expect(refreshes(keys.goal(slug, "G-2"))).toBe(true);
    expect(refreshes(keys.milestone(slug, "MS-1"))).toBe(true);
    // A newer version ends the approval item of the one submitted before it.
    expect(refreshes(keys.needsYou(slug))).toBe(true);
    expect(refreshes(keys.goalVersion(slug, "G-2", 2))).toBe(false);
    expect(refreshes(keys.goal(slug, "G-1"))).toBe(false);
    expect(refreshes(keys.board(slug))).toBe(false);
    expect(refreshes(keys.tasks(slug))).toBe(false);
  });

  it.each([
    "goal.submitted",
    "goal.decided",
    "goal.delegation_granted",
    "goal.delegation_revoked",
    "goal.paused",
    "goal.resumed",
  ])(
    "%s refreshes decision history, plan eligibility and Needs you without publishing work",
    (type) => {
      applyEvent(client, slug, ev(type, { data: { goal: "G-2", version: 3 } }));
      expect(refreshes(keys.goals(slug))).toBe(true);
      expect(refreshes(keys.needsYou(slug))).toBe(true);
      expect(refreshes(keys.goal(slug, "G-2"))).toBe(true);
      expect(refreshes(keys.goalVersion(slug, "G-2", 3))).toBe(true);
      expect(refreshes(keys.goalVersion(slug, "G-2", 1))).toBe(true);
      expect(refreshes(keys.goalVersion(slug, "G-1", 1))).toBe(false);
      expect(refreshes(keys.milestone(slug, "MS-1"))).toBe(true);
      expect(refreshes(keys.planCandidates(slug))).toBe(true);
      expect(refreshes(keys.goalHistory(slug, "G-2"))).toBe(true);
      expect(refreshes(keys.goalHistory(slug, "G-1"))).toBe(false);
      expect(refreshes(keys.board(slug))).toBe(false);
      expect(refreshes(keys.tasks(slug))).toBe(false);
    },
  );

  it("goal.cancelled refreshes the goal and the board, which shows its released tasks without it", () => {
    applyEvent(
      client,
      slug,
      ev("goal.cancelled", { data: { goal: "G-2", version: 3 } }),
    );
    expect(refreshes(keys.goal(slug, "G-2"))).toBe(true);
    expect(refreshes(keys.planCandidates(slug))).toBe(true);
    expect(refreshes(keys.board(slug))).toBe(true);
    expect(refreshes(keys.taskList(slug))).toBe(true);
    expect(refreshes(keys.board("other"))).toBe(false);
  });

  it("milestone.task_transferred refreshes the board, the task and progress, not plan publications", () => {
    applyEvent(
      client,
      slug,
      ev("milestone.task_transferred", {
        task: "T-4",
        data: {
          task: "T-4",
          from: "MS-1",
          milestone: "MS-3",
          goal: "G-2",
          version: 1,
        },
      }),
    );
    expect(refreshes(keys.board(slug))).toBe(true);
    expect(refreshes(keys.taskList(slug))).toBe(true);
    expect(refreshes(keys.task(slug, "T-4"))).toBe(true);
    expect(refreshes(keys.goalProgress(slug, "G-2", 1))).toBe(true);
    expect(refreshes(keys.taskPlans(slug))).toBe(false);
    expect(refreshes(keys.board("other"))).toBe(false);
  });

  it.each([
    ["plan.staged", null, false],
    ["plan.decided", "request_changes", false],
    ["plan.decided", "approve_and_publish", true],
    ["milestone.plan_published", null, true],
  ] as const)(
    "%s (%s) refreshes candidates and refreshes published work only on publication",
    (type, action, published) => {
      applyEvent(
        client,
        slug,
        ev(type, { data: { plan: "sync", version: 2, action } }),
      );
      expect(refreshes(keys.planCandidates(slug))).toBe(true);
      expect(refreshes(keys.planCandidates("other"))).toBe(false);
      expect(refreshes(keys.needsYou(slug))).toBe(true);
      expect(refreshes(keys.goalHistory(slug, "G-2"))).toBe(true);
      expect(refreshes(keys.board(slug))).toBe(published);
      expect(refreshes(keys.taskPlans(slug))).toBe(published);
      expect(refreshes(keys.taskList(slug))).toBe(published);
    },
  );

  it.each([
    ev("milestone.plan_published", { data: { goal: "G-2", version: 3 } }),
    guarded({ kind: "snapshot", seq: 1, workspaces: [] }),
  ])(
    "still reads the board after $kind followed by a cached status change",
    async (frame) => {
      const queryKey = keys.board(slug);
      client.setQueryData(queryKey, board());
      applyEvent(client, slug, frame);
      applyEvent(
        client,
        slug,
        ev("task.status_changed", {
          task: "T-1",
          data: { from: "todo", to: "done" },
        }),
      );
      const published = {
        task: "T-3",
        goal: "G-2",
        goal_version: 3,
        milestone: "MS-1",
      };
      const next = await client.query({
        queryKey,
        staleTime: Infinity,
        queryFn: () => ({ columns: [{ status: "todo", cards: [published] }] }),
      });
      expect(next.columns[0]?.cards).toContainEqual(published);
    },
  );

  it.each([
    ev("task.status_changed", {
      task: "T-1",
      data: { from: "todo", to: "done" },
    }),
    ev("task.blocked_changed", {
      task: "T-1",
      data: { blocked: true, blocked_by: ["T-2"] },
    }),
    ev("milestone.plan_published"),
    ev("plan.decided", { data: { action: "approve_and_publish" } }),
    guarded({ kind: "snapshot", seq: 1, workspaces: [] }),
  ])(
    "refreshes every cached scope of this project on $kind $type even without a cached project board",
    (frame) => {
      const scope = { goal: "G-2", goal_version: 1 };
      const mine = keys.boardScope(slug, scope);
      const standalone = keys.boardScope(slug, { goal: "unassigned" });
      const theirs = keys.boardScope("other", scope);
      const old = {
        columns: [{ status: "done", total: 25, cards: [{ task: "T-8" }] }],
      };
      for (const key of [mine, standalone, theirs])
        client.setQueryData(key, old);
      applyEvent(client, slug, frame);
      expect(client.getQueryState(mine)?.isInvalidated).toBe(true);
      expect(client.getQueryState(standalone)?.isInvalidated).toBe(true);
      expect(client.getQueryState(theirs)?.isInvalidated).toBe(false);
      expect(client.getQueryData(mine)).toEqual(old);
      expect(client.getQueryData(keys.board(slug))).toBeUndefined();
    },
  );

  it("moves a card between cached columns with no refetch", () => {
    client.setQueryData(keys.board(slug), board());
    applyEvent(
      client,
      slug,
      ev("task.status_changed", {
        task: "T-1",
        data: { from: "todo", to: "in_progress" },
      }),
    );
    const next = client.getQueryData<ReturnType<typeof board>>(
      keys.board(slug),
    );
    expect(next?.columns[0]?.cards).toEqual([]);
    expect(next?.columns[1]?.cards.map((c) => c.task)).toEqual(["T-2", "T-1"]);
    expect(next?.columns[1]?.cards[1]?.status).toBe("in_progress");
    expect(invalidated).toEqual(onlyActivity);
  });

  it("patches blocked on the board and the task cache", () => {
    client.setQueryData(keys.board(slug), board());
    client.setQueryData(keys.task(slug, "T-1"), {
      task: "T-1",
      blocked: false,
      title: "x",
    });
    applyEvent(
      client,
      slug,
      ev("task.blocked_changed", {
        task: "T-1",
        data: { blocked: true, blocked_by: [] },
      }),
    );
    expect(client.getQueryData(keys.task(slug, "T-1"))).toEqual({
      task: "T-1",
      blocked: true,
      title: "x",
    });
    const next = client.getQueryData<ReturnType<typeof board>>(
      keys.board(slug),
    );
    expect(next?.columns[0]?.cards[0]?.blocked).toBe(true);
    expect(invalidated).toEqual(onlyActivity);
  });

  it("patches a task's status and blocked flag in the cached task list with no refetch", () => {
    client.setQueryData(keys.taskList(slug), [
      { task: "T-1", status: "todo", title: "x" },
      { task: "T-2", status: "todo", title: "y" },
    ]);
    applyEvent(
      client,
      slug,
      ev("task.status_changed", {
        task: "T-1",
        data: { from: "review", to: "done" },
      }),
    );
    applyEvent(
      client,
      slug,
      ev("task.blocked_changed", {
        task: "T-2",
        data: { blocked: true, blocked_by: ["T-1"] },
      }),
    );
    expect(client.getQueryData(keys.taskList(slug))).toEqual([
      { task: "T-1", status: "done", title: "x" },
      { task: "T-2", status: "todo", title: "y", blocked: true },
    ]);
    // Each of the two events refreshes the activity list and nothing else.
    expect(invalidated).toEqual([...onlyActivity, ...onlyActivity]);
  });

  it("leaves an uncached task and board alone", () => {
    applyEvent(
      client,
      slug,
      ev("task.status_changed", {
        task: "T-1",
        data: { from: "in_progress", to: "review" },
      }),
    );
    expect(client.getQueryData(keys.task(slug, "T-1"))).toBeUndefined();
    expect(client.getQueryData(keys.board(slug))).toBeUndefined();
    expect(client.getQueryData(keys.taskList(slug))).toBeUndefined();
    expect(invalidated).toEqual(onlyActivity);
  });

  it("invalidates the board when the card or its column is not cached", () => {
    client.setQueryData(keys.board(slug), board());
    applyEvent(
      client,
      slug,
      ev("task.status_changed", {
        task: "T-9",
        data: { from: "todo", to: "done" },
      }),
    );
    expect(hit(keys.board(slug))).toBe(true);
    invalidated = [];
    applyEvent(
      client,
      slug,
      ev("task.status_changed", {
        task: "T-1",
        data: { from: "todo", to: "archived" },
      }),
    );
    expect(hit(keys.board(slug))).toBe(true);
    invalidated = [];
    client.setQueryData(keys.board(slug), { rows: [] });
    applyEvent(
      client,
      slug,
      ev("task.status_changed", {
        task: "T-1",
        data: { from: "todo", to: "done" },
      }),
    );
    expect(hit(keys.board(slug))).toBe(true);
  });

  it("keeps a non-record task cache as it is", () => {
    client.setQueryData(keys.task(slug, "T-1"), "odd");
    applyEvent(
      client,
      slug,
      ev("task.blocked_changed", {
        task: "T-1",
        data: { blocked: true, blocked_by: [] },
      }),
    );
    expect(client.getQueryData(keys.task(slug, "T-1"))).toBe("odd");
  });

  it("falls back to invalidation when the patch data is malformed or the task id is absent", () => {
    applyEvent(
      client,
      slug,
      ev("task.status_changed", { task: "T-1", data: { from: "todo", to: 3 } }),
    );
    expect(hit(keys.board(slug))).toBe(true);
    invalidated = [];
    applyEvent(client, slug, ev("task.blocked_changed", { task: "T-1" }));
    expect(hit(keys.board(slug))).toBe(true);
    invalidated = [];
    client.setQueryData(keys.board(slug), board());
    applyEvent(
      client,
      slug,
      ev("task.status_changed", { data: { from: "todo", to: "done" } }),
    );
    expect(client.getQueryData(keys.board(slug))).toEqual(board());
  });

  it("replaces one workspace live state wholesale from a workspace_changed frame", () => {
    client.setQueryData(keys.workspaceLive(slug, "ws-1"), live("ws-1", "old"));
    const next = live("ws-1", "1 file, +2 -0");
    applyEvent(client, slug, guarded({ kind: "workspace_changed", ...next }));
    expect(client.getQueryData(keys.workspaceLive(slug, "ws-1"))).toEqual(next);
    // The workspace diffs are picked by a predicate rather than a key; the directory listings of the workspace are read again by key.
    expect(invalidated.filter((key) => key !== undefined)).toEqual([
      JSON.stringify(keys.workspaceTrees(slug, "ws-1")),
    ]);
  });

  it("reads the main-change diffs of its project again when the main workspace records", () => {
    const diffKeys = (project: string) => [
      keys.comparison(project, undefined, "main-change"),
      keys.comparison(project, "r5", "main-change"),
      keys.fileDiff(project, undefined, "main-change", "src/a.ts"),
    ];
    const kept = [
      ...diffKeys("other"),
      keys.comparison(slug, undefined, "C-4"),
      keys.fileDiff(slug, "r1", "C-4", "src/a.ts"),
    ];
    for (const key of [...diffKeys(slug), ...kept]) {
      client.setQueryData(key, {});
    }
    const invalid = (key: readonly unknown[]) =>
      client.getQueryState(key)?.isInvalidated;
    // A task workspace's record names its task, so main's change stays as it is.
    applyEvent(
      client,
      slug,
      ev("changeset.recorded", { task: "T-1", workspace: "ws-2" }),
    );
    expect(diffKeys(slug).map(invalid)).toEqual([false, false, false]);
    applyEvent(
      client,
      slug,
      ev("changeset.recorded", { task: null, workspace: "ws-1" }),
    );
    expect(diffKeys(slug).map(invalid)).toEqual([true, true, true]);
    expect(kept.map(invalid)).toEqual(kept.map(() => false));
  });

  it("reads Needs you, the board and the agents again when a stall starts or stops waiting for a person", () => {
    client.setQueryData(keys.workspaceLive(slug, "ws-1"), live("ws-1", "x"));
    applyEvent(
      client,
      slug,
      guarded({
        kind: "workspace_changed",
        ...live("ws-1", "x"),
        stalled: true,
      }),
    );
    expect(hit(keys.needsYou(slug))).toBe(true);
    expect(hit(keys.board(slug))).toBe(true);
    expect(hit(keys.agents(slug))).toBe(true);
    invalidated = [];
    applyEvent(
      client,
      slug,
      guarded({
        kind: "workspace_changed",
        ...live("ws-1", "y"),
        stalled: true,
      }),
    );
    expect(hit(keys.needsYou(slug))).toBe(false);
  });

  it("reads Needs you again when a waiting stall changes what fold saw, and leaves it alone for a stall nobody waits on", () => {
    const seen = (state: "silent" | "long_call") => ({
      state,
      call: state === "long_call" ? ("command" as const) : null,
      slot: null,
      since: 1,
      supervised: true,
      told: [],
    });
    const frame = (state: "silent" | "long_call", stalled: boolean) =>
      guarded({
        kind: "workspace_changed",
        ...live("ws-1", "x"),
        stalled,
        activity: seen(state),
      });
    client.setQueryData(keys.workspaceLive(slug, "ws-1"), {
      ...live("ws-1", "x"),
      stalled: true,
      activity: seen("silent"),
    });
    applyEvent(client, slug, frame("long_call", true));
    expect(hit(keys.needsYou(slug))).toBe(true);
    expect(hit(keys.board(slug))).toBe(false);
    invalidated = [];
    client.setQueryData(keys.workspaceLive(slug, "ws-1"), {
      ...live("ws-1", "x"),
      activity: seen("silent"),
    });
    applyEvent(client, slug, frame("long_call", false));
    expect(hit(keys.needsYou(slug))).toBe(false);
  });

  it("reads the directory listings of a workspace again when it changes", () => {
    const tree = [slug, "workspace", "ws-1", "tree", "src"];
    const other = [slug, "workspace", "ws-2", "tree", "src"];
    client.setQueryData(tree, []);
    client.setQueryData(other, []);
    applyEvent(
      client,
      slug,
      guarded({ kind: "workspace_changed", ...live("ws-1", "1 file, +2 -0") }),
    );
    expect(client.getQueryState(tree)?.isInvalidated).toBe(true);
    expect(client.getQueryState(other)?.isInvalidated).toBe(false);
    client.setQueryData(tree, []);
    applyEvent(
      client,
      slug,
      guarded({ kind: "snapshot", seq: 3, workspaces: [live("ws-1", "x")] }),
    );
    expect(client.getQueryState(tree)?.isInvalidated).toBe(true);
  });

  it("leaves the trees and files of a revision alone when the project is read again", () => {
    const tree = keys.revisionTree(slug, "r1", "");
    const file = keys.revisionFile(slug, "r1", "a.txt");
    client.setQueryData(tree, []);
    client.setQueryData(file, {});
    client.setQueryData(keys.repository(slug), {});
    invalidateProject(client, slug);
    expect(client.getQueryState(keys.repository(slug))?.isInvalidated).toBe(
      true,
    );
    expect(client.getQueryState(tree)?.isInvalidated).toBe(false);
    expect(client.getQueryState(file)?.isInvalidated).toBe(false);
  });

  it("leaves the workspace list and the activity list alone on a workspace_changed frame", () => {
    client.setQueryData(keys.workspaces(slug), [{ workspace: "ws-1" }]);
    applyEvent(
      client,
      slug,
      guarded({ kind: "workspace_changed", ...live("ws-1", "1 file, +2 -0") }),
    );
    expect(client.getQueryData(keys.workspaces(slug))).toEqual([
      { workspace: "ws-1" },
    ]);
    expect(hit(keys.workspaces(slug))).toBe(false);
    expect(hit(keys.activity(slug))).toBe(false);
  });

  it("patches the presence of the named agent in every agent list with no refetch", () => {
    client.setQueryData(keys.agents(slug), [
      { name: "frontend", presence: "active", tags: [] },
      { name: "backend", presence: "active", tags: [] },
    ]);
    client.setQueryData(keys.agentBar(slug), [
      { name: "frontend", presence: "active", working: 1, stalled: 0 },
    ]);
    const readers = {
      readers: [{ name: "frontend", role: "area_lead" }],
    };
    client.setQueryData(keys.taskReaders(slug, "T-2"), readers);
    applyEvent(
      client,
      slug,
      guarded({
        kind: "agent_presence_changed",
        agent: "frontend",
        presence: "idle",
      }),
    );
    expect(client.getQueryData(keys.agents(slug))).toEqual([
      { name: "frontend", presence: "idle", tags: [] },
      { name: "backend", presence: "active", tags: [] },
    ]);
    expect(client.getQueryData(keys.agentBar(slug))).toEqual([
      { name: "frontend", presence: "idle", working: 1, stalled: 0 },
    ]);
    expect(client.getQueryData(keys.taskReaders(slug, "T-2"))).toBe(readers);
    expect(invalidated).toEqual([]);
  });

  it("records a worker_output frame as the worker's latest step and refetches nothing", () => {
    const agents = [{ name: "web-worker", presence: "idle", tags: [] }];
    client.setQueryData(keys.agents(slug), agents);
    const frame = (agent: string, step: string, tool: string | null) =>
      guarded({ kind: "worker_output", agent, step, tool, text_length: null });
    applyEvent(client, slug, frame("web-worker", "text", null));
    applyEvent(client, slug, frame("web-lead", "tool_use", "Agent"));
    applyEvent(client, slug, frame("web-worker", "tool_use", "Edit"));
    expect(client.getQueryData(keys.workerSteps(slug))).toEqual({
      "web-worker": { step: "tool_use", tool: "Edit" },
      "web-lead": { step: "tool_use", tool: "Agent" },
    });
    expect(client.getQueryData(keys.agents(slug))).toBe(agents);
    expect(invalidated).toEqual([]);
  });

  describe("a checks_output frame", () => {
    const frame = (fields: Record<string, unknown> = {}) =>
      guarded({
        kind: "checks_output",
        run: "cr-4",
        position: 1,
        name: "test",
        setup: false,
        log_bytes: 12,
        running: true,
        ...fields,
      });
    const key = keys.checkRun(slug, "cr-4");
    const output = (bytes: number) => ({
      running: { position: 1, log_bytes: bytes },
    });

    /** An observed read of the run whose every fetch is answered by the test. */
    function observe() {
      const answers: ((bytes: number) => void)[] = [];
      let signals = 0;
      const observer = new QueryObserver(client, {
        queryKey: key,
        queryFn: () => {
          signals += 1;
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
        async answer(bytes: number) {
          await vi.waitFor(() => {
            expect(answers.length).toBeGreaterThan(0);
          });
          answers.shift()?.(bytes);
        },
        stop,
      };
    }

    const idle = () =>
      vi.waitFor(() => {
        expect(client.isFetching()).toBe(0);
      });

    it("reads the run's new output through the log that follows it, and no other cache", async () => {
      const read = observe();
      await read.answer(5);
      await idle();
      const release = watchLiveLog(client, slug, "cr-4", true);
      applyEvent(client, slug, frame());
      await read.answer(12);
      await idle();
      expect(read.reads()).toBe(2);
      expect(
        client.getQueryData<ReturnType<typeof output>>(key)?.running.log_bytes,
      ).toBe(12);
      expect(invalidated).toEqual([JSON.stringify(key)]);
      release();
      read.stop();
    });

    it("reads nothing for output while no log of the run is on screen", async () => {
      const read = observe();
      await read.answer(5);
      await idle();
      applyEvent(client, slug, frame());
      expect(read.reads()).toBe(1);
      expect(invalidated).toEqual([]);
      read.stop();
    });

    it("reads at once for a command's end, with no log on screen", async () => {
      const read = observe();
      await read.answer(5);
      await idle();
      applyEvent(client, slug, frame({ running: false }));
      await read.answer(12);
      await idle();
      expect(read.reads()).toBe(2);
      read.stop();
    });
  });

  it("reads each running check run again at a snapshot, and no ended one", () => {
    const running = keys.checkRun(slug, "cr-4");
    const ended = keys.checkRun(slug, "cr-3");
    const elsewhere = keys.checkRun("other", "cr-4");
    client.setQueryData(running, { state: "running" });
    client.setQueryData(ended, { state: "passed" });
    client.setQueryData(elsewhere, { state: "running" });
    applyEvent(
      client,
      slug,
      guarded({ kind: "snapshot", seq: 3, workspaces: [] }),
    );
    const stale = (key: readonly unknown[]) =>
      client.getQueryState(key)?.isInvalidated;
    expect(stale(running)).toBe(true);
    expect(stale(ended)).toBe(false);
    expect(stale(elsewhere)).toBe(false);
  });

  it("reads again, for a message_pushed frame, the chat list and the pushed thread of its project", () => {
    const holding = (s: string): QueryKey[] => [
      messagesQuery(s).queryKey,
      threadQuery(s, "m-208").queryKey,
    ];
    const others: QueryKey[] = [
      threadQuery(slug, "m-9").queryKey,
      requestThreadQuery(slug, "RQ-4", "m-208").queryKey,
      requestQuery(slug, "RQ-4").queryKey,
      proposalThreadsQuery(slug, "P-3").queryKey,
      taskMessagesQuery(slug, "T-1").queryKey,
      ...holding("other"),
    ];
    const cache = new QueryClient();
    for (const project of [slug, "other"]) {
      const thread = { id: "m-208", messages: [] };
      cache.setQueryData(keys.messages(project), {
        items: [thread],
        more: false,
      });
      cache.setQueryData(keys.messagesThread(project, "m-208"), thread);
    }
    cache.setQueryData(keys.messagesThread(slug, "m-9"), {
      id: "m-9",
      messages: [],
    });
    for (const key of others.slice(1, -2)) {
      cache.setQueryData(key, {});
    }
    applyEvent(
      cache,
      slug,
      guarded({
        kind: "message_pushed",
        message: "m-210",
        thread: "m-208",
        agent: "backend",
      }),
    );
    const stale = (key: readonly unknown[]) =>
      cache.getQueryState(key)?.isInvalidated;
    expect(holding(slug).map(stale)).toEqual([true, true]);
    expect(others.map(stale)).toEqual(others.map(() => false));
  });

  it("refetches only the waiting-changes group and the run lists for a direct_change_queue_changed frame", () => {
    applyEvent(
      client,
      slug,
      guarded({ kind: "direct_change_queue_changed", changeset: "C-40" }),
    );
    expect(invalidated).toEqual([
      JSON.stringify(keys.waitingChanges(slug)),
      JSON.stringify(keys.checkRunLists(slug)),
    ]);
  });

  it("refetches only the project's workers for a worker_queue_changed frame", () => {
    applyEvent(
      client,
      slug,
      guarded({ kind: "worker_queue_changed", count: 2 }),
    );
    expect(invalidated).toEqual([JSON.stringify(keys.workers(slug))]);
  });

  it("reads the board and the parent's task again for a recorded flow test, and no other task", () => {
    applyEvent(
      client,
      slug,
      ev("flow_test.recorded", {
        task: "T-7",
        actor: "human:tanim",
        data: { result: "passed" },
      }),
    );
    expect(hit(keys.board(slug))).toBe(true);
    expect(hit(keys.task(slug, "T-7"))).toBe(true);
    expect(hit(keys.activity(slug))).toBe(true);
    expect(refreshes(keys.task(slug, "T-8"))).toBe(false);
    expect(refreshes(keys.needsYou(slug))).toBe(false);
  });

  it("refetches only the project's Needs you for a needs_you_changed frame", () => {
    applyEvent(
      client,
      slug,
      guarded({ kind: "needs_you_changed", project: slug }),
    );
    expect(invalidated).toEqual([JSON.stringify(keys.needsYou(slug))]);
  });

  it("refetches the agents and the workers when a worker's turn starts or ends", () => {
    client.setQueryData(keys.agents(slug), [{ name: "web-lead" }]);
    for (const step of ["init", "result", "result_error"]) {
      invalidated = [];
      applyEvent(
        client,
        slug,
        guarded({
          kind: "worker_output",
          agent: "web-lead",
          step,
          tool: null,
          text_length: null,
        }),
      );
      expect(hit(keys.agents(slug)), step).toBe(true);
      expect(hit(keys.mainStatus(slug)), step).toBe(true);
      expect(hit(keys.workers(slug)), step).toBe(true);
      expect(hit(keys.activity(slug)), step).toBe(false);
      expect(hit(keys.needsYou(slug)), step).toBe(step !== "init");
      expect(hit(keys.cost(slug)), step).toBe(step !== "init");
      expect(hit(keys.projects()), step).toBe(step !== "init");
    }
  });

  it("refetches an agent list that does not hold the agent and leaves other projects alone", () => {
    client.setQueryData(keys.agents(slug), [
      { name: "backend", presence: "idle" },
    ]);
    client.setQueryData(keys.agents("other"), [
      { name: "frontend", presence: "active" },
    ]);
    applyEvent(
      client,
      slug,
      guarded({
        kind: "agent_presence_changed",
        agent: "frontend",
        presence: "active",
      }),
    );
    expect(hit(keys.agents(slug))).toBe(true);
    expect(hit(keys.activity(slug))).toBe(false);
    expect(client.getQueryData(keys.agents("other"))).toEqual([
      { name: "frontend", presence: "active" },
    ]);
  });

  it("patches only a list of records that holds the agent", () => {
    const frame = { agent: "frontend", presence: "offline" } as const;
    expect(patchPresence(undefined, frame)).toBeNull();
    expect(patchPresence({ agents: [] }, frame)).toBeNull();
    expect(patchPresence(["frontend"], frame)).toBeNull();
    expect(patchPresence([{ name: "backend" }], frame)).toBeNull();
    expect(
      patchPresence([{ name: "frontend", presence: "idle" }], frame),
    ).toEqual([{ name: "frontend", presence: "offline" }]);
  });

  it("replaces every live state on a snapshot and drops absent ones", () => {
    client.setQueryData(keys.workspaceLive(slug, "ws-1"), live("ws-1", "a"));
    client.setQueryData(keys.workspaceLive(slug, "ws-2"), live("ws-2", "b"));
    client.setQueryData(keys.workspaceLive("other", "ws-2"), live("ws-2", "c"));
    client.setQueryData(keys.workspace(slug, "ws-2"), { id: "ws-2" });
    const one = live("ws-1", "seven");
    const three = live("ws-3", "three");
    applyEvent(
      client,
      slug,
      guarded({ kind: "snapshot", seq: 5, workspaces: [one, three] }),
    );
    expect(client.getQueryData(keys.workspaceLive(slug, "ws-1"))).toEqual(one);
    expect(
      client.getQueryData(keys.workspaceLive(slug, "ws-2")),
    ).toBeUndefined();
    expect(client.getQueryData(keys.workspaceLive(slug, "ws-3"))).toEqual(
      three,
    );
    expect(client.getQueryData(keys.workspaceLive("other", "ws-2"))).toEqual(
      live("ws-2", "c"),
    );
    expect(client.getQueryData(keys.workspace(slug, "ws-2"))).toEqual({
      id: "ws-2",
    });
    // The workspace diffs, picked by a predicate, the directory listings of the live workspaces and the areas are read again.
    const areas = JSON.stringify(keys.areas(slug));
    expect(
      invalidated.every(
        (key) => key === undefined || key === areas || key.includes('"tree"'),
      ),
    ).toBe(true);
  });
});

describe("invalidation rules", () => {
  it("invalidates the repository keys for remote.pulled", () => {
    applyEvent(client, slug, ev("remote.pulled"));
    expect(hit(keys.repository(slug))).toBe(true);
    expect(hit(keys.board(slug))).toBe(false);
  });

  it("refreshes the Git status for every remote event", () => {
    for (const type of [
      "remote.pushed",
      "remote.push_failed",
      "remote.pulled",
    ]) {
      invalidated = [];
      applyEvent(client, slug, ev(type));
      expect(hit(keys.git(slug))).toBe(true);
    }
  });

  it("refreshes the revisions and tasks when a Git commit is written", () => {
    applyEvent(client, slug, ev("git.committed", { revision: "r8" }));
    expect(hit(keys.repository(slug))).toBe(true);
    expect(hit(keys.git(slug))).toBe(true);
    expect(hit(keys.tasks(slug))).toBe(true);
  });

  it("refreshes the Git status and the project for a failed or outside commit", () => {
    for (const type of ["git.commit_failed", "git.outside_commits"]) {
      invalidated = [];
      applyEvent(client, slug, ev(type));
      expect(hit(keys.git(slug))).toBe(true);
      expect(hit(keys.project(slug))).toBe(true);
      expect(hit(keys.proposals(slug))).toBe(false);
    }
  });

  it("refreshes Needs you when the Git branch moves or comes back, or the project folder waits", () => {
    for (const type of [
      "git.head_moved",
      "git.uncommitted_changes",
      "git.attention_cleared",
    ]) {
      invalidated = [];
      applyEvent(client, slug, ev(type));
      expect(hit(keys.needsYou(slug))).toBe(true);
      expect(hit(keys.project(slug))).toBe(true);
    }
    invalidated = [];
    applyEvent(client, slug, ev("git.outside_commits"));
    expect(hit(keys.needsYou(slug))).toBe(false);
  });

  it("refreshes Needs you when an integration is held by main's checks file and when main moves, and not for other integration events", () => {
    for (const type of ["integration.held", "main.advanced"]) {
      invalidated = [];
      applyEvent(client, slug, ev(type));
      expect(hit(keys.needsYou(slug)), type).toBe(true);
    }
    invalidated = [];
    applyEvent(client, slug, ev("integration.queued", { proposal: "P-3" }));
    expect(hit(keys.needsYou(slug))).toBe(false);
    expect(hit(keys.proposal(slug, "P-3"))).toBe(true);
  });

  it("refreshes the work that waits for main on each event that changes it: main moves, a workspace opens, closes or changes hands, a checkpoint or changeset, and a task edit", () => {
    for (const type of [
      "main.advanced",
      "workspace.created",
      "workspace.adopted",
      "workspace.archived",
      "workspace.abandoned",
      "workspace.missing",
      "workspace.recovered",
      "workspace.synced",
      "claim.taken_over",
      "checkpoint.recorded",
      "checkpoint.pruned",
      "changeset.recorded",
      "task.updated",
    ]) {
      invalidated = [];
      applyEvent(client, slug, ev(type));
      expect(refreshes(keys.waitingChanges(slug)), type).toBe(true);
    }
  });

  it("refreshes the review batches and their merged changes when main moves", () => {
    invalidated = [];
    applyEvent(client, slug, ev("main.advanced", { revision: "r9" }));
    expect(hit(keys.reviewBatches(slug))).toBe(true);
    expect(refreshes(keys.reviewBatchDiff(slug, "rb-3"))).toBe(true);
    expect(refreshes(keys.reviewBatchFileDiff(slug, "rb-3", "a.ts"))).toBe(
      true,
    );
    expect(refreshes(keys.reviewBatchFile(slug, "rb-3", "a.ts"))).toBe(true);
  });

  it("refreshes the run lists for each check run event, each integration event, a queue move and a move of main, and not for a message", () => {
    for (const [type, extra] of [
      ["checks.started", { data: { run: "cr-9", stage: "proposal" } }],
      ["checks.finished", { data: { run: "cr-9", stage: "integration" } }],
      ["integration.queued", {}],
      ["integration.succeeded", { proposal: "P-3" }],
      ["review.submitted", { proposal: "P-3" }],
      ["review.batch_ready", { data: { batch: "rb-3" } }],
      ["main.advanced", {}],
    ] as const) {
      invalidated = [];
      applyEvent(client, slug, ev(type, extra));
      expect(hit(keys.checkRunLists(slug)), type).toBe(true);
    }
    invalidated = [];
    applyEvent(client, slug, ev("message.sent"));
    expect(hit(keys.checkRunLists(slug))).toBe(false);
  });

  it("refreshes the review batches for a batch's queued integration and its members' integrations, and not for a single one", () => {
    for (const type of ["integration.queued", "integration.succeeded"]) {
      invalidated = [];
      applyEvent(client, slug, ev(type, { data: { batch: "rb-3" } }));
      expect(hit(keys.reviewBatches(slug)), type).toBe(true);
    }
    invalidated = [];
    applyEvent(client, slug, ev("integration.queued", { proposal: "P-3" }));
    expect(hit(keys.reviewBatches(slug))).toBe(false);
  });

  it("refreshes Needs you and the project for each step of a stash", () => {
    for (const type of [
      "stash.pushed",
      "stash.applied",
      "stash.conflicted",
      "stash.dropped",
      "stash.discarded",
    ]) {
      invalidated = [];
      applyEvent(client, slug, ev(type));
      expect(hit(keys.needsYou(slug))).toBe(true);
      expect(hit(keys.project(slug))).toBe(true);
      expect(hit(keys.stash(slug))).toBe(true);
      expect(hit(keys.board(slug))).toBe(false);
    }
  });

  it("refreshes Needs you and the project when a worker's change of the project folder opens or ends", () => {
    for (const type of [
      "folder.agent_changed",
      "folder.agent_change_cleared",
    ]) {
      invalidated = [];
      applyEvent(client, slug, ev(type));
      expect(hit(keys.needsYou(slug)), type).toBe(true);
      expect(hit(keys.project(slug)), type).toBe(true);
      expect(hit(keys.board(slug)), type).toBe(false);
    }
  });

  it("refreshes Needs you and the shared paths for every event of shared files", () => {
    for (const type of [
      "shared.changed",
      "shared.changes_dismissed",
      "shared.paths_changed",
      "shared.file_changed",
    ]) {
      invalidated = [];
      applyEvent(client, slug, ev(type));
      expect(hit(keys.needsYou(slug)), type).toBe(true);
      expect(hit(keys.shared(slug)), type).toBe(true);
      expect(hit(keys.board(slug)), type).toBe(false);
    }
  });

  it("refreshes Needs you and the workers, and not the board, for every event of the setup preflight", () => {
    for (const type of [
      "setup.preflight_finished",
      "setup.preflight_overridden",
    ]) {
      invalidated = [];
      applyEvent(client, slug, ev(type));
      expect(hit(keys.needsYou(slug)), type).toBe(true);
      expect(hit(keys.workers(slug)), type).toBe(true);
      expect(hit(keys.board(slug)), type).toBe(false);
    }
  });

  it("invalidates repository and board, and no proposal key, for a pull integration", () => {
    for (const type of [
      "integration.succeeded",
      "integration.conflicted",
      "main.advanced",
    ]) {
      invalidated = [];
      applyEvent(client, slug, ev(type));
      expect(hit(keys.repository(slug))).toBe(true);
      expect(hit(keys.board(slug))).toBe(true);
      expect(invalidated.filter((k) => k?.includes("proposal"))).toEqual([]);
    }
  });

  it("invalidates the proposal, task and repository keys for a proposal integration", () => {
    applyEvent(
      client,
      slug,
      ev("integration.succeeded", { proposal: "P-4", task: "T-2" }),
    );
    expect(hit(keys.proposal(slug, "P-4"))).toBe(true);
    expect(hit(keys.proposals(slug))).toBe(true);
    expect(hit(keys.task(slug, "T-2"))).toBe(true);
    expect(hit(keys.repository(slug))).toBe(true);
    invalidated = [];
    applyEvent(
      client,
      slug,
      ev("proposal.integrated", { proposal: "P-4", task: "T-2" }),
    );
    expect(hit(keys.repository(slug))).toBe(true);
    expect(hit(keys.proposal(slug, "P-4"))).toBe(true);
    expect(hit(keys.board(slug))).toBe(true);
  });

  it("invalidates the board with the attention list for proposal, review and message events", () => {
    for (const type of [
      "proposal.opened",
      "review.comment_added",
      "message.sent",
    ]) {
      invalidated = [];
      applyEvent(client, slug, ev(type, { proposal: "P-4" }));
      expect(hit(keys.board(slug))).toBe(true);
    }
    invalidated = [];
    applyEvent(client, slug, ev("review.submitted", { proposal: "P-4" }));
    expect(hit(keys.proposal(slug, "P-4"))).toBe(true);
    invalidated = [];
    applyEvent(client, slug, ev("message.acknowledged"));
    expect(hit(keys.messages(slug))).toBe(true);
    invalidated = [];
    applyEvent(
      client,
      slug,
      ev("proposal.version_added", { proposal: "P-4", task: "T-1" }),
    );
    expect(hit(keys.proposals(slug))).toBe(true);
    expect(hit(keys.repository(slug))).toBe(false);
  });

  it("refreshes the request list and the named request for request events", () => {
    expect(domainOf("request.created")).toBe("request");
    applyEvent(
      client,
      slug,
      ev("request.created", { data: { request: "RQ-7" } }),
    );
    expect(hit(keys.requests(slug))).toBe(true);
    expect(hit(keys.request(slug, "RQ-7"))).toBe(true);
    expect(hit(keys.board(slug))).toBe(false);
    invalidated = [];
    applyEvent(
      client,
      slug,
      ev("request.draft_submitted", { data: { request: "RQ-4", version: 2 } }),
    );
    expect(hit(keys.request(slug, "RQ-4"))).toBe(true);
    invalidated = [];
    applyEvent(client, slug, ev("request.closed", { data: {} }));
    expect(hit(keys.requests(slug))).toBe(true);
    expect(invalidated.some((k) => k?.includes('"request"'))).toBe(false);
  });

  it("puts the tasks an approval created on the board", () => {
    applyEvent(
      client,
      slug,
      ev("request.approved", {
        data: { request: "RQ-4", version: 2, tasks: ["T-12", "T-13"] },
      }),
    );
    expect(hit(keys.request(slug, "RQ-4"))).toBe(true);
    expect(hit(keys.board(slug))).toBe(true);
    expect(hit(keys.task(slug, "T-12"))).toBe(true);
    expect(hit(keys.task(slug, "T-13"))).toBe(true);
    invalidated = [];
    applyEvent(
      client,
      slug,
      ev("request.approved", { data: { request: "RQ-5", tasks: "T-1" } }),
    );
    expect(hit(keys.board(slug))).toBe(true);
    expect(hit(keys.task(slug, "T-1"))).toBe(false);
  });

  it("refreshes the linked task, whose question attention an ask opens, its closure ends and its reopen restores", () => {
    for (const type of [
      "message.sent",
      "message.ask_closed",
      "message.ask_reopened",
    ]) {
      invalidated = [];
      applyEvent(client, slug, ev(type, { task: "T-3" }));
      expect(hit(keys.task(slug, "T-3")), type).toBe(true);
      expect(hit(keys.board(slug)), type).toBe(true);
      expect(hit(keys.needsYou(slug)), type).toBe(true);
    }
  });

  it("refreshes the request whose thread a message joins", () => {
    applyEvent(
      client,
      slug,
      ev("message.sent", { data: { message: "m-3", request: "RQ-4" } }),
    );
    expect(hit(keys.messages(slug))).toBe(true);
    expect(hit(keys.request(slug, "RQ-4"))).toBe(true);
    invalidated = [];
    applyEvent(client, slug, ev("message.sent", { data: { message: "m-4" } }));
    expect(invalidated.some((k) => k?.includes('"request"'))).toBe(false);
  });

  it("invalidates board, workspace and agents keys for claim.stale", () => {
    applyEvent(
      client,
      slug,
      ev("claim.stale", { task: "T-2", workspace: "ws-6" }),
    );
    expect(hit(keys.board(slug))).toBe(true);
    expect(hit(keys.workspaces(slug))).toBe(true);
    expect(hit(keys.workspace(slug, "ws-6"))).toBe(true);
    expect(hit(keys.agents(slug))).toBe(true);
  });

  it("refreshes the proposals list and the proposal page when a reviewer takes, releases or loses a review claim", () => {
    for (const type of [
      "claim.acquired",
      "claim.released",
      "claim.taken_over",
    ]) {
      invalidated = [];
      applyEvent(
        client,
        slug,
        ev(type, {
          task: "T-2",
          proposal: "P-3",
          data: { kind: "review", proposal: "P-3" },
        }),
      );
      expect(hit(keys.proposals(slug)), type).toBe(true);
      expect(hit(keys.proposal(slug, "P-3")), type).toBe(true);
      expect(hit(keys.board(slug)), type).toBe(true);
    }
    invalidated = [];
    applyEvent(client, slug, ev("claim.acquired", { task: "T-2" }));
    expect(hit(keys.proposals(slug))).toBe(false);
  });

  it("refreshes the waiting-changes group when a direct integration's check run starts or ends, and for no other purpose", () => {
    for (const type of ["checks.started", "checks.finished"]) {
      invalidated = [];
      applyEvent(
        client,
        slug,
        ev(type, { data: { run: "cr-5", purpose: "integrate_direct" } }),
      );
      expect(hit(keys.waitingChanges(slug)), type).toBe(true);
      invalidated = [];
      applyEvent(
        client,
        slug,
        ev(type, { task: "T-2", data: { run: "cr-6", purpose: "integrate" } }),
      );
      expect(hit(keys.waitingChanges(slug)), type).toBe(false);
    }
  });

  it("refreshes the agents, whose workspaces name the run that goes, and the board when a check run starts or ends", () => {
    for (const type of ["checks.started", "checks.finished"]) {
      invalidated = [];
      applyEvent(
        client,
        slug,
        ev(type, { task: "T-2", workspace: "ws-6", data: { run: "cr-4" } }),
      );
      expect(hit(keys.agents(slug)), type).toBe(true);
      expect(hit(keys.board(slug)), type).toBe(true);
    }
  });

  it("refreshes the earlier failed run and the proposal pages when a pass marks its checks flaky", () => {
    invalidated = [];
    applyEvent(
      client,
      slug,
      ev("checks.flaky", {
        task: "T-2",
        proposal: "P-4",
        data: { run: "cr-3", passed_run: "cr-5", checks: ["unit"] },
      }),
    );
    expect(hit(keys.checkRun(slug, "cr-3"))).toBe(true);
    expect(hit(keys.proposal(slug, "P-4"))).toBe(true);
    expect(hit(keys.proposals(slug))).toBe(true);
  });

  it("refreshes the workers, their questions and the needs-you list for worker events", () => {
    applyEvent(client, slug, ev("worker.permission_asked"));
    for (const key of [
      keys.agents(slug),
      keys.workers(slug),
      keys.workerQuestions(slug),
      keys.needsYou(slug),
    ]) {
      expect(hit(key)).toBe(true);
    }
  });

  it("refreshes the notice settings, the target's send log and Needs you when a notice target changes", () => {
    applyEvent(
      client,
      slug,
      ev("notify.target_changed", {
        actor: "fold",
        data: {
          target: "nt-3",
          name: "Team Slack",
          host: true,
          state: "failing",
        },
      }),
    );
    expect(hit(keys.notify(slug))).toBe(true);
    expect(refreshes(keys.notifySends(slug, "nt-3"))).toBe(true);
    expect(hit(keys.needsYou(slug))).toBe(true);
    expect(refreshes(keys.notify("other"))).toBe(false);
    expect(refreshes(keys.board(slug))).toBe(false);
  });

  it("refreshes the workers for a change of the worker limits", () => {
    applyEvent(client, slug, ev("workers.limits_changed"));
    expect(hit(keys.workers(slug))).toBe(true);
  });

  it("refreshes the project, the workers and the agents for a pause and a resume", () => {
    for (const type of ["project.paused", "project.resumed"]) {
      invalidated = [];
      applyEvent(client, slug, ev(type));
      for (const key of [
        keys.project(slug),
        keys.workers(slug),
        keys.agents(slug),
      ]) {
        expect(hit(key)).toBe(true);
      }
    }
  });

  it("reads the plans again only when a task is created or deleted, since no plan event exists", () => {
    for (const type of ["task.created", "task.deleted"]) {
      invalidated = [];
      applyEvent(client, slug, ev(type, { task: "T-3" }));
      expect(refreshes(keys.taskPlans(slug)), type).toBe(true);
      expect(refreshes(keys.taskPlan(slug, "T-1")), type).toBe(true);
    }
    for (const type of ["task.updated", "task.archived", "task.hold_set"]) {
      invalidated = [];
      applyEvent(client, slug, ev(type, { task: "T-3" }));
      expect(refreshes(keys.taskPlans(slug)), type).toBe(false);
    }
  });

  it("reads the task again when a task.updated names the model among its fields", () => {
    applyEvent(
      client,
      slug,
      ev("task.updated", { task: "T-3", data: { fields: ["model"] } }),
    );
    expect(refreshes(keys.task(slug, "T-3"))).toBe(true);
  });

  it("reads the task list again when a task is created, changed, archived, held or marked", () => {
    for (const type of [
      "task.created",
      "task.updated",
      "task.archived",
      "task.deleted",
      "task.hold_set",
      "task.human_review_set",
    ]) {
      invalidated = [];
      applyEvent(client, slug, ev(type, { task: "T-3" }));
      expect(hit(keys.taskList(slug)), type).toBe(true);
    }
  });

  it("refreshes a task's feedback readers when the task, its claim, a worker or the main tag changes", () => {
    for (const [type, extra] of [
      ["task.updated", { task: "T-3" }],
      ["task.human_review_set", { task: "T-3" }],
      ["claim.acquired", { task: "T-3" }],
      ["worker.started", {}],
      ["agent.tag_added", {}],
    ] as const) {
      invalidated = [];
      applyEvent(client, slug, ev(type, extra));
      expect(refreshes(keys.taskReaders(slug, "T-3")), type).toBe(true);
    }
    invalidated = [];
    applyEvent(client, slug, ev("task.updated", { task: "T-4" }));
    expect(refreshes(keys.taskReaders(slug, "T-3"))).toBe(false);
  });

  it("refreshes Needs you, the workers and the agents when a worker's turn starts or ends a wait", () => {
    for (const type of ["worker.waiting", "worker.wait_ended"]) {
      invalidated = [];
      applyEvent(client, slug, ev(type));
      expect(hit(keys.needsYou(slug)), type).toBe(true);
      expect(hit(keys.workers(slug)), type).toBe(true);
      expect(hit(keys.agents(slug)), type).toBe(true);
    }
  });

  it("refreshes the board, the task and Needs you when a renewal clears a stale claim", () => {
    invalidated = [];
    applyEvent(
      client,
      slug,
      ev("claim.renewed", {
        task: "T-3",
        data: { task: "T-3", agent: "web-worker" },
      }),
    );
    expect(hit(keys.board(slug))).toBe(true);
    expect(hit(keys.task(slug, "T-3"))).toBe(true);
    expect(hit(keys.needsYou(slug))).toBe(true);
  });

  it.each([
    "workers.account_changed",
    "workers.roles_changed",
    "worker.route_bound",
    "worker.route_planned",
  ])(
    "refreshes only this project's account and recovery choices after %s",
    (type) => {
      applyEvent(client, slug, ev(type));
      expect(hit(keys.workers(slug))).toBe(true);
      expect(hit(keys.needsYou(slug))).toBe(true);
      expect(refreshes(keys.workers("other"))).toBe(false);
      expect(refreshes(keys.needsYou("other"))).toBe(false);
    },
  );

  it("refreshes the experiments when one starts or is decided", () => {
    for (const type of ["experiment.started", "experiment.decided"]) {
      invalidated = [];
      applyEvent(client, slug, ev(type));
      expect(hit(keys.experiments(slug)), type).toBe(true);
      expect(refreshes(keys.experiments("other")), type).toBe(false);
    }
  });

  it("refreshes the knowledge and Needs you when an entry is recorded or decided", () => {
    for (const type of ["knowledge.recorded", "knowledge.decided"]) {
      invalidated = [];
      applyEvent(client, slug, ev(type));
      expect(hit(keys.knowledge(slug)), type).toBe(true);
      expect(hit(keys.needsYou(slug)), type).toBe(true);
      expect(refreshes(keys.knowledge("other")), type).toBe(false);
      expect(hit(keys.workers(slug)), type).toBe(false);
    }
    invalidated = [];
    applyEvent(client, slug, ev("knowledge.switched"));
    expect(hit(keys.knowledge(slug))).toBe(true);
    expect(hit(keys.workers(slug))).toBe(true);
  });

  it("refreshes the workers when a person chooses the team mode", () => {
    applyEvent(client, slug, ev("team_mode.changed"));
    expect(hit(keys.workers(slug))).toBe(true);
    expect(refreshes(keys.workers("other"))).toBe(false);
  });

  it("refreshes the workers for a new or changed area", () => {
    for (const type of ["area.defined", "area.updated"]) {
      invalidated = [];
      applyEvent(client, slug, ev(type));
      expect(hit(keys.workers(slug))).toBe(true);
    }
  });

  it("refreshes the needs-you list for the events that change it", () => {
    const cases: [string, Record<string, unknown>][] = [
      ["message.sent", {}],
      ["review.submitted", { proposal: "P-3" }],
      ["task.human_review_set", { task: "T-3" }],
      ["task.status_changed", { task: "T-3" }],
      ["task.hold_set", { task: "T-3" }],
      ["task.updated", { task: "T-3" }],
      ["proposal.opened", { proposal: "P-3" }],
      ["request.draft_submitted", { data: { request: "RQ-4" } }],
      ["request.approved", { data: { request: "RQ-4", tasks: [] } }],
      ["human_change.conflicted", {}],
      ["human_change.resolved", {}],
    ];
    for (const [type, extra] of cases) {
      invalidated = [];
      applyEvent(client, slug, ev(type, extra));
      expect(hit(keys.needsYou(slug)), type).toBe(true);
    }
    invalidated = [];
    applyEvent(client, slug, ev("checklist.item_done", { task: "T-3" }));
    expect(hit(keys.needsYou(slug))).toBe(false);
  });

  it("refreshes Needs you for every event that opens or ends an integration_blocked item", () => {
    const cases: [string, Record<string, unknown>][] = [
      ["checks.started", { proposal: "P-3", data: { run: "cr-9" } }],
      ["checks.finished", { proposal: "P-3", data: { run: "cr-9" } }],
      ["checks.dir_cleaned", {}],
      ["main.advanced", {}],
      ["proposal.integrated", { proposal: "P-3" }],
      ["proposal.version_added", { proposal: "P-3" }],
      ["message.sent", {}],
    ];
    for (const [type, extra] of cases) {
      invalidated = [];
      applyEvent(client, slug, ev(type, extra));
      expect(hit(keys.needsYou(slug)), type).toBe(true);
    }
  });

  it("refreshes every request, the request list and Needs you when a requester's worker or session ends, since who may decide a draft changes", () => {
    for (const type of ["worker.stopped", "worker.failed", "session.ended"]) {
      invalidated = [];
      applyEvent(client, slug, ev(type));
      expect(refreshes(keys.request(slug, "RQ-4")), type).toBe(true);
      expect(hit(keys.requests(slug)), type).toBe(true);
      expect(hit(keys.needsYou(slug)), type).toBe(true);
    }
    invalidated = [];
    applyEvent(client, slug, ev("worker.registered"));
    expect(refreshes(keys.request(slug, "RQ-4"))).toBe(false);
  });

  it("refreshes the request and Needs you for each event that ends a request_draft item or changes a draft", () => {
    for (const type of [
      "request.approved",
      "request.closed",
      "request.changes_requested",
      "request.draft_submitted",
    ]) {
      invalidated = [];
      applyEvent(
        client,
        slug,
        ev(type, { data: { request: "RQ-4", tasks: [] } }),
      );
      expect(hit(keys.request(slug, "RQ-4")), type).toBe(true);
      expect(hit(keys.needsYou(slug)), type).toBe(true);
    }
  });

  it("refreshes the proposals that wait for the human when the human review mark or a review changes", () => {
    for (const [type, extra] of [
      ["task.human_review_set", { task: "T-3" }],
      ["task.human_review_cleared", { task: "T-3" }],
      ["review.submitted", { proposal: "P-3" }],
      ["proposal.version_added", { proposal: "P-3" }],
    ] as const) {
      invalidated = [];
      applyEvent(client, slug, ev(type, extra));
      expect(hit(keys.proposals(slug)), type).toBe(true);
    }
    invalidated = [];
    applyEvent(client, slug, ev("task.updated", { task: "T-3" }));
    expect(hit(keys.proposals(slug))).toBe(false);
  });

  it("refreshes the batches for batch, proposal and review events", () => {
    applyEvent(client, slug, ev("review.batch_created", { proposal: "P-3" }));
    expect(hit(keys.reviewBatches(slug))).toBe(true);
    expect(hit(keys.workers(slug))).toBe(true);
    expect(hit(keys.proposal(slug, "P-3"))).toBe(true);
    for (const type of ["review.submitted", "proposal.version_added"]) {
      invalidated = [];
      applyEvent(client, slug, ev(type));
      expect(hit(keys.reviewBatches(slug)), type).toBe(true);
    }
  });

  it("refreshes the board with the proposal pages for each event that moves the integration queue", () => {
    const events: [string, Parameters<typeof ev>[1]][] = [
      ["proposal.version_added", { proposal: "P-3" }],
      ["proposal.human_edited", { proposal: "P-3" }],
      ["proposal.review_again_requested", { proposal: "P-3" }],
      ["proposal.reviewer_fixed", { proposal: "P-3" }],
      ["proposal.closed", { proposal: "P-3" }],
      ["proposal.integrated", { proposal: "P-3" }],
      ["review.submitted", { proposal: "P-3" }],
      ["review.batch_created", { proposal: "P-3" }],
      ["review.batch_ready", {}],
      ["integration.queued", { proposal: "P-3" }],
      ["integration.queued", { data: { batch: "rb-3" } }],
    ];
    for (const [type, over] of events) {
      invalidated = [];
      applyEvent(client, slug, ev(type, over));
      expect(hit(keys.board(slug)), type).toBe(true);
      expect(hit(keys.proposalPages(slug)), type).toBe(true);
    }
  });

  it("refreshes every proposal page and the board for a review plan event", () => {
    invalidated = [];
    applyEvent(client, slug, ev("review.plan_wait_ended", {}));
    expect(hit(keys.proposalPages(slug))).toBe(true);
    expect(hit(keys.proposals(slug))).toBe(true);
    expect(hit(keys.board(slug))).toBe(true);
    expect(hit(keys.reviewBatches(slug))).toBe(false);
  });

  it("covers the remaining domains", () => {
    const cases: [string, readonly unknown[]][] = [
      ["agent.registered", keys.agents(slug)],
      ["worker.registered", keys.agents(slug)],
      ["session.ended", keys.agents(slug)],
      ["task.created", keys.board(slug)],
      ["label.created", keys.board(slug)],
      ["dependency.added", keys.board(slug)],
      ["checklist.item_done", keys.board(slug)],
      ["workspace.created", keys.workspaces(slug)],
      ["workspace.created", keys.board(slug)],
      ["workspace.abandoned", keys.board(slug)],
      ["checkpoint.recorded", keys.workspaces(slug)],
      ["changeset.recorded", keys.workspaces(slug)],
    ];
    for (const [type, key] of cases) {
      invalidated = [];
      applyEvent(client, slug, ev(type));
      expect(hit(key)).toBe(true);
      expect(hit(keys.activity(slug))).toBe(true);
    }
    invalidated = [];
    applyEvent(client, slug, ev("task.updated", { task: "T-3" }));
    expect(hit(keys.task(slug, "T-3"))).toBe(true);
    for (const type of ["task.hold_set", "task.hold_cleared"]) {
      invalidated = [];
      applyEvent(client, slug, ev(type, { task: "T-3" }));
      expect(hit(keys.task(slug, "T-3")), type).toBe(true);
      expect(hit(keys.board(slug)), type).toBe(true);
    }
  });

  it("refreshes every task read and the board when a hold or a dependency changes, since dependents show held_by", () => {
    for (const type of [
      "task.hold_set",
      "task.hold_cleared",
      "dependency.added",
      "dependency.removed",
    ]) {
      invalidated = [];
      applyEvent(client, slug, ev(type, { task: "T-3" }));
      expect(hit(keys.board(slug)), type).toBe(true);
      expect(refreshes(keys.task(slug, "T-9")), type).toBe(true);
    }
    invalidated = [];
    applyEvent(client, slug, ev("checklist.item_done", { task: "T-3" }));
    expect(refreshes(keys.task(slug, "T-9"))).toBe(false);
  });

  it.each([
    "worker.start_queued",
    "worker.queued_start_dropped",
    "worker.started",
    "worker.resumed",
    "worker.parked",
    "worker.permission_asked",
    "worker.permission_answered",
    "workers.limits_changed",
    "claim.acquired",
    "proposal.integrated",
    "review.submitted",
    "review.batch_ready",
    "integration.queued",
    "integration.unqueued",
    "message.sent",
    "message.ask_closed",
    "message.ask_reopened",
    "task.human_review_set",
    "task.completed",
  ])(
    "refreshes every task read for %s, which can change what a task waits for",
    (type) => {
      applyEvent(client, slug, ev(type));
      expect(refreshes(keys.task(slug, "T-9"))).toBe(true);
    },
  );

  it("refreshes only the activity list for an event of an unknown type", () => {
    applyEvent(
      client,
      slug,
      ev("future.thing", { task: "T-1", proposal: "P-2" }),
    );
    expect(invalidated).toEqual(onlyActivity);
    invalidated = [];
    applyEvent(client, slug, ev("nodot"));
    expect(invalidated).toEqual(onlyActivity);
  });

  it("invalidates the domain of an unknown type in a known domain", () => {
    applyEvent(client, slug, ev("task.renamed", { task: "T-3" }));
    expect(hit(keys.board(slug))).toBe(true);
    expect(hit(keys.task(slug, "T-3"))).toBe(true);
  });

  it("drops the live state of an abandoned or archived workspace", () => {
    for (const type of ["workspace.abandoned", "workspace.archived"]) {
      client.setQueryData(keys.workspaceLive(slug, "ws-4"), live("ws-4", "x"));
      client.setQueryData(keys.workspaceLive(slug, "ws-5"), live("ws-5", "x"));
      applyEvent(client, slug, ev(type, { workspace: "ws-4" }));
      expect(
        client.getQueryData(keys.workspaceLive(slug, "ws-4")),
      ).toBeUndefined();
      expect(client.getQueryData(keys.workspaceLive(slug, "ws-5"))).toEqual(
        live("ws-5", "x"),
      );
      expect(hit(keys.workspace(slug, "ws-4"))).toBe(true);
    }
    applyEvent(client, slug, ev("workspace.archived"));
    expect(client.getQueryData(keys.workspaceLive(slug, "ws-5"))).toEqual(
      live("ws-5", "x"),
    );
  });

  it("refreshes only the current version for a proposal event, and an earlier version only for an event that names it", () => {
    const v3 = keys.proposalVersion(slug, "P-4", 3);
    for (const type of [
      "proposal.opened",
      "proposal.updated",
      "review.submitted",
      "checks.started",
    ]) {
      invalidated = [];
      applyEvent(client, slug, ev(type, { proposal: "P-4" }));
      expect(refreshes(keys.proposal(slug, "P-4")), type).toBe(true);
      expect(refreshes(v3), type).toBe(false);
    }
    invalidated = [];
    applyEvent(
      client,
      slug,
      ev("checks.finished", {
        proposal: "P-4",
        data: { run: "cr-2", state: "failed", version: 3 },
      }),
    );
    expect(refreshes(v3)).toBe(true);
    expect(refreshes(keys.proposalVersion(slug, "P-4", 2))).toBe(false);
    expect(refreshes(keys.proposal(slug, "P-4"))).toBe(true);
    invalidated = [];
    applyEvent(
      client,
      slug,
      ev("review.submitted", { proposal: "P-4", data: { version: 3 } }),
    );
    expect(refreshes(v3)).toBe(true);
    for (const extra of [
      { data: { version: 3 } },
      { proposal: "P-4", data: { version: "3" } },
      { proposal: "P-4", data: { version: 0 } },
    ]) {
      invalidated = [];
      applyEvent(client, slug, ev("checks.finished", extra));
      expect(refreshes(v3), JSON.stringify(extra)).toBe(false);
    }
  });

  it("refreshes the conflict report when claims, versions, integrations, syncs or expected paths change", () => {
    for (const [type, extra] of [
      ["claim.acquired", { task: "T-2" }],
      ["proposal.version_added", { proposal: "P-3" }],
      ["integration.conflicted", { proposal: "P-3" }],
      ["workspace.synced", { workspace: "ws-6" }],
      ["task.updated", { task: "T-2", data: { fields: ["expected_paths"] } }],
    ] as const) {
      invalidated = [];
      applyEvent(client, slug, ev(type, extra));
      expect(hit(keys.conflicts(slug)), type).toBe(true);
    }
    invalidated = [];
    applyEvent(
      client,
      slug,
      ev("task.updated", { task: "T-2", data: { fields: ["title"] } }),
    );
    expect(hit(keys.conflicts(slug))).toBe(false);
  });
});

describe("ended workspaces", () => {
  it("drop a change frame that arrives after the stored event that ended the workspace, until the next snapshot", () => {
    applyEvent(
      client,
      slug,
      ev("workspace.abandoned", { workspace: "ws-4", task: "T-1" }),
    );
    applyEvent(client, slug, {
      kind: "workspace_changed",
      ...live("ws-4", "late"),
    });
    expect(
      client.getQueryData(keys.workspaceLive(slug, "ws-4")),
    ).toBeUndefined();
    applyEvent(client, slug, {
      kind: "workspace_changed",
      ...live("ws-5", "other"),
    });
    expect(client.getQueryData(keys.workspaceLive(slug, "ws-5"))).toEqual(
      live("ws-5", "other"),
    );
    applyEvent(
      client,
      slug,
      ev("workspace.archived", { workspace: "ws-4", task: "T-1" }),
    );
    expect(client.getQueryData(keys.endedWorkspaces(slug))).toEqual(["ws-4"]);
    applyEvent(client, slug, { kind: "snapshot", seq: 3, workspaces: [] });
    expect(client.getQueryData(keys.endedWorkspaces(slug))).toBeUndefined();
  });

  it("read every live workspace's diffs again on a snapshot", () => {
    client.setQueryData(keys.comparison(slug, "r1", "ws-5"), { files: [] });
    client.setQueryData(keys.comparison(slug, "ws-5", "r1"), { files: [] });
    client.setQueryData(keys.comparison(slug, "r1", "r2"), { files: [] });
    client.setQueryData(keys.comparison("other", "r1", "ws-5"), {
      files: [],
    });
    applyEvent(client, slug, {
      kind: "snapshot",
      seq: 3,
      workspaces: [live("ws-5", "x")],
    });
    const invalid = (key: readonly unknown[]) =>
      client.getQueryState(key)?.isInvalidated;
    expect(invalid(keys.comparison(slug, "r1", "ws-5"))).toBe(true);
    expect(invalid(keys.comparison(slug, "ws-5", "r1"))).toBe(true);
    expect(invalid(keys.comparison(slug, "r1", "r2"))).toBe(false);
    expect(invalid(keys.comparison("other", "r1", "ws-5"))).toBe(false);
  });
});

describe("invalidateProject", () => {
  it("refetches every observed query of the project except the live workspace state", async () => {
    const fetched: string[] = [];
    const observe = (key: readonly unknown[]) => {
      const observer = new QueryObserver(client, {
        queryKey: key,
        queryFn: () => {
          fetched.push(JSON.stringify(key));
          return Promise.resolve(fetched.length);
        },
        staleTime: Infinity,
      });
      return observer.subscribe(() => undefined);
    };
    const offs = [
      observe(keys.board(slug)),
      observe(keys.task(slug, "T-1")),
      observe(keys.goals(slug)),
      observe(keys.goal(slug, "G-2")),
      observe(keys.goalVersion(slug, "G-2", 1)),
      observe(keys.planCandidates(slug)),
      observe(keys.milestone(slug, "MS-1")),
      observe(keys.workspaceLive(slug, "ws-1")),
      observe(keys.workerSteps(slug)),
      observe(keys.board("other")),
      observe(keys.projects()),
    ];
    await vi.waitFor(() => {
      expect(client.isFetching()).toBe(0);
    });
    expect(fetched).toHaveLength(offs.length);
    fetched.length = 0;
    invalidateProject(client, slug);
    await vi.waitFor(() => {
      expect(fetched.sort()).toEqual(
        [
          keys.board(slug),
          keys.task(slug, "T-1"),
          keys.goals(slug),
          keys.goal(slug, "G-2"),
          keys.goalVersion(slug, "G-2", 1),
          keys.planCandidates(slug),
          keys.milestone(slug, "MS-1"),
        ]
          .map((k) => JSON.stringify(k))
          .sort(),
      );
    });
    for (const off of offs) {
      off();
    }
  });
});

describe("patchBoard", () => {
  it("returns null for a value that is not a board", () => {
    expect(patchBoard(undefined, "T-1", { status: "done" })).toBeNull();
    expect(
      patchBoard({ columns: [{ status: "x", cards: [1] }] }, "T-1", {}),
    ).toBeNull();
  });

  it("patches in place when the status is unchanged", () => {
    const next = patchBoard(board(), "T-1", { blocked: true });
    expect(next?.columns[0]?.cards[0]).toEqual({
      task: "T-1",
      kind: "proposal",
      status: "ready",
      blocked: true,
    });
  });
});

describe("patchNamedStatus", () => {
  it("leaves a value that names no task as it was", () => {
    const read = { dependencies: [{ task: "T-1" }], checklists: [null] };
    expect(patchNamedStatus(read, "T-9", "done")).toBe(read);
    expect(patchNamedStatus(null, "T-9", "done")).toBeNull();
    expect(patchNamedStatus({ dependencies: "x" }, "T-9", "done")).toEqual({
      dependencies: "x",
    });
  });
});

describe("event list", () => {
  it("adds a stored event to a loaded list in the shape the list read returns", () => {
    const client = new QueryClient();
    client.setQueryData(keys.events(slug), []);
    applyEvent(client, slug, ev("task.created", { seq: 4, task: "T-4" }));
    expect(client.getQueryData(keys.events(slug))).toEqual([
      {
        seq: 4,
        type: "task.created",
        actor: "frontend/ui",
        task: "T-4",
        proposal: null,
        workspace: null,
        revision: null,
        data: {},
        created_at: 1_760_000_000_000,
      },
    ]);
  });

  it("starts no list before the list read has loaded", () => {
    const client = new QueryClient();
    applyEvent(client, slug, ev("task.created"));
    expect(client.getQueryData(keys.events(slug))).toBeUndefined();
  });
});
