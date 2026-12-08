// @vitest-environment jsdom
import { QueryClientProvider } from "@tanstack/react-query";
import { RouterProvider, createMemoryHistory } from "@tanstack/react-router";
import {
  act,
  cleanup,
  fireEvent,
  render,
  screen,
  within,
} from "@testing-library/react";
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
import { applyEvent } from "@/live/apply";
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
  return { router, queryClient };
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

  it("names the proposal, version and task of a run, or its batch, with links in the header", async () => {
    daemon.on("GET /api/v1/projects/:slug/check-runs/:id", (call) =>
      ok(
        call.params.id === "cr-9"
          ? checkRun(9, {
              stage: "integration",
              purpose: "integrate",
              proposal: "P-358",
              version: 1,
              task: "T-367",
            })
          : checkRun(10, {
              stage: "integration",
              purpose: "integrate",
              proposal: "P-360",
              version: 2,
              task: "T-368",
              batch: "rb-2",
            }),
      ),
    );
    renderAt("/p/demo/runs/cr-9");
    const header = await screen.findByText(/^Checks/, { selector: "p" }, WAIT);
    expect(header.textContent).toBe("Checks P-358 v1 · T-367");
    expect(
      within(header).getByRole("link", { name: "P-358" }).getAttribute("href"),
    ).toBe("/p/demo/proposals/P-358");
    expect(
      within(header).getByRole("link", { name: "T-367" }).getAttribute("href"),
    ).toBe("/p/demo/t/T-367");
    cleanup();

    renderAt("/p/demo/runs/cr-10");
    const batch = await screen.findByText(/^Checks/, { selector: "p" }, WAIT);
    expect(batch.textContent).toBe("Checks batch rb-2");
    expect(
      within(batch).getByRole("link", { name: "rb-2" }).getAttribute("href"),
    ).toBe("/p/demo/batches/rb-2");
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

describe("the check run screen of a run in progress", () => {
  const RUN = "GET /api/v1/projects/demo/check-runs/cr-5";

  /** A running run whose output the test sets, with its log box sized so that "scrolled up" means something. */
  async function openRunning() {
    let output = "one\n";
    let held: Promise<void> | null = null;
    daemon.on("GET /api/v1/projects/:slug/check-runs/:id", async () => {
      if (held) await held;
      return ok(
        checkRun(5, {
          state: "running",
          finished_at: null,
          results: [checkResult("setup")],
          running: {
            name: "web",
            position: 1,
            setup: false,
            log: output,
            log_bytes: output.length,
          },
        }),
      );
    });
    const { queryClient } = renderAt("/p/demo/runs/cr-5");
    const log = await screen.findByRole("region", { name: "Log of web" }, WAIT);
    const box = await within(log).findByLabelText("Output of web so far");
    let top = 0;
    Object.defineProperties(box, {
      scrollHeight: { configurable: true, value: 1_000 },
      clientHeight: { configurable: true, value: 200 },
      scrollTop: {
        configurable: true,
        get: () => top,
        set: (value: number) => {
          top = value;
        },
      },
    });
    return {
      box,
      log,
      queryClient,
      top: () => top,
      scrollTo: (value: number) => {
        top = value;
        fireEvent.scroll(box);
      },
      write(next: string) {
        output = next;
      },
      /** Holds every later read until the returned call answers it. */
      hold() {
        let answer = () => {};
        held = new Promise<void>((resolve) => {
          answer = resolve;
        });
        return () => {
          held = null;
          answer();
        };
      },
      frame() {
        act(() => {
          applyEvent(queryClient, "demo", {
            kind: "checks_output",
            run: "cr-5",
            position: 1,
            name: "web",
            setup: false,
            log_bytes: output.length,
            running: true,
          });
        });
      },
    };
  }

  it("reads the run again after a checks_output frame and follows the newest line", async () => {
    const run = await openRunning();
    expect(within(run.box).getByText("one")).toBeTruthy();
    run.write("one\ntwo\n");
    run.frame();
    expect(await within(run.box).findByText("two")).toBeTruthy();
    expect(run.top()).toBe(1_000);
  });

  it("stops following when the reader scrolls up, reads on Refresh only, and follows again with the toggle", async () => {
    const user = userEvent.setup();
    const run = await openRunning();
    const toggle = within(run.log).getByRole("button", {
      name: "Following the end",
    });
    expect(toggle.getAttribute("aria-pressed")).toBe("true");
    run.scrollTo(100);
    expect(toggle.getAttribute("aria-pressed")).toBe("false");
    const reads = daemon.made(RUN).length;
    run.write("one\ntwo\nthree\n");
    run.frame();
    expect(daemon.made(RUN)).toHaveLength(reads);
    expect(within(run.box).queryByText("three")).toBeNull();
    const answer = run.hold();
    await user.click(within(run.log).getByRole("button", { name: "Refresh" }));
    const reading = await within(run.log).findByRole("button", {
      name: "Reading…",
    });
    expect(reading.getAttribute("aria-busy")).toBe("true");
    expect(within(run.box).queryByText("three")).toBeNull();
    answer();
    expect(await within(run.box).findByText("three")).toBeTruthy();
    expect(
      await within(run.log).findByRole("button", { name: "Refresh" }),
    ).toBeTruthy();
    expect(run.top()).toBe(100);
    await user.click(toggle);
    expect(toggle.getAttribute("aria-pressed")).toBe("true");
    expect(run.top()).toBe(1_000);
  });

  it("reads nothing for output while the tab is hidden and once when it is shown again", async () => {
    const run = await openRunning();
    const shown = vi.spyOn(document, "visibilityState", "get");
    shown.mockReturnValue("hidden");
    document.dispatchEvent(new Event("visibilitychange"));
    const reads = daemon.made(RUN).length;
    run.write("one\ntwo\n");
    run.frame();
    expect(daemon.made(RUN)).toHaveLength(reads);
    shown.mockReturnValue("visible");
    document.dispatchEvent(new Event("visibilitychange"));
    expect(await within(run.box).findByText("two")).toBeTruthy();
    shown.mockRestore();
  });
});
