import { describe, expect, it } from "vitest";
import { proposalDetail } from "@/test/proposals";
import { batch, member, proposalSummary, workerProcess } from "@/test/workers";
import {
  checkoutView,
  conflictedMembers,
  countsText,
  hasSince,
  memberChange,
  memberChanges,
  memberSearch,
  memberCountText,
  memberRows,
  memberSummaries,
  reviewLead,
  reviewerLine,
  workerTotals,
} from "./present";

const mark = { reason: "auth", reviewer: "tanim", set_by: "main" };

describe("memberSummaries", () => {
  it("takes the summary, lane and conflict reason of each member read, and skips a member not read or not found", () => {
    const lane = { name: "migrations", position: 2, held: "lane migrations" };
    const detail = proposalDetail(proposalSummary("P-3"), {
      lane,
      conflicted_reason: {
        kind: "merge_conflict",
        fixer: null,
      },
    });
    expect(memberSummaries([detail, undefined, null])).toEqual([
      {
        ...detail.summary,
        lane,
        conflicted_reason: {
          kind: "merge_conflict",
          fixer: null,
        },
      },
    ]);
    expect(memberSummaries([])).toEqual([]);
  });
});

describe("memberRows", () => {
  it("orders members by merge position and joins the proposal list", () => {
    const b = batch({
      members: [
        member("P-4", { position: 2, task: "T-11" }),
        member("P-3", { position: 1, version: 2, current_version: 2 }),
      ],
      verdicts: [{ proposal: "P-3", verdict: "approve", version: 2 }],
    });
    const rows = memberRows(b, [
      proposalSummary("P-3", { human_review: mark, human_approval: "waiting" }),
      proposalSummary("P-4", { author: "web-styles" }),
    ]);
    expect(rows).toEqual([
      {
        proposal: "P-3",
        title: "Proposal P-3",
        task: "T-12",
        author: "web-worker",
        version: "v2 of 2",
        verdict: "approved",
        needsHuman: "human:tanim",
      },
      {
        proposal: "P-4",
        title: "Proposal P-4",
        task: "T-11",
        author: "web-styles",
        version: "v1 of 1",
        verdict: "reviewing",
        needsHuman: null,
      },
    ]);
  });

  it("tells conflicts, members that left, closed batches and unknown proposals apart", () => {
    const open = batch({
      members: [
        member("P-5", { position: 1 }),
        member("P-6", { position: 2, in_batch: false }),
        member("P-7", { position: 3 }),
      ],
      verdicts: [{ proposal: "P-7", verdict: "request_changes", version: 2 }],
    });
    const rows = memberRows(open, [
      proposalSummary("P-5", { conflicted: true }),
      proposalSummary("P-6", {
        human_review: { ...mark, reviewer: null },
        human_approval: "waiting",
      }),
    ]);
    expect(rows.map((r) => r.verdict)).toEqual([
      "conflict",
      "left",
      "reviewing",
    ]);
    expect(rows[1]?.needsHuman).toBe("");
    expect(rows[2]).toMatchObject({ title: null, author: null });
    expect(conflictedMembers(rows)).toEqual(["P-5"]);

    const lane = memberRows(batch({ members: [member("P-8")] }), [
      {
        ...proposalSummary("P-8", { conflicted: true }),
        conflicted_reason: {
          kind: "lane_checks_failed",
          lane: "migrations",
          run: "cr-4",
          fixer: null,
        },
      },
    ]);
    expect(lane[0]?.verdict).toBe("reviewing");

    const closed = memberRows(
      batch({
        state: "submitted",
        members: [member("P-8", { in_batch: false })],
        verdicts: [{ proposal: "P-9", verdict: "reject", version: 1 }],
      }),
      [],
    );
    expect(closed[0]?.verdict).toBe("none");
    expect(
      memberRows(
        batch({
          members: [member("P-9")],
          verdicts: [{ proposal: "P-9", verdict: "comment", version: 1 }],
        }),
        [],
      )[0]?.verdict,
    ).toBe("commented");
  });
});

