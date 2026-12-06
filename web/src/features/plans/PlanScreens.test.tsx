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
import { boardView, taskPlan, taskView } from "@/test/payloads";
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

const P = "/api/v1/projects/:slug";
const WAIT = { timeout: 4_000 };

const plan = taskPlan("billing v2", {
  summary: "Move billing to the new store.",
  approval: "Yes, publish it.",
  tasks: [
    { id: "T-2", key: "store" },
    { id: "T-3", key: "screen" },
  ],
});

const summaries = [
  {
    task: "T-2",
    title: "Add the billing store",
    status: "done",
    blocked: false,
    labels: [],
    areas_conflict: false,
  },
];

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
  daemon.on(`GET ${P}/board`, ok(boardView([])));
  daemon.on(`GET ${P}/tasks/:id`, (call) => ok(taskView(call.params.id ?? "")));
  daemon.on(`GET ${P}/tasks/:id/plan`, (call) =>
    ok({ plan: call.params.id === "T-2" ? plan : null }),
  );
  daemon.on(`GET ${P}/task-plans`, ok({ plans: [plan] }));
  daemon.on(`GET ${P}/tasks`, ok({ tasks: summaries }));
});

afterEach(cleanup);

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
  return router;
}

const side = async () =>
  within(
    await screen.findByRole(
      "complementary",
      { name: "Task details", hidden: true },
      WAIT,
    ),
  );

describe("the plan in the task dialog", () => {
  it("names the plan, its summary and approval, and opens the plan view", async () => {
    const router = renderAt("/p/demo/t/T-2");
    const group = within(
      await (await side()).findByRole(
        "region",
        { name: "Plan", hidden: true },
        WAIT,
      ),
    );
    expect(group.getByText("Move billing to the new store.")).toBeTruthy();
    expect(
      group.getByText('The user approved it: "Yes, publish it."'),
    ).toBeTruthy();
    expect(group.getByText("@main")).toBeTruthy();
    const link = group.getByRole("link", { name: "billing v2", hidden: true });
    expect(link.getAttribute("href")).toBe("/p/demo/plans/billing%20v2");
    await userEvent.click(link);
    expect(
      await screen.findByRole("heading", { name: "Plan billing v2" }, WAIT),
    ).toBeTruthy();
    expect(router.state.location.pathname).toBe("/p/demo/plans/billing v2");
  });

  it("shows nothing for a task without a plan", async () => {
    renderAt("/p/demo/t/T-3");
    const panel = await side();
    await vi.waitFor(() => {
      expect(
        daemon.made("GET /api/v1/projects/demo/tasks/T-3/plan"),
      ).toHaveLength(1);
    });
    expect(
      panel.queryByRole("region", { name: "Plan", hidden: true }),
    ).toBeNull();
    expect(panel.queryByText(/plan/i)).toBeNull();
  });

  it("says that the plan could not load and reads it again on Retry", async () => {
    let calls = 0;
    daemon.on(`GET ${P}/tasks/:id/plan`, () => {
      calls += 1;
      return calls === 1 ? refuse(500, "internal_error") : ok({ plan });
    });
    renderAt("/p/demo/t/T-2");
    const panel = await side();
    const group = within(
      await panel.findByRole(
        "region",
        { name: "Plan", hidden: true },
        {
          timeout: 8_000,
        },
      ),
    );
    await userEvent.click(
      await group.findByRole(
        "button",
        { name: "Retry", hidden: true },
        {
          timeout: 8_000,
        },
      ),
    );
    expect(
      await panel.findByRole(
        "link",
        { name: "billing v2", hidden: true },
        WAIT,
      ),
    ).toBeTruthy();
  });
});

describe("the plan view", () => {
  it("lists the plan's tasks in its order, each a link, an archived one under its key", async () => {
    renderAt("/p/demo/plans/billing%20v2");
    const tasks = await screen.findByRole("region", { name: "Tasks" }, WAIT);
    const rows = within(tasks).getAllByRole("link");
    expect(rows.map((row) => row.getAttribute("href"))).toEqual([
      "/p/demo/t/T-2",
      "/p/demo/t/T-3",
    ]);
    expect(rows[0]?.textContent).toContain("Add the billing store");
    expect(rows[0]?.textContent).toContain("Done");
    expect(rows[1]?.textContent).toContain("screen");
    expect(rows[1]?.textContent).toContain("Archived");
    expect(screen.getByText("Move billing to the new store.")).toBeTruthy();
    expect(
      screen.getByText('The user approved it: "Yes, publish it."'),
    ).toBeTruthy();
  });

  it("leaves out the approval line when the plan has no approval words", async () => {
    daemon.on(
      `GET ${P}/task-plans`,
      ok({ plans: [{ ...plan, approval: "" }] }),
    );
    renderAt("/p/demo/plans/billing%20v2");
    await screen.findByRole("region", { name: "Tasks" }, WAIT);
    expect(screen.getByText(/^Published/)).toBeTruthy();
    expect(screen.queryByText(/The user approved it/)).toBeNull();
  });

  it("shows an empty state for a plan whose tasks are all deleted", async () => {
    daemon.on(`GET ${P}/task-plans`, ok({ plans: [{ ...plan, tasks: [] }] }));
    renderAt("/p/demo/plans/billing%20v2");
    expect(
      await screen.findByRole("region", { name: "No tasks left" }, WAIT),
    ).toBeTruthy();
  });

  it("opens a plan whose name holds a slash", async () => {
    daemon.on(
      `GET ${P}/task-plans`,
      ok({ plans: [{ ...plan, name: "billing/v2" }] }),
    );
    renderAt("/p/demo/plans/billing%2Fv2");
    expect(
      await screen.findByRole("heading", { name: "Plan billing/v2" }, WAIT),
    ).toBeTruthy();
  });

  it("shows the missing state for a name no plan has", async () => {
    renderAt("/p/demo/plans/nope");
    expect(
      await screen.findByRole("region", { name: "Plan nope not found" }, WAIT),
    ).toBeTruthy();
    expect(
      screen.getByRole("link", { name: "Back to board" }).getAttribute("href"),
    ).toBe("/p/demo/board");
  });

  it("shows a failed load with Retry", async () => {
    daemon.on(`GET ${P}/task-plans`, refuse(500, "internal_error"));
    renderAt("/p/demo/plans/nope");
    const alert = await screen.findByRole("alert", {}, { timeout: 8_000 });
    expect(alert.textContent).toContain("The plan could not load.");
    daemon.on(`GET ${P}/task-plans`, ok({ plans: [plan] }));
    await userEvent.click(within(alert).getByRole("button", { name: "Retry" }));
    expect(
      await screen.findByRole("region", { name: "Plan nope not found" }, WAIT),
    ).toBeTruthy();
  });
});
