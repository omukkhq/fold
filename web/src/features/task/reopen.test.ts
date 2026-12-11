import { describe, expect, it } from "vitest";
import { ApiError } from "@/api/errors";
import {
  asksReason,
  closedText,
  reopenBannerText,
  reopenEntries,
  reopenFieldError,
  reopenRefusal,
} from "./reopen";

const refusal = (code: string, details: Record<string, unknown> = {}) =>
  new ApiError(code, "the message must not matter", details);

describe("asksReason", () => {
  it("is true only for a reopenable task that an agent works on", () => {
    expect(asksReason({ can_reopen: true, kind: "proposal" })).toBe(true);
    expect(asksReason({ can_reopen: true, kind: "no_proposal" })).toBe(true);
    expect(asksReason({ can_reopen: true, kind: "human" })).toBe(false);
    expect(asksReason({ can_reopen: false, kind: "proposal" })).toBe(false);
  });
});

describe("closedText", () => {
  it("words each reason of task_closed", () => {
    expect(
      closedText(
        refusal("task_closed", { reason: "done_parent", parent: "T-9" }),
      ),
    ).toBe(
      "This task is a checklist item of T-9, which is Done, so it cannot be reopened.",
    );
    expect(closedText(refusal("task_closed", { reason: "done_parent" }))).toBe(
      "This task is a checklist item of a task, which is Done, so it cannot be reopened.",
    );
    expect(
      closedText(refusal("task_closed", { reason: "completed_by_children" })),
    ).toBe(
      "Every task linked to this task is Done, so fold keeps it Done. It cannot be reopened.",
    );
    expect(closedText(refusal("task_closed", { reason: "archived" }))).toBe(
      "The task is archived and takes no more changes.",
    );
  });

  it("gives null for another reason, no reason and another code", () => {
    expect(closedText(refusal("task_closed", { reason: "x" }))).toBeNull();
    expect(closedText(refusal("task_closed"))).toBeNull();
    expect(closedText(refusal("task_not_done"))).toBeNull();
    expect(closedText(new TypeError("offline"))).toBeNull();
  });
});

describe("reopenRefusal", () => {
  it("marks the field that details.part names", () => {
    expect(
      reopenRefusal(refusal("task_reopen_reason_missing", { part: "defect" })),
    ).toEqual({
      field: "defect",
      text: "Say what was wrong with the integrated work.",
    });
    expect(
      reopenRefusal(
        refusal("task_reopen_reason_missing", { part: "how_found" }),
      ).field,
    ).toBe("how_found");
    expect(
      reopenRefusal(refusal("task_reopen_reason_missing", { part: "evidence" }))
        .field,
    ).toBe("evidence");
  });

  it("shows a banner for a missing reason with no known part", () => {
    for (const details of [{}, { part: "other" }, { part: 3 }]) {
      expect(
        reopenRefusal(refusal("task_reopen_reason_missing", details)),
      ).toEqual({
        field: null,
        text: "Give the defect, how it was found and the evidence.",
      });
    }
  });

  it("marks the description for an unchanged description and a missing decision", () => {
    expect(reopenRefusal(refusal("task_reopen_description_unchanged"))).toEqual(
      {
        field: "description",
        text: "The description is the same outside its Decisions section. Correct the Scope or Acceptance text that the defect shows.",
      },
    );
    expect(reopenRefusal(refusal("task_reopen_decision_missing"))).toEqual({
      field: "description",
      text: "Add a new line under Decisions with its date, By and Source.",
    });
  });

  it("words the refusals of the task state as banners", () => {
    expect(reopenRefusal(refusal("task_not_done"))).toEqual({
      field: null,
      text: "The task is not Done, so there is nothing to reopen.",
    });
    expect(
      reopenRefusal(
        refusal("invalid_request", { reason: "fields_for_human_task" }),
      ).text,
    ).toBe("A task that a person does takes no reason. Reopen it without one.");
    expect(
      reopenRefusal(refusal("task_closed", { reason: "completed_by_children" }))
        .text,
    ).toBe(
      "Every task linked to this task is Done, so fold keeps it Done. It cannot be reopened.",
    );
  });

  it("falls back to the shared sentences", () => {
    expect(reopenRefusal(refusal("task_closed")).text).toBe(
      "The task is closed and takes no more changes.",
    );
    expect(reopenRefusal(refusal("human_name_required")).text).toBe(
      "Tell fold your name first, then try once more.",
    );
    expect(reopenRefusal(refusal("invalid_request")).text).toBe(
      "The daemon refused the request as written.",
    );
    expect(reopenRefusal(new TypeError("offline")).text).toBe(
      "The request did not reach the daemon. Try again.",
    );
  });
});

describe("reopenFieldError and reopenBannerText", () => {
  const part = refusal("task_reopen_reason_missing", { part: "evidence" });

  it("give the text to the field or to the banner, never to both", () => {
    expect(reopenFieldError(part, "evidence")).toBe(
      "Give the evidence, such as a failing test.",
    );
    expect(reopenFieldError(part, "defect")).toBeUndefined();
    expect(reopenBannerText(part)).toBeNull();
    expect(reopenBannerText(refusal("task_not_done"))).toBe(
      "The task is not Done, so there is nothing to reopen.",
    );
  });

  it("show nothing without an error", () => {
    expect(reopenFieldError(null, "defect")).toBeUndefined();
    expect(reopenBannerText(null)).toBeNull();
  });
});

describe("reopenEntries", () => {
  it("lists a code-task reopen with its reason and a human-task reopen with who and when", () => {
    const entries = reopenEntries(
      [
        {
          at: 9_000,
          by: "human:rafeed",
          defect: "Wrong sort",
          how_found: "In review",
          evidence: "test fails",
        },
        {
          at: 4_000,
          by: "main",
          defect: null,
          how_found: null,
          evidence: null,
        },
      ],
      69_000,
    );
    expect(entries).toEqual([
      {
        key: "9000-0",
        head: ["Reopened by ", { actor: "human:rafeed" }, " · 1 min ago"],
        reasons: [
          { label: "Defect", text: "Wrong sort" },
          { label: "How it was found", text: "In review" },
          { label: "Evidence", text: "test fails" },
        ],
      },
      {
        key: "4000-1",
        head: ["Reopened by ", { actor: "main" }, " · 1 min ago"],
        reasons: [],
      },
    ]);
  });

  it("is empty for a task never reopened and skips a null part of a reason", () => {
    expect(reopenEntries([], 1)).toEqual([]);
    expect(
      reopenEntries(
        [{ at: 1, by: "main", defect: "d", how_found: null, evidence: "e" }],
        1,
      )[0]?.reasons.map((reason) => reason.label),
    ).toEqual(["Defect", "Evidence"]);
  });
});
