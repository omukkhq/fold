import type { Query, QueryClient } from "@tanstack/react-query";
import { keys } from "../api/keys";
import { SIGN_IN_PATH, signInHref } from "../features/signin/redirect";

interface Place {
  pathname: string;
  href: string;
}

/**
 * Sends the person to the sign-in screen with the current place as the way back. The cached session is dropped first: it still says authenticated, and the sign-in route would send the person straight back. Once the sign-in screen shows, every read and write of the ended session goes too, so nothing it read stays for the next person; clearing it before the screen changes would let the mounted screen read again and fail again. The person's unsent main drafts stay: they are keyed by the person, a send that got no answer keeps its request key to be retried unchanged after the person signs in again, and the next sign-in drops them unless the same person signs in (`keepOwnDrafts`).
 * On the sign-in screen itself nothing happens.
 */
export async function redirectToSignIn(
  queryClient: QueryClient,
  place: Place,
  navigate: (href: string) => Promise<void>,
): Promise<void> {
  if (place.pathname === SIGN_IN_PATH) {
    return;
  }
  queryClient.removeQueries({ queryKey: keys.session() });
  await navigate(signInHref(place.href));
  queryClient.removeQueries({ predicate: (query) => !isMainDraft(query) });
  queryClient.getMutationCache().clear();
}

/** After a sign-in, drops every other person's main drafts, so the drafts kept across an expired session stay only for the person who wrote them and are never in the page's memory for the next person. */
export function keepOwnDrafts(
  queryClient: QueryClient,
  human: string | null,
): void {
  queryClient.removeQueries({
    predicate: (query) => isMainDraft(query) && query.queryKey[2] !== human,
  });
}

/** The second part of every main draft's key, whatever its project, person and thread. */
const MAIN_DRAFT = keys.mainDraft("", "", null)[1];

function isMainDraft(query: Query): boolean {
  return query.queryKey[1] === MAIN_DRAFT;
}
