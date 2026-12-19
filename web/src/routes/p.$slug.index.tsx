import { createFileRoute, redirect } from "@tanstack/react-router";
import { readProjectHome } from "./home";

/** The bare project address opens the project's home; every other address of the project opens its own screen. */
export const Route = createFileRoute("/p/$slug/")({
  loader: async ({ params }) => {
    const home = await readProjectHome(params.slug);
    if (home === "goals") {
      redirect({
        to: "/p/$slug/goals",
        params,
        search: { filter: undefined },
        replace: true,
        throw: true,
      });
    }
    redirect({ to: "/p/$slug/board", params, replace: true, throw: true });
  },
});
