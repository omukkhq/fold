import { describe, expect, it } from "vitest";
import type { GoalImpact, GoalLifecycle, GoalProgress } from "@/api/goals";
import {
  CONTROL_STALE_CODES,
  MAX_CONTROL_REASON,
  cancelBody,
  controlActions,
  controlBody,
  controlDone,
  impactLines,
  lifecycleLine,
  reasonProblem,
} from "./goalControl";

function lifecycle(fields: Partial<GoalLifecycle> = {}): GoalLifecycle {
  return {
    state: "active",
    since: 1_000,
    next_actor: "workers",
    control: {
      goal: "G-3",
      control: "runs",
      action: null,
      by: null,
      reason: null,
      at: null,
      version: null,
    },
    ...fields,
  };
}

function progress(
  life: GoalLifecycle = lifecycle(),
  active = true,
): GoalProgress {
  return {
    goal: "G-3",
    version: 2,
    active,
    head: "r9",
    achieved_revision: null,
    achieved_at: null,
    health: "in_progress",
    required: 1,
    verified: 0,
    criteria: [],
    milestones: [],
    next: "Finish the outstanding milestone work.",
    delegation: null,
    obligations: [],
    lifecycle: life,
  };
}

function controlled(
  control: "runs" | "paused" | "cancelled",
  action: string | null,
): GoalLifecycle {
  return lifecycle({
    control: {
      goal: "G-3",
      control,
      action,
      by: action ? "human:ana" : null,
      reason: action ? "Wait for the review." : null,
      at: action ? 2_000 : null,
      version: action ? 2 : null,
    },
  });
}

describe("controlActions", () => {
  it("offers a pause and a cancellation to a running goal", () => {
    expect(controlActions(progress())).toEqual(["pause", "cancel"]);
    expect(controlActions(progress(controlled("runs", "resume")))).toEqual([
      "pause",
      "cancel",
    ]);
  });

  it("offers a resume and a cancellation to a paused goal", () => {
    expect(controlActions(progress(controlled("paused", "pause")))).toEqual([
      "resume",
      "cancel",
    ]);
  });

  it("offers nothing for a cancelled, achieved or inactive version", () => {
    expect(controlActions(progress(controlled("cancelled", "cancel")))).toEqual(
      [],
    );
    expect(controlActions(progress(lifecycle({ state: "achieved" })))).toEqual(
      [],
    );
    expect(controlActions(progress(lifecycle({ state: "follow_up" })))).toEqual(
      [],
    );
    expect(controlActions(progress(lifecycle(), false))).toEqual([]);
  });
});

describe("lifecycleLine", () => {
  it("names the state and the next actor", () => {
    expect(lifecycleLine(lifecycle())).toEqual({
      state: "Active",
      next: "Next: the workers",
      attention: false,
    });
  });

  it("marks what waits for a person", () => {
    expect(
      lifecycleLine(lifecycle({ state: "paused", next_actor: "person" })),
    ).toEqual({ state: "Paused", next: "Next: a person", attention: true });
    expect(
      lifecycleLine(lifecycle({ state: "waiting", next_actor: "person" }))
        .state,
    ).toBe("Waiting for a plan decision");
    expect(
      lifecycleLine(lifecycle({ state: "verifying", next_actor: "person" }))
        .attention,
    ).toBe(true);
    expect(
      lifecycleLine(lifecycle({ state: "cancelled", next_actor: "nobody" })),
    ).toEqual({ state: "Cancelled", next: "Next: nobody", attention: false });
    expect(
      lifecycleLine(lifecycle({ state: "follow_up", next_actor: "main" })),
    ).toEqual({ state: "Follow-up", next: "Next: main", attention: false });
  });
});

describe("controlDone", () => {
  it("words the person's latest control", () => {
    expect(controlDone(lifecycle())).toBeNull();
    expect(controlDone(controlled("paused", "pause"))).toBe("Paused");
    expect(controlDone(controlled("runs", "resume"))).toBe("Resumed");
    expect(controlDone(controlled("cancelled", "cancel"))).toBe("Cancelled");
  });
});

describe("reasons and bodies", () => {
  it("needs a reason of at most 1000 characters", () => {
    expect(reasonProblem("  ")).toBe("Say why.");
    expect(reasonProblem("x".repeat(MAX_CONTROL_REASON))).toBeNull();
    expect(reasonProblem("x".repeat(MAX_CONTROL_REASON + 1))).toContain("1000");
  });

  it("sends the trimmed reason with the request and the preview digest", () => {
    const request = { request_key: "k-1", expected_human: "ana" };
    expect(controlBody("  Wait.  ", request)).toEqual({
      request_key: "k-1",
      expected_human: "ana",
      reason: "Wait.",
    });
    expect(cancelBody("Dropped.", request, "d".repeat(64))).toEqual({
      request_key: "k-1",
      expected_human: "ana",
      reason: "Dropped.",
      preview_digest: "d".repeat(64),
    });
  });

  it("reads a stale goal again instead of retrying", () => {
    expect(CONTROL_STALE_CODES.has("goal_version_stale")).toBe(true);
    expect(CONTROL_STALE_CODES.has("goal_cancelled")).toBe(true);
    expect(CONTROL_STALE_CODES.has("auth_required")).toBe(false);
  });
});

describe("impactLines", () => {
  it("lists each part of the impact and says None for an empty one", () => {
    const impact: GoalImpact = {
      goal: "G-3",
      version: 2,
      control: controlled("paused", "pause").control,
      tasks: ["T-1", "T-2"],
      proposals: ["P-4"],
      claims: [{ task: "T-1", holder: "web-worker" }],
      queued_starts: [
        {
          role: "task_worker",
          area: "web",
          tasks: ["T-2"],
          queued_by: "web-lead",
        },
      ],
      workspaces: [{ workspace: "ws-3", task: "T-1" }],
      workers: [],
      needed_by: ["T-9"],
      digest: "a".repeat(64),
    };
    expect(impactLines(impact)).toEqual([
      { name: "Tasks", value: "T-1, T-2" },
      { name: "Open proposals", value: "P-4" },
      { name: "Claims", value: "T-1 by web-worker" },
      { name: "Queued starts", value: "T-2" },
      { name: "Workspaces", value: "ws-3 of T-1" },
      { name: "Task workers", value: "None" },
      { name: "Needed by other work", value: "T-9" },
    ]);
  });
});
