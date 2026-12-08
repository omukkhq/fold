import { createFileRoute } from "@tanstack/react-router";
import { ChecksScreen } from "../features/checks/ChecksScreen";
import { parseChecksSearch } from "../features/checks/search";

export const Route = createFileRoute("/p/$slug/checks")({
  validateSearch: parseChecksSearch,
  component: ChecksRoute,
});

function ChecksRoute() {
  const { slug } = Route.useParams();
  const search = Route.useSearch();
  const navigate = Route.useNavigate();
  return (
    <ChecksScreen
      slug={slug}
      search={search}
      onSearch={(next) => {
        void navigate({
          search: parseChecksSearch({ ...next }),
          replace: true,
        });
      }}
    />
  );
}
