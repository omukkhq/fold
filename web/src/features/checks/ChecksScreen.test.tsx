// @vitest-environment jsdom
import { QueryClientProvider } from "@tanstack/react-query";
import { RouterProvider, createMemoryHistory } from "@tanstack/react-router";
import { act, cleanup, render, screen, within } from "@testing-library/react";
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
import type { ListedCheckRun, QueuedCheckRun } from "@/api/checkRuns";
import { createQueryClient } from "@/app/queryClient";
import { createAppRouter } from "@/app/router";
import { applyEvent } from "@/live/apply";
import { isEventEnvelope, type EventEnvelope } from "@/live/envelope";
import { listedRun, queuedRun } from "@/test/checkRuns";
import { daemon, ok, refuse, type Call } from "@/test/daemon";
import { checkRun } from "@/test/proposals";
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
const LIST = "GET /api/v1/projects/:slug/check-runs";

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

function query(call: Call): URLSearchParams {
  return new URLSearchParams(call.path.split("?")[1] ?? "");
}

function page(
  runs: ListedCheckRun[],
  queued: QueuedCheckRun[] = [],
  next: string | null = null,
) {
  return ok({ runs, queued, next_before: next });
}

function listCalls(): URLSearchParams[] {
  return daemon.calls
    .filter((c) => c.method === "GET" && /\/check-runs(\?|$)/.test(c.path))
    .map(query);
}

/** A stored event, through the guard every frame of the stream passes. */
function stored(type: string, data: Record<string, unknown>): EventEnvelope {
  const frame: unknown = {
    kind: "event",
    seq: 1,
    type,
    actor: "fold",
    task: null,
    proposal: null,
    workspace: null,
    revision: null,
    data,
    created_at: 1_760_000_000_000,
  };
  if (!isEventEnvelope(frame)) {
    throw new Error(`not a frame: ${type}`);
  }
  return frame;
}

const direct = listedRun(5, {
  stage: "integration",
  purpose: "integrate_direct",
  state: "failed",
  reason: "check_failed",
  failed_checks: ["unit"],
  title: "Fix the board",
  started_by: "main",
  task: null,
  task_title: null,
  changeset: "C-824",
  base: "r374",
});

