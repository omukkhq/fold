import { createFileRoute } from "@tanstack/react-router";
import { GoalsScreen } from "../features/goals/GoalsScreen";
import { parseGoalListTab } from "../features/goals/listTabs";

export const Route = createFileRoute("/p/$slug/goals")({
  validateSearch: ({ filter }: Record<string, unknown>) => ({
    filter: parseGoalListTab(filter),
  }),
  component: GoalsRoute,
});

function GoalsRoute() {
  const { slug } = Route.useParams();
  const { filter } = Route.useSearch();
  const navigate = Route.useNavigate();
  return (
    <GoalsScreen
      key={slug}
      slug={slug}
      tab={filter}
      onTab={(next) => {
        void navigate({
          search: { filter: next === "active" ? undefined : next },
          replace: true,
        });
      }}
    />
  );
}
