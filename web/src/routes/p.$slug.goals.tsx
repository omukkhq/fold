import { createFileRoute } from "@tanstack/react-router";
import { GoalsScreen } from "../features/goals/GoalsScreen";

export const Route = createFileRoute("/p/$slug/goals")({
  component: GoalsRoute,
});

function GoalsRoute() {
  const { slug } = Route.useParams();
  return <GoalsScreen key={slug} slug={slug} />;
}
