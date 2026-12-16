import { createFileRoute } from "@tanstack/react-router";
import { MissingPanel } from "../app/MissingPanel";
import { GoalScreen } from "../features/goals/GoalScreen";
import { parseId } from "../format/ids";

export const Route = createFileRoute("/p/$slug/goals_/$goal")({
  validateSearch: ({ version, milestone }: Record<string, unknown>) => ({
    version,
    milestone,
  }),
  component: GoalRoute,
});

function GoalRoute() {
  const { slug, goal } = Route.useParams();
  const { version, milestone } = Route.useSearch();
  // Never open the moving draft in place of a bad historical bookmark.
  if (
    parseId(goal)?.kind !== "goal" ||
    (version !== undefined &&
      (typeof version !== "number" ||
        !Number.isInteger(version) ||
        version < 1 ||
        version > 4_294_967_295)) ||
    (milestone !== undefined &&
      (typeof milestone !== "string" ||
        parseId(milestone)?.kind !== "milestone"))
  ) {
    return <MissingPanel slug={slug} missing={{ kind: "goal", id: goal }} />;
  }
  return (
    <GoalScreen
      key={`${slug}:${goal}:${String(version)}:${milestone ?? ""}`}
      slug={slug}
      goal={goal}
      version={version}
      milestone={milestone}
    />
  );
}
