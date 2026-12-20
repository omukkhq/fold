import type { GoalProgress, GoalVersion } from "@/api/goals";
import { projectPath, withQuery } from "@/routes/paths";
import { goalTabPath } from "./tabs";

export interface CardLink {
  label: string;
  /** The name a screen reader hears, which names the goal, since every card has the same labels. */
  name: string;
  href: string;
}

/** The shortcuts of a goal's card beside its title, which opens the goal: the board filtered to the active version's work, its cost, and, while the active version's terms are proposed and not granted, the tab where a person reads and grants them. A goal without an active version has no work or terms yet. */
export function goalCardLinks(
  slug: string,
  { goal, review }: GoalVersion["summary"],
  progress?: Pick<GoalProgress, "active" | "delegation">,
): CardLink[] {
  const active = review.active_version;
  if (active === null) return [];
  const links: CardLink[] = [
    {
      label: "View board",
      name: `View board for ${goal} v${String(active)}`,
      href: withQuery(projectPath(slug, "board"), {
        goal,
        goalVersion: String(active),
      }),
    },
    {
      label: "Cost",
      name: `Cost of ${goal}`,
      href: goalTabPath(slug, goal, "cost"),
    },
  ];
  if (progress?.active && progress.delegation?.state.standing === "proposed") {
    links.push({
      label: "Grant delegation",
      name: `Grant delegation of ${goal} v${String(active)}`,
      href: goalTabPath(slug, goal, "delegation"),
    });
  }
  return links;
}
