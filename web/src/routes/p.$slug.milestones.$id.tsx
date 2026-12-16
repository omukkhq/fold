import { createFileRoute } from "@tanstack/react-router";
import { MissingPanel } from "../app/MissingPanel";
import { MilestoneScreen } from "../features/goals/GoalScreen";
import { parseId } from "../format/ids";

export const Route = createFileRoute("/p/$slug/milestones/$id")({
  component: MilestoneRoute,
});

function MilestoneRoute() {
  const { slug, id } = Route.useParams();
  if (parseId(id)?.kind !== "milestone") {
    return <MissingPanel slug={slug} missing={{ kind: "milestone", id }} />;
  }
  return <MilestoneScreen slug={slug} id={id} />;
}
