import type { QueryClient } from "@tanstack/react-query";
import type { GoalVersion } from "@/api/goals";
import { keys } from "@/api/keys";

/** A delayed receipt must not undo a later decision, activation or draft already seen from the stream. */
export function rememberGoal(
  client: QueryClient,
  slug: string,
  saved: GoalVersion,
) {
  const { goal, version, review } = saved.summary;
  function update(current?: GoalVersion) {
    if (!current) return saved;
    if (current.summary.version !== version) {
      return current.summary.version > version ? current : saved;
    }
    const known = current.summary.review;
    if (
      (known.decision && !review.decision) ||
      (known.submitted_at !== null && review.submitted_at === null) ||
      (known.active_version ?? 0) > (review.active_version ?? 0)
    )
      return current;
    return saved;
  }
  const exact = keys.goalVersion(slug, goal, version);
  client.setQueryData<GoalVersion>(exact, update);
  client.setQueryData<GoalVersion>(keys.goal(slug, goal), update);
  void client.invalidateQueries({ queryKey: keys.goal(slug, goal) });
  void client.invalidateQueries({ queryKey: keys.goals(slug) });
  void client.invalidateQueries({ queryKey: keys.milestones(slug) });
  if (review.submitted_at === null) {
    // A decision event can arrive before this draft receipt seeds the numbered query.
    void client.invalidateQueries({ queryKey: exact });
  } else {
    void client.invalidateQueries({ queryKey: keys.goalVersions(slug, goal) });
    if (review.decision === "approve") {
      void client.invalidateQueries({
        queryKey: keys.goalProgress(slug, goal),
      });
    }
    void client.invalidateQueries({ queryKey: keys.planCandidates(slug) });
  }
}
