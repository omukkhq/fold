import { createFileRoute, notFound } from "@tanstack/react-router";
import { MissingPanel } from "../app/MissingPanel";
import { CheckRunScreen } from "../features/proposals/CheckRunScreen";
import { parseCheckRunParam } from "./params";

export const Route = createFileRoute("/p/$slug/runs/$id")({
  validateSearch: (search: Record<string, unknown>): { step?: string } => {
    const step = typeof search.step === "string" ? search.step.trim() : "";
    return step === "" ? {} : { step };
  },
  beforeLoad: ({ params }) => {
    if (parseCheckRunParam(params.id) === null) {
      notFound({ throw: true });
    }
  },
  notFoundComponent: RunNotFound,
  component: RunRoute,
});

function RunRoute() {
  const { slug, id } = Route.useParams();
  const { step } = Route.useSearch();
  return <CheckRunScreen key={id} slug={slug} id={id} step={step} />;
}

function RunNotFound() {
  const { slug, id } = Route.useParams();
  return <MissingPanel slug={slug} missing={{ kind: "checkrun", id }} />;
}
