// @vitest-environment jsdom
import {
  QueryClient,
  QueryClientProvider,
  useQuery,
} from "@tanstack/react-query";
import {
  RouterProvider,
  createMemoryHistory,
  createRootRoute,
  createRouter,
} from "@tanstack/react-router";
import {
  cleanup,
  render,
  screen,
  waitFor,
  within,
} from "@testing-library/react";
import userEvent from "@testing-library/user-event";
import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";
import { keys } from "@/api/keys";
import { taskQuery, type TaskDetail } from "@/api/tasks";
import { daemon, ok, refuse } from "@/test/daemon";
import { taskView } from "@/test/payloads";
import { HumanWork } from "./HumanWork";
import { TaskSide } from "./TaskSide";

vi.mock("@/api/client", async (importOriginal) => {
  const real = await importOriginal<typeof import("@/api/client")>();
  const { daemon: fake } = await import("@/test/daemon");
  return { ...real, api: fake.api };
});

const T = "/api/v1/projects/demo/tasks/T-2";
const WAIT = { timeout: 4_000 };

const claimed = taskView("T-2", {
  status: "in_progress",
  can_send_back: true,
  claims: [
    {
      kind: "implementation",
      holder: "web-worker",
      claimed_at: 1_000,
      renewed_at: 2_000,
      stale: false,
    },
  ],
});
const doneHuman = taskView("T-2", {
  kind: "human",
  status: "done",
  can_reopen: true,
});

/** What the fake daemon answers for the task read. */
let current: TaskDetail;

beforeEach(() => {
  daemon.latency = 30;
  daemon.on(`GET ${T}`, () => ok(current));
});

afterEach(() => {
  cleanup();
  daemon.reset();
});

/** The parts of the task dialog that hold the actions, over the task as the query cache has it. */
function Task() {
  const { data } = useQuery(taskQuery("demo", "T-2"));
  return data ? (
    <div role="dialog" aria-label="Task T-2" tabIndex={-1}>
      <HumanWork slug="demo" task={data} />
      <TaskSide slug="demo" task={data} live={null} now={2_000} />
    </div>
  ) : null;
}

async function mount(task: TaskDetail) {
  current = task;
  const client = new QueryClient({
    defaultOptions: { queries: { retry: false } },
  });
  const root = createRootRoute({ component: Task });
  render(
    <QueryClientProvider client={client}>
      <RouterProvider
        router={createRouter({
          routeTree: root,
          history: createMemoryHistory({ initialEntries: ["/"] }),
        })}
      />
    </QueryClientProvider>,
  );
  const dialog = await screen.findByRole("dialog", { name: "Task T-2" }, WAIT);
  return { client, dialog };
}

async function ask(opener: string, title: string) {
  await userEvent.click(screen.getByRole("button", { name: opener }));
  return screen.findByRole("dialog", { name: title }, WAIT);
}

const confirmClosed = (title: string) =>
  waitFor(() => {
    expect(screen.queryByRole("dialog", { name: title })).toBeNull();
  }, WAIT);

const BACK = "Send T-2 back to To-do?";
const REOPEN = "Reopen T-2?";

