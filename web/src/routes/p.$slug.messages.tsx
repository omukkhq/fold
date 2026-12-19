import { createFileRoute } from "@tanstack/react-router";
import { messagesQuery, workersQuery } from "../api/queries";
import {
  MessagesPending,
  MessagesScreen,
} from "../features/messages/MessagesScreen";
import { normalizeSearch } from "../features/messages/search";

export const Route = createFileRoute("/p/$slug/messages")({
  validateSearch: normalizeSearch,
  loader: async ({ context, params }) => {
    // Whether fold supervises main decides which chat opens first, so it is read before the first render; a failed read leaves the choice to main's own status and never holds Messages back.
    await Promise.all([
      context.queryClient.query({
        ...messagesQuery(params.slug),
        staleTime: "static",
      }),
      context.queryClient
        .query({ ...workersQuery(params.slug), staleTime: "static" })
        .catch(() => undefined),
    ]);
  },
  pendingComponent: MessagesPending,
  component: MessagesRoute,
});

function MessagesRoute() {
  const { slug } = Route.useParams();
  const search = Route.useSearch();
  return <MessagesScreen slug={slug} search={search} />;
}
