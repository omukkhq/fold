import { describe, expect, it } from "vitest";
import { formatDateTime } from "@/format/time";
import { knowledgeText, teamModeFor, teamModeText } from "./teamModel";

describe("teamModel", () => {
  it("asks for the compact team only when the box is checked", () => {
    expect(teamModeFor(true)).toBe("compact");
    expect(teamModeFor(false)).toBe("standard");
  });

  it("names the default of a project that never chose", () => {
    expect(teamModeText({ mode: "standard", set_by: null, set_at: null })).toBe(
      "Standard team · the default. Area leads start every task worker.",
    );
  });

  it("names the person and the time of the choice in force", () => {
    const at = 1_760_000_000_000;
    expect(
      teamModeText({ mode: "compact", set_by: "human:ana", set_at: at }),
    ).toBe(`Compact team · chosen by ana on ${formatDateTime(at)}`);
    expect(
      teamModeText({ mode: "standard", set_by: "human:ana", set_at: at }),
    ).toBe(`Standard team · chosen by ana on ${formatDateTime(at)}`);
  });

  it("names who turned knowledge on or off, or the default", () => {
    const at = 1_760_000_000_000;
    expect(knowledgeText({ enabled: false, set_by: null, set_at: null })).toBe(
      "Off · the default. Agents neither search nor record knowledge.",
    );
    expect(
      knowledgeText({ enabled: true, set_by: "human:ana", set_at: at }),
    ).toBe(`On · chosen by ana on ${formatDateTime(at)}`);
    expect(
      knowledgeText({ enabled: false, set_by: "human:ana", set_at: at }),
    ).toBe(`Off · chosen by ana on ${formatDateTime(at)}`);
  });
});
