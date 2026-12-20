import { describe, expect, it } from "vitest";
import { ApiError } from "@/api/errors";
import { taskView } from "@/test/payloads";
import {
  EVIDENCE_MAX,
  canRecordFlowTest,
  checkEvidence,
  flowTestLabel,
  flowTestRefusal,
  flowTestRows,
  flowTestView,
  trimmedEvidence,
} from "./flowTest";

describe("flowTestLabel", () => {
  it("words each state, and gives gold to ready alone", () => {
    expect(flowTestLabel("ready", "in_progress")).toEqual({
      tone: "warn",
      text: "Ready to test",
    });
    expect(flowTestLabel("failed", "in_progress")).toEqual({
      tone: "bad",
      text: "Flow test failed",
    });
    expect(flowTestLabel("passed", "in_progress")).toEqual({
      tone: "ok",
      text: "Flow test passed",
    });
  });

  it("shows nothing for an absent state", () => {
    expect(flowTestLabel(undefined, "todo")).toBeNull();
  });

  it("shows no label and no gold for ready on a Done task, and keeps failed and passed", () => {
    expect(flowTestLabel("ready", "done")).toBeNull();
    expect(flowTestLabel("failed", "done")?.text).toBe("Flow test failed");
    expect(flowTestLabel("passed", "done")?.text).toBe("Flow test passed");
  });
});

describe("canRecordFlowTest", () => {
  const ready = taskView("T-1", { feature: true, flow_test_state: "ready" });

  it("requires a feature with completed child work and excludes archives", () => {
    expect(canRecordFlowTest(ready)).toBe(true);
    expect(canRecordFlowTest({ ...ready, archived_at: 5000 })).toBe(false);
    expect(canRecordFlowTest({ ...ready, feature: false })).toBe(false);
    expect(canRecordFlowTest(taskView("T-1", { feature: true }))).toBe(false);
  });
});

describe("checkEvidence", () => {
  it("is not valid while it is empty or blank, with no error text yet", () => {
    expect(checkEvidence("")).toEqual({ valid: false, count: 0, error: null });
    expect(checkEvidence("  \n ").valid).toBe(false);
  });

  it("counts characters after trim", () => {
    expect(checkEvidence("  ok  ")).toEqual({
      valid: true,
      count: 2,
      error: null,
    });
    expect(checkEvidence("ééé").count).toBe(3);
    expect(checkEvidence("😀😀").count).toBe(2);
  });

  it("takes 20000 characters and refuses 20001", () => {
    expect(checkEvidence("a".repeat(EVIDENCE_MAX)).valid).toBe(true);
    const over = checkEvidence(` ${"a".repeat(EVIDENCE_MAX + 1)} `);
    expect(over.valid).toBe(false);
    expect(over.error).toContain("20001");
  });

  it("sends the trimmed text", () => {
    expect(trimmedEvidence("  ran it \n")).toBe("ran it");
  });
});

describe("flowTestRows", () => {
  it("lists the tests in the daemon's order with who, when and evidence", () => {
    const rows = flowTestRows(
      [
        {
          current: true,
          revision: "r120",
          origin: "test-abc",
          result: "failed",
          evidence: "Step 3 broke",
          by: "human:tanim",
          at: 2000,
        },
        {
          result: "passed",
          evidence: "All steps",
          by: "main",
          at: 1000,
          current: false,
          revision: null,
          origin: null,
        },
      ],
      62_000,
    );
    expect(rows.map((r) => [r.label.text, r.by, r.since, r.evidence])).toEqual([
      ["Failed", "human:tanim", "1 min ago", "Step 3 broke"],
      ["Passed", "main", "1 min ago", "All steps"],
    ]);
    expect(rows[0]).toMatchObject({
      current: true,
      origin: "test-abc",
      revision: "r120",
    });
    expect(rows[1]).toMatchObject({ current: false, revision: null });
    expect(rows[0]?.label.tone).toBe("bad");
    expect(rows[1]?.label.tone).toBe("ok");
    expect(new Set(rows.map((r) => r.key)).size).toBe(2);
  });

  it("is empty without tests", () => {
    expect(flowTestRows(undefined, 0)).toEqual([]);
  });
});

