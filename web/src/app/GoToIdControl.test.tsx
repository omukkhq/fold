// @vitest-environment jsdom
import {
  RouterProvider,
  createMemoryHistory,
  createRootRoute,
  createRoute,
  createRouter,
} from "@tanstack/react-router";
import { act, cleanup, render, screen } from "@testing-library/react";
import userEvent from "@testing-library/user-event";
import { afterEach, describe, expect, it, vi } from "vitest";
import { GoToIdControl } from "./GoToIdControl";
import { GO_TO_ID_MIN } from "./topBarLayout";

afterEach(() => {
  cleanup();
  vi.unstubAllGlobals();
  vi.restoreAllMocks();
});

let room = 0;
let resizes: ((entries: unknown[]) => void)[] = [];

/** Gives the slot `width` px, as the bar leaves it. */
function giveRoom(width: number): void {
  room = width;
  resizes = [];
  vi.stubGlobal(
    "ResizeObserver",
    class {
      constructor(run: (entries: unknown[]) => void) {
        resizes.push(run);
      }
      observe() {}
      disconnect() {}
    },
  );
  vi.spyOn(Element.prototype, "getBoundingClientRect").mockImplementation(() =>
    DOMRect.fromRect({ width: room }),
  );
}

/** The bar changes the slot's width to `width` px. */
function resizeTo(width: number): void {
  room = width;
  act(() => {
    for (const run of resizes) run([]);
  });
}

async function renderControl() {
  const root = createRootRoute({
    component: () => <GoToIdControl slug="demo" />,
  });
  const page = createRoute({
    getParentRoute: () => root,
    path: "/p/$slug/$tab/$id",
    component: () => null,
  });
  const router = createRouter({
    routeTree: root.addChildren([page]),
    history: createMemoryHistory({ initialEntries: ["/"] }),
  });
  await act(async () => {
    render(<RouterProvider router={router} />);
    await router.load();
  });
  return router;
}

describe("the Go to ID control", () => {
  it("is the box while the slot has the minimum width", async () => {
    giveRoom(GO_TO_ID_MIN);
    await renderControl();
    expect(
      await screen.findByRole("textbox", { name: "Go to ID" }),
    ).toBeTruthy();
    expect(screen.queryByRole("button", { name: "Go to ID" })).toBeNull();
  });

  it("is the box before the slot is measured", async () => {
    await renderControl();
    expect(
      await screen.findByRole("textbox", { name: "Go to ID" }),
    ).toBeTruthy();
  });

  it("is an icon button below the minimum that opens the field with the focus in it", async () => {
    giveRoom(GO_TO_ID_MIN - 1);
    await renderControl();
    expect(screen.queryByRole("textbox")).toBeNull();
    await userEvent.click(
      await screen.findByRole("button", { name: "Go to ID" }),
    );
    const field = await screen.findByRole("textbox", { name: "Go to ID" });
    expect(document.activeElement).toBe(field);
  });

  it("goes to the id on Enter and closes the popover", async () => {
    giveRoom(GO_TO_ID_MIN - 1);
    const router = await renderControl();
    await userEvent.click(
      await screen.findByRole("button", { name: "Go to ID" }),
    );
    await userEvent.keyboard("rq-1234{Enter}");
    expect(router.state.location.pathname).toBe("/p/demo/requests/RQ-1234");
    expect(screen.queryByRole("textbox")).toBeNull();
  });

  it("closes the popover on Escape and gives the focus back to the button", async () => {
    giveRoom(GO_TO_ID_MIN - 1);
    await renderControl();
    const button = await screen.findByRole("button", { name: "Go to ID" });
    await userEvent.click(button);
    await screen.findByRole("textbox", { name: "Go to ID" });
    await userEvent.keyboard("{Escape}");
    expect(screen.queryByRole("textbox")).toBeNull();
    expect(document.activeElement).toBe(button);
  });

  it("does not open again without a click after the bar grew and shrank while it was open", async () => {
    giveRoom(GO_TO_ID_MIN - 1);
    await renderControl();
    await userEvent.click(
      await screen.findByRole("button", { name: "Go to ID" }),
    );
    await screen.findByRole("textbox", { name: "Go to ID" });
    resizeTo(GO_TO_ID_MIN);
    expect(screen.queryByRole("button", { name: "Go to ID" })).toBeNull();
    resizeTo(GO_TO_ID_MIN - 1);
    expect(
      await screen.findByRole("button", { name: "Go to ID" }),
    ).toBeTruthy();
    expect(screen.queryByRole("textbox")).toBeNull();
  });
});
