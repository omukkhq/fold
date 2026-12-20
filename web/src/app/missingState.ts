import { projectPath } from "@/routes/paths";

/** What a not-found inside an open project names: an item by its id, a plan by its name, a check run by its id, or a page the project does not have. */
export type Missing =
  | { kind: "task" | "proposal" | "request" | "batch"; id: string }
  | { kind: "goal" | "milestone"; id: string }
  | { kind: "plan"; name: string }
  | { kind: "checkrun"; id: string }
  | { kind: "comparison" }
  | { kind: "page" };

export interface MissingState {
  title: string;
  text: string;
  href: string;
  linkText: string;
}

/** The noun of each kind and the screen its back link opens. A batch leads to the proposals, where its members are found. */
const KINDS = {
  task: { title: "Task", noun: "task", list: "board" },
  goal: { title: "Goal", noun: "goal", list: "goals" },
  milestone: { title: "Milestone", noun: "milestone", list: "goals" },
  proposal: { title: "Proposal", noun: "proposal", list: "proposals" },
  request: { title: "Request", noun: "request", list: "requests" },
  batch: { title: "Batch", noun: "review batch", list: "proposals" },
} as const;

/** The not-found state inside an open project, for a malformed id and for an id or a name the daemon does not have alike. Each item leads back to the list where it is found; a task, a check run, a plan and a page lead back to the board. */
export function missingState(slug: string, missing: Missing): MissingState {
  if (missing.kind === "page") {
    return {
      title: "Page not found",
      text: "This project has no page at this address. Open the board to continue.",
      href: projectPath(slug, "board"),
      linkText: "Back to board",
    };
  }
  if (missing.kind === "comparison") {
    return {
      title: "Comparison not found",
      text: "This project lacks a state that this comparison names, such as a changeset, a checkpoint, a revision or a workspace. The id may be mistyped, or the link may come from another project. Open the board to continue.",
      href: projectPath(slug, "board"),
      linkText: "Back to board",
    };
  }
  if (missing.kind === "checkrun") {
    return {
      title: `Check run ${missing.id} not found`,
      text: "This project has no check run with this id. The id may be mistyped, or the link may come from another project. Open the board to continue.",
      href: projectPath(slug, "board"),
      linkText: "Back to board",
    };
  }
  if (missing.kind === "plan") {
    return {
      title: `Plan ${missing.name} not found`,
      text: "This project has no published plan with this name. The name may be mistyped, or the link may come from another project. Open the board to continue.",
      href: projectPath(slug, "board"),
      linkText: "Back to board",
    };
  }
  const kind = KINDS[missing.kind];
  const next =
    missing.kind === "task"
      ? "Open the board to continue."
      : `Open the ${kind.list} to find the ${kind.noun}.`;
  return {
    title: `${kind.title} ${missing.id} not found`,
    text: `This project has no ${kind.noun} with this id. The id may be mistyped, or the link may come from another project. ${next}`,
    href: projectPath(slug, kind.list),
    linkText: `Back to ${kind.list}`,
  };
}
