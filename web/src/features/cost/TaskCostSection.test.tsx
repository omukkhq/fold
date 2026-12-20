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
import { afterEach, describe, expect, it, vi } from "vitest";
import { errorReply, stubFetch } from "@/test/stubFetch";
import { taskCost, tokens } from "@/test/cost";
import { TaskCostSection } from "./TaskCostSection";

afterEach(() => {
  cleanup();
  vi.unstubAllGlobals();
});

function show() {
  const queryClient = new QueryClient({
    defaultOptions: { queries: { retry: false } },
  });
  const root = createRootRoute();
  const index = createRoute({
    getParentRoute: () => root,
    path: "/",
    component: () => <TaskCostSection slug="demo" task="T-12" />,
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

describe("TaskCostSection", () => {
  it("shows the total, the build and review parts and each worker", async () => {
    stubFetch({
      "GET /api/v1/projects/demo/cost/tasks/T-12": { body: taskCost() },
    });
    show();
    const section = await screen.findByRole("region", { name: "Cost" });
    expect(await within(section).findByText("$5.00")).toBeTruthy();
    expect(within(section).getByText("Build $4.00")).toBeTruthy();
    expect(
      within(section).getByText(
        "1.0M tokens · 800.0k from the cache · 80.0k output",
      ),
    ).toBeTruthy();
    expect(within(section).getByText("800.0k tokens")).toBeTruthy();
    expect(within(section).getByText("Review $1.00")).toBeTruthy();
    expect(
      within(section).getByText(
        "reviewer · unknown model · 6 turns · reviewed P-3, P-4",
      ),
    ).toBeTruthy();
    expect(
      within(section)
        .getByRole("link", { name: "Project cost" })
        .getAttribute("href"),
    ).toBe("/p/demo/agents?tab=cost");
  });

  it("shows a partial task without inventing a free review or token counts", async () => {
    const view = taskCost();
    const missing = { cost_micro_usd: 0, tokens: tokens(0) };
    stubFetch({
      "GET /api/v1/projects/demo/cost/tasks/T-12": {
        body: taskCost({
          total_micro_usd: 4_000_000,
          review_micro_usd: 0,
          tokens: tokens(800_000),
          workers: view.workers.map((worker) =>
            worker.part === "review" ? { ...worker, ...missing } : worker,
          ),
          measurements: view.measurements.map((entry) =>
            entry.phase === "review"
              ? {
                  ...entry,
                  cost_micro_usd: null,
                  cost_reports: 0,
                  token_reports: 0,
                  tokens: missing.tokens,
                }
              : entry,
          ),
        }),
      },
    });
    show();
    expect(await screen.findByText("$4.00 (partial)")).toBeTruthy();
    expect(screen.getByText("Review Unavailable")).toBeTruthy();
    expect(screen.getByText("Tokens unavailable")).toBeTruthy();
    expect(screen.queryByText("$0.00")).toBeNull();
  });

  it("says when no worker worked on the task or the read failed", async () => {
    stubFetch({
      "GET /api/v1/projects/demo/cost/tasks/T-12": {
        body: taskCost({ workers: [], measurements: [], total_micro_usd: 0 }),
      },
    });
    show();
    expect(await screen.findByText(/No worker that fold runs/)).toBeTruthy();
    cleanup();
    stubFetch({
      "GET /api/v1/projects/demo/cost/tasks/T-12": errorReply(
        404,
        "task_not_found",
      ),
    });
    show();
    expect(
      await screen.findByText(/could not read the task's cost/),
    ).toBeTruthy();
  });
});
