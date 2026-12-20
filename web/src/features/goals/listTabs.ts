import type { GoalListFilter } from "@/api/goals";

/** The tabs of the goal list, in their order. Active is the list's default: a goal-led project opens here, on the work that runs. */
export const GOAL_LIST_TABS = [
  "active",
  "awaiting",
  "achieved",
  "all",
] as const satisfies readonly GoalListFilter[];

export type GoalListTab = (typeof GOAL_LIST_TABS)[number];

export const GOAL_LIST_TAB_LABEL: Record<GoalListTab, string> = {
  active: "Active",
  awaiting: "Awaiting decision",
  achieved: "Achieved",
  all: "All",
};

/** What an empty tab says. Only All says no goal exists, so a person never reads a filtered tab as an empty project. */
export const GOAL_LIST_EMPTY: Record<
  GoalListTab,
  { title: string; text: string }
> = {
  active: {
    title: "No active goals",
    text: "A goal is active once a person approves it, until it is achieved or cancelled. All lists drafts and every other goal.",
  },
  awaiting: {
    title: "No goals wait for a decision",
    text: "A goal shows here once its latest version is submitted for approval.",
  },
  achieved: {
    title: "No achieved goals",
    text: "A goal shows here once its active version is verified.",
  },
  all: {
    title: "No goals yet",
    text: "Choose New goal to describe a result. You can also keep working directly on the board.",
  },
};

/** The tab an address names. Active, the default, is never in the address, and a value the list does not have opens it. */
export function parseGoalListTab(
  raw: unknown,
): Exclude<GoalListTab, "active"> | undefined {
  return raw === "awaiting" || raw === "achieved" || raw === "all"
    ? raw
    : undefined;
}
