import { describe, expect, it } from "vitest";
import type { QueuedStartEntry } from "@/api/workers";
import { type QueueWaitReason, queueLines, queueReason } from "./waitingStarts";

function entry(fields: Partial<QueuedStartEntry> = {}): QueuedStartEntry {
  return {
    position: 1,
    role: "task_worker",
    tasks: ["T-12"],
    proposals: [],
    priority: false,
    queued_by: "web-lead",
    queued_at: 1_000,
    waiting_for: "next",
    ...fields,
  };
}

const REASONS: Record<QueueWaitReason, string> = {
  next: "Starts on the next pass",
  owed_resume: "Waits for a resume that fold owes a stopped worker",
  setup_of_main: "Waits for the setup of main",
  setup_of_main_failed: "The setup of main failed",
  role_limit: "Waits for a free place in the limit of task workers",
  area_limit: "Waits for a free place in the limit of its area",
  project_paused: "Waits because the agents are paused",
  goal_paused: "Waits until a person resumes the goal of its task",
  drops: "The next pass drops it",
  retry: "Tries again on a later pass",
};

describe("queueReason", () => {
  it.each(Object.entries(REASONS) as [QueueWaitReason, string][])(
    "words %s",
    (waiting_for, text) => {
      expect(queueReason(entry({ waiting_for })).text).toContain(text);
    },
  );

  it("names the stopped worker whose resume goes first", () => {
    expect(
      queueReason(
        entry({ waiting_for: "owed_resume", owed_agent: "reviewer-66" }),
      ).text,
    ).toBe("Waits for the resume of reviewer-66");
  });

  it("names the area whose limit is full", () => {
    expect(
      queueReason(entry({ waiting_for: "area_limit", area: "web" })).text,
    ).toBe("Waits for a free place in the limit of the area web");
  });

  it("gives both causes of a retry: a failed try and settings fold cannot read", () => {
    const { text } = queueReason(entry({ waiting_for: "retry" }));
    expect(text).toContain("its last try failed for a cause that passes");
    expect(text).toContain("fold cannot read the settings that decide it");
  });

  it("is gold only for what waits for a person: a failed setup or a paused goal", () => {
    const tones = (Object.keys(REASONS) as QueueWaitReason[]).filter(
      (waiting_for) => queueReason(entry({ waiting_for })).tone === "person",
    );
    expect(tones).toEqual(["setup_of_main_failed", "goal_paused"]);
  });
});

describe("queueLines", () => {
  it("is empty without a queue", () => {
    expect(queueLines(undefined)).toEqual([]);
    expect(queueLines(null)).toEqual([]);
    expect(queueLines([])).toEqual([]);
  });

  it("orders by position and titles each start by its role, name and work", () => {
    const lines = queueLines([
      entry({
        position: 2,
        role: "reviewer",
        name: "reviewer-66",
        tasks: [],
        proposals: ["P-3"],
        plan: "rp-2",
        priority: true,
      }),
      entry({ position: 1 }),
      entry({ position: 3, role: "area_lead", tasks: [] }),
    ]);
    expect(lines.map((line) => line.title)).toEqual([
      "Task worker for T-12",
      "Reviewer reviewer-66 for P-3, rp-2",
      "Area lead",
    ]);
    expect(lines.map((line) => line.priority)).toEqual([false, true, false]);
    expect(new Set(lines.map((line) => line.key)).size).toBe(3);
  });
});