describe("flowTestView", () => {
  it("is null for a task with no mark, state or test", () => {
    expect(flowTestView(taskView("T-1"), 0)).toBeNull();
  });

  it("shows a feature parent with its label and the form", () => {
    const view = flowTestView(
      taskView("T-1", {
        feature: true,
        status: "in_progress",
        flow_test_state: "ready",
      }),
      0,
    );
    expect(view?.label?.text).toBe("Ready to test");
    expect(view?.canRecord).toBe(true);
  });

  it("allows a retest on a Done parent with a current pass", () => {
    const view = flowTestView(
      taskView("T-1", {
        feature: true,
        status: "done",
        flow_test_state: "passed",
        flow_tests: [
          {
            result: "passed",
            evidence: "ok",
            by: "human:tanim",
            at: 1,
            current: true,
            revision: "r120",
            origin: "test-abc",
          },
        ],
      }),
      5,
    );
    expect(view?.label?.text).toBe("Flow test passed");
    expect(view?.canRecord).toBe(true);
    expect(view?.retest).toBe(true);
    expect(view?.rows).toHaveLength(1);
  });

  it("offers a retest without a warning badge on a Done parent without current proof", () => {
    expect(
      flowTestView(
        taskView("T-1", {
          feature: true,
          status: "done",
          flow_test_state: "ready",
        }),
        0,
      ),
    ).toMatchObject({ label: null, canRecord: true, retest: true });
  });
});

describe("flowTestRefusal", () => {
  const refused = (code: string, details: Record<string, unknown> = {}) =>
    flowTestRefusal(new ApiError(code, "the daemon's words", details));

  it("words each code from the contract", () => {
    expect(refused("task_not_feature_parent").text).toMatch(/not a feature/);
    expect(refused("feature_children_not_done").text).toMatch(/not Done/);
    expect(refused("task_closed", { reason: "archived" }).text).toMatch(
      /archived/,
    );
    expect(refused("task_closed").text).toMatch(/closed/);
    expect(refused("task_not_found").text).toBe("No task has this id.");
    expect(refused("human_name_required").text).toMatch(/your name/);
  });

  it("requires a new test for unusable origins, but lets the person correct a note or retry an uncertain write", () => {
    const invalid = refused("flow_origin_invalid");
    expect(invalid.retest).toBe(true);
    expect(invalid.text).toContain("person, project and task");
    expect(refused("flow_origin_conflict").retest).toBe(true);
    expect(refused("flow_origin_stale").retest).toBe(true);
    expect(refused("flow_origin_stale", { reason: "newer_test" }).text).toMatch(
      /newer test/,
    );
    expect(
      refused("flow_origin_stale", { reason: "children_changed" }).text,
    ).toMatch(/Child work changed/);
    expect(refused("feature_children_not_done").retest).toBe(true);
    expect(
      refused("invalid_request", { reason: "evidence_empty" }).retest,
    ).toBe(false);
    expect(flowTestRefusal(new Error("offline")).retest).toBe(false);
  });

  it("tells the two evidence refusals apart by reason", () => {
    expect(
      refused("invalid_request", { reason: "evidence_empty" }).text,
    ).toMatch(/cannot be empty/);
    expect(
      refused("invalid_request", {
        reason: "evidence_too_long",
        max_chars: 20000,
      }).text,
    ).toContain("20000");
    expect(
      refused("invalid_request", { reason: "evidence_too_long" }).text,
    ).toContain("20000");
  });

  it("falls back to the shared sentence for another reason and for an unknown code", () => {
    expect(refused("invalid_request", { reason: "other" }).text).toBe(
      "The daemon refused the request as written.",
    );
    expect(refused("invalid_request").text).toBe(
      "The daemon refused the request as written.",
    );
    expect(refused("something_new").text).toBe(
      "The daemon refused the request.",
    );
    expect(flowTestRefusal(new Error("offline")).text).toBe(
      "The request did not reach the daemon. Try again.",
    );
  });

  it("carries the daemon's hint and never the message", () => {
    expect(refused("task_closed", { hint: "Reopen the task." }).hint).toBe(
      "Reopen the task.",
    );
    expect(refused("task_closed").hint).toBeNull();
    expect(refused("task_closed", { hint: 3 }).hint).toBeNull();
    expect(flowTestRefusal(new Error("x")).hint).toBeNull();
    expect(refused("task_closed").text).not.toContain("the daemon's words");
  });
});
