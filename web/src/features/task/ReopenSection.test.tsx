// @vitest-environment jsdom
import { QueryClient, QueryClientProvider } from "@tanstack/react-query";
import {
  cleanup,
  render,
  screen,
  waitFor,
  within,
} from "@testing-library/react";
import userEvent from "@testing-library/user-event";
import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";
import type { TaskDetail } from "@/api/tasks";
import { daemon, ok, refuse } from "@/test/daemon";
import { taskView } from "@/test/payloads";
import { ReopenSection } from "./ReopenSection";

vi.mock("@/api/client", async (importOriginal) => {
  const real = await importOriginal<typeof import("@/api/client")>();
  const { daemon: fake } = await import("@/test/daemon");
  return { ...real, api: fake.api };
});

const REOPEN = "POST /api/v1/projects/demo/tasks/T-2/reopen";
const WAIT = { timeout: 4_000 };
const TITLE = "Reopen T-2?";

const done = taskView("T-2", {
  status: "done",
  can_reopen: true,
  description: "Scope\n\n**Decisions**\n- 2026-12-01: x. By: a. Source: b.",
});

beforeEach(() => {
  daemon.latency = 30;
});

afterEach(() => {
  cleanup();
  daemon.reset();
});

function mount(task: TaskDetail) {
  render(
    <QueryClientProvider client={new QueryClient()}>
      <ReopenSection slug="demo" task={task} now={100_000} />
    </QueryClientProvider>,
  );
}

async function open() {
  await userEvent.click(screen.getByRole("button", { name: "Reopen" }));
  return screen.findByRole("dialog", { name: TITLE }, WAIT);
}

async function fill(dialog: HTMLElement) {
  await userEvent.type(within(dialog).getByLabelText("Defect"), "Wrong sort");
  await userEvent.type(
    within(dialog).getByLabelText("How it was found"),
    "Review",
  );
  await userEvent.type(within(dialog).getByLabelText("Evidence"), "test fails");
}

describe("the reopen of a Done code task", () => {
  it("opens the form with the current description and sends the four texts while it shows a pending state", async () => {
    daemon.on(REOPEN, ok(taskView("T-2")));
    mount(done);
    const dialog = await open();
    const description =
      within(dialog).getByLabelText<HTMLTextAreaElement>("Description");
    expect(description.value).toBe(done.description);
    await fill(dialog);
    await userEvent.type(description, "\n- 2026-12-11: y. By: u. Source: m.");
    await userEvent.click(
      within(dialog).getByRole("button", { name: "Reopen task" }),
    );
    expect(
      within(dialog)
        .getByRole("button", { name: "Reopening task…" })
        .getAttribute("aria-busy"),
    ).toBe("true");
    await waitFor(() => {
      expect(screen.queryByRole("dialog", { name: TITLE })).toBeNull();
    }, WAIT);
    expect(daemon.made(REOPEN)).toEqual([
      expect.objectContaining({
        body: {
          defect: "Wrong sort",
          how_found: "Review",
          evidence: "test fails",
          description: `${done.description}\n- 2026-12-11: y. By: u. Source: m.`,
        },
      }),
    ]);
  });

  it("prefills the description the task has when the form opens", async () => {
    const client = new QueryClient();
    const view = (task: TaskDetail) => (
      <QueryClientProvider client={client}>
        <ReopenSection slug="demo" task={task} now={100_000} />
      </QueryClientProvider>
    );
    const { rerender } = render(
      view({ ...done, status: "review", can_reopen: false }),
    );
    rerender(view({ ...done, description: "Corrected scope" }));
    const dialog = await open();
    expect(
      within(dialog).getByLabelText<HTMLTextAreaElement>("Description").value,
    ).toBe("Corrected scope");
    await userEvent.click(
      within(dialog).getByRole("button", { name: "Cancel" }),
    );
    await waitFor(() => {
      expect(screen.queryByRole("dialog", { name: TITLE })).toBeNull();
    }, WAIT);
    rerender(view({ ...done, description: "Edited again" }));
    const again = await open();
    expect(
      within(again).getByLabelText<HTMLTextAreaElement>("Description").value,
    ).toBe("Edited again");
  });

  it("sends nothing and names each empty field", async () => {
    mount(done);
    const dialog = await open();
    await userEvent.click(
      within(dialog).getByRole("button", { name: "Reopen task" }),
    );
    expect(
      await within(dialog).findByText(
        "Say what was wrong with the integrated work.",
      ),
    ).toBeTruthy();
    expect(
      within(dialog).getByText("Say how the defect was found."),
    ).toBeTruthy();
    expect(daemon.made(REOPEN)).toHaveLength(0);
  });

  it("marks the field that the daemon names", async () => {
    daemon.on(REOPEN, refuse(400, "task_reopen_decision_missing"));
    mount(done);
    const dialog = await open();
    await fill(dialog);
    await userEvent.click(
      within(dialog).getByRole("button", { name: "Reopen task" }),
    );
    expect(
      await within(dialog).findByText(
        "Add a new line under Decisions with its date, By and Source.",
        {},
        WAIT,
      ),
    ).toBeTruthy();
    expect(
      within(dialog).getByLabelText("Description").getAttribute("aria-invalid"),
    ).toBe("true");
  });

  it("shows a refusal that no field owns in the dialog", async () => {
    daemon.on(
      REOPEN,
      refuse(409, "task_closed", { reason: "completed_by_children" }),
    );
    mount(done);
    const dialog = await open();
    await fill(dialog);
    await userEvent.click(
      within(dialog).getByRole("button", { name: "Reopen task" }),
    );
    const alert = await within(dialog).findByRole("alert", {}, WAIT);
    expect(alert.textContent).toContain("fold keeps it Done");
  });

  it("closes on Cancel without a write", async () => {
    mount(done);
    const dialog = await open();
    await userEvent.click(
      within(dialog).getByRole("button", { name: "Cancel" }),
    );
    await waitFor(() => {
      expect(screen.queryByRole("dialog", { name: TITLE })).toBeNull();
    }, WAIT);
    expect(daemon.made(REOPEN)).toHaveLength(0);
  });

  it("offers no form while the task view says it cannot be reopened or a person does the task", () => {
    mount({ ...done, can_reopen: false });
    expect(screen.queryByRole("button", { name: "Reopen" })).toBeNull();
    cleanup();
    mount({ ...done, kind: "human" });
    expect(screen.queryByRole("button", { name: "Reopen" })).toBeNull();
  });
});

describe("the list of reopens", () => {
  it("shows the reason of a code-task reopen and only who and when of a human-task reopen", () => {
    mount({
      ...done,
      can_reopen: false,
      reopens: [
        {
          at: 40_000,
          by: "human:rafeed",
          defect: "Wrong sort",
          how_found: "Review",
          evidence: "test fails",
        },
        {
          at: 10_000,
          by: "main",
          defect: null,
          how_found: null,
          evidence: null,
        },
      ],
    });
    const list = screen.getByRole("region", { name: "Reopens" });
    expect(within(list).getAllByRole("listitem")).toHaveLength(2);
    expect(within(list).getByText("Wrong sort")).toBeTruthy();
    expect(within(list).getByText("Evidence")).toBeTruthy();
    expect(within(list).getAllByText("Defect")).toHaveLength(1);
  });

  it("shows nothing for a task never reopened", () => {
    mount({ ...done, can_reopen: false });
    expect(screen.queryByRole("region", { name: "Reopens" })).toBeNull();
  });
});
