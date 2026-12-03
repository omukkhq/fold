import { createFileRoute } from "@tanstack/react-router";
import { RepositoryScreen } from "../features/repository/RepositoryScreen";
import {
  parseRepositorySearch,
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
    // The key leaves out `view`, so a tab switch keeps the open file and the open folders.
    <RepositoryScreen
      key={`${revision ?? ""}:${path ?? ""}:${String(line ?? "")}`}
      slug={slug}
      revision={revision}
      path={path}
      line={line}
      view={viewOf(search)}
      onSelectRevision={(id) => {
        void navigate({ search: revisionSearch(search, id) });
      }}
      onSelectView={(view) => {
        void navigate({ search: viewSearch(search, view) });
      }}
    />
  );
}
