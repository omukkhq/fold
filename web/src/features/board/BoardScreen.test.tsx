// @vitest-environment jsdom
import { QueryClient, QueryClientProvider } from "@tanstack/react-query";
import {
  RouterProvider,
  createMemoryHistory,
  createRootRoute,
  createRoute,
  createRouter,
} from "@tanstack/react-router";
import {
  act,
  cleanup,
  render,
  screen,
  waitFor,
  within,
} from "@testing-library/react";
import userEvent from "@testing-library/user-event";
import { afterEach, beforeAll, describe, expect, it, vi } from "vitest";
import type { Board } from "@/api/board";
import { keys } from "@/api/keys";
import { formatAsOf } from "@/format/time";
import { applyEvent } from "@/live/apply";
import { isEventEnvelope } from "@/live/envelope";
import { LiveRetryContext } from "@/live/retry";
import { liveStatusStore } from "@/live/status";
import { daemon, ok, refuse } from "@/test/daemon";
import { boardCard, boardView } from "@/test/payloads";
import { areaEntry, workerList } from "@/test/workers";
import { BoardScreen } from "./BoardScreen";
import { boardSearchSchema, cleanSearch } from "./search";

vi.mock("@/api/client", async (importOriginal) => {
  const real = await importOriginal<typeof import("@/api/client")>();
  const { daemon: fake } = await import("@/test/daemon");
  return { ...real, api: fake.api };
});

beforeAll(() => {
  globalThis.ResizeObserver = class {
    observe() {}
    unobserve() {}
    disconnect() {}
  };
  Element.prototype.hasPointerCapture = () => false;
  Element.prototype.setPointerCapture = () => {};
  Element.prototype.releasePointerCapture = () => {};
  Element.prototype.scrollIntoView = () => {};
});

afterEach(() => {
  daemon.reset();
  cleanup();
  liveStatusStore.reset();
});

const ui = { name: "ui", color: "sage" };
const auth = { name: "auth", color: "slate" };

/** A board as the daemon sends it: the Done column holds three of five completed tasks. */
function demoBoard(): Board {
  return boardView(
    [
      boardCard("T-1", {
        title: "Add the session cookie and sign-out",
        labels: [auth],
        worker: "frontend/ui",
        workspace: "ws-1",
      }),
      boardCard("T-2", {
        title: "Build the login form",
        status: "in_progress",
        labels: [ui],
        worker: "frontend/ui",
        messages: 2,
        checklist: {
          steps_done: 1,
          steps_total: 3,
          linked_done: 0,
          linked_total: 1,
        },
      }),
      boardCard("T-3", {
        title: "Review the gate",
        status: "review",
        worker: "backend",
        attention: [{ kind: "question", closable: true, action: null }],
      }),
      boardCard("T-4", {
        title: "Needs two others",
        status: "backlog",
        needs: ["T-2", "T-5"],
        blocked_by: ["T-2"],
      }),
      boardCard("T-5", {
        title: "Waits for the gate",
        status: "backlog",
        blocked: true,
        needs: ["T-3"],
        blocked_by: ["T-3"],
      }),
      boardCard("T-6", {
        title: "Needs a person",
        labels: [auth, ui],
        human_review: {
          reviewer: "tanim",
          reason: "Auth work",
          set_by: "planner",
        },
        attention: [{ kind: "human_review", closable: false, action: null }],
      }),
      boardCard("T-7", {
        title: "Quiet worker",
        status: "in_progress",
        worker: "backend/db",
        attention: [
          { kind: "stalled", closable: false, action: null },
          { kind: "stale_claim", closable: false, action: null },
        ],
      }),
      boardCard("T-8", { status: "done", title: "Older", completed_at: 10 }),
      boardCard("T-9", { status: "done", title: "Newest", completed_at: 30 }),
      boardCard("T-10", { status: "done", title: "Middle", completed_at: 20 }),
    ],
    { done: 5 },
  );
}

function publishedBoard(...tasks: string[]): Board {
  const cards = [
    boardCard("T-1", {
      title: "First release",
      goal: "G-2",
      goal_version: 1,
      milestone: "MS-4",
      labels: [ui],
      status: "done",
    }),
    boardCard("T-2", {
      title: "Second release",
      goal: "G-2",
      goal_version: 2,
      milestone: "MS-4",
      labels: [ui],
    }),
    boardCard("T-3", {
      title: "Report",
      goal: "G-2",
      goal_version: 2,
      milestone: "MS-5",
      labels: [ui],
    }),
    boardCard("T-4", {
      title: "Other release",
      goal: "G-1",
      goal_version: 1,
      milestone: "MS-3",
    }),
    boardCard("T-5", { title: "Standalone", labels: [ui], worker: "web" }),
  ];
  return {
    ...boardView(
      tasks.length ? cards.filter((card) => tasks.includes(card.task)) : cards,
    ),
    ownership: [
      { goal: "G-1", goal_version: 1, milestone: "MS-3" },
      { goal: "G-2", goal_version: 1, milestone: "MS-4" },
      { goal: "G-2", goal_version: 2, milestone: "MS-4" },
      { goal: "G-2", goal_version: 2, milestone: "MS-5" },
    ],
  };
}

/** Two areas over the board's labels: `web` owns the `ui` tasks and `api` the `auth` tasks. */
function demoWorkers() {
  return workerList({
    areas: [
      areaEntry("api", "auth", { lead: "api-lead" }),
      areaEntry("web", "ui", { lead: "web-lead" }),
    ],
  });
}

function setup(
  data: Board | null = demoBoard(),
  path = "/p/demo/board",
  retry: () => void = () => undefined,
): { client: QueryClient; router: ReturnType<typeof makeRouter> } {
  const client = new QueryClient({
    defaultOptions: { queries: { staleTime: Infinity, retry: false } },
  });
  if (data) {
    client.setQueryData(keys.board("demo"), data);
    client.setQueryData(keys.workers("demo"), demoWorkers());
  }
  const router = makeRouter(path);
  render(
    <QueryClientProvider client={client}>
      <LiveRetryContext value={retry}>
        <RouterProvider router={router} />
      </LiveRetryContext>
    </QueryClientProvider>,
  );
  return { client, router };
}

