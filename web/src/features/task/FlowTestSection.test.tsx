// @vitest-environment jsdom
import { QueryClient, QueryClientProvider } from "@tanstack/react-query";
import { cleanup, render, screen, waitFor } from "@testing-library/react";
import userEvent from "@testing-library/user-event";
import { afterEach, describe, expect, it, vi } from "vitest";
import { ApiError } from "@/api/errors";
import * as seam from "@/api/tasks";
import { taskView } from "@/test/payloads";
import { FlowTestSection } from "./FlowTestSection";

vi.mock("@/api/tasks", async (importOriginal) => {
  const real = await importOriginal<typeof import("@/api/tasks")>();
  return { ...real, recordFlowTest: vi.fn() };
});

afterEach(() => {
  cleanup();
  vi.clearAllMocks();
});

function mount(task: seam.TaskDetail) {
  render(
    <QueryClientProvider client={new QueryClient()}>
      <FlowTestSection slug="demo" task={task} now={10_000} />
    </QueryClientProvider>,
  );
}

const parent = (over: Partial<seam.TaskDetail> = {}) =>
  taskView("T-9", {
    feature: true,
    status: "in_progress",
    flow_test_state: "ready",
    ...over,
  });

describe("the flow test section", () => {
  it("renders nothing for a task that is no feature parent", () => {
    mount(taskView("T-1"));
    expect(screen.queryByRole("region", { name: "Flow test" })).toBeNull();
  });

  it("shows the state and the tests, and no form on a Done parent", () => {
    mount(
      parent({
        status: "done",
        flow_test_state: "passed",
        flow_tests: [
          {
            result: "passed",
            evidence: "Ran the flow",
            by: "human:tanim",
            at: 5000,
          },
        ],
      }),
    );
    expect(screen.getByText("Flow test passed")).toBeTruthy();
    expect(screen.getByText("Ran the flow")).toBeTruthy();
    expect(screen.getByText("@tanim")).toBeTruthy();
    expect(screen.queryByRole("textbox")).toBeNull();
  });

  it("keeps both buttons off until the evidence fits, and says the limit before sending", async () => {
    mount(parent());
    expect(screen.getByText(/1 to 20000 characters/)).toBeTruthy();
    const passed = screen.getByRole("button", { name: "Record passed" });
    expect(passed.hasAttribute("disabled")).toBe(true);
    await userEvent.type(
      screen.getByRole("textbox", { name: "Evidence" }),
      "ok",
    );
    expect(passed.hasAttribute("disabled")).toBe(false);
  });

  it("records the result with the trimmed evidence, pending until the daemon answers", async () => {
    let finish: (view: seam.TaskDetail) => void = () => undefined;
    vi.mocked(seam.recordFlowTest).mockReturnValue(
      new Promise((resolve) => {
        finish = resolve;
      }),
    );
    mount(parent());
    await userEvent.type(
      screen.getByRole("textbox", { name: "Evidence" }),
      " ran it ",
    );
    await userEvent.click(
      screen.getByRole("button", { name: "Record failed" }),
    );
    expect(seam.recordFlowTest).toHaveBeenCalledWith("demo", "T-9", {
      passed: false,
      evidence: "ran it",
    });
    await screen.findByRole("button", { name: /Recording/ });
    finish(parent());
    await waitFor(() => {
      expect(
        screen.getByRole<HTMLTextAreaElement>("textbox", { name: "Evidence" })
          .value,
      ).toBe("");
    });
  });

  it("shows a refusal by its code with the daemon's hint", async () => {
    vi.mocked(seam.recordFlowTest).mockRejectedValue(
      new ApiError("feature_children_not_done", "no", {
        hint: "Finish T-3 first.",
      }),
    );
    mount(parent());
    await userEvent.type(
      screen.getByRole("textbox", { name: "Evidence" }),
      "x",
    );
    await userEvent.click(
      screen.getByRole("button", { name: "Record passed" }),
    );
    const alert = await screen.findByRole("alert");
    expect(alert.textContent).toContain("A child of this feature is not Done");
    expect(alert.textContent).toContain("Finish T-3 first.");
    expect(alert.textContent).toContain("feature_children_not_done");
  });
});
