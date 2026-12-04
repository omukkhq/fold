import { describe, expect, it } from "vitest";
import { ApiError } from "@/api/errors";
import type { TaskClaim, TaskEdge, TaskReport } from "@/api/tasks";
import { taskView } from "@/test/payloads";
import { BACK_TO_TODO, canReopen, canSendBack, REOPEN } from "./statusActions";

const claim: TaskClaim = {
  kind: "implementation",
  holder: "web-worker",
  claimed_at: 1_000,
  renewed_at: 2_000,
  stale: false,
};

const report: TaskReport = {
  by: "design-worker",
  note: "Drew the screens.",
  at: 2_000,
  resolution: null,
  resolved_by: null,
  resolved_at: null,
  send_back_note: null,
};

const edge = (over: Partial<TaskEdge>): TaskEdge => ({
  task: "T-9",
  title: "Parent",
  status: "done",
  direction: "needed_by",
  origin: "checklist",
  ...over,
});

const refusal = (code: string, details: Record<string, unknown> = {}) =>
  new ApiError(code, "the message must not matter", details);

describe("canSendBack", () => {
  const claimed = taskView("T-2", {
    status: "in_progress",
    claims: [claim],
  });

  it("is true for claimed work, in review and with a stale lease too", () => {
    expect(canSendBack(claimed)).toBe(true);
    expect(canSendBack({ ...claimed, status: "review" })).toBe(true);
    expect(
      canSendBack({ ...claimed, claims: [{ ...claim, stale: true }] }),
    ).toBe(true);
  });

  it("is false without a claim, for a Done and for an archived task", () => {
    expect(canSendBack({ ...claimed, claims: [] })).toBe(false);
    expect(canSendBack({ ...claimed, status: "done" })).toBe(false);
    expect(canSendBack({ ...claimed, archived_at: 3_000 })).toBe(false);
  });

  it("is false while a report waits for a lead check, and true once it was sent back", () => {
    const reported = {
      ...claimed,
      kind: "no_proposal" as const,
      reports: [report],
    };
    expect(canSendBack(reported)).toBe(false);
    expect(
      canSendBack({
        ...reported,
        reports: [{ ...report, resolution: "sent_back" }],
      }),
    ).toBe(true);
  });
});

describe("canReopen", () => {
  const done = taskView("T-3", { kind: "human", status: "done" });

  it("is true for a Done human task", () => {
    expect(canReopen(done)).toBe(true);
  });

  it("is false for an open, an archived and an agent's task", () => {
    expect(canReopen({ ...done, status: "todo" })).toBe(false);
    expect(canReopen({ ...done, archived_at: 3_000 })).toBe(false);
    expect(canReopen({ ...done, kind: "proposal" })).toBe(false);
    expect(canReopen({ ...done, kind: "no_proposal" })).toBe(false);
  });

  it("is false only for a linked checklist item of a Done task", () => {
    expect(canReopen({ ...done, dependencies: [edge({})] })).toBe(false);
    expect(
      canReopen({
        ...done,
        dependencies: [
          edge({ status: "in_progress" }),
          edge({ origin: "direct" }),
          edge({ direction: "needs" }),
        ],
      }),
    ).toBe(true);
  });
});

describe("the refusals of Back to To-do", () => {
  const text = (error: unknown) => BACK_TO_TODO.refusal(error);

  it("words each code of the route", () => {
    expect(text(refusal("not_claimed"))).toBe(
      "Nobody holds the task now, so there is no work to send back.",
    );
    expect(text(refusal("invalid_request", { reason: "reported" }))).toBe(
      "A report waits for a lead check. Complete the task or send the report back first.",
    );
    expect(text(refusal("task_closed", { reason: "done" }))).toBe(
      "The task is Done and takes no more changes.",
    );
    expect(text(refusal("human_name_required"))).toBe(
      "Tell fold your name first, then try once more.",
    );
  });

  it("falls back for another reason, another code and no answer", () => {
    expect(text(refusal("invalid_request"))).toBe(
      "The daemon refused the request as written.",
    );
    expect(text(refusal("worker_peer_refused"))).toBe(
      "The daemon refused the request.",
    );
    expect(text(new TypeError("offline"))).toBe(
      "The request did not reach the daemon. Try again.",
    );
  });
});

describe("the refusals of Reopen", () => {
  const text = (error: unknown) => REOPEN.refusal(error);

  it("words each code of the route", () => {
    expect(text(refusal("task_kind_mismatch"))).toBe(
      "Only a task that a person does can be reopened.",
    );
    expect(text(refusal("task_not_done"))).toBe(
      "The task is not Done, so there is nothing to reopen.",
    );
    expect(text(refusal("task_closed", { reason: "archived" }))).toBe(
      "The task is archived and takes no more changes.",
    );
    expect(text(refusal("auth_required"))).toBe(
      "Sign in again, then try once more.",
    );
  });

  it("names the Done parent of a linked item, when the daemon gives it", () => {
    expect(
      text(refusal("task_closed", { reason: "done_parent", parent: "T-9" })),
    ).toBe(
      "This task is a checklist item of T-9, which is Done, so it cannot be reopened.",
    );
    expect(text(refusal("task_closed", { reason: "done_parent" }))).toBe(
      "This task is a checklist item of a task, which is Done, so it cannot be reopened.",
    );
  });
});