describe("batch texts", () => {
  it("counts members still in an open batch, and all of a finished one", () => {
    const members = [member("P-3"), member("P-4", { in_batch: false })];
    expect(memberCountText(batch({ members }))).toBe(
      "1 proposal, one verdict each",
    );
    expect(memberCountText(batch({ state: "closed", members }))).toBe(
      "2 proposals, one verdict each",
    );
  });

  it("words the checkout per batch state", () => {
    const checkout = {
      base: "r17",
      path: ".fold/ws/review-rb-3",
      workspace: "ws-12",
    };
    const members = [member("P-3"), member("P-4")];
    expect(checkoutView(batch({ checkout, members }))).toEqual({
      label: "ready",
      tone: "ready",
      line: "ws-12 · main r17 + P-3 + P-4",
      path: ".fold/ws/review-rb-3",
    });
    expect(checkoutView(batch())).toEqual({
      label: "no checkout",
      tone: "starting",
      line: null,
      path: null,
    });
    expect(checkoutView(batch({ state: "submitted" })).label).toBe("submitted");
    expect(checkoutView(batch({ state: "closed" })).label).toBe("closed");
  });

  it("sums up a worker and finds the review lead", () => {
    expect(workerTotals(workerProcess("r", { turns: 21 }))).toBe(
      "21 turns · $5.87 · context 164k",
    );
    expect(workerTotals(workerProcess("r", { turns: 1 }))).toContain(
      "1 turn ·",
    );
    expect(
      reviewLead([
        workerProcess("old", { role: "review_lead" }),
        workerProcess("web-lead"),
        workerProcess("review", { role: "review_lead" }),
      ]),
    ).toBe("review");
    expect(reviewLead([])).toBeNull();
  });

  it("names the reviewer's role and the model it has", () => {
    const reviewer = workerProcess("r", {
      role: "reviewer",
      model: "sonnet",
    });
    expect(reviewerLine(reviewer)).toBe("Reviewer · sonnet");
    expect(reviewerLine({ ...reviewer, model: null })).toBe("Reviewer");
  });
});

describe("the change switch", () => {
  const since = {
    version: 1,
    totals: { files: 1, added_lines: 3, removed_lines: 1 },
  };
  const full = { files: 2, added_lines: 40, removed_lines: 0 };

  it("is offered only when a member has an earlier reviewed version", () => {
    expect(hasSince(batch({ members: [member("P-3")] }))).toBe(false);
    expect(hasSince(batch({ members: [member("P-3", { since })] }))).toBe(true);
  });

  it("counts files and lines", () => {
    expect(countsText(full)).toBe("2 files · +40 −0");
    expect(countsText(since.totals)).toBe("1 file · +3 −1");
  });

  it("shows the change since the earlier version, else the full change once it is read", () => {
    const back = member("P-3", { version: 2, current_version: 2, since });
    expect(memberChange(back, "since", full)).toEqual({
      counts: "1 file · +3 −1",
      note: "since v1",
      since: 1,
    });
    expect(memberChange(back, "full", full)).toEqual({
      counts: "2 files · +40 −0",
      note: "full change",
      since: null,
    });
    expect(memberChange(member("P-4"), "since", undefined)).toEqual({
      counts: null,
      note: "full change",
      since: null,
    });
    const changes = memberChanges(
      batch({ members: [back, member("P-4")] }),
      "since",
      new Map([["P-4", full]]),
    );
    expect(changes.get("P-4")?.counts).toBe("2 files · +40 −0");
    expect(memberSearch(changes.get("P-3"))).toEqual({
      tab: "changes",
      since: 1,
    });
    expect(memberSearch(changes.get("P-4"))).toEqual({ tab: "changes" });
    expect(memberSearch(undefined)).toEqual({ tab: "changes" });
  });
});
