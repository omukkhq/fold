import { describe, expect, it } from "vitest";
import type { KnowledgeEntry } from "@/api/knowledge";
import { knowledgeEntry } from "@/test/knowledge";
import {
  actionLabel,
  actionsOf,
  countOf,
  decisionFailure,
  entriesOf,
  historyLines,
  kindText,
  originText,
  parseEntryId,
  scopeText,
  viewOf,
  correctionBody,
  correctionFailure,
} from "./knowledgeModel";

const entry = (fields: Partial<KnowledgeEntry> = {}) => knowledgeEntry(fields);

describe("knowledgeModel", () => {
  it("groups the entries by what they wait for, with proposed rules first", () => {
    const list = [
      entry({ id: "K-4", status: "superseded" }),
      entry({ id: "K-3", status: "verified" }),
      entry({ id: "K-2" }),
      entry({ id: "K-1", kind: "rule" }),
      entry({ id: "K-0", status: "rejected" }),
      entry({ id: "K-5", status: "retired" }),
    ];
    expect(entriesOf(list, "waiting").map((e) => e.id)).toEqual(["K-1", "K-2"]);
    expect(entriesOf(list, "verified").map((e) => e.id)).toEqual(["K-3"]);
    expect(entriesOf(list, "ended").map((e) => e.id)).toEqual([
      "K-4",
      "K-0",
      "K-5",
    ]);
    expect(countOf(list, "ended")).toBe(3);
    expect(viewOf("unverified")).toBe("waiting");
  });

  it("never shows a proposed rule as a rule", () => {
    expect(kindText(entry())).toBe("Observation");
    expect(kindText(entry({ kind: "rule" }))).toBe("Proposed rule");
    expect(kindText(entry({ kind: "rule", rule: true }))).toBe("Project rule");
  });

  it("names the scope and the origin", () => {
    expect(scopeText(entry())).toBe("Whole project");
    expect(
      scopeText(
        entry({
          scope: { kind: "area", area: "web", goal: null, milestone: null },
        }),
      ),
    ).toBe("Area web");
    expect(
      scopeText(
        entry({
          scope: { kind: "goal", area: null, goal: "G-2", milestone: null },
        }),
      ),
    ).toBe("Goal G-2");
    expect(
      scopeText(
        entry({
          scope: {
            kind: "milestone",
            area: null,
            goal: null,
            milestone: "MS-4",
          },
        }),
      ),
    ).toBe("Milestone MS-4");
    expect(
      originText(
        entry({
          sources: {
            task: "T-2",
            proposal: "P-3",
            comment: "rc-5",
            check_run: "cr-4",
          },
          recorded_by: "human:ana",
        }),
      ),
    ).toBe("From T-2 · P-3 · rc-5 · cr-4 · applies from r3 · by ana");
  });

  it("offers each decision only while the entry takes it", () => {
    expect(actionsOf(entry())).toEqual([
      "verify",
      "reject",
      "retire",
      "supersede",
    ]);
    expect(actionsOf(entry({ status: "verified" }))).toEqual([
      "retire",
      "supersede",
    ]);
    for (const status of ["rejected", "retired", "superseded"] as const) {
      expect(actionsOf(entry({ status }))).toEqual([]);
    }
    expect(actionLabel(entry({ kind: "rule" }), "verify")).toBe(
      "Make it a rule",
    );
    expect(actionLabel(entry(), "verify")).toBe("Verify");
    expect(actionLabel(entry(), "reject")).toBe("Reject");
    expect(actionLabel(entry(), "retire")).toBe("Retire");
    expect(actionLabel(entry(), "supersede")).toBe("Supersede");
  });

  it("tells each decision in order with its reason", () => {
    const at = 1_760_000_000_000;
    expect(
      historyLines(
        entry({
          decisions: [
            {
              action: "verify",
              superseded_by: null,
              decided_by: "human:ana",
              reason: null,
              at,
            },
            {
              action: "supersede",
              superseded_by: "K-7",
              decided_by: "web-worker",
              reason: "Wrong table.",
              at,
            },
            {
              action: "reject",
              superseded_by: null,
              decided_by: "human:bo",
              reason: null,
              at,
            },
            {
              action: "retire",
              superseded_by: null,
              decided_by: "human:bo",
              reason: "Gone.",
              at,
            },
            {
              action: "supersede",
              superseded_by: null,
              decided_by: "human:bo",
              reason: null,
              at,
            },
          ],
        }),
      ),
    ).toEqual([
      "Verified by ana",
      "Superseded by K-7 (web-worker): Wrong table.",
      "Rejected by bo",
      "Retired by bo: Gone.",
      "Superseded by a newer entry (bo)",
    ]);
  });

  it("reads an entry id the way a person types it", () => {
    for (const text of ["K-7", " k7 ", "#K-7"]) {
      expect(parseEntryId(text)).toBe("K-7");
    }
    for (const text of ["", "T-7", "K-0", "K-"]) {
      expect(parseEntryId(text)).toBeNull();
    }
  });

  it("words each refusal of a decision", () => {
    expect(decisionFailure("knowledge_closed")).toContain("has ended");
    expect(decisionFailure("not_found")).toContain("No entry");
    expect(decisionFailure("invalid_id")).toContain("K-7");
    expect(decisionFailure("invalid_request")).toContain("refused");
    expect(decisionFailure(null)).toContain("did not reach");
    expect(decisionFailure("human_name_required")).toContain("your name");
    expect(decisionFailure("internal_error")).toBe(
      "The daemon refused the decision.",
    );
  });
});

describe("correctionBody", () => {
  it("trims the parts and leaves an empty reason out", () => {
    expect(
      correctionBody("  Keep 80k ", " The decision says so. ", " "),
    ).toEqual({
      title: "Keep 80k",
      body: "The decision says so.",
      reason: null,
    });
    expect(correctionBody("T", "B", " Wrong number ")).toEqual({
      title: "T",
      body: "B",
      reason: "Wrong number",
    });
  });

  it("gives nothing to send for a blank or too long part", () => {
    expect(correctionBody(" ", "B", "")).toBeNull();
    expect(correctionBody("T", "  ", "")).toBeNull();
    expect(correctionBody("x".repeat(201), "B", "")).toBeNull();
    expect(correctionBody("T", "x".repeat(4001), "")).toBeNull();
    expect(correctionBody("T", "B", "x".repeat(2001))).toBeNull();
  });

  it("words a refused correction by its code", () => {
    expect(correctionFailure("knowledge_closed")).toContain("has ended");
    expect(correctionFailure("invalid_request")).toContain("too long");
    expect(correctionFailure(null)).toContain("did not reach");
  });
});
