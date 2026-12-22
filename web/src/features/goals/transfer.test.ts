import { describe, expect, it } from "vitest";
import { ApiError } from "@/api/errors";
import type { TaskOwnership } from "@/api/goals";
import {
  MAX_TRANSFER_REASON,
  movable,
  ownerText,
  readyToTransfer,
  taskId,
  transferBody,
  transferFailure,
  transferReasonProblem,
} from "./transfer";

function owned(milestone: string | null, goal: string | null = "G-1") {
  return {
    task: "T-4",
    milestone,
    goal: milestone === null ? null : goal,
    records: [],
  } satisfies TaskOwnership;
}

describe("taskId", () => {
  it("reads a task id in the forms a person writes it", () => {
    expect(taskId("T-4")).toBe("T-4");
    expect(taskId(" t-12 ")).toBe("T-12");
    expect(taskId("#T-7")).toBe("T-7");
  });

  it("names no task for other text", () => {
    for (const text of ["", "4", "T-0", "T-", "P-4", "T-4x", "MS-2"])
      expect(taskId(text)).toBeNull();
  });
});

describe("movable", () => {
  it("moves only a task that another milestone owns", () => {
    expect(movable(owned("MS-1"), "MS-3")).toEqual({
      kind: "movable",
      from: "MS-1",
      goal: "G-1",
    });
    expect(movable(owned(null), "MS-3")).toEqual({ kind: "unowned" });
    expect(movable(owned("MS-3"), "MS-3")).toEqual({ kind: "here" });
  });

  it("says where the task is and where it goes", () => {
    expect(ownerText("T-4", movable(owned("MS-1"), "MS-3"), "MS-3")).toBe(
      "T-4 belongs to MS-1 of G-1 now. It moves to MS-3.",
    );
    expect(
      ownerText("T-4", { kind: "movable", from: "MS-1", goal: null }, "MS-3"),
    ).toBe("T-4 belongs to MS-1 now. It moves to MS-3.");
    expect(ownerText("T-4", { kind: "unowned" }, "MS-3")).toBe(
      "No milestone owns T-4. Adopt it into MS-3 instead.",
    );
    expect(ownerText("T-4", { kind: "here" }, "MS-3")).toBe(
      "T-4 belongs to MS-3 already.",
    );
  });
});

describe("transferReasonProblem", () => {
  it("asks for a reason of 1 to 1000 characters", () => {
    expect(transferReasonProblem("  ")).toBe(
      "Say why the task belongs to this milestone.",
    );
    expect(transferReasonProblem("x".repeat(MAX_TRANSFER_REASON))).toBeNull();
    expect(transferReasonProblem("x".repeat(MAX_TRANSFER_REASON + 1))).toBe(
      "Use at most 1,000 characters.",
    );
  });
});

describe("readyToTransfer", () => {
  it("waits for the owner of the typed task, another milestone and a reason", () => {
    expect(readyToTransfer("T-4", owned("MS-1"), "MS-3", "Fits MS-3")).toBe(
      true,
    );
    expect(readyToTransfer(null, owned("MS-1"), "MS-3", "Fits")).toBe(false);
    expect(readyToTransfer("T-4", undefined, "MS-3", "Fits")).toBe(false);
    expect(readyToTransfer("T-5", owned("MS-1"), "MS-3", "Fits")).toBe(false);
    expect(readyToTransfer("T-4", owned(null), "MS-3", "Fits")).toBe(false);
    expect(readyToTransfer("T-4", owned("MS-3"), "MS-3", "Fits")).toBe(false);
    expect(readyToTransfer("T-4", owned("MS-1"), "MS-3", " ")).toBe(false);
  });
});

describe("transferBody", () => {
  it("sends the task, the trimmed reason, the key and the session's person", () => {
    expect(transferBody("T-4", "  Fits MS-3 ", "ana", "k-1")).toEqual({
      task: "T-4",
      reason: "Fits MS-3",
      request_key: "k-1",
      expected_human: "ana",
    });
  });
});

describe("transferFailure", () => {
  it("offers the same request again when no answer confirmed the move", () => {
    expect(transferFailure(new Error("offline"))).toMatch(
      /Retry the identical request/,
    );
    expect(transferFailure(new ApiError("internal_error", "x"))).toMatch(
      /Retry the identical request/,
    );
  });

  it("chooses the text by code and reason, never by message", () => {
    const text = (code: string, reason?: string) =>
      transferFailure(
        new ApiError(code, "daemon text", reason ? { reason } : {}),
      );
    expect(text("task_closed")).toMatch(/done or archived/);
    expect(text("task_closed")).toMatch(/Reopen a done task first/);
    expect(text("task_closed")).toMatch(/create a new task/);
    expect(text("task_closed")).not.toMatch(/restore/);
    expect(text("task_not_found")).toMatch(/No task has this id/);
    expect(text("invalid_request", "not_owned")).toMatch(/Adopt it/);
    expect(text("invalid_request", "same_milestone")).toMatch(
      /belongs to this milestone already/,
    );
    expect(text("invalid_request")).toBe("daemon text");
    expect(text("goal_cancelled")).toMatch(/cancelled/);
    expect(text("goal_not_approved")).toMatch(/no approved version/);
    expect(text("milestone_blocked", "goal_achieved")).toMatch(/achieved/);
    expect(text("milestone_blocked", "outside_version")).toMatch(
      /outside its goal's active version/,
    );
    expect(text("dependency_cycle")).toMatch(/milestone order/);
    expect(text("goal_request_conflict")).toMatch(/already used/);
    expect(text("auth_required")).toMatch(/Sign in again/);
    expect(text("human_required")).toMatch(/signed-in person/);
    expect(text("project_unavailable")).toBe("daemon text");
  });
});
