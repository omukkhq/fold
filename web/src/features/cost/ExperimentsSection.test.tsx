// @vitest-environment jsdom
import { QueryClient, QueryClientProvider } from "@tanstack/react-query";
import { cleanup, render, screen, within } from "@testing-library/react";
import { afterEach, describe, expect, it, vi } from "vitest";
import { stubFetch } from "@/test/stubFetch";
import { ExperimentsSection } from "./ExperimentsSection";

afterEach(() => {
  cleanup();
  vi.unstubAllGlobals();
});

const PATH = "GET /api/v1/projects/demo/experiments";

function show() {
  const queryClient = new QueryClient({
    defaultOptions: { queries: { retry: false } },
  });
  render(
    <QueryClientProvider client={queryClient}>
      <ExperimentsSection slug="demo" />
    </QueryClientProvider>,
  );
}

const arm = {
  tasks: 1,
  verified: 1,
  turns: 3,
  failed_turns: 0,
  interrupted_turns: 1,
  cost_micro_usd: 1_500_000,
  cost_unknown_turns: 0,
  cost_per_verified_micro_usd: 1_500_000,
  cost_per_task: { min: 1_500_000, median: 1_500_000, max: 1_500_000 },
  input_tokens: 10,
  output_tokens: 20,
  cache_read_tokens: 30,
  cache_write_tokens: 40,
  tokens_unknown_turns: 0,
  first_request_tokens: null,
  extra_versions: 0,
  failed_check_runs: 0,
  request_changes: 0,
  time_to_integration_ms: null,
  outside_turns: 0,
  outside_cost_micro_usd: 0,
  outside_cost_unknown_turns: 0,
};

describe("ExperimentsSection", () => {
  it("shows the empty state with the command that starts one", async () => {
    stubFetch({ [PATH]: { body: { experiments: [] } } });
    show();
    const section = await screen.findByRole("region", {
      name: "No experiments",
    });
    expect(section.textContent).toContain("fld experiment start");
  });

  it("shows each arm and why the arms are not compared yet", async () => {
    stubFetch({
      [PATH]: {
        body: {
          experiments: [
            {
              id: "X-1",
              role: "task_worker",
              variable: "effort",
              control: "high",
              treatment: "low",
              min_tasks: 5,
              state: "running",
              decision: null,
              decided_by: null,
              reason: null,
              started_by: "ana",
              started_at: 1,
              ended_at: null,
              control_arm: { ...arm, arm: "control" },
              treatment_arm: { ...arm, arm: "treatment" },
              comparison: null,
            },
          ],
        },
      },
    });
    show();
    const section = await screen.findByRole("region", { name: "Experiments" });
    expect(
      await within(section).findByText(
        "effort of task workers: high against low",
      ),
    ).toBeTruthy();
    expect(
      within(section).getByText(
        "Control · high · 1 task, 1 verified · 3 turns, 0 failed, 1 interrupted",
      ),
    ).toBeTruthy();
    expect(
      within(section).getByText("No comparison until both arms have 5 tasks."),
    ).toBeTruthy();
  });
});
