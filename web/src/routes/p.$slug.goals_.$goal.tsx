import { createFileRoute } from "@tanstack/react-router";
import { MissingPanel } from "../app/MissingPanel";
import { GoalScreen } from "../features/goals/GoalScreen";
import { parseGoalTab } from "../features/goals/tabs";
import { parseId } from "../format/ids";

export const Route = createFileRoute("/p/$slug/goals_/$goal")({
  validateSearch: ({ version, milestone, tab }: Record<string, unknown>) => ({
    version,
    milestone,
    tab: parseGoalTab(tab),
  }),
  component: GoalRoute,
});

function GoalRoute() {
  const { slug, goal } = Route.useParams();
  const { version, milestone, tab } = Route.useSearch();
  const navigate = Route.useNavigate();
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
      tab={tab}
      onTab={(next) => {
        void navigate({
          search: (prev) => ({
            ...prev,
            tab: next === "overview" ? undefined : next,
          }),
          replace: true,
        });
      }}
    />
  );
}
