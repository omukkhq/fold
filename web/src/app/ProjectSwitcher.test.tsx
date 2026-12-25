// @vitest-environment jsdom
import { QueryClient, QueryClientProvider } from "@tanstack/react-query";
import {
  createMemoryHistory,
  createRootRoute,
  createRouter,
  RouterProvider,
} from "@tanstack/react-router";
import { cleanup, render, screen, waitFor } from "@testing-library/react";
import userEvent from "@testing-library/user-event";
import { afterEach, expect, it, vi } from "vitest";
import { keys } from "@/api/keys";
import { invalidateLive } from "@/live/readLimit";
import { stubFetch } from "@/test/stubFetch";
import { ProjectSwitcher } from "./ProjectSwitcher";

afterEach(() => {
  cleanup();
  vi.unstubAllGlobals();
});

it("reads the projects once while its menu is closed, and again when the menu opens", async () => {
  const project = (name: string) => ({
    slug: name,
    name,
    removed_at: null,
    last_used_at: 1,
  });
  let served = [project("demo")];
  const calls = stubFetch({
    "GET /api/v1/projects": () => ({ body: { projects: served } }),
  });
  const client = new QueryClient();
  const router = createRouter({
    routeTree: createRootRoute({
      component: () => <ProjectSwitcher slug="demo" />,
    }),
    history: createMemoryHistory({ initialEntries: ["/"] }),
  });
  render(
    <QueryClientProvider client={client}>
      <RouterProvider router={router} />
    </QueryClientProvider>,
  );
  const trigger = await screen.findByRole("button", {
    name: "Project demo, switch project",
  });
  await waitFor(() => {
    expect(calls).toHaveLength(1);
    expect(client.isFetching()).toBe(0);
  });
  served = [project("demo"), project("other")];
  invalidateLive(client, { queryKey: keys.projects() });
  await new Promise((resolve) => setTimeout(resolve, 60));
  expect(calls).toHaveLength(1);
  await userEvent.click(trigger);
  expect(
    await screen.findByRole("menuitemradio", { name: "other" }),
  ).toBeTruthy();
  expect(calls).toHaveLength(2);
});
