import { InfiniteQueryObserver, type QueryClient } from "@tanstack/react-query";
import { goalsQuery } from "@/api/goals";
import { projectHome, type ProjectHome } from "./nav";

/**
 * The home of the project, read through the goal list the Goals screen shows, so its first pages are already cached when Goals opens. Pages are read only until an approved goal shows. A failed read opens the board: the home never waits on goals, and the board is the home of every project.
 */
export async function readProjectHome(
  queryClient: QueryClient,
  slug: string,
): Promise<ProjectHome> {
  const options = goalsQuery(slug);
  try {
    let data = await queryClient.fetchInfiniteQuery({
      ...options,
      staleTime: 0,
      retry: false,
    });
    const observer = new InfiniteQueryObserver(queryClient, {
      ...options,
      retry: false,
    });
    for (;;) {
      const goals = data.pages.flatMap((page) => page.goals);
      if (projectHome(goals) === "goals") return "goals";
      if (data.pages.at(-1)?.next == null) return "board";
      const result = await observer.fetchNextPage({ throwOnError: true });
      if (!result.data) return "board";
      data = result.data;
    }
  } catch {
    return "board";
  }
}