describe("the Checks screen", () => {
  it("finds the integration run of a change by its id, and the row opens its log", async () => {
    daemon.on(LIST, (call) =>
      query(call).get("changeset") === "C-824"
        ? page([direct])
        : page([listedRun(6)]),
    );
    daemon.on(
      "GET /api/v1/projects/:slug/check-runs/:id",
      ok(
        checkRun(5, {
          stage: "integration",
          purpose: "integrate_direct",
          task: null,
          changeset: "C-824",
        }),
      ),
    );
    const user = userEvent.setup();
    const { router } = renderAt("/p/demo/checks");
    await screen.findByText("Add the Checks tab", {}, WAIT);
    await user.type(screen.getByLabelText("Find runs by id"), "C-824{Enter}");
    const runs = await screen.findByRole("list", { name: "Check runs" }, WAIT);
    await within(runs).findByText("Fix the board", {}, WAIT);
    expect(router.state.location.search).toEqual({ changeset: "C-824" });
    expect(listCalls().at(-1)?.get("changeset")).toBe("C-824");
    expect(
      within(runs).getByText("Failed: unit · a required check failed"),
    ).toBeTruthy();
    expect(within(runs).getByRole("link", { name: "C-824" })).toBeTruthy();
    expect(
      screen.getByRole("button", { name: "Remove the filter C-824" }),
    ).toBeTruthy();

    await user.click(within(runs).getByRole("link", { name: "Fix the board" }));
    await screen.findByRole("heading", { name: /Check run/ }, WAIT);
    expect(router.state.location.pathname).toBe("/p/demo/runs/cr-5");
    const header = screen.getByText(/^Checks/, { selector: "p" });
    expect(
      within(header).getByRole("link", { name: "C-824" }).getAttribute("href"),
    ).toBe("/p/demo/diff?to=C-824");
    expect(
      screen.getByRole("link", { name: "Checks" }).getAttribute("aria-current"),
    ).toBe("page");
  });

  it("opens the page of a run id and says when the text names no id it takes", async () => {
    daemon.on(LIST, page([listedRun(6)]));
    daemon.on(
      "GET /api/v1/projects/:slug/check-runs/:id",
      refuse(404, "check_run_not_found"),
    );
    const user = userEvent.setup();
    const { router } = renderAt("/p/demo/checks");
    await screen.findByText("Add the Checks tab", {}, WAIT);
    const box = screen.getByLabelText("Find runs by id");
    await user.type(box, "build{Enter}");
    expect(
      screen.getByText(
        "Type a run, task, proposal, change, batch or revision id.",
      ),
    ).toBeTruthy();
    await user.clear(box);
    await user.type(box, "cr-12{Enter}");
    await vi.waitFor(() => {
      expect(router.state.location.pathname).toBe("/p/demo/runs/cr-12");
    }, WAIT);
  });

  it("shows the queued integrations above the runs on the first page only, and loads more runs with the cursor", async () => {
    daemon.on(LIST, (call) =>
      query(call).get("before") === "cr-6"
        ? page(
            [listedRun(4, { title: "An older run" })],
            [queuedRun({ proposal: "P-99" })],
          )
        : page(
            [listedRun(6)],
            [
              queuedRun({
                queue: "direct",
                changeset: "C-825",
                proposal: null,
                task: null,
                title: "Rename a file",
                started_by: "main",
                wait: "behind_run",
                behind_run: "cr-6",
              }),
              queuedRun({ position: 2, wait: "behind_queue", ahead: "P-2" }),
            ],
            "cr-6",
          ),
    );
    const user = userEvent.setup();
    renderAt("/p/demo/checks");
    const waiting = await screen.findByRole(
      "region",
      { name: "Waiting for a run" },
      WAIT,
    );
    expect(within(waiting).getByText("Rename a file")).toBeTruthy();
    expect(
      within(waiting).getByText(/1st in the direct change queue/),
    ).toBeTruthy();
    expect(within(waiting).getByRole("link", { name: "cr-6" })).toBeTruthy();
    expect(
      within(waiting).getByText(/2nd in the automatic integration queue/),
    ).toBeTruthy();
    expect(within(waiting).getByRole("link", { name: "P-2" })).toBeTruthy();

    await user.click(screen.getByRole("button", { name: "Load more" }));
    await screen.findByText("An older run", {}, WAIT);
    expect(listCalls().map((q) => q.get("before"))).toEqual([null, "cr-6"]);
    expect(within(waiting).queryByRole("link", { name: "P-99" })).toBeNull();
    expect(screen.queryByRole("button", { name: "Load more" })).toBeNull();
  });

  it("adds a new run and changes a finished one from the stored events, with no reload", async () => {
    let runs = [listedRun(6, { title: "First run" })];
    daemon.on(LIST, () => page(runs));
    const { queryClient } = renderAt("/p/demo/checks");
    const list = await screen.findByRole("list", { name: "Check runs" }, WAIT);
    await within(list).findByText("First run", {}, WAIT);

    runs = [
      listedRun(7, { title: "New run", state: "running", finished_at: null }),
      ...runs,
    ];
    act(() => {
      applyEvent(
        queryClient,
        "demo",
        stored("checks.started", { run: "cr-7", stage: "proposal" }),
      );
    });
    await within(list).findByText("New run", {}, WAIT);
    const row = () => list.querySelector('[data-run="cr-7"]');
    expect(row()?.querySelector('[aria-label="running"]')).toBeTruthy();

    runs = [
      listedRun(7, {
        title: "New run",
        state: "failed",
        reason: "check_failed",
        failed_checks: ["lint"],
      }),
      ...runs.slice(1),
    ];
    act(() => {
      applyEvent(
        queryClient,
        "demo",
        stored("checks.finished", { run: "cr-7", stage: "proposal" }),
      );
    });
    await within(list).findByText(
      "Failed: lint · a required check failed",
      {},
      WAIT,
    );
    expect(row()?.querySelector('[aria-label="failed"]')).toBeTruthy();
  });

  it("filters by state from the menu and by actor and base from a row, all in the address", async () => {
    daemon.on(
      LIST,
      page([listedRun(6, { started_by: "web-worker-51", base: "r7" })]),
    );
    const user = userEvent.setup();
    const { router } = renderAt("/p/demo/checks");
    await screen.findByText("Add the Checks tab", {}, WAIT);

    await user.click(screen.getByRole("button", { name: /Filter/ }));
    await user.click(
      await screen.findByRole("menuitemradio", { name: "Failed" }),
    );
    await user.keyboard("{Escape}");
    await user.click(
      screen.getByRole("button", {
        name: "Show only runs started by web-worker-51",
      }),
    );
    await user.click(
      screen.getByRole("button", { name: "Show only runs on base r7" }),
    );
    await vi.waitFor(() => {
      expect(router.state.location.search).toEqual({
        state: "failed",
        base: "r7",
        actor: "web-worker-51",
      });
    }, WAIT);
    await vi.waitFor(() => {
      const last = listCalls().at(-1);
      expect(last?.get("state")).toBe("failed");
      expect(last?.get("actor")).toBe("web-worker-51");
      expect(last?.get("base")).toBe("r7");
    }, WAIT);

    await user.click(
      screen.getByRole("button", { name: "Remove the filter Failed" }),
    );
    await vi.waitFor(() => {
      expect(router.state.location.search).toEqual({
        base: "r7",
        actor: "web-worker-51",
      });
    }, WAIT);
  });

  it("shows the empty state, the narrowed empty state and the error state", async () => {
    daemon.on(LIST, page([]));
    const first = renderAt("/p/demo/checks");
    await screen.findByRole("heading", { name: "No check runs yet" }, WAIT);
    cleanup();
    first.queryClient.clear();

    renderAt("/p/demo/checks?state=failed");
    await screen.findByRole("heading", { name: "No run matches" }, WAIT);
    cleanup();

    let fail = true;
    daemon.on(LIST, () =>
      fail ? refuse(500, "internal") : page([listedRun(6)]),
    );
    const user = userEvent.setup();
    renderAt("/p/demo/checks");
    await screen.findByText("The check runs could not load.", {}, WAIT);
    fail = false;
    await user.click(screen.getByRole("button", { name: "Retry" }));
    await screen.findByText("Add the Checks tab", {}, WAIT);
  });
});
