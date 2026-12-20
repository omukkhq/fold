import { createFileRoute } from "@tanstack/react-router";
import { PlanReviewsScreen } from "../features/plan-reviews/PlanReviewsScreen";

export const Route = createFileRoute("/p/$slug/plan-reviews")({
  component: PlanReviewsRoute,
});

function PlanReviewsRoute() {
  const { slug } = Route.useParams();
  return <PlanReviewsScreen key={slug} slug={slug} />;
}
