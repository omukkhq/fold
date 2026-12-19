import { describe, expect, it } from "vitest";
import { ApiError } from "@/api/errors";
import type { AdoptionGroup, AdoptionPreview, AdoptionTask } from "@/api/goals";
import {
  adoptable,
  adoptionBody,
  adoptionFailure,
  groupState,
  needsNewPreview,
  offered,
  ordered,
  readyToAdopt,
  reasonProblem,
  taskNotes,
  toggled,
  toggledGroup,
} from "./adoption";

function task(id: string, change: Partial<AdoptionTask> = {}): AdoptionTask {
  return {
    id,
    title: `Build ${id}`,
    status: "todo",
    area: "web",
    parent: null,
    feature: false,
    archived: false,
    owned: false,
    milestone: null,
    open_proposal: false,
    live_claim: false,
    unowned_cost_micro_usd: 0,
    ...change,
  };
}

const group: AdoptionGroup = {
  anchor: "T-2",
  tasks: ["T-2", "T-3"],
  mixed_areas: false,
  open_proposals: [],
};

function preview(tasks: AdoptionTask[]): AdoptionPreview {
  return {
    goal: "G-1",
    goal_version: 1,
    milestone: "MS-2",
    revision: 3,
    groups: [group],
    tasks,
    digest: "d".repeat(64),
  };
}

describe("choosing tasks", () => {
  it("orders the selection by task number, once each", () => {
    expect(ordered(["T-10", "T-9", "T-10", "T-2"])).toEqual([
      "T-2",
      "T-9",
      "T-10",
    ]);
    expect(toggled(["T-9"], "T-4")).toEqual(["T-4", "T-9"]);
    expect(toggled(["T-4", "T-9"], "T-4")).toEqual(["T-9"]);
  });

  it("selects a whole group, or takes it out when each task is selected", () => {
    expect(groupState(group, [])).toBe("none");
    expect(groupState(group, ["T-3"])).toBe("some");
    expect(groupState(group, ["T-3", "T-2", "T-7"])).toBe("all");
    expect(toggledGroup(["T-7", "T-3"], group)).toEqual(["T-2", "T-3", "T-7"]);
    expect(toggledGroup(["T-2", "T-3", "T-7"], group)).toEqual(["T-7"]);
  });

  it("keeps only the selected tasks that the current preview still offers", () => {
    const all = preview([task("T-2"), task("T-3")]);
    expect(offered(["T-2", "T-9"], undefined)).toEqual(["T-2", "T-9"]);
    expect(offered(["T-2", "T-9"], all)).toEqual(["T-2"]);
    expect(offered([], all)).toEqual([]);
  });

  it("lets any status join, but no owned or archived task", () => {
    expect(adoptable(task("T-1", { status: "done", live_claim: true }))).toBe(
      true,
    );
    expect(adoptable(task("T-1", { owned: true, milestone: "MS-1" }))).toBe(
      false,
    );
    expect(adoptable(task("T-1", { archived: true }))).toBe(false);
  });
});

describe("what a person sees of a task", () => {
  it("names ownership, archive, claim, proposal, parent and the earlier cost the goal counts as unattributed", () => {
    expect(taskNotes(task("T-1"))).toEqual([]);
    expect(
      taskNotes(
        task("T-3", {
          owned: true,
          milestone: "MS-1",
          archived: true,
          live_claim: true,
          open_proposal: true,
          parent: "T-2",
          unowned_cost_micro_usd: 250_000,
        }),
      ),
    ).toEqual([
      "Belongs to MS-1",
      "Archived",
      "Claimed; the claim stays",
      "Open proposal",
      "Under T-2",
      "$0.25 so far keeps no owner; the goal counts it as unattributed",
    ]);
    expect(taskNotes(task("T-5"))).toEqual([]);
  });
});

describe("the reason", () => {
  it("needs 1 to 2000 characters after trimming", () => {
    expect(reasonProblem("  ")).toBe(
      "Say why these tasks serve the milestone.",
    );
    expect(reasonProblem(" It serves the export. ")).toBeNull();
    expect(reasonProblem("é".repeat(2000))).toBeNull();
    expect(reasonProblem("x".repeat(2001))).toBe(
      "Use at most 2,000 characters.",
    );
  });
});

describe("adopting what the preview shows", () => {
  it("is ready only while the preview lists exactly the selection and each task can join", () => {
    const seen = preview([task("T-2"), task("T-3", { live_claim: true })]);
    expect(readyToAdopt(undefined, ["T-2"])).toBe(false);
    expect(readyToAdopt(seen, [])).toBe(false);
    expect(readyToAdopt(seen, ["T-2"])).toBe(false);
    expect(readyToAdopt(seen, ["T-3", "T-2"])).toBe(false);
    expect(readyToAdopt(seen, ["T-2", "T-3"])).toBe(true);
    const owned = preview([task("T-2"), task("T-3", { owned: true })]);
    expect(readyToAdopt(owned, ["T-2", "T-3"])).toBe(false);
  });

  it("sends the previewed tasks with the revision and digest that name them", () => {
    const seen = preview([task("T-2"), task("T-3")]);
    expect(adoptionBody(seen, "  It serves sync. ", "ana", "k-1")).toEqual({
      tasks: ["T-2", "T-3"],
      expected_plan_revision: 3,
      preview_digest: "d".repeat(64),
      reason: "It serves sync.",
      request_key: "k-1",
      expected_human: "ana",
    });
  });
});

describe("a failed adoption", () => {
  it("reads a new preview after a conflict or a new revision, and only then", () => {
    expect(needsNewPreview(new ApiError("adoption_conflict", "changed"))).toBe(
      true,
    );
    expect(needsNewPreview(new ApiError("plan_version_stale", "moved"))).toBe(
      true,
    );
    expect(needsNewPreview(new ApiError("milestone_blocked", "no"))).toBe(
      false,
    );
    expect(needsNewPreview(new Error("offline"))).toBe(false);
  });

  it("branches on the code, never the message", () => {
    expect(adoptionFailure(new Error("offline"))).toMatch(
      /^No confirmation arrived/,
    );
    expect(adoptionFailure(new ApiError("daemon_unavailable", "down"))).toMatch(
      /^No confirmation arrived/,
    );
    expect(adoptionFailure(new ApiError("adoption_conflict", "x"))).toBe(
      "A task belongs to a milestone or changed after the preview. Review the new preview and choose again.",
    );
    expect(adoptionFailure(new ApiError("plan_version_stale", "x"))).toBe(
      "The milestone's plan changed. Review the new preview and choose again.",
    );
    expect(adoptionFailure(new ApiError("dependency_cycle", "x"))).toMatch(
      /^A task needs work of a later milestone/,
    );
    expect(adoptionFailure(new ApiError("milestone_blocked", "x"))).toBe(
      "This milestone takes no more work: the goal has a newer version or is achieved. Open the goal again.",
    );
    expect(adoptionFailure(new ApiError("auth_required", "x"))).toBe(
      "Sign in again as the person who opened the preview, then try again.",
    );
    expect(adoptionFailure(new ApiError("plan_request_conflict", "x"))).toBe(
      "This request was already used for a different adoption. Close the dialog and start again.",
    );
    expect(
      adoptionFailure(new ApiError("task_closed", "the task is archived")),
    ).toBe("the task is archived");
    expect(adoptionFailure(new ApiError("task_closed", ""))).not.toBe("");
  });
});
