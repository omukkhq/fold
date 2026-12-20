// @vitest-environment jsdom
import { QueryClient, QueryClientProvider } from "@tanstack/react-query";
import {
  RouterProvider,
  createMemoryHistory,
  createRootRoute,
  createRoute,
  createRouter,
} from "@tanstack/react-router";
import { cleanup, render, screen, within } from "@testing-library/react";
import userEvent from "@testing-library/user-event";
import { afterEach, describe, expect, it, vi } from "vitest";
import { goalCost } from "@/test/cost";
import { errorReply, stubFetch } from "@/test/stubFetch";
import { GoalCostSection } from "./GoalCostSection";

afterEach(() => {
  cleanup();
  vi.unstubAllGlobals();
});

const PATH = "GET /api/v1/projects/demo/goals/G-2/cost";

function show() {
  const queryClient = new QueryClient({
    defaultOptions: { queries: { retry: false } },
  });
  const root = createRootRoute();
  const index = createRoute({
    getParentRoute: () => root,
    path: "/",
    component: () => <GoalCostSection slug="demo" goal="G-2" />,
  });
  const router = createRouter({
    routeTree: root.addChildren([index]),
    history: createMemoryHistory({ initialEntries: ["/"] }),
  });
  render(
    <QueryClientProvider client={queryClient}>
      <RouterProvider router={router} />
    </QueryClientProvider>,
  );
}

describe("GoalCostSection", () => {
  it("shows the goal's total, its parts, its rework and its usage by rework", async () => {
    stubFetch({ [PATH]: { body: goalCost() } });
    show();
    const section = await screen.findByRole("region", { name: "Goal cost" });
    expect(await within(section).findByText("$6.00")).toBeTruthy();
    expect(
      within(section).getByText("Owned $5.50 · Unattributed $0.50"),
    ).toBeTruthy();
    expect(
      within(section).getByText("Rework $1.20 · 20% of the goal"),
    ).toBeTruthy();
    expect(
      within(section).getByRole("link", { name: "T-9" }).getAttribute("href"),
    ).toBe("/p/demo/t/T-9");
    await userEvent.click(within(section).getByText("Usage breakdown"));
    await userEvent.click(
      within(section).getByRole("button", { name: "Rework" }),
    );
    expect(
      within(section).getByText("Reviewer fixes made 2 versions."),
    ).toBeTruthy();
    const rows = within(section).getByRole("list", { name: "Usage by rework" });
    expect(within(rows).getByText("Review · later version")).toBeTruthy();
  });

  it("shows a loading card until the cost arrives", async () => {
    vi.stubGlobal(
      "fetch",
      vi.fn(() => new Promise<Response>(() => undefined)),
    );
    show();
    expect(await screen.findByRole("status", { name: "Loading" })).toBeTruthy();
  });

  it("says when no worker has worked on the goal and when the read fails", async () => {
    stubFetch({ [PATH]: { body: goalCost({ measurements: [] }) } });
    show();
    expect(
      await screen.findByText(
        "No worker that fold runs has worked on this goal yet.",
      ),
    ).toBeTruthy();
    cleanup();
    vi.unstubAllGlobals();
    stubFetch({ [PATH]: errorReply(404, "not_found") });
    show();
    const failure = await screen.findByRole("alert");
    expect(
      within(failure).getByText("Could not load the goal's cost"),
    ).toBeTruthy();
    expect(within(failure).getByText("code: not_found")).toBeTruthy();
    expect(
      within(failure).getByRole("button", { name: "Try again" }),
    ).toBeTruthy();
  });
});
