import { hasApprovedGoal } from "@/api/goals";
import { isApiError } from "@/api/errors";

/** The screens a bare project address can open. */
export type ProjectHome = "goals" | "board";

/**
 * The home of the project: Goals once a person approved a version of any goal, whatever it went through since, else the board. One read of one goal decides it. A failed read opens the board, since the home never waits on goals and every project has a board; an ended session is left to the sign-in redirect, so the board's address never stands in for the one the person asked for.
 */
export async function readProjectHome(slug: string): Promise<ProjectHome> {
  try {
    return (await hasApprovedGoal(slug)) ? "goals" : "board";
  } catch (error) {
    if (isApiError(error, "auth_required")) throw error;
    return "board";
  }
}
