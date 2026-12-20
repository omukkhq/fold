import { createFileRoute } from "@tanstack/react-router";
import { MissingPanel } from "../app/MissingPanel";
import { PlanReviewScreen } from "../features/plan-reviews/PlanReview";

export const Route = createFileRoute("/p/$slug/plan-reviews_/$name/$version")({
  component: PlanReviewRoute,
});

function PlanReviewRoute() {
  const { slug, name, version } = Route.useParams();
  if (
    !/^[a-zA-Z0-9_-]{1,80}$/.test(name) ||
    !/^[1-9]\d{0,9}$/.test(version) ||
    Number(version) > 4_294_967_295
  ) {
    return <MissingPanel slug={slug} missing={{ kind: "page" }} />;
  }
  return (
    <PlanReviewScreen
      key={`${slug}:${name}:${version}`}
      slug={slug}
      name={name}
      version={Number(version)}
    />
  );
}
