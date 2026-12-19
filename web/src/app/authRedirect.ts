import type { QueryClient } from "@tanstack/react-query";
import { keys } from "../api/keys";
import { SIGN_IN_PATH, signInHref } from "../features/signin/redirect";

interface Place {
  pathname: string;
  href: string;
}

/**
 * Sends the person to the sign-in screen with the current place as the way back. The cached session is dropped first: it still says authenticated, and the sign-in route would send the person straight back. Once the sign-in screen shows, the rest of the cache goes too, so nothing read under the ended session stays for the next person; clearing it before the screen changes would let the mounted screen read again and fail again.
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
  queryClient.clear();
}
