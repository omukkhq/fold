import { createFileRoute, redirect } from "@tanstack/react-router";
import { readProjectHome } from "./home";

/** The bare project address opens the project's home; every other address of the project opens its own screen. */
export const Route = createFileRoute("/p/$slug/")({
  loader: async ({ context, params }) => {
    const home = await readProjectHome(context.queryClient, params.slug);
    if (home === "goals") {
      redirect({
        to: "/p/$slug/goals",
        params,
        replace: true,
        throw: true,
      });
    }
    redirect({ to: "/p/$slug/board", params, replace: true, throw: true });
  },
});
