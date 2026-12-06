import { useSuspenseQuery } from "@tanstack/react-query";
import {
  createFileRoute,
  notFound,
  type ErrorComponentProps,
  type NotFoundRouteProps,
} from "@tanstack/react-router";
import { MissingPanel } from "../app/MissingPanel";
import { comparisonQuery } from "../api/queries";
import { RouteError } from "../app/routeStates";
import { FailurePanel } from "../components/states/FailurePanel";
import { DiffScreen } from "../features/diff/DiffScreen";
import {
  COMPARISON_MISSING,
  diffProblem,
  isComparisonMissing,
} from "../features/diff/problem";
import { namesComparison, parseDiffSearch } from "../features/diff/search";

export const Route = createFileRoute("/p/$slug/diff")({
  validateSearch: parseDiffSearch,
  beforeLoad: ({ search }) => {
    if (!namesComparison(search)) {
      notFound({ throw: true });
    }
  },
  loaderDeps: ({ search }) => ({ from: search.from, to: search.to }),
  loader: async ({ context, params, deps }) => {
    try {
      await context.queryClient.query(
        comparisonQuery(params.slug, deps.from, deps.to),
      );
    } catch (error) {
      if (diffProblem(error) === "missing") {
        notFound({ throw: true, data: COMPARISON_MISSING });
      }
      throw error;
    }
  },
  notFoundComponent: DiffNotFound,
  errorComponent: DiffError,
  component: DiffRoute,
});

function DiffRoute() {
  const { slug } = Route.useParams();
  const search = Route.useSearch();
  const navigate = Route.useNavigate();
  const { data, dataUpdatedAt } = useSuspenseQuery(
    comparisonQuery(slug, search.from, search.to),
  );
  return (
    <DiffScreen
      slug={slug}
      search={search}
      comparison={data}
      readAt={dataUpdatedAt}
      onSelectFile={(path) => {
        void navigate({ search: (old) => ({ ...old, path }), replace: true });
      }}
    />
  );
}

function DiffNotFound({ data }: NotFoundRouteProps) {
  const { slug } = Route.useParams();
  return (
    <MissingPanel
      slug={slug}
      missing={{ kind: isComparisonMissing(data) ? "comparison" : "page" }}
    />
  );
}

/** A checkpoint recorded without a base revision has nothing to compare with; every other failure is the route's usual load error. */
function DiffError({ error }: ErrorComponentProps) {
  if (diffProblem(error) !== "no_recorded_base") {
    return <RouteError error={error} />;
  }
  return (
    <div className="px-16 py-24 md:px-24">
      <FailurePanel
        title="This checkpoint has no base to compare with"
        text="fold did not record a base revision for it, so it can show no change. Compare it with a revision or a workspace instead."
        code="invalid_request"
      />
    </div>
  );
}
