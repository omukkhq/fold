// @vitest-environment jsdom
import * as RadixDialog from "@radix-ui/react-dialog";
import { QueryClient, QueryClientProvider } from "@tanstack/react-query";
import {
  RouterProvider,
  createMemoryHistory,
  createRootRoute,
  createRouter,
} from "@tanstack/react-router";
import { cleanup, render, screen } from "@testing-library/react";
import { afterEach, describe, expect, it } from "vitest";
import type { TaskDetail } from "@/api/tasks";
import { taskView } from "@/test/payloads";
import { TitleBlock } from "./TitleBlock";

afterEach(cleanup);

const NOW = 1_760_000_000_000;

async function mount(task: TaskDetail) {
  const root = createRootRoute({
    component: () => (
      <RadixDialog.Root open>
        <TitleBlock slug="demo" task={task} strip={null} now={NOW} />
      </RadixDialog.Root>
    ),
  });
  render(
    <QueryClientProvider client={new QueryClient()}>
      <RouterProvider
        router={createRouter({
          routeTree: root,
          history: createMemoryHistory({ initialEntries: ["/"] }),
        })}
      />
    </QueryClientProvider>,
  );
  await screen.findByText(task.title);
}

const proposal = {
  id: "P-7",
  title: "Add the form",
  review_claim: null,
  files: 3,
  state: "open" as const,
  version: 2,
  checks_failed: false,
  reviews: [],
};

describe("the proposal strip of the task dialog", () => {
  it("links to the proposal screen and says it waits for this human", async () => {
    await mount(
      taskView("T-1", {
        status: "review",
        proposal,
        attention: [{ kind: "human_review", closable: false, action: null }],
      }),
    );
    const link = screen.getByRole("link", { name: "Go to proposal" });
    expect(link.getAttribute("href")).toBe("/p/demo/proposals/P-7");
    expect(screen.getByText("P-7 v2 waits for your review")).toBeTruthy();
    expect(screen.getByLabelText("Proposal").className).toContain(
      "bg-warn-soft",
    );
  });

  it("is neutral while a reviewer holds the version", async () => {
    await mount(
      taskView("T-1", {
        status: "review",
        proposal: { ...proposal, review_claim: "review-lead" },
      }),
    );
    expect(
      screen.getByText("P-7 v2 is being reviewed by @review-lead"),
    ).toBeTruthy();
    expect(screen.getByLabelText("Proposal").className).toContain("bg-bg");
  });

  it("is absent without an open proposal and outside Review", async () => {
    await mount(taskView("T-1", { status: "review" }));
    expect(screen.queryByRole("link", { name: "Go to proposal" })).toBeNull();
    cleanup();
    await mount(taskView("T-1", { status: "in_progress", proposal }));
    expect(screen.queryByRole("link", { name: "Go to proposal" })).toBeNull();
  });
});

describe("the wait line of the task dialog", () => {
  const waits = (next: string) =>
    taskView("T-1", {
      waits_for: {
        kind: "dependency",
        item: "T-12",
        since: NOW - 3 * 60_000,
        next,
        position: null,
      },
    });

  it("links the item and marks a human's turn in gold", async () => {
    await mount(waits("human:ana"));
    const line = screen.getByLabelText("Waits for");
    expect(line.textContent).toBe(
      "Waits for task T-12 since 3 min ago; next: @ana",
    );
    expect(line.className).toContain("text-warn");
    expect(
      screen.getByRole("link", { name: "T-12" }).getAttribute("href"),
    ).toBe("/p/demo/t/T-12");
  });

  it("stays quiet while an agent acts next", async () => {
    await mount(waits("web-lead"));
    expect(screen.getByLabelText("Waits for").className).not.toContain(
      "text-warn",
    );
  });

  it("is absent while the task waits for nothing", async () => {
    await mount(taskView("T-1"));
    expect(screen.queryByLabelText("Waits for")).toBeNull();
  });
});
