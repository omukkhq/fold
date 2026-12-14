import { describe, expect, it } from "vitest";
import { proposalDetail, proposalSummary } from "@/test/proposals";
import {
  knownProposalIds,
  mentionedProposals,
  proposalsToRead,
} from "./proposalMentions";

describe("mentionedProposals", () => {
  it("lists each proposal once, in order, and skips other kinds and code spans", () => {
    expect(
      mentionedProposals([
        "See #P-3 and #T-4, then #P-3 again and `#P-9`.",
        "Also #P-12 and #RQ-1.",
      ]),
    ).toEqual(["P-3", "P-12"]);
    expect(mentionedProposals([])).toEqual([]);
  });
});

describe("proposalsToRead", () => {
  it("leaves out the proposals the loaded pages hold", () => {
    expect(proposalsToRead(["P-3", "P-40"], ["P-3", "P-4"])).toEqual(["P-40"]);
  });
});

describe("knownProposalIds", () => {
  const found = proposalDetail(proposalSummary("P-40"));

  it("knows an id in the loaded pages without a read", () => {
    expect(knownProposalIds(["P-3"], ["P-3"], new Map())).toContain("P-3");
  });

  it("knows an id whose direct read found it", () => {
    expect(
      knownProposalIds(["P-40"], ["P-3"], new Map([["P-40", found]])),
    ).toContain("P-40");
  });

  it("leaves out an id whose read answered not found", () => {
    expect(
      knownProposalIds(["P-99"], ["P-3"], new Map([["P-99", null]])),
    ).not.toContain("P-99");
  });

  it("keeps an id whose read is still pending, or failed, as a link", () => {
    expect(knownProposalIds(["P-77"], ["P-3"], new Map())).toContain("P-77");
  });
});
