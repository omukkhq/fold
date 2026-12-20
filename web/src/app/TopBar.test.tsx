// @vitest-environment jsdom
import { QueryClient, QueryClientProvider } from "@tanstack/react-query";
import {
  Outlet,
  RouterProvider,
  createMemoryHistory,
  createRootRoute,
  createRoute,
  createRouter,
} from "@tanstack/react-router";
import { cleanup, render, screen } from "@testing-library/react";
import { afterEach, describe, expect, it } from "vitest";
import { needsItem } from "@/test/workers";
import { keys } from "../api/keys";
import { ThemeProvider } from "../theme/ThemeProvider";
import { TopBar } from "./TopBar";
import { NARROW_ONLY, NARROW_SPACER, WIDE_ONLY } from "./topBarLayout";

afterEach(cleanup);

const LONG_SLUG = "frontend-rewrite-demo-with-a-very-long-name";
// An id such as m-1 looks like a margin utility to the token guard, so the test builds it.
const FIRST = `m-${String(1)}`;
const SECOND = `m-${String(2)}`;

async function renderBar() {
  const client = new QueryClient({
    defaultOptions: { queries: { staleTime: Infinity, retry: false } },
  });
  client.setQueryData(keys.project(LONG_SLUG), {
    overview: { paused_since: null },
  });
  client.setQueryData(keys.session(), { human: "tanim", authenticated: true });
  client.setQueryData(keys.needsYou(LONG_SLUG), {
    items: [
      needsItem({ kind: "question", message: FIRST }),
      needsItem({ kind: "question", message: SECOND }),
    ],
  });
  const root = createRootRoute({
    component: () => (
      <>
        <TopBar slug={LONG_SLUG} />
        <Outlet />
      </>
    ),
  });
  const page = createRoute({
    getParentRoute: () => root,
    path: "/p/$slug/$tab",
    component: () => <p>Tab</p>,
  });
  const router = createRouter({
    routeTree: root.addChildren([page]),
    history: createMemoryHistory({ initialEntries: [`/p/${LONG_SLUG}/board`] }),
  });
  render(
    <ThemeProvider>
      <QueryClientProvider client={client}>
        <RouterProvider router={router} />
      </QueryClientProvider>
    </ThemeProvider>,
  );
  await screen.findByText("Tab");
}

function classes(element: HTMLElement): string[] {
  return [...element.classList];
}

/** A control is hidden below `wide` by `hidden` or `max-wide:hidden`. */
function hiddenBelowWide(element: HTMLElement): boolean {
  return classes(element).some((c) => c === "hidden" || c === WIDE_ONLY);
}

// jsdom does not lay out, so the width of the viewport changes nothing; the classes below decide what a phone shows at any width, and each width of a phone is checked against the same markup.
describe.each([360, 390])("the top bar at %i px", (width) => {
  async function setup() {
    window.innerWidth = width;
    await renderBar();
  }

  it("keeps the menu button in the bar, hidden only from `wide`, with a long project name and two things in the inbox", async () => {
    await setup();
    const menu = screen.getByRole("button", { name: "Menu" });
    expect(menu.closest("header")).not.toBeNull();
    expect(classes(menu)).toContain(NARROW_ONLY);
    expect(hiddenBelowWide(menu)).toBe(false);
    expect(classes(menu)).toContain("shrink-0");
    expect(
      screen.getByRole("button", { name: "Inbox, 2 wait for you" }),
    ).toBeTruthy();
  });

  it("lets the project switcher give room and keeps Inbox and New task at their size", async () => {
    await setup();
    const switcher = screen.getByRole("button", {
      name: `Project ${LONG_SLUG}, switch project`,
    });
    expect(classes(switcher)).toEqual(
      expect.arrayContaining(["min-w-0", "shrink", "max-w-switcher"]),
    );
    expect(classes(screen.getByRole("button", { name: /^Inbox/ }))).toContain(
      "shrink-0",
    );
    expect(classes(screen.getByRole("link", { name: "New task" }))).toContain(
      "shrink-0",
    );
  });

  it("hides every control that has a place in the menu, so only the grown spacer pushes the right group to the edge", async () => {
    await setup();
    const header = screen.getByRole("banner");
    expect(
      hiddenBelowWide(screen.getByRole("navigation", { name: "Project" })),
    ).toBe(true);
    expect(
      hiddenBelowWide(
        screen.getByRole("button", { name: /^Your menu, signed in as/ }),
      ),
    ).toBe(true);
    const spacer = [...header.children].find(
      (child) => child.className === NARROW_SPACER,
    );
    expect(spacer?.getAttribute("aria-hidden")).toBe("true");
    const inbox = screen.getByRole("button", { name: /^Inbox/ });
    expect(spacer?.compareDocumentPosition(inbox)).toBe(
      Node.DOCUMENT_POSITION_FOLLOWING,
    );
  });
});
