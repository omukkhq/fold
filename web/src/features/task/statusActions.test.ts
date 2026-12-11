import { describe, expect, it } from "vitest";
import { ApiError } from "@/api/errors";
import { BACK_TO_TODO, canReopen, canSendBack, REOPEN } from "./statusActions";

const refusal = (code: string, details: Record<string, unknown> = {}) =>
  new ApiError(code, "the message must not matter", details);

describe("canSendBack and canReopen", () => {
  it("say what the task view says", () => {
    expect(canSendBack({ can_send_back: true })).toBe(true);
    expect(canSendBack({ can_send_back: false })).toBe(false);
    expect(canReopen({ can_reopen: true })).toBe(true);
    expect(canReopen({ can_reopen: false })).toBe(false);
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

  it("words the reasons of a closed task that a reopen meets", () => {
    expect(
      text(refusal("task_closed", { reason: "completed_by_children" })),
    ).toBe(
      "Every task linked to this task is Done, so fold keeps it Done. It cannot be reopened.",
    );
  });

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
