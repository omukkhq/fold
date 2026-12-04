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
import { GoToId } from "./GoToId";
import { GO_TO_INVALID } from "./goToIdModel";

afterEach(cleanup);

async function renderBox(onOpen?: () => void) {
  const root = createRootRoute({
    component: () => <GoToId slug="demo" onOpen={onOpen} />,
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

describe("the Go to ID box", () => {
  it('is named and holds the placeholder "Go to ID"', async () => {
    await renderBox();
    const box = await screen.findByRole("textbox", { name: "Go to ID" });
    expect(box.getAttribute("placeholder")).toBe("Go to ID");
  });

  it("opens the page of the id and clears the box", async () => {
    const onOpen = vi.fn();
    const router = await renderBox(onOpen);
    const box = await screen.findByRole<HTMLInputElement>("textbox", {
      name: "Go to ID",
    });
    await userEvent.type(box, " #T-12 {Enter}");
    expect(router.state.location.pathname).toBe("/p/demo/t/T-12");
    expect(box.value).toBe("");
    expect(onOpen).toHaveBeenCalledOnce();
  });

  it("shows a message for text that is no id and clears it on the next edit", async () => {
    const router = await renderBox();
    const box = await screen.findByRole<HTMLInputElement>("textbox", {
      name: "Go to ID",
    });
    await userEvent.type(box, "hello{Enter}");
    expect((await screen.findByRole("alert")).textContent).toBe(GO_TO_INVALID);
    expect(box.getAttribute("aria-invalid")).toBe("true");
    expect(router.state.location.pathname).toBe("/");
    await userEvent.type(box, "x");
    expect(screen.queryByRole("alert")).toBeNull();
  });

  it("does nothing for empty text", async () => {
    const router = await renderBox();
    const box = await screen.findByRole<HTMLInputElement>("textbox", {
      name: "Go to ID",
    });
    await userEvent.type(box, "  {Enter}");
    expect(screen.queryByRole("alert")).toBeNull();
    expect(router.state.location.pathname).toBe("/");
  });
});
