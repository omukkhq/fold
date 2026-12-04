import { createFileRoute } from "@tanstack/react-router";
import { useState } from "react";
import { NO_FILTER, type HistoryStep } from "../features/repository/history";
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
  // The route stays mounted when the project switcher keeps this screen, so the key starts another project without this one's History filters.
  return <RepositoryPage key={slug} slug={slug} />;
}

function RepositoryPage({ slug }: { slug: string }) {
  const search = Route.useSearch();
  const { revision, path, line } = search;
  const navigate = Route.useNavigate();
  const [historyFilter, setHistoryFilter] = useState(NO_FILTER);
  const [historyStep, setHistoryStep] = useState<HistoryStep | null>(null);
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
      historyFilter={historyFilter}
      onHistoryFilter={setHistoryFilter}
      historyStep={historyStep}
      onHistoryStep={setHistoryStep}
    />
  );
}
