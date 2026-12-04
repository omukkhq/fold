// @vitest-environment jsdom
import { QueryClientProvider } from "@tanstack/react-query";
import { RouterProvider, createMemoryHistory } from "@tanstack/react-router";
import { cleanup, render, screen, within } from "@testing-library/react";
import userEvent from "@testing-library/user-event";
import {
  afterEach,
  beforeAll,
  beforeEach,
  describe,
  expect,
  it,
  vi,
} from "vitest";
import { createQueryClient } from "@/app/queryClient";
import { createAppRouter } from "@/app/router";
import { daemon, ok, refuse } from "@/test/daemon";
import { checkResult, checkRun } from "@/test/proposals";
import { ThemeProvider } from "@/theme/ThemeProvider";

vi.mock("@/api/client", async (importOriginal) => {
  const real = await importOriginal<typeof import("@/api/client")>();
  const { daemon: fake } = await import("@/test/daemon");
  return { ...real, api: fake.api };
});

vi.mock("@/api/events", async (importOriginal) => {
  const real = await importOriginal<typeof import("@/api/events")>();
  return {
    ...real,
    openEventStream: () => (_lastSeq: number | null, signal: AbortSignal) =>
      Promise.resolve({
        async *[Symbol.asyncIterator]() {
          await new Promise((resolve) => {
            signal.addEventListener("abort", resolve);
          });
          yield* [];
        },
      }),
  };
});

const WAIT = { timeout: 4_000 };

beforeAll(() => {
  globalThis.ResizeObserver = class {
    observe() {}
    unobserve() {}
    disconnect() {}
  };
  Element.prototype.scrollTo = () => {};
  window.scrollTo = () => {};
});

beforeEach(() => {
  daemon.reset();
  daemon.shell(["demo"]);
});

afterEach(() => {
  cleanup();
});

function renderAt(path: string) {
  const queryClient = createQueryClient();
  const router = createAppRouter(queryClient);
  router.update({
    history: createMemoryHistory({ initialEntries: [path] }),
    context: { queryClient },
  });
  render(
    <ThemeProvider>
      <QueryClientProvider client={queryClient}>
        <RouterProvider router={router} />
      </QueryClientProvider>
    </ThemeProvider>,
  );
  return { router };
}

const direct = checkRun(5, {
  stage: "integration",
  purpose: "integrate_direct",
  state: "failed",
  reason: "check_failed",
  results: [
    checkResult("unit", {
      outcome: "failed",
      exit_code: 1,
      log: "step one\nassertion failed\n",
    }),
    checkResult("lint"),
  ],
});

describe("the check run screen", () => {
  it("shows a stored run of a direct change with its commands and opens the failed one", async () => {
    daemon.on("GET /api/v1/projects/:slug/check-runs/:id", (call) =>
      call.params.id === "cr-5"
        ? ok(direct)
        : refuse(404, "check_run_not_found"),
    );
    const user = userEvent.setup();
    const { router } = renderAt("/p/demo/runs/cr-5");
    const runs = await screen.findByRole(
      "navigation",
      { name: "Check runs" },
      WAIT,
    );
    expect(
      within(runs).getByText("direct change integration checks on r7"),
    ).toBeTruthy();
    expect(
      screen.getByRole("heading", { level: 1, name: "Check run cr-5" }),
    ).toBeTruthy();
    const log = await screen.findByRole("region", { name: "Log of unit" });
    expect(log.textContent).toContain("run cr-5, base r7");
    expect(await within(log).findByText("assertion failed")).toBeTruthy();
    await user.click(within(runs).getByRole("link", { name: /lint/ }));
    expect(router.state.location.search).toEqual({ step: "lint" });
    expect(
      await screen.findByRole("region", { name: "Log of lint" }),
    ).toBeTruthy();
  });

  it("shows a proposal run without a version it cannot know", async () => {
    daemon.on(
      "GET /api/v1/projects/:slug/check-runs/:id",
      ok(checkRun(8, { base: "r7" })),
    );
    renderAt("/p/demo/runs/cr-8");
    const runs = await screen.findByRole(
      "navigation",
      { name: "Check runs" },
      WAIT,
    );
    expect(within(runs).getByText("proposal checks")).toBeTruthy();
    const log = await screen.findByRole("region", { name: "Log of test" });
    expect(log.textContent).toContain("run cr-8, base r7");
    expect(document.body.textContent).not.toContain("v0");
  });

  it("names a check run the project lacks and leads back to the board", async () => {
    daemon.on(
      "GET /api/v1/projects/:slug/check-runs/:id",
      refuse(404, "check_run_not_found"),
    );
    renderAt("/p/demo/runs/cr-99");
    expect(
      await screen.findByText("Check run cr-99 not found", {}, WAIT),
    ).toBeTruthy();
    expect(
      screen.getByRole("link", { name: "Back to board" }).getAttribute("href"),
    ).toBe("/p/demo/board");
  });

  it("names a malformed id as missing without reading a run", async () => {
    renderAt("/p/demo/runs/run-1");
    expect(
      await screen.findByText("Check run run-1 not found", {}, WAIT),
    ).toBeTruthy();
    expect(daemon.made("GET /api/v1/projects/demo/check-runs/run-1")).toEqual(
      [],
    );
  });

  it("shows a failure that is not a missing run with its code and reads again on retry", async () => {
    daemon.on(
      "GET /api/v1/projects/:slug/check-runs/:id",
      refuse(500, "internal"),
    );
    const user = userEvent.setup();
    renderAt("/p/demo/runs/cr-5");
    expect(
      await screen.findByText("The check run could not load.", {}, WAIT),
    ).toBeTruthy();
    expect(screen.getByText("code: internal")).toBeTruthy();
    daemon.on("GET /api/v1/projects/:slug/check-runs/:id", ok(direct));
    await user.click(screen.getByRole("button", { name: "Retry" }));
    expect(
      await screen.findByRole("navigation", { name: "Check runs" }, WAIT),
    ).toBeTruthy();
  });
});
