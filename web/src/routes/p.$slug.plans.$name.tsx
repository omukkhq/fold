import { createFileRoute } from "@tanstack/react-router";
import { PlanScreen } from "../features/plans/PlanScreen";

export const Route = createFileRoute("/p/$slug/plans/$name")({
  component: PlanRoute,
});

function PlanRoute() {
  const { slug, name } = Route.useParams();
  return <PlanScreen key={name} slug={slug} name={name} />;
}
