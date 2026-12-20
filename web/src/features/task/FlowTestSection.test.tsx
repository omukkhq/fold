// @vitest-environment jsdom
import { QueryClient, QueryClientProvider } from "@tanstack/react-query";
import {
  act,
  cleanup,
  render,
  screen,
  waitFor,
  within,
} from "@testing-library/react";
import userEvent from "@testing-library/user-event";
import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";
import { ApiError } from "@/api/errors";
import { sessionQuery } from "@/api/queries";
import * as seam from "@/api/tasks";
import { taskView } from "@/test/payloads";
import { stubFetch } from "@/test/stubFetch";
import { FlowTestSection } from "./FlowTestSection";

vi.mock("@/api/tasks", async (importOriginal) => {
  const real = await importOriginal<typeof import("@/api/tasks")>();
  return { ...real, startFlowTest: vi.fn(), recordFlowTest: vi.fn() };
});

const target = { origin: "test-abc", revision: "r120" };
const fresh = { origin: "test-def", revision: "r121" };

beforeEach(() => {
  vi.mocked(seam.startFlowTest).mockResolvedValue(target);
});

afterEach(() => {
  cleanup();
  vi.resetAllMocks();
  vi.unstubAllGlobals();
});

function mount(task: seam.TaskDetail) {
  const client = new QueryClient({
    defaultOptions: { queries: { staleTime: Infinity } },
  });
  const session = (human: string | null) => {
    client.setQueryData(sessionQuery().queryKey, {
      authenticated: true,
      human,
    });
  };
  session("tanim");
  const section = (view: seam.TaskDetail, slug: string) => (
    <QueryClientProvider client={client}>
      <FlowTestSection slug={slug} task={view} now={10_000} />
    </QueryClientProvider>
  );
  const { rerender } = render(section(task, "demo"));
  return {
    session,
    update: (view: seam.TaskDetail, slug = "demo") => {
      rerender(section(view, slug));
    },
  };
}

const button = (name: string) =>
  screen.getByRole<HTMLButtonElement>("button", { name });

