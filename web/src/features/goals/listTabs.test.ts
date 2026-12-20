import { describe, expect, it } from "vitest";
import { GOAL_LIST_EMPTY, GOAL_LIST_TABS, parseGoalListTab } from "./listTabs";

describe("parseGoalListTab", () => {
  it.each(["awaiting", "achieved", "all"] as const)("keeps %s", (tab) => {
    expect(parseGoalListTab(tab)).toBe(tab);
  });

  it.each(["active", "approved", "", 3, undefined, null])(
    "opens the default for %s",
    (raw) => {
      expect(parseGoalListTab(raw)).toBeUndefined();
    },
  );
});

describe("GOAL_LIST_EMPTY", () => {
  it("says no goal exists only on All", () => {
    const noGoals = GOAL_LIST_TABS.filter(
      (tab) => GOAL_LIST_EMPTY[tab].title === "No goals yet",
    );
    expect(noGoals).toEqual(["all"]);
  });
});
