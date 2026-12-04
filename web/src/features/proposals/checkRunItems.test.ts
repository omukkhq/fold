import { describe, expect, it } from "vitest";
import { checkRun } from "@/test/proposals";
import { checkRunItems, checkRunStepHref } from "./checkRunItems";

describe("checkRunItems", () => {
  it("lists the one run with its version, or none for a run that names no version", () => {
    const direct = checkRun(5, { version: null });
    expect(checkRunItems(direct)).toEqual([{ run: direct, version: null }]);
    const versioned = checkRun(6, { version: 2 });
    expect(checkRunItems(versioned)).toEqual([{ run: versioned, version: 2 }]);
  });
});

describe("checkRunStepHref", () => {
  it("opens the run's own screen at the step, encoding the name", () => {
    expect(checkRunStepHref("demo", "cr-5", "unit tests")).toBe(
      "/p/demo/runs/cr-5?step=unit+tests",
    );
  });
});