async function start(name = "Start test") {
  await userEvent.click(button(name));
  return screen.findByRole<HTMLTextAreaElement>("textbox", {
    name: "Evidence",
  });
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

  it("distinguishes the current test from legacy history and can retest a Done parent", async () => {
    mount(
      parent({
        status: "done",
        flow_test_state: "passed",
        flow_tests: [
          {
            ...target,
            current: true,
            result: "passed",
            evidence: "Ran the flow",
            by: "human:tanim",
            at: 5000,
          },
          {
            origin: null,
            revision: null,
            current: false,
            result: "failed",
            evidence: "No notification",
            by: "main",
            at: 4000,
          },
        ],
      }),
    );
    expect(screen.getByText("Flow test passed")).toBeTruthy();
    const history = within(
      screen.getByRole("list", { name: "Flow test history" }),
    );
    expect(history.getByText("Ran the flow")).toBeTruthy();
    expect(history.getByText("@tanim")).toBeTruthy();
    expect(history.getByText("Current result")).toBeTruthy();
    expect(history.getByText(target.revision)).toBeTruthy();
    expect(history.getByText(`Origin: ${target.origin}`)).toBeTruthy();
    expect(history.getByText("Past result")).toBeTruthy();
    expect(history.getByText("Revision not recorded")).toBeTruthy();
    expect(history.getByText("@main")).toBeTruthy();
    expect(screen.getByText(/does not reopen/)).toBeTruthy();
    expect(screen.queryByRole("textbox")).toBeNull();
    vi.mocked(seam.startFlowTest).mockResolvedValue(fresh);
    await start("Retest");
    expect(screen.getByText(fresh.revision)).toBeTruthy();
  });

  it("keeps past observations readable after the feature mark is cleared", () => {
    mount(
      taskView("T-9", {
        status: "done",
        flow_tests: [
          {
            ...target,
            current: false,
            result: "passed",
            evidence: "Synchronized one issue.",
            by: "human:tanim",
            at: 5000,
          },
        ],
      }),
    );
    const history = within(
      screen.getByRole("list", { name: "Flow test history" }),
    );
    expect(history.getByText("Past result")).toBeTruthy();
    expect(history.getByText("Synchronized one issue.")).toBeTruthy();
    expect(history.getByText(target.revision)).toBeTruthy();
    expect(history.getByText(`Origin: ${target.origin}`)).toBeTruthy();
    expect(history.getByText("@tanim")).toBeTruthy();
    expect(
      screen.queryByRole("button", { name: /Start test|Retest/ }),
    ).toBeNull();
  });

  it("requires a fresh start by the new person when the session changed in another tab", async () => {
    stubFetch({
      "GET /api/v1/session": { body: { authenticated: true, human: "sam" } },
    });
    vi.mocked(seam.startFlowTest).mockRejectedValueOnce(
      new ApiError("auth_required", "session changed"),
    );
    mount(parent());
    await userEvent.click(button("Start test"));
    expect(seam.startFlowTest).toHaveBeenCalledWith("demo", "T-9", "tanim");
    await screen.findByText("@sam");
    expect(screen.queryByRole("textbox")).toBeNull();
    expect(seam.startFlowTest).toHaveBeenCalledTimes(1);
    await start();
    expect(seam.startFlowTest).toHaveBeenLastCalledWith("demo", "T-9", "sam");
  });

  it("waits for the server to name a revision before accepting evidence", async () => {
    let finish: (view: seam.FlowTestStart) => void = () => undefined;
    vi.mocked(seam.startFlowTest).mockReturnValue(
      new Promise((resolve) => {
        finish = resolve;
      }),
    );
    mount(parent());
    expect(seam.startFlowTest).not.toHaveBeenCalled();
    await userEvent.click(button("Start test"));
    expect(seam.startFlowTest).toHaveBeenCalledWith("demo", "T-9", "tanim");
    await screen.findByRole("button", { name: /Starting test/ });
    expect(screen.queryByRole("textbox")).toBeNull();
    expect(screen.queryByRole("button", { name: "Record passed" })).toBeNull();
    finish(target);
    const evidence = await screen.findByRole("textbox", { name: "Evidence" });
    expect(screen.getByText(target.revision)).toBeTruthy();
    expect(screen.getByText(/1 to 20000 characters/)).toBeTruthy();
    expect(button("Record passed").disabled).toBe(true);
    expect(button("Record failed").disabled).toBe(true);
    await userEvent.type(evidence, "ok");
    expect(button("Record passed").disabled).toBe(false);
  });

  it("records the result with the trimmed evidence, pending until the daemon answers", async () => {
    let finish: (view: seam.TaskDetail) => void = () => undefined;
    vi.mocked(seam.recordFlowTest).mockReturnValue(
      new Promise((resolve) => {
        finish = resolve;
      }),
    );
    mount(parent());
    const evidence = await start();
    await userEvent.type(evidence, " ran it ");
    await userEvent.click(button("Record failed"));
    expect(seam.recordFlowTest).toHaveBeenCalledWith("demo", "T-9", {
      origin: target.origin,
      passed: false,
      evidence: "ran it",
    });
    await screen.findByRole("button", { name: /Recording/ });
    expect(button("Record passed").disabled).toBe(true);
    expect(evidence.disabled).toBe(true);
    expect(evidence.value).toBe(" ran it ");
    finish(parent({ flow_test_state: "failed" }));
    await screen.findByRole("button", { name: "Retest" });
    expect(screen.queryByRole("textbox")).toBeNull();
  });

  it("shows a refusal by its code with the daemon's hint", async () => {
    vi.mocked(seam.recordFlowTest).mockRejectedValue(
      new ApiError("feature_children_not_done", "no", {
        hint: "Finish T-3 first.",
      }),
    );
    const { update } = mount(parent());
    await userEvent.type(await start(), "x");
    await userEvent.click(button("Record passed"));
    const alert = await screen.findByRole("alert");
    expect(alert.textContent).toContain("A child of this feature is not Done");
    expect(alert.textContent).toContain("Finish T-3 first.");
    expect(alert.textContent).toContain("feature_children_not_done");
    update(parent({ flow_test_state: undefined }));
    expect(screen.getByText("x")).toBeTruthy();
    expect(button("Start new test").disabled).toBe(true);
    update(parent());
    expect(button("Start new test").disabled).toBe(false);
  });

  it("retains refused evidence for reference through a failed restart, but sends only the new observation on a fresh origin", async () => {
    vi.mocked(seam.recordFlowTest)
      .mockRejectedValueOnce(
        new ApiError("flow_origin_stale", "no", { reason: "children_changed" }),
      )
      .mockResolvedValueOnce(parent({ status: "done" }));
    mount(parent());
    await userEvent.type(await start(), "  old observation  ");
    await userEvent.click(button("Record passed"));
    expect((await screen.findByRole("alert")).textContent).toContain(
      "Child work changed",
    );
    expect(screen.getByText("old observation").textContent).toBe(
      "  old observation  ",
    );
    expect(screen.queryByRole("button", { name: "Record passed" })).toBeNull();
    vi.mocked(seam.startFlowTest)
      .mockRejectedValueOnce(new ApiError("feature_children_not_done", "no"))
      .mockResolvedValueOnce(fresh);
    await userEvent.click(button("Start new test"));
    await screen.findByText(/could not start/);
    expect(screen.getByText("old observation")).toBeTruthy();
    const newEvidence = await start("Start new test");
    expect(screen.getByText(fresh.revision)).toBeTruthy();
    expect(newEvidence.value).toBe("");
    expect(button("Record passed").disabled).toBe(true);
    expect(screen.getByText("old observation")).toBeTruthy();
    await userEvent.type(newEvidence, "fixed");
    await userEvent.click(button("Record passed"));
    expect(seam.recordFlowTest).toHaveBeenLastCalledWith("demo", "T-9", {
      origin: fresh.origin,
      passed: true,
      evidence: "fixed",
    });
    await screen.findByRole("button", { name: "Retest" });
    expect(screen.queryByText("old observation")).toBeNull();
  });

  it("can retry an unconfirmed write with the original start and evidence", async () => {
    vi.mocked(seam.recordFlowTest)
      .mockRejectedValueOnce(new TypeError("disconnected"))
      .mockResolvedValueOnce(parent());
    mount(parent());
    const evidence = await start();
    await userEvent.type(evidence, "one notification");
    await userEvent.click(button("Record passed"));
    await screen.findByRole("alert");
    expect(evidence.value).toBe("one notification");
    await userEvent.click(button("Record passed"));
    await screen.findByRole("button", { name: "Retest" });
    expect(seam.startFlowTest).toHaveBeenCalledTimes(1);
    expect(seam.recordFlowTest).toHaveBeenLastCalledWith("demo", "T-9", {
      origin: target.origin,
      passed: true,
      evidence: "one notification",
    });
  });

  it("scopes starts and notes to the signed-in person, project and task", async () => {
    const { session, update } = mount(parent());
    await userEvent.type(await start(), "private text");
    act(() => {
      session("sam");
    });
    await screen.findByText("@sam");
    expect(screen.queryByRole("textbox")).toBeNull();
    expect(screen.queryByDisplayValue("private text")).toBeNull();
    await start();
    update(parent(), "other");
    expect(screen.queryByRole("textbox")).toBeNull();
    await start();
    expect(seam.startFlowTest).toHaveBeenLastCalledWith("other", "T-9", "sam");
    update(parent({ task: "T-10" }), "other");
    expect(screen.queryByRole("textbox")).toBeNull();
    act(() => {
      session(null);
    });
    await waitFor(() => {
      expect(screen.queryByRole("button", { name: "Start test" })).toBeNull();
    });
    expect(seam.recordFlowTest).not.toHaveBeenCalled();
  });
});