describe("Back to To-do", () => {
  it("sits under the claim holder, asks first, stays pending and shows the task read again", async () => {
    daemon.on(`POST ${T}/back-to-todo`, () => {
      current = taskView("T-2", { status: "todo" });
      return ok(current);
    });
    const { dialog } = await mount(claimed);
    const responsible = screen.getByRole("region", { name: "Responsible" });
    expect(
      within(responsible).getByRole("button", { name: "Back to To-do" }),
    ).toBeTruthy();
    const confirm = await ask("Back to To-do", BACK);
    expect(daemon.made(`POST ${T}/back-to-todo`)).toHaveLength(0);
    await userEvent.click(
      within(confirm).getByRole("button", { name: "Send back to To-do" }),
    );
    expect(
      within(confirm)
        .getByRole("button", { name: "Sending back to To-do…" })
        .getAttribute("aria-busy"),
    ).toBe("true");
    // Nothing changes before the daemon answers. The open dialog hides the page behind it from the accessibility tree.
    expect(
      screen.getByRole("region", { name: "Responsible", hidden: true }),
    ).toBeTruthy();
    await confirmClosed(BACK);
    expect(screen.queryByRole("region", { name: "Responsible" })).toBeNull();
    expect(daemon.made(`POST ${T}/back-to-todo`)).toHaveLength(1);
    expect(document.activeElement).toBe(dialog);
  });

  it("sends nothing on Cancel and gives the focus back to its button", async () => {
    await mount(claimed);
    const confirm = await ask("Back to To-do", BACK);
    await userEvent.click(
      within(confirm).getByRole("button", { name: "Cancel" }),
    );
    await confirmClosed(BACK);
    expect(daemon.made(`POST ${T}/back-to-todo`)).toHaveLength(0);
    expect(document.activeElement).toBe(
      screen.getByRole("button", { name: "Back to To-do" }),
    );
  });

  it("keeps a refusal on screen when the claim has left the task, and forgets it on close", async () => {
    daemon.on(`POST ${T}/back-to-todo`, refuse(404, "not_claimed"));
    const { client } = await mount(claimed);
    const confirm = await ask("Back to To-do", BACK);
    // The event stream reads the task again while the dialog is open.
    current = taskView("T-2", { status: "todo" });
    await client.invalidateQueries({ queryKey: keys.task("demo", "T-2") });
    await userEvent.click(
      within(confirm).getByRole("button", { name: "Send back to To-do" }),
    );
    const alert = await within(confirm).findByRole("alert", {}, WAIT);
    expect(alert.textContent).toContain("fold could not send the task back.");
    expect(alert.textContent).toContain("Nobody holds the task now");
    expect(alert.textContent).toContain("code: not_claimed");
    await userEvent.click(
      within(confirm).getByRole("button", { name: "Cancel" }),
    );
    await confirmClosed(BACK);
  });

  it("shows no button while the task view says it cannot be sent back", async () => {
    await mount({ ...claimed, can_send_back: false });
    expect(screen.getByRole("region", { name: "Responsible" })).toBeTruthy();
    expect(screen.queryByRole("button", { name: "Back to To-do" })).toBeNull();
  });
});

describe("Reopen", () => {
  it("sits in the Human task panel, asks first, stays pending and shows the task read again", async () => {
    daemon.on(`POST ${T}/reopen`, () => {
      current = {
        ...doneHuman,
        status: "todo",
        can_mark_done: true,
        can_reopen: false,
      };
      return ok(current);
    });
    await mount(doneHuman);
    const panel = screen.getByRole("region", { name: "Human task" });
    expect(within(panel).getByRole("button", { name: "Reopen" })).toBeTruthy();
    const confirm = await ask("Reopen", REOPEN);
    expect(daemon.made(`POST ${T}/reopen`)).toHaveLength(0);
    await userEvent.click(
      within(confirm).getByRole("button", { name: "Reopen task" }),
    );
    expect(
      within(confirm)
        .getByRole("button", { name: "Reopening task…" })
        .getAttribute("aria-busy"),
    ).toBe("true");
    await confirmClosed(REOPEN);
    expect(screen.queryByRole("button", { name: "Reopen" })).toBeNull();
    expect(screen.getByRole("button", { name: "Mark Done" })).toBeTruthy();
    expect(daemon.made(`POST ${T}/reopen`)).toHaveLength(1);
  });

  it("shows a refusal by its code and clears it for the next try", async () => {
    daemon.on(
      `POST ${T}/reopen`,
      refuse(409, "task_closed", { reason: "done_parent", parent: "T-9" }),
    );
    await mount(doneHuman);
    const confirm = await ask("Reopen", REOPEN);
    await userEvent.click(
      within(confirm).getByRole("button", { name: "Reopen task" }),
    );
    const alert = await within(confirm).findByRole("alert", {}, WAIT);
    expect(alert.textContent).toContain("a checklist item of T-9");
    expect(alert.textContent).toContain("code: task_closed");
    await userEvent.keyboard("{Escape}");
    await confirmClosed(REOPEN);
    const again = await ask("Reopen", REOPEN);
    expect(within(again).queryByRole("alert")).toBeNull();
  });

  it("shows no button while the task view says it cannot be reopened", async () => {
    await mount({ ...doneHuman, can_reopen: false });
    expect(screen.getByRole("region", { name: "Human task" })).toBeTruthy();
    expect(screen.queryByRole("button", { name: "Reopen" })).toBeNull();
  });
});
