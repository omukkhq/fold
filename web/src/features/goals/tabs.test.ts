import { describe, expect, it } from "vitest";
import { GOAL_TABS, goalTabPath, parseGoalTab } from "./tabs";

describe("parseGoalTab", () => {
  it.each(["milestones", "history", "cost", "delegation"])(
    "keeps the %s tab",
    (tab) => {
      expect(parseGoalTab(tab)).toBe(tab);
    },
  );

  it.each([undefined, "overview", "", "Cost", "settings", 3, ["cost"]])(
    "opens the overview for %j",
    (raw) => {
      expect(parseGoalTab(raw)).toBeUndefined();
    },
  );

  it("lists the overview first", () => {
    expect(GOAL_TABS[0]).toBe("overview");
  });
});

describe("goalTabPath", () => {
  it("leaves the overview out of the address", () => {
    expect(goalTabPath("demo", "G-7", "overview")).toBe("/p/demo/goals/G-7");
    expect(goalTabPath("demo", "G-7", "cost")).toBe(
      "/p/demo/goals/G-7?tab=cost",
    );
  });

  it("names an exact version before the tab, so a milestone's way back keeps its version", () => {
    expect(goalTabPath("demo", "G-7", "milestones", 2)).toBe(
      "/p/demo/goals/G-7?version=2&tab=milestones",
    );
  });
});
