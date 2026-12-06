import { describe, expect, it } from "vitest";
import { directIntegrationText } from "./directIntegration";

describe("directIntegrationText", () => {
  it("marks a change that has no integration yet as waiting for the user's OK, in gold", () => {
    for (const state of [null, { state: "none" as const }]) {
      expect(directIntegrationText(state)).toEqual({
        warn: true,
        chip: "waits for the user's OK",
        status: "not submitted yet",
        checkRun: null,
      });
    }
  });

  it("says an approved change waits for its integration turn, without gold and without a run", () => {
    expect(directIntegrationText({ state: "queued" })).toEqual({
      warn: false,
      chip: "approved, waits for its integration turn",
      status: null,
      checkRun: null,
    });
  });

  it("says the checks run, without gold, and names the run", () => {
    expect(
      directIntegrationText({ state: "running", check_run: "cr-5" }),
    ).toEqual({
      warn: false,
      chip: "integrating, checks run",
      status: null,
      checkRun: "cr-5",
    });
  });

  it("says the checks failed and that the main agent is next, without gold, and names the run", () => {
    expect(
      directIntegrationText({
        state: "failed",
        reason: "checks_failed",
        check_run: "cr-6",
      }),
    ).toEqual({
      warn: false,
      chip: "checks failed",
      status: "waits for the main agent",
      checkRun: "cr-6",
    });
  });
});
