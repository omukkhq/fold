import type { TeamMode, TeamModeEntry } from "@/api/workers";
import { formatDateTime } from "@/format/time";
import { bareName } from "@/people/names";

export const COMPACT_TEAM_LABEL = "Compact team";

export const COMPACT_TEAM_HINT =
  "The main agent can start the task worker of a task whose area has no lead. A reviewer still reviews every proposal, and the main agent cannot approve the work of a worker it started. Running workers keep running when you change this.";

/** The mode a click on the checkbox asks for. */
export function teamModeFor(checked: boolean): TeamMode {
  return checked ? "compact" : "standard";
}

/** Who chose the mode now in force and when; the default for a project that never chose. */
export function teamModeText(team: TeamModeEntry): string {
  const mode = team.mode === "compact" ? "Compact team" : "Standard team";
  if (team.set_by === null || team.set_at === null) {
    return `${mode} · the default. Area leads start every task worker.`;
  }
  return `${mode} · chosen by ${bareName(team.set_by)} on ${formatDateTime(team.set_at)}`;
}
