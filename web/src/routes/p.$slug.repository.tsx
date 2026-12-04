import { createFileRoute } from "@tanstack/react-router";
import { RepositoryScreen } from "../features/repository/RepositoryScreen";
import {
  parseRepositorySearch,
  pathSearch,
  revisionSearch,
  viewOf,
  viewSearch,
} from "../features/repository/search";

export const Route = createFileRoute("/p/$slug/repository")({
  validateSearch: parseRepositorySearch,
  component: RepositoryRoute,
});

function RepositoryRoute() {
  const { slug } = Route.useParams();
  const search = Route.useSearch();
  const { revision, path, line } = search;
  const navigate = Route.useNavigate();
  return (
    // The key leaves out `view`, `path` and `line`: a tab switch or an open file keeps the open folders, and the screen follows `path` itself.
    <RepositoryScreen
      key={revision ?? ""}
      slug={slug}
      revision={revision}
      path={path}
      line={line}
      view={viewOf(search)}
      onOpenPath={(file) => {
        void navigate({ search: pathSearch(search, file) });
      }}
      onSelectRevision={(id) => {
        void navigate({ search: revisionSearch(search, id) });
      }}
      onSelectView={(view) => {
        void navigate({ search: viewSearch(search, view) });
      }}
    />
  );
}
