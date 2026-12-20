import type { GoalProgress, GoalVersion } from "@/api/goals";
import { STANDING } from "./delegation";

type Work = GoalProgress["milestones"][number]["work"];
type DelegationProgress = NonNullable<GoalProgress["delegation"]>;

const COLUMNS: { key: keyof Work; label: string }[] = [
  { key: "blocked", label: "in backlog" },
  { key: "todo", label: "to do" },
  { key: "in_progress", label: "in progress" },
  { key: "review", label: "in review" },
  { key: "done", label: "done" },
];

/** The milestone's own tasks by board column, as counts, with `blocked` named for its Backlog column, since the board calls blocked a started task that waits for a prerequisite: only the criteria say how far the outcome is, so the counts never become a share or a bar. Empty columns are left out; null when no task counts. */
export function workLine(work: Work): string | null {
  const parts = COLUMNS.filter(({ key }) => work[key] > 0).map(
    ({ key, label }) => `${String(work[key])} ${label}`,
  );
  return parts.length ? `Tasks: ${parts.join(" · ")}` : null;
}

/** How the goal version plans its milestones: plan by plan, or under the delegation it proposes and where that stands. */
export function planningLabel(value: GoalVersion): string {
  if (!value.delegation) return STANDING.none;
  return `Delegation ${STANDING[value.delegation.standing].toLowerCase()}`;
}

/** What main used of the delegation against its limits: the published revisions, then the delegated retries of each failure. */
export function usageLines(delegation: DelegationProgress): string[] {
  const { usage, terms } = delegation;
  const { max_revisions, max_retries } = terms.limits;
  return [
    `Revisions published under the delegation: ${String(usage.revisions)} of ${String(max_revisions)}`,
    ...usage.retries.map(
      (row) =>
        `Retries of ${row.criterion ?? row.feature ?? "a failure"}: ${String(row.count)} of ${String(max_retries)}`,
    ),
  ];
}

/** The outcome line of a version: verified required criteria over all required ones, with optional criteria counted apart, so an optional pass never moves the outcome. A version without criteria says so instead of showing a count of zero. */
export function criteriaLine({
  required,
  verified,
  criteria,
}: Pick<GoalProgress, "required" | "verified" | "criteria">): string {
  if (!criteria.length) return "No criteria defined";
  const optional = criteria.filter((row) => !row.required);
  const parts = [
    required > 0
      ? `${String(verified)} of ${String(required)} required criteria verified`
      : "No required criteria",
  ];
  if (optional.length) {
    const passed = optional.filter((row) => row.state === "passed").length;
    parts.push(
      `${String(passed)} of ${String(optional.length)} optional verified`,
    );
  }
  return parts.join(" · ");
}
