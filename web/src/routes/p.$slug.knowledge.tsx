import { createFileRoute } from "@tanstack/react-router";
import { KnowledgeScreen } from "../features/knowledge/KnowledgeScreen";

export const Route = createFileRoute("/p/$slug/knowledge")({
  component: KnowledgeRoute,
});

function KnowledgeRoute() {
  const { slug } = Route.useParams();
  return <KnowledgeScreen slug={slug} />;
}
