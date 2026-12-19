import { goalPath, withQuery } from "@/routes/paths";

/** The parts of a goal's page, each a tab: what it achieves and who acts next first, then how it is planned, what happened, what it cost and what main may do alone. */
export const GOAL_TABS = [
  "overview",
  "milestones",
  "history",
  "cost",
  "delegation",
] as const;

export type GoalTab = (typeof GOAL_TABS)[number];

export const GOAL_TAB_LABEL: Record<GoalTab, string> = {
  overview: "Overview",
  milestones: "Milestones and plans",
  history: "History",
  cost: "Cost",
  delegation: "Delegation",
};

/** The tab an address names. The overview is the page's default and never in the address, and a tab the page does not have opens the overview, since the goal itself is still there. */
export function parseGoalTab(
  raw: unknown,
): Exclude<GoalTab, "overview"> | undefined {
  return typeof raw === "string" &&
    raw !== "overview" &&
    (GOAL_TABS as readonly string[]).includes(raw)
    ? (raw as Exclude<GoalTab, "overview">)
    : undefined;
}

/** The address of one tab of the goal's latest version. */
export function goalTabPath(slug: string, goal: string, tab: GoalTab): string {
  const path = goalPath(slug, goal);
  return tab === "overview" ? path : withQuery(path, { tab });
}