function makeRouter(path: string) {
  const root = createRootRoute();
  const boardRoute = createRoute({
    getParentRoute: () => root,
    path: "/p/$slug/board",
    validateSearch: boardSearchSchema,
    component: function BoardRoute() {
      const { slug } = boardRoute.useParams();
      const search = boardRoute.useSearch();
      const navigate = boardRoute.useNavigate();
      return (
        <BoardScreen
          slug={slug}
          search={search}
          onSearch={(next) => {
            void navigate({ search: cleanSearch(next), replace: true });
          }}
        />
      );
    },
  });
  const taskRoute = createRoute({
    getParentRoute: () => root,
    path: "/p/$slug/t/$task",
    component: () => <p>Task dialog</p>,
  });
  return createRouter({
    routeTree: root.addChildren([boardRoute, taskRoute]),
    history: createMemoryHistory({ initialEntries: [path] }),
  });
}

// An open menu hides the page from the accessibility tree, and the cards behind a menu of tick boxes still change.
const column = (name: string) =>
  screen.getByRole("region", { name, hidden: true });
const tasksIn = (name: string) =>
  within(column(name))
    .queryAllByRole("link", { hidden: true })
    .map((link) => link.closest("[data-task]")?.getAttribute("data-task"))
    .filter((task) => task !== undefined);

const cardOf = (task: string): HTMLElement => {
  const card = document.querySelector<HTMLElement>(`[data-task="${task}"]`);
  if (card === null) throw new Error(`no card ${task}`);
  return card;
};

/** The details button of the card whose title is `title`. */
function detailsButton(title: string): HTMLElement {
  const card = screen.getByRole("link", { name: title }).closest("[data-task]");
  if (!(card instanceof HTMLElement)) throw new Error(`no card ${title}`);
  return within(card).getByRole("button", { name: /details$/ });
}

/** Opens the card's detail panel from its details button, as a keyboard user does. */
async function openPanel(title: string): Promise<HTMLElement> {
  act(() => {
    detailsButton(title).focus();
  });
  await userEvent.keyboard("{Enter}");
  return (await screen.findByText("Click or press Enter to open the task"))
    .parentElement as HTMLElement;
}

const rowText = (panel: HTMLElement, name: string) =>
  within(panel).getByText(name, { selector: "dt" }).nextElementSibling
    ?.textContent;

/** Finds the innermost element whose whole text is `text`, as a chip whose ids sit in their own spans so they never break. */
function wholeText(text: string) {
  return (_content: string, element: Element | null) =>
    element?.textContent === text &&
    ![...element.children].some((child) => child.textContent === text);
}

