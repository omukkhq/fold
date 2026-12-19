import { projectPath } from "./paths";

export type NavId =
  | "board"
  | "goals"
  | "activity"
  | "proposals"
  | "requests"
  | "agents"
  | "checks"
  | "messages"
  | "repository"
  | "settings";

export interface NavEntry {
  id: NavId;
  label: string;
  segment: string;
}

const BOARD: NavEntry = { id: "board", label: "Board", segment: "board" };

/** The top bar's order. Board leads because every project has one; which screen a bare project address opens is `projectHome`'s choice. */
export const NAV_ENTRIES: readonly NavEntry[] = [
  BOARD,
  { id: "goals", label: "Goals", segment: "goals" },
  { id: "proposals", label: "Proposals", segment: "proposals" },
  { id: "requests", label: "Requests", segment: "requests" },
  { id: "messages", label: "Messages", segment: "messages" },
  { id: "agents", label: "Agents", segment: "agents" },
  { id: "checks", label: "Checks", segment: "checks" },
  { id: "repository", label: "Repository", segment: "repository" },
  { id: "activity", label: "Activity", segment: "activity" },
  { id: "settings", label: "Settings", segment: "settings" },
];

export function navPath(slug: string, entry: NavEntry): string {
  return projectPath(slug, entry.segment);
}

/** The task dialog route renders the board beneath it, so `t/...` belongs to Board; a plan is a group of the board's tasks, so `plans/...` does too; a review batch groups proposals, so `batches/...` belongs to Proposals; a check run is a row of the Checks list, so `runs/...` belongs to Checks; the agents propose knowledge and rules the way they make requests, so `knowledge` belongs to Requests. */
const SEGMENT_OWNER: Readonly<Record<string, NavId>> = {
  t: "board",
  plans: "board",
  milestones: "goals",
  "plan-reviews": "goals",
  batches: "proposals",
  runs: "checks",
  knowledge: "requests",
};

/** The entry that owns a `/p/<slug>/...` path; the diff and bare project paths belong to none. */
export function activeNav(pathname: string): NavId | null {
  const [root, , segment] = pathname.split("/").filter(Boolean);
  if (root !== "p" || segment === undefined) {
    return null;
  }
  const owner = SEGMENT_OWNER[segment];
  if (owner) {
    return owner;
  }
  return NAV_ENTRIES.find((entry) => entry.segment === segment)?.id ?? null;
}

/** Switching project keeps the current screen; a path no entry owns lands on the other project's home, which its bare address chooses. */
export function switchProjectPath(pathname: string, slug: string): string {
  const active = activeNav(pathname);
  const entry = NAV_ENTRIES.find((e) => e.id === active);
  return entry ? navPath(slug, entry) : projectPath(slug);
}

/** The screens a bare project address can open. */
export type ProjectHome = "goals" | "board";

/** A project with an approved goal is goal-led and opens on Goals; every other project opens on the board. A goal counts once a person approved one of its versions, whatever it went through since. Only the bare address follows this: a bookmark or a link to a screen always opens that screen. */
export function projectHome(
  goals: readonly { review: { active_version: number | null } }[],
): ProjectHome {
  return goals.some((goal) => goal.review.active_version !== null)
    ? "goals"
    : BOARD.id;
}
