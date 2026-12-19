import type { GoalVersion } from "@/api/goals";
import { goalPath } from "@/routes/paths";

export interface GoalDecisionLine {
  key: string;
  /** What the person decides, naming the exact version. */
  title: string;
  outcome: string;
  /** The exact version, never the goal's moving latest version, so a newer draft cannot stand in for the one submitted. */
  href: string;
  /** UTC milliseconds since the version waits. */
  since: number;
  submittedBy: string | null;
  /** The active version a replacement would end; null for a goal's first approval. */
  replaces: number | null;
}

/** The goal versions that wait for a person's approval, oldest first. */
export function goalDecisionLines(
  slug: string,
  goals: readonly GoalVersion["summary"][],
): GoalDecisionLine[] {
  return goals
    .flatMap(({ goal, version, outcome, review }) =>
      review.submitted_at === null || review.decision !== null
        ? []
        : [
            {
              key: `${goal}:${String(version)}`,
              title: `Approve ${goal} v${String(version)}`,
              outcome,
              href: goalPath(slug, goal, version),
              since: review.submitted_at,
              submittedBy: review.submitted_by,
              replaces:
                review.active_version !== null &&
                review.active_version !== version
                  ? review.active_version
                  : null,
            },
          ],
    )
    .sort((a, b) => a.since - b.since);
}