describe("BoardScreen", () => {
  it("shows the five columns from Backlog to Done with their cards", async () => {
    setup();
    await screen.findByRole("region", { name: "Backlog" });
    const regions = screen
      .getAllByRole("region")
      .map((r) => r.getAttribute("aria-label"));
    expect(regions).toEqual([
      "Backlog",
      "To do",
      "In progress",
      "Review",
      "Done",
    ]);
    expect(tasksIn("To do")).toEqual(["T-1", "T-6"]);
    expect(screen.getByText("12 tasks · 2 ready")).toBeTruthy();
  });

  it("lists the Done column newest first with its total, its limit hint and the link to the Repository", async () => {
    setup();
    await screen.findByRole("region", { name: "Done" });
    expect(tasksIn("Done")).toEqual(["T-9", "T-10", "T-8"]);
    // The column's hint is a tooltip on its head.
    expect(screen.queryByText(/Integrated into main/)).toBeNull();
    act(() => {
      within(column("Done"))
        .getByRole("heading", { name: "Done" })
        .parentElement?.focus();
    });
    expect(
      (await screen.findAllByText("Integrated into main · latest 3")).length,
    ).toBeGreaterThan(0);
    const more = within(column("Done")).getByRole("link", {
      name: "2 more in Repository",
    });
    expect(more.getAttribute("href")).toBe("/p/demo/repository");
    expect(within(column("Done")).getByText("5")).toBeTruthy();
    expect(
      within(column("To do")).queryByRole("link", {
        name: /more in Repository/,
      }),
    ).toBeNull();
  });

  it("draws the proposal pill and the activity line once the payload carries them", async () => {
    const data = demoBoard();
    const todo = data.columns.find((c) => c.status === "todo");
    const first = todo?.cards[0];
    if (first) {
      first.proposal = {
        id: "P-3",
        state: "changes_requested",
        version: 1,
        checks_failed: false,
        revision: null,
        review_plan: null,
        queue: null,
        waits_for: null,
        review_claim: null,
      };
      first.activity = { path: "src/routes/login.tsx", at: Date.now() };
    }
    setup(data);
    await screen.findByRole("region", { name: "Backlog" });
    // The chip names the proposal; the activity line waits in the detail panel.
    expect(screen.getByText(wholeText("P-3 changes requested"))).toBeTruthy();
    expect(screen.queryByText("Edited src/routes/login.tsx")).toBeNull();
    const panel = await openPanel("Add the session cookie and sign-out");
    expect(within(panel).getByText("Edited src/routes/login.tsx")).toBeTruthy();
    expect(within(panel).getByText("P-3 · changes requested")).toBeTruthy();
  });

  it("draws no proposal chip while the payload has none", async () => {
    setup();
    await screen.findByRole("region", { name: "Backlog" });
    expect(screen.queryByText(/^P-\d+ /)).toBeNull();
  });

  it("keeps the fact line of a task that waits for many others to one line and lists them all in the panel", async () => {
    const ids = Array.from(
      { length: 43 },
      (_, index) => `T-${String(148 + index)}`,
    );
    setup(
      boardView([
        boardCard("T-151", {
          title: "Run the controlled web pilot",
          status: "backlog",
          needs: ids,
          blocked_by: ids,
        }),
      ]),
    );
    await screen.findByRole("region", { name: "Backlog" });
    const line = cardOf("T-151").querySelector("p");
    expect(line?.textContent).toBe("T-151·needs T-148, T-149, T-150 +40 more");
    expect(line?.className).toContain("whitespace-nowrap");
    expect(line?.className).not.toContain("flex-wrap");
    const panel = await openPanel("Run the controlled web pilot");
    expect(rowText(panel, "Needs")).toBe(ids.join(", "));
  });

  it("keeps the panel of a long report inside the board area: it is at most as tall as the room, scrolls, and clamps the rendered report with a link to the task", async () => {
    const report = Array.from(
      { length: 30 },
      (_, index) =>
        `- Line ${String(index + 1)} changed \`design/export/copy-${String(index)}.svg\``,
    ).join("\n");
    setup(
      boardView([
        boardCard("T-283", {
          title: "Correct the approved copy lines",
          status: "review",
          kind: "no_proposal",
          report,
          human_review: { reviewer: null, reason: "Copy", set_by: "lead" },
        }),
      ]),
    );
    await screen.findByRole("region", { name: "Review" });
    const panel = await openPanel("Correct the approved copy lines");
    const content = screen.getByRole("dialog", { name: "T-283 details" });
    expect(content.className).toContain(
      "max-h-(--radix-popover-content-available-height)",
    );
    expect(content.className).toContain("overflow-y-auto");
    const text = within(panel)
      .getByText("Report", { selector: "dt" })
      .nextElementSibling?.querySelector("div");
    expect(text?.className).toContain("line-clamp-4");
    expect(text?.querySelectorAll("li")).toHaveLength(30);
    expect(text?.querySelector("code")?.textContent).toBe(
      "design/export/copy-0.svg",
    );
    expect(
      within(panel)
        .getByRole("link", { name: "Open the task to read the full report" })
        .getAttribute("href"),
    ).toBe("/p/demo/t/T-283");
    expect(rowText(panel, "Human review")).toBe("any human");
  });

  it("says a proposal is being reviewed while a reviewer holds its claim, and waits for review otherwise", async () => {
    const open = {
      state: "open" as const,
      version: 1,
      checks_failed: false,
      revision: null,
      review_plan: null,
      queue: null,
      waits_for: null,
    };
    setup(
      boardView([
        boardCard("T-1", {
          title: "Held by a reviewer",
          status: "review",
          proposal: { ...open, id: "P-1", review_claim: "review-2" },
        }),
        boardCard("T-2", {
          title: "Waits for a reviewer",
          status: "review",
          proposal: { ...open, id: "P-2", review_claim: null },
        }),
      ]),
    );
    await screen.findByRole("region", { name: "Review" });
    expect(
      within(cardOf("T-1")).getByText(wholeText("P-1 being reviewed")),
    ).toBeTruthy();
    expect(
      within(cardOf("T-2")).getByText(wholeText("P-2 waits for review")),
    ).toBeTruthy();
    const panel = await openPanel("Held by a reviewer");
    expect(rowText(panel, "Proposal")).toBe(
      "P-1 · being reviewed by @review-2",
    );
  });

  it("gives a card its title, one line of facts and the rest in the detail panel", async () => {
    setup();
    await screen.findByRole("region", { name: "Backlog" });
    const card = cardOf("T-2");
    expect(within(card).getByText("Build the login form")).toBeTruthy();
    expect(card.querySelector("p")?.textContent).toBe("T-2·ui·@frontend/ui");
    expect(card.textContent).not.toContain("messages");
    const panel = await openPanel("Build the login form");
    expect(within(panel).getByText("T-2 · In progress")).toBeTruthy();
    expect(rowText(panel, "Messages")).toBe("2");
    expect(rowText(panel, "Checklist")).toBe("1/4");
    expect(rowText(panel, "Worker")).toBe("@frontend/ui");
    expect(
      within(panel).getByText("Click or press Enter to open the task"),
    ).toBeTruthy();
  });

  it("opens the detail panel once the pointer rests on a card, and closes it when the pointer leaves", async () => {
    setup();
    await screen.findByRole("region", { name: "Backlog" });
    const card = cardOf("T-1");
    await userEvent.hover(card);
    expect(
      await screen.findByText("T-1 · To do", {}, { timeout: 1_000 }),
    ).toBeTruthy();
    await userEvent.unhover(card);
    await waitFor(() => {
      expect(screen.queryByText("T-1 · To do")).toBeNull();
    });
  });

  it("renders every attention kind of the payload and nothing else", async () => {
    setup();
    await screen.findByRole("region", { name: "Backlog" });
    expect(within(cardOf("T-3")).getByText("Question for you")).toBeTruthy();
    expect(within(cardOf("T-6")).getByText("Your review")).toBeTruthy();
    expect(within(cardOf("T-7")).getByText("Stalled · needs you")).toBeTruthy();
    expect(
      within(cardOf("T-5")).getByText(wholeText("Blocked by T-3")),
    ).toBeTruthy();
    expect(
      within(cardOf("T-4")).getByText(wholeText("needs T-2")),
    ).toBeTruthy();
    // One chip per card: the stale claim and the human review mark wait in the panel.
    expect(screen.queryByText("Stale claim · needs you")).toBeNull();
    const quiet = await openPanel("Quiet worker");
    expect(
      within(quiet).getByText(
        "Stale claim: the worker made no fold call for its lease, and its lead did not act or no agent can.",
      ),
    ).toBeTruthy();
    const review = await openPanel("Needs a person");
    expect(rowText(review, "Human review")).toBe("@tanim");
    // A card without an item has no chip, however quiet its worker is.
    expect(cardOf("T-1").textContent).not.toContain("needs you");
  });

  it("has nothing to drag and no control that moves a card", async () => {
    setup();
    await screen.findByRole("region", { name: "Backlog" });
    expect(document.body.querySelectorAll('[draggable="true"]')).toHaveLength(
      0,
    );
    for (const link of within(column("In progress")).getAllByRole("link")) {
      expect(link.getAttribute("draggable")).toBe("false");
    }
    for (const name of ["Backlog", "To do", "In progress", "Review", "Done"]) {
      // A card's details button opens its panel, and Mark answered closes a question for you; neither moves a card.
      const buttons = within(column(name))
        .queryAllByRole("button")
        .map(
          (button) => button.getAttribute("aria-label") ?? button.textContent,
        );
      expect(
        buttons.filter(
          (text) => text !== "Mark answered" && !/^T-\d+ details$/.test(text),
        ),
      ).toEqual([]);
      expect(within(column(name)).queryAllByRole("menu")).toHaveLength(0);
    }
  });

  it("marks the asks of a card's task answered, pending until the daemon answers", async () => {
    setup();
    daemon.latency = 30;
    daemon.on(
      "POST /api/v1/projects/demo/asks/answered",
      ok({ answered: ["m-4"] }),
    );
    daemon.on("GET /api/v1/projects/demo/board", () => ok(demoBoard()));
    const review = await screen.findByRole("region", { name: "Review" });
    expect(
      within(review).queryByRole("button", { name: "Mark answered" }),
    ).toBeNull();
    // Mark answered is the panel's one button, and the panel that the details button opens gives it the focus.
    screen.getByRole("link", { name: "Review the gate" }).focus();
    await userEvent.tab();
    expect(document.activeElement).toBe(detailsButton("Review the gate"));
    await userEvent.keyboard("{Enter}");
    const button = await within(review).findByRole("button", {
      name: "Mark answered",
    });
    await waitFor(() => {
      expect(document.activeElement).toBe(button);
    });
    await userEvent.click(button);
    expect(within(review).getByText("Marking…")).toBeTruthy();
    await waitFor(() => {
      expect(within(review).queryByText("Marking…")).toBeNull();
    });
    expect(
      daemon.made("POST /api/v1/projects/demo/asks/answered")[0]?.body,
    ).toEqual({ task: "T-3" });
  });

  it("moves Tab from card to card, opens the details panel only from its button, and gives the focus back when it closes", async () => {
    setup();
    const review = await screen.findByRole("region", { name: "Review" });
    const title = screen.getByRole("link", { name: "Review the gate" });
    const details = detailsButton("Review the gate");
    const hint = () =>
      screen.queryByText("Click or press Enter to open the task");

    act(() => {
      title.focus();
    });
    await userEvent.tab();
    expect(document.activeElement).toBe(details);
    expect(details.getAttribute("aria-expanded")).toBe("false");
    await userEvent.tab();
    // The next stop is past the card, here the head of the Done column.
    expect(cardOf("T-3").contains(document.activeElement)).toBe(false);
    expect(
      within(column("Done")).getByRole("heading", { name: "Done" })
        .parentElement,
    ).toBe(document.activeElement);
    expect(hint()).toBeNull();

    act(() => {
      details.focus();
    });
    await userEvent.keyboard("{Enter}");
    const panel = await screen.findByRole("dialog", { name: "T-3 details" });
    expect(details.getAttribute("aria-expanded")).toBe("true");
    await waitFor(() => {
      expect(document.activeElement).toBe(
        within(panel).getByRole("button", { name: "Mark answered" }),
      );
    });
    await userEvent.keyboard("{Escape}");
    await waitFor(() => {
      expect(hint()).toBeNull();
    });
    expect(document.activeElement).toBe(details);

    // A panel under the pointer leaves the focus where it is, when it opens and when it closes.
    const search = screen.getByRole("searchbox", { name: "Search tasks" });
    act(() => {
      search.focus();
    });
    const card = cardOf("T-3");
    await userEvent.hover(within(review).getByText("Review the gate"));
    await screen.findByRole("dialog", { name: "T-3 details" });
    expect(document.activeElement).toBe(search);
    await userEvent.unhover(card);
    await waitFor(() => {
      expect(hint()).toBeNull();
    });
    expect(document.activeElement).toBe(search);
  });

  it("lets Tab move past a card whose panel opened under the pointer", async () => {
    setup();
    const review = await screen.findByRole("region", { name: "Review" });
    await userEvent.hover(within(review).getByText("Review the gate"));
    await screen.findByRole("dialog", { name: "T-3 details" });
    act(() => {
      screen.getByRole("link", { name: "Review the gate" }).focus();
    });
    await userEvent.tab();
    expect(document.activeElement).toBe(detailsButton("Review the gate"));
    await userEvent.tab();
    expect(cardOf("T-3").contains(document.activeElement)).toBe(false);
  });

  it("opens a card from the keyboard", async () => {
    const { router } = setup();
    const link = await screen.findByRole("link", {
      name: "Add the session cookie and sign-out",
    });
    link.focus();
    await userEvent.keyboard("{Enter}");
    expect(await screen.findByText("Task dialog")).toBeTruthy();
    expect(router.state.location.pathname).toBe("/p/demo/t/T-1");
  });

  it("moves a card when the recorded status event arrives, with no reload", async () => {
    const { client } = setup();
    await screen.findByRole("region", { name: "Backlog" });
    expect(tasksIn("To do")).toContain("T-1");
    const frame = {
      kind: "event",
      seq: 9,
      type: "task.status_changed",
      actor: "fold",
      task: "T-1",
      proposal: null,
      workspace: null,
      revision: null,
      data: { from: "todo", to: "in_progress" },
      created_at: 1,
    };
    if (!isEventEnvelope(frame)) throw new Error("not a frame");
    act(() => {
      applyEvent(client, "demo", frame);
    });
    await waitFor(() => {
      expect(tasksIn("In progress")).toContain("T-1");
    });
    expect(tasksIn("To do")).not.toContain("T-1");
    // The status was patched into the cache; an unknown status would have invalidated and refetched the board.
    expect(client.getQueryState(keys.board("demo"))?.isInvalidated).toBe(false);
  });

  it("filters by blocked and Attention, and the URL carries the filter", async () => {
    const { router } = setup();
    await screen.findByRole("region", { name: "Backlog" });
    await userEvent.click(screen.getByRole("button", { name: "Blocked only" }));
    expect(router.state.location.search).toEqual({ blocked: true });
    expect(router.state.location.href).toContain("blocked=true");
    expect(tasksIn("Backlog")).toEqual(["T-5"]);
    expect(tasksIn("In progress")).toEqual([]);
    await userEvent.click(screen.getByRole("button", { name: "Blocked only" }));
    expect(router.state.location.search).toEqual({});

    await userEvent.click(screen.getByRole("button", { name: /^Attention/ }));
    expect(router.state.location.search).toEqual({ needs: true });
    expect(tasksIn("To do")).toEqual(["T-6"]);
    expect(tasksIn("Review")).toEqual(["T-3"]);
    expect(tasksIn("In progress")).toEqual(["T-7"]);
  });

  it("combines goal and milestone with labels, opens the task and keeps the filters on Back and reload", async () => {
    const { router } = setup(publishedBoard(), "/p/demo/board?label=ui");
    await screen.findByRole("region", { name: "To do" });
    async function choose(trigger: string, option: string) {
      await userEvent.click(screen.getByRole("button", { name: trigger }));
      await userEvent.click(screen.getByRole("menuitem", { name: option }));
    }
    const getBoard = "GET /api/v1/projects/demo/board";
    daemon.on(getBoard, ok(publishedBoard("T-1", "T-2", "T-3")));
    await choose("Goal", "G-2");
    await waitFor(() => {
      expect(tasksIn("Done")).toEqual(["T-1"]);
    });
    expect(tasksIn("To do")).toEqual(["T-2", "T-3"]);
    expect(screen.queryByRole("button", { name: /^Goal version/ })).toBeNull();
    daemon.on(getBoard, ok(publishedBoard("T-2")));
    await choose("Milestone", "MS-4");
    await waitFor(() => {
      expect(tasksIn("To do")).toEqual(["T-2"]);
    });
    expect(daemon.calls.map((call) => call.path)).toEqual([
      "/api/v1/projects/demo/board?goal=G-2",
      "/api/v1/projects/demo/board?goal=G-2&milestone=MS-4",
    ]);
    const selection = {
      label: ["ui"],
      goal: "G-2",
      milestone: "MS-4",
    };
    expect(router.state.location.search).toEqual(selection);
    const href = router.state.location.href;
    const link = screen.getByRole("link", {
      name: "Second release",
      description: "Goal G-2 · Milestone MS-4",
    });
    const ownership = document
      .getElementById(link.getAttribute("aria-describedby") ?? "")
      ?.cloneNode(true);
    if (!(ownership instanceof HTMLElement)) throw new Error("No ownership");
    for (const hidden of ownership.querySelectorAll(".sr-only")) {
      hidden.remove();
    }
    expect(ownership.textContent.replace(/\s+/g, " ").trim()).toBe(
      "G-2 · MS-4",
    );
    await userEvent.click(link);
    await screen.findByText("Task dialog");
    expect(router.state.location.pathname).toBe("/p/demo/t/T-2");
    expect(router.state.location.search).toEqual(selection);
    act(() => {
      router.history.back();
    });
    await screen.findByRole("button", { name: "Milestone: MS-4" });
    expect(router.state.location.href).toBe(href);
    expect(tasksIn("To do")).toEqual(["T-2"]);
    cleanup();
    const reloaded = setup(publishedBoard(), href);
    await screen.findByRole("link", { name: "Second release" });
    expect(tasksIn("To do")).toEqual(["T-2"]);
    daemon.on(getBoard, ok(publishedBoard("T-5")));
    await choose("Goal: G-2", "Unassigned work");
    await screen.findByRole("link", { name: "Standalone" });
    expect(daemon.calls.at(-1)?.path).toBe(
      "/api/v1/projects/demo/board?goal=unassigned",
    );
    expect(reloaded.router.state.location.search).toEqual({
      goal: "unassigned",
      label: ["ui"],
    });
    expect(tasksIn("To do")).toEqual(["T-5"]);
  });

  it("offers a historical goal absent from the latest Done cards and uses its scoped total until a local filter is set", async () => {
    const latest = boardView([boardCard("T-60", { status: "done" })], {
      done: 60,
    });
    const ownership = [{ goal: "G-2", goal_version: 1, milestone: "MS-4" }];
    const { client } = setup({ ...latest, ownership });
    const historical = publishedBoard("T-1");
    const done = historical.columns.find((column) => column.status === "done");
    if (!done) throw new Error("Missing Done column");
    done.total = 24;
    daemon.on("GET /api/v1/projects/demo/board", ok(historical));
    await userEvent.click(await screen.findByRole("button", { name: "Goal" }));
    await userEvent.click(screen.getByRole("menuitem", { name: "G-2" }));
    await screen.findByRole("link", { name: "First release" });
    expect(tasksIn("Done")).toEqual(["T-1"]);
    expect(screen.getByText("24 tasks · 0 ready")).toBeTruthy();
    expect(within(column("Done")).getByText("24")).toBeTruthy();
    expect(client.getQueryData(keys.board("demo"))).toEqual({
      ...latest,
      ownership,
    });
    await userEvent.type(screen.getByRole("searchbox"), "First");
    await screen.findByText("1 task · 0 ready");
    expect(tasksIn("Done")).toEqual(["T-1"]);
    expect(daemon.calls).toHaveLength(1);
    await userEvent.click(
      screen.getByRole("button", { name: "Clear filters" }),
    );
    expect(tasksIn("Done")).toEqual(["T-60"]);
    expect(screen.getByText("60 tasks · 0 ready")).toBeTruthy();
  });

  it("refreshes the scoped Done window rather than inserting the project board's moved card", async () => {
    const current = publishedBoard("T-1");
    const visible = current.columns.find((column) => column.status === "done");
    if (!visible) throw new Error("Missing Done column");
    visible.total = 24;
    daemon.on("GET /api/v1/projects/demo/board", ok(current));
    const { client } = setup(publishedBoard(), "/p/demo/board?goal=G-2");
    await screen.findByText("24 tasks · 0 ready");
    const refreshed = publishedBoard("T-1");
    const done = refreshed.columns.find((column) => column.status === "done");
    if (!done) throw new Error("Missing Done column");
    done.total = 25;
    daemon.on("GET /api/v1/projects/demo/board", ok(refreshed));
    const frame = {
      kind: "event",
      seq: 10,
      type: "task.status_changed",
      actor: "fold",
      task: "T-4",
      proposal: null,
      workspace: null,
      revision: null,
      data: { from: "todo", to: "done" },
      created_at: 1,
    };
    if (!isEventEnvelope(frame)) throw new Error("not a frame");
    act(() => {
      applyEvent(client, "demo", frame);
    });
    await screen.findByText("25 tasks · 0 ready");
    expect(tasksIn("Done")).toEqual(["T-1"]);
    expect(
      client.getQueryData(keys.boardScope("demo", { goal: "G-2" })),
    ).toEqual(refreshed);
    const project = client.getQueryData<Board>(keys.board("demo"));
    expect(
      project?.columns
        .find((column) => column.status === "done")
        ?.cards.map((card) => card.task),
    ).toContain("T-4");
  });

  it("keeps an absent selection visible without advertising it as a published goal, and ignores an older link's goal version", async () => {
    daemon.on("GET /api/v1/projects/demo/board", ok(boardView([])));
    const { router } = setup(
      demoBoard(),
      "/p/demo/board?goal=G-8&goalVersion=2&milestone=MS-4&needs=true",
    );
    await screen.findByRole("region", { name: "No tasks match these filters" });
    expect(daemon.calls.map((call) => call.path)).toEqual([
      "/api/v1/projects/demo/board?goal=G-8&milestone=MS-4",
    ]);
    expect(screen.queryByText("No tasks yet")).toBeNull();
    expect(tasksIn("To do")).toEqual([]);
    expect(screen.queryByRole("button", { name: /^Goal version/ })).toBeNull();
    expect(
      screen.getByRole("button", { name: "Milestone: MS-4" }),
    ).toBeTruthy();
    await userEvent.click(screen.getByRole("button", { name: "Goal: G-8" }));
    expect(screen.queryByRole("menuitem", { name: "G-8" })).toBeNull();
    await userEvent.keyboard("{Escape}");
    await userEvent.click(
      screen.getByRole("button", { name: "Clear filters" }),
    );
    expect(router.state.location.search).toEqual({});
    expect(tasksIn("To do")).toEqual(["T-1", "T-6"]);
    expect(screen.queryByText("No tasks match these filters")).toBeNull();
  });

  it.each([
    { kind: "snapshot", seq: 5, workspaces: [] },
    {
      kind: "event",
      seq: 6,
      type: "milestone.plan_published",
      actor: "fold",
      task: null,
      proposal: null,
      workspace: null,
      revision: null,
      data: { goal: "G-2", version: 2, milestone: "MS-4" },
      created_at: 1,
    },
  ])(
    "reconciles an empty filter with the daemon board on $kind",
    async (frame) => {
      daemon.on("GET /api/v1/projects/demo/board", ok(boardView([])));
      const { client } = setup(
        demoBoard(),
        "/p/demo/board?goal=G-2&goalVersion=2&milestone=MS-4",
      );
      await screen.findByText("No tasks match these filters");
      daemon.on("GET /api/v1/projects/demo/board", () =>
        ok(publishedBoard("T-2")),
      );
      daemon.on("GET /api/v1/projects/demo/workers", () => ok(demoWorkers()));
      if (!isEventEnvelope(frame)) throw new Error("not a frame");
      act(() => {
        applyEvent(client, "demo", frame);
      });
      await screen.findByRole("link", { name: "Second release" });
      expect(tasksIn("To do")).toEqual(["T-2"]);
      expect(screen.queryByText("No tasks match these filters")).toBeNull();
      await userEvent.click(
        screen.getByRole("button", { name: "Milestone: MS-4" }),
      );
      expect(screen.getByRole("menuitem", { name: "MS-5" })).toBeTruthy();
      expect(screen.queryByRole("menuitem", { name: "MS-3" })).toBeNull();
    },
  );

  it("filters by owner from the Owner menu, and the toolbar draws no agent pills", async () => {
    const { router } = setup();
    await screen.findByRole("region", { name: "Backlog" });
    expect(screen.queryByRole("group", { name: "Agents" })).toBeNull();
    expect(screen.queryByRole("button", { name: /^Agent/ })).toBeNull();

    screen.getByRole("button", { name: "Owner" }).focus();
    await userEvent.keyboard("{Enter}");
    expect(
      screen.getAllByRole("menuitemcheckbox").map((item) => item.textContent),
    ).toEqual(["Human", "Main agent", "api-lead api", "web-lead web"]);
    // Clear leads the list from the start, so a tick moves no row under the pointer.
    expect(
      screen
        .getByRole("menuitem", { name: "Clear" })
        .getAttribute("aria-disabled"),
    ).toBe("true");
    await userEvent.click(
      screen.getByRole("menuitemcheckbox", { name: "web-lead web" }),
    );
    expect(router.state.location.search).toEqual({ owner: ["area:web"] });
    expect(tasksIn("In progress")).toEqual(["T-2"]);
    expect(tasksIn("To do")).toEqual(["T-6"]);
    expect(
      screen.getByRole("button", { name: "Owner: web-lead", hidden: true }),
    ).toBeTruthy();
    // The menu stays open, and Clear resets the filter.
    await userEvent.click(screen.getByRole("menuitem", { name: "Clear" }));
    expect(router.state.location.search).toEqual({});
    expect(screen.getByRole("button", { name: "Owner" })).toBeTruthy();
  });

  it("ticks two labels and two owners: any tick inside a menu, every filter together, and the link opens the same board", async () => {
    const board = demoBoard();
    const human = boardCard("T-11", {
      title: "Sign the release",
      kind: "human",
      labels: [ui],
    });
    const mainTask = boardCard("T-12", {
      title: "Route the backlog",
      labels: [{ name: "main", color: "ink" }],
    });
    board.columns[1]?.cards.push(human, mainTask);
    const { router } = setup(board);
    await screen.findByRole("region", { name: "Backlog" });

    screen.getByRole("button", { name: "Labels" }).focus();
    await userEvent.keyboard("{Enter}");
    await userEvent.click(screen.getByRole("menuitemcheckbox", { name: "ui" }));
    await userEvent.click(
      screen.getByRole("menuitemcheckbox", { name: "main" }),
    );
    expect(router.state.location.search).toEqual({ label: ["ui", "main"] });
    expect(tasksIn("To do")).toEqual(["T-6", "T-11", "T-12"]);
    expect(tasksIn("In progress")).toEqual(["T-2"]);
    await userEvent.keyboard("{Escape}");
    expect(screen.getByRole("button", { name: "Labels: 2" })).toBeTruthy();

    screen.getByRole("button", { name: "Owner" }).focus();
    await userEvent.keyboard("{Enter}");
    await userEvent.click(
      screen.getByRole("menuitemcheckbox", { name: "Human" }),
    );
    await userEvent.click(
      screen.getByRole("menuitemcheckbox", { name: "api-lead api" }),
    );
    expect(router.state.location.search).toEqual({
      label: ["ui", "main"],
      owner: ["human", "area:api"],
    });
    // T-6 carries ui and auth, T-11 is a human task with ui; T-12 and T-2 have no ticked owner, T-1 no ticked label.
    expect(tasksIn("To do")).toEqual(["T-6", "T-11"]);
    expect(tasksIn("In progress")).toEqual([]);
    await userEvent.keyboard("{Escape}");
    expect(screen.getByRole("button", { name: "Owners: 2" })).toBeTruthy();

    const href = router.state.location.href;
    cleanup();
    setup(board, href);
    await screen.findByRole("region", { name: "Backlog" });
    expect(tasksIn("To do")).toEqual(["T-6", "T-11"]);
    expect(tasksIn("In progress")).toEqual([]);
    expect(screen.getByRole("button", { name: "Labels: 2" })).toBeTruthy();
  });

  it("opens a link with one bare label and an agent param, and searches", async () => {
    const { router } = setup(
      demoBoard(),
      "/p/demo/board?label=ui&agent=frontend",
    );
    await screen.findByRole("region", { name: "Backlog" });
    expect(tasksIn("To do")).toEqual(["T-6"]);
    expect(tasksIn("In progress")).toEqual(["T-2"]);
    expect(screen.getByRole("button", { name: "Label: ui" })).toBeTruthy();
    await userEvent.type(
      screen.getByRole("searchbox", { name: "Search tasks" }),
      "nothing",
    );
    // The next change of a filter writes the link again without the agent.
    expect(router.state.location.search).toEqual({
      label: ["ui"],
      q: "nothing",
    });
    expect(tasksIn("In progress")).toEqual([]);
  });

  it("keeps the spaces a person types in the search box", async () => {
    const { router } = setup();
    await screen.findByRole("region", { name: "Backlog" });
    const box = screen.getByRole<HTMLInputElement>("searchbox", {
      name: "Search tasks",
    });
    await userEvent.type(box, "two words");
    expect(box.value).toBe("two words");
    await waitFor(() => {
      expect(router.state.location.search).toEqual({ q: "two words" });
    });
  });

  it("filters by the trimmed text, and shows it once the box loses the focus", async () => {
    const { router } = setup();
    await screen.findByRole("region", { name: "Backlog" });
    const box = screen.getByRole<HTMLInputElement>("searchbox", {
      name: "Search tasks",
    });
    await userEvent.type(box, " login form ");
    expect(box.value).toBe(" login form ");
    await waitFor(() => {
      expect(router.state.location.search).toEqual({ q: "login form" });
    });
    expect(tasksIn("In progress")).toEqual(["T-2"]);
    await userEvent.tab();
    expect(box.value).toBe("login form");
  });

  it("gives no filter for a box of only spaces", async () => {
    const { router } = setup(demoBoard(), "/p/demo/board?q=login");
    await screen.findByRole("region", { name: "Backlog" });
    const box = screen.getByRole<HTMLInputElement>("searchbox", {
      name: "Search tasks",
    });
    await userEvent.clear(box);
    await userEvent.type(box, "   ");
    expect(box.value).toBe("   ");
    await waitFor(() => {
      expect(router.state.location.search).toEqual({});
    });
    expect(tasksIn("To do")).toEqual(["T-1", "T-6"]);
  });

  it("follows the address while the box has no focus, and stops at the longest text the address keeps", async () => {
    const { router } = setup(demoBoard(), "/p/demo/board?q=login");
    await screen.findByRole("region", { name: "Backlog" });
    const box = screen.getByRole<HTMLInputElement>("searchbox", {
      name: "Search tasks",
    });
    act(() => {
      router.history.push("/p/demo/board?q=gate");
    });
    await waitFor(() => {
      expect(box.value).toBe("gate");
    });
    const longest = "x".repeat(200);
    await userEvent.clear(box);
    await userEvent.click(box);
    await userEvent.paste(`${longest}y`);
    expect(box.value).toBe(longest);
    await waitFor(() => {
      expect(router.state.location.search).toEqual({ q: longest });
    });
  });

  it("keeps the caret where a person edits in the middle of the search text", async () => {
    const { router } = setup(demoBoard(), "/p/demo/board?q=logn");
    await screen.findByRole("region", { name: "Backlog" });
    const box = screen.getByRole<HTMLInputElement>("searchbox", {
      name: "Search tasks",
    });
    await userEvent.type(box, "i", {
      initialSelectionStart: 3,
      initialSelectionEnd: 3,
    });
    await waitFor(() => {
      expect(router.state.location.search).toEqual({ q: "login" });
    });
    expect(box.value).toBe("login");
    expect(box.selectionStart).toBe(4);
  });

  it("waits for the workers answer before it filters by a lead, and says when it fails", async () => {
    const client = new QueryClient({
      defaultOptions: { queries: { staleTime: Infinity, retry: false } },
    });
    client.setQueryData(keys.board("demo"), demoBoard());
    let answer: () => void = () => undefined;
    daemon.on(
      "GET /api/v1/projects/:slug/workers",
      () =>
        new Promise((resolve) => {
          answer = () => {
            resolve(ok(demoWorkers()));
          };
        }),
    );
    render(
      <QueryClientProvider client={client}>
        <RouterProvider router={makeRouter("/p/demo/board?owner=area:web")} />
      </QueryClientProvider>,
    );
    expect(
      await screen.findAllByRole("status", { name: "Loading" }),
    ).not.toHaveLength(0);
    expect(screen.getByText("Loading the board…")).toBeTruthy();
    act(() => {
      answer();
    });
    await waitFor(() => {
      expect(tasksIn("To do")).toEqual(["T-6"]);
    });
    // A failed read after the owners arrived keeps them, so the filter still tells the lead's tasks and no banner shows.
    daemon.on("GET /api/v1/projects/:slug/workers", refuse(500, "internal"));
    await act(() => client.refetchQueries({ queryKey: keys.workers("demo") }));
    await waitFor(() => {
      expect(client.getQueryState(keys.workers("demo"))?.status).toBe("error");
    });
    expect(screen.queryByText("The owners could not load.")).toBeNull();
    expect(tasksIn("To do")).toEqual(["T-6"]);
    cleanup();

    daemon.reset();
    daemon.on("GET /api/v1/projects/:slug/workers", refuse(500, "internal"));
    const failing = new QueryClient({
      defaultOptions: { queries: { staleTime: Infinity, retry: false } },
    });
    failing.setQueryData(keys.board("demo"), demoBoard());
    render(
      <QueryClientProvider client={failing}>
        <RouterProvider
          router={makeRouter('/p/demo/board?owner=["human","main"]')}
        />
      </QueryClientProvider>,
    );
    expect(await screen.findByText("The owners could not load.")).toBeTruthy();
  });

  it("shows the empty state with the next step for an empty project", async () => {
    setup(boardView([]));
    const panel = await screen.findByRole("region", { name: "No tasks yet" });
    expect(within(column("To do")).getByText("No tasks yet")).toBeTruthy();
    expect(panel.textContent).toContain("fld claude");
    expect(screen.getByText("0 tasks")).toBeTruthy();
    expect(screen.getByRole("button", { name: "Attention · 0" })).toBeTruthy();
  });

  it("shows skeleton columns while the board loads", async () => {
    setup(null);
    await screen.findByText("Loading the board…");
    expect(screen.getByRole("button", { name: /^Attention/ }).textContent).toBe(
      "Attention–",
    );
    expect(screen.getAllByRole("status", { name: "Loading" })).toHaveLength(15);
    expect(within(column("Done")).getByText("–")).toBeTruthy();
  });

  it("shows the error banner and loads the board again on Retry", async () => {
    const client = new QueryClient({
      defaultOptions: {
        queries: { staleTime: Infinity, retry: false, retryOnMount: false },
      },
    });
    client
      .getQueryCache()
      .build(client, { queryKey: keys.board("demo") })
      .setState({
        status: "error",
        error: new Error("down"),
        fetchStatus: "idle",
        errorUpdatedAt: 1,
      });
    client.setQueryData(keys.agentBar("demo"), []);
    render(
      <QueryClientProvider client={client}>
        <RouterProvider router={makeRouter("/p/demo/board")} />
      </QueryClientProvider>,
    );
    daemon.on("GET /api/v1/projects/demo/board", () => ok(demoBoard()));
    const alert = await screen.findByRole("alert");
    expect(alert.textContent).toContain("The board could not load.");
    await userEvent.click(within(alert).getByRole("button", { name: "Retry" }));
    expect(
      await screen.findByRole("link", { name: "Build the login form" }),
    ).toBeTruthy();
    expect(screen.queryByRole("alert")).toBeNull();
  });

  it("shows a historical scope on a phone even with the filters closed", async () => {
    vi.stubGlobal("matchMedia", (query: string) => ({
      matches: query.includes("max-width"),
      addEventListener: vi.fn(),
      removeEventListener: vi.fn(),
    }));
    try {
      daemon.on("GET /api/v1/projects/demo/board", ok(publishedBoard("T-1")));
      const { router } = setup(
        publishedBoard(),
        "/p/demo/board?goal=G-2&milestone=MS-4",
      );
      await screen.findByRole("tab", { name: "Done 1", selected: true });
      expect(tasksIn("Done")).toEqual(["T-1"]);
      const summaries = screen
        .getAllByText("MS-4")
        .map((id) => id.parentElement?.textContent);
      expect(summaries).toContain("G-2MS-4");
      await userEvent.click(
        screen.getByRole("button", {
          name: "Filters: goal, milestone, labels, owner, blocked only; a filter is set",
        }),
      );
      await userEvent.click(
        screen.getByRole("button", { name: "Milestone: MS-4" }),
      );
      daemon.on(
        "GET /api/v1/projects/demo/board",
        ok(publishedBoard("T-2", "T-3")),
      );
      await userEvent.click(
        screen.getByRole("menuitem", { name: "All milestones" }),
      );
      expect(router.state.location.search).toEqual({ goal: "G-2" });
      expect(await screen.findByRole("tab", { name: "Done 0" })).toBeTruthy();
      await userEvent.keyboard("{Escape}");
      await userEvent.click(
        screen.getByRole("button", { name: "Clear filters" }),
      );
      expect(router.state.location.search).toEqual({});
    } finally {
      vi.unstubAllGlobals();
    }
  });

  it("shows one column at a time on a phone, opening on the first that needs you", async () => {
    vi.stubGlobal(
      "matchMedia",
      vi.fn((query: string) => ({
        matches: query.includes("max-width"),
        addEventListener: vi.fn(),
        removeEventListener: vi.fn(),
      })),
    );
    try {
      const { router } = setup();
      const switcher = await screen.findByRole("tablist", { name: "Column" });
      const tabs = within(switcher)
        .getAllByRole("tab")
        .map((tab) => tab.textContent);
      expect(tabs).toEqual([
        "Backlog 2",
        "To do 2",
        "In progress 2",
        "Review 1",
        "Done 5",
      ]);
      expect(
        screen.getAllByRole("region").map((r) => r.getAttribute("aria-label")),
      ).toEqual(["To do"]);
      expect(screen.getByText("To do: ready to start")).toBeTruthy();
      expect(screen.getByText("2 tasks")).toBeTruthy();
      expect(tasksIn("To do")).toEqual(["T-1", "T-6"]);
      await userEvent.click(
        within(switcher).getByRole("tab", { name: "Done 5" }),
      );
      expect(tasksIn("Done")).toEqual(["T-9", "T-10", "T-8"]);
      // A phone has no hover: a card has no details button, and focus opens no panel.
      act(() => {
        screen.getByRole("link", { name: "Newest" }).focus();
      });
      expect(
        screen.queryByText("Click or press Enter to open the task"),
      ).toBeNull();
      expect(screen.queryByRole("button", { name: /details$/ })).toBeNull();

      expect(screen.queryByRole("button", { name: "Blocked only" })).toBeNull();
      await userEvent.click(
        screen.getByRole("button", {
          name: "Filters: goal, milestone, labels, owner, blocked only",
        }),
      );
      await userEvent.click(
        await screen.findByRole("button", { name: "Blocked only" }),
      );
      expect(router.state.location.search).toEqual({ blocked: true });
      expect(
        screen.getByRole("button", {
          name: "Filters: goal, milestone, labels, owner, blocked only; a filter is set",
        }),
      ).toBeTruthy();
    } finally {
      vi.unstubAllGlobals();
    }
  });

  it("shows the reconnecting banner with the countdown, Retry and the time of the board shown", async () => {
    const retry = vi.fn();
    setup(demoBoard(), "/p/demo/board", retry);
    await screen.findByRole("region", { name: "Backlog" });
    const asOf = Date.now();
    act(() => {
      liveStatusStore.set({
        state: "reconnecting",
        lastEventAt: asOf,
        retryAt: asOf + 4_500,
      });
    });
    const banner = screen.getByText(/Live updates paused/);
    expect(banner.textContent).toMatch(/Reconnecting in [45] s\./);
    expect(banner.textContent).toContain(
      `Showing the board as of ${formatAsOf(asOf, asOf)};`,
    );
    expect(column("Backlog").closest(".opacity-55")).not.toBeNull();
    await userEvent.click(screen.getByRole("button", { name: "Retry now" }));
    expect(retry).toHaveBeenCalledTimes(1);
    act(() => {
      liveStatusStore.set({ state: "live" });
    });
    expect(screen.queryByText(/Live updates paused/)).toBeNull();
    expect(column("Backlog").closest(".opacity-55")).toBeNull();
  });
});
